//! A server's channel-list header (banner, Boost Goal bar, and the Events /
//! Server Shop / Members / Server Boosts rows) and what those rows open:
//! RustCord's own Server Boosts page, Discord's Members table and the Server
//! Shop in place of the chat, and the Events popup with Discord's Create
//! Event flow.

use super::paint_avatar;
use crate::app::RustCord;
use crate::store::Store;
use crate::style::{icon, icon_font, overlay, Theme};
use chrono::{DateTime, Local, NaiveDate, TimeZone, Timelike, Utc};
use discord::model::{channel_kind, permissions, Guild, Id, Role, User};
use eframe::egui::{
    self, pos2, vec2, Align2, CentralPanel, Color32, FontId, Frame, Key, Margin, Order, Pos2, Rect, Response,
    RichText, Rounding, ScrollArea, Sense, Shadow, Stroke, TextEdit, TopBottomPanel, Ui,
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// Permission bits `discord::model::permissions` doesn't name.
pub const KICK_MEMBERS: u64 = 1 << 1;
pub const BAN_MEMBERS: u64 = 1 << 2;
pub const MANAGE_EVENTS: u64 = 1 << 33;
pub const MODERATE_MEMBERS: u64 = 1 << 40;
pub const CREATE_EVENTS: u64 = 1 << 44;

const BRAND: Color32 = Color32::from_rgb(0x58, 0x65, 0xf2);
const GREEN: Color32 = Color32::from_rgb(0x23, 0xa5, 0x5a);

/// The banner at the top of the channel list (Discord's proportions).
/// Discord's sidebar banner height.
pub(super) const BANNER_H: f32 = 130.0;

/// Boosts each level needs, in total (Discord's thresholds).
pub const LEVELS: [u32; 3] = [2, 7, 14];
// Segoe Fluent glyphs.
const G_CALENDAR: &str = "\u{E787}";
const G_PIN: &str = "\u{E707}";
const G_LINK: &str = "\u{E71B}";
const G_LEFT: &str = "\u{E76B}";
const G_OPEN: &str = "\u{E8A7}";
const G_CONTACT: &str = "\u{E77B}";
const G_DOWNLOAD: &str = "\u{E896}";
/// A page shown in place of the chat.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GuildPage {
    Members,
    Boosts,
    Shop,
}

#[derive(Default)]
pub struct GuildPages {
    /// The page in place of the chat: server, page, and the channel that was
    /// open then (going to any other channel or server leaves the page).
    pub open: Option<(Id, GuildPage, Option<Id>)>,
    pub events: Option<EventsPopup>,
    pub members: Option<MembersPage>,
    /// The Server Boosts page (what Discord sent for it, the perks pop-up).
    pub boosts: super::boosts::BoostsState,
    /// Positions before a drag-and-drop reorder, put back if Discord refuses it.
    pub reorder_undo: Vec<(Id, i32, Option<Id>)>,
}

/// The Events popup (and its Create Event steps).
pub struct EventsPopup {
    pub guild: Id,
    pub opened_frame: u64,
    pub create: Option<EventDraft>,
}

/// Discord's Create Event flow: Location → Event Info → Review.
pub struct EventDraft {
    pub step: u8,
    /// Discord's entity types: 1 stage, 2 voice, 3 somewhere else.
    pub kind: u8,
    pub channel: Option<Id>,
    pub location: String,
    pub name: String,
    pub start_date: NaiveDate,
    pub start_min: u32,
    pub end_date: NaiveDate,
    pub end_min: u32,
    pub description: String,
    /// What Discord said when creating failed.
    pub error: Option<String>,
}

impl EventDraft {
    fn new(kind: u8, channel: Option<Id>) -> Self {
        // On the hour, at least half an hour from now; ending an hour later.
        let start = Local::now() + chrono::Duration::minutes(90);
        let end = start + chrono::Duration::hours(1);
        EventDraft {
            step: 0,
            kind,
            channel,
            location: String::new(),
            name: String::new(),
            start_date: start.date_naive(),
            start_min: start.hour() * 60,
            end_date: end.date_naive(),
            end_min: end.hour() * 60,
            description: String::new(),
            error: None,
        }
    }

    fn start(&self) -> Option<DateTime<Local>> {
        local_at(self.start_date, self.start_min)
    }

    fn end(&self) -> Option<DateTime<Local>> {
        local_at(self.end_date, self.end_min)
    }

    /// Why "Next" / "Create Event" can't go on yet.
    fn problem(&self, step: u8) -> Option<&'static str> {
        if step == 0 || step == 2 {
            match self.kind {
                1 | 2 if self.channel.is_none() => return Some("Pick a channel for the event."),
                3 if self.location.trim().is_empty() => return Some("Enter where the event is."),
                _ => {}
            }
        }
        if step >= 1 {
            if self.name.trim().is_empty() {
                return Some("Give your event a topic.");
            }
            match self.start() {
                Some(s) if s > Local::now() => {
                    if self.kind == 3 && self.end().is_none_or(|e| e <= s) {
                        return Some("The end has to be after the start.");
                    }
                }
                _ => return Some("Pick a start time in the future."),
            }
        }
        None
    }

    /// POST /guilds/{id}/scheduled-events body.
    fn body(&self) -> Option<Value> {
        let iso = |t: DateTime<Local>| t.with_timezone(&Utc).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut body = json!({
            "name": self.name.trim(),
            "privacy_level": 2,
            "entity_type": self.kind,
            "scheduled_start_time": iso(self.start()?),
        });
        if !self.description.trim().is_empty() {
            body["description"] = json!(self.description.trim());
        }
        if self.kind == 3 {
            body["entity_metadata"] = json!({ "location": self.location.trim() });
            body["scheduled_end_time"] = json!(iso(self.end()?));
        } else {
            body["channel_id"] = json!(self.channel?.to_string());
        }
        Some(body)
    }
}

/// Discord's Members table.
pub struct MembersPage {
    pub guild: Id,
    pub search: String,
    /// When the search box last changed (searches are debounced).
    pub edited: Option<Instant>,
    /// The search the rows are for.
    pub query: String,
    /// Discord's member sort: 1 newest members, 2 oldest members, 3 newest
    /// accounts, 4 oldest accounts.
    pub sort: u8,
    pub page: usize,
    pub per_page: usize,
    pub rows: Vec<MemberRow>,
    pub total: Option<u64>,
    /// Request counter: answers to older searches are dropped.
    pub seq: u64,
    pub loading: bool,
    pub append: bool,
    /// No more pages to fetch.
    pub exhausted: bool,
    pub error: Option<String>,
    /// Discord is still indexing the server: ask again then.
    pub retry_at: Option<Instant>,
    /// Showing members RustCord already knew (member search failed).
    pub fallback: bool,
}

impl MembersPage {
    fn new(guild: Id) -> Self {
        MembersPage {
            guild,
            search: String::new(),
            edited: None,
            query: String::new(),
            sort: 1,
            page: 0,
            per_page: 12,
            rows: Vec::new(),
            total: None,
            seq: 0,
            loading: false,
            append: false,
            exhausted: false,
            error: None,
            retry_at: None,
            fallback: false,
        }
    }
}

#[derive(Clone)]
pub struct MemberRow {
    pub user: User,
    pub nick: Option<String>,
    pub roles: Vec<Id>,
    pub joined: Option<DateTime<Utc>>,
    pub invite: Option<String>,
    /// Discord's join source type (bot, discovery, invite, vanity URL…).
    pub source: Option<u64>,
}

/// A scheduled event, as the Events popup shows it.
#[derive(Clone, Default)]
struct EventCard {
    name: String,
    description: String,
    when: String,
    live: bool,
    place_glyph: &'static str,
    place: String,
    interested: Option<u64>,
    image: Option<String>,
}

// ---- small helpers ------------------------------------------------------

pub(super) fn strong(s: f32) -> FontId {
    FontId::new(s, egui::FontFamily::Name(crate::style::BOLD.into()))
}

pub(super) fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

fn shadow() -> Shadow {
    Shadow { offset: vec2(0.0, 8.0), blur: 24.0, spread: 0.0, color: Color32::from_black_alpha(140) }
}

fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Utc))
}

fn local_at(date: NaiveDate, minutes: u32) -> Option<DateTime<Local>> {
    date.and_hms_opt(minutes / 60, minutes % 60, 0).and_then(|n| Local.from_local_datetime(&n).earliest())
}

fn clock(minutes: u32) -> String {
    let t = chrono::NaiveTime::from_hms_opt(minutes / 60, minutes % 60, 0).unwrap_or_default();
    t.format(if super::hour24() { "%H:%M" } else { "%-I:%M %p" }).to_string()
}

/// Discord's Members table times: "17 hrs ago", "4 months ago".
fn ago(secs: i64) -> String {
    let s = secs.max(0);
    let (n, one, many) = match s {
        s if s < 60 => return crate::i18n::tr("just now").into(),
        s if s < 3_600 => (s / 60, "{n} min ago", "{n} mins ago"),
        s if s < 86_400 => (s / 3_600, "{n} hr ago", "{n} hrs ago"),
        s if s < 86_400 * 30 => (s / 86_400, "{n} day ago", "{n} days ago"),
        s if s < 86_400 * 365 => (s / (86_400 * 30), "{n} month ago", "{n} months ago"),
        s => (s / (86_400 * 365), "{n} year ago", "{n} years ago"),
    };
    crate::i18n::trf(if n == 1 { one } else { many }, &[("n", &n)])
}

/// "Today at 7:00 PM", "Tomorrow at …", "Sat 8 Nov at …".
fn event_when(start: DateTime<Utc>) -> String {
    let l = start.with_timezone(&Local);
    let today = Local::now().date_naive();
    let day = if l.date_naive() == today {
        crate::i18n::tr("Today").to_string()
    } else if Some(l.date_naive()) == today.succ_opt() {
        crate::i18n::tr("Tomorrow").to_string()
    } else {
        l.format("%a %-d %b").to_string()
    };
    crate::i18n::trf("{day} at {time}", &[("day", &day), ("time", &l.format(if super::hour24() { "%H:%M" } else { "%-I:%M %p" }))])
}

pub(super) fn has_feature(g: &Guild, f: &str) -> bool {
    g.features.as_ref().is_some_and(|v| v.iter().any(|x| x == f))
}

/// Boost level and count (the level from Discord when it says, else from the count).
pub(super) fn boost_level(g: &Guild) -> (u8, u32) {
    let boosts = g.premium_subscription_count.unwrap_or(0);
    let tier = g.premium_tier.unwrap_or_else(|| LEVELS.iter().filter(|n| boosts >= **n).count() as u8);
    (tier.min(3), boosts)
}

/// Members page: Discord shows it to moderators.
fn can_see_members(perms: u64) -> bool {
    perms & (permissions::MANAGE_GUILD | KICK_MEMBERS | BAN_MEMBERS | MODERATE_MEMBERS) != 0
}

/// Server Shop row, as Discord shows it: the server sells something, or it's
/// eligible for creator monetization and you could set a shop up. (A server
/// without either has no row, even for its owner.)
fn shows_shop(g: &Guild, perms: u64) -> bool {
    ["CREATOR_STORE_PAGE", "PRODUCTS_AVAILABLE_FOR_PURCHASE", "ROLE_SUBSCRIPTIONS_AVAILABLE_FOR_PURCHASE"]
        .iter()
        .any(|f| has_feature(g, f))
        || (["CREATOR_MONETIZABLE", "CREATOR_MONETIZABLE_PROVISIONAL", "ROLE_SUBSCRIPTIONS_ENABLED"].iter().any(|f| has_feature(g, f))
            && perms & permissions::MANAGE_GUILD != 0)
}

fn events_tag(gid: Id) -> String {
    format!("gp:events:{gid}")
}

/// A rounded rect filled with a left → right gradient.
fn gradient_rrect(painter: &egui::Painter, rect: Rect, r: f32, left: Color32, right: Color32) {
    let mut outline = Vec::new();
    egui::epaint::tessellator::path::rounded_rectangle(&mut outline, rect, Rounding::same(r));
    let color = |x: f32| left.lerp_to_gamma(right, ((x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0));
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.center(), color(rect.center().x));
    for p in &outline {
        mesh.colored_vertex(*p, color(p.x));
    }
    let n = outline.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn hexagon(c: Pos2, r: f32) -> Vec<Pos2> {
    (0..6)
        .map(|i| {
            let a = std::f32::consts::FRAC_PI_3 * i as f32 - std::f32::consts::FRAC_PI_2;
            c + vec2(a.cos() * r * 0.9, a.sin() * r)
        })
        .collect()
}

/// Discord's Server Boost gem: a hexagon outline with a solid core.
pub(super) fn paint_boost_gem(p: &egui::Painter, c: Pos2, size: f32, color: Color32) {
    let r = size / 2.0;
    p.add(egui::Shape::closed_line(hexagon(c, r), Stroke::new((size / 9.0).max(1.4), color)));
    p.add(egui::Shape::convex_polygon(hexagon(c, r * 0.42), color, Stroke::NONE));
}

/// A 4-point sparkle.
fn paint_sparkle(p: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    let k = r * 0.28;
    let pts = vec![c + vec2(0.0, -r), c + vec2(k, -k), c + vec2(r, 0.0), c + vec2(k, k), c + vec2(0.0, r), c + vec2(-k, k), c + vec2(-r, 0.0), c + vec2(-k, -k)];
    p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// A flat rounded button. Returns its response.
fn button(ui: &mut Ui, label: &str, fill: Color32, fg: Color32, size: egui::Vec2, enabled: bool) -> Response {
    let (r, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let fill = if !enabled { fill.gamma_multiply(0.5) } else if resp.hovered() { fill.lerp_to_gamma(Color32::BLACK, 0.12) } else { fill };
    ui.painter().rect_filled(r, 8.0, fill);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, crate::i18n::tr(label), strong(14.0), if enabled { fg } else { fg.gamma_multiply(0.6) });
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Buttons and combo boxes styled as Discord's form inputs.
fn input_look(ui: &mut Ui, t: &Theme) {
    ui.style_mut().spacing.button_padding = vec2(12.0, 9.0);
    let w = &mut ui.visuals_mut().widgets;
    for s in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        s.weak_bg_fill = t.input_bg;
        s.bg_fill = t.input_bg;
        s.rounding = Rounding::same(8.0);
        s.expansion = 0.0;
    }
    w.inactive.bg_stroke = Stroke::new(1.0_f32, t.border_subtle);
    w.hovered.bg_stroke = Stroke::new(1.0_f32, t.interactive_muted);
    w.open.bg_stroke = Stroke::new(1.0_f32, BRAND);
}

/// A dark, rounded text input like Discord's forms.
fn form_input(ui: &mut Ui, t: &Theme, text: &mut String, hint: &str, max: usize, id: egui::Id, multiline: bool) -> Response {
    let out = Frame::none()
        .fill(t.input_bg)
        .rounding(8.0)
        .stroke(Stroke::new(1.0_f32, t.border_subtle))
        .inner_margin(Margin::symmetric(10.0, 9.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let edit = if multiline { TextEdit::multiline(text).desired_rows(4) } else { TextEdit::singleline(text) };
            ui.add(
                edit.id(id)
                    .frame(false)
                    .desired_width(ui.available_width())
                    .hint_text(RichText::new(crate::i18n::tr(hint)).color(t.text_muted))
                    .font(FontId::proportional(15.0))
                    .text_color(t.text_normal)
                    .char_limit(max),
            )
        });
    if out.inner.has_focus() {
        ui.painter().rect_stroke(out.response.rect, 8.0, Stroke::new(1.0_f32, BRAND));
    }
    out.inner
}

fn field_label(ui: &mut Ui, t: &Theme, text: &str, required: bool) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.label(RichText::new(crate::i18n::tr(text)).font(strong(13.0)).color(t.header_secondary));
        if required {
            ui.label(RichText::new("*").font(strong(13.0)).color(t.danger));
        }
    });
    ui.add_space(6.0);
}

/// The 48px page header: icon, title, bottom border.
fn page_header(ui: &mut Ui, t: &Theme, id: &str, title: &str, glyph: Option<&str>, right: impl FnOnce(&mut Ui)) {
    TopBottomPanel::top(egui::Id::new(id))
        .exact_height(super::HEADER)
        .frame(Frame::none().fill(t.page(t.bg_primary)).inner_margin(Margin::symmetric(16.0, 0.0)))
        .show_inside(ui, |ui| {
            let full = ui.max_rect().expand2(vec2(16.0, 0.0));
            ui.painter().hline(full.x_range(), full.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                match glyph {
                    Some(g) => {
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, g, icon_font(19.0), t.text_muted);
                    }
                    None => paint_boost_gem(ui.painter(), r.center(), 18.0, t.text_muted),
                }
                ui.label(RichText::new(crate::i18n::tr(title)).font(strong(16.0)).color(t.header_primary));
                right(ui);
            });
        });
}

/// Paint the header's part of the server banner (top of the channel list).
/// `scroll`: how far the channel list is scrolled.
/// How much of the server banner still shows after scrolling the channel list
/// by `scroll` px: Discord fades it out over the first 88 px.
pub(super) fn banner_visibility(scroll: f32) -> f32 {
    (1.0 - scroll / 88.0).clamp(0.0, 1.0)
}

/// Discord's server banner at the top of the channel list, behind the header
/// and the list's first rows (`area` is the whole sidebar column): 130 px tall,
/// sliding up 90 px over the first 88 px of scrolling while it fades out.
pub(super) fn paint_sidebar_banner(ui: &Ui, area: Rect, url: &str, scroll: f32) {
    let opacity = banner_visibility(scroll);
    if opacity <= 0.0 {
        return;
    }
    let shift = (scroll * 90.0 / 88.0).clamp(0.0, 90.0);
    let rect = Rect::from_min_size(pos2(area.left(), area.top() - shift), vec2(area.width(), BANNER_H));
    let img = egui::Image::new(url.to_string());
    if let Ok(egui::load::TexturePoll::Ready { texture }) = img.load_for_size(ui.ctx(), rect.size()) {
        // object-fit: cover.
        let (tw, th) = (texture.size.x.max(1.0), texture.size.y.max(1.0));
        let scale = (rect.width() / tw).max(rect.height() / th);
        let (vw, vh) = ((rect.width() / scale / tw).min(1.0), (rect.height() / scale / th).min(1.0));
        let uv = Rect::from_min_max(pos2((1.0 - vw) / 2.0, (1.0 - vh) / 2.0), pos2((1.0 + vw) / 2.0, (1.0 + vh) / 2.0));
        // What shows of it: inside the column, under its rounded top-left corner.
        let shown = rect.intersect(area);
        if shown.height() <= 0.5 {
            return;
        }
        let mut outline = Vec::new();
        egui::epaint::tessellator::path::rounded_rectangle(&mut outline, shown, Rounding { nw: 8.0, ..Rounding::ZERO });
        let tint = Color32::WHITE.gamma_multiply(opacity);
        let uv_at = |p: egui::Pos2| {
            pos2(
                uv.left() + (p.x - rect.left()) / rect.width() * uv.width(),
                uv.top() + (p.y - rect.top()) / rect.height() * uv.height(),
            )
        };
        let mut mesh = egui::Mesh::with_texture(texture.id);
        mesh.vertices.push(egui::epaint::Vertex { pos: shown.center(), uv: uv_at(shown.center()), color: tint });
        for q in &outline {
            mesh.vertices.push(egui::epaint::Vertex { pos: *q, uv: uv_at(*q), color: tint });
        }
        let n = outline.len() as u32;
        for i in 0..n {
            mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
        }
        ui.painter().with_clip_rect(area.intersect(ui.clip_rect())).add(egui::Shape::mesh(mesh));
    }
}

/// The soft dark ellipse Discord puts behind the server name over a banner
/// (black 52 %, blurred 10 px; 1.5 × the sidebar wide, twice the header tall).
pub(super) fn paint_header_shadow(painter: &egui::Painter, header: Rect, opacity: f32) {
    if opacity <= 0.0 {
        return;
    }
    let center = pos2(header.center().x, header.top() + 4.0);
    let (rx, ry, blur) = (header.width() * 0.75, super::HEADER + 1.0, 10.0);
    let core = Color32::from_black_alpha((0.52 * opacity * 255.0) as u8);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center, core);
    let n = 48u32;
    // Inner ring at full strength, outer ring clear: a blurred edge.
    for ring in 0..2 {
        let (sx, sy, c) = if ring == 0 { (rx - blur, ry - blur, core) } else { (rx + blur, ry + blur, Color32::TRANSPARENT) };
        for i in 0..n {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            mesh.colored_vertex(center + vec2(a.cos() * sx, a.sin() * sy), c);
        }
    }
    for i in 0..n {
        let j = (i + 1) % n;
        mesh.add_triangle(0, 1 + i, 1 + j);
        mesh.add_triangle(1 + i, 1 + n + i, 1 + n + j);
        mesh.add_triangle(1 + i, 1 + n + j, 1 + j);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// The "Boost Goal" bar. Discord's goal is everything Boosts can buy: Level 3
/// (14) plus every standalone perk (Server Tag 3, Enhanced Role Styles 3 and
/// the four badge packs 3 + 5 + 3 + 2), 33 in all; a server Discord gives
/// Level 3 for free only counts the perks.
/// Discord's boost progress pill: the panel surface, a pink fill (40 % at its
/// leading edge fading to 10 %) inset 2 px, 12 px semibold labels and a chevron.
fn paint_boost_bar(ui: &Ui, bar: Rect, goal: u32, boosts: u32, hovered: bool, t: &Theme) {
    let p = ui.painter();
    let goal_label = crate::i18n::tr("Boost Goal");
    let label = if boosts >= goal { format!("{goal_label} \u{1F389}") } else { goal_label.to_string() };
    let right = if boosts >= goal { crate::i18n::trf("{boosts} Boosts", &[("boosts", &boosts)]) } else { crate::i18n::trf("{boosts}/{goal} Boosts", &[("boosts", &boosts), ("goal", &goal)]) };
    let frac = (boosts as f32 / goal.max(1) as f32).clamp(0.0, 1.0);
    let h = bar.height();
    if !super::paint_theme_surface(ui.ctx(), p, bar, h / 2.0, super::surface::PANEL, t) {
        p.rect_filled(bar, h / 2.0, t.bg_secondary_alt);
    }
    if hovered {
        p.rect_filled(bar, h / 2.0, t.bg_hover);
    }
    if frac > 0.0 {
        let inner = bar.shrink(2.0);
        let fill = Rect::from_min_size(inner.min, vec2((inner.width() * frac).max(inner.height()).min(inner.width()), inner.height()));
        let pink = |a: f32| crate::style::rgba(255, 76, 210, (a * 255.0) as u8);
        gradient_rrect(p, fill, fill.height() / 2.0, pink(0.1), pink(0.4));
    }
    let text = t.text_normal;
    super::paint_text_emoji(ui, p, pos2(bar.left() + 8.0, bar.center().y), &label, strong(12.0), text);
    p.text(pos2(bar.right() - 14.0, bar.center().y), Align2::CENTER_CENTER, icon::CHEVRON, icon_font(9.0), text);
    p.text(pos2(bar.right() - 22.0, bar.center().y), Align2::RIGHT_CENTER, right, strong(12.0), text);
}

/// One fixed row under the banner (Events, Server Shop, …).
fn header_row(ui: &mut Ui, t: &Theme, glyph: Option<&str>, label: &str, selected: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    let inner = Rect::from_min_max(pos2(rect.left() + 8.0, rect.top() + 1.0), pos2(rect.right() - 8.0, rect.bottom() - 1.0));
    // Same metrics as a channel row (Discord: 20 px icon 8 px in, 16 px medium at 36 px).
    if selected || resp.hovered() {
        ui.painter().rect_filled(inner, 8.0, if selected { t.bg_selected } else { t.bg_hover });
    }
    let fg = if selected {
        t.interactive_active
    } else if resp.hovered() {
        t.interactive_hover
    } else {
        t.channel_default
    };
    let c = pos2(inner.left() + 18.0, inner.center().y);
    match glyph {
        Some(g) => {
            ui.painter().text(c, Align2::CENTER_CENTER, g, icon_font(20.0), fg);
        }
        None => paint_boost_gem(ui.painter(), c, 20.0, fg),
    }
    let font = if selected { strong(16.0) } else { crate::style::medium(16.0) };
    ui.painter().text(pos2(inner.left() + 36.0, inner.center().y), Align2::LEFT_CENTER, crate::i18n::tr(label), font, fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn parse_events(v: &Value, store: &Store) -> Vec<EventCard> {
    let mut list: Vec<(u64, Option<DateTime<Utc>>, EventCard)> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| matches!(e["status"].as_u64().unwrap_or(1), 1 | 2))
        .map(|e| {
            let status = e["status"].as_u64().unwrap_or(1);
            let start = e["scheduled_start_time"].as_str().and_then(parse_time);
            let kind = e["entity_type"].as_u64().unwrap_or(0);
            let channel = Id::from_value(&e["channel_id"]).and_then(|c| store.channels.get(&c)).map(Store::channel_label);
            let (place_glyph, place) = match kind {
                1 => (icon::MIC, channel.unwrap_or_else(|| crate::i18n::tr("Stage channel").into())),
                2 => (icon::SPEAK, channel.unwrap_or_else(|| crate::i18n::tr("Voice channel").into())),
                _ => (G_PIN, e["entity_metadata"]["location"].as_str().unwrap_or_default().to_string()),
            };
            let image = match (Id::from_value(&e["id"]), e["image"].as_str()) {
                (Some(id), Some(h)) => Some(format!("https://cdn.discordapp.com/guild-events/{id}/{h}.png?size=512")),
                _ => None,
            };
            let card = EventCard {
                name: e["name"].as_str().unwrap_or_default().to_string(),
                description: e["description"].as_str().unwrap_or_default().to_string(),
                when: start.map(event_when).unwrap_or_default(),
                live: status == 2,
                place_glyph,
                place,
                interested: e["user_count"].as_u64(),
                image,
            };
            (status, start, card)
        })
        .collect();
    // Live first, then soonest.
    list.sort_by_key(|(status, start, _)| (*status != 2, *start));
    list.into_iter().map(|(_, _, c)| c).collect()
}

/// An event card (list and Create Event's review step).
fn event_card(ui: &mut Ui, t: &Theme, e: &EventCard, width: f32) {
    Frame::none()
        .fill(t.bg_secondary)
        .rounding(10.0)
        .stroke(Stroke::new(1.0_f32, t.border_subtle))
        .inner_margin(Margin::same(16.0))
        .show(ui, |ui| {
            ui.set_width(width - 32.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            if let Some(img) = &e.image {
                let (r, _) = ui.allocate_exact_size(vec2(width - 32.0, 140.0), Sense::hover());
                super::paint_cover(ui, r, img, Rounding::same(6.0));
                ui.add_space(12.0);
            }
            // When, and how many are interested.
            let (r, _) = ui.allocate_exact_size(vec2(width - 32.0, 20.0), Sense::hover());
            if e.live {
                ui.painter().circle_filled(pos2(r.left() + 5.0, r.center().y), 4.0, GREEN);
                ui.painter().text(pos2(r.left() + 16.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Happening now"), strong(13.0), GREEN);
            } else {
                ui.painter().text(pos2(r.left() + 7.0, r.center().y), Align2::CENTER_CENTER, G_CALENDAR, icon_font(13.0), t.text_muted);
                ui.painter().text(pos2(r.left() + 20.0, r.center().y), Align2::LEFT_CENTER, &e.when, strong(13.0), t.text_muted);
            }
            if let Some(n) = e.interested {
                let g = ui.painter().text(pos2(r.right(), r.center().y), Align2::RIGHT_CENTER, n.to_string(), strong(13.0), t.text_muted);
                ui.painter().text(pos2(g.left() - 10.0, r.center().y), Align2::CENTER_CENTER, icon::PEOPLE, icon_font(13.0), t.text_muted);
            }
            ui.add_space(8.0);
            ui.add(egui::Label::new(RichText::new(&e.name).font(strong(18.0)).color(t.header_primary)).wrap());
            if !e.description.trim().is_empty() {
                ui.add_space(6.0);
                let text: String = if e.description.chars().count() > 320 {
                    format!("{}…", e.description.chars().take(320).collect::<String>())
                } else {
                    e.description.clone()
                };
                ui.add(egui::Label::new(RichText::new(text).size(14.0).color(t.text_normal)).wrap());
            }
            if !e.place.is_empty() {
                ui.add_space(12.0);
                let y = ui.cursor().top();
                ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0_f32, t.border_subtle));
                ui.add_space(10.0);
                let (r, _) = ui.allocate_exact_size(vec2(width - 32.0, 20.0), Sense::hover());
                ui.painter().text(pos2(r.left() + 8.0, r.center().y), Align2::CENTER_CENTER, e.place_glyph, icon_font(14.0), t.interactive_normal);
                let painter = ui.painter_at(r);
                painter.text(pos2(r.left() + 22.0, r.center().y), Align2::LEFT_CENTER, &e.place, FontId::proportional(14.0), t.interactive_normal);
            }
        });
}

/// Body of POST /guilds/{id}/members-search (see the report for what is
/// assumed about it).
fn members_search_body(query: &str, sort: u8, limit: u32, cursor: Option<&MemberRow>) -> Value {
    let mut body = json!({ "limit": limit, "sort": sort, "or_query": {}, "and_query": {} });
    let q = query.trim();
    if !q.is_empty() {
        if q.len() >= 15 && q.chars().all(|c| c.is_ascii_digit()) {
            body["and_query"] = json!({ "user_id": { "or_query": [q] } });
        } else {
            body["and_query"] = json!({ "usernames": { "or_query": [q] } });
        }
    }
    if let (Some(last), true) = (cursor, sort <= 2) {
        let at = json!({
            "guild_joined_at": last.joined.map(|j| j.timestamp_millis()).unwrap_or(0),
            "user_id": last.user.id.to_string(),
        });
        // Newest first: the next page joined before the last row.
        body[if sort == 2 { "after" } else { "before" }] = at;
    }
    body
}

fn parse_member_rows(v: &Value) -> Vec<MemberRow> {
    v["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let mem = &m["member"];
            let user = User::deserialize(&mem["user"]).ok().filter(|u| u.id.0 != 0)?;
            Some(MemberRow {
                user,
                nick: mem["nick"].as_str().map(String::from),
                roles: mem["roles"].as_array().map(|a| a.iter().filter_map(Id::from_value).collect()).unwrap_or_default(),
                joined: mem["joined_at"].as_str().and_then(parse_time),
                invite: m["source_invite_code"].as_str().filter(|s| !s.is_empty()).map(String::from),
                source: m["join_source_type"].as_u64(),
            })
        })
        .collect()
}

/// How someone joined: (glyph, text).
fn join_method(row: &MemberRow) -> (Option<&'static str>, String) {
    if let Some(code) = &row.invite {
        return (Some(G_LINK), code.clone());
    }
    let text = match row.source {
        Some(1) => "Bot",
        Some(2) => "Integration",
        Some(3) => "Server Discovery",
        Some(4) => "Student Hub",
        Some(5) => "Invite",
        Some(6) => "Vanity URL",
        Some(7) => "Manual approval",
        _ => "Unknown",
    };
    (None, crate::i18n::tr(text).to_string())
}

struct Product {
    name: String,
    description: String,
    price: Option<String>,
    role: bool,
}

fn price_text(cents: u64, currency: &str) -> String {
    let amount = format!("{}.{:02}", cents / 100, cents % 100);
    match currency.to_ascii_lowercase().as_str() {
        "usd" => format!("${amount}"),
        "eur" => format!("€{amount}"),
        "gbp" => format!("£{amount}"),
        other => format!("{amount} {}", other.to_uppercase()),
    }
}

fn parse_products(v: &Value) -> Vec<Product> {
    let list = v.as_array().or_else(|| v["listings"].as_array()).or_else(|| v["products"].as_array());
    list.into_iter()
        .flatten()
        .filter(|p| p["published"].as_bool() != Some(false) || p.get("published").is_none())
        .map(|p| {
            let cents = p["price_tier"].as_u64().or_else(|| p["price"]["amount"].as_u64());
            Product {
                name: p["name"].as_str().unwrap_or(crate::i18n::tr("Product")).to_string(),
                description: p["description"].as_str().unwrap_or_default().to_string(),
                price: cents.map(|c| price_text(c, p["price"]["currency"].as_str().unwrap_or("usd"))),
                role: Id::from_value(&p["role_id"]).is_some(),
            }
        })
        .collect()
}

/// Modal chrome over a dimmed window. The card is a sublayer of the dim, so
/// it always sits right above it (a press on the dim raises the dim) while
/// its own drop-downs can still open on top. Returns whether the dim was
/// clicked.
pub(super) fn modal_frame(ctx: &egui::Context, t: &Theme, id: &str, width: f32, body: impl FnOnce(&mut Ui)) -> bool {
    let screen = ctx.screen_rect();
    let dim = egui::Area::new(egui::Id::new((id, "dim"))).order(Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
        let (_, r) = ui.allocate_exact_size(screen.size(), Sense::click());
        ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(170));
        r.clicked()
    });
    let area = egui::Area::new(egui::Id::new(id)).order(Order::Foreground).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
        Frame::none()
            .fill(t.surface_high)
            .rounding(12.0)
            .stroke(Stroke::new(1.0_f32, t.border_subtle))
            .shadow(shadow())
            .show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 0.0;
                body(ui);
            });
    });
    ctx.set_sublayer(dim.response.layer_id, area.response.layer_id);
    dim.inner
}

/// The close "X" at a modal's top right.
pub(super) fn close_button(ui: &mut Ui, t: &Theme, at: Pos2, id: &str) -> bool {
    let x = Rect::from_center_size(at, vec2(28.0, 28.0));
    let xr = ui.interact(x, egui::Id::new((id, "close")), Sense::click());
    if xr.hovered() {
        ui.painter().rect_filled(x, 6.0, t.bg_hover);
    }
    ui.painter().text(x.center(), Align2::CENTER_CENTER, icon::CLOSE, icon_font(14.0), if xr.hovered() { t.header_primary } else { t.interactive_normal });
    xr.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

enum MembersAction {
    None,
    Refetch,
    More,
    Open(Box<User>, Pos2),
}

impl RustCord {
    /// A Members / Server Boosts / Server Shop page is showing.
    pub fn guild_page_active(&self) -> bool {
        matches!(self.guild_pages.open, Some((g, _, ch)) if Some(g) == self.current_guild && ch == self.current_channel)
    }

    /// Leave the page (and the Events popup) once you've gone elsewhere.
    pub fn guild_pages_follow_navigation(&mut self) {
        if self.guild_pages.open.is_some() && !self.guild_page_active() {
            self.guild_pages.open = None;
        }
        if self.guild_pages.members.is_some() && !matches!(self.guild_pages.open, Some((_, GuildPage::Members, _))) {
            self.guild_pages.members = None;
        }
        if self.guild_pages.events.as_ref().is_some_and(|e| Some(e.guild) != self.current_guild) {
            self.guild_pages.events = None;
        }
    }

    pub fn open_guild_page(&mut self, guild: Id, page: GuildPage) {
        if self.current_guild != Some(guild) {
            self.select_guild(Some(guild));
        }
        self.guild_pages.open = Some((guild, page, self.current_channel));
        self.server_menu = None;
        match page {
            GuildPage::Boosts => self.boosts_open(guild),
            GuildPage::Shop => {
                let tag = format!("gp:shop:{guild}");
                if !self.api_busy(&tag) {
                    self.api(&tag, Method::GET, format!("/guilds/{guild}/products"), None);
                }
            }
            GuildPage::Members => {
                self.guild_pages.members = Some(MembersPage::new(guild));
                self.members_fetch(false);
            }
        }
    }

    /// The Events popup (`create`: straight into Create Event).
    pub fn open_events(&mut self, guild: Id, create: bool) {
        let can_create = self.store.has_perm(guild, MANAGE_EVENTS | CREATE_EVENTS);
        let draft = (create && can_create).then(|| self.new_event_draft(guild));
        self.guild_pages.events = Some(EventsPopup { guild, opened_frame: self.ctx.cumulative_pass_nr(), create: draft });
        self.server_menu = None;
        let tag = events_tag(guild);
        if !self.api_busy(&tag) {
            self.api(&tag, Method::GET, format!("/guilds/{guild}/scheduled-events?with_user_count=true"), None);
        }
    }

    /// Voice and stage channels you can see in a server: (id, kind, name).
    fn event_channels(&self, guild: Id) -> Vec<(Id, u8, String)> {
        let Some(g) = self.store.guilds.get(&guild) else { return Vec::new() };
        let mut list: Vec<(i32, Id, u8, String)> = g
            .channels
            .iter()
            .filter_map(|c| self.store.channels.get(c))
            .filter(|c| channel_kind::is_voice(c.kind) && self.store.can_view(c))
            .map(|c| (c.position, c.id, c.kind, Store::channel_label(c)))
            .collect();
        list.sort();
        list.into_iter().map(|(_, id, k, n)| (id, k, n)).collect()
    }

    fn new_event_draft(&self, guild: Id) -> EventDraft {
        let voice = self.event_channels(guild).into_iter().find(|c| c.1 == channel_kind::GUILD_VOICE).map(|c| c.0);
        match voice {
            Some(v) => EventDraft::new(2, Some(v)),
            None => EventDraft::new(3, None),
        }
    }

    /// The server's banner for the channel list, when it may show one.
    pub(super) fn sidebar_banner(&self, gid: Id) -> Option<String> {
        let g = &self.store.guilds.get(&gid)?.guild;
        let hash = g.banner.as_deref()?;
        let allowed = has_feature(g, "BANNER") || has_feature(g, "ANIMATED_BANNER") || g.premium_tier.unwrap_or(0) >= 2;
        // Static even when animated: a playing banner would redraw all the time.
        allowed.then(|| format!("https://cdn.discordapp.com/banners/{gid}/{hash}.png?size=480"))
    }

    /// Top of a server's channel list: the rest of the banner, the Boost Goal
    /// bar and the Events / Server Shop / Members / Server Boosts rows.
    pub(super) fn guild_list_header(&mut self, ui: &mut Ui, gid: Id, t: &Theme, banner: Option<&str>) {
        let Some(gs) = self.store.guilds.get(&gid) else { return };
        let (_, boosts) = boost_level(&gs.guild);
        let goal = super::boosts::boost_goal(&gs.guild);
        let bar = gs.guild.premium_progress_bar_enabled.unwrap_or(false);
        let perms = self.store.guild_perms(gid);
        let shop = shows_shop(&gs.guild, perms);
        // Discord's Members page is a Community server tool.
        let members = has_feature(&gs.guild, "COMMUNITY") && can_see_members(perms);
        if banner.is_some() {
            // The banner itself is painted behind the header and the list
            // (`paint_sidebar_banner`); here Discord's spacer keeps the first
            // rows below it: the boost bar 19 px under the banner.
            let banner_bottom = ui.max_rect().top() - super::HEADER + BANNER_H;
            let need = banner_bottom + if bar { 19.0 } else { 8.0 } - ui.cursor().top();
            if need > 0.0 {
                ui.add_space(need);
            }
        }
        let mut open: Option<Option<GuildPage>> = None;
        if bar {
            // Discord: a 26 px pill 12 px in from both sides, then a divider.
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
            let b = Rect::from_min_max(pos2(r.left() + 12.0, r.top()), pos2(r.right() - 13.0, r.bottom()));
            paint_boost_bar(ui, b, goal, boosts, resp.hovered(), t);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                open = Some(Some(GuildPage::Boosts));
            }
            ui.add_space(12.0);
            let y = ui.cursor().top() + 0.5;
            let x = ui.max_rect().x_range();
            ui.painter().hline((x.min + 16.0)..=(x.max - 16.0), y, Stroke::new(1.0_f32, t.border_subtle));
            ui.add_space(13.0);
        }
        let events_label = match self.api_result(&events_tag(gid)) {
            Some(Ok(v)) => match v.as_array().map(|a| a.iter().filter(|e| matches!(e["status"].as_u64(), Some(1 | 2))).count()).unwrap_or(0) {
                0 => crate::i18n::tr("Events").to_string(),
                1 => crate::i18n::tr("1 Event").to_string(),
                n => crate::i18n::trf("{n} Events", &[("n", &n)]),
            },
            _ => crate::i18n::tr("Events").to_string(),
        };
        let shown = self.guild_pages.open.filter(|_| self.guild_page_active()).map(|(_, p, _)| p);
        let events_open = self.guild_pages.events.as_ref().is_some_and(|e| e.guild == gid);
        if header_row(ui, t, Some(G_CALENDAR), &events_label, events_open).clicked() {
            open = Some(None);
        }
        if shop && header_row(ui, t, Some(icon::SHOP), "Server Shop", shown == Some(GuildPage::Shop)).clicked() {
            open = Some(Some(GuildPage::Shop));
        }
        if members && header_row(ui, t, Some(icon::PEOPLE), "Members", shown == Some(GuildPage::Members)).clicked() {
            open = Some(Some(GuildPage::Members));
        }
        if header_row(ui, t, Some(icon::BOOST), "Server Boosts", shown == Some(GuildPage::Boosts)).clicked() {
            open = Some(Some(GuildPage::Boosts));
        }
        // Discord: the divider 11 px under the last row, the category right after.
        ui.add_space(11.0);
        let y = ui.cursor().top() + 0.5;
        let x = ui.max_rect().x_range();
        ui.painter().hline((x.min + 16.0)..=(x.max - 16.0), y, Stroke::new(1.0_f32, t.border_subtle));
        ui.add_space(1.0);
        match open {
            Some(Some(p)) => self.open_guild_page(gid, p),
            Some(None) => self.open_events(gid, false),
            None => {}
        }
    }

    /// The page in place of the chat.
    pub fn guild_page_ui(&mut self, ui: &mut Ui) {
        let Some((gid, page, _)) = self.guild_pages.open else { return };
        match page {
            GuildPage::Boosts => self.boosts_page_ui(ui, gid),
            GuildPage::Members => self.members_page_ui(ui, gid),
            GuildPage::Shop => self.shop_page_ui(ui, gid),
        }
    }

    // ---- Members ----------------------------------------------------------

    /// Ask Discord's member search for the current query (or the next page).
    fn members_fetch(&mut self, append: bool) {
        let Some(m) = self.guild_pages.members.as_mut() else { return };
        // Sorting by account age can't page by join date: ask for more at once.
        let (limit, cursor) = match (append, m.sort <= 2) {
            (true, true) => (250, m.rows.last().cloned()),
            (true, false) => ((m.rows.len() as u32 + 250).min(1000), None),
            (false, _) => (250, None),
        };
        let append = append && cursor.is_some();
        m.seq += 1;
        let tag = format!("gp:members:{}", m.seq);
        let body = members_search_body(&m.search, m.sort, limit, cursor.as_ref());
        m.query = m.search.trim().to_string();
        m.edited = None;
        m.loading = true;
        m.append = append;
        m.retry_at = None;
        if !append {
            m.error = None;
        }
        let path = format!("/guilds/{}/members-search", m.guild);
        self.api_results.retain(|k, _| !k.starts_with("gp:members:") || *k == tag);
        self.api(&tag, Method::POST, path, Some(body));
    }

    /// Pick up member search answers.
    fn members_poll(&mut self, ctx: &egui::Context) {
        let Some(seq) = self.guild_pages.members.as_ref().map(|m| m.seq) else { return };
        let current = format!("gp:members:{seq}");
        // Answers to searches typed over since.
        self.api_results.retain(|k, _| !k.starts_with("gp:members:") || *k == current);
        let Some(result) = self.api_take(&current) else { return };
        let Some(gid) = self.guild_pages.members.as_ref().map(|m| m.guild) else { return };
        match result {
            Ok(v) if v.get("members").is_none() && v["code"].as_u64() == Some(110_000) => {
                // "Index not yet available": Discord is indexing the server.
                let secs = v["retry_after"].as_f64().unwrap_or(5.0).clamp(1.0, 30.0);
                if let Some(m) = self.guild_pages.members.as_mut() {
                    m.retry_at = Some(Instant::now() + Duration::from_secs_f64(secs));
                }
                ctx.request_repaint_after(Duration::from_secs_f64(secs));
            }
            Ok(v) => {
                // Remember who RustCord saw (names and colours elsewhere use it).
                for m in v["members"].as_array().into_iter().flatten() {
                    let mem = &m["member"];
                    if Id::from_value(&mem["user"]["id"]).is_some() {
                        self.store.remember_member(gid, mem);
                        if let Ok(u) = User::deserialize(&mem["user"]) {
                            self.store.users.entry(u.id).or_insert(u);
                        }
                    }
                }
                let rows = parse_member_rows(&v);
                let Some(m) = self.guild_pages.members.as_mut() else { return };
                let before = if m.append { m.rows.len() } else { 0 };
                if m.append {
                    for r in rows {
                        if !m.rows.iter().any(|x| x.user.id == r.user.id) {
                            m.rows.push(r);
                        }
                    }
                } else {
                    m.rows = rows;
                    m.page = 0;
                }
                m.total = v["total_result_count"].as_u64();
                // Done when a page brings nobody new (or RustCord has everyone).
                m.exhausted = m.rows.len() == before || m.total.is_some_and(|t| m.rows.len() as u64 >= t);
                if m.exhausted && !m.rows.is_empty() {
                    m.page = m.page.min((m.rows.len() - 1) / m.per_page);
                }
                m.loading = false;
                m.fallback = false;
            }
            Err(e) if self.guild_pages.members.as_ref().is_some_and(|m| m.append) => {
                // A later page failed: keep what RustCord has.
                if let Some(m) = self.guild_pages.members.as_mut() {
                    m.loading = false;
                    m.exhausted = true;
                    m.error = Some(e);
                }
            }
            Err(e) => {
                // Member search refused or unknown: show the members RustCord
                // has already seen in this server instead.
                let q = self.guild_pages.members.as_ref().map(|m| m.query.to_lowercase()).unwrap_or_default();
                let mut rows: Vec<MemberRow> = self
                    .store
                    .members
                    .iter()
                    .filter(|((g, _), _)| *g == gid)
                    .filter_map(|((_, u), info)| {
                        let user = self.store.users.get(u)?.clone();
                        Some(MemberRow { user, nick: info.nick.clone(), roles: info.roles.clone(), joined: None, invite: None, source: None })
                    })
                    .filter(|r| {
                        q.is_empty()
                            || r.user.id.to_string() == q
                            || r.user.username.to_lowercase().contains(&q)
                            || r.user.display_name().to_lowercase().contains(&q)
                            || r.nick.as_deref().is_some_and(|n| n.to_lowercase().contains(&q))
                    })
                    .collect();
                rows.sort_by_key(|r| std::cmp::Reverse(r.user.id));
                let Some(m) = self.guild_pages.members.as_mut() else { return };
                m.total = Some(rows.len() as u64);
                m.rows = rows;
                m.page = 0;
                m.loading = false;
                m.exhausted = true;
                m.fallback = true;
                m.error = Some(e);
            }
        }
    }

    fn members_page_ui(&mut self, ui: &mut Ui, gid: Id) {
        let t = self.theme.clone();
        if self.guild_pages.members.as_ref().is_none_or(|m| m.guild != gid) {
            self.guild_pages.members = Some(MembersPage::new(gid));
            self.members_fetch(false);
        }
        self.members_poll(ui.ctx());
        page_header(ui, &t, "gp_members_header", "Members", Some(icon::PEOPLE), |_| {});
        let mut action = MembersAction::None;
        let now = Utc::now();
        {
            let store = &self.store;
            let Some(m) = self.guild_pages.members.as_mut() else { return };
            let roles: &[Role] = store.guilds.get(&gid).map(|g| g.guild.roles.as_slice()).unwrap_or(&[]);
            CentralPanel::default().frame(Frame::none().fill(t.page(t.bg_primary))).show_inside(ui, |ui| {
                ScrollArea::vertical().id_salt("gp_members_scroll").auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add_space(16.0);
                    let full = ui.available_width();
                    let w = full - 32.0;
                    let left = ui.max_rect().left() + 16.0;
                    let card_top = ui.cursor().top();
                    let bg = ui.painter().add(egui::Shape::Noop);

                    // Title, search, sort.
                    ui.allocate_ui_with_layout(vec2(full, 60.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add_space(32.0);
                        let title = if m.query.is_empty() && m.sort == 1 { "Recent Members" } else { "Members" };
                        ui.label(RichText::new(crate::i18n::tr(title)).font(strong(16.0)).color(t.header_primary));
                        if let Some(n) = m.total {
                            ui.add_space(6.0);
                            ui.label(RichText::new(format!("{n}")).font(strong(13.0)).color(t.text_muted));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_space(32.0);
                            ui.scope(|ui| {
                                input_look(ui, &t);
                                let before = m.sort;
                                let label = |s: u8| match s {
                                    1 => "Newest members",
                                    2 => "Oldest members",
                                    3 => "Newest accounts",
                                    _ => "Oldest accounts",
                                };
                                crate::ui::select::Select::from_id_salt("gp_members_sort").width(190.0).field_height(32.0).selected_text(RichText::new(crate::i18n::trf("Sort: {sort}", &[("sort", &crate::i18n::tr(label(m.sort)))])).size(13.0)).show_ui(ui, |ui| {
                                    for s in 1..=4u8 {
                                        crate::ui::select::option_value(ui, &mut m.sort, s, crate::i18n::tr(label(s)));
                                    }
                                });
                                if m.sort != before {
                                    action = MembersAction::Refetch;
                                }
                            });
                            ui.add_space(8.0);
                            let (sr, _) = ui.allocate_exact_size(vec2(260.0, 34.0), Sense::hover());
                            ui.painter().rect(sr, 8.0, t.input_bg, Stroke::new(1.0_f32, t.border_subtle));
                            ui.painter().text(pos2(sr.left() + 16.0, sr.center().y), Align2::CENTER_CENTER, icon::SEARCH, icon_font(13.0), t.interactive_normal);
                            let edit = Rect::from_min_max(pos2(sr.left() + 30.0, sr.top() + 1.0), pos2(sr.right() - 8.0, sr.bottom() - 1.0));
                            let resp = ui.put(
                                edit,
                                TextEdit::singleline(&mut m.search)
                                    .id(egui::Id::new(("gp_members_search", gid.0)))
                                    .frame(false)
                                    .desired_width(edit.width())
                                    .hint_text(RichText::new(crate::i18n::tr("Search by username or ID")).color(t.text_muted))
                                    .font(FontId::proportional(14.0))
                                    .margin(vec2(0.0, 8.0)),
                            );
                            if resp.has_focus() {
                                ui.painter().rect_stroke(sr, 8.0, Stroke::new(1.0_f32, BRAND));
                            }
                            if resp.changed() {
                                m.edited = Some(Instant::now());
                                ui.ctx().request_repaint_after(Duration::from_millis(360));
                            }
                            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                action = MembersAction::Refetch;
                            }
                        });
                    });
                    if let Some(e) = &m.error {
                        let text = if m.fallback {
                            crate::i18n::trf("Discord's member search didn't answer ({e}). Showing the members RustCord has seen here instead.", &[("e", e)])
                        } else {
                            crate::i18n::trf("Couldn't load more members: {e}", &[("e", e)])
                        };
                        let (r, _) = ui.allocate_exact_size(vec2(full, 30.0), Sense::hover());
                        let note = Rect::from_min_max(pos2(left + 16.0, r.top()), pos2(left + w - 16.0, r.bottom() - 4.0));
                        ui.painter().rect_filled(note, 6.0, t.danger.gamma_multiply(0.12));
                        ui.painter_at(note).text(pos2(note.left() + 10.0, note.center().y), Align2::LEFT_CENTER, text, FontId::proportional(12.5), t.text_normal);
                        ui.add_space(6.0);
                    }

                    // Column headings.
                    let inner_l = left + 16.0;
                    let inner_w = w - 32.0;
                    let fr = [0.0, 0.30, 0.44, 0.58, 0.74, 1.0];
                    let col = |i: usize| inner_l + inner_w * fr[i];
                    let (hr, _) = ui.allocate_exact_size(vec2(full, 36.0), Sense::hover());
                    for (i, label) in ["Name", "Member Since", "Joined Discord", "Join Method", "Roles"].iter().enumerate() {
                        ui.painter().text(pos2(col(i) + if i == 0 { 8.0 } else { 0.0 }, hr.center().y), Align2::LEFT_CENTER, crate::i18n::tr(label), strong(12.5), t.header_secondary);
                    }
                    ui.painter().hline(inner_l..=(inner_l + inner_w), hr.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));

                    // Rows of this page.
                    let start = m.page * m.per_page;
                    let page_rows: Vec<MemberRow> = m.rows.iter().skip(start).take(m.per_page).cloned().collect();
                    if page_rows.is_empty() {
                        let (r, _) = ui.allocate_exact_size(vec2(full, 120.0), Sense::hover());
                        if m.loading || m.retry_at.is_some() {
                            let text = crate::i18n::tr(if m.retry_at.is_some() { "Discord is still indexing this server's members…" } else { "Loading members…" });
                            ui.painter().text(r.center(), Align2::CENTER_CENTER, text, FontId::proportional(14.0), t.text_muted);
                        } else {
                            let text = crate::i18n::tr(if m.query.is_empty() { "No members to show." } else { "No members match that search." });
                            ui.painter().text(r.center() - vec2(0.0, 8.0), Align2::CENTER_CENTER, text, strong(15.0), t.header_primary);
                            ui.painter().text(r.center() + vec2(0.0, 14.0), Align2::CENTER_CENTER, crate::i18n::tr("Search by username, display name or user ID."), FontId::proportional(13.0), t.text_muted);
                        }
                    }
                    for row in &page_rows {
                        let (r, resp) = ui.allocate_exact_size(vec2(full, 56.0), Sense::click());
                        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                        let rr = Rect::from_x_y_ranges(inner_l..=(inner_l + inner_w), r.y_range());
                        if !ui.is_rect_visible(r) {
                            continue;
                        }
                        if resp.hovered() {
                            ui.painter().rect_filled(rr.shrink2(vec2(0.0, 2.0)), 6.0, t.bg_hover);
                        }
                        ui.painter().hline(rr.x_range(), rr.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));
                        let cy = r.center().y;
                        // Name: avatar, display name in the role colour, username.
                        let display = row.nick.clone().unwrap_or_else(|| row.user.display_name().to_string());
                        let av = Rect::from_center_size(pos2(col(0) + 24.0, cy), vec2(32.0, 32.0));
                        paint_avatar(ui, av, Some(row.user.avatar_or_default(64)), &display);
                        let color = roles.iter().filter(|r| r.color != 0 && row.roles.contains(&r.id)).max_by_key(|r| r.position).map(|r| rgb(r.color)).unwrap_or(t.header_primary);
                        let np = ui.painter_at(Rect::from_x_y_ranges((av.right() + 8.0)..=(col(1) - 10.0), r.y_range()));
                        let nr = np.text(pos2(av.right() + 10.0, cy - 8.0), Align2::LEFT_CENTER, &display, strong(14.0), color);
                        super::paint_bot_badge(&np, nr.right() + 4.0, cy - 8.0, &row.user, &t);
                        np.text(pos2(av.right() + 10.0, cy + 10.0), Align2::LEFT_CENTER, &row.user.username, FontId::proportional(12.0), t.text_muted);
                        // Member since / joined Discord (full date on hover).
                        let created = DateTime::from_timestamp_millis(row.user.id.timestamp_ms() as i64);
                        for (i, when) in [(1usize, row.joined), (2, created)] {
                            let cell = Rect::from_x_y_ranges(col(i)..=(col(i + 1) - 8.0), r.y_range());
                            match when {
                                Some(w) => {
                                    ui.painter_at(cell).text(pos2(cell.left(), cy), Align2::LEFT_CENTER, ago((now - w).num_seconds()), FontId::proportional(13.5), t.text_normal);
                                    let full_date = w.with_timezone(&Local).format("%-d %B %Y, %H:%M").to_string();
                                    ui.interact(cell, egui::Id::new(("gp_member_cell", row.user.id.0, i)), Sense::hover()).on_hover_text(full_date);
                                }
                                None => {
                                    ui.painter().text(pos2(cell.left(), cy), Align2::LEFT_CENTER, "—", FontId::proportional(13.5), t.text_muted);
                                }
                            }
                        }
                        // Join method chip.
                        if !m.fallback {
                            let (glyph, text) = join_method(row);
                            let cell = Rect::from_x_y_ranges(col(3)..=(col(4) - 8.0), r.y_range());
                            let cp = ui.painter_at(cell);
                            let g = cp.layout_no_wrap(text, FontId::proportional(13.0), t.text_normal);
                            let pad = if glyph.is_some() { 26.0 } else { 10.0 };
                            let chip = Rect::from_min_size(pos2(cell.left(), cy - 12.0), vec2(g.size().x + pad + 10.0, 24.0));
                            cp.rect(chip, 6.0, overlay(0.08), Stroke::new(1.0_f32, t.border_subtle));
                            if let Some(gl) = glyph {
                                cp.text(pos2(chip.left() + 14.0, cy), Align2::CENTER_CENTER, gl, icon_font(12.0), t.interactive_normal);
                            }
                            cp.galley(pos2(chip.left() + pad, cy - g.size().y / 2.0), g, t.text_normal);
                        } else {
                            ui.painter().text(pos2(col(3), cy), Align2::LEFT_CENTER, "—", FontId::proportional(13.5), t.text_muted);
                        }
                        // Roles: the highest one, then "+N".
                        let mut mine: Vec<&Role> = roles.iter().filter(|r| r.id != gid && row.roles.contains(&r.id)).collect();
                        mine.sort_by_key(|r| std::cmp::Reverse(r.position));
                        let cell = Rect::from_x_y_ranges(col(4)..=(col(5)), r.y_range());
                        let cp = ui.painter_at(cell);
                        let mut x = cell.left();
                        if let Some(top) = mine.first() {
                            let g = cp.layout_no_wrap(top.name.clone(), strong(12.0), t.header_primary);
                            let chip = Rect::from_min_size(pos2(x, cy - 12.0), vec2((g.size().x + 30.0).min(cell.width() - 40.0), 24.0));
                            cp.rect_filled(chip, 6.0, overlay(0.12));
                            cp.circle_filled(pos2(chip.left() + 12.0, cy), 5.0, if top.color != 0 { rgb(top.color) } else { t.interactive_muted });
                            cp.with_clip_rect(chip.shrink(2.0).intersect(cell)).galley(pos2(chip.left() + 22.0, cy - g.size().y / 2.0), g, t.header_primary);
                            x = chip.right() + 6.0;
                        } else {
                            cp.text(pos2(x, cy), Align2::LEFT_CENTER, crate::i18n::tr("No roles"), FontId::proportional(13.0), t.text_muted);
                        }
                        if mine.len() > 1 {
                            let more = format!("+{}", mine.len() - 1);
                            let g = cp.layout_no_wrap(more, strong(12.0), t.interactive_normal);
                            let chip = Rect::from_min_size(pos2(x, cy - 12.0), vec2(g.size().x + 14.0, 24.0));
                            cp.rect_filled(chip, 6.0, overlay(0.08));
                            cp.galley(pos2(chip.left() + 7.0, cy - g.size().y / 2.0), g, t.interactive_normal);
                            let names: Vec<String> = mine.iter().skip(1).map(|r| r.name.clone()).collect();
                            ui.interact(chip, egui::Id::new(("gp_member_roles", row.user.id.0)), Sense::hover()).on_hover_text(names.join("\n"));
                        }
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            action = MembersAction::Open(Box::new(row.user.clone()), pos2(col(1), r.top()));
                        }
                    }

                    // Footer: page size and pages.
                    let known = if m.exhausted { m.rows.len() } else { m.total.map(|t| t as usize).unwrap_or(m.rows.len()).max(m.rows.len()) };
                    let pages = known.div_ceil(m.per_page).max(1);
                    ui.allocate_ui_with_layout(vec2(full, 60.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add_space(32.0);
                        ui.label(RichText::new(crate::i18n::tr("Showing")).size(14.0).color(t.text_muted));
                        ui.add_space(6.0);
                        ui.scope(|ui| {
                            input_look(ui, &t);
                            let before = m.per_page;
                            crate::ui::select::Select::from_id_salt("gp_members_per_page").width(76.0).field_height(32.0).selected_text(m.per_page.to_string()).show_ui(ui, |ui| {
                                for n in [12usize, 25, 50, 100] {
                                    crate::ui::select::option_value(ui, &mut m.per_page, n, n.to_string());
                                }
                            });
                            if m.per_page != before {
                                m.page = 0;
                            }
                        });
                        ui.add_space(6.0);
                        let of = match m.total {
                            Some(n) => crate::i18n::trf("members of {n}", &[("n", &group_digits(n))]),
                            None => crate::i18n::tr("members").to_string(),
                        };
                        ui.label(RichText::new(of).size(14.0).color(t.text_muted));
                        if m.loading && !page_rows.is_empty() {
                            ui.add_space(8.0);
                            ui.spinner();
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_space(32.0);
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let mut go: Option<usize> = None;
                            let nav = |ui: &mut Ui, label: &str, glyph: &str, left_glyph: bool, enabled: bool| -> bool {
                                let label = crate::i18n::tr(label);
                                let g = ui.painter().layout_no_wrap(label.to_string(), strong(14.0), t.header_primary);
                                let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 30.0, 30.0), if enabled { Sense::click() } else { Sense::hover() });
                                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                let c = if !enabled { t.interactive_muted } else if resp.hovered() { t.header_primary } else { t.interactive_normal };
                                if enabled && resp.hovered() {
                                    ui.painter().rect_filled(r, 6.0, t.bg_hover);
                                }
                                let (gx, tx) = if left_glyph { (r.left() + 9.0, r.left() + 20.0) } else { (r.right() - 9.0, r.left() + 8.0) };
                                ui.painter().text(pos2(gx, r.center().y), Align2::CENTER_CENTER, glyph, icon_font(9.0), c);
                                ui.painter().text(pos2(tx, r.center().y), Align2::LEFT_CENTER, label, strong(14.0), c);
                                enabled && resp.clicked()
                            };
                            if nav(ui, "Next", icon::CHEVRON, false, m.page + 1 < pages) {
                                go = Some(m.page + 1);
                            }
                            // Page numbers (right to left): 1 2 3 4 5 … last.
                            let mut shown: Vec<Option<usize>> = Vec::new();
                            let lo = m.page.saturating_sub(2).min(pages.saturating_sub(5));
                            let hi = (lo + 5).min(pages);
                            if lo > 0 {
                                shown.push(Some(0));
                                if lo > 1 {
                                    shown.push(None);
                                }
                            }
                            shown.extend((lo..hi).map(Some));
                            if hi < pages {
                                if hi + 1 < pages {
                                    shown.push(None);
                                }
                                shown.push(Some(pages - 1));
                            }
                            for p in shown.iter().rev() {
                                match p {
                                    Some(p) => {
                                        let (r, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
                                        let cur = *p == m.page;
                                        if cur {
                                            ui.painter().circle_filled(r.center(), 13.0, BRAND);
                                        } else if resp.hovered() {
                                            ui.painter().circle_filled(r.center(), 13.0, t.bg_hover);
                                        }
                                        ui.painter().text(r.center(), Align2::CENTER_CENTER, (p + 1).to_string(), strong(13.5), if cur { Color32::WHITE } else { t.interactive_normal });
                                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                            go = Some(*p);
                                        }
                                    }
                                    None => {
                                        ui.label(RichText::new("…").size(14.0).color(t.text_muted));
                                    }
                                }
                            }
                            if nav(ui, "Previous", G_LEFT, true, m.page > 0) {
                                go = Some(m.page - 1);
                            }
                            if let Some(p) = go {
                                m.page = p;
                                if (p + 1) * m.per_page > m.rows.len() && !m.exhausted && !m.loading {
                                    action = MembersAction::More;
                                }
                            }
                        });
                    });
                    // The card behind it all.
                    let card = Rect::from_min_max(pos2(left, card_top), pos2(left + w, ui.cursor().top()));
                    ui.painter().set(bg, egui::Shape::rect_filled(card, 10.0, t.bg_secondary));
                    ui.painter().rect_stroke(card, 10.0, Stroke::new(1.0_f32, t.border_subtle));
                    ui.add_space(40.0);
                });
            });
        }
        // Search as you type (debounced), and retries while Discord indexes.
        if let Some(m) = self.guild_pages.members.as_mut() {
            if let Some(at) = m.edited {
                let left = Duration::from_millis(350).saturating_sub(at.elapsed());
                if left.is_zero() {
                    if m.search.trim() != m.query {
                        action = MembersAction::Refetch;
                    } else {
                        m.edited = None;
                    }
                } else {
                    ui.ctx().request_repaint_after(left);
                }
            }
            if let Some(at) = m.retry_at {
                match at.checked_duration_since(Instant::now()) {
                    Some(left) if !left.is_zero() => ui.ctx().request_repaint_after(left),
                    _ => action = MembersAction::Refetch,
                }
            }
        }
        match action {
            MembersAction::None => {}
            MembersAction::Refetch => self.members_fetch(false),
            MembersAction::More => self.members_fetch(true),
            MembersAction::Open(u, at) => self.open_profile(*u, Some(gid), at),
        }
    }

    // ---- Server Shop --------------------------------------------------------

    fn shop_page_ui(&mut self, ui: &mut Ui, gid: Id) {
        let t = self.theme.clone();
        let Some(gs) = self.store.guilds.get(&gid) else { return };
        let name = gs.guild.name.clone();
        let manage = self.store.has_perm(gid, permissions::MANAGE_GUILD);
        let me = self.store.me.as_ref().map(|u| u.display_name().to_string()).unwrap_or_default();
        let tag = format!("gp:shop:{gid}");
        let products: Option<Vec<Product>> = match self.api_result(&tag) {
            None if self.api_busy(&tag) => None,
            Some(Ok(v)) => Some(parse_products(v)),
            // Not set up (or not available to you): the intro.
            _ => Some(Vec::new()),
        };
        let empty = products.as_ref().is_some_and(|p| p.is_empty());
        let mut open_web = false;
        page_header(ui, &t, "gp_shop_header", "Server Shop", Some(icon::SHOP), |ui| {
            if manage && empty {
                ui.add_space(8.0);
                Frame::none()
                    .rounding(6.0)
                    .stroke(Stroke::new(1.0_f32, t.border_subtle))
                    .inner_margin(Margin::symmetric(10.0, 4.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(RichText::new("\u{ED1A}").font(icon_font(12.0)).color(t.text_muted));
                            ui.label(RichText::new(crate::i18n::tr("Your members can't see this page until a product is published.")).size(12.5).color(t.text_muted));
                        });
                    });
            }
        });
        CentralPanel::default().frame(Frame::none().fill(t.page(t.bg_primary))).show_inside(ui, |ui| {
            ScrollArea::vertical().id_salt("gp_shop_scroll").auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let full = ui.available_width();
                let w = (full - 48.0).min(920.0);
                let left = ui.max_rect().left() + (full - w) / 2.0;
                ui.add_space(24.0);

                // Banner: "Server Shop" with sparkles.
                let (row, _) = ui.allocate_exact_size(vec2(full, 150.0), Sense::hover());
                let hero = Rect::from_min_size(pos2(left, row.top()), vec2(w, 150.0));
                let p = ui.painter();
                gradient_rrect(p, hero, 14.0, Color32::from_rgb(0x58, 0x65, 0xf2), Color32::from_rgb(0xb3, 0x6c, 0xf0));
                for (dx, dy, r) in [(0.1, 0.3, 6.0), (0.18, 0.72, 4.0), (0.82, 0.25, 7.0), (0.9, 0.68, 4.0), (0.72, 0.8, 3.0), (0.28, 0.2, 3.0)] {
                    paint_sparkle(p, pos2(hero.left() + hero.width() * dx, hero.top() + hero.height() * dy), r, Color32::WHITE.gamma_multiply(0.8));
                }
                p.text(hero.center() - vec2(0.0, 20.0), Align2::CENTER_CENTER, icon::SHOP, icon_font(34.0), Color32::WHITE);
                p.text(hero.center() + vec2(0.0, 22.0), Align2::CENTER_CENTER, crate::i18n::tr("Server Shop"), strong(28.0), Color32::WHITE);
                ui.add_space(16.0);

                // Welcome card.
                let intro_h = 92.0;
                let (row, _) = ui.allocate_exact_size(vec2(full, intro_h), Sense::hover());
                let card = Rect::from_min_size(pos2(left, row.top()), vec2(w, intro_h));
                let p = ui.painter();
                p.rect_filled(card, 12.0, t.bg_secondary);
                p.rect_stroke(card, 12.0, Stroke::new(1.0_f32, t.border_subtle));
                let bubble = pos2(card.left() + 46.0, card.center().y);
                p.circle_filled(bubble, 26.0, Color32::from_rgb(0x8a, 0x6c, 0xf6));
                p.text(bubble, Align2::CENTER_CENTER, icon::SHOP, icon_font(22.0), Color32::WHITE);
                let tp = ui.painter_at(card.shrink(8.0));
                let (title, line1, line2) = match (&products, manage) {
                    (Some(list), _) if !list.is_empty() => (
                        crate::i18n::trf("{name}'s Shop", &[("name", &name)]),
                        crate::i18n::tr("Roles and downloads from this server.").to_string(),
                        crate::i18n::tr("Buying happens on discord.com, where your payment details are.").to_string(),
                    ),
                    (_, true) => (
                        crate::i18n::tr("Shop access unlocked!").to_string(),
                        crate::i18n::trf("Hey {me}! This is where your server can offer members roles and downloads.", &[("me", &me)]),
                        crate::i18n::tr("Members won't see it until you publish your first product.").to_string(),
                    ),
                    _ => (
                        crate::i18n::tr("Nothing for sale yet").to_string(),
                        crate::i18n::trf("{name} hasn't published anything in its shop.", &[("name", &name)]),
                        crate::i18n::tr("Check back later!").to_string(),
                    ),
                };
                tp.text(pos2(card.left() + 88.0, card.top() + 26.0), Align2::LEFT_CENTER, title, strong(20.0), t.header_primary);
                tp.text(pos2(card.left() + 88.0, card.top() + 52.0), Align2::LEFT_CENTER, line1, FontId::proportional(14.0), t.text_normal);
                tp.text(pos2(card.left() + 88.0, card.top() + 72.0), Align2::LEFT_CENTER, line2, FontId::proportional(13.0), t.text_muted);
                ui.add_space(20.0);

                match &products {
                    None => {
                        ui.add_space(30.0);
                        ui.vertical_centered(|ui| {
                            ui.spinner();
                        });
                    }
                    Some(list) if !list.is_empty() => {
                        let gap = 14.0;
                        let cols = ((w + gap) / (260.0 + gap)).floor().max(1.0) as usize;
                        let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
                        for chunk in list.chunks(cols) {
                            let (row, _) = ui.allocate_exact_size(vec2(full, 250.0), Sense::hover());
                            for (j, prod) in chunk.iter().enumerate() {
                                let r = Rect::from_min_size(pos2(left + j as f32 * (cw + gap), row.top()), vec2(cw, 250.0));
                                let resp = ui.interact(r, egui::Id::new(("gp_product", row.top() as i64, j)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                                let p = ui.painter();
                                p.rect_filled(r, 12.0, if resp.hovered() { t.bg_secondary_alt } else { t.bg_secondary });
                                p.rect_stroke(r, 12.0, Stroke::new(1.0_f32, t.border_subtle));
                                let art = Rect::from_min_size(r.min + vec2(10.0, 10.0), vec2(cw - 20.0, 120.0));
                                gradient_rrect(p, art, 8.0, Color32::from_rgb(0x4e, 0x5d, 0xe8), Color32::from_rgb(0xa8, 0x5c, 0xe6));
                                p.text(art.center(), Align2::CENTER_CENTER, if prod.role { G_CONTACT } else { G_DOWNLOAD }, icon_font(34.0), Color32::WHITE);
                                let kind = if prod.role { "ROLE" } else { "DOWNLOAD" };
                                let g = p.layout_no_wrap(crate::i18n::tr(kind).to_string(), strong(10.5), Color32::WHITE);
                                let chip = Rect::from_min_size(art.min + vec2(8.0, 8.0), g.size() + vec2(12.0, 6.0));
                                p.rect_filled(chip, 4.0, Color32::from_black_alpha(110));
                                p.galley(chip.min + vec2(6.0, 3.0), g, Color32::WHITE);
                                let tp = ui.painter_at(r.shrink(12.0));
                                tp.text(pos2(r.left() + 14.0, art.bottom() + 20.0), Align2::LEFT_CENTER, &prod.name, strong(16.0), t.header_primary);
                                let desc = tp.layout(prod.description.chars().take(140).collect(), FontId::proportional(13.0), t.text_muted, cw - 28.0);
                                tp.galley(pos2(r.left() + 14.0, art.bottom() + 34.0), desc, t.text_muted);
                                if let Some(price) = &prod.price {
                                    tp.text(pos2(r.left() + 14.0, r.bottom() - 22.0), Align2::LEFT_CENTER, price, strong(15.0), t.header_primary);
                                }
                                let b = Rect::from_min_size(pos2(r.right() - 84.0, r.bottom() - 36.0), vec2(72.0, 28.0));
                                p.rect_filled(b, 6.0, if resp.hovered() { BRAND.lerp_to_gamma(Color32::BLACK, 0.12) } else { BRAND });
                                p.text(b.center(), Align2::CENTER_CENTER, crate::i18n::tr("View"), strong(13.0), Color32::WHITE);
                                if resp.on_hover_text(crate::i18n::tr("Opens the shop on discord.com")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    open_web = true;
                                }
                            }
                            ui.add_space(gap);
                        }
                    }
                    Some(_) if manage => {
                        // What a shop can hold, and where to set it up.
                        let gap = 14.0;
                        let cols = if w >= 640.0 { 2 } else { 1 };
                        let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
                        let cards: [(&str, &str, &str, &str); 2] = [
                            (G_DOWNLOAD, "Sell a download or a role", "Wallpapers, presets, guides, or a role that unlocks", "members-only channels. You set the price."),
                            (G_OPEN, "What will your first product be?", "Products are created and priced in Discord's", "Server Shop settings on discord.com."),
                        ];
                        for chunk in cards.chunks(cols) {
                            let (row, _) = ui.allocate_exact_size(vec2(full, 210.0), Sense::hover());
                            for (j, (glyph, title, l1, l2)) in chunk.iter().enumerate() {
                                let r = Rect::from_min_size(pos2(left + j as f32 * (cw + gap), row.top()), vec2(cw, 210.0));
                                let p = ui.painter();
                                p.rect_filled(r, 12.0, t.bg_secondary);
                                p.rect_stroke(r, 12.0, Stroke::new(1.0_f32, t.border_subtle));
                                let art = Rect::from_min_size(r.min, vec2(cw, 110.0));
                                let mut art_round = Rounding::same(12.0);
                                art_round.sw = 0.0;
                                art_round.se = 0.0;
                                p.rect_filled(art, art_round, if j == 0 { Color32::from_rgb(0x6a, 0x5c, 0xf0) } else { Color32::from_rgb(0x3b, 0x3f, 0x8c) });
                                for (dx, dy, rr) in [(0.15, 0.3, 14.0), (0.8, 0.25, 10.0), (0.88, 0.75, 16.0), (0.25, 0.8, 9.0)] {
                                    p.circle_filled(pos2(art.left() + art.width() * dx, art.top() + art.height() * dy), rr, Color32::WHITE.gamma_multiply(0.08));
                                }
                                p.text(art.center(), Align2::CENTER_CENTER, *glyph, icon_font(38.0), Color32::WHITE);
                                let tp = ui.painter_at(r.shrink(8.0));
                                tp.text(pos2(r.left() + 16.0, art.bottom() + 24.0), Align2::LEFT_CENTER, crate::i18n::tr(title), strong(16.0), t.header_primary);
                                tp.text(pos2(r.left() + 16.0, art.bottom() + 50.0), Align2::LEFT_CENTER, crate::i18n::tr(l1), FontId::proportional(13.0), t.text_muted);
                                tp.text(pos2(r.left() + 16.0, art.bottom() + 68.0), Align2::LEFT_CENTER, crate::i18n::tr(l2), FontId::proportional(13.0), t.text_muted);
                            }
                            ui.add_space(gap);
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.add_space(left - ui.max_rect().left());
                            if button(ui, "Set Up on discord.com", BRAND, Color32::WHITE, vec2(200.0, 38.0), true).clicked() {
                                open_web = true;
                            }
                        });
                    }
                    Some(_) => {}
                }
                ui.add_space(40.0);
            });
        });
        if open_web {
            self.ctx.open_url(egui::OpenUrl::new_tab(format!("https://discord.com/channels/{gid}/shop")));
        }
    }

    // ---- Events -------------------------------------------------------------

    pub fn events_popup_ui(&mut self, ctx: &egui::Context) {
        let Some(mut pop) = self.guild_pages.events.take() else { return };
        let t = self.theme.clone();
        let gid = pop.guild;
        if let Some(result) = self.api_take("gp:event-create") {
            match result {
                Ok(_) => {
                    pop.create = None;
                    self.toast(crate::i18n::tr("Event created."), false);
                    let tag = events_tag(gid);
                    self.api(&tag, Method::GET, format!("/guilds/{gid}/scheduled-events?with_user_count=true"), None);
                }
                Err(e) => {
                    if let Some(d) = pop.create.as_mut() {
                        d.error = Some(e);
                    }
                }
            }
        }
        let creating = self.api_busy("gp:event-create");
        let can_create = self.store.has_perm(gid, MANAGE_EVENTS | CREATE_EVENTS);
        let can_roles = self.store.has_perm(gid, permissions::MANAGE_ROLES);
        let events: Option<Result<Vec<EventCard>, String>> = match self.api_result(&events_tag(gid)) {
            None => None,
            Some(Ok(v)) => Some(Ok(parse_events(v, &self.store))),
            Some(Err(e)) => Some(Err(e.clone())),
        };
        let chans = if pop.create.is_some() { self.event_channels(gid) } else { Vec::new() };
        let default_draft = if can_create && pop.create.is_none() { Some(self.new_event_draft(gid)) } else { None };
        let mut close = ctx.input(|i| i.key_pressed(Key::Escape));
        let mut submit: Option<Value> = None;
        let mut open_settings = false;
        let width = if pop.create.is_some() { 500.0 } else { 600.0 };
        let dim = modal_frame(ctx, &t, "events_popup", width, |ui| match pop.create.as_mut() {
            None => {
                // Header: Events | Create Event, close.
                let (bar, _) = ui.allocate_exact_size(vec2(width, 60.0), Sense::hover());
                ui.painter().text(pos2(bar.left() + 28.0, bar.center().y), Align2::CENTER_CENTER, G_CALENDAR, icon_font(18.0), t.header_primary);
                let title = ui.painter().text(pos2(bar.left() + 44.0, bar.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Events"), strong(16.0), t.header_primary);
                if can_create {
                    let x = title.right() + 14.0;
                    ui.painter().vline(x, (bar.center().y - 10.0)..=(bar.center().y + 10.0), Stroke::new(1.0_f32, t.border_subtle));
                    let b = Rect::from_min_size(pos2(x + 14.0, bar.center().y - 15.0), vec2(112.0, 30.0));
                    let br = ui.interact(b, egui::Id::new("events_create_btn"), Sense::click());
                    ui.painter().rect_filled(b, 8.0, if br.hovered() { BRAND.lerp_to_gamma(Color32::BLACK, 0.12) } else { BRAND });
                    ui.painter().text(b.center(), Align2::CENTER_CENTER, crate::i18n::tr("Create Event"), strong(13.5), Color32::WHITE);
                    if br.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        pop.create = default_draft;
                    }
                }
                close |= close_button(ui, &t, pos2(bar.right() - 26.0, bar.center().y), "events_popup");
                ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0_f32, t.border_subtle));
                ScrollArea::vertical().id_salt("events_list").max_height(480.0).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    match &events {
                        None => {
                            let (r, _) = ui.allocate_exact_size(vec2(width, 220.0), Sense::hover());
                            ui.put(Rect::from_center_size(r.center(), vec2(24.0, 24.0)), egui::Spinner::new());
                        }
                        Some(Err(e)) => {
                            let (r, _) = ui.allocate_exact_size(vec2(width, 160.0), Sense::hover());
                            ui.painter().text(r.center() - vec2(0.0, 10.0), Align2::CENTER_CENTER, crate::i18n::tr("Couldn't load the events."), strong(16.0), t.header_primary);
                            ui.painter_at(r.shrink(16.0)).text(r.center() + vec2(0.0, 14.0), Align2::CENTER_CENTER, e, FontId::proportional(13.0), t.text_muted);
                        }
                        Some(Ok(list)) if list.is_empty() => {
                            let (r, _) = ui.allocate_exact_size(vec2(width, 230.0), Sense::hover());
                            let c = r.center();
                            ui.painter().text(c - vec2(0.0, 26.0), Align2::CENTER_CENTER, crate::i18n::tr("There are no upcoming events."), strong(20.0), t.header_primary);
                            ui.painter().text(c + vec2(0.0, 6.0), Align2::CENTER_CENTER, crate::i18n::tr("Schedule an event for any planned activity in your server."), FontId::proportional(14.0), t.text_normal);
                            if can_roles {
                                let pre = crate::i18n::tr("You can give other people permission to create events in ");
                                let font = FontId::proportional(14.0);
                                let g1 = ui.painter().layout_no_wrap(pre.to_string(), font.clone(), t.text_normal);
                                let g2 = ui.painter().layout_no_wrap(crate::i18n::tr("Server Settings > Roles").to_string(), font, t.text_link);
                                let total = g1.size().x + g2.size().x;
                                let y = c.y + 28.0;
                                let x0 = c.x - total / 2.0;
                                let link = Rect::from_min_size(pos2(x0 + g1.size().x, y - g2.size().y / 2.0), g2.size());
                                ui.painter().galley(pos2(x0, y - g1.size().y / 2.0), g1, t.text_normal);
                                let lr = ui.interact(link, egui::Id::new("events_roles_link"), Sense::click());
                                if lr.hovered() {
                                    ui.painter().hline(link.x_range(), link.bottom(), Stroke::new(1.0_f32, t.text_link));
                                }
                                ui.painter().galley(link.min, g2, t.text_link);
                                if lr.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    open_settings = true;
                                }
                            }
                        }
                        Some(Ok(list)) => {
                            ui.add_space(16.0);
                            for e in list {
                                ui.horizontal(|ui| {
                                    ui.add_space(16.0);
                                    event_card(ui, &t, e, width - 32.0);
                                });
                                ui.add_space(12.0);
                            }
                            ui.add_space(4.0);
                        }
                    }
                });
            }
            Some(d) => {
                // Steps: Location, Event Info, Review.
                let (bar, _) = ui.allocate_exact_size(vec2(width, 52.0), Sense::hover());
                let seg_w = (width - 32.0 - 16.0) / 3.0;
                for (i, label) in ["Location", "Event Info", "Review"].into_iter().enumerate() {
                    let x = bar.left() + 16.0 + i as f32 * (seg_w + 8.0);
                    let s = Rect::from_min_size(pos2(x, bar.top() + 16.0), vec2(seg_w, 4.0));
                    ui.painter().rect_filled(s, 2.0, if i as u8 <= d.step { BRAND } else { overlay(0.2) });
                    let c = if i as u8 == d.step { t.header_primary } else { t.text_muted };
                    ui.painter().text(pos2(x, bar.top() + 34.0), Align2::LEFT_CENTER, crate::i18n::tr(label), FontId::proportional(12.5), c);
                }
                Frame::none().inner_margin(Margin { left: 16.0, right: 16.0, top: 8.0, bottom: 16.0 }).show(ui, |ui| {
                    ui.set_width(width - 32.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let heading = |ui: &mut Ui, title: &str, sub: &str| {
                        ui.label(RichText::new(crate::i18n::tr(title)).font(strong(20.0)).color(t.header_primary));
                        ui.add_space(4.0);
                        ui.label(RichText::new(crate::i18n::tr(sub)).size(14.0).color(t.text_muted));
                        ui.add_space(18.0);
                    };
                    match d.step {
                        0 => {
                            heading(ui, "Where is your event?", "So no one gets lost on where to go.");
                            let has = |k: u8| chans.iter().any(|c| c.1 == k);
                            for (k, glyph, title, desc) in [
                                (1u8, icon::MIC, "Stage Channel", "For bigger audiences: speakers on stage, everyone else listens."),
                                (2, icon::SPEAK, "Voice Channel", "Hang out with voice, video, screen share and Go Live."),
                                (3, G_PIN, "Somewhere Else", "A text channel, an external link or an in-person place."),
                            ] {
                                let channel_kind_for = if k == 1 { channel_kind::GUILD_STAGE_VOICE } else { channel_kind::GUILD_VOICE };
                                let enabled = k == 3 || has(channel_kind_for);
                                let (row, resp) = ui.allocate_exact_size(vec2(width - 32.0, 54.0), if enabled { Sense::click() } else { Sense::hover() });
                                let sel = d.kind == k;
                                if enabled && (resp.hovered() || sel) {
                                    ui.painter().rect_filled(row, 8.0, if sel { overlay(0.12) } else { overlay(0.06) });
                                }
                                let c = pos2(row.left() + 18.0, row.top() + 18.0);
                                let ring = if !enabled { t.interactive_muted } else if sel { BRAND } else { t.interactive_normal };
                                ui.painter().circle_stroke(c, 9.0, Stroke::new(2.0_f32, ring));
                                if sel {
                                    ui.painter().circle_filled(c, 9.0, BRAND);
                                    ui.painter().circle_filled(c, 3.5, Color32::WHITE);
                                }
                                let fg = if enabled { t.header_primary } else { t.interactive_muted };
                                ui.painter().text(pos2(row.left() + 46.0, c.y), Align2::CENTER_CENTER, glyph, icon_font(15.0), fg);
                                ui.painter().text(pos2(row.left() + 60.0, c.y), Align2::LEFT_CENTER, crate::i18n::tr(title), strong(15.0), fg);
                                let desc = crate::i18n::tr(if enabled { desc } else { "There are no available channels." });
                                ui.painter_at(row).text(pos2(row.left() + 38.0, c.y + 21.0), Align2::LEFT_CENTER, desc, FontId::proportional(13.0), t.text_muted);
                                if enabled && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && d.kind != k {
                                    d.kind = k;
                                    d.channel = chans.iter().find(|c| c.1 == channel_kind_for).map(|c| c.0).filter(|_| k != 3);
                                }
                                ui.add_space(4.0);
                            }
                            ui.add_space(14.0);
                            if d.kind == 3 {
                                field_label(ui, &t, "Enter a location", true);
                                form_input(ui, &t, &mut d.location, "Add a location, link or something.", 100, egui::Id::new("event_location"), false);
                            } else {
                                field_label(ui, &t, "Select a channel", true);
                                let want = if d.kind == 1 { channel_kind::GUILD_STAGE_VOICE } else { channel_kind::GUILD_VOICE };
                                let current = d.channel.and_then(|id| chans.iter().find(|c| c.0 == id)).map(|c| c.2.clone()).unwrap_or_else(|| crate::i18n::tr("Pick a channel").into());
                                ui.scope(|ui| {
                                    input_look(ui, &t);
                                    crate::ui::select::Select::from_id_salt("event_channel").width(width - 56.0).height(260.0).selected_text(RichText::new(current).size(14.5)).show_ui(ui, |ui| {
                                        for (id, _, name) in chans.iter().filter(|c| c.1 == want) {
                                            crate::ui::select::option_value(ui, &mut d.channel, Some(*id), name.as_str());
                                        }
                                    });
                                });
                            }
                        }
                        1 => {
                            heading(ui, "What's your event about?", "Fill in the details of your event.");
                            field_label(ui, &t, "Event Topic", true);
                            form_input(ui, &t, &mut d.name, "What's your event?", 100, egui::Id::new("event_name"), false);
                            ui.add_space(16.0);
                            let date_time = |ui: &mut Ui, label_d: &str, label_t: &str, date: &mut NaiveDate, mins: &mut u32, salt: &str| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 12.0;
                                    let half = (ui.available_width() - 12.0) / 2.0;
                                    ui.vertical(|ui| {
                                        ui.set_width(half);
                                        field_label(ui, &t, label_d, true);
                                        ui.scope(|ui| {
                                            input_look(ui, &t);
                                            ui.add_sized(
                                                vec2(half, 38.0),
                                                egui_extras::DatePickerButton::new(date).id_salt(&format!("{salt}_date")).calendar_week(false).show_icon(false).format("%-d %b %Y"),
                                            );
                                        });
                                    });
                                    ui.vertical(|ui| {
                                        ui.set_width(half);
                                        field_label(ui, &t, label_t, true);
                                        ui.scope(|ui| {
                                            input_look(ui, &t);
                                            crate::ui::select::Select::from_id_salt(format!("{salt}_time")).width(half - 24.0).height(260.0).selected_text(RichText::new(clock(*mins)).size(14.5)).show_ui(ui, |ui| {
                                                for m in (0..1440).step_by(15) {
                                                    crate::ui::select::option_value(ui, mins, m, clock(m));
                                                }
                                            });
                                        });
                                    });
                                });
                            };
                            date_time(ui, "Start Date", "Start Time", &mut d.start_date, &mut d.start_min, "event_start");
                            if d.kind == 3 {
                                ui.add_space(14.0);
                                date_time(ui, "End Date", "End Time", &mut d.end_date, &mut d.end_min, "event_end");
                            }
                            ui.add_space(16.0);
                            field_label(ui, &t, "Description", false);
                            form_input(ui, &t, &mut d.description, "Tell people a little more about your event. Markdown, new lines and links work.", 1000, egui::Id::new("event_desc"), true);
                        }
                        _ => {
                            heading(ui, "Here's a preview of your event.", "Check it over, then create it.");
                            let place = if d.kind == 3 {
                                (G_PIN, d.location.trim().to_string())
                            } else {
                                let name = d.channel.and_then(|id| chans.iter().find(|c| c.0 == id)).map(|c| c.2.clone()).unwrap_or_default();
                                (if d.kind == 1 { icon::MIC } else { icon::SPEAK }, name)
                            };
                            let card = EventCard {
                                name: d.name.trim().to_string(),
                                description: d.description.trim().to_string(),
                                when: d.start().map(|s| event_when(s.with_timezone(&Utc))).unwrap_or_default(),
                                live: false,
                                place_glyph: place.0,
                                place: place.1,
                                interested: Some(1),
                                image: None,
                            };
                            event_card(ui, &t, &card, width - 32.0);
                            if let Some(e) = &d.error {
                                ui.add_space(12.0);
                                ui.add(egui::Label::new(RichText::new(e).size(13.0).color(t.danger)).wrap());
                            }
                        }
                    }
                    ui.add_space(20.0);
                    let problem = d.problem(d.step);
                    if let Some(p) = problem.filter(|_| d.step > 0) {
                        ui.label(RichText::new(crate::i18n::tr(p)).size(12.5).color(t.text_muted));
                        ui.add_space(8.0);
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if d.step > 0 && button(ui, "Back", overlay(0.12), t.header_primary, vec2(80.0, 38.0), !creating).clicked() {
                            d.step -= 1;
                            d.error = None;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let last = d.step == 2;
                            let label = if last && creating { "Creating…" } else if last { "Create Event" } else { "Next" };
                            if button(ui, label, BRAND, Color32::WHITE, vec2(if last { 130.0 } else { 96.0 }, 38.0), problem.is_none() && !creating).clicked() {
                                if last {
                                    d.error = None;
                                    submit = d.body();
                                } else {
                                    d.step += 1;
                                }
                            }
                            if button(ui, "Cancel", overlay(0.12), t.header_primary, vec2(90.0, 38.0), true).clicked() {
                                close = true;
                            }
                        });
                    });
                });
            }
        });
        if dim && pop.create.is_none() && ctx.cumulative_pass_nr() > pop.opened_frame + 1 {
            close = true;
        }
        if let Some(body) = submit {
            self.api("gp:event-create", Method::POST, format!("/guilds/{gid}/scheduled-events"), Some(body));
        }
        if open_settings {
            self.open_server_settings(gid);
            close = true;
        }
        if !close {
            self.guild_pages.events = Some(pop);
        }
    }
}

/// 1024 → "1,024".
fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
