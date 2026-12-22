//! Drawing one session's pieces for the window manager in `app.rs`: the
//! toolbar status summary and join box, and a window's contents (topic,
//! user list, scrollback and input line). A window draws with its session's
//! `current_conversation` pointed at the window's target and the window's input
//! state swapped in (see `app::with_window_view`).

use egui::{RichText, ScrollArea, TextEdit};

use super::{Session, commands};
use crate::irc::IrcCommand;

/// egui remembers even a default panel size as if the user picked it. Let
/// that size follow density changes, while keeping pre-existing or dragged
/// widths (including when a small window temporarily clips the panel).
fn people_panel_width(ui: &egui::Ui, id: egui::Id, default: f32, maximum: f32) -> f32 {
    use egui::containers::panel::PanelState;
    let previous = PanelState::load(ui.ctx(), id).map(|state| state.size().x);
    ui.data_mut(|data| {
        let key = id.with("preferred_width");
        let saved = data.get_persisted::<(f32, f32)>(key);
        let preference = match (saved, previous) {
            (Some((preferred, last)), Some(actual)) if (last - actual).abs() < 1.0 => preferred,
            (Some((preferred, _)), None) => preferred,
            (_, Some(actual)) => actual,
            (_, None) => 0.0,
        };
        let width = if preference > 0.0 {
            preference
        } else {
            default
        }
        .clamp(140.0, maximum);
        if previous.is_some_and(|actual| (actual - width).abs() >= 1.0) {
            data.remove::<PanelState>(id);
        }
        if saved != Some((preference, width)) {
            data.insert_persisted(key, (preference, width));
        }
        width
    })
}

/// The people button's label: "1 person", "12 people".
fn people_label(count: usize) -> String {
    if count == 1 {
        "1 person".to_owned()
    } else {
        format!("{count} people")
    }
}

impl Session {
    /// The one-line connection summary for the top bar, and whether it
    /// reports something the user should notice (an unencrypted or
    /// unverified link).
    pub(crate) fn status_line(&self, network_label: &str) -> (String, bool) {
        use crate::irc::client::{AuthenticationStatus, TlsStatus};
        if !self.is_connected() {
            let text = if self.is_connecting() {
                format!("Connecting to {network_label}...")
            } else {
                "Disconnected".to_owned()
            };
            return (text, false);
        }
        let (security, warning) = match self.connection_status.tls {
            TlsStatus::Verified => ("Encrypted", false),
            TlsStatus::Unverified => ("Encrypted, certificate not checked", true),
            TlsStatus::Negotiating => ("Securing…", false),
            TlsStatus::Plaintext => ("Not encrypted", true),
        };
        let mut parts = vec![security.to_owned()];
        parts.push(match &self.connection_status.authentication {
            AuthenticationStatus::LoggedIn { account } => format!("signed in as {account}"),
            AuthenticationStatus::Authenticated => "signed in".to_owned(),
            AuthenticationStatus::Authenticating => "signing in…".to_owned(),
            _ => "not signed in".to_owned(),
        });
        if let Some(lag) = self.lag_ms {
            parts.push(format!("{lag} ms"));
        }
        if let Some(away) = &self.away_status {
            parts.push(format!("away: {away}"));
        }
        (parts.join(" · "), warning)
    }

    pub(crate) fn draw_account_security_status(&self, ui: &mut egui::Ui) {
        if !self.is_connected() {
            return;
        }
        use crate::irc::client::{AuthenticationStatus, TlsStatus};
        let auth = match &self.connection_status.authentication {
            AuthenticationStatus::LoggedIn { account } => format!("Logged in as {account}"),
            AuthenticationStatus::Authenticated => "Authenticated (account not reported)".into(),
            AuthenticationStatus::Authenticating => "Authenticating…".into(),
            _ => "Connected · not authenticated".into(),
        };
        ui.label(RichText::new(auth).small()).on_hover_text(self.connection_status.sasl_mechanism.map_or_else(||"Account status is confirmed by server account events or a correlated self-WHOIS.".into(),|mechanism|format!("SASL used on this connection: {mechanism:?}\nAccount status is confirmed by the server.")));
        let palette = super::theme::palette(ui.ctx());
        let (tls, color) = match self.connection_status.tls {
            TlsStatus::Verified => ("TLS verified", palette.online),
            TlsStatus::Unverified => ("TLS unverified", palette.mention),
            TlsStatus::Negotiating => ("TLS negotiating", palette.mention),
            TlsStatus::Plaintext => ("Plaintext", palette.mention),
        };
        let endpoint = self
            .connection_status
            .effective_host
            .as_ref()
            .zip(self.connection_status.effective_port)
            .map(|(host, port)| {
                super::identity::TransportEndpointKey::new(
                    host,
                    port,
                    self.connection_status.effective_use_tls.unwrap_or(false),
                )
                .label()
            })
            .unwrap_or_else(|| "Awaiting transport confirmation".into());
        ui.label(RichText::new(tls).small().color(color)).on_hover_text(format!("Effective endpoint: {endpoint}\nUnverified TLS means certificate validation was explicitly bypassed."));
    }

    /// Join the channel typed into the sidebar's join row.
    pub(crate) fn join_typed_channel(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let channel = self.normalize_channel_name(text.trim());
        self.send_join(channel, None);
    }

    /// Open the Channel Info dialog for `channel`, asking for fresh modes.
    pub(crate) fn open_channel_info(&mut self, channel: &str) {
        self.channel_info_target = self.id_for_target(channel);
        self.show_channel_info = true;
        self.send_command(IrcCommand::Mode(channel.to_string(), None, Vec::new()));
    }

    /// One window's contents for the current target: header, user list
    /// (channels only), scrollback and input line. Everything is laid out
    /// to the space the window gives it and nothing has a minimum width
    /// beyond it, so a floating window keeps the size it was tiled to or
    /// dragged to instead of growing to fit its content.
    pub(crate) fn draw_target(
        &mut self,
        ui: &mut egui::Ui,
        network_label: &str,
        controls: &mut dyn FnMut(&mut egui::Ui),
    ) {
        let salt = (self.id, self.current_conversation);
        let palette = super::theme::palette(ui.ctx());
        let metrics = super::theme::metrics(ui.ctx());
        // This may be a small tiled child in a wide root viewport. Base the
        // decision on the actual space left after docking and resizing.
        let people_id = ("users", salt);
        let panel_id = ui.scope_id().with(people_id);
        let max_people = (ui.available_width() * 0.35).max(140.0);
        let people_width = people_panel_width(ui, panel_id, metrics.people_width, max_people);
        let margins = egui::Frame::central_panel(ui.style())
            .total_margin()
            .sum()
            .x;
        let narrow = ui.available_width() - people_width - margins < super::STACK_BELOW_WIDTH;
        let popup = ui.available_width() < 400.0;
        self.capture_upload_drop(ui);
        self.draw_target_header(ui, network_label, narrow, popup, controls);
        if self.timeline.borrow().restore_pending {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Restoring saved reading position…").small());
                if ui.small_button("Jump to latest").clicked() {
                    let mut timeline = self.timeline.borrow_mut();
                    timeline.restore_pending = false;
                    timeline.restored_hold = false;
                    timeline.hydrating = false;
                    timeline.anchor = Some(Default::default());
                    timeline.pending_offset = Some(f32::MAX);
                }
            });
        }
        if let Some(channel_name) = self.current_target_name().map(str::to_string)
            && self.is_channel_name(&channel_name)
            && !popup
            && self.people_visible(narrow)
        {
            egui::Panel::right(people_id)
                .frame(egui::Frame::side_top_panel(ui.style()).fill(palette.panel))
                .resizable(true)
                .default_size(people_width)
                .min_size(140.0)
                .max_size(max_people)
                .show(ui, |ui| self.draw_user_list(ui, &channel_name));
        }
        // Messages and the composer sit on the chat ground; the people
        // list is a panel beside them.
        egui::Panel::bottom(("input", salt))
            .frame(egui::Frame::side_top_panel(ui.style()).fill(palette.bg))
            .show_separator_line(true)
            .show(ui, |ui| self.draw_input_row(ui));
        let chat_ground = egui::Frame::central_panel(ui.style()).fill(palette.bg);
        egui::CentralPanel::default()
            .frame(chat_ground)
            .show(ui, |ui| {
                let available_height = ui.available_height();
                self.draw_scrollback(ui, available_height);
            });
    }

    /// Whether this window shows its people list: the user's own choice,
    /// or by default everywhere but in a narrow window.
    pub(crate) fn people_visible(&self, narrow: bool) -> bool {
        !self.people_hidden.unwrap_or(narrow)
    }

    /// One row heading the window: its name, the topic on a single line, a
    /// button that shows or hides the people list, and the window's own
    /// controls at the right.
    fn draw_target_header(
        &mut self,
        ui: &mut egui::Ui,
        network_label: &str,
        narrow: bool,
        popup: bool,
        controls: &mut dyn FnMut(&mut egui::Ui),
    ) {
        let palette = super::theme::palette(ui.ctx());
        let target = self.current_target_name().map(str::to_owned);
        let channel = target
            .as_deref()
            .and_then(|name| self.conversations.get(name));
        let is_channel = target
            .as_deref()
            .is_some_and(|name| self.is_channel_name(name));
        let name = target.as_deref().unwrap_or("Status").to_owned();
        // What follows the name: the topic, or the network for the status
        // window.
        let detail = match (&target, channel) {
            (None, _) => Some(network_label.to_owned()),
            (Some(_), Some(channel)) => channel
                .topic
                .as_deref()
                .map(super::formatting::strip_irc_formatting),
            _ => None,
        };
        let modes = channel
            .filter(|channel| is_channel && !channel.modes.is_empty())
            .map(|channel| format!("Modes: {}", channel.modes));
        let people = channel.filter(|_| is_channel).map(|channel| {
            let away = channel.away_count();
            let hover = if away > 0 {
                format!("{away} away. Show or hide the people list")
            } else {
                "Show or hide the people list".to_owned()
            };
            (people_label(channel.users().len()), hover)
        });
        let mut toggle_people = false;
        let mut people_button = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                controls(ui);
                if let Some((label, hover)) = &people {
                    let button = super::widgets::window_button(ui, label).on_hover_text(hover);
                    if popup {
                        people_button = Some(button);
                    } else if button.clicked() {
                        toggle_people = true;
                    }
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let heading = egui::TextStyle::Heading.resolve(ui.style()).size;
                    // A long name is cut rather than run over the buttons;
                    // the topic gets whatever width is left.
                    let response = super::widgets::truncated(
                        ui,
                        super::widgets::strong(&name)
                            .size(heading)
                            .color(palette.text),
                    );
                    if let Some(modes) = &modes {
                        response.on_hover_text(modes);
                    }
                    if let Some(detail) = detail
                        && ui.available_width() > 48.0
                    {
                        ui.add_space(6.0);
                        super::widgets::truncated(ui, RichText::new(detail).color(palette.muted));
                    }
                });
            });
        });
        if toggle_people {
            self.people_hidden = Some(self.people_visible(narrow));
        }
        if let Some(button) = people_button {
            self.draw_people_overlay(ui, &button, &name);
        }
        ui.separator();
    }

    /// The people list of a window too narrow to set it beside the messages.
    /// Not a popup: egui keeps one popup open at a time, so a list in one
    /// would close as soon as one of its rows opened a menu (#434).
    fn draw_people_overlay(&mut self, ui: &mut egui::Ui, button: &egui::Response, name: &str) {
        let id = ui.scope_id().with(("people_overlay", self.id, name));
        // Kept as the pass it was last open in: a list that has been off
        // screen, behind another conversation say, does not come back open.
        let pass = ui.ctx().cumulative_pass_nr();
        let mut open = ui
            .data(|data| data.get_temp::<u64>(id))
            .and_then(|last| pass.checked_sub(last))
            .is_some_and(|passes| passes <= 1);
        if button.clicked() {
            open = !open;
        }
        if open {
            let ctx = ui.ctx().clone();
            // Asked before the list is drawn: a click or Escape that an open
            // row menu uses must not close the list as well.
            let menu_open = egui::Popup::is_any_open(&ctx);
            let viewing = self.current_conversation;
            let height = (ctx.content_rect().height() * 0.55).max(80.0);
            let area = egui::Area::new(id.with("area"))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::RIGHT_TOP)
                .fixed_pos(button.rect.right_bottom())
                .show(&ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_width(200.0);
                        ui.set_height(height);
                        self.draw_user_list(ui, name);
                    });
                });
            let outside = !menu_open
                && !button.clicked()
                && ctx.input(|input| {
                    input.pointer.any_click()
                        && input
                            .pointer
                            .interact_pos()
                            .is_some_and(|at| !area.response.rect.contains(at))
                });
            let escape = !menu_open && ctx.input(|input| input.key_pressed(egui::Key::Escape));
            // Opening a query from the list has done what it was open for.
            open = !outside && !escape && self.current_conversation == viewing;
            if !open {
                ctx.request_repaint();
            }
        }
        ui.data_mut(|data| {
            if open {
                data.insert_temp(id, pass);
            } else {
                data.remove::<u64>(id);
            }
        });
    }

    fn draw_user_list(&mut self, ui: &mut egui::Ui, channel_name: &str) {
        let mut pm_to_open: Option<String> = None;
        let mut whois_nick: Option<String> = None;
        let mut op_nick: Option<(String, String)> = None;
        let mut voice_nick: Option<(String, String)> = None;
        let mut kick_nick: Option<(String, String)> = None;

        if let Some(channel) = self.conversations.get(channel_name) {
            let palette = super::theme::palette(ui.ctx());
            let rows = channel.people_rows();
            let current_selected = self.selected_user.clone();
            let mut new_selected: Option<String> = current_selected.clone();

            // Row virtualization: only the visible slice is built each frame,
            // which matters for channels with thousands of users. Headings
            // are rows of the same height as people, so every row is uniform.
            let row_height = super::theme::metrics(ui.ctx()).list_height(ui, true);
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.spacing_mut().interact_size.y = row_height;
            let area = ScrollArea::vertical()
                .id_salt(("user_list", self.id, self.current_conversation))
                .auto_shrink([false, false]);
            // The arrow keys walk the list, however long. Tab leaves it: the
            // composer comes next, and must not be hundreds of rows away.
            let focus_id = ui.scope_id().with("focused_person");
            let focused: Option<(egui::Id, usize)> = ui.data(|data| data.get_temp(focus_id));
            let mut now_focused = None;
            let leaving = focused.filter(|(id, _)| {
                ui.memory(|memory| memory.has_focus(*id))
                    && ui.input(|input| input.key_pressed(egui::Key::Tab))
            });
            super::widgets::virtual_rows(area, ui, row_height, rows.len(), |ui, row| {
                let user = match &rows[row] {
                    super::types::PeopleRow::Group { label, count } => {
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), row_height),
                            egui::Sense::hover(),
                        );
                        let mut heading = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(rect.shrink2(egui::vec2(10.0, 0.0)))
                                .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        );
                        super::widgets::section_label(&mut heading, &format!("{label} · {count}"));
                        return;
                    }
                    super::types::PeopleRow::Person(position) => {
                        let Some(user) = channel.users().get(*position) else {
                            return;
                        };
                        user
                    }
                };
                let nick = &user.nick;
                let is_selected = current_selected.as_ref() == Some(nick);
                let is_away = user.is_away();
                let note = match (is_away, user.bot) {
                    (true, true) => "away, bot",
                    (true, false) => "away",
                    (false, true) => "bot",
                    (false, false) => "",
                };
                let response = super::widgets::list_row_sensing(
                    ui,
                    row_height,
                    is_selected,
                    nick,
                    if leaving.is_none_or(|(_, at)| at == row) {
                        egui::Sense::click()
                    } else {
                        egui::Sense::CLICK
                    },
                    |ui| {
                        // Away is a ring, present a filled dot: told
                        // apart by shape, not by colour alone.
                        let dot = if is_away {
                            palette.faint
                        } else {
                            palette.online
                        };
                        super::widgets::dot(ui, dot, !is_away);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !note.is_empty() {
                                ui.label(RichText::new(note).small().color(palette.faint));
                            }
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    let color = if is_away { palette.faint } else { palette.text };
                                    super::widgets::truncated(ui, RichText::new(nick).color(color));
                                },
                            );
                        });
                    },
                );
                if let Some(away_msg) = &user.away {
                    response
                        .clone()
                        .on_hover_text(format!("Away: {}", away_msg));
                }
                if response.has_focus() {
                    // Not `gained_focus`: egui moves focus for an arrow key too
                    // late for it to be seen.
                    if focused.is_none_or(|(id, _)| id != response.id) {
                        response.scroll_to_me(None);
                    }
                    now_focused = Some((response.id, row));
                }
                if response.clicked() {
                    new_selected = Some(nick.clone());
                }
                if response.double_clicked() {
                    pm_to_open = Some(nick.clone());
                }
                let nick_clone = nick.clone();
                let chan_clone = channel_name.to_string();
                response.context_menu(|ui| {
                    if ui.button("Private Message").clicked() {
                        pm_to_open = Some(nick_clone.clone());
                        ui.close();
                    }
                    if ui.button("WHOIS").clicked() {
                        whois_nick = Some(nick_clone.clone());
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Op (+o)").clicked() {
                        op_nick = Some((chan_clone.clone(), nick_clone.clone()));
                        ui.close();
                    }
                    if ui.button("Voice (+v)").clicked() {
                        voice_nick = Some((chan_clone.clone(), nick_clone.clone()));
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Kick").clicked() {
                        kick_nick = Some((chan_clone.clone(), nick_clone.clone()));
                        ui.close();
                    }
                });
            });
            ui.data_mut(|data| match now_focused {
                Some(now) => {
                    data.insert_temp(focus_id, now);
                }
                None => data.remove::<(egui::Id, usize)>(focus_id),
            });
            self.selected_user = new_selected;
        }

        if let Some(nick) = pm_to_open {
            self.open_query(&nick);
        }
        if let Some(nick) = whois_nick {
            // Double target: the reply comes from the user's own server,
            // revealing the real host behind a cloak plus idle/signon (#164).
            self.send_command(IrcCommand::Whois(commands::whois_query_target(&nick)));
        }
        if let Some((channel, nick)) = op_nick {
            self.send_command(IrcCommand::Mode(
                channel,
                Some("+o".to_string()),
                vec![nick],
            ));
        }
        if let Some((channel, nick)) = voice_nick {
            self.send_command(IrcCommand::Mode(
                channel,
                Some("+v".to_string()),
                vec![nick],
            ));
        }
        if let Some((channel, nick)) = kick_nick {
            self.send_command(IrcCommand::Kick(channel, nick, None));
        }
    }

    fn consume_plain_composer_key(ui: &mut egui::Ui, key: egui::Key) -> bool {
        ui.input_mut(|input| {
            let before = input.events.len();
            input.events.retain(|event| {
                !matches!(event, egui::Event::Key { key: pressed, pressed: true, modifiers, .. }
                    if *pressed == key && modifiers.is_none())
            });
            input.events.len() != before
        })
    }

    fn move_caret_to_end(&mut self, ctx: &egui::Context, id: egui::Id) {
        let cursor = self.input_text.chars().count();
        self.composer.cursor = Some(cursor);
        let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(cursor),
            )));
        state.store(ctx, id);
    }

    pub(super) fn draw_input_row(&mut self, ui: &mut egui::Ui) {
        let input_before = self.input_text.clone();
        let mut send = false;
        let mut insert = None;
        let mut history_up = false;
        let mut history_down = false;
        let mut tab_complete = false;
        if let Some(reference) = self.composer.reply_to.clone() {
            let preview = self
                .current_target_name()
                .and_then(|target| self.conversations.get(target))
                .and_then(|channel| {
                    channel
                        .messages
                        .position(&reference)
                        .map(|at| &channel.messages[at])
                })
                .map(|message| {
                    let text = super::formatting::strip_irc_formatting(&message.content)
                        .replace('\n', " ");
                    format!("{}: {}", message.sender, super::truncate_chars(&text, 100))
                })
                .unwrap_or_else(|| "Message unavailable locally".into());
            // One line: the button takes its room first and the quote is cut
            // to what is left.
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Cancel reply").clicked() {
                        self.composer.reply_to = None;
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        super::widgets::truncated(
                            ui,
                            RichText::new(format!("Replying to {preview}")).small(),
                        );
                    });
                });
            });
        }
        let palette = super::theme::palette(ui.ctx());
        let metrics = super::theme::metrics(ui.ctx());
        if self.attention.show_typing {
            // The line keeps its height when nobody types, so the composer
            // does not jump as people start and stop.
            let height = ui
                .text_style_height(&egui::TextStyle::Small)
                .ceil()
                .max(16.0);
            let (line, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), height),
                egui::Sense::hover(),
            );
            let label = self.typing_label();
            if !label.is_empty() {
                ui.painter().text(
                    line.left_center() + egui::vec2(4.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    label,
                    egui::TextStyle::Small.resolve(ui.style()),
                    palette.muted,
                );
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs(1));
            }
        }
        let input_id = egui::Id::unique(("composer", self.id, self.current_conversation));
        let focused = ui.ctx().memory(|memory| memory.has_focus(input_id));
        if focused {
            self.capture_upload_input(ui.ctx());
            let ime_was_active = self.composer.ime_active;
            ui.input(|input| {
                for event in &input.events {
                    match event {
                        egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                            self.composer.ime_active = !text.is_empty()
                        }
                        egui::Event::Ime(egui::ImeEvent::Commit(_)) => {
                            self.composer.ime_active = false
                        }
                        _ => {}
                    }
                }
            });
            if !ime_was_active && !self.composer.ime_active {
                send = Self::consume_plain_composer_key(ui, egui::Key::Enter);
            }
            if !ime_was_active
                && !self.composer.ime_active
                && Self::consume_plain_composer_key(ui, egui::Key::Tab)
            {
                self.handle_tab_completion();
                tab_complete = self.tab_completion.is_some();
                if tab_complete {
                    // egui chose a focus direction at the start of the frame,
                    // before we consumed Tab. Only a successful completion
                    // overrides traversal. Shift+Tab and no match still navigate.
                    ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                    self.move_caret_to_end(ui.ctx(), input_id);
                }
            }
            if !self.input_text.contains('\n') {
                history_up = Self::consume_plain_composer_key(ui, egui::Key::ArrowUp);
                history_down = Self::consume_plain_composer_key(ui, egui::Key::ArrowDown);
            }
        } else {
            self.composer.ime_active = false;
        }
        let input_font = match metrics.message_font {
            super::theme::MessageFont::Proportional => egui::TextStyle::Body,
            super::theme::MessageFont::Monospace => egui::TextStyle::Monospace,
        }
        .resolve(ui.style());
        let line_height = ui.fonts_mut(|fonts| fonts.row_height(&input_font))
            + ui.spacing().extra_text_line_spacing;
        let control_height = metrics.composer.max(line_height.ceil() + 6.0);
        let max_height = (line_height * 4.0 + 8.0).max(control_height);
        let hint = self.current_target_name().map_or_else(
            || "Type a message…".to_owned(),
            |target| format!("Message {target}"),
        );
        let narrow = ui.available_width() < 460.0;
        let output = ui
            .scope_builder(
                egui::UiBuilder::new().scope_id(input_id.with("row")),
                |ui| {
                    ui.spacing_mut().interact_size.y = control_height;
                    ui.horizontal_top(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                            // Center the buttons inside their own single line.
                            // The editor alongside them grows down independently.
                            ui.allocate_ui_with_layout(
                                egui::vec2(ui.available_width(), control_height),
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if super::widgets::primary_button(ui, "Send")
                                        .on_hover_text(
                                            "Enter sends. Shift+Enter starts a new line.",
                                        )
                                        .clicked()
                                    {
                                        send = true;
                                    }
                                    let format_label = if narrow { "Aa" } else { "Format" };
                                    let format = ui.menu_button(format_label, |ui| {
                                        for (label, code) in [
                                            ("Bold", '\x02'),
                                            ("Underline", '\x1f'),
                                            ("Italic", '\x1d'),
                                            ("Reset formatting", '\x0f'),
                                        ] {
                                            if ui.button(label).clicked() {
                                                insert = Some(code);
                                                ui.close();
                                            }
                                        }
                                        if ui.button("Color…").clicked() {
                                            self.show_color_picker = true;
                                            self.color_picker_fg = true;
                                            ui.close();
                                        }
                                    });
                                    if narrow {
                                        format.response.on_hover_text("Text formatting");
                                    }
                                },
                            );
                            // The panel starts at its previous height. Allow the
                            // draft to grow, then shrink the viewport to its text.
                            ui.set_max_height(max_height);
                            ScrollArea::vertical()
                                .id_salt(("composer_scroll", self.id, self.current_conversation))
                                .auto_shrink([false, true])
                                .min_scrolled_height(0.0)
                                .max_height(max_height)
                                .show(ui, |ui| {
                                    TextEdit::multiline(&mut self.input_text)
                                        .id(input_id)
                                        .font(input_font.clone())
                                        .hint_text(hint.as_str())
                                        .background_color(palette.panel)
                                        .min_size(egui::vec2(0.0, control_height))
                                        .align(egui::Align2::LEFT_CENTER)
                                        .desired_rows(1)
                                        .desired_width(ui.available_width())
                                        .show(ui)
                                })
                                .inner
                        })
                        .inner
                    })
                    .inner
                },
            )
            .inner;
        if std::mem::take(&mut self.input_focus_request) {
            output.response.request_focus();
            if let Some(cursor) = self.composer.cursor {
                let mut state = output.state.clone();
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::one(
                        egui::text::CCursor::new(cursor),
                    )));
                state.store(ui.ctx(), input_id);
            }
        }
        if output.response.lost_focus() {
            self.composer.ime_active = false;
            self.share_typing("done", true);
        }
        self.input_had_focus = output.response.has_focus();
        if let Some(range) = output.cursor_range {
            self.composer.cursor = Some(range.primary.index.into());
        }
        if let Some(code) = insert {
            let cursor = output
                .cursor_range
                .map(|range| range.primary.index.into())
                .or(self.composer.cursor)
                .unwrap_or_else(|| self.input_text.chars().count())
                .min(self.input_text.chars().count());
            let byte = self
                .input_text
                .char_indices()
                .nth(cursor)
                .map_or(self.input_text.len(), |(index, _)| index);
            self.input_text.insert(byte, code);
            self.composer.cursor = Some(cursor + 1);
            let mut state = output.state;
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(cursor + 1),
                )));
            state.store(ui.ctx(), input_id);
            output.response.request_focus();
        }
        if send {
            self.submit_composer();
            output.response.request_focus();
        }
        if history_up {
            self.history_up();
        }
        if history_down {
            self.history_down();
        }
        if (history_up || history_down) && self.input_text != input_before {
            self.move_caret_to_end(ui.ctx(), input_id);
        }
        if output.response.changed() || (!tab_complete && self.input_text != input_before) {
            self.reset_tab_completion();
        }
        if self.input_text != input_before && output.response.has_focus() && !send {
            self.share_typing(
                if self.input_text.is_empty() {
                    "done"
                } else {
                    "active"
                },
                self.input_text.is_empty(),
            );
        }
    }
}

#[cfg(test)]
mod composer_tests {
    use super::*;
    use egui::Color32;

    #[test]
    fn people_width_tracks_density_until_manually_resized() {
        use egui::containers::panel::PanelState;
        let ctx = egui::Context::default();
        let id = egui::Id::unique("resizable_people");
        let layout = |default, maximum, saved, expected| {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                if let Some(width) = saved {
                    let outer_rect =
                        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 400.0));
                    ui.data_mut(|data| data.insert_persisted(id, PanelState { outer_rect }));
                }
                assert_eq!(people_panel_width(ui, id, default, maximum), expected);
            })
            .textures_delta
            .clear();
        };
        layout(176.0, 300.0, None, 176.0);
        layout(156.0, 300.0, Some(176.0), 156.0);
        layout(176.0, 300.0, Some(216.0), 216.0);
        layout(156.0, 180.0, Some(216.0), 180.0);
        layout(156.0, 300.0, Some(180.0), 216.0);
    }

    #[test]
    fn the_people_button_counts_one_person_and_several_people() {
        assert_eq!(people_label(1), "1 person");
        assert_eq!(people_label(0), "0 people");
        assert_eq!(people_label(12), "12 people");
    }
    use crate::gui::{Channel, Settings};
    use tokio::sync::mpsc;
    fn frame(
        session: &mut Session,
        ctx: &egui::Context,
        size: egui::Vec2,
        events: Vec<egui::Event>,
        _modifiers: egui::Modifiers,
    ) -> egui::Vec2 {
        let mut used = egui::Vec2::ZERO;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ui| {
                egui::Panel::bottom("test_composer").show(ui, |ui| {
                    used = ui
                        .scope(|ui| session.draw_input_row(ui))
                        .response
                        .rect
                        .size();
                });
            },
        );
        output.textures_delta.clear();
        used
    }
    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }
    #[test]
    fn enter_sends_and_shift_enter_preserves_multiline_at_compact_sizes() {
        for size in [egui::vec2(640.0, 480.0), egui::vec2(320.0, 240.0)] {
            let mut session = Session::with_settings(Settings {
                nickname: "me".into(),
                logging_enabled: false,
                logging_load_history: false,
                ..Settings::default()
            });
            assert!(session.start_session_from_form());
            let (tx, mut rx) = mpsc::unbounded_channel();
            session.test_set_registered(tx);
            let mut channel = Channel::new();
            channel.joined = true;
            session.conversations.insert("#room".into(), channel);
            session.current_conversation = session.id_for_target("#room");
            session.input_text = "first".into();
            session.input_focus_request = true;
            let ctx = egui::Context::default();
            frame(&mut session, &ctx, size, Vec::new(), egui::Modifiers::NONE);
            // Move to the end explicitly, then Shift+Enter remains a text-edit event.
            frame(
                &mut session,
                &ctx,
                size,
                vec![key(egui::Key::End, egui::Modifiers::NONE)],
                egui::Modifiers::NONE,
            );
            frame(
                &mut session,
                &ctx,
                size,
                vec![key(egui::Key::Enter, egui::Modifiers::SHIFT)],
                egui::Modifiers::SHIFT,
            );
            assert!(
                session.input_text.contains('\n'),
                "{size:?}: {:?}",
                session.input_text
            );
            assert!(rx.try_recv().is_err());
            frame(
                &mut session,
                &ctx,
                size,
                vec![
                    egui::Event::Text("second".into()),
                    key(egui::Key::Enter, egui::Modifiers::NONE),
                ],
                egui::Modifiers::NONE,
            );
            assert!(session.input_text.is_empty(), "{size:?}");
            assert!(
                matches!(rx.try_recv(),Ok(IrcCommand::ClientChat{commands:lines,..})if lines.len()==2)
            );
            assert!(rx.try_recv().is_err());
        }
    }

    /// One frame of the composer at this size: its height, the texts it
    /// painted with their colours, and its filled rectangles.
    #[allow(clippy::type_complexity)]
    fn painted(
        session: &mut Session,
        ctx: &egui::Context,
        size: egui::Vec2,
    ) -> (
        f32,
        Vec<(String, egui::Rect, Color32)>,
        Vec<(egui::Rect, Color32)>,
    ) {
        fn collect(
            shape: &egui::Shape,
            texts: &mut Vec<(String, egui::Rect, Color32)>,
            fills: &mut Vec<(egui::Rect, Color32)>,
        ) {
            match shape {
                egui::Shape::Text(text) => {
                    let color = text
                        .galley
                        .job
                        .sections
                        .first()
                        .map(|section| section.format.color)
                        .filter(|color| *color != Color32::PLACEHOLDER)
                        .unwrap_or(text.fallback_color);
                    texts.push((
                        text.galley.text().to_string(),
                        text.galley.rect.translate(text.pos.to_vec2()),
                        color,
                    ));
                }
                egui::Shape::Rect(rect) => fills.push((rect.rect, rect.fill)),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, texts, fills)),
                _ => {}
            }
        }
        let mut height = 0.0;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            },
            |ui| {
                egui::Panel::bottom("test_composer").show(ui, |ui| {
                    height = ui
                        .scope(|ui| session.draw_input_row(ui))
                        .response
                        .rect
                        .height();
                });
            },
        );
        output.textures_delta.clear();
        let (mut texts, mut fills) = (Vec::new(), Vec::new());
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut texts, &mut fills);
        }
        (height, texts, fills)
    }

    fn room_session() -> Session {
        let mut session = Session::with_settings(Settings {
            nickname: "me".into(),
            logging_enabled: false,
            logging_load_history: false,
            ..Settings::default()
        });
        let mut channel = Channel::new();
        channel.joined = true;
        session.conversations.insert("#room".into(), channel);
        session.current_conversation = session.id_for_target("#room");
        session
    }

    #[test]
    fn tab_completion_keeps_the_caret_at_the_end_and_accepts_typing() {
        for (prefix, completed) in [
            ("Al", "Alina: "),
            ("hey　Al", "hey　Alina "),
            ("/jo", "/join "),
        ] {
            let mut session = room_session();
            let channel = session.conversations.get_mut("#room").unwrap();
            channel.add_user("Alice", crate::gui::UserMode::Normal);
            channel.add_user("Alina", crate::gui::UserMode::Normal);
            let ctx = egui::Context::default();
            session.input_focus_request = true;
            let mut step = |events| {
                frame(
                    &mut session,
                    &ctx,
                    egui::vec2(640.0, 240.0),
                    events,
                    egui::Modifiers::NONE,
                );
            };
            step(vec![]);
            step(vec![egui::Event::Text(prefix.into())]);
            step(vec![key(egui::Key::Tab, egui::Modifiers::NONE)]);
            if !prefix.starts_with('/') {
                step(vec![key(egui::Key::Tab, egui::Modifiers::NONE)]);
            }
            step(vec![egui::Event::Text("hello".into())]);
            assert_eq!(session.input_text, format!("{completed}hello"));
            assert!(session.input_had_focus);
        }
    }

    #[test]
    fn the_composer_names_its_target_in_the_hint() {
        let ctx = egui::Context::default();
        let size = egui::vec2(640.0, 240.0);
        let mut session = room_session();
        let (_, texts, _) = painted(&mut session, &ctx, size);
        assert!(
            texts.iter().any(|(text, _, _)| text == "Message #room"),
            "{texts:?}"
        );
        session.current_conversation = None;
        let (_, texts, _) = painted(&mut session, &ctx, size);
        assert!(texts.iter().any(|(text, _, _)| text == "Type a message…"));
    }

    #[test]
    fn send_is_the_accent_button_as_tall_as_a_control() {
        use crate::gui::theme::{self, DisplayPrefs};
        let ctx = egui::Context::default();
        theme::apply(&ctx, &DisplayPrefs::default());
        let palette = theme::palette(&ctx);
        let mut session = room_session();
        let size = egui::vec2(640.0, 240.0);
        painted(&mut session, &ctx, size);
        let (_, texts, fills) = painted(&mut session, &ctx, size);
        let (_, send, color) = texts
            .iter()
            .find(|(text, _, _)| text == "Send")
            .expect("a Send button")
            .clone();
        assert_eq!(color, palette.on_accent);
        let button = fills
            .iter()
            .find(|(rect, fill)| *fill == palette.accent && rect.contains_rect(send))
            .expect("Send is filled with the accent")
            .0;
        assert_eq!(button.height(), 36.0);
        // The last one painted: the panel behind the composer has the same
        // colour in this test.
        let field = fills
            .iter()
            .rev()
            .find(|(rect, fill)| *fill == palette.panel && rect.width() > 300.0)
            .expect("the message field is filled with the panel colour")
            .0;
        assert!(field.height() >= 36.0, "{field:?}");
        assert!(
            (field.center().y - button.center().y).abs() < 2.0,
            "field and Send line up: {field:?} vs {button:?}"
        );
        assert!((send.center().y - button.center().y).abs() < 2.0);
        assert!(
            !texts
                .iter()
                .any(|(text, _, _)| text.starts_with("Enter sends."))
        );
    }

    #[test]
    fn the_hint_line_is_left_out_of_the_compact_spacing() {
        use crate::gui::theme::{self, Density, DisplayPrefs};
        let ctx = egui::Context::default();
        theme::apply(
            &ctx,
            &DisplayPrefs {
                density: Density::Compact,
                ..DisplayPrefs::default()
            },
        );
        let mut session = room_session();
        let (_, texts, _) = painted(&mut session, &ctx, egui::vec2(640.0, 240.0));
        assert!(
            !texts
                .iter()
                .any(|(text, _, _)| text.starts_with("Enter sends."))
        );
    }

    #[test]
    fn the_typing_line_reserves_its_height_when_nobody_types() {
        let ctx = egui::Context::default();
        let size = egui::vec2(640.0, 240.0);
        let mut session = room_session();
        painted(&mut session, &ctx, size);
        let (quiet, texts, _) = painted(&mut session, &ctx, size);
        assert!(!texts.iter().any(|(text, _, _)| text.contains("typing")));
        let typing =
            crate::irc::IrcMessage::parse("@+typing=active :alice!u@h TAGMSG #room").unwrap();
        session.observe_tagmsg(&typing, "#room", false);
        let (typed, texts, _) = painted(&mut session, &ctx, size);
        assert!(
            texts.iter().any(|(text, _, _)| text == "alice is typing…"),
            "{texts:?}"
        );
        assert_eq!(
            typed, quiet,
            "the composer does not jump when someone types"
        );

        // With typing indicators off there is no line to reserve.
        session.attention.show_typing = false;
        let (off, _, _) = painted(&mut session, &ctx, size);
        assert!(off < quiet - 15.0, "{off} vs {quiet}");
    }

    #[test]
    fn composer_starts_on_one_row_and_bounds_long_drafts() {
        for width in [320.0, 640.0] {
            for target in [None, Some("#room")] {
                let mut session = Session::with_settings(Settings::default());
                if let Some(target) = target {
                    session.conversations.insert(target.into(), Channel::new());
                    session.current_conversation = session.id_for_target(target);
                }
                // The compact composer on its own: no typing line, no hint.
                session.attention.show_typing = false;
                let ctx = egui::Context::default();
                crate::gui::theme::apply(
                    &ctx,
                    &crate::gui::theme::DisplayPrefs {
                        density: crate::gui::theme::Density::Compact,
                        font_size: 14.0,
                        ..Default::default()
                    },
                );
                let size = egui::vec2(width, 240.0);
                let mut measure = |text: &str| {
                    session.input_text = text.into();
                    frame(&mut session, &ctx, size, Vec::new(), egui::Modifiers::NONE);
                    frame(&mut session, &ctx, size, Vec::new(), egui::Modifiers::NONE)
                };
                let empty = measure("");
                let short = measure("Hello");
                let multiline = measure("First\nSecond\nThird");
                let many_lines = measure(&"Line\n".repeat(100));
                let wrapped = measure(&"A long wrapped draft ".repeat(100));
                let cleared = measure("");
                assert!(empty.y <= 36.0, "{target:?} {width}: {empty:?}");
                assert!((short.y - empty.y).abs() <= 1.0);
                assert!(multiline.y > short.y);
                assert!(many_lines.y <= 88.0, "{target:?} {width}: {many_lines:?}");
                assert!(wrapped.y <= 88.0, "{target:?} {width}: {wrapped:?}");
                assert!(wrapped.y > short.y);
                assert!((cleared.y - empty.y).abs() <= 1.0);
                for measured in [empty, short, multiline, many_lines, wrapped, cleared] {
                    assert!(measured.x <= width + 1.0, "{width}: {measured:?}");
                }
            }
        }
    }
}
