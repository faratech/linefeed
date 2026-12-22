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
    frame_with(app, ctx, width, Vec::new())
}

fn frame_with(
    app: &mut Session,
    ctx: &egui::Context,
    width: f32,
    events: Vec<egui::Event>,
) -> ScrollbackStats {
    let mut stats = None;
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 600.0),
            )),
            events,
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
        let narrowing = (180..1000).rev().step_by(17);
        let widening = (180..1000).step_by(29);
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

fn chatter(range: std::ops::Range<usize>) -> Vec<ChatMessage> {
    range
        .map(|i| {
            let text = if i % 4 == 0 {
                format!("line {i} {}", "that has to wrap when narrow ".repeat(6))
            } else {
                format!("line {i}")
            };
            said("alice", &text)
        })
        .collect()
}

/// Scroll to the middle of the history and let it settle.
fn scrolled_up(app: &mut Session, ctx: &egui::Context) -> (String, f32) {
    frame(app, ctx, 900.0);
    {
        let mut timeline = app.timeline.borrow_mut();
        timeline.pending_offset = Some(timeline.max_offset / 2.0);
        timeline.anchor.get_or_insert_default().at_bottom = false;
    }
    frame(app, ctx, 900.0);
    frame(app, ctx, 900.0);
    reading(app)
}

/// The first row on screen and how far into it the view starts, in points.
fn reading(app: &Session) -> (String, f32) {
    let timeline = app.timeline.borrow();
    let (key, top, _) = timeline.held.first().expect("rows are on screen").clone();
    (key, timeline.scroll_offset - top)
}

fn channel(app: &mut Session) -> &mut Channel {
    app.conversations.get_mut("#chan").unwrap()
}

fn assert_held(app: &Session, before: &(String, f32), what: &str) {
    let after = reading(app);
    assert_eq!(after.0, before.0, "{what}: another row is at the top");
    assert!(
        (after.1 - before.1).abs() <= 1.0,
        "{what}: the row moved from {} to {}",
        before.1,
        after.1
    );
}

#[test]
fn the_reading_position_holds_while_rows_above_it_change() {
    let mut app = session();
    open(&mut app, chatter(0..300));
    let ctx = egui::Context::default();
    let before = scrolled_up(&mut app, &ctx);

    for _ in 0..40 {
        channel(&mut app).messages.pop_front();
    }
    frame(&mut app, &ctx, 900.0);
    assert_held(&app, &before, "history trimmed");

    for row in chatter(1000..1020).into_iter().rev() {
        channel(&mut app).messages.push_front(row);
    }
    frame(&mut app, &ctx, 900.0);
    assert_held(&app, &before, "older history loaded");

    let newer = chatter(2000..2020);
    for row in newer {
        channel(&mut app).messages.push_back(row);
    }
    frame(&mut app, &ctx, 900.0);
    assert_held(&app, &before, "new messages");

    // Rows above rewrap when the window narrows; the top row is a short one
    // or keeps the same share of itself above the view.
    let (key, _) = before.clone();
    for width in [700.0, 600.0, 900.0] {
        frame(&mut app, &ctx, width);
        assert_eq!(reading(&app).0, key, "resized to {width}");
    }
}

/// Maximized, floating and detached, a window is drawn in different scroll
/// areas, each with an offset of its own: the place being read goes along.
#[test]
fn the_reading_position_follows_into_another_layout() {
    let mut app = session();
    open(&mut app, chatter(0..300));
    let ctx = egui::Context::default();
    let draw = |app: &mut Session, name: &str, width: f32| {
        for _ in 0..3 {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.push_id(name, |ui| {
                    ui.set_width(width);
                    app.draw_scrollback(ui, 550.0);
                });
            })
            .textures_delta
            .clear();
        }
    };
    draw(&mut app, "maximized", 900.0);
    {
        let mut timeline = app.timeline.borrow_mut();
        timeline.pending_offset = Some(timeline.max_offset / 2.0);
        timeline.anchor.get_or_insert_default().at_bottom = false;
    }
    draw(&mut app, "maximized", 900.0);
    let start = reading(&app);
    for round in 0..5 {
        draw(&mut app, "floating", 420.0);
        assert_eq!(reading(&app).0, start.0, "floating, round {round}");
        draw(&mut app, "maximized", 900.0);
        assert_held(&app, &start, &format!("maximized, round {round}"));
    }
    // Reading on in one layout moves the place in both.
    app.timeline.borrow_mut().pending_offset = Some(200.0);
    draw(&mut app, "maximized", 900.0);
    let moved = reading(&app);
    assert_ne!(moved.0, start.0);
    draw(&mut app, "floating", 420.0);
    assert_eq!(reading(&app).0, moved.0, "after scrolling");
    // At the bottom, each layout shows its newest row.
    app.timeline
        .borrow_mut()
        .anchor
        .get_or_insert_default()
        .at_bottom = true;
    app.timeline.borrow_mut().pending_offset = Some(f32::MAX);
    draw(&mut app, "floating", 420.0);
    draw(&mut app, "maximized", 900.0);
    let timeline = app.timeline.borrow();
    assert!(timeline.max_offset - timeline.scroll_offset < 2.0);
}

#[test]
fn holding_the_position_does_not_swallow_scrolling() {
    let mut app = session();
    open(&mut app, chatter(0..300));
    let ctx = egui::Context::default();
    scrolled_up(&mut app, &ctx);
    let start = app.timeline.borrow().scroll_offset;
    let position = egui::pos2(450.0, 300.0);
    let mut trimmed_height = 0.0;
    for step in 0..8 {
        let mut events = vec![egui::Event::PointerMoved(position)];
        if step < 3 {
            events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 40.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            });
        }
        if step < 4 {
            let row = &channel(&mut app).messages[0];
            trimmed_height += row.row_height.get().height + theme::metrics(&ctx).row_gap;
            channel(&mut app).messages.pop_front();
        }
        frame_with(&mut app, &ctx, 900.0, events);
    }
    for _ in 0..30 {
        frame_with(&mut app, &ctx, 900.0, Vec::new());
    }
    let moved = start - app.timeline.borrow().scroll_offset - trimmed_height;
    assert!(
        (moved - 120.0).abs() <= 2.0,
        "scrolled {moved} of the 120 points asked for"
    );
}

/// Where each piece of text was painted in a frame.
fn painted(
    app: &mut Session,
    ctx: &egui::Context,
    width: f32,
    events: Vec<egui::Event>,
    draw: fn(&mut Session, &mut egui::Ui),
) -> Vec<(String, egui::Rect)> {
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 600.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default().show(ui, |ui| draw(app, ui));
        },
    );
    let mut found = Vec::new();
    fn texts(shape: &egui::Shape, found: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| texts(shape, found)),
            egui::Shape::Text(text) => found.push((
                text.galley.text().to_string(),
                text.galley.rect.translate(text.pos.to_vec2()),
            )),
            _ => {}
        }
    }
    for clipped in &output.shapes {
        let mut inside = Vec::new();
        texts(&clipped.shape, &mut inside);
        // Rows being measured are laid out far below what is clipped to.
        found.extend(
            inside
                .into_iter()
                .filter(|(_, rect)| clipped.clip_rect.intersects(*rect)),
        );
    }
    let mut output = output;
    output.textures_delta.clear();
    found
}

fn button(position: egui::Pos2, button: egui::PointerButton, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos: position,
        button,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

/// Click at `position` and return what is on screen afterwards.
fn click(
    app: &mut Session,
    ctx: &egui::Context,
    width: f32,
    position: egui::Pos2,
    which: egui::PointerButton,
    draw: fn(&mut Session, &mut egui::Ui),
) -> Vec<(String, egui::Rect)> {
    painted(
        app,
        ctx,
        width,
        vec![egui::Event::PointerMoved(position)],
        draw,
    );
    painted(app, ctx, width, vec![button(position, which, true)], draw);
    painted(app, ctx, width, vec![button(position, which, false)], draw);
    painted(app, ctx, width, Vec::new(), draw)
}

fn scrollback(app: &mut Session, ui: &mut egui::Ui) {
    app.draw_scrollback(ui, 550.0);
}

fn rect_of(shown: &[(String, egui::Rect)], text: &str) -> egui::Rect {
    shown
        .iter()
        .find(|(shown, _)| shown.contains(text))
        .unwrap_or_else(|| panic!("{text:?} is not on screen: {shown:?}"))
        .1
}

fn marker(shown: &[(String, egui::Rect)]) -> Option<egui::Rect> {
    shown
        .iter()
        .find(|(text, _)| text == "New messages")
        .map(|(_, rect)| *rect)
}

#[test]
fn the_new_messages_marker_survives_losing_the_last_read_row() {
    let unread = || {
        let mut app = session();
        open(
            &mut app,
            (0..10)
                .map(|i| said("alice", &format!("line {i}")))
                .collect(),
        );
        channel(&mut app).unread = 3;
        for row in channel(&mut app).messages.delivery_rows_mut() {
            row.counts_unread = true;
        }
        let ctx = egui::Context::default();
        let shown = painted(&mut app, &ctx, 900.0, Vec::new(), scrollback);
        let at = marker(&shown).expect("three rows are unread");
        assert!(at.top() > rect_of(&shown, "line 6").top());
        assert!(at.top() < rect_of(&shown, "line 7").top());
        (app, ctx)
    };

    // Trimmed along with everything before it: all that is left is unread.
    let (mut app, ctx) = unread();
    for _ in 0..7 {
        channel(&mut app).messages.pop_front();
    }
    let shown = painted(&mut app, &ctx, 900.0, Vec::new(), scrollback);
    let at = marker(&shown).expect("the marker went with the row it hung from");
    assert!(at.top() < rect_of(&shown, "line 7").top());

    // Gone from among its neighbours, as a redacted row is.
    let (mut app, ctx) = unread();
    let mut rows = channel(&mut app).messages.take_rows();
    rows.remove(6);
    channel(&mut app).messages = rows.into();
    let shown = painted(&mut app, &ctx, 900.0, Vec::new(), scrollback);
    let at = marker(&shown).expect("the marker went with the row it hung from");
    assert!(at.top() > rect_of(&shown, "line 5").top());
    assert!(at.top() < rect_of(&shown, "line 7").top());
}

#[test]
fn reactions_still_wait_for_their_message_after_many_that_never_came() {
    let mut app = session();
    open(&mut app, Vec::new());
    for n in 0..600 {
        app.apply_reaction("#chan", &format!("never-{n}"), "mallory", "x", true);
    }
    app.apply_reaction("#chan", "late", "alice", "👍", true);
    let mut row = said("bob", "the message the reaction was for");
    row.msgid = Some("late".into());
    channel(&mut app).messages.push_back(row);
    app.apply_pending_reactions("#chan", "late");
    let reactions = &channel(&mut app).messages[0].reactions;
    assert_eq!(reactions.len(), 1, "the newest early reaction was dropped");
    assert_eq!(reactions[0].actors, ["alice"]);
}

#[test]
fn a_longer_timestamp_than_the_newest_rows_does_not_reach_the_nick() {
    let mut app = session();
    let row = |time: &str, sender: &str| {
        let mut row = said(sender, "text");
        row.timestamp = format!("[{time}]");
        row
    };
    open(
        &mut app,
        vec![
            row("12-20 23:59", "a_rather_long_nickname"),
            row("09:15", "newer"),
        ],
    );
    let ctx = egui::Context::default();
    let shown = painted(&mut app, &ctx, 900.0, Vec::new(), scrollback);
    let time = rect_of(&shown, "12-20 23:59");
    let nick = rect_of(&shown, "a_rather");
    assert!(
        time.right() <= nick.left(),
        "time ends at {}, nick starts at {}",
        time.right(),
        nick.left()
    );
}

#[test]
fn formatting_codes_stay_out_of_the_reply_banner_the_clipboard_and_channel_info() {
    let raw = "\x02bold\x02 \x0304red\x03 words\nsecond line";
    let mut app = session();
    let mut row = said("alice", raw);
    row.msgid = Some("m1".into());
    open(&mut app, vec![row]);
    channel(&mut app).topic = Some("\x02bold\x02 \x0304topic\x03".into());
    let ctx = egui::Context::default();

    let reference = {
        let row = &app.conversations["#chan"].messages[0];
        app.live_message_reference("#chan", row)
    };
    app.composer.reply_to = Some(reference);
    let shown = painted(&mut app, &ctx, 900.0, Vec::new(), |app, ui| {
        app.draw_input_row(ui)
    });
    let banner = &shown
        .iter()
        .find(|(text, _)| text.starts_with("Replying to"))
        .expect("the banner is shown")
        .0;
    assert_eq!(banner, "Replying to alice: bold red words second line");

    let shown = painted(&mut app, &ctx, 900.0, Vec::new(), scrollback);
    let words = rect_of(&shown, "words").center();
    let shown = click(
        &mut app,
        &ctx,
        900.0,
        words,
        egui::PointerButton::Secondary,
        scrollback,
    );
    let copy = rect_of(&shown, "Copy message").center();
    painted(
        &mut app,
        &ctx,
        900.0,
        vec![
            egui::Event::PointerMoved(copy),
            button(copy, egui::PointerButton::Primary, true),
        ],
        scrollback,
    );
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 600.0),
            )),
            events: vec![button(copy, egui::PointerButton::Primary, false)],
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default().show(ui, |ui| scrollback(&mut app, ui));
        },
    );
    let copied: Vec<_> = output
        .platform_output
        .commands
        .iter()
        .filter_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(copied, ["bold red words\nsecond line"]);
    let mut output = output;
    output.textures_delta.clear();

    app.show_channel_info = true;
    app.channel_info_target = app.id_for_target("#chan");
    let ctx = egui::Context::default();
    let info = |app: &mut Session, ui: &mut egui::Ui| app.show_channel_info_window(ui.ctx());
    for _ in 0..3 {
        painted(&mut app, &ctx, 900.0, Vec::new(), info);
    }
    let shown = painted(&mut app, &ctx, 900.0, Vec::new(), info);
    assert!(
        shown.iter().any(|(text, _)| text == "bold topic"),
        "topic as shown: {shown:?}"
    );
}

#[test]
fn a_right_click_anywhere_on_a_message_opens_its_menu() {
    let rows = || {
        vec![
            said("alice", "plain words here"),
            said("bob", "look https://example.com/page now"),
            said("carol", "a mention of me"),
        ]
    };
    let mut missed = Vec::new();
    for (what, target, offset) in [
        ("words", "plain words here", 0.0),
        ("a link", "https://example.com/page", 0.0),
        ("words after a link", " now", 0.0),
        ("the nick", "alice", 0.0),
        ("blank space in the row", "plain words here", 300.0),
        ("a mention row", "a mention of ", 0.0),
    ] {
        let mut app = session();
        let mut rows = rows();
        rows[2].is_highlight = true;
        open(&mut app, rows);
        let ctx = egui::Context::default();
        let shown = painted(&mut app, &ctx, 900.0, Vec::new(), scrollback);
        let position = rect_of(&shown, target).center() + egui::vec2(offset, 0.0);
        let shown = click(
            &mut app,
            &ctx,
            900.0,
            position,
            egui::PointerButton::Secondary,
            scrollback,
        );
        if !shown.iter().any(|(text, _)| text == "Copy message") {
            missed.push(what);
        }
    }
    assert!(
        missed.is_empty(),
        "right click opened no menu on {missed:?}"
    );
}

/// A touch screen has no right button: pressing and holding opens the menu.
#[test]
fn a_long_touch_on_a_message_opens_its_menu() {
    let mut app = session();
    open(&mut app, vec![said("alice", "plain words here")]);
    let ctx = egui::Context::default();
    let shown = painted(&mut app, &ctx, 900.0, Vec::new(), scrollback);
    let at = rect_of(&shown, "plain words here").center() + egui::vec2(300.0, 0.0);
    let touch = |phase| egui::Event::Touch {
        device_id: egui::TouchDeviceId(1),
        id: egui::TouchId(1),
        phase,
        pos: at,
        force: None,
    };
    let mut events = vec![
        touch(egui::TouchPhase::Start),
        egui::Event::PointerMoved(at),
        button(at, egui::PointerButton::Primary, true),
    ];
    let mut opened = false;
    for step in 0..20 {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                time: Some(100.0 + f64::from(step) * 0.1),
                events: std::mem::take(&mut events),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| scrollback(&mut app, ui));
            },
        )
        .textures_delta
        .clear();
        opened |= egui::Popup::is_any_open(&ctx);
    }
    assert!(opened, "holding a message opened no menu");
}

fn window(app: &mut Session, ui: &mut egui::Ui) {
    app.draw_target(ui, "network", &mut |_| {});
}

/// A narrow window on a channel of two, with its people list open.
fn narrow_people() -> (
    Session,
    egui::Context,
    tokio::sync::mpsc::UnboundedReceiver<IrcCommand>,
) {
    let mut app = session();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    app.test_set_sender(tx);
    app.test_set_connected(true);
    let mut channel = Channel::new();
    channel.joined = true;
    for nick in ["zed", "yara"] {
        channel.add_user(nick, super::types::UserMode::Normal);
    }
    app.conversations.insert("#chan".to_string(), channel);
    app.select_target("#chan");
    let ctx = egui::Context::default();
    let shown = painted(&mut app, &ctx, 360.0, Vec::new(), window);
    assert!(!on_screen(&shown, "zed"), "the list starts closed");
    let button = rect_of(&shown, "2 people").center();
    let shown = click(
        &mut app,
        &ctx,
        360.0,
        button,
        egui::PointerButton::Primary,
        window,
    );
    assert!(on_screen(&shown, "zed"), "the button opens the list");
    (app, ctx, rx)
}

fn on_screen(shown: &[(String, egui::Rect)], text: &str) -> bool {
    shown.iter().any(|(shown, _)| shown == text)
}

#[test]
fn the_narrow_people_list_keeps_its_row_menu_and_double_click() {
    let (mut app, ctx, mut rx) = narrow_people();
    let shown = painted(&mut app, &ctx, 360.0, Vec::new(), window);
    let zed = rect_of(&shown, "zed").center();
    let shown = click(
        &mut app,
        &ctx,
        360.0,
        zed,
        egui::PointerButton::Secondary,
        window,
    );
    assert!(
        on_screen(&shown, "WHOIS"),
        "right click shows the row's menu"
    );
    assert!(on_screen(&shown, "yara"), "the list stays under its menu");
    let whois = rect_of(&shown, "WHOIS").center();
    while rx.try_recv().is_ok() {}
    let shown = click(
        &mut app,
        &ctx,
        360.0,
        whois,
        egui::PointerButton::Primary,
        window,
    );
    assert!(
        matches!(rx.try_recv(), Ok(IrcCommand::Whois(_))),
        "the menu item did nothing"
    );
    assert!(on_screen(&shown, "yara"), "using the menu closed the list");

    // Long enough after the menu clicks not to be counted with them.
    for _ in 0..40 {
        painted(&mut app, &ctx, 360.0, Vec::new(), window);
    }
    let zed = rect_of(&shown, "zed").center();
    for _ in 0..2 {
        painted(
            &mut app,
            &ctx,
            360.0,
            vec![
                egui::Event::PointerMoved(zed),
                button(zed, egui::PointerButton::Primary, true),
                button(zed, egui::PointerButton::Primary, false),
            ],
            window,
        );
    }
    assert_eq!(app.current_target_name(), Some("zed"), "double click");
}

#[test]
fn the_narrow_people_list_closes_on_escape_and_outside_clicks() {
    let (mut app, ctx, _rx) = narrow_people();
    let escape = egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    painted(&mut app, &ctx, 360.0, vec![escape], window);
    let shown = painted(&mut app, &ctx, 360.0, Vec::new(), window);
    assert!(!on_screen(&shown, "zed"), "Escape left the list open");

    let (mut app, ctx, _rx) = narrow_people();
    let shown = click(
        &mut app,
        &ctx,
        360.0,
        egui::pos2(20.0, 400.0),
        egui::PointerButton::Primary,
        window,
    );
    assert!(!on_screen(&shown, "zed"), "a click outside left it open");
}

#[test]
fn arrows_walk_the_whole_people_list_and_tab_leaves_it() {
    let mut app = session();
    let mut channel = Channel::new();
    channel.joined = true;
    // Role headings take no focus: the arrows have to step over them.
    use super::types::UserMode::{Normal, Op, Voice};
    for (role, mode, count) in [("op", Op, 22), ("voice", Voice, 3), ("user", Normal, 22)] {
        for n in 0..count {
            channel.add_user(&format!("{role}{n:03}"), mode);
        }
    }
    app.conversations.insert("#chan".to_string(), channel);
    app.select_target("#chan");
    let ctx = egui::Context::default();
    let shown = painted(&mut app, &ctx, 900.0, Vec::new(), window);
    assert!(on_screen(&shown, "op000"));
    assert!(!on_screen(&shown, "voice000"), "a group fits on one screen");
    let press = |app: &mut Session, key: egui::Key, modifiers: egui::Modifiers| {
        let event = egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        painted(app, &ctx, 900.0, vec![event], window);
        // Let the scroll settle before the next key.
        for _ in 0..20 {
            painted(app, &ctx, 900.0, Vec::new(), window);
        }
        painted(app, &ctx, 900.0, Vec::new(), window)
    };
    let in_list = || {
        ctx.memory(|memory| memory.focused())
            .and_then(|id| ctx.read_response(id))
            .is_some_and(|response| response.rect.left() > 720.0 && response.rect.top() > 36.0)
    };
    // Backwards from the composer, past the buttons and the panel's edge,
    // is the people list.
    let composer = egui::Id::unique(("composer", app.id, app.current_conversation));
    ctx.memory_mut(|memory| memory.request_focus(composer));
    painted(&mut app, &ctx, 900.0, Vec::new(), window);
    for _ in 0..10 {
        press(&mut app, egui::Key::Tab, egui::Modifiers::SHIFT);
        if in_list() {
            break;
        }
    }
    assert!(in_list(), "Shift+Tab did not reach the list");
    // Down to the last person and up to the first, across both headings.
    for (arrow, last) in [
        (egui::Key::ArrowDown, "user021"),
        (egui::Key::ArrowUp, "op000"),
    ] {
        let mut shown = Vec::new();
        for _ in 0..46 {
            shown = press(&mut app, arrow, egui::Modifiers::NONE);
            if on_screen(&shown, last) {
                break;
            }
        }
        assert!(on_screen(&shown, last), "stopped before {last}: {shown:?}");
        assert!(in_list(), "the arrows left the list");
    }
    press(&mut app, egui::Key::Tab, egui::Modifiers::NONE);
    assert!(
        ctx.memory(|memory| memory.focused()).is_some() && !in_list(),
        "Tab did not leave the list"
    );
}

#[test]
fn the_narrow_people_list_does_not_reopen_on_its_own() {
    let (mut app, ctx, _rx) = narrow_people();
    app.conversations
        .insert("#other".to_string(), Channel::new());
    app.select_target("#other");
    painted(&mut app, &ctx, 360.0, Vec::new(), window);
    app.select_target("#chan");
    painted(&mut app, &ctx, 360.0, Vec::new(), window);
    let shown = painted(&mut app, &ctx, 360.0, Vec::new(), window);
    assert!(!on_screen(&shown, "zed"), "the list opened by itself");
}

/// A detached window counts its passes from zero each time it is opened.
#[test]
fn the_narrow_people_list_does_not_reopen_in_a_new_window() {
    let (mut app, _, _rx) = narrow_people();
    let ctx = egui::Context::default();
    let id = std::cell::Cell::new(None);
    let draw = |app: &mut Session| {
        ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(360.0);
            id.set(Some(ui.scope_id()));
            app.draw_target(ui, "network", &mut |_| {});
        })
        .textures_delta
        .clear();
    };
    draw(&mut app);
    // As left behind by a window that had been open for much longer.
    let key = id.get().unwrap().with(("people_overlay", app.id, "#chan"));
    ctx.data_mut(|data| data.insert_temp(key, 10_000_u64));
    draw(&mut app);
    let open = ctx.data(|data| data.get_temp::<u64>(key));
    assert_eq!(open, None, "the list opened by itself");
}

/// Notices are not archived: after a restart nothing could find one again.
#[test]
fn the_saved_reading_position_is_a_row_kept_in_history() {
    let mut app = session();
    let notice = |n| ChatMessage::system(&format!("notice {n}")).without_logging();
    let mut rows = chatter(0..100);
    rows.extend((0..100).map(notice));
    rows.extend(chatter(100..200));
    rows.extend((100..200).map(notice));
    let keys: Vec<_> = rows.iter().map(|row| row.message_key.clone()).collect();
    open(&mut app, rows);
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 900.0);
    // Puts a row at the top of the view, partly scrolled out.
    let read_from = |app: &mut Session, row: usize| {
        let gap = super::theme::metrics(&ctx).row_gap;
        let messages = &channel(app).messages;
        let mut heights = messages.iter().map(|row| row.row_height.get().height + gap);
        let above: f32 = heights.by_ref().take(row).sum();
        {
            let mut timeline = app.timeline.borrow_mut();
            timeline.pending_offset = Some(above + 4.0);
            timeline.anchor.get_or_insert_default().at_bottom = false;
        }
        for _ in 0..3 {
            frame(app, &ctx, 900.0);
        }
        assert_eq!(reading(app).0, keys[row], "another row is at the top");
        app.timeline.borrow().anchor.clone().unwrap()
    };
    let saved = |anchor: &super::identity::ScrollAnchor| {
        let message = anchor.message.as_ref()?;
        message.archive_id.clone()
    };
    let own = read_from(&mut app, 50);
    assert_eq!(saved(&own).as_ref(), Some(&keys[50]));
    assert!(own.fraction > 0.0);
    // Among notices, further than a screen from the next message.
    let next = read_from(&mut app, 120);
    assert_eq!(saved(&next).as_ref(), Some(&keys[200]));
    assert_eq!(next.fraction, 0.0, "how far into another row");
    // Only notices follow, and none of them will be there again.
    let last = read_from(&mut app, 320);
    assert_eq!(saved(&last), None);
    assert!(!last.at_bottom, "the view follows new messages");
    let view = super::windows::TargetView {
        timeline: std::mem::take(&mut app.timeline),
        ..Default::default()
    };
    assert!(view.workspace_state().viewport.unwrap().at_bottom);
}
