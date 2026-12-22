//! Headless frames of the scrollback: what is measured, where it sits and
//! what the pointer can reach.
use super::*;

fn session() -> Session {
    let mut app = Session::with_settings(Settings {
        // Keep unit tests from writing chat logs to the real config dir.
        logging_enabled: false,
        logging_load_history: false,
        nickname: "me".into(),
        ..Settings::default()
    });
    app.my_nick = "me".into();
    app
}

fn open(app: &mut Session, rows: Vec<ChatMessage>) {
    let mut channel = Channel::new();
    for row in rows {
        channel.messages.push_back(row);
    }
    app.conversations.insert("#chan".to_string(), channel);
    app.select_target("#chan");
}

fn said(sender: &str, text: &str) -> ChatMessage {
    ChatMessage::new_fmt(sender, text, "short")
}

fn frame(app: &mut Session, ctx: &egui::Context, width: f32) -> ScrollbackStats {
    let mut stats = None;
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 600.0),
            )),
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                stats = Some(app.draw_scrollback(ui, 550.0));
            });
        },
    )
    .textures_delta
    .clear();
    stats.expect("a frame was drawn")
}

fn entries(app: &Session) -> Vec<RowHeightEntry> {
    app.conversations["#chan"]
        .messages
        .iter()
        .map(|row| row.row_height.get())
        .collect()
}

fn set_entries(app: &Session, entries: impl Iterator<Item = RowHeightEntry>) {
    for (row, entry) in app.conversations["#chan"].messages.iter().zip(entries) {
        row.row_height.set(entry);
    }
}

/// Every kind of row whose height can depend on the width.
fn mixed_rows() -> Vec<ChatMessage> {
    let mut rows = Vec::new();
    for words in 1..40 {
        rows.push(said("alice", &"wide ".repeat(words)));
    }
    rows.push(said("bob", "short"));
    rows.push(said("bob", "and a second line under the same head"));
    rows.push(said("carol", &"unbroken".repeat(30)));
    rows.push(said(
        "carol",
        "\x02bold\x02 \x11mono space text\x11 \x1ditalic\x1d \x0304,08colour\x03 end of line",
    ));
    rows.push(said(
        "dan",
        "see https://example.com/a/rather/long/path/to/a/page?with=a&query=string today",
    ));
    rows.push(said(
        "dan",
        "first line\nsecond, somewhat longer line\nthird",
    ));
    rows.push(ChatMessage::system(
        "someone has joined #chan and this notice is long enough to wrap when narrow",
    ));
    rows.push(ChatMessage::action_fmt(
        "erin",
        "waves at everybody in the room for a while",
        "short",
    ));
    let mut mention = said("frank", "me: did you see what me and the others did here");
    mention.is_highlight = true;
    rows.push(mention);
    let mut reply = said("gina", "yes").with_reply_to(Some("parent".into()));
    reply.reply_preview = Some("alice: a quoted line that is rather longer than the reply".into());
    rows.push(reply);
    let mut reacted = said("gina", "ok");
    reacted.reactions = (0..14)
        .map(|n| message_ui::ReactionGroup {
            emoji: format!(":{n}:"),
            actors: vec!["a".into(), "b".into()],
        })
        .collect();
    rows.push(reacted);
    let mut queued = said("me", "x");
    queued.delivery = message_ui::MessageDelivery::Uncertain;
    rows.push(queued);
    rows.push(said("a_very_long_nickname_indeed_it_is", "hi"));
    rows
}

#[test]
fn cached_row_heights_match_fresh_measurement_at_every_width() {
    use theme::{DisplayPrefs, MessageFont};
    for font in [MessageFont::Proportional, MessageFont::Monospace] {
        let mut app = session();
        open(&mut app, mixed_rows());
        let ctx = egui::Context::default();
        theme::apply(
            &ctx,
            &DisplayPrefs {
                message_font: font,
                ..DisplayPrefs::default()
            },
        );
        frame(&mut app, &ctx, 1000.0);
        let mut reused = 0;
        let narrowing = (180..1000).rev().step_by(11);
        let widening = (180..1000).step_by(17);
        for width in narrowing.chain(widening) {
            let stats = frame(&mut app, &ctx, width as f32);
            reused += stats.total_rows - stats.measured.min(stats.total_rows);
            let cached = entries(&app);
            set_entries(&app, std::iter::repeat(RowHeightEntry::default()));
            frame(&mut app, &ctx, width as f32);
            let fresh = entries(&app);
            for (index, (cached, fresh)) in cached.iter().zip(&fresh).enumerate() {
                assert_eq!(
                    cached.height, fresh.height,
                    "row {index} at width {width} ({font:?}), measured at {}",
                    cached.width
                );
            }
            set_entries(&app, cached.into_iter());
        }
        assert!(reused > 1000, "only {reused} heights were reused");
    }
}

#[test]
fn a_width_change_measures_only_the_rows_it_could_rewrap() {
    let mut app = session();
    let rows = (0..200)
        .map(|i| {
            let text = if i % 10 == 0 {
                "a longer line that has to wrap ".repeat(8)
            } else {
                "some channel chatter".to_string()
            };
            said("alice", &text)
        })
        .collect();
    open(&mut app, rows);
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 1100.0);
    let stats = frame(&mut app, &ctx, 1090.0);
    assert!(stats.measured <= 20, "{} of 200 measured", stats.measured);
}
