//! Per-window message interaction, logical chat sends, and transient typing.
use super::conversations::ConversationId;
use super::identity::{MessageRef, ScrollAnchor};
use super::{ChatMessage, Session, SessionEvent};
use crate::irc::{IrcCommand, IrcMessage};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum MessageDelivery {
    #[default]
    None,
    Queued {
        id: String,
        attempt: u64,
    },
    Written {
        attempt: u64,
    },
    Confirmed,
    Uncertain,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionGroup {
    pub emoji: String,
    pub actors: Vec<String>,
}
#[derive(Clone, Debug)]
pub(crate) struct ComposerState {
    pub nonce: String,
    pub reply_to: Option<MessageRef>,
    pub cursor: Option<usize>,
    pub ime_active: bool,
}
impl ComposerState {
    pub(crate) fn insert(&mut self, body: &mut String, text: &str) {
        let cursor = self
            .cursor
            .unwrap_or_else(|| body.chars().count())
            .min(body.chars().count());
        let byte = body
            .char_indices()
            .nth(cursor)
            .map_or(body.len(), |(byte, _)| byte);
        body.insert_str(byte, text);
        self.cursor = Some(cursor + text.chars().count());
    }
}
impl Default for ComposerState {
    fn default() -> Self {
        Self {
            nonce: super::new_profile_id(),
            reply_to: None,
            cursor: None,
            ime_active: false,
        }
    }
}
#[derive(Default)]
pub(crate) struct TimelineView {
    pub anchor: Option<ScrollAnchor>,
    pub last_read: Option<MessageRef>,
    /// The last message read before the unread ones the "Unread messages"
    /// marker introduces. The marker is drawn under this row.
    pub entry_read_boundary: Option<MessageRef>,
    /// Key of the newest message at the time everything under the marker
    /// had been read. A newer message after that retires the marker.
    pub caught_up_tail: Option<String>,
    pub restore_pending: bool,
    pub hydrating: bool,
    pub restored_hold: bool,
    pub reveal: Option<String>,
    pub pending_offset: Option<f32>,
    /// The first rows on screen as last laid out, with their top and height
    /// in the scrolled content: what keeps the reading position when rows
    /// above it appear, go or change height (#436).
    pub held: Vec<(String, f32, f32)>,
    /// The scroll area `held` was laid out in. A window has one for each
    /// place it can be in (maximized, floating, detached), each with an
    /// offset of its own that says nothing about the others.
    pub held_in: Option<egui::Id>,
    /// The longest timestamp among the rows last laid out. History keeps the
    /// format it was stamped in, so the newest row need not be the widest.
    pub widest_time: String,
    pub scroll_offset: f32,
    pub viewport_height: f32,
    pub max_offset: f32,
    pub visible_read: Option<MessageRef>,
    pub actions: Vec<MessageAction>,
}
impl TimelineView {
    pub(super) fn page(&mut self, direction: f32) {
        // Leave a little overlap between pages for reading continuity.
        let current = self.pending_offset.unwrap_or(self.scroll_offset);
        self.pending_offset =
            Some((current + direction * self.viewport_height * 0.9).clamp(0.0, self.max_offset));
        self.anchor.get_or_insert_default().at_bottom = false;
        self.restore_pending = false;
        self.restored_hold = false;
        self.hydrating = false;
        self.reveal = None;
    }
}
#[derive(Clone)]
pub(crate) enum MessageAction {
    Reply(String),
    React(String, String),
    Reveal(String),
}
struct OutgoingTyping {
    last_sent: Instant,
    last_edit: Instant,
    paused: bool,
    done: bool,
}
/// Reactions that arrived before their message, by (conversation, message
/// ID), each numbered so the oldest can be dropped when the map is full.
type PendingReactions = HashMap<(String, String), (u64, Vec<(String, String, bool)>)>;
/// Messages that may have reactions waiting for them.
const PENDING_REACTION_MESSAGES: usize = 256;
/// How many recent reaction states are remembered to avoid re-journaling.
const REACTION_JOURNAL_CACHE: usize = 1024;
/// Per (conversation, actor) journaling budget: a burst, refilled per minute.
const REACTION_ACTOR_BURST: f64 = 30.0;
const REACTION_ACTOR_PER_MINUTE: f64 = 30.0;
/// Whole-session ceiling, so many nicks cannot multiply the per-actor budget.
const REACTION_SESSION_BURST: f64 = 600.0;
const REACTION_SESSION_PER_MINUTE: f64 = 600.0;
/// Remembered per-actor budgets; refilled buckets are forgotten first.
const REACTION_BUDGETS: usize = 1024;
type ReactionKey = (super::identity::ConversationKey, String, String, String);
type ActorKey = (super::identity::ConversationKey, String);
struct Bucket {
    tokens: f64,
    last: Instant,
}
impl Bucket {
    fn new(burst: f64, now: Instant) -> Self {
        Self {
            tokens: burst,
            last: now,
        }
    }
    fn refill(&mut self, burst: f64, per_minute: f64, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + elapsed * per_minute / 60.0).min(burst);
        self.last = now;
    }
}
/// What may reach the permanent archive journal from incoming reactions.
/// A bounded LRU remembers the last journaled `present` value per
/// (conversation, msgid, canonical actor, emoji), so repeats and replays are
/// not journaled again; token buckets per (conversation, actor) and per
/// session bound everything else, including reactions to unknown messages
/// and endless distinct emoji. Over-budget reactions still update the live
/// UI. Forgetting an entry only costs one redundant journal line.
#[derive(Default)]
struct ReactionJournal {
    state: HashMap<ReactionKey, (bool, u64)>,
    tick: u64,
    actors: HashMap<ActorKey, Bucket>,
    session: Option<Bucket>,
}
impl ReactionJournal {
    /// True when `present` is what was last journaled for `key`.
    fn is_current(&mut self, key: &ReactionKey, present: bool) -> bool {
        self.tick += 1;
        let tick = self.tick;
        self.state.get_mut(key).is_some_and(|(last, used)| {
            *used = tick;
            *last == present
        })
    }
    /// Spends one journal write from the actor's and the session's budget.
    fn admit(&mut self, conversation: &ActorKey, now: Instant) -> bool {
        let session = self
            .session
            .get_or_insert_with(|| Bucket::new(REACTION_SESSION_BURST, now));
        session.refill(REACTION_SESSION_BURST, REACTION_SESSION_PER_MINUTE, now);
        if !self.actors.contains_key(conversation) && self.actors.len() >= REACTION_BUDGETS {
            self.actors.retain(|_, bucket| {
                bucket.refill(REACTION_ACTOR_BURST, REACTION_ACTOR_PER_MINUTE, now);
                bucket.tokens < REACTION_ACTOR_BURST
            });
            if self.actors.len() >= REACTION_BUDGETS
                && let Some(oldest) = self
                    .actors
                    .iter()
                    .min_by_key(|(_, bucket)| bucket.last)
                    .map(|(key, _)| key.clone())
            {
                self.actors.remove(&oldest);
            }
        }
        let bucket = self
            .actors
            .entry(conversation.clone())
            .or_insert_with(|| Bucket::new(REACTION_ACTOR_BURST, now));
        bucket.refill(REACTION_ACTOR_BURST, REACTION_ACTOR_PER_MINUTE, now);
        if bucket.tokens < 1.0 || session.tokens < 1.0 {
            return false;
        }
        bucket.tokens -= 1.0;
        session.tokens -= 1.0;
        true
    }
    /// Remembers a state the archive actually accepted, evicting the least
    /// recently used key when full.
    fn record(&mut self, key: ReactionKey, present: bool) {
        self.tick += 1;
        if !self.state.contains_key(&key)
            && self.state.len() >= REACTION_JOURNAL_CACHE
            && let Some(oldest) = self
                .state
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone())
        {
            self.state.remove(&oldest);
        }
        self.state.insert(key, (present, self.tick));
    }
    #[cfg(test)]
    fn len(&self) -> usize {
        self.state.len()
    }
    #[cfg(test)]
    fn get(&self, key: &ReactionKey) -> Option<bool> {
        self.state.get(key).map(|(present, _)| *present)
    }
}
#[derive(Default)]
pub(crate) struct MessageUiState {
    reaction_journal: ReactionJournal,
    typing: HashMap<(ConversationId, String), (String, Instant, bool)>,
    outgoing: HashMap<ConversationId, OutgoingTyping>,
    pending_reactions: PendingReactions,
    pending_reaction_sequence: u64,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChatKind {
    Privmsg,
    Action,
    Notice,
}
pub(crate) struct ChatSendRequest {
    pub target: ConversationId,
    pub body: String,
    pub kind: ChatKind,
    pub reply_to: Option<MessageRef>,
}
pub(crate) struct PreparedChatSend {
    id: String,
    target: ConversationId,
    network: super::identity::LogicalNetworkKey,
    generation: u64,
    wire: Vec<IrcCommand>,
    payloads: Vec<String>,
    kind: ChatKind,
    reply: Option<String>,
    sensitive: bool,
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SendError {
    Disconnected,
    ClosedConversation,
    NotJoined,
    InvalidReply,
    InvalidMessage,
    TooLong,
    SensitiveSplit,
    TooManyLines,
}
impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Disconnected => "Not connected",
            Self::ClosedConversation => "Conversation was closed",
            Self::NotJoined => "You are not joined to this channel",
            Self::InvalidReply => {
                "Reply unavailable: it needs a server message ID in this conversation"
            }
            Self::InvalidMessage => "Message contains invalid IRC characters",
            Self::TooLong => "Message cannot fit the server's limits",
            Self::SensitiveSplit => "Credential commands must fit in one IRC message",
            Self::TooManyLines => {
                "Too many lines to send as separate messages on this network; send fewer lines or share a file"
            }
        })
    }
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SendReceipt {
    Queued,
    Rejected(SendError),
}
/// Without `draft/multiline` every line is its own message, written in one
/// burst. Larger pastes risk an excess-flood disconnect, so they are refused.
pub(super) const MAX_FALLBACK_LINES: usize = 20;
pub(super) fn trim_blank_edges(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let start = lines.iter().position(|l| !l.trim().is_empty()).unwrap_or(0);
    let end = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(0, |i| i + 1);
    lines[start..end].join("\n")
}
fn tag(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace(';', "\\:")
        .replace(' ', "\\s")
        .replace('\r', "\\r")
        .replace('\n', "\\n")
}
fn split_utf8(text: &str, max: usize) -> Result<Vec<String>, SendError> {
    if max == 0 {
        return Err(SendError::TooLong);
    }
    if text.is_empty() {
        return Ok(vec![String::new()]);
    }
    let mut rest = text;
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let mut end = rest.len().min(max);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            return Err(SendError::TooLong);
        }
        parts.push(rest[..end].into());
        rest = &rest[end..];
    }
    Ok(parts)
}
impl Session {
    /// Bytes a server adds in front of our relayed PRIVMSG/NOTICE:
    /// `:nick!user@host `. Receivers get the line truncated to the limit
    /// when the text fills the client line, so chunks must leave this room.
    /// Uses our own user@host once learned (own JOIN, CHGHOST), otherwise a
    /// conservative worst case (USERLEN 10, 63-byte host), capped to a
    /// quarter of the line so a hostile NICKLEN cannot starve the budget.
    pub(crate) fn relay_prefix_reserve(&self, line_limit: usize) -> usize {
        let known = self
            .known_users
            .get(&self.network_support.canonicalize(&self.my_nick))
            .and_then(|user| Some((user.username.as_deref()?, user.hostname.as_deref()?)));
        let reserve = match known {
            Some((user, host)) => 1 + self.my_nick.len() + 1 + user.len() + 1 + host.len() + 1,
            None => {
                let nick = self
                    .network_support
                    .nick_len
                    .unwrap_or(0)
                    .max(self.my_nick.len());
                1 + nick + 1 + 10 + 1 + 63 + 1
            }
        };
        reserve.min(line_limit / 4)
    }
    pub(crate) fn live_message_reference(&self, target: &str, message: &ChatMessage) -> MessageRef {
        MessageRef {
            conversation: self.conversation_key(target),
            archive_id: Some(message.message_key.clone()),
            server_msgid: message.msgid.clone(),
            server_time: message.server_time.clone(),
        }
    }
    pub(crate) fn plan_chat_send(
        &self,
        request: &ChatSendRequest,
    ) -> Result<PreparedChatSend, SendError> {
        let target = self
            .target_name(request.target)
            .ok_or(SendError::ClosedConversation)?;
        let generation = self
            .connection
            .generation()
            .ok_or(SendError::Disconnected)?;
        if !self.is_connected() || self.connection.sender().is_none_or(|tx| tx.is_closed()) {
            return Err(SendError::Disconnected);
        }
        let normalized = request.body.replace("\r\n", "\n").replace('\r', "\n");
        if normalized.contains('\0') || normalized.trim().is_empty() {
            return Err(SendError::InvalidMessage);
        }
        // Leading/trailing blank lines are never content (Shift+Enter, Enter);
        // interior ones stay, since a multiline batch may carry them.
        let normalized = trim_blank_edges(&normalized);
        let reply = if let Some(reference) = &request.reply_to {
            if reference.conversation != self.conversation_key(target)
                || !self.enabled_caps.contains("message-tags")
            {
                return Err(SendError::InvalidReply);
            }
            Some(
                reference
                    .server_msgid
                    .clone()
                    .filter(|id| !id.is_empty() && !id.chars().any(char::is_control))
                    .ok_or(SendError::InvalidReply)?,
            )
        } else {
            None
        };
        let command = if request.kind == ChatKind::Notice {
            "NOTICE"
        } else {
            "PRIVMSG"
        };
        let full = if request.kind == ChatKind::Action {
            format!("\x01ACTION {normalized}\x01")
        } else {
            normalized.clone()
        };
        let sensitive = super::commands::service_message_contains_credentials(target, &normalized)
            || normalized
                .lines()
                .any(|line| super::commands::service_message_contains_credentials(target, line));
        let limit = self
            .network_support
            .line_len
            .unwrap_or(512)
            .saturating_sub(2)
            .max(510);
        let reply_tag = reply
            .as_ref()
            .map(|reply| format!("@+reply={} ", tag(reply)))
            .unwrap_or_default();
        // The wire line must also fit once the server prepends our prefix.
        let budget = limit.saturating_sub(self.relay_prefix_reserve(limit));
        let max = budget
            .checked_sub(format!("{command} {target} :").len())
            .ok_or(SendError::TooLong)?;
        let mut parts = Vec::new();
        for line in normalized.split('\n') {
            // An empty fallback line would be an empty PRIVMSG (ERR_NOTEXTTOSEND).
            if line.trim().is_empty() {
                continue;
            }
            if request.kind == ChatKind::Action {
                for part in split_utf8(line, max.saturating_sub(9))? {
                    parts.push(format!("\x01ACTION {part}\x01"));
                }
            } else {
                parts.extend(split_utf8(line, max)?);
            }
        }
        let mut wire = Vec::new();
        let mut payloads = parts.clone();
        let multiline = self.enabled_caps.contains("draft/multiline")
            && (parts.len() > 1 || normalized.contains('\n'))
            && self
                .network_support
                .multiline_max_bytes
                .is_none_or(|n| full.len() <= n);
        if multiline {
            let batch = format!("lf{}", super::new_profile_id());
            let overhead = format!("{command} {target} :").len();
            let mut children = Vec::new();
            for line in full.split('\n') {
                for (i, part) in split_utf8(line, budget.saturating_sub(overhead))?
                    .into_iter()
                    .enumerate()
                {
                    children.push(IrcCommand::Raw(format!(
                        "@batch={batch}{} {command} {target} :{part}",
                        if i > 0 { ";draft/multiline-concat" } else { "" }
                    )));
                }
            }
            if self
                .network_support
                .multiline_max_lines
                .is_none_or(|n| children.len() <= n)
            {
                wire.push(IrcCommand::Raw(format!(
                    "{reply_tag}BATCH +{batch} draft/multiline {target}"
                )));
                wire.extend(children);
                wire.push(IrcCommand::Batch(format!("-{batch}"), None, None));
                payloads = vec![full];
            }
        }
        if wire.is_empty() {
            if sensitive && parts.len() > 1 {
                return Err(SendError::SensitiveSplit);
            }
            if parts.len() > MAX_FALLBACK_LINES {
                return Err(SendError::TooManyLines);
            }
            wire.extend(parts.into_iter().map(|part| {
                if reply.is_some() {
                    IrcCommand::Raw(format!("{reply_tag}{command} {target} :{part}"))
                } else if request.kind == ChatKind::Notice {
                    IrcCommand::Notice(target.into(), part)
                } else {
                    IrcCommand::Privmsg(target.into(), part)
                }
            }));
        }
        if !wire.iter().all(|line| {
            Self::command_fits_limits(line, limit) && self.client_tag_is_denied(line).is_none()
        }) {
            return Err(SendError::InvalidMessage);
        }
        Ok(PreparedChatSend {
            id: super::new_profile_id(),
            target: request.target,
            network: self.logical_network_key().ok_or(SendError::Disconnected)?,
            generation,
            wire,
            payloads,
            kind: request.kind,
            reply,
            sensitive,
        })
    }
    pub(crate) fn send_chat_request(&mut self, request: &ChatSendRequest) -> SendReceipt {
        match self.plan_chat_send(request) {
            Ok(prepared) => self.enqueue_chat_send(prepared),
            Err(error) => {
                self.automation_send_failed = true;
                SendReceipt::Rejected(error)
            }
        }
    }
    pub(crate) fn enqueue_chat_send(&mut self, prepared: PreparedChatSend) -> SendReceipt {
        let receipt = self.enqueue_chat_send_inner(prepared);
        self.automation_send_failed |= matches!(receipt, SendReceipt::Rejected(_));
        receipt
    }
    fn enqueue_chat_send_inner(&mut self, prepared: PreparedChatSend) -> SendReceipt {
        let Some(target) = self.target_name(prepared.target).map(str::to_owned) else {
            return SendReceipt::Rejected(SendError::ClosedConversation);
        };
        if self.logical_network_key().as_ref() != Some(&prepared.network)
            || self.connection.generation() != Some(prepared.generation)
            || !self.is_connected()
        {
            return SendReceipt::Rejected(SendError::Disconnected);
        }
        if !self.can_send_to_target(&target) {
            return SendReceipt::Rejected(SendError::NotJoined);
        }
        if !self.send_command(IrcCommand::ClientChat {
            id: prepared.id.clone(),
            commands: prepared.wire,
        }) {
            return SendReceipt::Rejected(SendError::Disconnected);
        }
        if self.away_status.is_some() {
            self.send_command(IrcCommand::Away(None));
            self.away_status = None;
            self.auto_away_triggered = false;
            let nick = self.my_nick.clone();
            self.update_user_away_status(&nick, None);
        }
        for payload in prepared.payloads {
            let body = if prepared.kind == ChatKind::Action {
                payload
                    .strip_prefix("\x01ACTION ")
                    .and_then(|p| p.strip_suffix('\x01'))
                    .unwrap_or(&payload)
            } else {
                &payload
            };
            let mut message = if prepared.sensitive {
                ChatMessage::new_fmt(
                    &self.my_nick,
                    "<credential command sent>",
                    &self.timestamp_format,
                )
                .without_logging()
            } else if prepared.kind == ChatKind::Action {
                ChatMessage::action_fmt(&self.my_nick, body, &self.timestamp_format)
                    .with_pending_echo()
            } else {
                ChatMessage::new_fmt(&self.my_nick, body, &self.timestamp_format)
                    .with_pending_echo()
            }
            .with_reply_to(prepared.reply.clone());
            message.delivery = MessageDelivery::Queued {
                id: prepared.id.clone(),
                attempt: prepared.generation,
            };
            if prepared.kind == ChatKind::Notice {
                let mut row = if prepared.sensitive {
                    ChatMessage::system_fmt(
                        &format!("-> -{target}- <credential command sent>"),
                        &self.timestamp_format,
                    )
                    .without_logging()
                } else {
                    ChatMessage::system_fmt(
                        &format!("-> -{target}- {body}"),
                        &self.timestamp_format,
                    )
                };
                row.delivery = MessageDelivery::Queued {
                    id: prepared.id.clone(),
                    attempt: prepared.generation,
                };
                self.add_message_to_current(row);
            } else {
                self.add_message_to_channel(&target, message);
            }
        }
        SendReceipt::Queued
    }
    pub(crate) fn chat_written(&mut self, id: &str) {
        let generation = self.connection.generation();
        let echo = self.enabled_caps.contains("echo-message");
        for message in self
            .conversations
            .values_mut()
            .flat_map(|channel| channel.messages.delivery_rows_mut())
            .chain(self.server_messages.iter_mut())
        {
            if let MessageDelivery::Queued {
                id: pending,
                attempt,
            } = &message.delivery
                && pending == id
                && Some(*attempt) == generation
            {
                message.delivery = MessageDelivery::Written { attempt: *attempt };
                if !echo {
                    message.pending_echo = false;
                }
                message.presentation_revision = message.presentation_revision.wrapping_add(1);
            }
        }
    }
    pub(crate) fn mark_pending_sends_uncertain(&mut self) {
        let generation = self.connection.generation();
        for message in self
            .conversations
            .values_mut()
            .flat_map(|channel| channel.messages.delivery_rows_mut())
            .chain(self.server_messages.iter_mut())
        {
            if matches!(message.delivery, MessageDelivery::Queued { .. })
                || matches!(message.delivery,MessageDelivery::Written{attempt} if Some(attempt)==generation&&message.pending_echo)
                || (matches!(message.delivery, MessageDelivery::None) && message.pending_echo)
            {
                message.delivery = MessageDelivery::Uncertain;
                message.presentation_revision = message.presentation_revision.wrapping_add(1);
            }
            message.pending_echo = false;
        }
    }
    pub(crate) fn submit_composer(&mut self) {
        if self.input_text.trim().is_empty() {
            return;
        }
        if self.input_text.trim_start().starts_with('/') {
            self.process_input();
            if self.input_text.is_empty() {
                self.composer = ComposerState::default();
            }
            return;
        }
        let Some(target) = self.current_conversation else {
            self.process_input();
            return;
        };
        let request = ChatSendRequest {
            target,
            body: self.input_text.clone(),
            kind: ChatKind::Privmsg,
            reply_to: self.composer.reply_to.clone(),
        };
        let result = match self.send_chat_request(&request) {
            SendReceipt::Queued => Ok(()),
            SendReceipt::Rejected(error) => Err(error),
        };
        match result {
            Ok(()) => {
                if !self.draft_is_sensitive(&self.input_text)
                    && self.command_history.last() != Some(&self.input_text)
                {
                    self.command_history.push(self.input_text.clone());
                    if self.command_history.len() > 100 {
                        self.command_history.remove(0);
                    }
                }
                self.input_text.clear();
                self.composer = ComposerState::default();
                self.history_index = None;
                self.history_temp.clear();
                self.tab_completion = None;
                self.scroll_to_bottom = true;
                self.share_typing("done", true);
            }
            Err(error) => self.add_message_to_current(
                ChatMessage::system_fmt(&error.to_string(), &self.timestamp_format)
                    .without_logging(),
            ),
        }
    }
    pub(crate) fn handle_message_actions(&mut self) {
        let actions = std::mem::take(&mut self.timeline.borrow_mut().actions);
        for action in actions {
            match action {
                MessageAction::Reply(key) => {
                    if let Some(target) = self.current_target_name()
                        && let Some(message) = self
                            .conversations
                            .get(target)
                            .and_then(|c| c.messages.iter().find(|m| m.message_key == key))
                    {
                        self.composer.reply_to = Some(self.live_message_reference(target, message));
                        self.input_focus_request = true;
                    }
                }
                MessageAction::Reveal(id) => {
                    if let Some(target) = self.current_target_name() {
                        let reference = MessageRef {
                            conversation: self.conversation_key(target),
                            archive_id: None,
                            server_msgid: Some(id),
                            server_time: None,
                        };
                        self.events.push(SessionEvent::RevealMessage(reference));
                    }
                }
                MessageAction::React(key, emoji) => {
                    self.toggle_reaction(&key, &emoji);
                }
            }
        }
        let report = self.timeline.borrow_mut().visible_read.take();
        if self.view_is_active
            && self.window_focused
            && !self.timeline.borrow().restore_pending
            && !self.timeline.borrow().restored_hold
            && !self.timeline.borrow().hydrating
            && let Some(reference) = report
        {
            let previous = self.timeline.borrow().last_read.clone();
            let position = |reference: &MessageRef| {
                self.current_conversation
                    .and_then(|id| self.conversation_channel(id))
                    .and_then(|channel| channel.messages.position(reference))
            };
            let advances = previous.as_ref().is_none_or(|previous| {
                match (position(previous), position(&reference)) {
                    (Some(old), Some(new)) => new >= old,
                    (None, Some(_)) => {
                        // The old read row may have aged out of scrollback on
                        // a server without server-time. An actual latest-row
                        // viewport report still establishes forward progress.
                        self.timeline
                            .borrow()
                            .anchor
                            .as_ref()
                            .is_some_and(|anchor| anchor.at_bottom)
                            || previous
                                .server_time
                                .as_ref()
                                .zip(reference.server_time.as_ref())
                                .is_some_and(|(old, new)| new >= old)
                    }
                    _ => false,
                }
            });
            let read_position = position(&reference);
            if advances {
                self.timeline.borrow_mut().last_read = Some(reference.clone());
                if let (Some(id), Some(position)) = (self.current_conversation, read_position)
                    && let Some(channel) = self.conversations.channel_mut(id)
                {
                    channel.unread = channel.unread.min(channel.unread_rows_after(position));
                }
                self.mark_visible_reference_read(&reference);
            }
            if self
                .timeline
                .borrow()
                .anchor
                .as_ref()
                .is_some_and(|anchor| anchor.at_bottom)
            {
                self.reading_conversation = self.current_conversation;
            }
        }
    }
    fn mark_visible_reference_read(&mut self, reference: &MessageRef) {
        if !self.is_connected() || !self.enabled_caps.contains("draft/read-marker") {
            return;
        }
        let Some(timestamp) = &reference.server_time else {
            return;
        };
        let Some(target) = self.current_target_name().map(str::to_owned) else {
            return;
        };
        if self
            .conversations
            .get(&target)
            .and_then(|channel| channel.read_marker.as_deref())
            .and_then(|marker| marker.strip_prefix("timestamp="))
            .is_some_and(|previous| previous >= timestamp.as_str())
        {
            return;
        }
        let marker = format!("timestamp={timestamp}");
        if self.send_command(IrcCommand::Markread(target.clone(), Some(marker.clone())))
            && let Some(channel) = self.channel_mut(&target)
        {
            channel.read_marker = Some(marker);
        }
    }
    fn toggle_reaction(&mut self, key: &str, emoji: &str) {
        let Some(target) = self.current_target_name().map(str::to_owned) else {
            return;
        };
        let Some(message) = self
            .conversations
            .get(&target)
            .and_then(|c| c.messages.iter().find(|m| m.message_key == key))
        else {
            return;
        };
        let Some(id) = message.msgid.clone() else {
            return;
        };
        if !self.enabled_caps.contains("message-tags") {
            return;
        }
        let present = !message.reactions.iter().any(|group| {
            group.emoji == emoji
                && group
                    .actors
                    .iter()
                    .any(|actor| self.identifiers_equal(actor, &self.my_nick))
        });
        if self.send_command(IrcCommand::Raw(format!(
            "@+draft/{}={};+reply={} TAGMSG {}",
            if present { "react" } else { "unreact" },
            tag(emoji),
            tag(&id),
            target
        ))) {
            let actor = self.my_nick.clone();
            self.apply_reaction(&target, &id, &actor, emoji, present);
        }
    }
    pub(crate) fn apply_reaction(
        &mut self,
        target: &str,
        id: &str,
        actor: &str,
        emoji: &str,
        present: bool,
    ) {
        if emoji.is_empty() || emoji.len() > 128 || emoji.chars().any(char::is_control) {
            return;
        }
        let actor_key = self.network_support.canonicalize(actor);
        let mapping = self.network_support.case_mapping;
        let mut found = false;
        if let Some(channel) = self.channel_mut(target)
            && let Some(message) = channel.messages.reaction_target(id)
        {
            found = true;
            if let Some(group) = message.reactions.iter_mut().find(|g| g.emoji == emoji) {
                group
                    .actors
                    .retain(|a| mapping.canonicalize(a) != actor_key);
                if present && group.actors.len() < 256 {
                    group.actors.push(actor.into());
                }
            } else if present && message.reactions.len() < 64 {
                message.reactions.push(ReactionGroup {
                    emoji: emoji.into(),
                    actors: vec![actor.into()],
                });
            }
            message.reactions.retain(|g| !g.actors.is_empty());
            message.presentation_revision = message.presentation_revision.wrapping_add(1);
        }
        if !found {
            let key = (self.network_support.canonicalize(target), id.into());
            let state = &mut self.message_ui;
            // Messages that never come must not keep later reactions out
            // (#448).
            if state.pending_reactions.len() >= PENDING_REACTION_MESSAGES
                && !state.pending_reactions.contains_key(&key)
                && let Some(oldest) = state
                    .pending_reactions
                    .iter()
                    .min_by_key(|(_, (sequence, _))| *sequence)
                    .map(|(key, _)| key.clone())
            {
                state.pending_reactions.remove(&oldest);
            }
            state.pending_reaction_sequence += 1;
            let sequence = state.pending_reaction_sequence;
            let (_, pending) = state
                .pending_reactions
                .entry(key)
                .or_insert_with(|| (sequence, Vec::new()));
            if pending.len() < 128 {
                pending.push((actor.into(), emoji.into(), present));
            }
        }
        if self.logging_enabled
            && let Some(archive) = &self.archive_client
        {
            let conversation = self.conversation_key(target);
            let key = (
                conversation.clone(),
                id.to_string(),
                actor_key.clone(),
                emoji.to_string(),
            );
            let journal = &mut self.message_ui.reaction_journal;
            if !journal.is_current(&key, present)
                && journal.admit(&(conversation.clone(), actor_key.clone()), Instant::now())
                && archive.reaction(conversation, id.into(), actor_key, emoji.into(), present)
            {
                journal.record(key, present);
            }
        }
    }
    pub(crate) fn apply_pending_reactions(&mut self, target: &str, id: &str) {
        // Every row of a history page asks; almost always nothing waits.
        if self.message_ui.pending_reactions.is_empty() {
            return;
        }
        if let Some((_, events)) = self
            .message_ui
            .pending_reactions
            .remove(&(self.network_support.canonicalize(target), id.into()))
        {
            for (actor, emoji, present) in events {
                self.apply_reaction(target, id, &actor, &emoji, present);
            }
        }
    }
    pub(crate) fn observe_tagmsg(&mut self, message: &IrcMessage, target: &str, historical: bool) {
        let Some(sender) = message.get_sender_nick() else {
            return;
        };
        if self.is_ignored(&sender, message.prefix.as_deref()) {
            return;
        }
        let target = self.strip_status_prefix(target);
        let target =
            if !self.is_channel_name(target) && self.identifiers_equal(target, &self.my_nick) {
                sender.clone()
            } else {
                target.into()
            };
        if let Some(id) = message.get_reply() {
            if let Some(emoji) = message.get_tag("+draft/react") {
                self.apply_reaction(&target, &id, &sender, &emoji, true);
            }
            if let Some(emoji) = message.get_tag("+draft/unreact") {
                self.apply_reaction(&target, &id, &sender, &emoji, false);
            }
        }
        if historical
            || !self.attention.show_typing
            || self.identifiers_equal(&sender, &self.my_nick)
        {
            return;
        }
        if let Some(state) = message.get_tag("+typing")
            && let Some(id) = self.id_for_target(&target)
        {
            let key = (id, self.network_support.canonicalize(&sender));
            match state.as_str() {
                "active" | "paused" if self.message_ui.typing.len() < 500 => {
                    let seconds = if state == "active" { 6 } else { 30 };
                    self.message_ui.typing.insert(
                        key,
                        (
                            sender,
                            Instant::now() + Duration::from_secs(seconds),
                            state == "paused",
                        ),
                    );
                }
                "done" => {
                    self.message_ui.typing.remove(&key);
                }
                _ => {}
            }
        }
    }
    pub(crate) fn typing_label(&self) -> String {
        let now = Instant::now();
        let names: Vec<_> = self
            .message_ui
            .typing
            .iter()
            .filter(|((id, _), (_, until, _))| {
                Some(*id) == self.current_conversation && *until > now
            })
            .map(|(_, (nick, _, paused))| {
                if *paused {
                    format!("{nick} (paused)")
                } else {
                    nick.clone()
                }
            })
            .take(4)
            .collect();
        if names.is_empty() {
            String::new()
        } else {
            format!(
                "{} {} typing…",
                names.join(", "),
                if names.len() == 1 { "is" } else { "are" }
            )
        }
    }
    pub(crate) fn expire_typing(&mut self) {
        self.message_ui
            .typing
            .retain(|_, (_, until, _)| *until > Instant::now());
        let now = Instant::now();
        let due: Vec<_> = self
            .message_ui
            .outgoing
            .iter()
            .filter_map(|(id, state)| {
                if now.duration_since(state.last_sent) < Duration::from_secs(3) {
                    return None;
                }
                if state.done || now.duration_since(state.last_edit) >= Duration::from_secs(30) {
                    Some((*id, "done"))
                } else if !state.paused
                    && now.duration_since(state.last_edit) >= Duration::from_secs(3)
                {
                    Some((*id, "paused"))
                } else {
                    None
                }
            })
            .collect();
        for (id, state) in due {
            if !self.attention.share_typing || !self.is_connected() {
                self.message_ui.outgoing.remove(&id);
                continue;
            }
            if let Some(target) = self.target_name(id).map(str::to_owned) {
                let Some(command) = self.typing_command(state, &target) else {
                    self.message_ui.outgoing.remove(&id);
                    continue;
                };
                if self.send_command(command) {
                    if state == "done" {
                        self.message_ui.outgoing.remove(&id);
                    } else if let Some(outgoing) = self.message_ui.outgoing.get_mut(&id) {
                        outgoing.last_sent = now;
                        outgoing.paused = true;
                    }
                }
            } else {
                self.message_ui.outgoing.remove(&id);
            }
        }
    }
    pub(crate) fn forget_typing_nick(&mut self, sender: &str) {
        let key = self.network_support.canonicalize(sender);
        self.message_ui.typing.retain(|(_, nick), _| nick != &key);
    }
    pub(crate) fn clear_typing_sender(&mut self, target: &str, sender: &str) {
        if let Some(id) = self.id_for_target(target) {
            self.message_ui
                .typing
                .remove(&(id, self.network_support.canonicalize(sender)));
        }
    }
    /// The ambient typing TAGMSG, or `None` when the server's CLIENTTAGDENY
    /// blocks `+typing`: automatic state is dropped silently instead of
    /// posting a "not sent" notice on every keystroke.
    fn typing_command(&self, state: &str, target: &str) -> Option<IrcCommand> {
        let command = IrcCommand::Raw(format!("@+typing={state} TAGMSG {target}"));
        self.client_tag_is_denied(&command)
            .is_none()
            .then_some(command)
    }
    pub(crate) fn share_typing(&mut self, state: &str, done: bool) {
        if !self.attention.share_typing
            || !self.enabled_caps.contains("message-tags")
            || !self.is_connected()
        {
            return;
        }
        let Some(id) = self.current_conversation else {
            return;
        };
        let done = done || self.input_text.starts_with('/');
        let now = Instant::now();
        if let Some(outgoing) = self.message_ui.outgoing.get_mut(&id) {
            if done {
                outgoing.done = true;
            } else {
                outgoing.last_edit = now;
                outgoing.done = false;
            }
            if outgoing.last_sent.elapsed() < Duration::from_secs(3) {
                return;
            }
        } else if done {
            return;
        }
        let state = if done { "done" } else { state };
        if let Some(target) = self.target_name(id).map(str::to_owned)
            && let Some(command) = self.typing_command(state, &target)
            && self.send_command(command)
        {
            if done {
                self.message_ui.outgoing.remove(&id);
            } else {
                self.message_ui.outgoing.insert(
                    id,
                    OutgoingTyping {
                        last_sent: now,
                        last_edit: now,
                        paused: state == "paused",
                        done: false,
                    },
                );
            }
        }
    }
}
#[cfg(unix)]
fn reap_notification_child(mut child: std::process::Child) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let _ = child.wait();
    })
}
#[cfg(not(test))]
pub(crate) fn play_notification_sound() {
    #[cfg(target_os = "windows")]
    unsafe {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBeep(kind: u32) -> i32;
        }
        MessageBeep(0x40);
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("osascript")
            .args(["-e", "beep 1"])
            .spawn()
            .map(reap_notification_child);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("canberra-gtk-play")
            .args(["-i", "message-new-instant"])
            .spawn()
            .map(reap_notification_child);
    }
}
#[cfg(test)]
pub(crate) fn play_notification_sound() {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::{Channel, Settings};
    use tokio::sync::mpsc;
    #[cfg(unix)]
    #[test]
    fn completed_notification_command_is_reaped_without_blocking_the_gui() {
        let child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        reap_notification_child(child).join().unwrap();
        let mut status = 0;
        assert_eq!(
            unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }
    fn session() -> (Session, mpsc::UnboundedReceiver<IrcCommand>, ConversationId) {
        let mut session = Session::with_settings(Settings {
            nickname: "me".into(),
            server_host: "irc.example".into(),
            logging_enabled: false,
            logging_load_history: false,
            ..Settings::default()
        });
        assert!(session.start_session_from_form());
        let (tx, rx) = mpsc::unbounded_channel();
        session.test_set_sender(tx);
        session.test_set_connected(true);
        let mut channel = Channel::new();
        channel.joined = true;
        session.conversations.insert("#room".into(), channel);
        let id = session.id_for_target("#room").unwrap();
        session.current_conversation = Some(id);
        session.enabled_caps.insert("message-tags".into());
        (session, rx, id)
    }
    fn reply(session: &Session) -> MessageRef {
        MessageRef {
            conversation: session.conversation_key("#room"),
            archive_id: None,
            server_msgid: Some("parent; id".into()),
            server_time: None,
        }
    }
    fn request(session: &Session, id: ConversationId, body: &str) -> ChatSendRequest {
        ChatSendRequest {
            target: id,
            body: body.into(),
            kind: ChatKind::Privmsg,
            reply_to: Some(reply(session)),
        }
    }
    #[test]
    fn leading_whitespace_does_not_send_a_service_login_command_to_the_channel() {
        let (mut session, mut rx, _) = session();
        session.input_text = "  /msg NickServ IDENTIFY synthetic-secret".into();
        session.submit_composer();
        let commands = crate::gui::flatten_test_commands(rx.try_recv().unwrap());
        assert!(
            matches!(commands.as_slice(), [IrcCommand::Privmsg(target, body)]
            if target == "NickServ" && body == "IDENTIFY synthetic-secret")
        );
        assert!(
            session.conversations["#room"]
                .messages
                .iter()
                .all(|row| !row.content.contains("synthetic-secret"))
        );
    }

    #[test]
    fn composer_preserves_indented_chat_and_the_literal_slash_escape() {
        for (input, expected) in [
            ("  indented chat", "  indented chat"),
            ("  //literal", "/literal"),
        ] {
            let (mut session, mut rx, _) = session();
            session.input_text = input.into();
            session.submit_composer();
            let commands = crate::gui::flatten_test_commands(rx.try_recv().unwrap());
            assert!(
                matches!(commands.as_slice(), [IrcCommand::Privmsg(target, body)]
                if target == "#room" && body == expected)
            );
        }
    }

    #[test]
    fn multiline_reply_tags_only_opening_batch_and_enqueues_atomically() {
        let (mut session, mut rx, id) = session();
        session.enabled_caps.insert("draft/multiline".into());
        let plan = session
            .plan_chat_send(&request(&session, id, "one\ntwo 😀"))
            .unwrap();
        assert_eq!(plan.payloads, ["one\ntwo 😀"]);
        assert!(
            plan.wire[0]
                .to_string()
                .starts_with("@+reply=parent\\:\\sid BATCH +")
        );
        assert!(
            plan.wire[1..]
                .iter()
                .all(|line| !line.to_string().contains("+reply="))
        );
        assert_eq!(session.enqueue_chat_send(plan), SendReceipt::Queued);
        assert!(
            matches!(rx.try_recv(),Ok(IrcCommand::ClientChat{commands:lines,..})if lines.len()==4)
        );
        assert!(rx.try_recv().is_err());
        assert_eq!(
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap()
                .reply_to
                .as_deref(),
            Some("parent; id")
        );
    }
    #[test]
    fn fallback_utf8_fragments_each_carry_reply() {
        let (session, _rx, id) = session();
        let text = "🦀".repeat(300);
        let plan = session
            .plan_chat_send(&request(&session, id, &text))
            .unwrap();
        assert!(plan.wire.len() > 1);
        assert!(
            plan.wire
                .iter()
                .all(|command| command.to_string().starts_with("@+reply=")
                    && Session::command_fits_limits(command, 510))
        );
        assert_eq!(plan.payloads.concat(), text);
    }
    /// Length of the line other users receive for one of our wire commands:
    /// the server prepends `:nick!user@host ` and the whole line, with its
    /// CRLF, must still fit 512 bytes. Client-only tags are not relayed here.
    fn relayed_len(command: &IrcCommand, prefix: &str) -> usize {
        let line = command.to_string();
        let line = match line.strip_prefix('@') {
            Some(tagged) => tagged.split_once(' ').unwrap().1.to_string(),
            None => line,
        };
        format!(":{prefix} {line}\r\n").len()
    }
    #[test]
    fn fallback_chunks_leave_room_for_the_relayed_prefix() {
        let (mut session, _rx, id) = session();
        // Unknown own user@host: the conservative worst case applies.
        let worst = "me!abcdefghij@".to_string() + &"h".repeat(63);
        let text = "a".repeat(1500);
        let plan = session
            .plan_chat_send(&ChatSendRequest {
                target: id,
                body: text.clone(),
                kind: ChatKind::Privmsg,
                reply_to: None,
            })
            .unwrap();
        assert_eq!(plan.payloads.concat(), text);
        for command in &plan.wire {
            assert!(relayed_len(command, &worst) <= 512, "{command}");
        }
        // A short single line that used to fill the client line still fits.
        let plan = session
            .plan_chat_send(&ChatSendRequest {
                target: id,
                body: "b".repeat(480),
                kind: ChatKind::Privmsg,
                reply_to: None,
            })
            .unwrap();
        assert!(plan.wire.len() > 1);
        for command in &plan.wire {
            assert!(relayed_len(command, &worst) <= 512, "{command}");
        }
        // A known, short hostmask reserves only what it needs.
        session.update_user_identity(
            "me",
            Some(Some("~me".into())),
            Some(Some("h.example".into())),
            None,
            None,
            None,
            None,
            None,
        );
        let plan = session
            .plan_chat_send(&ChatSendRequest {
                target: id,
                body: "c".repeat(400),
                kind: ChatKind::Privmsg,
                reply_to: None,
            })
            .unwrap();
        assert_eq!(plan.wire.len(), 1);
        let plan = session
            .plan_chat_send(&ChatSendRequest {
                target: id,
                body: "c".repeat(1500),
                kind: ChatKind::Notice,
                reply_to: None,
            })
            .unwrap();
        for command in &plan.wire {
            assert!(relayed_len(command, "me!~me@h.example") <= 512, "{command}");
        }
        // Chunks use the room a known hostmask leaves, not the worst case.
        assert!(relayed_len(&plan.wire[0], "me!~me@h.example") >= 500);
    }
    #[test]
    fn action_and_multiline_children_leave_room_for_the_relayed_prefix() {
        let (mut session, _rx, id) = session();
        let worst = "me!abcdefghij@".to_string() + &"h".repeat(63);
        let action = "🦀".repeat(300);
        let plan = session
            .plan_chat_send(&ChatSendRequest {
                target: id,
                body: action.clone(),
                kind: ChatKind::Action,
                reply_to: None,
            })
            .unwrap();
        for command in &plan.wire {
            assert!(relayed_len(command, &worst) <= 512, "{command}");
        }
        session.enabled_caps.insert("draft/multiline".into());
        let text = format!("{}\n{}", "x".repeat(900), "y".repeat(30));
        let plan = session
            .plan_chat_send(&ChatSendRequest {
                target: id,
                body: text.clone(),
                kind: ChatKind::Privmsg,
                reply_to: None,
            })
            .unwrap();
        assert_eq!(plan.payloads, [text]);
        assert!(plan.wire.len() > 4);
        for command in &plan.wire {
            assert!(relayed_len(command, &worst) <= 512, "{command}");
        }
    }
    #[test]
    fn legacy_text_send_leaves_room_for_the_relayed_prefix() {
        let (mut session, mut rx, _) = session();
        let worst = "me!abcdefghij@".to_string() + &"h".repeat(63);
        assert!(
            session
                .send_privmsg_text("#room", &"z".repeat(1200))
                .complete
        );
        let mut seen = 0;
        while let Ok(sent) = rx.try_recv() {
            for command in crate::gui::flatten_test_commands(sent) {
                seen += 1;
                assert!(relayed_len(&command, &worst) <= 512, "{command}");
            }
        }
        assert!(seen >= 3);
        session.enabled_caps.insert("draft/multiline".into());
        assert!(
            session
                .send_privmsg_text("#room", &"z".repeat(1200))
                .complete
        );
        while let Ok(sent) = rx.try_recv() {
            for command in crate::gui::flatten_test_commands(sent) {
                assert!(relayed_len(&command, &worst) <= 512, "{command}");
            }
        }
    }
    fn plain(id: ConversationId, body: &str, kind: ChatKind) -> ChatSendRequest {
        ChatSendRequest {
            target: id,
            body: body.into(),
            kind,
            reply_to: None,
        }
    }
    #[test]
    fn blank_lines_are_not_sent_as_empty_messages_without_multiline() {
        let (session, _rx, id) = session();
        for (body, expected) in [
            ("hello\n", vec!["hello"]),
            ("\nhello", vec!["hello"]),
            ("a\n\nb", vec!["a", "b"]),
            ("  indented\n   \nnext\n", vec!["  indented", "next"]),
        ] {
            let plan = session
                .plan_chat_send(&plain(id, body, ChatKind::Privmsg))
                .unwrap();
            assert_eq!(plan.payloads, expected, "{body:?}");
            assert_eq!(plan.wire.len(), expected.len(), "{body:?}");
            assert!(plan.wire.iter().all(|c| !c.to_string().ends_with(" :")));
        }
        let plan = session
            .plan_chat_send(&plain(id, "waves\n\n", ChatKind::Action))
            .unwrap();
        assert_eq!(plan.payloads, ["\x01ACTION waves\x01"]);
        assert!(matches!(
            session.plan_chat_send(&plain(id, "\n\n  \n", ChatKind::Privmsg)),
            Err(SendError::InvalidMessage)
        ));
    }
    #[test]
    fn multiline_batch_keeps_interior_blank_lines_but_drops_edge_ones() {
        let (mut session, _rx, id) = session();
        session.enabled_caps.insert("draft/multiline".into());
        let plan = session
            .plan_chat_send(&plain(id, "\na\n\nb\n\n", ChatKind::Privmsg))
            .unwrap();
        assert_eq!(plan.payloads, ["a\n\nb"]);
        let children: Vec<String> = plan.wire.iter().map(|c| c.to_string()).collect();
        assert_eq!(children.len(), 5, "{children:?}");
        assert!(children[1].ends_with("PRIVMSG #room :a"));
        assert!(children[2].ends_with("PRIVMSG #room :"));
        assert!(children[3].ends_with("PRIVMSG #room :b"));
        // A single line plus a trailing newline needs no batch at all.
        let plan = session
            .plan_chat_send(&plain(id, "solo\n", ChatKind::Privmsg))
            .unwrap();
        assert_eq!(plan.payloads, ["solo"]);
        assert_eq!(plan.wire.len(), 1);
    }
    #[test]
    fn large_paste_without_multiline_is_rejected_and_keeps_the_draft() {
        let (mut session, mut rx, id) = session();
        let few = (0..MAX_FALLBACK_LINES)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            session
                .plan_chat_send(&plain(id, &few, ChatKind::Privmsg))
                .unwrap()
                .wire
                .len(),
            MAX_FALLBACK_LINES
        );
        let many = (0..=MAX_FALLBACK_LINES)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(matches!(
            session.plan_chat_send(&plain(id, &many, ChatKind::Privmsg)),
            Err(SendError::TooManyLines)
        ));
        // Blank lines do not count towards the cap.
        let spaced = many.replace('\n', "\n\n");
        assert!(matches!(
            session.plan_chat_send(&plain(id, &spaced, ChatKind::Privmsg)),
            Err(SendError::TooManyLines)
        ));
        session.input_text = many.clone();
        session.submit_composer();
        assert_eq!(session.input_text, many);
        assert!(rx.try_recv().is_err());
        // Multiline fallback over the server's line cap is bounded as well.
        session.enabled_caps.insert("draft/multiline".into());
        session.network_support.multiline_max_lines = Some(5);
        assert!(matches!(
            session.plan_chat_send(&plain(id, &many, ChatKind::Privmsg)),
            Err(SendError::TooManyLines)
        ));
        session.network_support.multiline_max_lines = None;
        assert!(
            session
                .plan_chat_send(&plain(id, &many, ChatKind::Privmsg))
                .is_ok()
        );
    }
    #[test]
    fn invalid_last_line_never_enters_queue() {
        let (session, mut rx, id) = session();
        assert!(matches!(
            session.plan_chat_send(&request(&session, id, "good\nbad\0")),
            Err(SendError::InvalidMessage)
        ));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn rejected_composer_send_preserves_draft_reply_and_nonce() {
        let (mut session, rx, id) = session();
        drop(rx);
        session.input_text = "keep me\nand me".into();
        session.composer.reply_to = Some(reply(&session));
        let nonce = session.composer.nonce.clone();
        session.submit_composer();
        assert_eq!(session.input_text, "keep me\nand me");
        assert!(session.composer.reply_to.is_some());
        assert_eq!(nonce, session.composer.nonce);
        assert!(
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .iter()
                .all(|message| message.is_system)
        );
    }
    #[test]
    fn closed_owner_cannot_enqueue_into_same_named_replacement() {
        let (mut session, mut rx, id) = session();
        let plan = session
            .plan_chat_send(&request(&session, id, "hello"))
            .unwrap();
        session.conversations.remove("#room");
        session.conversations.insert("#room".into(), Channel::new());
        assert_ne!(session.id_for_target("#room"), Some(id));
        assert_eq!(
            session.enqueue_chat_send(plan),
            SendReceipt::Rejected(SendError::ClosedConversation)
        );
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn cross_conversation_reply_is_rejected() {
        let (session, mut rx, id) = session();
        let mut request = request(&session, id, "hello");
        request.reply_to.as_mut().unwrap().conversation.target = "#elsewhere".into();
        assert!(matches!(
            session.plan_chat_send(&request),
            Err(SendError::InvalidReply)
        ));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn reaction_echo_is_idempotent_and_unreact_removes_actor() {
        let (mut session, _, id) = session();
        session.add_message_to_channel(
            "#room",
            ChatMessage::new_fmt("alice", "parent", "short").with_irc_metadata(
                None,
                Some("m1".into()),
                None,
            ),
        );
        for _ in 0..2 {
            session.apply_reaction("#room", "m1", "Alice", "👍", true);
        }
        let message = session
            .conversation_channel(id)
            .unwrap()
            .messages
            .back()
            .unwrap();
        assert_eq!(message.reactions[0].actors, ["Alice"]);
        session.apply_reaction("#room", "m1", "ALICE", "👍", false);
        assert!(
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap()
                .reactions
                .is_empty()
        );
    }
    fn logging_session(
        capacity: usize,
    ) -> (Session, crate::gui::archive::TestSink, ConversationId) {
        let (mut sess, _, id) = session();
        let (client, sink) = crate::gui::archive::ArchiveClient::test_sink(capacity);
        sess.logging_enabled = true;
        sess.archive_client = Some(client);
        (sess, sink, id)
    }
    #[test]
    fn repeated_reactions_are_journaled_once_per_state_change() {
        let (mut sess, sink, _) = logging_session(4096);
        // Unknown message ids are journaled too (late upserts), but only once.
        for _ in 0..50 {
            sess.apply_reaction("#room", "unknown", "Mal", "x", true);
            sess.apply_reaction("#room", "unknown", "mal", "x", true);
        }
        assert_eq!(sink.queued(), 1);
        assert_eq!(sess.message_ui.reaction_journal.len(), 1);
        // A real state change is journaled again, then deduplicated.
        sess.apply_reaction("#room", "unknown", "mal", "x", false);
        sess.apply_reaction("#room", "unknown", "mal", "x", false);
        sess.apply_reaction("#room", "unknown", "mal", "x", true);
        assert_eq!(sink.queued(), 2);
        // Without a logging archive nothing is tracked.
        let (mut quiet, _, _) = session();
        quiet.apply_reaction("#room", "unknown", "mal", "x", true);
        assert_eq!(quiet.message_ui.reaction_journal.len(), 0);
    }
    #[test]
    fn one_actor_cannot_journal_more_than_its_budget() {
        let (mut sess, sink, id) = logging_session(4096);
        let started = Instant::now();
        // Distinct emoji and distinct unknown msgids are all new keys.
        for i in 0..200 {
            sess.apply_reaction("#room", "unknown", "mal", &format!("e{i}"), true);
            sess.apply_reaction("#room", &format!("m{i}"), "MAL", "x", true);
        }
        let journaled = sink.queued();
        // The burst, plus whatever the bucket refilled while a slow machine
        // ran the loop.
        let refilled = (started.elapsed().as_secs_f64() * REACTION_ACTOR_PER_MINUTE / 60.0).ceil();
        assert!(
            (30..=31 + refilled as usize).contains(&journaled),
            "only the burst is journaled: {journaled}"
        );
        // The live view is unaffected by the budget.
        sess.add_message_to_channel(
            "#room",
            ChatMessage::new_fmt("bob", "parent", "short").with_irc_metadata(
                None,
                Some("live".into()),
                None,
            ),
        );
        sink.queued(); // the parent message's own journal record
        sess.apply_reaction("#room", "live", "mal", "🎉", true);
        assert_eq!(sink.queued(), 0);
        let message = sess
            .conversation_channel(id)
            .unwrap()
            .messages
            .back()
            .unwrap();
        assert_eq!(message.reactions[0].actors, ["mal"]);
        // Another actor has its own budget; the budget refills with time.
        sess.apply_reaction("#room", "unknown", "eve", "x", true);
        assert_eq!(sink.queued(), 1);
        let actor = (sess.conversation_key("#room"), "mal".to_string());
        let journal = &mut sess.message_ui.reaction_journal;
        let now = Instant::now();
        // Spend anything refilled while the test ran, then the bucket is empty
        // at this instant and full again two minutes later.
        while journal.admit(&actor, now) {}
        assert!(!journal.admit(&actor, now));
        assert!(journal.admit(&actor, now + Duration::from_secs(120)));
    }
    #[test]
    fn many_actors_cannot_multiply_the_session_budget_or_budget_memory() {
        let (mut sess, sink, _) = logging_session(8192);
        let started = Instant::now();
        for i in 0..2000 {
            sess.apply_reaction("#room", "unknown", &format!("nick{i}"), "x", true);
        }
        let journaled = sink.queued();
        // The session burst, plus whatever refilled while the loop ran.
        let refilled =
            (started.elapsed().as_secs_f64() * REACTION_SESSION_PER_MINUTE / 60.0).ceil();
        assert!(journaled <= 601 + refilled as usize, "{journaled}");
        assert!(sess.message_ui.reaction_journal.actors.len() <= REACTION_BUDGETS);
    }
    #[test]
    fn a_dropped_submit_is_not_remembered_as_journaled() {
        let (mut sess, sink, _) = logging_session(1);
        sess.apply_reaction("#room", "unknown", "mal", "a", true);
        // The queue (capacity 1) is now full: this reaction is dropped.
        sess.apply_reaction("#room", "unknown", "mal", "b", true);
        assert_eq!(sess.message_ui.reaction_journal.len(), 1);
        assert_eq!(sink.queued(), 1);
        // Once there is room, replaying the dropped reaction is journaled.
        sess.apply_reaction("#room", "unknown", "mal", "b", true);
        assert_eq!(sess.message_ui.reaction_journal.len(), 2);
        assert_eq!(sink.queued(), 1);
        // A client with no queue at all caches nothing.
        sess.archive_client = Some(crate::gui::archive::ArchiveClient::default());
        sess.apply_reaction("#room", "unknown", "mal", "c", true);
        assert_eq!(sess.message_ui.reaction_journal.len(), 2);
    }
    #[test]
    fn reaction_cache_evicts_the_least_recently_used_key() {
        let mut journal = ReactionJournal::default();
        let network = {
            let (sess, _, _) = session();
            sess.conversation_key("#room")
        };
        let key = |i: usize| {
            (
                network.clone(),
                "m".to_string(),
                "a".to_string(),
                i.to_string(),
            )
        };
        for i in 0..REACTION_JOURNAL_CACHE {
            journal.record(key(i), true);
        }
        // Using key 0 keeps it; the next insert evicts key 1 instead.
        assert!(journal.is_current(&key(0), true));
        journal.record(key(REACTION_JOURNAL_CACHE), true);
        assert_eq!(journal.len(), REACTION_JOURNAL_CACHE);
        assert_eq!(journal.get(&key(0)), Some(true));
        assert_eq!(journal.get(&key(1)), None);
        // Cycling through more keys than fit does not evict a hot key.
        for i in 0..REACTION_JOURNAL_CACHE * 2 {
            assert!(journal.is_current(&key(0), true));
            journal.record(key(10_000 + i), true);
        }
        assert_eq!(journal.get(&key(0)), Some(true));
        assert_eq!(journal.len(), REACTION_JOURNAL_CACHE);
    }
    #[test]
    fn early_reactions_attach_when_parent_arrives() {
        let (mut session, _, id) = session();
        session.apply_reaction("#room", "future", "alice", "🎉", true);
        session.add_message_to_channel(
            "#room",
            ChatMessage::new_fmt("bob", "parent", "short").with_irc_metadata(
                None,
                Some("future".into()),
                None,
            ),
        );
        assert_eq!(
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap()
                .reactions[0]
                .emoji,
            "🎉"
        );
    }
    #[test]
    fn reply_preview_updates_for_late_parent_and_redaction() {
        let (mut session, _, id) = session();
        session.add_message_to_channel(
            "#room",
            ChatMessage::new_fmt("bob", "reply", "short").with_reply_to(Some("late".into())),
        );
        assert!(
            session.conversation_channel(id).unwrap().messages[0]
                .reply_preview
                .is_none()
        );
        session.add_message_to_channel(
            "#room",
            ChatMessage::new_fmt("alice", "original", "short").with_irc_metadata(
                None,
                Some("late".into()),
                None,
            ),
        );
        assert_eq!(
            session.conversation_channel(id).unwrap().messages[0]
                .reply_preview
                .as_deref(),
            Some("alice: original")
        );
        session
            .handle_incoming_message(IrcMessage::parse(":srv REDACT #room late :removed").unwrap());
        assert!(
            session.conversation_channel(id).unwrap().messages[0]
                .reply_preview
                .is_none()
        );
    }
    #[test]
    fn typing_is_ephemeral_historical_silent_and_sharing_opt_in() {
        let (mut session, mut rx, _) = session();
        let typing = IrcMessage::parse("@+typing=active :alice!u@h TAGMSG #room").unwrap();
        session.observe_tagmsg(&typing, "#room", true);
        assert!(session.typing_label().is_empty());
        session.observe_tagmsg(&typing, "#room", false);
        assert_eq!(session.typing_label(), "alice is typing…");
        session
            .message_ui
            .typing
            .values_mut()
            .for_each(|(_, until, _)| *until = Instant::now() - Duration::from_secs(1));
        session.expire_typing();
        assert!(session.typing_label().is_empty());
        session.input_text = "draft".into();
        session.share_typing("active", false);
        assert!(rx.try_recv().is_err());
        assert!(
            session
                .conversations
                .get("#room")
                .unwrap()
                .messages
                .is_empty()
        );
    }
    #[test]
    fn echo_updates_waiting_replies_and_duplicate_echo_does_not_claim_another_send() {
        let (mut session, _rx, id) = session();
        session.enabled_caps.insert("echo-message".into());
        for _ in 0..2 {
            session.add_message_to_channel(
                "#room",
                ChatMessage::new_fmt("me", "hello", "short").with_pending_echo(),
            );
        }
        session.add_message_to_channel(
            "#room",
            ChatMessage::new_fmt("bob", "reply", "short").with_reply_to(Some("first".into())),
        );
        for _ in 0..2 {
            session.handle_incoming_message(
                IrcMessage::parse("@msgid=first :me!u@h PRIVMSG #room :hello").unwrap(),
            );
        }
        let rows = &session.conversation_channel(id).unwrap().messages;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].reply_preview.as_deref(), Some("me: hello"));
        assert!(rows[1].pending_echo && rows[1].msgid.is_none());
    }

    #[test]
    fn redacting_only_unread_rows_decrements_the_badge() {
        let (mut session, _rx, id) = session();
        session.window_focused = false;
        session.handle_incoming_message(
            IrcMessage::parse("@msgid=old :bob!u@h PRIVMSG #room :already read").unwrap(),
        );
        session.conversations.channel_mut(id).unwrap().unread = 0;
        for line in [
            "@msgid=new :bob!u@h PRIVMSG #room :me, hello",
            ":bob!u@h REDACT #room old",
            ":bob!u@h REDACT #room missing",
        ] {
            session.handle_incoming_message(IrcMessage::parse(line).unwrap());
        }
        assert_eq!(session.conversation_channel(id).unwrap().unread, 1);
        session.handle_incoming_message(IrcMessage::parse(":bob!u@h REDACT #room new").unwrap());
        let channel = session.conversation_channel(id).unwrap();
        assert_eq!(channel.unread, 0);
        assert_eq!(channel.first_unread_index(), None);
        assert_eq!(channel.unread_mentions(), 0);
    }

    /// Run with `cargo test --locked timed_irc_bursts -- --ignored --nocapture`.
    /// Measure the real incoming-message path with a full, rolling buffer.
    #[test]
    #[ignore = "local benchmark, wall time depends on build and machine"]
    fn timed_irc_bursts() {
        for tagged in [false, true] {
            let (mut session, _rx, id) = session();
            session.window_focused = false;
            session.max_scrollback = 1000;
            let mut next = 0;
            let mut burst = |size| {
                let start = Instant::now();
                for _ in 0..size {
                    next += 1;
                    let tags = if tagged {
                        format!("@msgid=id{next} ")
                    } else {
                        String::new()
                    };
                    let line = format!(
                        "{tags}:bob!u@h PRIVMSG #room :Update {next} for the release checklist."
                    );
                    session.handle_incoming_message(IrcMessage::parse(&line).unwrap());
                }
                start.elapsed()
            };
            burst(1000);
            let mut samples = [burst(200), burst(200), burst(200)];
            samples.sort();
            eprintln!("200 messages, tagged={tagged}, median {:?}", samples[1]);
            let channel = session.conversation_channel(id).unwrap();
            assert_eq!(channel.messages.len(), 1000);
            assert_eq!(channel.unread, 1600);
            assert!(
                channel
                    .messages
                    .back()
                    .unwrap()
                    .content
                    .starts_with("Update 1600 ")
            );
        }
    }

    #[test]
    fn stable_message_key_survives_authoritative_echo() {
        let (mut session, _, id) = session();
        session.enabled_caps.insert("echo-message".into());
        let row = ChatMessage::new_fmt("me", "hello", "short").with_pending_echo();
        let key = row.message_key.clone();
        session.add_message_to_channel("#room", row);
        session.handle_incoming_message(
            IrcMessage::parse(
                "@msgid=server-id;time=2026-11-15T00:00:00.000Z :me!u@h PRIVMSG #room :hello",
            )
            .unwrap(),
        );
        let messages = &session.conversation_channel(id).unwrap().messages;
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].message_key, key);
        assert_eq!(messages[0].msgid.as_deref(), Some("server-id"));
    }
    #[test]
    fn account_status_uses_confirmed_self_events_only() {
        use crate::irc::client::AuthenticationStatus;
        let (mut session, _, _) = session();
        session.handle_incoming_message(
            IrcMessage::parse(":NickServ!service@host NOTICE me :You are now identified as fake")
                .unwrap(),
        );
        assert!(!matches!(
            session.connection_status.authentication,
            AuthenticationStatus::LoggedIn { .. }
        ));
        session.handle_incoming_message(
            IrcMessage::parse(":srv 900 me me!u@h confirmed :Logged in").unwrap(),
        );
        assert_eq!(
            session.connection_status.authentication,
            AuthenticationStatus::LoggedIn {
                account: "confirmed".into()
            }
        );
        session.handle_incoming_message(IrcMessage::parse(":other!u@h ACCOUNT stranger").unwrap());
        assert_eq!(
            session.connection_status.authentication,
            AuthenticationStatus::LoggedIn {
                account: "confirmed".into()
            }
        );
        session.handle_incoming_message(IrcMessage::parse(":me!u@h ACCOUNT *").unwrap());
        assert_eq!(
            session.connection_status.authentication,
            AuthenticationStatus::Connected
        );
    }
    #[test]
    fn measurement_cannot_queue_message_actions() {
        let (mut session, mut rx, _) = session();
        for i in 0..300 {
            session.add_message_to_channel(
                "#room",
                ChatMessage::new_fmt("alice", &format!("row {i}"), "short")
                    .with_reply_to(Some("old".into())),
            );
        }
        session.events.clear();
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let stats = session.draw_scrollback(ui, 180.0);
            assert!(stats.drawn < stats.total_rows);
        });
        output.textures_delta.clear();
        assert!(session.timeline.borrow().actions.is_empty());
        assert!(session.events.is_empty());
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn prepared_send_is_rejected_after_transport_generation_changes() {
        let (mut session, mut old_rx, id) = session();
        let prepared = session
            .plan_chat_send(&request(&session, id, "old attempt"))
            .unwrap();
        let (tx, mut replacement) = mpsc::unbounded_channel();
        session.test_set_registered(tx);
        assert_eq!(
            session.enqueue_chat_send(prepared),
            SendReceipt::Rejected(SendError::Disconnected)
        );
        assert!(old_rx.try_recv().is_err());
        assert!(replacement.try_recv().is_err());
    }
    #[test]
    fn read_position_never_moves_back_when_scrolling_up() {
        let (mut session, _rx, id) = session();
        for n in 0..3 {
            session.add_message_to_channel(
                "#room",
                ChatMessage::new_fmt("alice", &format!("row {n}"), "short"),
            );
        }
        let messages = &session.conversation_channel(id).unwrap().messages;
        let newer = session.live_message_reference("#room", &messages[2]);
        let older = session.live_message_reference("#room", &messages[0]);
        {
            let timeline = session.timeline.get_mut();
            timeline.last_read = Some(newer.clone());
            timeline.visible_read = Some(older);
            timeline.anchor = Some(ScrollAnchor {
                at_bottom: false,
                ..Default::default()
            });
        }
        session.view_is_active = true;
        session.window_focused = true;
        session.handle_message_actions();
        assert_eq!(session.timeline.borrow().last_read, Some(newer));
    }

    #[test]
    fn reading_latest_advances_after_an_undated_read_row_is_trimmed() {
        let (mut session, _rx, id) = session();
        session.add_message_to_channel(
            "#room",
            ChatMessage::new_fmt("alice", "already read", "short"),
        );
        let old = session.live_message_reference(
            "#room",
            &session.conversation_channel(id).unwrap().messages[0],
        );
        session
            .conversations
            .channel_mut(id)
            .unwrap()
            .messages
            .pop_front();
        session.add_message_to_channel(
            "#room",
            ChatMessage::new_fmt("alice", "new arrival", "short"),
        );
        let latest = session.live_message_reference(
            "#room",
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap(),
        );
        session.conversations.channel_mut(id).unwrap().unread = 1;
        {
            let timeline = session.timeline.get_mut();
            timeline.last_read = Some(old);
            timeline.visible_read = Some(latest.clone());
            timeline.anchor = Some(ScrollAnchor {
                at_bottom: true,
                ..Default::default()
            });
        }
        session.view_is_active = true;
        session.window_focused = true;
        session.handle_message_actions();
        assert_eq!(session.timeline.borrow().last_read.as_ref(), Some(&latest));
        assert_eq!(session.conversation_channel(id).unwrap().unread, 0);
    }
    #[test]
    fn restoring_viewport_does_not_acknowledge_new_arrivals() {
        let (mut session, mut rx, id) = session();
        for n in 0..100 {
            session.add_message_to_channel(
                "#room",
                ChatMessage::new_fmt("alice", &format!("row {n}"), "short"),
            );
        }
        let reference = session.live_message_reference(
            "#room",
            &session.conversation_channel(id).unwrap().messages[8],
        );
        let read = session.live_message_reference(
            "#room",
            &session.conversation_channel(id).unwrap().messages[5],
        );
        {
            let timeline = session.timeline.get_mut();
            timeline.last_read = Some(read.clone());
            timeline.restore_pending = true;
            timeline.anchor = Some(ScrollAnchor {
                message: Some(reference),
                fraction: 0.3,
                at_bottom: false,
            });
        }
        session.view_is_active = true;
        session.window_focused = true;
        let unread = session.conversation_channel(id).unwrap().unread;
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            session.draw_scrollback(ui, 100.0);
        });
        output.textures_delta.clear();
        session.handle_message_actions();
        assert_eq!(session.timeline.borrow().last_read, Some(read));
        assert_eq!(session.conversation_channel(id).unwrap().unread, unread);
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn formatting_inserts_at_utf8_caret_without_replacing_draft_nonce() {
        let mut composer = ComposerState::default();
        let nonce = composer.nonce.clone();
        composer.cursor = Some(2);
        let mut body = "a🦀z".into();
        composer.insert(&mut body, "\x02");
        assert_eq!(body, "a🦀\x02z");
        assert_eq!(composer.cursor, Some(3));
        assert_eq!(composer.nonce, nonce);
    }
    #[test]
    fn outgoing_typing_is_paced_and_pauses_without_persisting_message_text() {
        let (mut session, mut rx, id) = session();
        session.attention.share_typing = true;
        session.input_text = "draft".into();
        session.share_typing("active", false);
        assert!(
            matches!(rx.try_recv(),Ok(IrcCommand::Raw(line))if line=="@+typing=active TAGMSG #room")
        );
        session.share_typing("active", false);
        assert!(rx.try_recv().is_err());
        {
            let state = session.message_ui.outgoing.get_mut(&id).unwrap();
            state.last_sent = Instant::now() - Duration::from_secs(4);
            state.last_edit = Instant::now() - Duration::from_secs(4);
        }
        session.expire_typing();
        assert!(
            matches!(rx.try_recv(),Ok(IrcCommand::Raw(line))if line=="@+typing=paused TAGMSG #room")
        );
        session.share_typing("done", true);
        assert!(rx.try_recv().is_err());
        session.message_ui.outgoing.get_mut(&id).unwrap().last_sent =
            Instant::now() - Duration::from_secs(4);
        session.expire_typing();
        assert!(
            matches!(rx.try_recv(),Ok(IrcCommand::Raw(line))if line=="@+typing=done TAGMSG #room")
        );
        assert!(!session.message_ui.outgoing.contains_key(&id));
    }
    #[test]
    fn denied_typing_tag_is_never_sent_and_never_noisy() {
        let (mut session, mut rx, id) = session();
        session.attention.share_typing = true;
        session.network_support.client_tag_deny = Some("*".into());
        let before = session.conversations["#room"].messages.len();
        for ch in "hello".chars() {
            session.input_text.push(ch);
            session.share_typing("active", false);
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(session.conversations["#room"].messages.len(), before);
        assert!(!session.automation_send_failed);
        assert!(session.message_ui.outgoing.is_empty());
        // A stale entry from before a deny took effect is dropped silently.
        session.network_support.client_tag_deny = None;
        session.share_typing("active", false);
        assert!(rx.try_recv().is_ok());
        session.network_support.client_tag_deny = Some("typing".into());
        let state = session.message_ui.outgoing.get_mut(&id).unwrap();
        state.last_sent = Instant::now() - Duration::from_secs(4);
        state.last_edit = Instant::now() - Duration::from_secs(4);
        session.expire_typing();
        assert!(rx.try_recv().is_err());
        assert!(session.message_ui.outgoing.is_empty());
        assert_eq!(session.conversations["#room"].messages.len(), before);
        assert!(!session.automation_send_failed);
        // Exempting +typing re-enables it.
        session.network_support.client_tag_deny = Some("*,-typing".into());
        session.share_typing("active", false);
        assert!(rx.try_recv().is_ok());
        assert!(session.message_ui.outgoing.contains_key(&id));
    }
    #[test]
    fn accepted_send_becomes_uncertain_after_later_transport_failure_without_retry() {
        let (mut session, mut rx, id) = session();
        session.input_text = "queued once".into();
        let nonce = session.composer.nonce.clone();
        session.submit_composer();
        assert!(session.input_text.is_empty());
        assert_ne!(session.composer.nonce, nonce);
        let IrcCommand::ClientChat { id: send_id, .. } = rx.try_recv().unwrap() else {
            panic!("expected logical envelope")
        };
        assert!(matches!(
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap()
                .delivery,
            MessageDelivery::Queued { .. }
        ));
        session.mark_connection_lost();
        assert_eq!(
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap()
                .delivery,
            MessageDelivery::Uncertain
        );
        assert!(
            !session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap()
                .pending_echo
        );
        session.chat_written(&send_id);
        assert_eq!(
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap()
                .delivery,
            MessageDelivery::Uncertain
        );
        assert!(rx.try_recv().is_err());
        assert!(session.input_text.is_empty());
    }
    #[test]
    fn writer_receipt_and_echo_confirm_only_the_current_accepted_send() {
        let (mut session, mut rx, id) = session();
        session.enabled_caps.insert("echo-message".into());
        session.input_text = "confirmed".into();
        session.submit_composer();
        let IrcCommand::ClientChat { id: send_id, .. } = rx.try_recv().unwrap() else {
            panic!("envelope")
        };
        session.chat_written(&send_id);
        assert!(matches!(
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap()
                .delivery,
            MessageDelivery::Written { .. }
        ));
        session.handle_incoming_message(
            IrcMessage::parse("@msgid=confirmed :me!u@h PRIVMSG #room :confirmed").unwrap(),
        );
        assert_eq!(
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap()
                .delivery,
            MessageDelivery::Confirmed
        );
        session.mark_pending_sends_uncertain();
        assert_eq!(
            session
                .conversation_channel(id)
                .unwrap()
                .messages
                .back()
                .unwrap()
                .delivery,
            MessageDelivery::Confirmed
        );
        assert_eq!(session.conversation_channel(id).unwrap().messages.len(), 1);
    }
    #[test]
    fn retired_attempt_echo_cannot_confirm_a_later_send_or_reuse_its_row() {
        let (mut session, mut rx, id) = session();
        session.enabled_caps.insert("echo-message".into());
        session.input_text = "same content".into();
        session.submit_composer();
        let IrcCommand::ClientChat { id: old_id, .. } = rx.try_recv().unwrap() else {
            panic!("envelope")
        };
        session.mark_pending_sends_uncertain();
        let (tx, mut next_rx) = mpsc::unbounded_channel();
        session.test_set_registered(tx);
        session.input_text = "same content".into();
        session.submit_composer();
        let _ = next_rx.try_recv().unwrap();
        session.chat_written(&old_id);
        assert_eq!(
            session.conversation_channel(id).unwrap().messages[0].delivery,
            MessageDelivery::Uncertain
        );
        assert!(matches!(
            session.conversation_channel(id).unwrap().messages[1].delivery,
            MessageDelivery::Queued { .. }
        ));
    }
    #[test]
    fn visible_middle_row_marks_only_through_that_row_and_keeps_newer_unread() {
        let (mut session, mut rx, id) = session();
        session.enabled_caps.insert("draft/read-marker".into());
        for n in 0..3 {
            session.add_message_to_channel(
                "#room",
                ChatMessage::new_fmt("alice", &format!("row {n}"), "short").with_irc_metadata(
                    Some(format!("2026-11-15T12:00:0{n}.000Z")),
                    Some(format!("row{n}")),
                    None,
                ),
            );
        }
        let reference = session.live_message_reference(
            "#room",
            &session.conversation_channel(id).unwrap().messages[1],
        );
        {
            let timeline = session.timeline.get_mut();
            timeline.visible_read = Some(reference);
            timeline.anchor = Some(ScrollAnchor {
                at_bottom: false,
                ..Default::default()
            });
        }
        session.view_is_active = true;
        session.window_focused = true;
        session.handle_message_actions();
        assert_eq!(session.conversation_channel(id).unwrap().unread, 1);
        assert_eq!(
            rx.try_recv().unwrap(),
            IrcCommand::Markread(
                "#room".into(),
                Some("timestamp=2026-11-15T12:00:01.000Z".into())
            )
        );
        assert!(rx.try_recv().is_err());
    }
}
