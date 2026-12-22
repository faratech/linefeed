//! Dialog windows for connect, settings, and channel list

use super::app::FavoritesUi;
use super::helpers::format_timestamp;
use super::{App, ChatMessage, ServerFavorite, Session, Settings};
use crate::irc::IrcCommand;
use crate::irc::client::SaslMechanism;
use egui::{Color32, RichText, ScrollArea, TextEdit, Vec2};

/// Popular IRC network presets (alphabetical)
const NETWORK_PRESETS: &[(&str, &str, &str, bool)] = &[
    // (Name, Host, Port, TLS)
    ("AfterNET", "irc.afternet.org", "6697", true),
    ("DALnet", "irc.dal.net", "6697", true),
    ("EFnet", "irc.efnet.org", "6697", true),
    ("Esper.net", "irc.esper.net", "6697", true),
    ("GeekShed", "irc.geekshed.net", "6697", true),
    ("hackint", "irc.hackint.org", "6697", true),
    ("IRCnet", "irc.ircnet.com", "6667", false),
    ("Libera Chat", "irc.libera.chat", "6697", true),
    ("OFTC", "irc.oftc.net", "6697", true),
    ("QuakeNet", "irc.quakenet.org", "6667", false),
    ("Rizon", "irc.rizon.net", "6697", true),
    ("Snoonet", "irc.snoonet.org", "6697", true),
    ("SwiftIRC", "irc.swiftirc.net", "6697", true),
    ("Undernet", "irc.undernet.org", "6697", true),
];

/// Build the `LIST` request for a channel-list refresh, mirroring `/list`:
/// send a server-side `>N` filter only when `ELIST=U` is advertised, and
/// otherwise ask for a plain list and filter by user count client-side.
/// Returns the command and whether the client-side min-users filter applies.
fn channel_list_refresh_request(min_users: u32, elist: &str) -> (IrcCommand, bool) {
    let elist_has_u = elist.to_ascii_uppercase().contains('U');
    let apply_client_filter = min_users >= 1 && !elist_has_u;
    let request = if min_users >= 1 && elist_has_u {
        // >N means "more than N users", so for min 5, send >4
        IrcCommand::List(Some(format!(">{}", min_users.saturating_sub(1))))
    } else {
        IrcCommand::List(None)
    };
    (request, apply_client_filter)
}

/// Helpers must wrap inside the visible scroll area even when a preceding
/// control has expanded the content UI's minimum width.
fn settings_help(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let visible_width = (ui.clip_rect().right() - ui.next_widget_position().x).max(1.0);
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width().min(visible_width), 0.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(text)
                        .small()
                        .color(super::theme::palette(ui.ctx()).muted),
                )
                .wrap(),
            )
        },
    )
    .inner
}

/// Align field starts while space permits. At large text sizes or in a
/// detached window stack the label so that controls keep their usable width.
fn form_row(ui: &mut egui::Ui, label: &str, contents: impl FnOnce(&mut egui::Ui)) {
    let label_width = egui::TextStyle::Body.resolve(ui.style()).size * 9.0;
    let label = RichText::new(label).color(super::theme::palette(ui.ctx()).muted);
    if ui.available_width() < label_width + 200.0 {
        ui.label(label);
        ui.horizontal_wrapped(contents);
    } else {
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(label_width, super::theme::control_height(ui)),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_width(label_width);
                    ui.label(label);
                },
            );
            ui.horizontal_wrapped(contents);
        });
    }
}

fn form_field(ui: &mut egui::Ui, label: &str, value: &mut String, password: bool) -> bool {
    let mut changed = false;
    form_row(ui, label, |ui| {
        changed = ui
            .add(
                TextEdit::singleline(value)
                    .password(password)
                    .hint_text(if password { "Optional" } else { "" })
                    .align(egui::Align2::LEFT_CENTER)
                    .desired_width(ui.available_width().min(360.0)),
            )
            .changed();
    });
    changed
}

impl Session {
    /// Restore every Connect-dialog form field from persisted settings,
    /// discarding scratch edits made since the dialog opened (#208).
    fn restore_connect_form_from(&mut self, persisted: &Settings) {
        self.server_host = persisted.server_host.clone();
        self.server_port = persisted.server_port.clone();
        self.use_tls = persisted.use_tls;
        self.accept_invalid_certs = persisted.accept_invalid_certs;
        self.nickname = persisted.nickname.clone();
        self.username = persisted.username.clone();
        self.realname = persisted.realname.clone();
        self.password = persisted.password.clone();
        self.auto_join_channels = persisted.auto_join_channels.clone();
        self.set_invisible = persisted.set_invisible;
        self.auto_reconnect = persisted.auto_reconnect;
        self.auto_perform = persisted.auto_perform.clone();
        self.upload_settings = persisted.upload_settings.clone();
        self.pre_away_message = persisted.pre_away_message.clone();
        self.persistence_profile = persisted.persistence_profile.clone();
        self.sasl_username = persisted.sasl_username.clone();
        self.sasl_password = persisted.sasl_password.clone();
        self.sasl_mechanism = persisted.sasl_mechanism;
        self.sasl_required = persisted.sasl_required;
        self.bouncer = persisted.bouncer.clone();
        self.tls_client_cert_path = persisted.tls_client_cert_path.clone();
        self.tls_client_key_path = persisted.tls_client_key_path.clone();
        self.connection_error = None;
        // The persisted form is the Quick Connect defaults, not a profile.
        self.form_profile = None;
    }

    /// The validated Connection form as a new favorite named `name`, with
    /// the form now describing it; `None` when the name is empty or the form
    /// does not validate. The caller adds it to the list and persists only
    /// the list: the form's other fields are not saved settings yet (#316).
    pub(crate) fn form_as_favorite(&mut self, name: &str) -> Option<ServerFavorite> {
        if name.is_empty() || !self.validate_connection_form() {
            return None;
        }
        let favorite = ServerFavorite {
            upload_settings: self.upload_settings.clone(),
            name: name.to_string(),
            host: self.server_host.clone(),
            port: self.server_port.clone(),
            use_tls: self.use_tls,
            password: self.password.clone(),
            nickname: self.nickname.clone(),
            auto_join: self.auto_join_channels.clone(),
            auto_perform: self.auto_perform.clone(),
            sasl_username: self.sasl_username.clone(),
            sasl_password: self.sasl_password.clone(),
            sasl_mechanism: self.sasl_mechanism,
            sasl_required: self.sasl_required,
            bouncer: self.bouncer.clone(),
            tls_client_cert_path: self.tls_client_cert_path.clone(),
            tls_client_key_path: self.tls_client_key_path.clone(),
            username: self.username.clone(),
            realname: self.realname.clone(),
            accept_invalid_certs: self.accept_invalid_certs,
            pre_away_message: self.pre_away_message.clone(),
            persistence_profile: self.persistence_profile.clone(),
            id: super::derived_profile_id(name, &self.server_host, &self.server_port),
            auto_connect: false,
        };
        self.form_profile = Some(favorite.id.clone());
        Some(favorite)
    }

    /// Request a fresh channel list from the Channel List window.
    fn refresh_channel_list(&mut self) {
        // Mirror /list: server-side >N only with ELIST=U, otherwise plain
        // LIST plus the client-side filter. Assigning the threshold on every
        // refresh also clears a stale one left by an earlier /list (#205),
        // and freezes it for the whole response: the Min control and the
        // shared Settings value may change while 322 rows stream in (#317).
        let (request, apply_client_filter) =
            channel_list_refresh_request(self.list_min_users, &self.network_support.elist);
        self.channel_list_min_users = if apply_client_filter {
            self.list_min_users
        } else {
            0
        };
        let sent = self.send_command(request);
        if sent {
            self.channel_list.clear();
            self.channel_list_dirty = true;
            self.channel_list_selected = None;
            self.channel_list_loading = true;
        } else {
            self.channel_list_loading = false;
            self.report_send_failure(sent, "Not connected - channel list was not refreshed");
        }
    }

    /// Persist the channel-list minimum on its own: never the connect
    /// form's unsaved or unvalidated fields (#316).
    fn save_list_min_users(&mut self) {
        self.save_config();
    }

    /// Cancel the Connect dialog: restore the form from the persisted
    /// settings, so a later save cannot persist the scratch edits (#208).
    pub(crate) fn cancel_connect_dialog(&mut self, persisted: &Settings) {
        self.restore_connect_form_from(persisted);
        self.show_connect_dialog = false;
    }

    /// Join from the Channel List only when the JOIN was actually sent;
    /// on failure keep the window and selection and report it (#204).
    /// Returns whether the join was sent (and the window closed).
    fn join_from_channel_list(&mut self, channel: String) -> bool {
        let sent = self.send_join(channel.clone(), None);
        if sent {
            self.show_channel_list = false;
            self.channel_list_selected = None;
            self.save_list_min_users();
            true
        } else {
            self.report_send_failure(
                sent,
                &format!("Not connected - join {channel} was not sent"),
            );
            false
        }
    }

    /// The complete connection editor, shared by startup, Connect and Settings.
    /// Connecting is an explicit App-level action; editing or saving never
    /// changes the live connection.
    fn settings_tab_connection(
        &mut self,
        ui: &mut egui::Ui,
        favorites: &mut Vec<ServerFavorite>,
        favorites_ui: &mut FavoritesUi,
    ) -> bool {
        let mut connect_requested = false;
        let preset = NETWORK_PRESETS
            .iter()
            .find(|(_, host, port, tls)| self.form_is_endpoint(host, port, *tls))
            .map_or("Custom server", |preset| preset.0);
        form_row(ui, "Network", |ui| {
            egui::ComboBox::from_id_salt("network_presets")
                .selected_text(preset)
                .width(ui.available_width().min(360.0))
                .show_ui(ui, |ui| {
                    for &(name, host, port, tls) in NETWORK_PRESETS {
                        if ui.selectable_label(preset == name, name).clicked() {
                            self.select_network_preset(host, port, tls);
                        }
                    }
                })
                .response
                .on_hover_text("Choose a preset or enter a server address below.");
        });
        let mut edited = form_field(ui, "Server", &mut self.server_host, false);
        form_row(ui, "Port", |ui| {
            edited |= ui
                .add(
                    TextEdit::singleline(&mut self.server_port)
                        .align(egui::Align2::LEFT_CENTER)
                        .desired_width(86.0),
                )
                .changed();
            edited |= ui.checkbox(&mut self.use_tls, "Use TLS").changed();
        });
        if edited {
            self.note_unprofiled_endpoint_edit();
        }
        if self.use_tls && self.accept_invalid_certs {
            ui.colored_label(
                super::theme::palette(ui.ctx()).danger,
                "Certificate verification is disabled.",
            );
        }
        form_field(ui, "Nickname", &mut self.nickname, false);
        form_field(ui, "Username", &mut self.username, false);
        form_field(ui, "Real name", &mut self.realname, false);
        form_field(ui, "Password", &mut self.password, true);
        ui.add_space(4.0);

        egui::CollapsingHeader::new("Server favorites")
            .default_open(!favorites.is_empty())
            .show(ui, |ui| {
                if !favorites.is_empty() {
                    // Favorites list with selection
                    ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                        let mut clicked_idx = None;
                        let mut connect_idx = None;
                        let mut toggled_auto = false;
                        for (idx, fav) in favorites.iter_mut().enumerate() {
                            let is_selected = favorites_ui.selected == Some(idx);
                            let text = format!("{} ({}:{})", fav.name, fav.host, fav.port);
                            let response = ui
                                .horizontal(|ui| {
                                    toggled_auto |= ui
                                        .checkbox(&mut fav.auto_connect, "")
                                        .on_hover_text(
                                            "Connect to this network when Linefeed starts",
                                        )
                                        .changed();
                                    ui.selectable_label(is_selected, &text)
                                })
                                .inner;
                            if response.clicked() {
                                clicked_idx = Some(idx);
                            }
                            if response.double_clicked() {
                                // Load and connect on double-click
                                clicked_idx = Some(idx);
                                connect_idx = Some(idx);
                            }
                        }
                        if let Some(idx) = clicked_idx {
                            favorites_ui.selected = Some(idx);
                        }
                        if toggled_auto {
                            self.save_config();
                        }
                        if let Some(idx) = connect_idx
                            && let Some(fav) = favorites.get(idx).cloned()
                        {
                            self.load_favorite(&fav);
                            favorites_ui.editing_profile = self.form_profile.clone();
                            connect_requested = true;
                        }
                    });

                    ui.horizontal_wrapped(|ui| {
                        // Load button
                        let has_selection = favorites_ui.selected.is_some();
                        if ui
                            .add_enabled(has_selection, egui::Button::new("Load"))
                            .clicked()
                            && let Some(idx) = favorites_ui.selected
                            && let Some(fav) = favorites.get(idx).cloned()
                        {
                            self.load_favorite(&fav);
                            favorites_ui.editing_profile = self.form_profile.clone();
                        }

                        // Delete button
                        if ui
                            .add_enabled(has_selection, egui::Button::new("Delete"))
                            .clicked()
                            && let Some(idx) = favorites_ui.selected
                        {
                            favorites_ui.selected = None;
                            if remove_favorite(favorites, idx) {
                                // Only the list changed (#316).
                                self.save_config();
                            }
                        }

                        // Connect button
                        if ui
                            .add_enabled(has_selection, egui::Button::new("Connect"))
                            .clicked()
                            && let Some(idx) = favorites_ui.selected
                            && let Some(fav) = favorites.get(idx).cloned()
                        {
                            self.load_favorite(&fav);
                            favorites_ui.editing_profile = self.form_profile.clone();
                            connect_requested = true;
                        }
                    });
                }
                if let Some(id) = favorites_ui.editing_profile.clone()
                    && let Some(favorite) = favorites.iter().find(|favorite| favorite.id == id)
                {
                    let name = favorite.name.clone();
                    if ui.button(format!("Update favorite: {name}")).clicked() {
                        self.update_favorite(favorites, &id);
                    }
                }

                // ===== Save as Favorite =====
                if favorites_ui.show_save_dialog {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Name:");
                        ui.add(
                            TextEdit::singleline(&mut favorites_ui.new_name)
                                .align(egui::Align2::LEFT_CENTER)
                                .desired_width(150.0),
                        );
                        if ui.button("Save").clicked()
                            && let Some(mut favorite) =
                                self.form_as_favorite(&favorites_ui.new_name)
                        {
                            if favorites.iter().any(|f| f.id == favorite.id) {
                                // Saved twice: ids must stay distinct.
                                favorite.id = super::new_profile_id();
                                self.form_profile = Some(favorite.id.clone());
                            }
                            favorites_ui.editing_profile = Some(favorite.id.clone());
                            favorites.push(favorite);
                            favorites_ui.selected = Some(favorites.len() - 1);
                            // Only the list changed (#316).
                            self.save_config();
                            favorites_ui.new_name.clear();
                            favorites_ui.show_save_dialog = false;
                        }
                        if ui.button("Cancel favorite").clicked() {
                            favorites_ui.new_name.clear();
                            favorites_ui.show_save_dialog = false;
                        }
                    });
                } else {
                    if ui.button("Save as Favorite").clicked() {
                        // Pre-fill with server name if empty
                        if favorites_ui.new_name.is_empty() {
                            favorites_ui.new_name = self.server_host.clone();
                        }
                        favorites_ui.show_save_dialog = true;
                    }
                }
            });

        ui.separator();
        egui::CollapsingHeader::new("SASL Authentication")
            .default_open(
                self.sasl_required
                    || !self.sasl_username.is_empty()
                    || !self.sasl_password.is_empty(),
            )
            .show(ui, |ui| {
                form_field(ui, "SASL User:", &mut self.sasl_username, false);
                form_field(ui, "SASL Pass:", &mut self.sasl_password, true);
                form_row(ui, "Mechanism:", |ui| {
                    egui::ComboBox::from_id_salt("sasl_mechanism")
                        .selected_text(match self.sasl_mechanism {
                            SaslMechanism::Auto => "Auto",
                            SaslMechanism::Plain => "PLAIN",
                            SaslMechanism::External => "EXTERNAL",
                            SaslMechanism::ScramSha256 => "SCRAM-SHA-256",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.sasl_mechanism,
                                SaslMechanism::Auto,
                                "Auto",
                            );
                            ui.selectable_value(
                                &mut self.sasl_mechanism,
                                SaslMechanism::Plain,
                                "PLAIN",
                            );
                            ui.selectable_value(
                                &mut self.sasl_mechanism,
                                SaslMechanism::External,
                                "EXTERNAL",
                            );
                            ui.selectable_value(
                                &mut self.sasl_mechanism,
                                SaslMechanism::ScramSha256,
                                "SCRAM-SHA-256",
                            );
                        });
                    ui.checkbox(&mut self.sasl_required, "Require SASL");
                });

                settings_help(
                    ui,
                    "Auto prefers SCRAM-SHA-256 when advertised, then PLAIN.",
                );
            });
        if self.use_tls {
            egui::CollapsingHeader::new("TLS and client certificates")
                .default_open(self.accept_invalid_certs || !self.tls_client_cert_path.is_empty())
                .show(ui, |ui| {
                    ui.checkbox(&mut self.accept_invalid_certs, "Accept invalid certs (insecure)");
                    form_field(ui, "Client cert:", &mut self.tls_client_cert_path, false);
                    form_field(ui, "Client key:", &mut self.tls_client_key_path, false);
                    settings_help(ui, "Use a PEM certificate and a PKCS#8 key. Leave the key blank for a combined file.");
                });
        }
        egui::CollapsingHeader::new("On Connect")
            .default_open(!self.auto_join_channels.is_empty() || !self.auto_perform.is_empty())
            .show(ui, |ui| self.draw_on_connect_settings(ui));
        egui::CollapsingHeader::new("Bouncer")
            .default_open(self.bouncer.is_some())
            .show(ui, |ui| connect_requested |= self.draw_bouncer_editor(ui));
        self.draw_upload_settings(ui);
        connect_requested
    }

    /// Whether the form already names this endpoint.
    fn form_is_endpoint(&self, host: &str, port: &str, tls: bool) -> bool {
        self.server_host.trim().eq_ignore_ascii_case(host)
            && self.server_port.trim() == port
            && self.use_tls == tls
    }

    /// Choosing an entry of the preset list. The entry the list already shows
    /// changes nothing: picking it is how a dropdown gets closed, and clearing
    /// the credentials then would lose them for the same server (#432).
    fn select_network_preset(&mut self, host: &str, port: &str, tls: bool) {
        if !self.form_is_endpoint(host, port, tls) {
            self.apply_unprofiled_endpoint(host, port, tls);
        }
    }

    /// Replace only the favorite the form was explicitly loaded from, keeping
    /// its identity and startup preference. This never adopts Quick Connect defaults.
    fn update_favorite(&mut self, favorites: &mut [ServerFavorite], id: &str) -> bool {
        let Some(index) = favorites.iter().position(|favorite| favorite.id == id) else {
            return false;
        };
        let previous = &favorites[index];
        let (id, name, auto_connect) = (
            previous.id.clone(),
            previous.name.clone(),
            previous.auto_connect,
        );
        let Some(mut favorite) = self.form_as_favorite(&name) else {
            return false;
        };
        favorite.id = id.clone();
        favorite.auto_connect = auto_connect;
        favorites[index] = favorite;
        self.form_profile = Some(id);
        self.save_config();
        true
    }

    /// The Display tab: how the window looks and reads. Every choice
    /// applies as soon as it is made.
    fn settings_tab_display(
        &mut self,
        ui: &mut egui::Ui,
        display: &mut super::theme::DisplayPrefs,
        sidebar_dock: &mut super::windows::SidebarDock,
    ) {
        use super::theme::{Density, MessageFont, ThemeChoice};
        let before = *display;

        ui.heading(super::widgets::strong("Appearance"));
        ui.add_space(4.0);
        form_row(ui, "Theme", |ui| {
            for (choice, label) in [
                (ThemeChoice::Dark, "Dark"),
                (ThemeChoice::Light, "Light"),
                (ThemeChoice::System, "Match the system"),
            ] {
                ui.radio_value(&mut display.theme, choice, label);
            }
        });
        form_row(ui, "Text size", |ui| {
            ui.add(
                egui::Slider::new(&mut display.font_size, 10.0..=24.0)
                    .step_by(1.0)
                    .fixed_decimals(0)
                    .suffix(" px"),
            );
        });
        form_row(ui, "Spacing", |ui| {
            ui.radio_value(&mut display.density, Density::Comfortable, "Comfortable");
            ui.radio_value(&mut display.density, Density::Compact, "Compact");
        });
        form_row(ui, "Message font", |ui| {
            ui.radio_value(
                &mut display.message_font,
                MessageFont::Proportional,
                "Proportional",
            );
            ui.radio_value(
                &mut display.message_font,
                MessageFont::Monospace,
                "Monospace",
            );
        });
        if *display != before {
            super::theme::apply(ui.ctx(), display);
        }

        ui.scope(|ui| {
            form_row(ui, "Conversation list", |ui| {
                for dock in super::windows::SidebarDock::ALL {
                    ui.radio_value(sidebar_dock, dock, dock.label());
                }
            });
        })
        .response
        .on_hover_text("You can also drag the list by its handle to an edge of the window");

        ui.add_space(8.0);
        ui.heading(super::widgets::strong("Messages"));
        ui.add_space(4.0);
        form_row(ui, "Timestamps", |ui| {
            const FORMATS: [(&str, &str); 4] = [
                ("short", "14:05"),
                ("long", "14:05:32"),
                ("full", "11-20 14:05"),
                ("off", "Hidden"),
            ];
            let selected = FORMATS
                .iter()
                .find(|(format, _)| *format == self.timestamp_format)
                .map_or("14:05", |(_, label)| label);
            egui::ComboBox::from_id_salt("timestamp_format")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for (format, label) in FORMATS {
                        ui.selectable_value(&mut self.timestamp_format, format.to_owned(), label);
                    }
                });
        });
        // New messages keep getting a time while it is hidden, so it is
        // there when timestamps are shown again.
        ChatMessage::configure_default_timestamp_format(&self.timestamp_format);
        if ui
            .checkbox(&mut display.color_nicks, "Give each nickname its own color")
            .changed()
        {
            super::theme::apply(ui.ctx(), display);
        }
        ui.checkbox(&mut self.hide_join_part, "Hide join, part and quit lines");
        form_row(ui, "Max scrollback", |ui| {
            let mut lines = self.max_scrollback as i32;
            ui.add(
                egui::DragValue::new(&mut lines)
                    .speed(100)
                    .range(100..=10000),
            );
            self.max_scrollback = lines.max(100) as usize;
            ui.label("lines");
        });

        ui.add_space(8.0);
        self.draw_display_preview(ui);

        ui.add_space(8.0);
        ui.heading(super::widgets::strong("Highlights"));
        ui.add_space(4.0);

        ui.label("Extra highlight words (comma-separated):");
        ui.add(
            TextEdit::singleline(&mut self.highlight_words)
                .align(egui::Align2::LEFT_CENTER)
                .desired_width(300.0)
                .hint_text("urgent, alert, your-other-nick"),
        );
        ui.label(
            RichText::new("Your nick is always highlighted")
                .small()
                .color(super::theme::palette(ui.ctx()).muted),
        );
    }

    /// Two sample rows drawn exactly as the chat draws them, so a choice
    /// can be judged before leaving Settings.
    fn draw_display_preview(&self, ui: &mut egui::Ui) {
        let palette = super::theme::palette(ui.ctx());
        super::widgets::section_label(ui, "Preview");
        egui::Frame::NONE
            .fill(palette.bg)
            .stroke(egui::Stroke::new(1.0, palette.line))
            .corner_radius(super::theme::metrics(ui.ctx()).radius)
            .inner_margin(egui::Margin::symmetric(0, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let gap = super::theme::metrics(ui.ctx()).row_gap;
                ui.spacing_mut().item_spacing.y = gap;
                let samples = [
                    ("bob", "This is how messages will look."),
                    ("carol", "Changes here apply as soon as you pick them."),
                ]
                .map(|(nick, text)| ChatMessage::new_fmt(nick, text, &self.timestamp_format));
                let layout = super::RowLayout {
                    stacked: ui.available_width() < super::STACK_BELOW_WIDTH,
                    time_width: if self.timestamp_format == "off" {
                        0.0
                    } else {
                        super::time_width_of(ui, &samples[0])
                    },
                };
                for sample in &samples {
                    let row = super::RowContext {
                        my_nick: &self.my_nick,
                        layout,
                        show_nick: true,
                        marker: false,
                    };
                    ui.scope(|ui| {
                        super::draw_chat_row(ui, sample, &row);
                    });
                }
            });
    }

    fn draw_on_connect_settings(&mut self, ui: &mut egui::Ui) {
        form_row(ui, "Auto-join:", |ui| {
            ui.add(
                TextEdit::singleline(&mut self.auto_join_channels)
                    .align(egui::Align2::LEFT_CENTER)
                    .desired_width(ui.available_width().min(360.0))
                    .hint_text("#chan1, #chan2"),
            );
        });
        ui.checkbox(&mut self.set_invisible, "Set invisible (+i)");

        form_field(ui, "Away message", &mut self.pre_away_message, false);
        form_field(
            ui,
            "Persistence profile",
            &mut self.persistence_profile,
            false,
        );
        ui.add_space(8.0);
        ui.label("Auto-perform (one command per line):");
        ui.add(
            TextEdit::multiline(&mut self.auto_perform)
                .desired_width(340.0)
                .desired_rows(4)
                .hint_text("/msg NickServ identify pass\n/join #secret key"),
        );
    }

    fn settings_tab_behavior(
        &mut self,
        ui: &mut egui::Ui,
        notifications_enabled: &mut bool,
        minimize_to_tray: &mut bool,
    ) {
        ui.heading("Connection");
        ui.add_space(4.0);

        ui.checkbox(&mut self.auto_reconnect, "Auto-reconnect on disconnect");
        if self.auto_reconnect {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label("Delay:");
                let mut secs = self.reconnect_delay_secs as i32;
                ui.add(egui::DragValue::new(&mut secs).speed(1).range(1..=60));
                self.reconnect_delay_secs = secs.max(1) as u32;
                ui.label("sec");
            });
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label("Max attempts:");
                let mut attempts = self.max_reconnect_attempts as i32;
                ui.add(egui::DragValue::new(&mut attempts).speed(1).range(1..=100));
                self.max_reconnect_attempts = attempts.max(1) as u32;
            });
        }

        ui.checkbox(
            notifications_enabled,
            "Desktop notifications for highlights/PMs",
        );

        ui.checkbox(&mut self.attention.sound, "Notification sound");
        ui.checkbox(&mut self.attention.show_typing, "Show typing indicators");
        ui.checkbox(&mut self.attention.share_typing, "Share my typing status");
        if let Some(target) = self.current_target_name().map(str::to_owned) {
            let key = self.conversation_key(&target);
            let highlight_edit_id = ui.make_persistent_id(("conversation_highlight_terms", &key));
            ui.collapsing(format!("Notifications for {target}"),|ui| {
                use super::attention::{AlertLevel,AlertSound};
                // A copy is drawn and only a change is saved: opening this
                // panel must not store a default rule (#422).
                self.attention.edit_rule(key,|rule|{
                egui::ComboBox::from_id_salt("conversation_alert_level").selected_text(format!("{:?}",rule.level)).show_ui(ui,|ui|{for (value,label) in [(AlertLevel::Inherit,"Use global defaults"),(AlertLevel::Muted,"Muted"),(AlertLevel::Mentions,"Mentions only"),(AlertLevel::All,"All messages")]{ui.selectable_value(&mut rule.level,value,label);}});
                egui::ComboBox::from_id_salt("conversation_alert_sound").selected_text(format!("Sound: {:?}",rule.sound)).show_ui(ui,|ui|{for(value,label)in[(AlertSound::Inherit,"Inherit sound"),(AlertSound::Off,"Sound off"),(AlertSound::Default,"Default sound")]{ui.selectable_value(&mut rule.sound,value,label);}});
                let mut custom=rule.highlight_terms.is_some();if ui.checkbox(&mut custom,"Override extra highlight words").changed(){rule.highlight_terms=if custom{Some(Vec::new())}else{ui.ctx().data_mut(|data|data.remove::<String>(highlight_edit_id));None};}
                if let Some(terms)=&mut rule.highlight_terms{
                    let mut text=ui.ctx().data_mut(|data|data.get_temp::<String>(highlight_edit_id)).unwrap_or_else(||terms.join(", "));
                    let response=ui.add(egui::TextEdit::singleline(&mut text).id(highlight_edit_id));
                    if response.changed(){*terms=text.split(',').map(str::trim).filter(|term|!term.is_empty()).map(str::to_owned).collect();}
                    if response.has_focus(){ui.ctx().data_mut(|data|data.insert_temp(highlight_edit_id,text));}else{ui.ctx().data_mut(|data|data.remove::<String>(highlight_edit_id));}
                }
                });
                ui.label(egui::RichText::new("Muted conversations still keep unread counts and Activity entries.").small()).on_hover_text("Your nickname is always a mention. The global notification switch controls all desktop notifications and sounds.");
            });
        }
        let tray_response = ui.checkbox(minimize_to_tray, "Minimize to system tray");
        if *minimize_to_tray {
            tray_response.on_hover_text("System tray support requires platform-specific setup");
        }

        ui.add_space(8.0);
        ui.heading("Privacy");
        ui.add_space(4.0);

        ui.checkbox(
            &mut self.ctcp_replies_enabled,
            "Reply to CTCP requests (VERSION, TIME, etc.)",
        );

        ui.add_space(8.0);
        ui.heading("Auto-Away");
        ui.add_space(4.0);

        ui.checkbox(&mut self.auto_away_enabled, "Auto-away when idle");
        if self.auto_away_enabled {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label("After");
                let mut minutes = self.auto_away_minutes as i32;
                ui.add(egui::DragValue::new(&mut minutes).speed(1).range(1..=120));
                self.auto_away_minutes = minutes.max(1) as u32;
                ui.label("minutes");
            });
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label("Message:");
                ui.add(
                    TextEdit::singleline(&mut self.auto_away_message)
                        .align(egui::Align2::LEFT_CENTER)
                        .desired_width(180.0),
                );
            });
        }

        ui.add_space(8.0);
        ui.heading("Logging");
        ui.add_space(4.0);

        ui.checkbox(&mut self.logging_load_history, "Load chat history on join");
        if self.logging_load_history {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label("Load last");
                let mut lines = self.logging_history_lines as i32;
                ui.add(egui::DragValue::new(&mut lines).speed(10).range(10..=10000));
                self.logging_history_lines = lines.max(10) as usize;
                ui.label("lines");
            });
        }
        ui.label(
            RichText::new("Logs: ~/.config/linefeed/logs/")
                .small()
                .color(super::theme::palette(ui.ctx()).muted),
        );

        ui.add_space(8.0);
        ui.heading("Custom Messages");
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.label("Quit:");
            ui.add(
                TextEdit::singleline(&mut self.quit_message)
                    .align(egui::Align2::LEFT_CENTER)
                    .desired_width(200.0)
                    .hint_text("Linefeed"),
            );
        });
        ui.horizontal(|ui| {
            ui.label("Part:");
            ui.add(
                TextEdit::singleline(&mut self.part_message)
                    .align(egui::Align2::LEFT_CENTER)
                    .desired_width(200.0)
                    .hint_text("Leaving"),
            );
        });

        ui.add_space(8.0);
        ui.heading("Channel List");
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.label("Min users:");
            let mut min_users = self.list_min_users as i32;
            // Range must match the Channel List window's DragValue (0..=1000) so the
            // shared list_min_users value is never silently clamped when switching UIs.
            ui.add(
                egui::DragValue::new(&mut min_users)
                    .speed(1)
                    .range(0..=1000),
            );
            self.list_min_users = min_users.max(0) as u32;
        });
        settings_help(
            ui,
            "Filter /list to channels with at least this many users (0 = all)",
        );
        ui.add_space(8.0);
        ui.heading("Ignore List");
        ui.add_space(4.0);

        if self.ignore_list.is_empty() {
            ui.label(
                RichText::new("No users ignored")
                    .italics()
                    .color(super::theme::palette(ui.ctx()).muted),
            );
            ui.label("Use /ignore <nick|mask> to add.");
        } else {
            let ignore_display = self.ignore_list.join(", ");
            ui.horizontal_wrapped(|ui| {
                ui.label("Ignored:");
                ui.label(
                    RichText::new(&ignore_display).color(super::theme::palette(ui.ctx()).muted),
                );
            });
            ui.label("Use /unignore <nick> to remove.");
        }
    }

    /// Recompute the channel-list view (filtered + sorted row indices) only when
    /// the underlying list, the filter text, or the sort order actually changed.
    /// While the list is still streaming in from the server, refresh at most a
    /// few times per second instead of re-sorting tens of thousands of rows on
    /// every frame.
    fn ensure_channel_list_cache(&mut self) {
        use super::types::{ChannelListSort, SortDirection};

        let sort_key = (self.channel_list_sort, self.channel_list_sort_dir);
        let filter_changed = self.channel_list_filter != self.channel_list_cache_filter;
        let sort_changed = sort_key != self.channel_list_cache_sort;
        if !self.channel_list_dirty && !filter_changed && !sort_changed {
            return;
        }
        if self.channel_list_loading
            && !filter_changed
            && !sort_changed
            && let Some(last) = self.channel_list_last_refilter
            && last.elapsed() < std::time::Duration::from_millis(250)
        {
            return; // throttled; channel_list_dirty stays set for the next pass
        }
        self.channel_list_last_refilter = Some(std::time::Instant::now());
        self.channel_list_dirty = false;
        self.channel_list_cache_filter = self.channel_list_filter.clone();
        self.channel_list_cache_sort = sort_key;

        let filter = self.channel_list_filter.to_lowercase();
        let list = &self.channel_list;
        let mut rows: Vec<usize> = (0..list.len())
            .filter(|&i| {
                filter.is_empty()
                    || list[i].name_lower.contains(&filter)
                    || list[i].topic_lower.contains(&filter)
            })
            .collect();
        rows.sort_by(|&a, &b| {
            let (a, b) = (&list[a], &list[b]);
            let cmp = match self.channel_list_sort {
                ChannelListSort::Channel => a.name_lower.cmp(&b.name_lower),
                ChannelListSort::Users => a.user_count.cmp(&b.user_count),
                ChannelListSort::Topic => a.topic_lower.cmp(&b.topic_lower),
            };
            match self.channel_list_sort_dir {
                SortDirection::Ascending => cmp,
                SortDirection::Descending => cmp.reverse(),
            }
        });
        self.channel_list_cache = rows;
    }

    pub fn show_channel_list_window(&mut self, ctx: &egui::Context) {
        use super::types::{ChannelListSort, SortDirection};

        let mut close = false;
        let mut join_channel: Option<String> = None;

        self.ensure_channel_list_cache();

        egui::Window::new("Channel List")
            // Dialogs stay above the chat windows they belong to.
            .order(egui::Order::Foreground)
            .id(egui::Id::unique(("channel_list", self.id)))
            .resizable(false)
            .fixed_size([600.0, 400.0])
            .show(ctx, |ui| {
                // Filter input and status
                ui.horizontal(|ui| {
                    ui.label("Filter:");
                    ui.add(
                        TextEdit::singleline(&mut self.channel_list_filter)
                            .align(egui::Align2::LEFT_CENTER)
                            .desired_width(150.0),
                    );
                    ui.add_space(8.0);
                    ui.label(format!(
                        "{}/{} channels",
                        self.channel_list_cache.len(),
                        self.channel_list.len()
                    ));
                    if self.channel_list.is_empty() && !self.channel_list_loading {
                        ui.label(
                            RichText::new("(No channels found - server may be restricting /list)")
                                .color(super::theme::palette(ui.ctx()).mention)
                                .small(),
                        );
                    }

                    if self.channel_list_loading {
                        ui.spinner();
                    }
                });
                ui.separator();

                // Fixed column widths
                let channel_width = 130.0;
                let users_width = 45.0;
                let topic_width = 380.0;

                // Compute sort indicators
                let current_sort = self.channel_list_sort;
                let current_dir = self.channel_list_sort_dir;
                let arrow = |col: ChannelListSort| -> &'static str {
                    if current_sort == col {
                        match current_dir {
                            SortDirection::Ascending => " ^",
                            SortDirection::Descending => " v",
                        }
                    } else {
                        ""
                    }
                };

                // Table header row
                ui.horizontal(|ui| {
                    // Channel header
                    let chan_text = format!("Channel{}", arrow(ChannelListSort::Channel));
                    if ui
                        .add_sized(
                            [channel_width, 16.0],
                            egui::Button::new(
                                RichText::new(chan_text)
                                    .strong()
                                    .color(super::theme::palette(ui.ctx()).text),
                            ),
                        )
                        .clicked()
                    {
                        if self.channel_list_sort == ChannelListSort::Channel {
                            self.channel_list_sort_dir = match self.channel_list_sort_dir {
                                SortDirection::Ascending => SortDirection::Descending,
                                SortDirection::Descending => SortDirection::Ascending,
                            };
                        } else {
                            self.channel_list_sort = ChannelListSort::Channel;
                            self.channel_list_sort_dir = SortDirection::Ascending;
                        }
                    }

                    // Users header
                    let users_text = format!("#{}", arrow(ChannelListSort::Users));
                    if ui
                        .add_sized(
                            [users_width, 16.0],
                            egui::Button::new(
                                RichText::new(users_text)
                                    .strong()
                                    .color(super::theme::palette(ui.ctx()).text),
                            ),
                        )
                        .clicked()
                    {
                        if self.channel_list_sort == ChannelListSort::Users {
                            self.channel_list_sort_dir = match self.channel_list_sort_dir {
                                SortDirection::Ascending => SortDirection::Descending,
                                SortDirection::Descending => SortDirection::Ascending,
                            };
                        } else {
                            self.channel_list_sort = ChannelListSort::Users;
                            self.channel_list_sort_dir = SortDirection::Descending;
                        }
                    }

                    // Topic header
                    let topic_text = format!("Topic{}", arrow(ChannelListSort::Topic));
                    if ui
                        .add_sized(
                            [topic_width, 16.0],
                            egui::Button::new(
                                RichText::new(topic_text)
                                    .strong()
                                    .color(super::theme::palette(ui.ctx()).text),
                            ),
                        )
                        .clicked()
                    {
                        if self.channel_list_sort == ChannelListSort::Topic {
                            self.channel_list_sort_dir = match self.channel_list_sort_dir {
                                SortDirection::Ascending => SortDirection::Descending,
                                SortDirection::Descending => SortDirection::Ascending,
                            };
                        } else {
                            self.channel_list_sort = ChannelListSort::Topic;
                            self.channel_list_sort_dir = SortDirection::Ascending;
                        }
                    }
                });
                ui.separator();

                // Virtual scrolling - only render visible rows
                let current_selected = self.channel_list_selected.clone();
                let mut new_selected = current_selected.clone();
                let row_height = 16.0;
                let total_rows = self.channel_list_cache.len();

                ScrollArea::vertical()
                    .auto_shrink([false; 2])
                    .max_height(280.0)
                    .show_rows(ui, row_height, total_rows, |ui, row_range| {
                        for row_idx in row_range {
                            let Some(entry) = self
                                .channel_list_cache
                                .get(row_idx)
                                .and_then(|&i| self.channel_list.get(i))
                            else {
                                continue;
                            };
                            let is_selected = current_selected.as_ref() == Some(&entry.name);

                            // Alternate row background
                            let bg_color = if is_selected {
                                super::theme::palette(ui.ctx()).active_row()
                            } else if row_idx % 2 == 0 {
                                Color32::TRANSPARENT
                            } else {
                                super::theme::palette(ui.ctx()).raise.gamma_multiply(0.5)
                            };
                            let text_color = if is_selected {
                                super::theme::palette(ui.ctx()).text
                            } else {
                                super::theme::palette(ui.ctx()).accent
                            };

                            ui.horizontal(|ui| {
                                ui.set_height(row_height);

                                // Draw background
                                let row_rect = ui.max_rect();
                                ui.painter().rect_filled(row_rect, 0.0, bg_color);

                                // Channel name (clickable)
                                let response = ui.add_sized(
                                    [channel_width, row_height],
                                    egui::Button::new(RichText::new(&entry.name).color(text_color))
                                        .frame(false),
                                );

                                if response.clicked() {
                                    new_selected = Some(entry.name.clone());
                                }
                                if response.double_clicked() {
                                    join_channel = Some(entry.name.clone());
                                }

                                // Context menu
                                let channel_name = entry.name.clone();
                                let channel_topic = entry.topic_clean.clone();
                                let channel_users = entry.user_count;
                                response.context_menu(|ui| {
                                    ui.set_max_width(300.0);
                                    ui.label(RichText::new(&channel_name).strong());
                                    ui.label(format!("{} users", channel_users));
                                    if !channel_topic.is_empty() {
                                        ui.separator();
                                        ui.label(RichText::new("Topic:").small());
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&channel_topic)
                                                    .small()
                                                    .color(super::theme::palette(ui.ctx()).muted),
                                            )
                                            .wrap_mode(egui::TextWrapMode::Wrap),
                                        );
                                    }
                                    ui.separator();
                                    if ui.button("Join Channel").clicked() {
                                        join_channel = Some(channel_name.clone());
                                        ui.close();
                                    }
                                    if ui.button("Copy Channel Name").clicked() {
                                        ui.ctx().copy_text(channel_name.clone());
                                        ui.close();
                                    }
                                });

                                // User count
                                ui.add_sized(
                                    [users_width, row_height],
                                    egui::Label::new(
                                        RichText::new(format!("{}", entry.user_count))
                                            .color(super::theme::palette(ui.ctx()).online),
                                    ),
                                );

                                // Topic (clipped, with IRC formatting pre-stripped)
                                ui.add_sized(
                                    [topic_width, row_height],
                                    egui::Label::new(
                                        RichText::new(&entry.topic_clean)
                                            .color(super::theme::palette(ui.ctx()).muted),
                                    )
                                    .truncate(),
                                );
                            });
                        }
                    });

                // Update selection
                self.channel_list_selected = new_selected;

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Join").clicked()
                        && let Some(channel) = &self.channel_list_selected
                    {
                        join_channel = Some(channel.clone());
                    }

                    ui.label("Min:");
                    let mut min_users = self.list_min_users as i32;
                    ui.add(
                        egui::DragValue::new(&mut min_users)
                            .range(0..=1000)
                            .speed(1),
                    );
                    self.list_min_users = min_users.max(0) as u32;

                    if ui.button("Refresh").clicked() {
                        self.refresh_channel_list();
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });

        if close {
            self.show_channel_list = false;
            self.channel_list_selected = None;
            self.save_list_min_users();
        }
        if let Some(channel) = join_channel {
            self.join_from_channel_list(channel);
        }
    }

    pub fn show_channel_info_window(&mut self, ctx: &egui::Context) {
        let channel_name = match self.channel_info_target.and_then(|id| self.target_name(id)) {
            Some(name) => name.to_string(),
            None => return,
        };
        let list_modes: Vec<char> = self.network_support.chanmodes_a.chars().collect();

        let mut close = false;
        // Button actions are deferred to after the window closure so the channel
        // can be borrowed instead of deep-cloned (cloning the full scrollback,
        // user list, and bans every frame is several MB of allocation traffic).
        let mut load_ban_list = false;
        let mut load_mode_lists = Vec::new();
        let mut refresh = false;

        egui::Window::new(format!("Channel Info: {}", channel_name))
            // Dialogs stay above the chat windows they belong to.
            .order(egui::Order::Foreground)
            .id(egui::Id::unique(("channel_info", self.id)))
            .collapsible(false)
            .resizable(true)
            .default_size([500.0, 400.0])
            .show(ctx, |ui| {
                if let Some(ch) = self.conversations.get(&channel_name) {
                    // Channel name and modes
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&channel_name).strong().size(16.0));
                        if !ch.modes.is_empty() {
                            ui.label(
                                RichText::new(format!("({})", ch.modes))
                                    .color(super::theme::palette(ui.ctx()).muted),
                            );
                        }
                    });
                    ui.separator();

                    egui::Grid::new("channel_info_grid")
                        .num_columns(2)
                        .spacing([10.0, 6.0])
                        .show(ui, |ui| {
                            // User count
                            ui.label("Users:");
                            ui.label(format!("{}", ch.users().len()));
                            ui.end_row();

                            // Created
                            ui.label("Created:");
                            if let Some(ts) = ch.created {
                                ui.label(format_timestamp(ts));
                            } else {
                                ui.label("Unknown");
                            }
                            ui.end_row();

                            // Modes with params
                            if !ch.modes.is_empty() {
                                ui.label("Modes:");
                                let mode_str = if ch.mode_params.is_empty() {
                                    ch.modes.clone()
                                } else {
                                    format!("{} {}", ch.modes, ch.mode_params.join(" "))
                                };
                                ui.label(mode_str);
                                ui.end_row();
                            }
                        });

                    ui.separator();

                    // Topic section
                    ui.label(RichText::new("Topic").strong());
                    if let Some(topic) = &ch.topic {
                        let topic = super::formatting::strip_irc_formatting(topic);
                        ui.add(egui::Label::new(topic).wrap());
                        if let Some(setter) = &ch.topic_set_by {
                            let time_str = ch
                                .topic_set_time
                                .map(format_timestamp)
                                .unwrap_or_else(|| "Unknown".to_string());
                            ui.label(
                                RichText::new(format!("Set by {} on {}", setter, time_str))
                                    .small()
                                    .color(super::theme::palette(ui.ctx()).muted),
                            );
                        }
                    } else {
                        ui.label(
                            RichText::new("No topic set")
                                .italics()
                                .color(super::theme::palette(ui.ctx()).muted),
                        );
                    }

                    ui.separator();

                    // Ban list section. The stable id_salt keeps the section's
                    // open/closed state when the count in the title changes
                    // (a title-derived id would collapse it on every new entry).
                    egui::CollapsingHeader::new(format!("Ban List ({})", ch.bans.len()))
                        .id_salt("channel_info_bans")
                        .show(ui, |ui| {
                            if ch.bans.is_empty() {
                                if ch.ban_list_complete {
                                    ui.label(
                                        RichText::new("No bans")
                                            .italics()
                                            .color(super::theme::palette(ui.ctx()).muted),
                                    );
                                } else {
                                    if ui.button("Load Ban List").clicked() {
                                        load_ban_list = true;
                                    }
                                }
                            } else {
                                ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                                    for ban in &ch.bans {
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new(&ban.mask).monospace());
                                            // RFC 1459 servers omit setter and time.
                                            if !ban.set_by.is_empty() || ban.set_time != 0 {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "by {} on {}",
                                                        ban.set_by,
                                                        format_timestamp(ban.set_time)
                                                    ))
                                                    .small()
                                                    .color(super::theme::palette(ui.ctx()).muted),
                                                );
                                            }
                                        });
                                    }
                                });
                            }
                        });

                    for mode in list_modes.iter().copied().filter(|mode| *mode != 'b') {
                        let entries = ch.mode_lists.get(&mode).map(Vec::as_slice).unwrap_or(&[]);
                        let label = if Some(mode) == self.network_support.except_mode {
                            "Exception List".to_string()
                        } else if Some(mode) == self.network_support.invex_mode {
                            "Invite Exception List".to_string()
                        } else if mode == 'q' {
                            "Quiet List".to_string()
                        } else {
                            format!("Mode +{mode} List")
                        };
                        egui::CollapsingHeader::new(format!("{} ({})", label, entries.len()))
                            .id_salt(format!("channel_info_list_{mode}"))
                            .show(ui, |ui| {
                                if entries.is_empty() {
                                    if ch.mode_lists_complete.contains(&mode) {
                                        ui.label(
                                            RichText::new("No entries")
                                                .italics()
                                                .color(super::theme::palette(ui.ctx()).muted),
                                        );
                                    } else if ui.button(format!("Load +{mode} List")).clicked() {
                                        load_mode_lists.push(mode);
                                    }
                                } else {
                                    ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                                        for entry in entries {
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new(&entry.mask).monospace());
                                                if !entry.set_by.is_empty() {
                                                    let detail = if entry.set_time == 0 {
                                                        format!("by {}", entry.set_by)
                                                    } else {
                                                        format!(
                                                            "by {} on {}",
                                                            entry.set_by,
                                                            format_timestamp(entry.set_time)
                                                        )
                                                    };
                                                    ui.label(RichText::new(detail).small().color(
                                                        super::theme::palette(ui.ctx()).muted,
                                                    ));
                                                }
                                            });
                                        }
                                    });
                                }
                            });
                    }

                    ui.separator();

                    // User list section (stable id_salt: see ban list above).
                    egui::CollapsingHeader::new(format!("Users ({})", ch.users().len()))
                        .id_salt("channel_info_users")
                        .show(ui, |ui| {
                            // Fixed-width cells in equal rows, so that only
                            // the rows in view are laid out (#470).
                            let users = ch.users();
                            let height = ui
                                .spacing()
                                .interact_size
                                .y
                                .max(ui.text_style_height(&egui::TextStyle::Body));
                            let width = ui.available_width().min(170.0);
                            let columns = ((ui.available_width()
                                / (width + ui.spacing().item_spacing.x))
                                as usize)
                                .max(1);
                            super::widgets::virtual_rows(
                                ScrollArea::vertical()
                                    .max_height(150.0)
                                    .auto_shrink([false, true]),
                                ui,
                                height,
                                users.len().div_ceil(columns),
                                |ui, row| {
                                    ui.horizontal(|ui| {
                                        for user in users.iter().skip(row * columns).take(columns) {
                                            let prefix = user.prefix();
                                            let state = match (user.is_away(), user.bot) {
                                                (true, true) => " (away, bot)",
                                                (true, false) => " (away)",
                                                (false, true) => " (bot)",
                                                (false, false) => "",
                                            };
                                            let display = format!("{prefix}{}{state}", user.nick);
                                            ui.allocate_ui_with_layout(
                                                egui::vec2(width, height),
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    ui.set_min_width(width);
                                                    super::widgets::truncated(
                                                        ui,
                                                        RichText::new(display),
                                                    );
                                                },
                                            );
                                        }
                                    });
                                },
                            );
                        });
                } else {
                    ui.label("Channel not found");
                }

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Refresh").clicked() {
                        refresh = true;
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });

        if load_ban_list {
            let sent = self.send_command(IrcCommand::Mode(
                channel_name.clone(),
                Some("+b".to_string()),
                Vec::new(),
            ));
            self.report_send_failure(sent, "Not connected - ban list was not loaded");
        }
        for mode in load_mode_lists {
            let sent = self.send_command(IrcCommand::Mode(
                channel_name.clone(),
                Some(format!("+{mode}")),
                Vec::new(),
            ));
            self.report_send_failure(
                sent,
                &format!("Not connected - mode +{mode} list was not loaded"),
            );
        }
        if refresh {
            // Clear displayed data only when every refresh request was queued;
            // otherwise a disconnected click preserves the last snapshot.
            let modes_sent =
                self.send_command(IrcCommand::Mode(channel_name.clone(), None, Vec::new()));
            let mut lists_sent = true;
            for mode in &list_modes {
                let sent = self.send_command(IrcCommand::Mode(
                    channel_name.clone(),
                    Some(format!("+{mode}")),
                    Vec::new(),
                ));
                lists_sent &= sent;
            }
            if modes_sent && lists_sent {
                if let Some(ch) = self.conversations.get_mut(&channel_name) {
                    ch.bans.clear();
                    ch.ban_list_complete = false;
                    ch.mode_lists.clear();
                    ch.mode_lists_complete.clear();
                }
            } else {
                // Always reports (the guard above already filtered the
                // success case); report_send_failure's channel check
                // decides whether the row is needed.
                self.report_send_failure(
                    false,
                    "Not connected - channel information was not refreshed",
                );
            }
        }
        if close {
            self.show_channel_info = false;
            self.channel_info_target = None;
        }
    }

    /// Show the IRC color picker popup
    pub fn show_color_picker_window(&mut self, ctx: &egui::Context) -> Option<String> {
        let mut result: Option<String> = None;
        let mut close = false;

        // IRC color palette (mIRC standard colors)
        let colors: [(u8, &str, Color32); 16] = [
            (0, "White", Color32::WHITE),
            (1, "Black", Color32::BLACK),
            (2, "Blue", Color32::from_rgb(0, 0, 127)),
            (3, "Green", Color32::from_rgb(0, 147, 0)),
            (4, "Red", Color32::from_rgb(255, 0, 0)),
            (5, "Brown", Color32::from_rgb(127, 0, 0)),
            (6, "Purple", Color32::from_rgb(156, 0, 156)),
            (7, "Orange", Color32::from_rgb(252, 127, 0)),
            (8, "Yellow", Color32::from_rgb(255, 255, 0)),
            (9, "Lt Green", Color32::from_rgb(0, 252, 0)),
            (10, "Cyan", Color32::from_rgb(0, 147, 147)),
            (11, "Lt Cyan", Color32::from_rgb(0, 255, 255)),
            (12, "Lt Blue", Color32::from_rgb(0, 0, 252)),
            (13, "Pink", Color32::from_rgb(255, 0, 255)),
            (14, "Grey", Color32::from_rgb(127, 127, 127)),
            (15, "Lt Grey", Color32::from_rgb(210, 210, 210)),
        ];

        egui::Window::new("IRC Colors")
            // Dialogs stay above the chat windows they belong to.
            .order(egui::Order::Foreground)
            .id(egui::Id::unique(("color_picker", self.id)))
            .collapsible(false)
            .resizable(false)
            .default_width(220.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(if self.color_picker_fg {
                    "Select foreground color:"
                } else {
                    "Select background color:"
                });
                ui.add_space(4.0);

                // 4x4 color grid
                egui::Grid::new("color_grid")
                    .spacing([4.0, 4.0])
                    .show(ui, |ui| {
                        for (idx, (code, name, color)) in colors.iter().enumerate() {
                            // Use contrasting border for visibility
                            let border = if *code == 0 || *code == 15 {
                                super::theme::palette(ui.ctx()).line
                            } else {
                                Color32::TRANSPARENT
                            };

                            let btn = egui::Button::new("")
                                .fill(*color)
                                .stroke(egui::Stroke::new(1.0, border))
                                .min_size(Vec2::new(40.0, 25.0));

                            if ui.add(btn).on_hover_text(*name).clicked() {
                                if self.color_picker_fg {
                                    // First click - foreground color, now ask for background
                                    result = Some(format!("\x03{:02}", code));
                                    self.color_picker_fg = false; // Switch to background selection
                                } else {
                                    // Second click - background color
                                    result = Some(format!(",{:02}", code));
                                    close = true;
                                }
                            }

                            // 4 colors per row
                            if (idx + 1) % 4 == 0 {
                                ui.end_row();
                            }
                        }
                    });

                ui.add_space(8.0);
                ui.separator();

                ui.horizontal(|ui| {
                    if !self.color_picker_fg {
                        // Already selected foreground, show option to skip background
                        if ui.button("No Background").clicked() {
                            close = true;
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });

                // Show formatting shortcuts help
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Shortcuts: Ctrl+B Bold, Ctrl+U Underline, Ctrl+I Italic")
                        .small()
                        .color(super::theme::palette(ui.ctx()).muted),
                );
            });

        if close {
            self.show_color_picker = false;
            self.color_picker_fg = true; // Reset for next time
        }

        result
    }
}

/// Remove a favorite by index; false when the index is out of range.
pub(crate) fn remove_favorite(favorites: &mut Vec<ServerFavorite>, idx: usize) -> bool {
    if idx < favorites.len() {
        favorites.remove(idx);
        true
    } else {
        false
    }
}

impl App {
    /// One settings window owns both connection setup and global preferences.
    /// Form edits stay in the pinned session until an explicit save/connect.
    pub(crate) fn show_settings_window(&mut self, ctx: &egui::Context) {
        let active = self.settings_index();
        let mut save = false;
        let mut cancel = false;
        let mut connect = false;
        let network = self.network_label(&self.sessions[active]);
        #[cfg(test)]
        self.settings_action_rects.clear();
        let available = (ctx.content_rect().size() - Vec2::splat(16.0)).max(Vec2::splat(100.0));
        let margin = if available.x < 440.0 || available.y < 300.0 {
            egui::Margin::symmetric(6, 4)
        } else {
            egui::Margin::symmetric(16, 10)
        };
        egui::Window::new("Settings")
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(true)
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(margin))
            .default_size(Vec2::new(580.0, 670.0).min(available))
            .min_size(Vec2::new(360.0, 280.0).min(available))
            .max_size(available)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                let palette = super::theme::palette(ctx);
                let labels = ["Connection", "Display", "Behavior", "About"];
                let font = egui::TextStyle::Button.resolve(ui.style());
                let tabs_width: f32 = labels
                    .iter()
                    .map(|label| {
                        ui.painter()
                            .layout_no_wrap((*label).into(), font.clone(), palette.text)
                            .size()
                            .x
                            + 2.0 * ui.spacing().button_padding.x
                            + ui.spacing().item_spacing.x
                    })
                    .sum();
                ui.horizontal(|ui| {
                    if tabs_width > ui.available_width() {
                        egui::ComboBox::from_id_salt("settings_section")
                            .width(ui.available_width().min(240.0))
                            .selected_text(labels[self.settings_tab])
                            .show_ui(ui, |ui| {
                                for (index, label) in labels.into_iter().enumerate() {
                                    ui.selectable_value(&mut self.settings_tab, index, label);
                                }
                            });
                    } else {
                        for (index, label) in labels.into_iter().enumerate() {
                            ui.selectable_value(&mut self.settings_tab, index, label);
                        }
                    }
                    if ui.available_width() > 80.0 {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            super::widgets::truncated(
                                ui,
                                RichText::new(&network).small().color(palette.muted),
                            );
                        });
                    }
                });
                ui.separator();
                if let Some(error) = self.sessions[active].connection_error() {
                    super::widgets::truncated(ui, RichText::new(error).color(palette.danger));
                }
                // Reserve exactly one action row, including the separator.
                // Explanatory text lives in the scrolling content and tooltips.
                let row = super::theme::control_height(ui).max(
                    ui.text_style_height(&egui::TextStyle::Button).ceil()
                        + 2.0 * ui.spacing().button_padding.y,
                );
                let footer_height =
                    row + 2.0 * ui.spacing().item_spacing.y + ui.spacing().item_spacing.x + 2.0;
                let content_height = (ui.available_height() - footer_height).max(0.0);
                // A long field or help line on a scrolled-off tab must never
                // enlarge the window and move the pinned actions out of view.
                let (body_rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), content_height),
                    egui::Sense::hover(),
                );
                let mut body = ui.new_child(egui::UiBuilder::new().max_rect(body_rect));
                body.set_clip_rect(ui.clip_rect().intersect(body_rect));
                ScrollArea::vertical()
                    .id_salt((
                        "settings_content",
                        self.sessions[active].id,
                        self.settings_tab,
                    ))
                    .max_height(content_height)
                    .auto_shrink([false, false])
                    .min_scrolled_height(0.0)
                    .show(&mut body, |ui| {
                        let tab = self.settings_tab;
                        if tab == 3 {
                            self.settings_tab_about(ui);
                        } else {
                            let App {
                                sessions,
                                settings,
                                favorites_ui,
                                windows,
                                ..
                            } = &mut *self;
                            let session = &mut sessions[active];
                            match tab {
                                0 => {
                                    connect |= session.settings_tab_connection(
                                        ui,
                                        &mut settings.server_favorites,
                                        favorites_ui,
                                    )
                                }
                                1 => {
                                    let mut display = settings.display();
                                    let mut dock = windows.sidebar.dock;
                                    session.settings_tab_display(ui, &mut display, &mut dock);
                                    settings.set_display(display);
                                    if dock != windows.sidebar.dock {
                                        windows.sidebar.dock = dock;
                                        windows.dirty = true;
                                    }
                                }
                                2 => session.settings_tab_behavior(
                                    ui,
                                    &mut settings.notifications_enabled,
                                    &mut settings.minimize_to_tray,
                                ),
                                _ => {}
                            }
                        }
                        if tab == 2 {
                            ui.checkbox(
                                &mut self.settings.resume_workspace,
                                "Restore workspace and reconnect on startup",
                            );
                            self.draw_automation_editor(ui, active);
                        }
                    });
                ui.separator();
                let footer_width = ui.available_width().min(available.x - margin.sum().x - 2.0);
                let tight = footer_width < font.size * 21.0 || footer_width < 360.0;
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if tight {
                            ui.spacing_mut().button_padding.x = 4.0;
                            ui.spacing_mut().item_spacing.x = 4.0;
                            // Three actions still fit on the smallest
                            // detached viewport, even with large chat text.
                            let size = (footer_width / 17.0).min(font.size);
                            ui.style_mut().override_font_id =
                                Some(egui::FontId::proportional(size));
                        }
                        let response = ui.button("Cancel").on_hover_text(
                            "Discard connection edits. Global preferences apply immediately.",
                        );
                        cancel = response.clicked();
                        #[cfg(test)]
                        self.settings_action_rects
                            .insert("cancel", (response.rect, ui.clip_rect()));
                        let label = if tight { "Save" } else { "Save & Close" };
                        let response = if self.settings_tab == 0 {
                            ui.button(label)
                        } else {
                            super::widgets::primary_button(ui, label)
                        }
                        .on_hover_text(
                            "Save preferences and connection defaults without reconnecting.",
                        );
                        save = response.clicked();
                        #[cfg(test)]
                        self.settings_action_rects
                            .insert("save", (response.rect, ui.clip_rect()));
                        if self.settings_tab == 0 {
                            let session = &self.sessions[active];
                            let label = if session.is_connected()
                                || session.is_connecting()
                                || session.has_worker()
                            {
                                "Reconnect"
                            } else {
                                "Connect"
                            };
                            let response = super::widgets::primary_button(ui, label);
                            connect |= response.clicked();
                            #[cfg(test)]
                            self.settings_action_rects
                                .insert("connect", (response.rect, ui.clip_rect()));
                        }
                    });
                });
            });
        // Global preferences remain live across sessions. They never adopt the
        // Connection tab's scratch form during an unrelated save.
        self.sessions[active].export_config(&mut self.settings);
        if cancel {
            self.cancel_settings_window();
        } else if connect {
            self.connect_settings_form();
        } else if save {
            self.close_settings_window();
        }
    }

    /// Save a validated form without changing the running endpoint.
    pub(crate) fn close_settings_window(&mut self) -> bool {
        let active = self.settings_index();
        if !self.sessions[active].validate_connection_form() {
            self.settings_tab = 0;
            return false;
        }
        self.save_settings_from(active);
        self.finish_settings_edit(active);
        true
    }

    fn finish_settings_edit(&mut self, index: usize) {
        self.sessions[index].show_connect_dialog = false;
        self.show_settings = false;
        self.settings_session = None;
        self.settings_form_before = None;
        self.favorites_ui = FavoritesUi::default();
    }

    /// A reconnect is explicit and validates before retiring any connection.
    /// In particular, a duplicate endpoint must leave the current socket alive.
    pub(crate) fn connect_settings_form(&mut self) -> bool {
        let index = self.settings_index();
        let endpoint = match self.sessions[index].session_from_form() {
            Ok(config) => config.logical_network_key(),
            Err(_) => {
                self.sessions[index].validate_connection_form();
                self.settings_tab = 0;
                return false;
            }
        };
        let duplicate = self.sessions.iter().enumerate().any(|(other, session)| {
            other != index
                && (session.is_connected()
                    || session.is_connecting()
                    || session.has_worker()
                    || session.has_pending_connect()
                    || session.awaiting_reconnect())
                && (session.logical_network_key().as_ref() == Some(&endpoint)
                    || session
                        .connection
                        .staged_config()
                        .is_some_and(|config| config.logical_network_key() == endpoint))
        });
        if duplicate {
            self.sessions[index].connection_error = Some(
                "This server already has an open connection. Select its status window to use it."
                    .into(),
            );
            self.settings_tab = 0;
            return false;
        }
        if !self.sessions[index].start_session_from_form() {
            self.settings_tab = 0;
            return false;
        }
        self.save_settings_from(index);
        self.finish_settings_edit(index);
        true
    }

    pub(crate) fn cancel_settings_window(&mut self) {
        let index = self.settings_index();
        self.sessions[index].export_config(&mut self.settings);
        self.cancel_connect(index);
        self.finish_settings_edit(index);
        // Global preferences and explicit favorites edits survive Cancel;
        // only the connection form is restored to its opening state.
        self.save_settings();
        self.drop_cancelled_new_sessions();
    }

    fn settings_tab_about(&mut self, ui: &mut egui::Ui) {
        ui.add_space(20.0);
        ui.vertical_centered(|ui| {
            ui.heading("Linefeed");
            ui.label(concat!("Version ", env!("CARGO_PKG_VERSION")));
            ui.add_space(10.0);
            ui.label("A cross-platform IRC client");
            ui.label(
                RichText::new("Built with Rust + egui")
                    .small()
                    .color(super::theme::palette(ui.ctx()).muted),
            );
            ui.add_space(20.0);
            ui.label(
                RichText::new(format!(
                    "{} / {}",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ))
                .small(),
            );
            ui.add_space(12.0);
            ui.separator();
            let mut automatic = self.settings.automatic_updates;
            if ui.checkbox(&mut automatic, "Automatic updates").changed() {
                self.set_automatic_updates(automatic);
            }
            ui.label(
                RichText::new("Downloads updates in the background and installs when you exit.")
                    .small(),
            );
            if let Some(time) = self.updater.last_check {
                ui.label(
                    RichText::new(format!(
                        "Last checked: {}",
                        super::helpers::epoch_time_formatted(time, "full")
                    ))
                    .small(),
                );
            }
            let busy = self.updater.busy();
            if ui
                .add_enabled(
                    !busy && self.updater.available(),
                    egui::Button::new("Check for updates"),
                )
                .clicked()
            {
                self.updater.check();
            }
            use crate::updater::Status;
            match &self.updater.status {
                Status::Idle => {}
                Status::Checking => {
                    ui.spinner();
                    ui.label("Checking for updates…");
                }
                Status::UpToDate => {
                    ui.label("You're up to date.");
                }
                Status::Available => {
                    ui.label("An update is available.");
                }
                Status::Downloading { received, total } => {
                    let fraction = if *total > 0 {
                        *received as f32 / *total as f32
                    } else {
                        0.0
                    };
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .show_percentage()
                            .text("Downloading update…"),
                    );
                }
                Status::Ready => {
                    ui.label("Update downloaded and verified.");
                }
                Status::Applying => {
                    ui.spinner();
                    ui.label("Preparing to restart…");
                }
                Status::Error(message) => {
                    ui.colored_label(super::theme::palette(ui.ctx()).danger, message);
                }
            }
            if let Some(offer) = &self.updater.offer {
                ui.label(format!("Version {} is available", offer.version));
                ui.hyperlink_to("Release notes", offer.release_url());
                if self.updater.download_available()
                    && self.updater.install_reason.is_none()
                    && ui
                        .add_enabled(!busy, egui::Button::new("Download update"))
                        .clicked()
                {
                    self.updater.download();
                }
            }
            if let Some(tx) = &self.updater.staged {
                ui.label(format!("Version {} is ready to install", tx.version));
                if self.updater.install_reason.is_none()
                    && ui
                        .add_enabled(!busy, egui::Button::new("Restart to update"))
                        .clicked()
                {
                    self.updater.restart_requested = true;
                }
            }
            if let Some(reason) = &self.updater.install_reason {
                ui.label(RichText::new(reason).small());
            }
            if self.updater.reset_available() {
                if ui
                    .button("Reset update state")
                    .on_hover_text(
                        "Deletes Linefeed's saved update recovery files, including any \
                         downloaded update and the backup of the previous version. Use it \
                         after installing a release yourself.",
                    )
                    .clicked()
                {
                    self.updater.reset_recovery();
                }
                ui.label(
                    RichText::new("Restart Linefeed afterwards to re-enable updates.").small(),
                );
            }
            ui.hyperlink_to(
                "Download releases",
                "https://github.com/faratech/linefeed/releases",
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reselecting_the_current_preset_keeps_credentials() {
        let mut session = Session::with_settings(Settings {
            logging_enabled: false,
            ..Settings::default()
        });
        session.server_host = "IRC.Libera.Chat".into();
        session.server_port = "6697".into();
        session.use_tls = true;
        session.password = "secret".into();
        session.auto_join_channels = "#rust".into();
        session.form_profile = Some("mine".into());
        session.select_network_preset("irc.libera.chat", "6697", true);
        assert_eq!(session.password, "secret");
        assert_eq!(session.auto_join_channels, "#rust");
        assert_eq!(session.form_profile.as_deref(), Some("mine"));

        // Another endpoint never receives them, even on the same host.
        for (port, tls) in [("7000", true), ("6697", false)] {
            session.server_port = port.into();
            session.use_tls = tls;
            session.password = "secret".into();
            session.select_network_preset("irc.libera.chat", "6697", true);
            assert!(session.password.is_empty(), "{port} {tls}");
        }
        session.password = "secret".into();
        session.select_network_preset("irc.oftc.net", "6697", true);
        assert!(session.password.is_empty());
        assert_eq!(session.server_host, "irc.oftc.net");
    }

    #[test]
    fn channel_list_refresh_mirrors_list_elist_logic() {
        // No ELIST=U: plain LIST plus the client-side min-users filter.
        assert_eq!(
            channel_list_refresh_request(5, ""),
            (IrcCommand::List(None), true)
        );
        assert_eq!(
            channel_list_refresh_request(5, "CT"),
            (IrcCommand::List(None), true)
        );
        // ELIST=U: server-side >N filter, no client-side filter.
        assert_eq!(
            channel_list_refresh_request(5, "U"),
            (IrcCommand::List(Some(">4".into())), false)
        );
        assert_eq!(
            channel_list_refresh_request(5, "ctu"),
            (IrcCommand::List(Some(">4".into())), false)
        );
        // No minimum: unfiltered either way.
        assert_eq!(
            channel_list_refresh_request(0, ""),
            (IrcCommand::List(None), false)
        );
        assert_eq!(
            channel_list_refresh_request(0, "U"),
            (IrcCommand::List(None), false)
        );
    }

    #[test]
    fn channel_list_join_keeps_window_open_when_send_fails() {
        let mut app = Session::with_settings(Settings::default());
        app.show_channel_list = true;
        app.channel_list_selected = Some("#room".into());

        assert!(!app.join_from_channel_list("#room".into()));
        assert!(app.show_channel_list);
        assert_eq!(app.channel_list_selected.as_deref(), Some("#room"));
        assert!(app.server_messages.iter().any(|message| {
            message
                .content
                .contains("Not connected - join #room was not sent")
        }));
    }

    fn test_app(persisted: Settings) -> App {
        let mut app = App::with_settings(persisted, crate::gui::windows::LayoutFile::default());
        app.start(None);
        app
    }

    #[test]
    fn settings_close_keeps_window_open_on_invalid_connection_form() {
        let mut app = test_app(Settings::default());
        app.show_settings = true;
        app.settings_tab = 1;
        app.sessions[0].server_port = "abc".into();

        assert!(!app.close_settings_window());
        assert!(app.show_settings);
        assert_eq!(app.settings_tab, 0);
        assert!(app.sessions[0].connection_error().is_some());
        assert!(app.settings_file.is_none(), "an invalid form was saved");
    }

    #[test]
    fn cancelled_connect_edits_are_restored_from_persisted_settings() {
        let persisted = Settings {
            server_host: "persisted.example".into(),
            server_port: "6697".into(),
            nickname: "persistednick".into(),
            password: "persisted-pass".into(),
            sasl_password: "persisted-sasl".into(),
            ..Settings::default()
        };
        let mut app = test_app(persisted);
        let session = &mut app.sessions[0];
        session.server_host = "scratch.example".into();
        session.server_port = "1234".into();
        session.nickname = "scratchnick".into();
        session.password = "scratch-pass".into();
        session.sasl_password = "scratch-sasl".into();
        session.auto_perform = "/ns identify scratch-pass".into();
        app.favorites_ui.new_name = "scratch".into();
        app.favorites_ui.show_save_dialog = true;

        app.cancel_connect(0);

        let session = &app.sessions[0];
        assert_eq!(session.server_host, "persisted.example");
        assert_eq!(session.nickname, "persistednick");
        assert!(!session.show_connect_dialog);
        assert!(app.favorites_ui.new_name.is_empty());
        assert!(!app.favorites_ui.show_save_dialog);
        // What a later unrelated save would persist no longer carries the
        // cancelled credentials.
        let snapshot = session.get_settings();
        assert_eq!(snapshot.password, "persisted-pass");
        assert_eq!(snapshot.sasl_password, "persisted-sasl");
        assert!(snapshot.auto_perform.is_empty());
    }

    #[test]
    fn cancelled_connect_dialog_drops_a_stale_favorite_selection() {
        let mut app = test_app(Settings {
            server_favorites: vec![ServerFavorite::default()],
            ..Settings::default()
        });
        // A selection the list no longer covers (#268).
        app.favorites_ui.selected = Some(1);
        app.cancel_connect(0);
        assert_eq!(app.favorites_ui.selected, None);
    }

    #[test]
    fn deleting_a_favorite_ignores_an_out_of_range_index() {
        let mut favorites = vec![ServerFavorite::default()];
        assert!(!remove_favorite(&mut favorites, 1));
        assert_eq!(favorites.len(), 1);
        assert!(remove_favorite(&mut favorites, 0));
        assert!(favorites.is_empty());
    }

    /// An app whose active session's Connection form holds invalid and
    /// unsaved scratch edits over a clean persisted configuration. Saves
    /// land in `app.settings_file`, never on disk.
    fn app_with_dirty_connection_form() -> App {
        let persisted = Settings {
            server_host: "persisted.example".into(),
            server_port: "6697".into(),
            nickname: "persistednick".into(),
            automatic_updates: true,
            server_favorites: vec![ServerFavorite::default(), ServerFavorite::default()],
            list_min_users: 0,
            logging_enabled: false,
            ..Settings::default()
        };
        let mut app = test_app(persisted);
        let session = &mut app.sessions[0];
        session.server_port = "abc".into();
        session.password = "scratch-pass".into();
        session.sasl_username = "scratch-user".into();
        session.sasl_password = "scratch-sasl".into();
        session.auto_perform = "/ns identify scratch-pass".into();
        app
    }

    /// What was saved, which must not carry the dirty Connection form.
    fn saved_without_the_form(app: &App) -> Settings {
        let saved = app.settings_file.clone().expect("nothing was saved");
        assert_eq!(saved.server_port, "6697");
        assert_eq!(saved.nickname, "persistednick");
        assert!(saved.password.is_empty(), "scratch password persisted");
        assert!(saved.sasl_username.is_empty());
        assert!(saved.sasl_password.is_empty());
        assert!(saved.auto_perform.is_empty());
        saved
    }

    #[test]
    fn automatic_updates_toggle_persists_without_the_unvalidated_connection_form() {
        let mut app = app_with_dirty_connection_form();
        app.set_automatic_updates(false);
        assert!(!saved_without_the_form(&app).automatic_updates);
    }

    #[test]
    fn deleting_a_favorite_persists_without_the_unvalidated_connection_form() {
        let mut app = app_with_dirty_connection_form();
        // What the Delete button does.
        assert!(remove_favorite(&mut app.settings.server_favorites, 0));
        app.sessions[0].save_config();
        app.process_events();
        assert_eq!(saved_without_the_form(&app).server_favorites.len(), 1);
    }

    #[test]
    fn channel_list_minimum_persists_without_the_unvalidated_connection_form() {
        let mut app = app_with_dirty_connection_form();
        app.sessions[0].list_min_users = 12;
        app.sessions[0].save_list_min_users();
        app.process_events();
        assert_eq!(saved_without_the_form(&app).list_min_users, 12);
        // Every session picks the new minimum up.
        assert_eq!(app.sessions[0].list_min_users, 12);
    }

    #[test]
    fn closing_the_channel_list_after_a_join_does_not_persist_the_connection_form() {
        let mut app = app_with_dirty_connection_form();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let session = &mut app.sessions[0];
        session.test_set_registered(tx);
        session.show_channel_list = true;
        session.list_min_users = 3;

        assert!(session.join_from_channel_list("#room".into()));
        assert!(!session.show_channel_list);
        app.process_events();
        assert_eq!(saved_without_the_form(&app).list_min_users, 3);
    }

    #[test]
    fn a_valid_scratch_form_is_not_persisted_by_an_unrelated_save() {
        let mut app = app_with_dirty_connection_form();
        // Valid, but still unsaved scratch: only Connect or a validated
        // Settings close may persist it (#316).
        app.sessions[0].server_port = "6667".into();
        app.set_automatic_updates(false);
        saved_without_the_form(&app);
    }

    #[test]
    fn validated_settings_close_still_persists_the_whole_form() {
        let mut app = app_with_dirty_connection_form();
        app.sessions[0].server_port = "6667".into();
        app.show_settings = true;

        assert!(
            app.close_settings_window(),
            "{:?}",
            app.sessions[0].connection_error()
        );
        assert!(!app.show_settings);
        assert_eq!(app.settings_file.as_ref().unwrap().server_port, "6667");
    }

    fn list_row(app: &mut Session, channel: &str, users: &str) {
        app.handle_numeric(
            crate::irc::numerics::RPL_LIST,
            &[
                "me".to_string(),
                channel.to_string(),
                users.to_string(),
                "topic".to_string(),
            ],
        );
    }

    #[test]
    fn min_users_filter_is_fixed_for_a_whole_streaming_list_response() {
        let mut app = Session::with_settings(Settings::default());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.test_set_registered(tx);
        app.list_min_users = 5;

        app.refresh_channel_list();
        app.handle_numeric(
            crate::irc::numerics::RPL_LISTSTART,
            &["me".to_string(), "Channel".to_string(), "Users".to_string()],
        );
        list_row(&mut app, "#tiny", "3");
        list_row(&mut app, "#first", "10");
        // The user drags Min (or changes it in Settings -> Behavior) while
        // the 322 replies are still streaming in (#317).
        app.list_min_users = 50;
        list_row(&mut app, "#second", "10");
        list_row(&mut app, "#tiny2", "4");
        app.handle_numeric(
            crate::irc::numerics::RPL_LISTEND,
            &["me".to_string(), "End".to_string()],
        );

        let names: Vec<&str> = app.channel_list.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["#first", "#second"]);
    }

    #[test]
    fn slash_list_snapshots_the_min_users_filter_for_its_response() {
        let mut app = Session::with_settings(Settings::default());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.test_set_registered(tx);
        app.list_min_users = 5;

        app.process_command("/list");
        app.list_min_users = 50;
        list_row(&mut app, "#kept", "10");
        list_row(&mut app, "#dropped", "4");

        let names: Vec<&str> = app.channel_list.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["#kept"]);
    }

    #[test]
    fn saving_a_favorite_persists_only_the_favorites_list() {
        let mut app = app_with_dirty_connection_form();
        app.sessions[0].server_port = "6667".into();
        // What the Save button does.
        let favorite = app.sessions[0].form_as_favorite("mine").unwrap();
        app.settings.server_favorites.push(favorite);
        app.sessions[0].save_config();
        app.process_events();

        let saved = saved_without_the_form(&app);
        assert_eq!(saved.server_favorites.len(), 3);
        let favorite = saved.server_favorites.last().unwrap();
        assert_eq!(favorite.name, "mine");
        assert_eq!(
            favorite.password, "scratch-pass",
            "favorites keep credentials"
        );
    }

    #[test]
    fn ignore_commands_persist_only_the_ignore_list() {
        let mut app = app_with_dirty_connection_form();
        app.sessions[0].process_command("/ignore troll");
        app.process_events();
        assert_eq!(saved_without_the_form(&app).ignore_list, ["troll"]);

        app.sessions[0].process_command("/unignore troll");
        app.process_events();
        assert!(saved_without_the_form(&app).ignore_list.is_empty());
    }

    #[test]
    fn perform_commands_persist_only_the_auto_perform_list() {
        let mut app = app_with_dirty_connection_form();
        // The form is still for the defaults' server; its other fields hold
        // unsaved scratch.
        app.sessions[0].server_port = "6697".into();
        app.sessions[0].auto_perform.clear();
        app.sessions[0].process_command("/perform /mode +i");
        app.process_events();
        let saved = app.settings_file.clone().unwrap();
        assert_eq!(saved.auto_perform, "/mode +i");
        assert_eq!(saved.server_port, "6697");
        assert!(saved.password.is_empty());
        assert!(saved.sasl_username.is_empty());

        app.sessions[0].process_command("/perform clear");
        app.process_events();
        let saved = app.settings_file.clone().unwrap();
        assert!(saved.auto_perform.is_empty());
        assert!(saved.password.is_empty());
    }

    #[test]
    fn an_unreadable_settings_file_is_never_overwritten() {
        let mut app = app_with_dirty_connection_form();
        // The file existed at startup but could not be read.
        app.settings_writable = false;
        app.set_automatic_updates(false);
        assert!(remove_favorite(&mut app.settings.server_favorites, 0));
        app.sessions[0].save_config();
        app.sessions[0].process_command("/ignore troll");
        app.process_events();
        assert!(
            app.settings_file.is_none(),
            "a read failure must disable saving, not write defaults over the file"
        );
    }

    #[test]
    fn a_missing_settings_file_is_created_by_the_first_save() {
        let mut app = app_with_dirty_connection_form();
        assert!(app.settings_file.is_none());
        app.set_automatic_updates(false);
        let saved = app.settings_file.as_ref().expect("file created");
        assert!(!saved.automatic_updates);
        assert!(saved.password.is_empty());
    }

    fn registered_editor() -> (App, tokio::sync::mpsc::UnboundedReceiver<IrcCommand>) {
        let mut app = test_app(Settings {
            server_host: "live.example".into(),
            nickname: "me".into(),
            logging_enabled: false,
            ..Settings::default()
        });
        assert!(app.sessions[0].start_session_from_form());
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        app.sessions[0].test_set_registered(tx);
        app.sessions[0].show_connect_dialog = false;
        app.open_settings(app.sessions[0].id);
        (app, rx)
    }

    #[test]
    fn saving_connection_edits_does_not_change_the_live_connection() {
        let (mut app, mut outgoing) = registered_editor();
        app.sessions[0].server_host = "saved.example".into();
        app.sessions[0].sasl_username = "account".into();
        app.sessions[0].sasl_password = "new-secret".into();
        assert!(app.close_settings_window());
        assert!(app.sessions[0].is_connected());
        assert_eq!(
            app.sessions[0].active_server_config().unwrap().host,
            "live.example"
        );
        let saved = app.settings_file.as_ref().unwrap();
        assert_eq!(saved.server_host, "saved.example");
        assert_eq!(saved.sasl_username, "account");
        assert_eq!(saved.sasl_password, "new-secret");
        assert!(outgoing.try_recv().is_err());
    }

    #[test]
    fn reconnect_validates_before_retiring_the_live_connection() {
        let (mut app, mut outgoing) = registered_editor();
        app.sessions[0].server_port = "invalid".into();
        assert!(!app.connect_settings_form());
        assert!(app.show_settings);
        assert!(app.sessions[0].is_connected());
        assert!(outgoing.try_recv().is_err());
        app.sessions[0].server_port = "6697".into();
        assert!(app.connect_settings_form());
        assert!(!app.show_settings);
        assert!(app.sessions[0].is_closing());
        assert!(matches!(outgoing.try_recv().unwrap(), IrcCommand::Quit(_)));
        assert!(app.sessions[0].has_pending_connect());
    }

    #[test]
    fn a_duplicate_connect_leaves_the_current_connection_running() {
        let (mut app, mut outgoing) = registered_editor();
        let second = app.add_session();
        app.sessions[second].apply_unprofiled_endpoint("other.example", "6697", true);
        assert!(app.sessions[second].start_session_from_form());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.sessions[second].test_set_registered(tx);
        app.sessions[0].apply_unprofiled_endpoint("OTHER.example", "6697", true);
        assert!(!app.connect_settings_form());
        assert!(app.sessions[0].is_connected());
        assert_eq!(
            app.sessions[0].active_server_config().unwrap().host,
            "live.example"
        );
        assert!(outgoing.try_recv().is_err());
        assert!(
            app.sessions[0]
                .connection_error()
                .unwrap()
                .contains("already")
        );
    }

    #[test]
    fn a_staged_duplicate_also_leaves_the_current_connection_running() {
        let (mut app, mut outgoing) = registered_editor();
        let second = app.add_session();
        app.sessions[second].apply_unprofiled_endpoint("other.example", "6697", true);
        assert!(app.sessions[second].start_session_from_form());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.sessions[second].test_set_registered(tx);
        app.sessions[second].apply_unprofiled_endpoint("next.example", "6697", true);
        assert!(app.sessions[second].switch_session_from_form("Switching"));
        app.sessions[0].apply_unprofiled_endpoint("next.example", "6697", true);
        assert!(!app.connect_settings_form());
        assert!(app.sessions[0].is_connected());
        assert!(outgoing.try_recv().is_err());
    }

    #[test]
    fn cancel_restores_this_sessions_profile_and_keeps_global_preferences() {
        let (mut app, mut outgoing) = registered_editor();
        let favorite = ServerFavorite {
            id: "favorite-id".into(),
            name: "Favorite".into(),
            host: "favorite.example".into(),
            port: "6697".into(),
            nickname: "me".into(),
            sasl_username: "original".into(),
            sasl_password: "original-secret".into(),
            ..ServerFavorite::default()
        };
        // Reopen with this profile as the form's original state.
        app.show_settings = false;
        app.sessions[0].load_favorite(&favorite);
        app.open_settings(app.sessions[0].id);
        app.sessions[0].apply_unprofiled_endpoint("scratch.example", "6697", true);
        app.sessions[0].hide_join_part = true;
        app.cancel_settings_window();
        assert!(!app.show_settings);
        assert_eq!(app.sessions[0].server_host, "favorite.example");
        assert_eq!(app.sessions[0].sasl_password, "original-secret");
        assert_eq!(app.sessions[0].form_profile.as_deref(), Some("favorite-id"));
        assert!(app.settings.hide_join_part);
        assert_eq!(app.settings.server_host, "live.example");
        assert!(app.sessions[0].is_connected());
        assert!(outgoing.try_recv().is_err());
    }

    #[test]
    fn updating_a_favorite_preserves_identity_without_saving_form_defaults() {
        let mut app = test_app(Settings {
            server_host: "defaults.example".into(),
            nickname: "me".into(),
            logging_enabled: false,
            server_favorites: vec![ServerFavorite {
                id: "stable-id".into(),
                name: "Profile".into(),
                host: "old.example".into(),
                port: "6697".into(),
                nickname: "me".into(),
                auto_connect: true,
                password: "old-password".into(),
                ..ServerFavorite::default()
            }],
            ..Settings::default()
        });
        app.sessions[0].load_favorite(&app.settings.server_favorites[0]);
        app.sessions[0].apply_unprofiled_endpoint("new.example", "6697", true);
        assert!(app.sessions[0].update_favorite(&mut app.settings.server_favorites, "stable-id"));
        app.process_events();
        let saved = app.settings_file.as_ref().unwrap();
        assert_eq!(saved.server_host, "defaults.example");
        let favorite = &saved.server_favorites[0];
        assert_eq!(favorite.id, "stable-id");
        assert!(favorite.auto_connect);
        assert_eq!(favorite.host, "new.example");
        assert!(favorite.password.is_empty());
        assert_eq!(app.sessions[0].form_profile.as_deref(), Some("stable-id"));
    }

    #[test]
    fn the_connection_editor_exposes_authentication_and_automation_while_connected() {
        let (mut app, mut outgoing) = registered_editor();
        let ctx = egui::Context::default();
        // Inspect every section, including the initially collapsed options.
        ctx.memory_mut(|memory| memory.set_everything_is_visible(true));
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 2400.0),
                )),
                ..Default::default()
            },
            |ui| {
                let App {
                    sessions,
                    settings,
                    favorites_ui,
                    ..
                } = &mut app;
                assert!(!sessions[0].settings_tab_connection(
                    ui,
                    &mut settings.server_favorites,
                    favorites_ui
                ));
            },
        );
        output.textures_delta.clear();
        fn collect(shape: &egui::Shape, texts: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => texts.push(text.galley.text().to_string()),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, texts);
                    }
                }
                _ => {}
            }
        }
        let mut texts = Vec::new();
        for shape in &output.shapes {
            collect(&shape.shape, &mut texts);
        }
        for required in [
            "SASL Authentication",
            "SASL User:",
            "SASL Pass:",
            "Client cert:",
            "Client key:",
            "On Connect",
            "Auto-join:",
            "Auto-perform (one command per line):",
        ] {
            assert!(
                texts.iter().any(|text| text == required),
                "missing {required}: {texts:?}"
            );
        }
        assert!(app.sessions[0].is_connected());
        assert!(outgoing.try_recv().is_err());
    }

    #[test]
    fn settings_footer_buttons_fit_and_work_in_compact_viewports() {
        for (size, connected, font_size) in [
            (egui::vec2(640.0, 480.0), false, 15.0),
            (egui::vec2(320.0, 240.0), false, 15.0),
            (egui::vec2(640.0, 480.0), true, 15.0),
            (egui::vec2(320.0, 240.0), true, 15.0),
            (egui::vec2(640.0, 480.0), false, 24.0),
            (egui::vec2(320.0, 240.0), true, 24.0),
        ] {
            for action in ["save", "cancel"] {
                let mut app = test_app(Settings {
                    server_host: "irc.example".into(),
                    nickname: "me".into(),
                    font_size,
                    logging_enabled: false,
                    ..Settings::default()
                });
                let (outgoing, _commands) = tokio::sync::mpsc::unbounded_channel();
                if connected {
                    app.sessions[0].test_set_registered(outgoing);
                }
                app.open_settings(app.sessions[0].id);
                if action == "cancel" {
                    app.sessions[0].server_port = "invalid".into();
                    assert!(!app.sessions[0].validate_connection_form());
                }
                let ctx = egui::Context::default();
                app.apply_display(&ctx);
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                let frame = |app: &mut App, events: Vec<egui::Event>| {
                    let mut output = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            events,
                            ..Default::default()
                        },
                        |ui| {
                            if app.show_settings {
                                app.show_settings_window(ui.ctx());
                            }
                        },
                    );
                    output.textures_delta.clear();
                };
                // New egui windows need an initial sizing pass before placement settles.
                for _ in 0..3 {
                    frame(&mut app, Vec::new());
                }
                for required in ["connect", "save", "cancel"] {
                    let (rect, clip) = app.settings_action_rects[required];
                    assert!(
                        screen.contains_rect(rect),
                        "{size:?} at {font_size}: {required} {rect:?} outside viewport {screen:?}"
                    );
                    assert!(
                        clip.contains_rect(rect),
                        "{size:?} at {font_size}: {required} {rect:?} clipped by {clip:?}"
                    );
                }
                let point = app.settings_action_rects[action].0.center();
                app.sessions[0].nickname = "edited".into();
                for pressed in [true, false] {
                    frame(
                        &mut app,
                        vec![
                            egui::Event::PointerMoved(point),
                            egui::Event::PointerButton {
                                pos: point,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                    );
                }
                assert!(
                    !app.show_settings,
                    "{size:?}: {action} could not be clicked"
                );
                let expected = if action == "save" { "edited" } else { "me" };
                assert_eq!(app.settings_file.as_ref().unwrap().nickname, expected);
            }
        }
    }

    #[test]
    fn saving_or_connecting_a_favorite_does_not_overwrite_quick_connect_defaults() {
        let mut app = test_app(Settings {
            server_host: "quick.example".into(),
            nickname: "quicknick".into(),
            sasl_username: "quickuser".into(),
            sasl_password: "quickpassword".into(),
            logging_enabled: false,
            server_favorites: vec![ServerFavorite {
                id: "fav-id".into(),
                name: "Work".into(),
                host: "work.example".into(),
                port: "6697".into(),
                nickname: "worknick".into(),
                sasl_username: "workuser".into(),
                sasl_password: "worksecret".into(),
                ..ServerFavorite::default()
            }],
            ..Settings::default()
        });
        app.sessions[0].load_favorite(&app.settings.server_favorites[0]);
        app.open_settings(app.sessions[0].id);
        assert!(app.close_settings_window());
        assert_eq!(app.settings.server_host, "quick.example");
        assert_eq!(app.settings.sasl_username, "quickuser");
        assert_eq!(app.settings.sasl_password, "quickpassword");
        assert_eq!(
            app.settings_file.as_ref().unwrap().server_host,
            "quick.example"
        );
        assert_eq!(
            app.settings_file.as_ref().unwrap().sasl_password,
            "quickpassword"
        );
    }
}
