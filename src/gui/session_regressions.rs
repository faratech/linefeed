//! Session, chat history and membership behaviour, driven by wire lines.

use std::time::Duration;

use tokio::sync::mpsc;

use super::*;

fn session() -> (Session, mpsc::UnboundedReceiver<IrcCommand>) {
    let mut app = Session::with_settings(Settings {
        logging_enabled: false,
        logging_load_history: false,
        server_host: "irc.example".into(),
        ..Settings::default()
    });
    let (tx, rx) = mpsc::unbounded_channel();
    app.test_set_sender(tx);
    app.test_set_connected(true);
    app.set_session_nick("me".into(), true);
    (app, rx)
}

fn feed(app: &mut Session, line: &str) {
    app.handle_incoming_message(IrcMessage::parse(line).unwrap());
}

fn tab(app: &mut Session, name: &str) -> ConversationId {
    let id = app.ensure_target(name);
    app.conversation_channel_mut(id).unwrap().joined = true;
    id
}

fn contents(app: &Session, id: ConversationId) -> Vec<String> {
    app.conversation_channel(id)
        .unwrap()
        .messages
        .iter()
        .map(|row| row.content.clone())
        .collect()
}

fn holds(app: &Session, id: ConversationId, text: &str) -> bool {
    contents(app, id).iter().any(|row| row.contains(text))
}

/// A scratch archive, and whether any file under it holds `text`.
struct Archive {
    root: std::path::PathBuf,
    service: archive::ArchiveService,
}

impl Archive {
    fn attach(app: &mut Session, name: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "linefeed-session-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let service = archive::ArchiveService::open(&root);
        // Rows are archived under the active session's network.
        app.active_session = Some(app.session_from_form().unwrap());
        app.archive_client = Some(service.client.clone());
        app.logging_enabled = true;
        app.log_manager = logging::LogManager::with_test_dir(root.join("logs"));
        Self { root, service }
    }

    fn holds(&self, text: &str) -> bool {
        assert!(self.service.client.flush_barrier(Duration::from_secs(30)));
        fn search(dir: &std::path::Path, needle: &[u8]) -> bool {
            std::fs::read_dir(dir).unwrap().any(|entry| {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    search(&path, needle)
                } else {
                    std::fs::read(path)
                        .is_ok_and(|data| data.windows(needle.len()).any(|part| part == needle))
                }
            })
        }
        search(&self.root, text.as_bytes())
    }
}

impl Drop for Archive {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn redacted_events(app: &Session) -> Vec<String> {
    app.events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::MessageRedacted(reference) => reference.server_msgid.clone(),
            _ => None,
        })
        .collect()
}

#[test]
fn a_replayed_redaction_removes_a_message_received_earlier() {
    let (mut app, _rx) = session();
    let id = tab(&mut app, "#room");
    feed(&mut app, "@msgid=a :bob!u@h PRIVMSG #room :hunter2");
    for line in [
        ":srv BATCH +r chathistory #room",
        "@batch=r;msgid=r1;time=2026-01-01T00:00:02.000Z :bob!u@h REDACT #room a :oops",
        ":srv BATCH -r",
    ] {
        feed(&mut app, line);
    }
    assert!(!holds(&app, id, "hunter2"), "{:?}", contents(&app, id));
    assert!(holds(&app, id, "A message in #room was redacted: oops"));
    assert_eq!(redacted_events(&app), ["a"]);
}

#[test]
fn a_redaction_in_the_same_page_keeps_the_text_out_of_scrollback_and_archive() {
    let original = "@batch=r;msgid=a;time=2026-01-01T00:00:01.000Z :bob!u@h PRIVMSG #room :hunter2";
    let redaction = "@batch=r;msgid=r1;time=2026-01-01T00:00:02.000Z :bob!u@h REDACT #room a";
    // Either order: a server may also send the REDACT ahead of its original.
    for lines in [[original, redaction], [redaction, original]] {
        let (mut app, _rx) = session();
        let archive = Archive::attach(&mut app, "same-page");
        let id = tab(&mut app, "#room");
        feed(&mut app, ":srv BATCH +r chathistory #room");
        for line in lines {
            feed(&mut app, line);
        }
        feed(
            &mut app,
            "@batch=r;msgid=b;time=2026-01-01T00:00:03.000Z :bob!u@h PRIVMSG #room :kept",
        );
        feed(&mut app, ":srv BATCH -r");
        assert!(!holds(&app, id, "hunter2"), "{:?}", contents(&app, id));
        assert!(holds(&app, id, "kept"));
        assert!(archive.holds("kept"));
        assert!(!archive.holds("hunter2"));
    }
}

#[test]
fn an_older_page_does_not_restore_a_message_redacted_in_a_newer_one() {
    let (mut app, _rx) = session();
    let archive = Archive::attach(&mut app, "older-page");
    let id = tab(&mut app, "#room");
    for line in [
        ":srv BATCH +new chathistory #room",
        "@batch=new;msgid=r1;time=2026-01-01T00:00:09.000Z :bob!u@h REDACT #room a",
        ":srv BATCH -new",
        ":srv BATCH +old chathistory #room",
        "@batch=old;msgid=a;time=2026-01-01T00:00:01.000Z :bob!u@h PRIVMSG #room :hunter2",
        "@batch=old;msgid=b;time=2026-01-01T00:00:02.000Z :bob!u@h PRIVMSG #room :kept",
        ":srv BATCH -old",
    ] {
        feed(&mut app, line);
    }
    assert!(!holds(&app, id, "hunter2"), "{:?}", contents(&app, id));
    assert!(holds(&app, id, "kept"));
    assert!(!archive.holds("hunter2"));
}

#[test]
fn a_replayed_private_redaction_applies_to_the_query_it_replays() {
    // A peer's DM redaction names us, under whatever nick we held then, and
    // our own names the peer. Both belong to the conversation replaying them.
    for line in [
        "@batch=r :alice!u@h REDACT me a",
        "@batch=r :alice!u@h REDACT myoldnick a",
        "@batch=r :me!u@h REDACT alice a",
    ] {
        let (mut app, _rx) = session();
        let id = tab(&mut app, "alice");
        // The same msgid elsewhere is another conversation's message.
        let other = tab(&mut app, "#room");
        feed(&mut app, "@msgid=a :alice!u@h PRIVMSG me :hunter2");
        feed(&mut app, "@msgid=a :alice!u@h PRIVMSG #room :unrelated");
        for wire in [":srv BATCH +r chathistory alice", line, ":srv BATCH -r"] {
            feed(&mut app, wire);
        }
        assert!(
            !holds(&app, id, "hunter2"),
            "{line}: {:?}",
            contents(&app, id)
        );
        assert!(holds(&app, other, "unrelated"), "{line}");
        assert!(!holds(&app, ensure(&app, "alice"), "hunter2"), "{line}");
    }
}

fn ensure(app: &Session, name: &str) -> ConversationId {
    app.id_for_target(name).unwrap()
}

#[test]
fn a_replayed_redaction_from_an_ignored_sender_still_removes_the_message() {
    let (mut app, _rx) = session();
    let id = tab(&mut app, "#room");
    feed(&mut app, "@msgid=a :bob!u@h PRIVMSG #room :hunter2");
    app.ignore_list = vec!["mod".into()];
    app.update_cached_lowercase();
    for line in [
        ":srv BATCH +r chathistory #room",
        "@batch=r :mod!u@h REDACT #room a",
        ":srv BATCH -r",
    ] {
        feed(&mut app, line);
    }
    assert!(!holds(&app, id, "hunter2"));
}

#[test]
fn a_replayed_invite_is_history_not_a_new_invitation() {
    let (mut app, _rx) = session();
    let id = tab(&mut app, "#room");
    app.ignore_list = vec!["spammer".into()];
    app.update_cached_lowercase();
    app.events.clear();
    for line in [
        ":srv BATCH +r chathistory #room",
        "@batch=r;msgid=i1 :bob!u@h INVITE me #secret",
        "@batch=r;msgid=i2 :bob!u@h INVITE carol #room",
        "@batch=r;msgid=i3 :spammer!u@h INVITE me #spam",
        ":srv BATCH -r",
    ] {
        feed(&mut app, line);
    }
    assert!(app.pending_invites.is_empty(), "{:?}", app.pending_invites);
    assert!(app.server_messages.is_empty());
    assert!(
        !app.events
            .iter()
            .any(|event| matches!(event, SessionEvent::Notify { .. }))
    );
    assert!(holds(&app, id, "bob invited me to #secret"));
    assert!(holds(&app, id, "bob invited carol to #room"));
    assert!(!holds(&app, id, "#spam"));
}

fn full_tab(app: &mut Session) -> ConversationId {
    app.max_scrollback = 100;
    app.enabled_caps.insert("batch".into());
    app.chathistory_enabled = true;
    let id = tab(app, "#room");
    for n in 0..100 {
        feed(
            app,
            &format!(
                "@msgid=live{n};time=2026-01-02T00:{:02}:{:02}.000Z :bob!u@h PRIVMSG #room :live {n}",
                n / 60,
                n % 60
            ),
        );
    }
    id
}

fn older_page(app: &mut Session, name: &str, rows: usize) {
    feed(app, &format!(":srv BATCH +{name} chathistory #room"));
    for n in 0..rows {
        feed(
            app,
            &format!(
                "@batch={name};msgid={name}{n};time=2026-01-01T00:{:02}:{:02}.000Z :bob!u@h PRIVMSG #room :{name} {n}",
                n / 60,
                n % 60
            ),
        );
    }
    feed(app, &format!(":srv BATCH -{name}"));
}

fn len(app: &Session, id: ConversationId) -> usize {
    app.conversation_channel(id).unwrap().messages.len()
}

#[test]
fn requested_history_shows_in_a_full_tab_until_live_messages_trim_it() {
    let (mut app, _rx) = session();
    let id = full_tab(&mut app);
    app.process_builtin_command("/history before #room msgid=live0 10");
    older_page(&mut app, "old", 10);
    assert!(holds(&app, id, "old 0"), "{:?}", &contents(&app, id)[..3]);
    assert!(holds(&app, id, "lines of server history loaded"));
    assert!(holds(&app, id, "live 99"));
    let loaded = len(&app, id);
    assert!(loaded > 100);

    // Live traffic gives the space back a row at a time, so what is being
    // read does not vanish with the first new line.
    feed(&mut app, ":bob!u@h PRIVMSG #room :newer");
    assert_eq!(len(&app, id), loaded - 1);
    assert!(holds(&app, id, "old 9"));
    for n in 0..loaded {
        feed(&mut app, &format!(":bob!u@h PRIVMSG #room :later {n}"));
    }
    assert_eq!(len(&app, id), 100);
}

#[test]
fn plain_history_and_raw_requests_are_asked_for_too() {
    for command in [
        "/history #room 10",
        "/quote CHATHISTORY BEFORE #room msgid=live0 10",
    ] {
        let (mut app, _rx) = session();
        let id = full_tab(&mut app);
        app.process_builtin_command(command);
        older_page(&mut app, "old", 5);
        assert!(holds(&app, id, "old 0"), "{command}");
    }
}

#[test]
fn automatic_history_does_not_grow_a_tab_past_its_limit() {
    for placement in [HistoryPlacement::Prepend, HistoryPlacement::Append] {
        let (mut app, _rx) = session();
        let id = full_tab(&mut app);
        assert!(app.request_latest_history("#room", None, placement));
        older_page(&mut app, "auto", 10);
        assert_eq!(len(&app, id), 100, "{placement:?}");
    }
}

#[test]
fn requested_history_cannot_grow_a_tab_without_bound() {
    let (mut app, _rx) = session();
    let id = full_tab(&mut app);
    for page in 0..25 {
        app.process_builtin_command("/history before #room msgid=live0 100");
        older_page(&mut app, &format!("p{page}-"), 100);
    }
    assert_eq!(len(&app, id), 100 + HISTORY_OVERFLOW_ROWS);
    assert!(holds(&app, id, "Scrollback is full"));
}

fn members(app: &Session, id: ConversationId) -> Vec<String> {
    app.conversation_channel(id)
        .unwrap()
        .users()
        .iter()
        .map(|user| user.nick.clone())
        .collect()
}

fn names(app: &mut Session, list: &str) {
    feed(app, &format!(":srv 353 me = #room :{list}"));
}

#[test]
fn quitting_during_a_names_reply_leaves_no_ghost() {
    let (mut app, _rx) = session();
    let id = tab(&mut app, "#room");
    names(&mut app, "me alice bob");
    feed(&mut app, ":alice!u@h QUIT :bye");
    feed(&mut app, ":srv 366 me #room :End of /NAMES list");
    assert_eq!(members(&app, id), ["bob", "me"]);
    // Nobody had been shown, so there is nobody to announce.
    assert!(!holds(&app, id, "alice has quit"));
}

#[test]
fn renaming_during_a_names_reply_keeps_the_new_nick() {
    let (mut app, _rx) = session();
    let id = tab(&mut app, "#room");
    names(&mut app, "me alice");
    feed(&mut app, ":alice!u@h NICK alicia");
    feed(&mut app, ":srv 366 me #room :End of /NAMES list");
    assert_eq!(members(&app, id), ["alicia", "me"]);
}

#[test]
fn switching_endpoint_forgets_the_old_bouncers_networks() {
    let (mut app, _rx) = session();
    let config = app.session_from_form().unwrap();
    app.activate_session(config);
    app.bouncer_networks
        .insert("42".into(), bouncer::BouncerNetwork::default());
    app.server_host = "znc.example".into();
    let config = app.session_from_form().unwrap();
    app.activate_session(config);
    assert!(app.bouncer_networks.is_empty());
}

#[test]
fn user_details_reach_every_tab_under_each_casemapping() {
    for (mapping, same, different) in [
        ("ascii", "NICK[1]", "nick{1}"),
        ("rfc1459", "NICK{1}", "nick1"),
        ("strict-rfc1459", "NICK{1}", "nick1"),
    ] {
        let (mut app, _rx) = session();
        feed(
            &mut app,
            &format!(":srv 005 me CASEMAPPING={mapping} :are supported"),
        );
        let ids = [tab(&mut app, "#one"), tab(&mut app, "#two")];
        for id in ids {
            let channel = app.conversation_channel_mut(id).unwrap();
            channel.add_user("Nick[1]", UserMode::Normal);
        }
        for (nick, account) in [(same, "found"), (different, "wrong")] {
            feed(&mut app, &format!(":{nick}!u@h ACCOUNT {account}"));
        }
        for id in ids {
            let users = app.conversation_channel(id).unwrap().users();
            assert_eq!(users[0].account.as_deref(), Some("found"), "{mapping}");
        }
    }
}

/// Run with `cargo test --release --locked timed_names_identities -- --ignored --nocapture`.
#[test]
#[ignore = "local benchmark, wall time depends on build and machine"]
fn timed_names_identities() {
    let (mut app, _rx) = session();
    for n in 0..100 {
        tab(&mut app, &format!("#tab{n}"));
    }
    let mut samples: Vec<_> = (0..5)
        .map(|_| {
            let start = std::time::Instant::now();
            for n in 0..20_000 {
                app.update_user_away_status(&format!("Nick{n}"), None);
            }
            start.elapsed()
        })
        .collect();
    samples.sort();
    eprintln!("20000 identities into 100 tabs: {:?}", samples[2]);
}
