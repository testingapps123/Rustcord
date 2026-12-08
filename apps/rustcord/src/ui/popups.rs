//! Floating UI: emoji picker, Forward dialog and user profile popout.

use super::{expression, paint_avatar};
use crate::app::RustCord;
use crate::features::PickerTarget;
use crate::style::{bold, icon_font};
use discord::model::{channel_kind, Id};
use eframe::egui::{
    self, epaint::Shadow, pos2, vec2, Align, Align2, Button, Color32, FontId, Frame, Key, Label, Layout, Margin,
    Order, Rect, RichText, ScrollArea, Sense, Stroke, TextEdit, Ui,
};

fn popup_shadow() -> Shadow {
    Shadow { offset: vec2(0.0, 4.0), blur: 16.0, spread: 0.0, color: Color32::from_black_alpha(110) }
}

/// Date like "5 November 2026".
pub fn long_date(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|d| d.with_timezone(&chrono::Local).format("%-d %b %Y").to_string())
        .unwrap_or_default()
}

impl RustCord {
    // ---- media viewer -------------------------------------------------------

    /// Discord's image viewer: the picture over a dark backdrop, fitted to the
    /// window, with "Open in Browser" below. Click outside or Esc closes.
    /// Clicking the picture zooms in, like Discord: it then follows the
    /// pointer, the wheel zooms further, and another click zooms back out.
    pub fn media_viewer_ui(&mut self, ctx: &egui::Context) {
        let Some(v) = self.viewer.clone() else { return };
        let t = self.theme.clone();
        let screen = ctx.screen_rect();
        let esc = ctx.input(|i| i.key_pressed(Key::Escape));
        // How far in (0: not zoomed), for this picture.
        let zoom_id = egui::Id::new("media_viewer_zoom");
        let mut zoom = ctx.data(|d| d.get_temp::<(String, f32)>(zoom_id)).filter(|(link, _)| *link == v.link).map_or(0.0, |z| z.1);
        let was_zoomed = zoom > 0.0;
        let mut close = esc && !was_zoomed;
        let mut copied = false;
        let max = vec2(screen.width() * 0.86, screen.height() * 0.8);
        let uri = v
            .video
            .as_deref()
            .and_then(|clip| crate::video::current_frame(ctx, clip, super::animating()))
            .unwrap_or_else(|| super::anim(&v.image));
        let natural = match egui::Image::new(uri.clone()).load_for_size(ctx, max) {
            Ok(egui::load::TexturePoll::Ready { texture }) => Some(texture.size),
            _ => v.size.map(|(w, h)| vec2(w, h)),
        };
        // The picture as the viewer shows it before zooming.
        let fitted = natural.map(|n| n * (max.x / n.x).min(max.y / n.y).min(1.0));
        egui::Area::new(egui::Id::new("media_viewer_bg")).order(Order::Tooltip).fixed_pos(screen.min).show(ctx, |ui| {
            let (r, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(220));
            let Some(fitted) = fitted.filter(|_| was_zoomed) else {
                close |= resp.clicked();
                return;
            };
            // Zoomed: the picture fills this layer and slides under the
            // pointer, so every corner can be reached without dragging.
            ui.ctx().move_to_top(ui.layer_id());
            let wheel = ui.input(|i| i.smooth_scroll_delta.y);
            if wheel != 0.0 {
                // About ×1.13 per wheel notch, however far a notch scrolls.
                let notch = ui.ctx().options(|o| o.line_scroll_speed);
                zoom = (zoom * (wheel / notch * 0.12).exp()).clamp(1.25, 12.0);
            }
            let size = fitted * zoom;
            let at = ui.input(|i| i.pointer.hover_pos()).unwrap_or(screen.center());
            let place = |size: f32, lo: f32, hi: f32, p: f32| {
                if size <= hi - lo {
                    (lo + hi - size) / 2.0
                } else {
                    lo - (size - (hi - lo)) * ((p - lo) / (hi - lo)).clamp(0.0, 1.0)
                }
            };
            let min = pos2(place(size.x, screen.left(), screen.right(), at.x), place(size.y, screen.top(), screen.bottom(), at.y));
            egui::Image::new(uri.clone()).paint_at(ui, Rect::from_min_size(min, size));
            if resp.clicked() || esc {
                zoom = 0.0;
            }
            resp.on_hover_cursor(egui::CursorIcon::ZoomOut);
        });
        if was_zoomed {
            ctx.data_mut(|d| d.insert_temp(zoom_id, (v.link.clone(), zoom)));
            return;
        }
        egui::Area::new(egui::Id::new("media_viewer")).order(Order::Tooltip).anchor(Align2::CENTER_CENTER, vec2(0.0, -10.0)).show(ctx, |ui| {
            ui.vertical(|ui| {
                let width = match natural {
                    Some(n) => {
                        // Natural size, shrunk to fit the window (never blown up:
                        // a 256px default avatar shouldn't fill the screen).
                        let scale = (max.x / n.x).min(max.y / n.y).min(1.0);
                        let size = n * scale;
                        let picture = ui.add(egui::Image::new(uri.clone()).fit_to_exact_size(size).rounding(6.0).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::ZoomIn);
                        if picture.clicked() {
                            // To its real size when that's a good deal bigger, else twice as big.
                            zoom = (1.0 / scale).clamp(2.0, 6.0);
                        }
                        size.x
                    }
                    None => {
                        ui.add_space(80.0);
                        ui.spinner();
                        ui.add_space(80.0);
                        200.0
                    }
                };
                ui.add_space(8.0);
                // Links under the picture's left edge, like Discord's viewer.
                // (The dimmer is its own layer; keep the picture above it, or
                // a click on the backdrop raises it over the picture.)
                ui.ctx().move_to_top(ui.layer_id());
                ui.allocate_ui_with_layout(vec2(width, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;
                    let open = ui.add(Label::new(RichText::new(crate::i18n::tr("Open in Browser")).size(14.0).color(t.header_primary)).selectable(false).sense(Sense::click()));
                    if open.hovered() {
                        ui.painter().hline(open.rect.x_range(), open.rect.bottom(), Stroke::new(1.0_f32, t.header_primary));
                    }
                    if open.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(&v.link));
                    }
                    let copy = ui.add(Label::new(RichText::new(crate::i18n::tr("Copy Link")).size(14.0).color(t.header_primary)).selectable(false).sense(Sense::click()));
                    if copy.hovered() {
                        ui.painter().hline(copy.rect.x_range(), copy.rect.bottom(), Stroke::new(1.0_f32, t.header_primary));
                    }
                    if copy.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        ui.ctx().copy_text(v.link.clone());
                        copied = true;
                    }
                    let image = ui.add(Label::new(RichText::new(crate::i18n::tr("Copy Image")).size(14.0).color(t.header_primary)).selectable(false).sense(Sense::click()));
                    if image.hovered() {
                        ui.painter().hline(image.rect.x_range(), image.rect.bottom(), Stroke::new(1.0_f32, t.header_primary));
                    }
                    if image.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        crate::media_copy::request(&v.image, crate::media_copy::Kind::Copy);
                    }
                });
            });
        });
        ctx.data_mut(|d| d.insert_temp(zoom_id, (v.link.clone(), zoom)));
        if copied {
            self.toast(crate::i18n::tr("Link copied."), false);
        }
        if close {
            self.viewer = None;
        }
    }

    // ---- emoji picker -------------------------------------------------------

    /// The emoji picker for reactions and poll answers: the expression
    /// picker's Emoji tab on its own (the composer's is a tab of that).
    pub fn emoji_picker_ui(&mut self, ctx: &egui::Context) {
        let Some(picker) = self.emoji_picker.as_mut() else { return };
        let t = self.theme.clone();
        let (pos, opened) = (picker.pos, picker.opened_frame);
        let reacting = matches!(picker.target, PickerTarget::React { .. });
        // Over Channel Settings and its dialogs (`server_settings_ui` keeps it
        // just above the tag dialog).
        let order = if matches!(picker.target, PickerTarget::Settings { .. }) { Order::Tooltip } else { Order::Foreground };
        let channel = picker.target.channel(self.compose.poll.as_ref());
        // Its lists: your frecency settings and the server's top emoji.
        let guild = channel.and_then(|c| self.store.channels.get(&c)).and_then(|c| c.guild_id);
        self.want_frecency();
        if let Some(g) = guild {
            self.want_top_emoji(g);
        }
        let Some(picker) = self.emoji_picker.as_mut() else { return };
        let mut search = std::mem::take(&mut picker.search);
        let mut shown = picker.hovered.take();
        let first_frame = ctx.cumulative_pass_nr() <= opened + 1;
        let (w, h) = (expression::REACT_W, expression::REACT_H);
        let mut picked = None;
        let area = egui::Area::new(egui::Id::new("emoji_picker"))
            .order(order)
            .fixed_pos(pos)
            .constrain(true)
            .show(ctx, |ui| {
                Frame::none()
                    .fill(t.bg_secondary)
                    .rounding(8.0)
                    .stroke(Stroke::new(1.0_f32, t.border_subtle))
                    .shadow(popup_shadow())
                    .show(ui, |ui| {
                        ui.set_width(w);
                        ui.set_height(h);
                        let full = Rect::from_min_size(ui.max_rect().min, vec2(w, h));
                        let rects = expression::panel_rects(full, false, true);
                        ui.painter().hline(full.x_range(), rects.body().top(), Stroke::new(1.0_f32, t.border_subtle));
                        let hint = if reacting { crate::i18n::tr("Find the perfect reaction") } else { crate::i18n::tr("Find the perfect emoji") };
                        picked = self.emoji_panel(ui, &t, &rects, "react", channel, &mut search, &mut shown, hint, first_frame);
                    });
            });

        if let Some(p) = self.emoji_picker.as_mut() {
            p.search = search;
            p.hovered = shown;
        }
        if let Some((value, keep)) = picked {
            self.pick_emoji(value, keep);
        } else if area.response.clicked_elsewhere() && ctx.cumulative_pass_nr() > opened + 1 {
            self.emoji_picker = None;
            // (So a dialog underneath doesn't take the same click as its own.)
            ctx.data_mut(|d| d.insert_temp(dismissed_id(), ctx.cumulative_pass_nr()));
        } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            // (Taken, so it doesn't also close the dialog underneath.)
            self.emoji_picker = None;
        }
        if self.emoji_picker.is_none() {
            expression::stop_animation(ctx, "react");
            if self.compose.expression.is_none() {
                expression::forget_sections(ctx);
            }
        }
    }

    // ---- forward dialog -----------------------------------------------------

    pub fn forward_ui(&mut self, ctx: &egui::Context) {
        let Some(mut f) = self.forward.take() else { return };
        let t = self.theme.clone();
        let source = self.store.message(f.channel, f.msg).cloned();
        let search = f.search.to_lowercase();

        // (channel id, label, sublabel, avatar url, is_dm)
        let mut dests: Vec<(Id, String, String, Option<String>, bool)> = Vec::new();
        for id in self.store.dm_list() {
            let Some(c) = self.store.channels.get(&id) else { continue };
            let avatar = (c.kind == channel_kind::DM)
                .then(|| c.recipients.first().map(|u| u.avatar_or_default(64)))
                .flatten();
            dests.push((id, self.store.label(c), String::new(), avatar, true));
        }
        for gid in &self.store.guild_order {
            let Some(g) = self.store.guilds.get(gid) else { continue };
            for row in self.store.channel_rows(*gid) {
                if let crate::store::ChannelRow::Channel { id, name, kind, .. } = row {
                    if channel_kind::is_text(kind) {
                        dests.push((id, format!("#{name}"), g.guild.name.clone(), None, false));
                    }
                }
            }
        }
        dests.retain(|(_, l, s, ..)| search.is_empty() || l.to_lowercase().contains(&search) || s.to_lowercase().contains(&search));

        let (mut send, mut cancel) = (false, false);
        let mut open = true;
        let window = egui::Window::new(if f.share.is_some() { crate::i18n::tr("Share Profile") } else { crate::i18n::tr("Forward To") })
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_width(440.0)
            .frame(Frame::window(&ctx.style()).fill(t.bg_primary).inner_margin(16.0))
            .show(ctx, |ui| {
                let what = if f.share.is_some() { crate::i18n::tr("Select where you want to share this profile.") } else { crate::i18n::tr("Select where you want to share this message.") };
                ui.label(RichText::new(what).color(t.text_muted));
                ui.add_space(8.0);
                ui.add(TextEdit::singleline(&mut f.search).hint_text(crate::i18n::tr("Search")).desired_width(f32::INFINITY).margin(vec2(8.0, 7.0)));
                ui.add_space(8.0);
                ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                    for (id, label, sub, avatar, dm) in &dests {
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
                        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                        let selected = f.target == Some(*id);
                        if selected || resp.hovered() {
                            ui.painter().rect_filled(rect, 4.0, t.bg_hover);
                        }
                        let av = Rect::from_center_size(pos2(rect.left() + 22.0, rect.center().y), vec2(30.0, 30.0));
                        if *dm {
                            paint_avatar(ui, av, avatar.clone(), label);
                        } else {
                            super::paint_hashtag(ui.painter(), Rect::from_center_size(av.center(), vec2(20.0, 20.0)), t.text_muted);
                        }
                        let painter = ui.painter_at(rect.shrink2(vec2(0.0, 2.0)));
                        painter.text(pos2(rect.left() + 46.0, rect.center().y), Align2::LEFT_CENTER, label, FontId::proportional(15.0), t.header_primary);
                        if !sub.is_empty() {
                            let w = painter.layout_no_wrap(label.clone(), FontId::proportional(15.0), t.header_primary).size().x;
                            painter.text(pos2(rect.left() + 54.0 + w, rect.center().y), Align2::LEFT_CENTER, sub, FontId::proportional(13.0), t.text_muted);
                        }
                        // Radio circle.
                        let c = pos2(rect.right() - 20.0, rect.center().y);
                        ui.painter().circle_stroke(c, 9.0, Stroke::new(2.0_f32, if selected { t.accent } else { t.interactive_normal }));
                        if selected {
                            ui.painter().circle_filled(c, 5.0, t.accent);
                        }
                        if resp.clicked() {
                            f.target = Some(*id);
                        }
                    }
                });
                if let Some(m) = &source {
                    ui.add_space(8.0);
                    Frame::none().fill(t.bg_secondary).rounding(6.0).inner_margin(10.0).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(bold(m.display_name()).size(13.0).color(t.header_secondary));
                        let snippet: String = m.content.chars().take(200).collect();
                        let snippet = if snippet.is_empty() { crate::i18n::trf("{n} attachment(s)", &[("n", &m.attachments.len())]) } else { snippet };
                        ui.add(Label::new(RichText::new(snippet).color(t.text_normal)).wrap());
                    });
                }
                if let Some(link) = &f.share {
                    ui.add_space(8.0);
                    Frame::none().fill(t.bg_secondary).rounding(6.0).inner_margin(10.0).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(Label::new(RichText::new(link).color(t.text_link)).truncate());
                    });
                }
                ui.add_space(8.0);
                ui.add(TextEdit::singleline(&mut f.note).hint_text(crate::i18n::tr("Add an optional message…")).desired_width(f32::INFINITY).margin(vec2(8.0, 8.0)));
                ui.add_space(12.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can_send = f.target.is_some();
                    let send_btn = ui.add_enabled(
                        can_send,
                        Button::new(RichText::new(crate::i18n::tr("Send")).color(Color32::WHITE)).fill(t.accent).min_size(vec2(90.0, 36.0)),
                    );
                    send |= send_btn.clicked();
                    cancel |= ui.add(Button::new(crate::i18n::tr("Cancel")).frame(false).min_size(vec2(70.0, 36.0))).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
                });
            });
        // Clicking off the dialog closes it, unless a message is typed in.
        let off = f.note.is_empty() && window.is_some_and(|w| super::pressed_outside(ctx, w.response.rect));
        if !open || cancel || off || ctx.input(|i| i.key_pressed(Key::Escape)) {
            return;
        }
        self.forward = Some(f);
        if send {
            self.send_forward();
        }
    }

    /// Server tag chip: badge + tag text. Returns where it was clicked (to
    /// open the server card), if it was.
    pub fn tag_chip(&self, ui: &mut Ui, tag: &str, badge: Option<String>) -> Option<egui::Pos2> {
        let t = &self.theme;
        let r = Frame::none()
            .fill(crate::style::overlay(0.16))
            .rounding(4.0)
            .inner_margin(Margin { left: 4.0, right: 5.0, top: 1.0, bottom: 1.0 })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    if let Some(b) = badge {
                        ui.add(egui::Image::new(b).fit_to_exact_size(vec2(12.0, 12.0)));
                    }
                    ui.label(bold(tag).size(11.5).color(t.header_primary));
                });
            })
            .response;
        let key = ("tag_chip", tag, r.rect.min.x as i64, r.rect.min.y as i64);
        let click = ui.interact(r.rect, ui.id().with(key), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        click.clicked().then(|| click.interact_pointer_pos().unwrap_or(r.rect.right_top()))
    }

    /// The server tag chip on a profile card (Discord web, 2026-12-01): 24 px
    /// tall, 8 px corners, mod 12 % inside a 1 px `edge`; 9 px in, a 14 px
    /// badge, 2 px, the tag in 12 px.
    pub fn profile_tag_chip(&self, ui: &mut Ui, t: &crate::style::Theme, tag: &str, badge: Option<String>, edge: Color32) -> Option<egui::Pos2> {
        let galley = ui.painter().layout_no_wrap(tag.to_string(), FontId::proportional(12.0), t.header_primary);
        let badge_w = if badge.is_some() { 14.0 + 2.0 } else { 0.0 };
        let (r, _) = ui.allocate_exact_size(vec2(9.0 + badge_w + galley.size().x + 9.0, 24.0), Sense::hover());
        ui.painter().rect(r.shrink(0.5), 8.0, crate::style::overlay(0.12), Stroke::new(1.0_f32, edge));
        if let Some(b) = badge {
            egui::Image::new(b).paint_at(ui, Rect::from_center_size(pos2(r.left() + 9.0 + 7.0, r.center().y), vec2(14.0, 14.0)));
        }
        ui.painter().galley(pos2(r.left() + 9.0 + badge_w, r.center().y - galley.size().y / 2.0), galley, t.header_primary);
        let click = ui.interact(r, ui.id().with(("profile_tag_chip", tag)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        click.clicked().then(|| click.interact_pointer_pos().unwrap_or(r.right_top()))
    }

    // ---- server tag card ------------------------------------------------------

    /// The card for a server tag (Discord's guild profile popout).
    pub fn tag_popout_ui(&mut self, ctx: &egui::Context) {
        let Some((guild, pos, opened)) = self.tag_popout else { return };
        // Above whatever it was opened from (a card shown before would
        // otherwise come back at its old place in the stack).
        ctx.move_to_top(egui::LayerId::new(Order::Foreground, egui::Id::new("tag_popout")));
        let t = self.theme.clone();
        let data = self.guild_profiles.get(&guild).cloned();
        let member = self.store.guilds.contains_key(&guild);
        let mut go = false;
        const W: f32 = 300.0;
        let area = egui::Area::new(egui::Id::new("tag_popout"))
            .order(Order::Foreground)
            .fixed_pos(pos + vec2(8.0, -60.0))
            .constrain(true)
            .show(ctx, |ui| {
                Frame::none()
                    .fill(t.bg_floating)
                    .rounding(12.0)
                    .stroke(Stroke::new(1.0_f32, t.border_subtle))
                    .shadow(popup_shadow())
                    .show(ui, |ui| {
                        ui.set_width(W);
                        let p = match &data {
                            Some(Ok(p)) => p.clone(),
                            Some(Err(e)) => {
                                Frame::none().inner_margin(16.0).show(ui, |ui| {
                                    ui.label(RichText::new(crate::i18n::trf("Couldn't load this server: {error}", &[("error", &e)])).color(t.text_muted));
                                });
                                return;
                            }
                            None => {
                                ui.add_space(40.0);
                                ui.vertical_centered(|ui| ui.spinner());
                                ui.add_space(40.0);
                                return;
                            }
                        };
                        // Banner: the server's splash, else its brand colour.
                        let (banner, _) = ui.allocate_exact_size(vec2(W, 96.0), Sense::hover());
                        let top = egui::Rounding { nw: 12.0, ne: 12.0, sw: 0.0, se: 0.0 };
                        let brand = p.brand_color().map(|c| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)).unwrap_or(t.accent);
                        // Like Discord: the brand colour fading lighter downwards.
                        let light = brand.lerp_to_gamma(Color32::WHITE, 0.35);
                        ui.painter().rect_filled(banner, top, brand);
                        let mut mesh = egui::Mesh::default();
                        for (y, c) in [(banner.top() + 12.0, brand), (banner.bottom(), light)] {
                            mesh.colored_vertex(pos2(banner.left(), y), c);
                            mesh.colored_vertex(pos2(banner.right(), y), c);
                        }
                        mesh.add_triangle(0, 1, 2);
                        mesh.add_triangle(1, 2, 3);
                        ui.painter().add(egui::Shape::mesh(mesh));
                        if let Some(url) = p.banner_url() {
                            super::paint_cover(ui, banner, &url, top);
                        }
                        // Icon: rounded square with a ring, over the banner's edge.
                        let icon = Rect::from_min_size(pos2(banner.left() + 16.0, banner.bottom() - 36.0), vec2(64.0, 64.0));
                        ui.painter().rect_filled(icon.expand(4.0), 20.0, t.bg_floating);
                        match p.icon_url() {
                            Some(u) => {
                                egui::Image::new(super::anim(&u)).rounding(16.0).paint_at(ui, icon);
                            }
                            None => {
                                ui.painter().rect_filled(icon, 16.0, t.accent);
                                ui.painter().text(icon.center(), Align2::CENTER_CENTER, super::acronym(&p.name), FontId::proportional(20.0), Color32::WHITE);
                            }
                        }
                        ui.add_space(36.0);
                        Frame::none().inner_margin(Margin { left: 16.0, right: 16.0, top: 0.0, bottom: 16.0 }).show(ui, |ui| {
                            ui.set_width(W - 32.0);
                            ui.spacing_mut().item_spacing.y = 6.0;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(bold(&p.name).size(16.0).color(t.header_primary));
                                if let Some(tag) = p.tag.as_deref() {
                                    self.tag_chip(ui, tag, p.badge_url());
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let dot = |ui: &mut Ui, c: Color32| {
                                    let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                                    ui.painter().circle_filled(r.center(), 4.0, c);
                                };
                                dot(ui, Color32::from_rgb(0x23, 0xa5, 0x59));
                                ui.label(RichText::new(crate::i18n::trf("{n} Online", &[("n", &group_digits(p.online_count))])).size(13.0).color(t.text_muted));
                                ui.add_space(6.0);
                                dot(ui, t.text_muted);
                                ui.label(RichText::new(crate::i18n::trf("{n} Members", &[("n", &group_digits(p.member_count))])).size(13.0).color(t.text_muted));
                            });
                            let est = chrono::DateTime::from_timestamp_millis(p.id.timestamp_ms() as i64)
                                .map(|d| crate::i18n::trf("Est. {date}", &[("date", &d.format("%b %Y"))]))
                                .unwrap_or_default();
                            ui.label(RichText::new(est).size(13.0).color(t.text_muted));
                            if !p.description.is_empty() {
                                ui.label(RichText::new(&p.description).size(14.0).color(t.text_normal));
                            }
                            // Traits: three, then "+ N more" (hover shows the rest as chips).
                            if !p.traits.is_empty() {
                                let trait_chip = |ui: &mut Ui, tr: &discord::model::GuildTrait| {
                                    Frame::none().stroke(Stroke::new(1.0_f32, t.border_subtle)).rounding(14.0).inner_margin(Margin::symmetric(10.0, 4.0)).show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 5.0;
                                            if let Some(u) = super::emoji_image(tr.emoji_id, tr.emoji_name.as_deref(), tr.emoji_animated) {
                                                ui.add(egui::Image::new(u).fit_to_exact_size(vec2(16.0, 16.0)));
                                            }
                                            ui.add(Label::new(RichText::new(&tr.label).size(13.0).color(t.text_normal)).extend());
                                        });
                                    });
                                };
                                // Chip width up front, so a chip that won't fit starts a new row.
                                let chip_w = |ui: &Ui, label: &str, emoji: bool| {
                                    let text = ui.fonts(|f| f.layout_no_wrap(label.to_string(), FontId::proportional(13.0), Color32::WHITE).size().x);
                                    text + 22.0 + if emoji { 21.0 } else { 0.0 }
                                };
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                    for tr in p.traits.iter().take(3) {
                                        if ui.available_size_before_wrap().x < chip_w(ui, &tr.label, true) {
                                            ui.end_row();
                                        }
                                        trait_chip(ui, tr);
                                    }
                                    if p.traits.len() > 3 && ui.available_size_before_wrap().x < chip_w(ui, "+ 2 more", false) {
                                        ui.end_row();
                                    }
                                    if p.traits.len() > 3 {
                                        let more = Frame::none().stroke(Stroke::new(1.0_f32, t.border_subtle)).rounding(14.0).inner_margin(Margin::symmetric(10.0, 4.0)).show(ui, |ui| {
                                            ui.add(Label::new(RichText::new(crate::i18n::trf("+ {n} more", &[("n", &(p.traits.len() - 3))])).size(13.0).color(t.text_normal)).extend());
                                        });
                                        let rest = &p.traits[3..];
                                        more.response.on_hover_ui(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                            for tr in rest {
                                                trait_chip(ui, tr);
                                            }
                                        });
                                    }
                                });
                            }
                            if member {
                                ui.add_space(4.0);
                                let b = ui.add_sized(
                                    [ui.available_width(), 36.0],
                                    Button::new(bold(crate::i18n::tr("Go to Server")).size(14.0).color(Color32::WHITE)).fill(Color32::from_rgb(0x24, 0x80, 0x46)).rounding(8.0),
                                );
                                go = b.clicked();
                            }
                        });
                    });
            });
        if go {
            self.tag_popout = None;
            self.select_guild(Some(guild));
        } else if (area.response.clicked_elsewhere() && ctx.cumulative_pass_nr() > opened + 1) || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.tag_popout = None;
        }
    }
}

// ---- sticker popout ----------------------------------------------------------

/// What Discord's sticker popout says about a server's sticker (its web app,
/// 2026-11-23), by: Nitro, joined the server, this server, server is public.
fn sticker_source_text(nitro: bool, joined: bool, here: bool, public: bool) -> &'static str {
    match (nitro, joined, here, public) {
        (true, true, true, _) => crate::i18n::tr("This sticker is from this server. You can use it everywhere."),
        (true, true, false, _) => crate::i18n::tr("This sticker is from one of your servers. Type its name in the chat bar to use it."),
        (true, false, _, true) => crate::i18n::tr("Want to use this sticker everywhere? Join the server."),
        (true, false, _, false) => crate::i18n::tr("This sticker is from a server that is either invite-only or unavailable."),
        (false, true, true, _) => crate::i18n::tr("This sticker is from this server. Get Nitro to use it everywhere."),
        (false, true, false, _) => crate::i18n::tr("This sticker is from one of your servers. Get Nitro to use it everywhere."),
        (false, false, _, true) => crate::i18n::tr("Want to use this sticker everywhere? Get Nitro and join the server."),
        (false, false, _, false) => crate::i18n::tr("This sticker is from a server that is either invite-only or unavailable. Learn more about using custom stickers."),
    }
}

/// A sticker in an API answer (a pack's or a server card's list).
fn sticker_of(v: &serde_json::Value) -> Option<(Id, u8, String)> {
    let id: Id = serde_json::from_value(v["id"].clone()).ok()?;
    Some((id, v["format_type"].as_u64().unwrap_or(1) as u8, v["name"].as_str().unwrap_or("").to_string()))
}

/// What the sticker popout shows, once its lookups are in.
enum StickerKind {
    Loading,
    /// Unknown sticker (deleted, or its server is private).
    Unavailable,
    /// One of Discord's packs (None: a pack no longer offered).
    Pack(Option<serde_json::Value>),
    /// A server's sticker; `public`: the server's public card, if it has one.
    Guild { guild: Id, joined: bool, public: Option<serde_json::Value> },
}

impl RustCord {
    /// Discord's sticker popout: 288 px, 8 px right of the sticker and centred
    /// on it, 16 px padding (read from its web app 2026-11-23). A sticker from
    /// one of Discord's packs: its name, "This is a {pack} sticker.", three
    /// more from the pack at 80 px and "View More Stickers". A server's
    /// sticker: the sticker at 48 px beside its name and what it takes to use
    /// it, then the server on the darker strip ("This sticker is from" / "Get
    /// this sticker from": 32 px icon, name, "N Online • Discoverable Server"
    /// or "Invite-Only Server"), with "Show More Stickers" for servers you
    /// aren't in. "Join Server" isn't offered (RustCord doesn't join servers
    /// from discovery).
    pub fn sticker_popout_ui(&mut self, ctx: &egui::Context) {
        let Some(p) = self.sticker_popout.as_ref() else { return };
        let (item, channel, opened, show_more) = (p.sticker.clone(), p.channel, p.opened, p.show_more);
        // Follow the sticker as the chat scrolls; out of view: close.
        let frame = ctx.cumulative_pass_nr();
        let anchor = match ctx.data(|d| d.get_temp::<(Rect, u64)>(egui::Id::new("sticker_popout_anchor"))) {
            Some((r, f)) if f + 1 >= frame => r,
            _ if frame <= opened + 2 => p.anchor,
            _ => {
                self.sticker_popout = None;
                return;
            }
        };
        let t = self.theme.clone();
        let id = item.id;
        let here_guild = self.store.channels.get(&channel).and_then(|c| c.guild_id);
        // Discord's canUseCustomStickersEverywhere: Nitro (not Basic).
        let nitro = self.store.me.as_ref().and_then(|u| u.premium_type) == Some(2);
        // "Play sticker animations": 0 always, 1 on hover (a popout counts as
        // hovering, Discord's isInteracting), 2 never.
        let anim = super::sticker_animation();
        let play = anim != 2;

        let kind = match self.api_result(&format!("sticker:{id}")).cloned() {
            None => StickerKind::Loading,
            Some(Err(_)) => StickerKind::Unavailable,
            Some(Ok(v)) => {
                if let Some(pack_id) = v["pack_id"].as_str() {
                    self.api_get_once("sticker-packs", "/sticker-packs");
                    match self.api_result("sticker-packs") {
                        None => StickerKind::Loading,
                        Some(Err(_)) => StickerKind::Pack(None),
                        Some(Ok(list)) => StickerKind::Pack(list["sticker_packs"].as_array().and_then(|a| a.iter().find(|p| p["id"].as_str() == Some(pack_id)).cloned())),
                    }
                } else if let Ok(guild) = serde_json::from_value::<Id>(v["guild_id"].clone()) {
                    let mine = self.store.guilds.get(&guild);
                    let joined = mine.is_some();
                    // Discord asks for the server's public card unless it's one
                    // of yours that isn't public.
                    let ask = mine.map_or(true, |g| g.guild.features.as_ref().is_some_and(|f| f.iter().any(|f| f == "DISCOVERABLE")));
                    let tag = format!("sticker-guild:{id}");
                    if ask {
                        self.api_get_once(&tag, format!("/stickers/{id}/guild"));
                    }
                    match self.api_result(&tag) {
                        None if ask => StickerKind::Loading,
                        Some(Ok(g)) if g.is_object() => StickerKind::Guild { guild, joined, public: Some(g.clone()) },
                        _ => StickerKind::Guild { guild, joined, public: None },
                    }
                } else {
                    StickerKind::Unavailable
                }
            }
        };
        let mine = match &kind {
            StickerKind::Guild { guild, .. } => self.store.guilds.get(guild).map(|g| (g.guild.name.clone(), g.guild.icon_url(64))),
            _ => None,
        };

        const W: f32 = 288.0;
        const PAD: f32 = 16.0;
        const INNER: f32 = W - 2.0 * PAD;
        let semibold = |size: f32| FontId::new(size, egui::FontFamily::Name(crate::style::BOLD.into()));
        let (mut view_pack, mut get_nitro, mut go_guild, mut toggle_more) = (false, false, None, false);
        // Discord's 48 px row: the sticker, then its name over a line of text.
        let header = |ui: &mut Ui, text: &str| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (r, _) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
                expression::paint_sticker(ui, r, id, item.format_type, play, None);
                ui.vertical(|ui| {
                    ui.set_width(INNER - 58.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add(Label::new(RichText::new(&item.name).font(semibold(16.0)).color(t.header_primary)).truncate());
                    ui.label(RichText::new(text).size(14.0).color(t.text_normal));
                });
            });
        };
        // Discord's small (32 px) full-width button.
        let button = |ui: &mut Ui, label: &str, fill: Option<(Color32, Color32)>| {
            let (r, _) = ui.allocate_exact_size(vec2(INNER, 32.0), Sense::hover());
            let b = ui.interact(r, ui.id().with(("sticker_popout_btn", label)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            match fill {
                Some((normal, hover)) => ui.painter().rect_filled(r, 8.0, if b.hovered() { hover } else { normal }),
                None => ui.painter().rect(r, 8.0, crate::style::overlay(if b.hovered() { 0.16 } else { 0.12 }), Stroke::new(1.0_f32, crate::style::rgba(143, 143, 152, 10))),
            };
            ui.painter().text(r.center(), Align2::CENTER_CENTER, label, crate::style::medium(14.0), Color32::WHITE);
            b.clicked()
        };
        let area = egui::Area::new(egui::Id::new("sticker_popout"))
            .order(Order::Foreground)
            .pivot(Align2::LEFT_CENTER)
            .fixed_pos(pos2(anchor.right() + 8.0, anchor.center().y))
            .constrain(true)
            .show(ctx, |ui| {
                Frame::none().fill(t.bg_floating).rounding(8.0).stroke(Stroke::new(1.0_f32, t.border_subtle)).shadow(popup_shadow()).show(ui, |ui| {
                    ui.set_width(W);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    match &kind {
                        StickerKind::Loading => {
                            ui.add_space(34.0);
                            ui.vertical_centered(|ui| ui.spinner());
                            ui.add_space(34.0);
                        }
                        StickerKind::Unavailable => {
                            Frame::none().inner_margin(PAD).show(ui, |ui| {
                                ui.set_width(INNER);
                                header(ui, sticker_source_text(false, false, false, false));
                            });
                        }
                        StickerKind::Pack(pack) => {
                            Frame::none().inner_margin(PAD).show(ui, |ui| {
                                ui.set_width(INNER);
                                ui.label(RichText::new(&item.name).font(semibold(16.0)).color(t.header_primary));
                                ui.add_space(2.0);
                                let pack_name = pack.as_ref().and_then(|p| p["name"].as_str()).unwrap_or("Discord");
                                let line = match pack {
                                    Some(_) => crate::i18n::trf("This is a {pack_name} sticker.", &[("pack_name", &pack_name)]),
                                    None => crate::i18n::trf("This is a {pack_name} sticker. They are no longer available.", &[("pack_name", &pack_name)]),
                                };
                                ui.label(RichText::new(line).size(14.0).color(t.text_normal));
                                // Three more from the pack's first four, 80 px, spread out.
                                let others: Vec<(Id, u8, String)> = pack
                                    .as_ref()
                                    .and_then(|p| p["stickers"].as_array())
                                    .map(|a| a.iter().take(4).filter_map(sticker_of).filter(|s| s.0 != id).take(3).collect())
                                    .unwrap_or_default();
                                if !others.is_empty() {
                                    ui.add_space(8.0);
                                    let (row, _) = ui.allocate_exact_size(vec2(INNER, 80.0), Sense::hover());
                                    let n = others.len() as f32;
                                    let gap = if n > 1.0 { (row.width() - 80.0 * n) / (n - 1.0) } else { 0.0 };
                                    for (i, (sid, fmt, name)) in others.iter().enumerate() {
                                        let r = Rect::from_min_size(pos2(row.left() + i as f32 * (80.0 + gap), row.top()), vec2(80.0, 80.0));
                                        expression::paint_sticker(ui, r, *sid, *fmt, play, None);
                                        ui.interact(r, ui.id().with(("pack_sticker", *sid)), Sense::hover()).on_hover_text(name);
                                    }
                                    ui.add_space(8.0);
                                }
                                if pack.is_some() {
                                    ui.add_space(8.0);
                                    view_pack = button(ui, crate::i18n::tr("View More Stickers"), None);
                                }
                            });
                        }
                        StickerKind::Guild { guild, joined, public } => {
                            let here = here_guild == Some(*guild);
                            Frame::none().inner_margin(PAD).show(ui, |ui| {
                                ui.set_width(INNER);
                                header(ui, sticker_source_text(nitro, *joined, here, public.is_some()));
                                if !nitro && (*joined || public.is_some()) {
                                    ui.add_space(16.0);
                                    get_nitro = button(ui, crate::i18n::tr("Get Nitro"), Some((Color32::from_rgb(0xa3, 0x5b, 0xdb), Color32::from_rgb(0x8f, 0x4a, 0xc9))));
                                }
                            });
                            // The server, on the darker strip.
                            let card = match (public, &mine) {
                                (Some(g), _) => Some((
                                    g["name"].as_str().unwrap_or("").to_string(),
                                    g["icon"].as_str().map(|h| format!("https://cdn.discordapp.com/icons/{guild}/{h}.png?size=64")),
                                    g["approximate_presence_count"].as_u64(),
                                )),
                                (None, Some((name, icon))) => Some((name.clone(), icon.clone(), None)),
                                (None, None) => None,
                            };
                            let Some((name, icon, online)) = card else { return };
                            let bottom = egui::Rounding { nw: 0.0, ne: 0.0, sw: 8.0, se: 8.0 };
                            Frame::none().fill(t.bg_secondary).rounding(bottom).inner_margin(PAD).show(ui, |ui| {
                                ui.set_width(INNER);
                                let title = if *joined { crate::i18n::tr("This sticker is from") } else { crate::i18n::tr("Get this sticker from") };
                                ui.label(RichText::new(title).size(14.0).color(t.text_muted));
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 10.0;
                                    let (r, icon_resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
                                    match &icon {
                                        Some(u) => egui::Image::new(u.as_str()).rounding(10.0).paint_at(ui, r),
                                        None => {
                                            ui.painter().rect_filled(r, 10.0, t.bg_primary);
                                            ui.painter().text(r.center(), Align2::CENTER_CENTER, super::acronym(&name), FontId::proportional(12.0), t.header_primary);
                                        }
                                    }
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        let name_resp = ui.add(Label::new(RichText::new(&name).font(semibold(16.0)).color(t.header_primary)).truncate().sense(Sense::click()));
                                        // One of yours: the icon and name go to it.
                                        if *joined {
                                            let a = icon_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                            let b = name_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                            if a.clicked() || b.clicked() {
                                                go_guild = Some(*guild);
                                            }
                                        }
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 0.0;
                                            match online {
                                                Some(n) => {
                                                    ui.label(RichText::new(crate::i18n::trf("{n} Online", &[("n", &group_digits(n))])).size(12.0).color(t.text_normal));
                                                    let (d, _) = ui.allocate_exact_size(vec2(20.0, 12.0), Sense::hover());
                                                    ui.painter().circle_filled(d.center(), 2.0, t.text_muted.gamma_multiply(0.5));
                                                    ui.label(RichText::new(crate::i18n::tr("Discoverable Server")).size(12.0).color(t.text_normal));
                                                }
                                                None => {
                                                    ui.label(RichText::new(crate::i18n::tr("Invite-Only Server")).size(12.0).color(t.text_normal));
                                                }
                                            }
                                        });
                                    });
                                });
                                // Not one of yours: up to 12 more of its stickers.
                                let more: Vec<(Id, u8, String)> = public
                                    .as_ref()
                                    .and_then(|g| g["stickers"].as_array())
                                    .map(|a| a.iter().take(13).filter_map(sticker_of).filter(|s| s.0 != id).take(12).collect())
                                    .unwrap_or_default();
                                if *joined || more.is_empty() {
                                    return;
                                }
                                ui.add_space(8.0);
                                toggle_more = ui
                                    .horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let l = ui.add(Label::new(RichText::new(crate::i18n::tr("Show More Stickers")).font(semibold(12.0)).color(t.interactive_normal)).sense(Sense::click()));
                                        // Chevron down when open, right when closed.
                                        let chevron = if show_more { "\u{E70D}" } else { "\u{E76C}" };
                                        let c = ui.add(Label::new(RichText::new(chevron).font(icon_font(12.0)).color(t.interactive_normal)).sense(Sense::click()));
                                        l.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() || c.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
                                    })
                                    .inner;
                                if show_more {
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = vec2(4.0, 8.0);
                                        for (sid, fmt, name) in &more {
                                            let (r, resp) = ui.allocate_exact_size(vec2(36.0, 32.0), Sense::hover());
                                            let r = Rect::from_center_size(r.center(), vec2(32.0, 32.0));
                                            expression::paint_sticker(ui, r, *sid, *fmt, play && resp.hovered(), None);
                                            resp.on_hover_text(name);
                                        }
                                    });
                                }
                            });
                        }
                    }
                });
            });
        let mut close = false;
        if toggle_more {
            if let Some(p) = self.sticker_popout.as_mut() {
                p.show_more = !p.show_more;
            }
        }
        if view_pack {
            close = true;
            if let Some((ch, r)) = self.compose.composer_rect {
                self.toggle_expression(ch, crate::features::ExpressionTab::Stickers, r.right_top());
            }
        }
        if get_nitro {
            close = true;
            self.open_store_page(crate::features::StorePage::Nitro);
        }
        if let Some(g) = go_guild {
            close = true;
            self.select_guild(Some(g));
        }
        if close || (area.response.clicked_elsewhere() && frame > opened + 1) || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.sticker_popout = None;
        }
    }
}

/// 1024 → "1,024".
pub(super) fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The pass a click off the emoji picker closed it in.
pub fn dismissed_id() -> egui::Id {
    egui::Id::new("emoji_picker_dismissed")
}
