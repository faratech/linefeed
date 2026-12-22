//! Small building blocks the redesigned window is drawn from.

use egui::Color32;

use super::{fonts, theme};

/// Emphasised text: the semibold cut of the interface font.
pub(crate) fn strong(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text).family(fonts::semibold())
}

/// Size a badge to its digits and the actual fallback font.
fn badge_size(galley: &egui::Galley) -> egui::Vec2 {
    let height = (galley.size().y + 3.0).ceil().max(18.0);
    egui::vec2((galley.size().x + 10.0).max(height).max(22.0), height)
}

pub(crate) fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let palette = theme::palette(ui.ctx());
    ui.add(egui::Button::new(strong(text).color(palette.on_accent)).fill(palette.accent))
}

/// A quiet caption action with a full pointer target and visible keyboard focus.
pub(crate) fn window_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.scope(|ui| {
        let height = theme::metrics(ui.ctx()).list_height(ui, true);
        let palette = theme::palette(ui.ctx());
        ui.spacing_mut().interact_size.y = height;
        ui.spacing_mut().button_padding = egui::vec2(7.0, 2.0);
        let resting = &mut ui.visuals_mut().widgets.inactive;
        resting.weak_bg_fill = Color32::TRANSPARENT;
        resting.bg_stroke = egui::Stroke::NONE;
        let button = egui::Button::new(egui::RichText::new(text).small().color(palette.muted))
            .min_size(egui::vec2(height, height));
        let response = ui.add(button);
        focus_ring(
            ui,
            &response,
            response.rect,
            theme::metrics(ui.ctx()).radius as f32,
        );
        response
    })
    .inner
}

/// A count in a pill, such as a conversation's unread messages.
pub(crate) fn badge(ui: &mut egui::Ui, text: &str, fill: Color32) -> egui::Response {
    let palette = theme::palette(ui.ctx());
    let size = egui::TextStyle::Small.resolve(ui.style()).size;
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::new(size, fonts::semibold()),
        palette.on_accent,
    );
    let pill = badge_size(&galley);
    let (rect, response) = ui.allocate_exact_size(pill, egui::Sense::hover());
    ui.painter().rect_filled(rect, rect.height() / 2.0, fill);
    ui.painter().galley(
        rect.center() - galley.size() / 2.0,
        galley,
        palette.on_accent,
    );
    response
}

/// A flat text button as tall as a control, optionally with a count badge
/// after its label.
pub(crate) fn badge_button(
    ui: &mut egui::Ui,
    label: &str,
    count: Option<(&str, Color32)>,
) -> egui::Response {
    let palette = theme::palette(ui.ctx());
    let height = theme::control_height(ui);
    let text = ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::TextStyle::Button.resolve(ui.style()),
        palette.text,
    );
    let small = egui::TextStyle::Small.resolve(ui.style()).size;
    let pill = count.map(|(count, fill)| {
        let galley = ui.painter().layout_no_wrap(
            count.to_owned(),
            egui::FontId::new(small, fonts::semibold()),
            palette.on_accent,
        );
        let width = badge_size(&galley).x;
        (galley, fill, width)
    });
    let padding = 10.0;
    let width =
        padding * 2.0 + text.size().x + pill.as_ref().map_or(0.0, |(_, _, width)| 8.0 + width);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let radius = theme::metrics(ui.ctx()).radius as f32;
    if response.hovered() {
        ui.painter().rect_filled(rect, radius, palette.raise);
    }
    focus_ring(ui, &response, rect, radius);
    let text_pos = egui::pos2(rect.left() + padding, rect.center().y - text.size().y / 2.0);
    let text_width = text.size().x;
    ui.painter().galley(text_pos, text, palette.text);
    if let Some((galley, fill, pill_width)) = pill {
        let pill_rect = egui::Rect::from_center_size(
            egui::pos2(
                text_pos.x + text_width + 8.0 + pill_width / 2.0,
                rect.center().y,
            ),
            badge_size(&galley),
        );
        ui.painter()
            .rect_filled(pill_rect, pill_rect.height() / 2.0, fill);
        ui.painter().galley(
            pill_rect.center() - galley.size() / 2.0,
            galley,
            palette.on_accent,
        );
    }
    response
}

/// The outline a hand-painted control shows while it has the keyboard
/// focus, so that Tab can be followed by eye.
fn focus_ring(ui: &egui::Ui, response: &egui::Response, rect: egui::Rect, radius: f32) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            radius,
            egui::Stroke::new(2.0, theme::palette(ui.ctx()).accent),
            egui::StrokeKind::Inside,
        );
    }
}

/// One full-width conversation row. `add` lays out its contents, labels inside
/// do not take the click. `label` names the row to assistive technology.
pub(crate) fn list_row(
    ui: &mut egui::Ui,
    selected: bool,
    label: &str,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let height = theme::metrics(ui.ctx()).list_height(ui, false);
    list_row_at_height(ui, height, selected, label, add)
}

pub(crate) fn list_row_at_height(
    ui: &mut egui::Ui,
    height: f32,
    selected: bool,
    label: &str,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    list_row_sensing(ui, height, selected, label, egui::Sense::click(), add)
}

/// `list_row_at_height` for a list that decides which rows take focus.
pub(crate) fn list_row_sensing(
    ui: &mut egui::Ui,
    height: f32,
    selected: bool,
    label: &str,
    sense: egui::Sense,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let palette = theme::palette(ui.ctx());
    let radius = theme::metrics(ui.ctx()).radius as f32;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), sense);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    if selected {
        ui.painter().rect_filled(rect, radius, palette.active_row());
        let indicator = egui::Rect::from_center_size(
            rect.left_center() + egui::vec2(2.0, 0.0),
            egui::vec2(3.0, (height - 12.0).max(8.0)),
        );
        ui.painter().rect_filled(indicator, 2.0, palette.accent);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, radius, palette.raise);
    }
    focus_ring(ui, &response, rect, radius);
    let mut content = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(10.0, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    content.style_mut().interaction.selectable_labels = false;
    content.set_clip_rect(ui.clip_rect().intersect(rect));
    content.spacing_mut().interact_size.y = height;
    add(&mut content);
    response
}

/// `ScrollArea::show_rows` for rows that take keyboard focus. Only the rows
/// in view are built, however long the list is (#470), and two more on each
/// side so that Tab and the arrow keys can step past either edge, over a
/// heading that takes no focus if need be. A row's widgets keep their
/// ids, and so their focus, wherever it scrolls to: `show_rows` counts one
/// id per row, which a row drawn with a child `Ui` overruns.
pub(crate) fn virtual_rows(
    area: egui::ScrollArea,
    ui: &mut egui::Ui,
    row_height: f32,
    rows: usize,
    mut add: impl FnMut(&mut egui::Ui, usize),
) {
    area.show_viewport(ui, |ui, viewport| {
        let spacing = ui.spacing().item_spacing.y;
        let pitch = row_height + spacing;
        ui.set_height((pitch * rows as f32 - spacing).max(0.0));
        let first = ((viewport.min.y / pitch).floor().max(0.0) as usize)
            .saturating_sub(2)
            .min(rows);
        let last = ((viewport.max.y / pitch).ceil().max(0.0) as usize + 2).min(rows);
        let content = ui.max_rect();
        let base = ui.scope_id();
        for row in first..last {
            let top = content.top() + row as f32 * pitch;
            let rect = egui::Rect::from_x_y_ranges(content.x_range(), top..=top + row_height);
            let id = base.with(("virtual_row", row));
            ui.scope_builder(egui::UiBuilder::new().scope_id(id).max_rect(rect), |ui| {
                add(ui, row)
            });
        }
    });
}

/// Widest a chip's text is drawn before it is cut with an ellipsis.
pub(crate) const CHIP_MAX_TEXT: f32 = 220.0;

/// A list row sized to its contents, for a list laid out across the window:
/// `text`, then an optional count badge. `label` names it to assistive
/// technology and shows on hover when the text was cut.
pub(crate) fn chip(
    ui: &mut egui::Ui,
    selected: bool,
    label: &str,
    text: egui::RichText,
    badge: Option<(&str, Color32)>,
) -> egui::Response {
    let palette = theme::palette(ui.ctx());
    let metrics = theme::metrics(ui.ctx());
    let height = metrics.list_height(ui, false);
    let radius = metrics.radius as f32;
    let galley = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        CHIP_MAX_TEXT,
        egui::TextStyle::Button,
    );
    let small = egui::TextStyle::Small.resolve(ui.style()).size;
    let badge = badge.map(|(count, fill)| {
        let galley = ui.painter().layout_no_wrap(
            count.to_owned(),
            egui::FontId::new(small, fonts::semibold()),
            palette.on_accent,
        );
        let width = badge_size(&galley).x;
        (galley, fill, width)
    });
    let padding = 10.0;
    let badge_room = badge.as_ref().map_or(0.0, |(_, _, width)| width + 8.0);
    let size = egui::vec2(padding * 2.0 + galley.size().x + badge_room, height);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    if selected {
        ui.painter().rect_filled(rect, radius, palette.active_row());
    } else if response.hovered() {
        ui.painter().rect_filled(rect, radius, palette.raise);
    }
    focus_ring(ui, &response, rect, radius);
    let cut = galley.elided;
    ui.painter().galley(
        egui::pos2(
            rect.left() + padding,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        palette.text,
    );
    if let Some((galley, fill, width)) = badge {
        let pill = egui::Rect::from_center_size(
            egui::pos2(rect.right() - padding - width / 2.0, rect.center().y),
            badge_size(&galley),
        );
        ui.painter().rect_filled(pill, pill.height() / 2.0, fill);
        ui.painter().galley(
            pill.center() - galley.size() / 2.0,
            galley,
            palette.on_accent,
        );
    }
    if cut {
        response.on_hover_text(label)
    } else {
        response
    }
}

/// A handle to drag something by: six dots in a `size` box. Dots rather
/// than a glyph, which would depend on the fonts installed.
pub(crate) fn grip(ui: &mut egui::Ui, size: egui::Vec2, label: &str) -> egui::Response {
    let palette = theme::palette(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let color = if response.hovered() || response.dragged() {
        palette.text
    } else {
        palette.faint
    };
    // Two rows of three across a wide handle, three rows of two in a tall one.
    let (cols, rows) = if size.x >= size.y { (3, 2) } else { (2, 3) };
    let step = 5.0;
    let origin =
        rect.center() - egui::vec2((cols - 1) as f32 * step, (rows - 1) as f32 * step) / 2.0;
    for col in 0..cols {
        for row in 0..rows {
            ui.painter().circle_filled(
                origin + egui::vec2(col as f32 * step, row as f32 * step),
                1.5,
                color,
            );
        }
    }
    focus_ring(ui, &response, rect, 6.0);
    response
}

/// One line of text, cut with an ellipsis where it does not fit. The full
/// text shows on hover when it was cut.
pub(crate) fn truncated(ui: &mut egui::Ui, text: egui::RichText) -> egui::Response {
    ui.add(egui::Label::new(text).truncate())
}

/// The heading of a group in a list.
/// Cut with an ellipsis where it does not fit, so a long network name
/// cannot hold a narrow list open.
pub(crate) fn section_label(ui: &mut egui::Ui, text: &str) {
    let palette = theme::palette(ui.ctx());
    ui.add(
        egui::Label::new(
            egui::RichText::new(text.to_uppercase())
                .small()
                .family(fonts::semibold())
                .color(palette.muted),
        )
        .truncate(),
    );
}

/// A status dot: filled, or a ring so that it differs by shape as well as
/// by colour.
pub(crate) fn dot(ui: &mut egui::Ui, color: Color32, filled: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    if filled {
        ui.painter().circle_filled(rect.center(), 5.0, color);
    } else {
        ui.painter()
            .circle_stroke(rect.center(), 4.0, egui::Stroke::new(2.0, color));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::theme::{self, Density, DisplayPrefs, Palette};

    fn frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        add: impl FnMut(&mut egui::Ui),
    ) -> egui::FullOutput {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                events,
                ..Default::default()
            },
            add,
        );
        output.textures_delta.clear();
        output
    }

    fn shapes(output: &egui::FullOutput) -> Vec<egui::Shape> {
        fn flatten(shape: &egui::Shape, out: &mut Vec<egui::Shape>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| flatten(s, out)),
                other => out.push(other.clone()),
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            flatten(&clipped.shape, &mut out);
        }
        out
    }

    fn texts(output: &egui::FullOutput) -> Vec<String> {
        shapes(output)
            .into_iter()
            .filter_map(|shape| match shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_list_row_fills_the_width_and_follows_the_conversation_height() {
        let ctx = egui::Context::default();
        for (density, height) in [(Density::Comfortable, 30.0), (Density::Compact, 24.0)] {
            theme::apply(
                &ctx,
                &DisplayPrefs {
                    density,
                    ..DisplayPrefs::default()
                },
            );
            let mut measured = None;
            frame(&ctx, Vec::new(), |ui| {
                let width = ui.available_width();
                let response = list_row(ui, false, "row", |ui| {
                    ui.label("row");
                });
                measured = Some((response.rect.width(), width, response.rect.height()));
            });
            let (row_width, available, row_height) = measured.unwrap();
            assert_eq!(row_width, available);
            assert_eq!(row_height, height);
        }
    }

    #[test]
    fn only_a_selected_row_is_filled_with_the_active_row_colour() {
        let ctx = egui::Context::default();
        let active = Palette::dark().active_row();
        for selected in [true, false] {
            let output = frame(&ctx, Vec::new(), |ui| {
                list_row(ui, selected, "row", |ui| {
                    ui.label("row");
                });
            });
            let filled = shapes(&output)
                .iter()
                .any(|shape| matches!(shape, egui::Shape::Rect(rect) if rect.fill == active));
            assert_eq!(filled, selected);
        }
    }

    #[test]
    fn a_click_on_a_label_inside_a_row_clicks_the_row() {
        let ctx = egui::Context::default();
        let mut label_pos = egui::Pos2::ZERO;
        frame(&ctx, Vec::new(), |ui| {
            list_row(ui, false, "row", |ui| {
                label_pos = ui.label("row label").rect.center();
            });
        });
        let press = |pressed| egui::Event::PointerButton {
            pos: label_pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut clicked = false;
        for events in [
            vec![egui::Event::PointerMoved(label_pos), press(true)],
            vec![press(false)],
        ] {
            frame(&ctx, events, |ui| {
                clicked |= list_row(ui, false, "row", |ui| {
                    ui.label("row label");
                })
                .clicked();
            });
        }
        assert!(clicked);
    }

    #[test]
    fn truncated_text_stays_inside_the_space_it_has() {
        let ctx = egui::Context::default();
        let mut width = f32::MAX;
        frame(&ctx, Vec::new(), |ui| {
            ui.allocate_ui(egui::vec2(120.0, 30.0), |ui| {
                width = truncated(ui, egui::RichText::new("x".repeat(400)))
                    .rect
                    .width();
            });
        });
        assert!(width <= 120.0, "{width}");
    }

    #[test]
    fn a_badge_is_a_pill_at_least_22_px_wide_showing_its_text() {
        let ctx = egui::Context::default();
        let fill = Palette::dark().accent;
        let mut rect = egui::Rect::NOTHING;
        let output = frame(&ctx, Vec::new(), |ui| {
            rect = badge(ui, "1", fill).rect;
        });
        assert!(rect.width() >= 22.0, "{rect:?}");
        assert!(texts(&output).contains(&"1".to_owned()));
        assert!(shapes(&output).iter().any(
            |shape| matches!(shape, egui::Shape::Rect(pill) if pill.fill == fill && pill.rect == rect)
        ));
    }

    #[test]
    fn a_badge_button_is_a_control_tall_click_target_with_its_count() {
        let ctx = egui::Context::default();
        theme::apply(&ctx, &DisplayPrefs::default());
        let fill = Palette::dark().mention;
        let mut rect = egui::Rect::NOTHING;
        let output = frame(&ctx, Vec::new(), |ui| {
            rect = badge_button(ui, "Activity", Some(("2", fill))).rect;
        });
        assert_eq!(rect.height(), 34.0);
        let texts = texts(&output);
        assert!(texts.contains(&"Activity".to_owned()) && texts.contains(&"2".to_owned()));
        assert!(shapes(&output).iter().any(
            |shape| matches!(shape, egui::Shape::Rect(pill) if pill.fill == fill && rect.contains_rect(pill.rect))
        ));

        let mut plain = egui::Rect::NOTHING;
        let output = frame(&ctx, Vec::new(), |ui| {
            plain = badge_button(ui, "Activity", None).rect;
        });
        assert!(plain.width() < rect.width());
        assert!(
            !shapes(&output)
                .iter()
                .any(|shape| matches!(shape, egui::Shape::Rect(pill) if pill.fill == fill))
        );

        let press = |pressed| egui::Event::PointerButton {
            pos: rect.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut clicked = false;
        for events in [
            vec![egui::Event::PointerMoved(rect.center()), press(true)],
            vec![press(false)],
        ] {
            frame(&ctx, events, |ui| {
                clicked |= badge_button(ui, "Activity", Some(("2", fill))).clicked();
            });
        }
        assert!(clicked);
    }

    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// Whether the frame painted a 2 px accent outline: the focus ring.
    fn focus_ring(output: &egui::FullOutput) -> bool {
        let accent = Palette::dark().accent;
        shapes(output).iter().any(|shape| {
            matches!(shape, egui::Shape::Rect(rect)
                if rect.stroke.color == accent && rect.stroke.width == 2.0)
        })
    }

    #[test]
    fn keyboard_focus_steps_past_both_edges_of_a_virtual_list() {
        let ctx = egui::Context::default();
        theme::apply(&ctx, &DisplayPrefs::default());
        // One frame, as a list draws itself: the focused row and how many
        // rows were built.
        let pass = |events: Vec<egui::Event>| {
            let mut focused = None;
            let mut built = 0;
            frame(&ctx, events, |ui| {
                let area = egui::ScrollArea::vertical().max_height(100.0);
                virtual_rows(area, ui, 20.0, 1000, |ui, row| {
                    built += 1;
                    let response = list_row_at_height(ui, 20.0, false, "row", |_| {});
                    if response.gained_focus() {
                        response.scroll_to_me(None);
                    }
                    if response.has_focus() {
                        focused = Some(row);
                    }
                });
            });
            (focused, built)
        };
        let press = |shift: bool| {
            let tab = egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: if shift {
                    egui::Modifiers::SHIFT
                } else {
                    egui::Modifiers::NONE
                },
            };
            let (mut focused, mut built) = pass(vec![tab]);
            // Let the scroll settle before the next key.
            for _ in 0..20 {
                let (row, rows) = pass(Vec::new());
                focused = row.or(focused);
                built = built.max(rows);
            }
            (focused, built)
        };
        let mut last = None;
        for _ in 0..30 {
            let (row, built) = press(false);
            assert!(built < 20, "{built} rows built");
            last = row.or(last);
        }
        let down = last.expect("a row took focus");
        assert!(down >= 20, "Tab stopped at row {down}");
        for _ in 0..15 {
            last = press(true).0.or(last);
        }
        let up = last.unwrap();
        assert!(up + 10 <= down, "Shift+Tab stopped at row {up} from {down}");
    }

    #[test]
    fn a_list_row_takes_keyboard_focus_shows_a_ring_and_answers_enter() {
        let ctx = egui::Context::default();
        theme::apply(&ctx, &DisplayPrefs::default());
        let row = |ui: &mut egui::Ui| {
            list_row(ui, false, "bob", |ui| {
                ui.label("bob");
            })
        };
        let output = frame(&ctx, Vec::new(), |ui| {
            row(ui);
        });
        assert!(!focus_ring(&output), "no ring without focus");
        // Tab moves the keyboard focus onto the row.
        frame(&ctx, vec![key(egui::Key::Tab)], |ui| {
            row(ui);
        });
        let output = frame(&ctx, Vec::new(), |ui| {
            row(ui);
        });
        assert!(focus_ring(&output), "the focused row is outlined");
        let mut activated = false;
        frame(&ctx, vec![key(egui::Key::Enter)], |ui| {
            activated |= row(ui).clicked();
        });
        assert!(activated, "Enter activates the focused row");
    }

    #[test]
    fn a_badge_button_takes_keyboard_focus_and_shows_a_ring() {
        let ctx = egui::Context::default();
        theme::apply(&ctx, &DisplayPrefs::default());
        let button = |ui: &mut egui::Ui| badge_button(ui, "Activity", None);
        let output = frame(&ctx, Vec::new(), |ui| {
            button(ui);
        });
        assert!(!focus_ring(&output));
        frame(&ctx, vec![key(egui::Key::Tab)], |ui| {
            button(ui);
        });
        let output = frame(&ctx, Vec::new(), |ui| {
            button(ui);
        });
        assert!(focus_ring(&output), "the focused button is outlined");
        let mut activated = false;
        frame(&ctx, vec![key(egui::Key::Space)], |ui| {
            activated |= button(ui).clicked();
        });
        assert!(activated, "Space activates the focused button");
    }

    #[test]
    fn a_dot_is_filled_or_a_ring() {
        let ctx = egui::Context::default();
        let color = Palette::dark().online;
        for filled in [true, false] {
            let output = frame(&ctx, Vec::new(), |ui| {
                dot(ui, color, filled);
            });
            let circle = shapes(&output)
                .into_iter()
                .find_map(|shape| match shape {
                    egui::Shape::Circle(circle) => Some(circle),
                    _ => None,
                })
                .expect("a circle");
            assert_eq!(circle.fill == color, filled);
            assert_eq!(circle.stroke.width == 2.0, !filled);
        }
    }

    #[test]
    fn strong_and_section_labels_draw_without_installed_fonts() {
        let ctx = egui::Context::default();
        let output = frame(&ctx, Vec::new(), |ui| {
            ui.label(strong("Name"));
            section_label(ui, "Operators · 2");
        });
        let texts = texts(&output);
        assert!(texts.contains(&"Name".to_owned()), "{texts:?}");
        assert!(texts.contains(&"OPERATORS · 2".to_owned()), "{texts:?}");
    }
}
