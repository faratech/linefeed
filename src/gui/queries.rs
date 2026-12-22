//! Replies to the queries the user typed (#438).
//!
//! WHO, NAMES, TOPIC and MODE replies mostly feed state: the member list, the
//! channel header, the Channel Info lists. The client sends those requests
//! itself on every join, so a reply alone does not say whether anybody is
//! waiting to read it. Every outgoing query is therefore recorded in wire order,
//! servers answer in that order, and only the entries the user typed are
//! printed, into the window they were typed in.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::helpers::format_timestamp;
use super::{ChatMessage, ConversationId, Session};
use crate::irc::IrcCommand;
use crate::irc::numerics::*;

/// Oldest entries are dropped past this; it has to cover the queries of a
/// large auto-join, which all wait at once.
const MAX_PENDING: usize = 512;
/// A query the server never answers must not claim a later request's reply.
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);
/// Rows printed for one query; a WHO of a large channel would otherwise push
/// everything else out of the scrollback.
const MAX_ROWS: usize = 200;
/// RPL_TRYAGAIN: the server dropped the command unprocessed.
const RPL_TRYAGAIN: u16 = 263;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Who,
    Names,
    Topic,
    Mode,
    /// One list mode's entries (`MODE #chan +b`).
    List(char),
}

/// A query the user typed.
struct Asked {
    /// The window it was typed in; `None` is the status window.
    window: Option<ConversationId>,
    rows: usize,
    hidden: usize,
}

struct Query {
    id: u64,
    kind: Kind,
    target: String,
    asked: Option<Asked>,
    touched: Instant,
    /// The main reply arrived; only its optional follow-up (333, 329) is due.
    answered: bool,
}

#[derive(Default)]
pub(super) struct Queries {
    pending: VecDeque<Query>,
    next_id: u64,
}

impl Queries {
    fn prune(&mut self) {
        let now = Instant::now();
        self.pending
            .retain(|query| now.duration_since(query.touched) < REPLY_TIMEOUT);
    }

    fn push(&mut self, kind: Kind, target: String) {
        self.prune();
        while self.pending.len() >= MAX_PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back(Query {
            id: self.next_id,
            kind,
            target,
            asked: None,
            touched: Instant::now(),
            answered: false,
        });
        self.next_id += 1;
    }

    /// The query at `index` is being answered. Servers answer in order, so the
    /// ones behind it are still coming, however long the line is; the ones
    /// ahead were passed over and keep ageing.
    fn answering(&mut self, index: usize) {
        let now = Instant::now();
        for query in self.pending.iter_mut().skip(index) {
            query.touched = now;
        }
    }

    #[cfg(test)]
    pub(super) fn age(&mut self, by: Duration) {
        for query in &mut self.pending {
            query.touched -= by;
        }
    }
}

impl Session {
    /// The replies `command` will draw, when it is a query.
    pub(super) fn queries_in(&self, command: &IrcCommand) -> Vec<(Kind, String)> {
        if !matches!(
            command,
            IrcCommand::Who(_)
                | IrcCommand::Names(_)
                | IrcCommand::Topic(_, None)
                | IrcCommand::Mode(..)
                | IrcCommand::Raw(_)
        ) {
            return Vec::new();
        }
        // One reading of the wire line covers typed commands and /quote.
        let wire = command.to_string();
        let mut line = wire.trim_start();
        if line.starts_with('@') {
            line = line.split_once(' ').map_or("", |(_, rest)| rest);
        }
        let mut words = line
            .split_whitespace()
            .map(|word| word.strip_prefix(':').unwrap_or(word));
        let verb = words.next().unwrap_or("").to_ascii_uppercase();
        let args: Vec<&str> = words.collect();
        let channel = args.first().filter(|name| self.is_channel_name(name));
        let found: Vec<(Kind, &str)> = match (verb.as_str(), args.len()) {
            ("WHO", _) => vec![(Kind::Who, args.first().copied().unwrap_or("*"))],
            ("NAMES", 1..) => args[0]
                .split(',')
                .filter(|name| !name.is_empty())
                .map(|name| (Kind::Names, name))
                .collect(),
            ("TOPIC", 1) => channel.map(|c| (Kind::Topic, *c)).into_iter().collect(),
            ("MODE", 1) => channel.map(|c| (Kind::Mode, *c)).into_iter().collect(),
            ("MODE", 2) => {
                let lists = &self.network_support.chanmodes_a;
                let modes = args[1].strip_prefix('+').unwrap_or(args[1]);
                match channel {
                    Some(c) if modes.chars().all(|mode| lists.contains(mode)) => {
                        modes.chars().map(|mode| (Kind::List(mode), *c)).collect()
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        };
        found
            .into_iter()
            .map(|(kind, target)| (kind, target.to_owned()))
            .collect()
    }

    pub(super) fn note_queries_sent(&mut self, queries: Vec<(Kind, String)>) {
        for (kind, target) in queries {
            self.queries.push(kind, target);
        }
    }

    /// Send a command the user typed: the replies it draws are printed here.
    pub(super) fn send_user_query(&mut self, command: IrcCommand) -> bool {
        let first = self.queries.next_id;
        let sent = self.send_command(command);
        let window = self.current_conversation;
        for query in &mut self.queries.pending {
            if query.id >= first {
                query.asked = Some(Asked {
                    window,
                    rows: 0,
                    hidden: 0,
                });
            }
        }
        sent
    }

    fn pending_query(&self, kind: Kind, target: &str) -> Option<usize> {
        self.queries.pending.iter().position(|query| {
            query.kind == kind && !query.answered && self.identifiers_equal(&query.target, target)
        })
    }

    fn print_reply(&mut self, window: Option<ConversationId>, text: &str) {
        let message = ChatMessage::system(text).without_logging();
        match window
            .and_then(|id| self.target_name(id))
            .map(str::to_owned)
        {
            Some(name) => self.add_message_to_channel(&name, message),
            None => self.add_server_message(message),
        }
    }

    /// Print one row of a listing, up to the cap.
    fn print_row(&mut self, index: usize, text: &str) {
        self.queries.answering(index);
        let query = &mut self.queries.pending[index];
        let Some(asked) = &mut query.asked else {
            return;
        };
        if asked.rows >= MAX_ROWS {
            asked.hidden += 1;
            return;
        }
        asked.rows += 1;
        let window = asked.window;
        self.print_reply(window, text);
    }

    /// Retire a listing and close it with its summary.
    fn finish_query(&mut self, index: usize, summary: &str) -> bool {
        self.queries.answering(index);
        let Some(asked) = self.queries.pending.remove(index).and_then(|q| q.asked) else {
            return false;
        };
        let mut text = summary.to_owned();
        if asked.hidden > 0 {
            text.push_str(&format!(" ({} more lines not shown)", asked.hidden));
        }
        self.print_reply(asked.window, &text);
        true
    }

    /// Whether `window` is the tab of `channel`, which needs no naming there.
    fn is_window_of(&self, window: Option<ConversationId>, channel: &str) -> bool {
        window
            .and_then(|id| self.target_name(id))
            .is_some_and(|name| self.identifiers_equal(name, channel))
    }

    /// Match a numeric against the outstanding queries and print it if the
    /// user asked. Returns true when the reply belongs to a typed query, so
    /// the caller adds no row of its own and keeps its automatic requests
    /// waiting.
    pub(super) fn query_reply(&mut self, num: u16, params: &[String]) -> bool {
        self.queries.prune();
        let Some(subject) = params.get(1) else {
            return false;
        };
        let rest = |from: usize| params.get(from..).unwrap_or_default().join(" ");
        match num {
            // WHO rows do not repeat the mask: they belong to the oldest
            // outstanding WHO.
            RPL_WHOREPLY | RPL_WHOSPCRPL => {
                // Our own WHOX requests are recognised by their token.
                if num == RPL_WHOSPCRPL
                    && let Some((_, channel)) =
                        self.pending_whox.iter().find(|(token, _)| token == subject)
                {
                    if let Some(index) = self.pending_query(Kind::Who, channel) {
                        self.queries.answering(index);
                    }
                    return false;
                }
                let Some(index) = self
                    .queries
                    .pending
                    .iter()
                    .position(|q| q.kind == Kind::Who)
                else {
                    return false;
                };
                let text = match params {
                    [_, channel, user, host, _, nick, flags, tail @ ..] if num == RPL_WHOREPLY => {
                        let tail = tail.join(" ");
                        let realname = tail.split_once(' ').map_or("", |(_, name)| name);
                        format!("{channel} {nick} ({user}@{host}) {flags} {realname}")
                    }
                    _ => rest(1),
                };
                self.print_row(index, &text);
            }
            RPL_ENDOFWHO => {
                let who = |q: &Query| q.kind == Kind::Who;
                let index = self
                    .queries
                    .pending
                    .iter()
                    .position(|q| who(q) && self.identifiers_equal(&q.target, subject))
                    // A mask may be spelled differently in the reply; a
                    // channel is not, so that end belongs to no query here.
                    .or_else(|| {
                        (!self.is_channel_name(subject))
                            .then(|| self.queries.pending.iter().position(who))
                            .flatten()
                    });
                let Some(index) = index else {
                    return false;
                };
                let matches = self.queries.pending[index]
                    .asked
                    .as_ref()
                    .map_or(0, |asked| asked.rows + asked.hidden);
                let typed = self.finish_query(
                    index,
                    &format!("End of WHO for {subject}: {matches} matches"),
                );
                // WHOs queued ahead of this one were never answered.
                let mut position = 0;
                self.queries.pending.retain(|q| {
                    position += 1;
                    position > index || !who(q)
                });
                return typed;
            }
            RPL_NAMREPLY => {
                if let (Some(channel), Some(names)) = (params.get(2), params.get(3))
                    && let Some(index) = self.pending_query(Kind::Names, channel)
                {
                    let names: Vec<String> = names
                        .split_whitespace()
                        .map(|name| {
                            // Keep the status symbols, drop userhost-in-names.
                            let (nick, _) = self.network_support.parse_prefixed_nick(name);
                            let symbols = &name[..name.len() - nick.len()];
                            format!("{symbols}{}", nick.split('!').next().unwrap_or(nick))
                        })
                        .collect();
                    self.print_row(index, &format!("Users on {channel}: {}", names.join(" ")));
                }
            }
            RPL_ENDOFNAMES => {
                if let Some(index) = self.pending_query(Kind::Names, subject) {
                    self.finish_query(index, &format!("End of names for {subject}"));
                }
            }
            RPL_NOTOPIC | RPL_TOPIC => {
                // A reply still waiting for its 333 is over once another starts.
                let support = &self.network_support;
                self.queries.pending.retain(|q| {
                    !(q.kind == Kind::Topic
                        && q.answered
                        && support.identifiers_equal(&q.target, subject))
                });
                let Some(index) = self.pending_query(Kind::Topic, subject) else {
                    return false;
                };
                self.queries.answering(index);
                let query = &mut self.queries.pending[index];
                query.answered = true;
                let window = query.asked.as_ref().map(|asked| asked.window);
                if num == RPL_NOTOPIC {
                    self.queries.pending.remove(index);
                }
                let Some(window) = window else {
                    return false;
                };
                let here = self.is_window_of(window, subject);
                let text = match (num, here) {
                    (RPL_NOTOPIC, true) => "No topic is set".to_owned(),
                    (RPL_NOTOPIC, false) => format!("No topic is set for {subject}"),
                    (_, true) => format!("Topic: {}", rest(2)),
                    (_, false) => format!("Topic for {subject}: {}", rest(2)),
                };
                self.print_reply(window, &text);
                return true;
            }
            RPL_TOPICWHOTIME => {
                let support = &self.network_support;
                let Some(index) = self.queries.pending.iter().position(|q| {
                    q.kind == Kind::Topic
                        && q.answered
                        && support.identifiers_equal(&q.target, subject)
                }) else {
                    return false;
                };
                let Some(asked) = self.queries.pending.remove(index).and_then(|q| q.asked) else {
                    return false;
                };
                let setter = params.get(2).map_or("", String::as_str);
                let time = params.get(3).and_then(|t| t.parse().ok()).unwrap_or(0);
                let on = format_timestamp(time);
                let text = if self.is_window_of(asked.window, subject) {
                    format!("Topic set by {setter} on {on}")
                } else {
                    format!("Topic for {subject} set by {setter} on {on}")
                };
                self.print_reply(asked.window, &text);
                return true;
            }
            RPL_CHANNELMODEIS => {
                let support = &self.network_support;
                self.queries.pending.retain(|q| {
                    !(q.kind == Kind::Mode
                        && q.answered
                        && support.identifiers_equal(&q.target, subject))
                });
                if let Some(index) = self.pending_query(Kind::Mode, subject) {
                    self.queries.answering(index);
                    let query = &mut self.queries.pending[index];
                    query.answered = true;
                    if let Some(window) = query.asked.as_ref().map(|asked| asked.window) {
                        self.print_reply(window, &format!("Modes for {subject}: {}", rest(2)));
                    }
                }
            }
            RPL_CREATIONTIME => {
                let support = &self.network_support;
                if let Some(index) = self.queries.pending.iter().position(|q| {
                    q.kind == Kind::Mode
                        && q.answered
                        && support.identifiers_equal(&q.target, subject)
                }) && let Some(asked) = self.queries.pending.remove(index).and_then(|q| q.asked)
                {
                    let time = params.get(2).and_then(|t| t.parse().ok()).unwrap_or(0);
                    self.print_reply(
                        asked.window,
                        &format!("{subject} was created on {}", format_timestamp(time)),
                    );
                }
            }
            RPL_BANLIST | RPL_EXCEPTLIST | RPL_INVITELIST | RPL_QUIETLIST => {
                let mode = self.list_reply_mode(num, params);
                if let Some(index) = self.pending_query(Kind::List(mode), subject) {
                    // Some servers name the list again on each quiet entry.
                    let named = num == RPL_QUIETLIST && params.get(2).is_some_and(|p| p.len() == 1);
                    let from = if named { 3 } else { 2 };
                    let mask = params.get(from).map_or("", String::as_str);
                    let mut text = format!("{subject} +{mode} {mask}");
                    if let Some(setter) = params.get(from + 1) {
                        text.push_str(&format!(" (set by {setter}"));
                        if let Some(time) = params.get(from + 2).and_then(|t| t.parse().ok()) {
                            text.push_str(&format!(" on {}", format_timestamp(time)));
                        }
                        text.push(')');
                    }
                    self.print_row(index, &text);
                }
            }
            RPL_ENDOFBANLIST | RPL_ENDOFEXCEPTLIST | RPL_ENDOFINVITELIST | RPL_ENDOFQUIETLIST => {
                let mode = self.list_reply_mode(num, params);
                if let Some(index) = self.pending_query(Kind::List(mode), subject) {
                    let entries = self.queries.pending[index]
                        .asked
                        .as_ref()
                        .map_or(0, |asked| asked.rows + asked.hidden);
                    self.finish_query(
                        index,
                        &format!("End of +{mode} list for {subject}: {entries} entries"),
                    );
                }
            }
            // Refused commands name the verb.
            ERR_NEEDMOREPARAMS | ERR_UNKNOWNCOMMAND | RPL_TRYAGAIN => {
                let refused = |kind: Kind| match kind {
                    Kind::Who => "WHO",
                    Kind::Names => "NAMES",
                    Kind::Topic => "TOPIC",
                    Kind::Mode | Kind::List(_) => "MODE",
                };
                if let Some(index) = self
                    .queries
                    .pending
                    .iter()
                    .position(|q| !q.answered && subject.eq_ignore_ascii_case(refused(q.kind)))
                {
                    self.queries.pending.remove(index);
                }
            }
            // Refused targets. WHO and NAMES end with 315/366 regardless.
            ERR_NOSUCHNICK | ERR_NOSUCHCHANNEL | ERR_NOTONCHANNEL | ERR_CHANOPRIVSNEEDED
            | ERR_NEEDREGGEDNICK | ERR_BADCHANMASK | ERR_BADCHANNAME => {
                let support = &self.network_support;
                let failed = |q: &Query| {
                    !matches!(q.kind, Kind::Who | Kind::Names)
                        && !q.answered
                        && support.identifiers_equal(&q.target, subject)
                };
                if let Some(index) = self.queries.pending.iter().position(failed) {
                    if matches!(self.queries.pending[index].kind, Kind::List(_)) {
                        // One refusal can answer several list letters.
                        self.queries
                            .pending
                            .retain(|q| !(matches!(q.kind, Kind::List(_)) && failed(q)));
                    } else {
                        self.queries.pending.remove(index);
                    }
                }
            }
            _ => {}
        }
        false
    }

    /// Which list mode a list numeric reports.
    fn list_reply_mode(&self, num: u16, params: &[String]) -> char {
        match num {
            RPL_BANLIST | RPL_ENDOFBANLIST => 'b',
            RPL_EXCEPTLIST | RPL_ENDOFEXCEPTLIST => self.network_support.except_mode.unwrap_or('e'),
            RPL_INVITELIST | RPL_ENDOFINVITELIST => self.network_support.invex_mode.unwrap_or('I'),
            _ => params
                .get(2)
                .filter(|value| {
                    value.len() == 1 && self.network_support.chanmodes_a.contains(*value)
                })
                .and_then(|value| value.chars().next())
                .unwrap_or('q'),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::irc::IrcMessage;
    use tokio::sync::mpsc::UnboundedReceiver;

    fn session() -> (Session, UnboundedReceiver<IrcCommand>) {
        let mut session = Session::with_settings(super::super::Settings {
            logging_enabled: false,
            ..super::super::Settings::default()
        });
        session.set_session_nick("me".into(), true);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        session.test_set_registered(tx);
        (session, rx)
    }

    fn feed(session: &mut Session, line: &str) {
        session.handle_incoming_message(IrcMessage::parse(line).unwrap());
    }

    fn join(session: &mut Session, channel: &str) -> ConversationId {
        feed(session, &format!(":me!u@h JOIN {channel}"));
        session.id_for_target(channel).unwrap()
    }

    fn status(session: &Session) -> Vec<String> {
        session
            .server_messages
            .iter()
            .map(|m| m.content.clone())
            .collect()
    }

    fn rows(session: &Session, id: ConversationId) -> Vec<String> {
        session
            .conversation_channel(id)
            .unwrap()
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect()
    }

    fn has(lines: &[String], part: &str) -> bool {
        lines.iter().any(|line| line.contains(part))
    }

    #[test]
    fn typed_queries_print_their_replies_where_they_were_asked() {
        let (mut session, _rx) = session();
        session.current_conversation = None;
        for command in [
            "/who *.example",
            "/names #away",
            "/topic #away",
            "/mode #away",
            "/mode #away +b",
        ] {
            session.process_command(command);
        }
        for line in [
            ":s 352 me #x user host.example s bob H@ :0 Bob Realname",
            ":s 315 me *.example :End of /WHO list.",
            ":s 353 me = #away :@carol!c@h dave",
            ":s 366 me #away :End of /NAMES list.",
            ":s 332 me #away :Secret plans",
            ":s 333 me #away carol 1700000000",
            ":s 324 me #away +nt",
            ":s 329 me #away 1600000000",
            ":s 367 me #away *!*@bad.example carol 1700000000",
            ":s 368 me #away :End of channel ban list",
        ] {
            feed(&mut session, line);
        }
        let lines = status(&session);
        for part in [
            "#x bob (user@host.example) H@ Bob Realname",
            "End of WHO for *.example: 1 matches",
            "Users on #away: @carol dave",
            "End of names for #away",
            "Topic for #away: Secret plans",
            "Topic for #away set by carol",
            "Modes for #away: +nt",
            "#away was created on",
            "#away +b *!*@bad.example (set by carol",
            "End of +b list for #away: 1 entries",
        ] {
            assert!(has(&lines, part), "{part} missing from {lines:?}");
        }
    }

    #[test]
    fn replies_go_to_the_asking_window_once() {
        let (mut session, _rx) = session();
        let room = join(&mut session, "#room");
        let other = join(&mut session, "#other");
        session.current_conversation = Some(room);
        session.process_command("/topic");
        session.current_conversation = Some(other);
        // The window the reply belongs to is fixed when the query is typed.
        feed(&mut session, ":s 366 me #room :End of /NAMES list.");
        feed(&mut session, ":s 366 me #other :End of /NAMES list.");
        feed(&mut session, ":s 332 me #room :Hello");
        let topics = rows(&session, room)
            .iter()
            .filter(|row| *row == "Topic: Hello")
            .count();
        assert_eq!(topics, 1);
        assert!(!has(&rows(&session, other), "Hello"));
    }

    #[test]
    fn join_bursts_and_automatic_queries_stay_silent() {
        let (mut session, mut rx) = session();
        session.network_support.whox = false;
        let room = join(&mut session, "#room");
        feed(&mut session, ":s 353 me = #room :@me bob");
        feed(&mut session, ":s 366 me #room :End of /NAMES list.");
        // The automatic WHO went out; the user's own WHO is queued behind it.
        assert_eq!(rx.try_recv(), Ok(IrcCommand::Who("#room".into())));
        session.current_conversation = None;
        session.process_command("/who bob");
        for line in [
            ":s 352 me #room u h.auto s bob H :0 B",
            ":s 315 me #room :End of /WHO list.",
        ] {
            feed(&mut session, line);
        }
        assert!(!has(&status(&session), "h.auto"));
        assert_eq!(session.conversation_channel(room).unwrap().users().len(), 2);
        // Channel Info's own list requests stay silent too.
        session.send_command(IrcCommand::Mode("#room".into(), Some("+b".into()), vec![]));
        feed(&mut session, ":s 367 me #room *!*@quiet.example");
        feed(&mut session, ":s 368 me #room :End");
        assert!(!has(&status(&session), "quiet.example"));
        assert!(!has(&rows(&session, room), "quiet.example"));
        feed(&mut session, ":s 352 me * u h.typed s bob H :0 B");
        feed(&mut session, ":s 315 me bob :End of /WHO list.");
        assert!(has(&status(&session), "h.typed"));
    }

    #[test]
    fn whox_replies_to_our_own_request_are_not_printed() {
        let (mut session, _rx) = session();
        session.network_support.whox = true;
        join(&mut session, "#room");
        session.current_conversation = None;
        session.process_command("/who #room");
        feed(&mut session, ":s 366 me #room :End of /NAMES list.");
        // The typed WHO was sent first and is answered first.
        feed(&mut session, ":s 352 me #room u h.typed s bob H :0 B");
        feed(&mut session, ":s 315 me #room :End");
        let token = session.pending_whox.front().unwrap().0.clone();
        feed(
            &mut session,
            &format!(":s 354 me {token} #room u h.auto bob H 0 :B"),
        );
        feed(&mut session, ":s 315 me #room :End");
        let lines = status(&session);
        assert!(has(&lines, "h.typed"));
        assert!(!has(&lines, "h.auto"));
    }

    #[test]
    fn raw_queries_print_and_setting_commands_are_not_queries() {
        let (mut session, _rx) = session();
        session.current_conversation = None;
        session.process_command("/quote NAMES #away");
        session.process_command("/topic #away new topic");
        session.process_command("/mode #away +m");
        session.process_command("/mode #away +b *!*@x");
        assert_eq!(session.queries.pending.len(), 1);
        feed(&mut session, ":s 353 me = #away :carol");
        assert!(has(&status(&session), "Users on #away: carol"));
    }

    #[test]
    fn a_failed_or_unanswered_query_does_not_claim_a_later_reply() {
        let (mut session, _rx) = session();
        for (query, error) in [
            (
                "/mode #away +b",
                ":s 442 me #away :You're not on that channel",
            ),
            ("/mode #away +beI", ":s 482 me #away :You're not operator"),
            ("/topic #away", ":s 403 me #away :No such channel"),
            ("/mode #away", ":s 461 me MODE :Not enough parameters"),
            ("/who #away", ":s 263 me WHO :Try again"),
        ] {
            session.current_conversation = None;
            session.process_command(query);
            feed(&mut session, error);
            assert!(session.queries.pending.is_empty(), "{query}");
        }
        session.process_command("/mode #away");
        session.queries.age(REPLY_TIMEOUT);
        session.send_command(IrcCommand::Mode("#away".into(), None, vec![]));
        feed(&mut session, ":s 324 me #away +secret");
        assert!(!has(&status(&session), "+secret"));
    }

    /// A throttled server can take minutes over the queries of a large
    /// auto-join; a typed query waits behind them.
    #[test]
    fn a_query_outlasts_a_slow_backlog_and_gets_its_own_reply() {
        for whox in [false, true] {
            let (mut session, _rx) = session();
            session.network_support.whox = whox;
            for channel in ["#one", "#two", "#three"] {
                join(&mut session, channel);
                feed(&mut session, &format!(":s 366 me {channel} :End"));
            }
            session.current_conversation = None;
            session.process_command("/who bob");
            let step = REPLY_TIMEOUT * 2 / 3;
            for channel in ["#one", "#two", "#three"] {
                session.queries.age(step);
                let row = match session.pending_whox.front() {
                    Some((token, _)) => format!(":s 354 me {token} {channel} u h.auto x H 0 :X"),
                    None => format!(":s 352 me {channel} u h.auto s x H :0 X"),
                };
                feed(&mut session, &row);
                session.queries.age(step);
                feed(&mut session, &format!(":s 315 me {channel} :End"));
            }
            assert!(session.pending_whox.is_empty());
            let lines = status(&session);
            assert!(
                !has(&lines, "h.auto") && !has(&lines, "End of WHO"),
                "{lines:?}"
            );
            feed(&mut session, ":s 352 me * u h.typed s bob H :0 B");
            feed(&mut session, ":s 315 me bob :End");
            let lines = status(&session);
            assert!(has(&lines, "h.typed"), "whox {whox}: {lines:?}");
            assert!(has(&lines, "End of WHO for bob: 1 matches"), "{lines:?}");
        }
    }

    #[test]
    fn the_end_of_a_channels_who_does_not_close_another_query() {
        let (mut session, _rx) = session();
        session.current_conversation = None;
        session.process_command("/who bob");
        feed(&mut session, ":s 315 me #room :End");
        assert!(!has(&status(&session), "End of WHO"));
        feed(&mut session, ":s 352 me * u h.typed s bob H :0 B");
        // A mask may come back spelled differently.
        feed(&mut session, ":s 315 me bob!*@* :End");
        assert!(has(&status(&session), "End of WHO for bob!*@*: 1 matches"));
    }

    #[test]
    fn a_large_listing_is_capped_and_pending_queries_are_bounded() {
        let (mut session, _rx) = session();
        session.current_conversation = None;
        session.process_command("/who #big");
        for index in 0..MAX_ROWS + 50 {
            feed(
                &mut session,
                &format!(":s 352 me #big u h s n{index} H :0 R"),
            );
        }
        feed(&mut session, ":s 315 me #big :End");
        let lines = status(&session);
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("#big "))
                .count(),
            MAX_ROWS
        );
        assert!(has(&lines, "250 matches (50 more lines not shown)"));
        for index in 0..MAX_PENDING + 10 {
            session.process_command(&format!("/who nick{index}"));
        }
        assert_eq!(session.queries.pending.len(), MAX_PENDING);
    }

    #[test]
    fn disconnecting_forgets_pending_queries() {
        let (mut session, _rx) = session();
        session.process_command("/who bob");
        session.reset_per_connection_state();
        assert!(session.queries.pending.is_empty());
    }
}
