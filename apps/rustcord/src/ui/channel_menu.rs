//! The right-click menu of a server channel or category, and the channel
//! mute and notification actions it shares with the voice call's bell menu
//! (folding is in `user_guild_settings`). Items, order and strings
//! follow Discord's web app (channels read 2026-12-03, categories 2026-12-05
//! from its "channel-context" menu); Discord's Add to Favorites, Pin Channel
//! to Top, a channel's Move to…, Duplicate Channel and Hide Names aren't
//! here yet.

use super::guild_menu::{draw_menu, item, level_label, mute_until_label, sub_path_id, Row, MUTE_TIMES};
use crate::app::RustCord;
use crate::store::GuildNotify;
use crate::style::icon;
use discord::model::{channel_kind, permissions, Channel, Id};
use eframe::egui::{self, Key, Pos2, Rect};
use serde_json::json;

/// Something a channel menu row does.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ChannelAct {
    MarkRead,
    Invite,
    CopyLink,
    OpenChat,
    /// Mute for this many seconds (-1: until unmuted).
    Mute(i64),
    Unmute,
    /// 0 all, 1 @mentions, 2 nothing, 3 the category's (or server's) setting.
    Notify(u8),
    Edit,
    /// Create a channel of this kind beside it (0 text, 2 voice).
    Create(u8),
    Delete,
    CopyId,
    /// Category: fold it in the channel list, or unfold it.
    Collapse,
    /// Category: fold every category of the server.
    CollapseAll,
    /// Category: move it above every other category.
    MoveFirst,
    /// Category: move it below every other category.
    MoveLast,
    /// Category, while the server's "Show All Channels" is off: add it to
    /// (true) or remove it from your channel list.
    ChannelList(bool),
}

impl RustCord {
    /// Right-click on a channel in the server's channel list.
    pub fn open_channel_menu(&mut self, channel: Id, at: Pos2) {
        self.server_menu = None;
        self.guild_menu = None;
        self.dm_menu = None;
        self.channel_menu = Some((channel, at, self.ctx.cumulative_pass_nr()));
        self.ctx.data_mut(|d| d.remove::<Vec<usize>>(sub_path_id()));
    }

    /// Discord's channel context menu (called every frame).
    pub fn channel_menu_ui(&mut self, ctx: &egui::Context) {
        let Some((ch, at, opened)) = self.channel_menu else { return };
        let Some(rows) = self.channel_menu_rows(ch) else {
            self.channel_menu = None;
            return;
        };
        let t = self.theme.clone();
        let mut picked = None;
        let mut rects = Vec::new();
        draw_menu(ctx, &t, egui::Id::new("channel_menu"), at, &rows, 0, &mut picked, &mut rects);
        let now = ctx.cumulative_pass_nr();
        let outside = now > opened + 1
            && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rects.iter().any(|r: &Rect| r.contains(p))));
        if picked.is_some() || outside || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.channel_menu = None;
        }
        if let Some(act) = picked {
            self.channel_act(ch, act);
        }
    }

    /// The menu's rows for `ch`, from your permissions there and your
    /// notification settings. None once the channel is gone.
    fn channel_menu_rows(&self, ch: Id) -> Option<Vec<Row<ChannelAct>>> {
        let c = self.store.channels.get(&ch)?;
        let guild = c.guild_id?;
        if c.kind == channel_kind::GUILD_CATEGORY {
            return Some(self.category_menu_rows(c, guild));
        }
        let voice = channel_kind::is_voice(c.kind);
        let perms = self.store.channel_perms(c).unwrap_or(0);
        let has = |p: u64| perms & p != 0;
        let unread = self.store.is_unread(ch) || self.store.mentions(ch) > 0;
        let mut rows = Vec::new();

        rows.push(Row::Item { glyph: None, label: crate::i18n::tr("Mark As Read").into(), sub: None, act: ChannelAct::MarkRead, danger: false, enabled: unread });
        rows.push(Row::Sep);
        if has(permissions::CREATE_INSTANT_INVITE) {
            rows.push(item(None, if voice { "Invite to Voice" } else { "Invite to Channel" }, ChannelAct::Invite));
        }
        rows.push(item(None, "Copy Link", ChannelAct::CopyLink));
        rows.push(Row::Sep);
        if voice {
            rows.push(item(None, crate::i18n::tr("Open Chat"), ChannelAct::OpenChat));
            rows.push(Row::Sep);
        }
        rows.push(self.mute_row(ch, "Mute Channel", "Unmute Channel"));
        // Voice channels have no Notification Settings in Discord's menu.
        if !voice {
            rows.push(self.notify_row(ch, "Use Category Default"));
        }
        if has(permissions::MANAGE_CHANNELS) {
            rows.push(Row::Sep);
            rows.push(item(None, "Edit Channel", ChannelAct::Edit));
            let kind = if voice { 2 } else { 0 };
            rows.push(item(None, crate::i18n::tr(if voice { "Create Voice Channel" } else { "Create Text Channel" }), ChannelAct::Create(kind)));
            rows.push(Row::Item { glyph: None, label: "Delete Channel".into(), sub: None, act: ChannelAct::Delete, danger: true, enabled: true });
        }
        rows.push(Row::Sep);
        rows.push(item(Some(icon::ID), "Copy Channel ID", ChannelAct::CopyId));
        Some(rows)
    }

    /// A category's menu, in Discord's groups: Mark As Read | Add to /
    /// Remove from Channel List, Collapse Category, Collapse All Categories
    /// | Mute, Notification Settings | Move to… | Edit, Delete | Copy ID.
    /// An empty group leaves no separator.
    fn category_menu_rows(&self, cat: &Channel, guild: Id) -> Vec<Row<ChannelAct>> {
        let perms = self.store.channel_perms(cat).unwrap_or(0);
        let has = |p: u64| perms & p != 0;
        let categories = self.guild_categories(guild);
        let picking = self.picking_channels(guild);
        let unread = self.category_channels(cat.id).iter().any(|&c| self.store.is_unread(c) || self.store.mentions(c) > 0);

        let read = vec![Row::Item { glyph: None, label: crate::i18n::tr("Mark As Read").into(), sub: None, act: ChannelAct::MarkRead, danger: false, enabled: unread }];

        let mut list = Vec::new();
        if picking {
            let listed = self.store.channel_flags.get(&cat.id).is_some_and(|f| f & GuildNotify::CHANNEL_OPT_IN != 0);
            list.push(item(None, crate::i18n::tr(if listed { "Remove from Channel List" } else { "Add to Channel List" }), ChannelAct::ChannelList(!listed)));
        }
        list.push(Row::Check { glyph: None, label: crate::i18n::tr("Collapse Category").into(), on: self.collapsed.contains(&cat.id), act: ChannelAct::Collapse });
        // Gone once every category is folded.
        if !categories.iter().all(|c| self.collapsed.contains(c)) {
            list.push(item(None, crate::i18n::tr("Collapse All Categories"), ChannelAct::CollapseAll));
        }

        let notify = vec![self.mute_row(cat.id, "Mute Category", "Unmute Category"), self.notify_row(cat.id, "Use Server Default")];

        // Like Discord: with Manage Channels, more than one category, and
        // not while you pick your own channels.
        let mut move_to = Vec::new();
        if has(permissions::MANAGE_CHANNELS) && !picking && categories.len() > 1 {
            let place = |label: &str, act, at: Option<&Id>| Row::Item { glyph: None, label: crate::i18n::tr(label).into(), sub: None, act, danger: false, enabled: at != Some(&cat.id) };
            let rows = vec![place("First in List", ChannelAct::MoveFirst, categories.first()), place("Last in List", ChannelAct::MoveLast, categories.last())];
            move_to.push(Row::Sub { glyph: None, label: crate::i18n::tr("Move to...").into(), sub: None, rows });
        }

        // Edit opens Channel Settings, which has a page for either permission.
        let mut admin = Vec::new();
        if has(permissions::MANAGE_CHANNELS | permissions::MANAGE_ROLES) {
            admin.push(item(None, crate::i18n::tr("Edit Category"), ChannelAct::Edit));
        }
        if has(permissions::MANAGE_CHANNELS) {
            admin.push(Row::Item { glyph: None, label: crate::i18n::tr("Delete Category").into(), sub: None, act: ChannelAct::Delete, danger: true, enabled: true });
        }

        let copy = vec![item(Some(icon::ID), crate::i18n::tr("Copy Category ID"), ChannelAct::CopyId)];

        let groups = [read, list, notify, move_to, admin, copy];
        let mut rows = Vec::new();
        for group in groups.into_iter().filter(|g| !g.is_empty()) {
            if !rows.is_empty() {
                rows.push(Row::Sep);
            }
            rows.extend(group);
        }
        rows
    }

    /// "Mute Channel ▸" with Discord's lengths, or "Unmute Channel" with
    /// when the mute ends.
    fn mute_row(&self, ch: Id, mute: &str, unmute: &str) -> Row<ChannelAct> {
        if self.store.muted_channels.contains(&ch) {
            let sub = self.store.channel_mute_until.get(&ch).and_then(|end| mute_until_label(end));
            Row::Item { glyph: None, label: crate::i18n::tr(unmute).into(), sub, act: ChannelAct::Unmute, danger: false, enabled: true }
        } else {
            let times = MUTE_TIMES.iter().map(|(s, l)| item(None, crate::i18n::tr(l), ChannelAct::Mute(*s))).collect();
            Row::Sub { glyph: None, label: crate::i18n::tr(mute).into(), sub: None, rows: times }
        }
    }

    /// "Notification Settings ▸": follow the level above (`default`, with
    /// what that is), or a level of its own.
    fn notify_row(&self, ch: Id, default: &str) -> Row<ChannelAct> {
        let own = self.store.channel_notify.get(&ch).copied();
        let inherited = self.inherited_notify(ch);
        let mut levels = vec![Row::Radio { label: crate::i18n::tr(default).into(), sub: Some(crate::i18n::tr(level_label(inherited)).into()), on: own.is_none(), act: ChannelAct::Notify(3) }];
        for (v, label) in [(0u8, "All Messages"), (1, "Only @mentions"), (2, "Nothing")] {
            levels.push(Row::Radio { label: crate::i18n::tr(label).into(), sub: None, on: own == Some(v), act: ChannelAct::Notify(v) });
        }
        let current = level_label(own.unwrap_or(inherited));
        Row::Sub { glyph: None, label: crate::i18n::tr("Notification Settings").into(), sub: Some(crate::i18n::tr(current).into()), rows: levels }
    }

    /// A server's categories, top to bottom.
    fn guild_categories(&self, guild: Id) -> Vec<Id> {
        let mut cats: Vec<&Channel> = self
            .store
            .guilds
            .get(&guild)
            .map(|g| g.channels.iter().filter_map(|c| self.store.channels.get(c)).filter(|c| c.kind == channel_kind::GUILD_CATEGORY).collect())
            .unwrap_or_default();
        cats.sort_by_key(|c| (c.position, c.id));
        cats.into_iter().map(|c| c.id).collect()
    }

    /// A category's channels and their threads (what its Mark As Read acks).
    fn category_channels(&self, cat: Id) -> Vec<Id> {
        let children: Vec<Id> = self.store.channels.values().filter(|c| c.parent_id == Some(cat)).map(|c| c.id).collect();
        let threads = self.store.channels.values().filter(|c| channel_kind::is_thread(c.kind) && c.parent_id.is_some_and(|p| children.contains(&p)));
        let threads: Vec<Id> = threads.map(|c| c.id).collect();
        children.into_iter().chain(threads).collect()
    }

    /// "Show All Channels" off in a Community server: your channel list holds
    /// only the channels and categories you picked.
    fn picking_channels(&self, guild: Id) -> bool {
        let community = self.store.guilds.get(&guild).is_some_and(|g| super::guild_pages::has_feature(&g.guild, "COMMUNITY"));
        community && self.store.guild_notify.get(&guild).is_some_and(|n| n.flags & GuildNotify::OPT_IN_CHANNELS_ON != 0)
    }

    /// The level a channel without its own setting follows: its category's,
    /// else the server's.
    fn inherited_notify(&self, ch: Id) -> u8 {
        let c = self.store.channels.get(&ch);
        let category = c.and_then(|c| c.parent_id).and_then(|p| self.store.channel_notify.get(&p).copied());
        category.or_else(|| c.and_then(|c| c.guild_id).and_then(|g| self.store.notify_level.get(&g).copied())).unwrap_or(0)
    }

    /// Do what a channel menu row asked.
    fn channel_act(&mut self, ch: Id, act: ChannelAct) {
        let Some(c) = self.store.channels.get(&ch) else { return };
        let (guild, parent, kind) = (c.guild_id, c.parent_id, c.kind);
        let category = kind == channel_kind::GUILD_CATEGORY;
        match act {
            // A category: each of its channels and threads, one ack each like Discord.
            ChannelAct::MarkRead if category => {
                for c in self.category_channels(ch) {
                    self.mark_channel_read(c);
                }
            }
            ChannelAct::MarkRead => self.mark_channel_read(ch),
            ChannelAct::Invite => self.open_invite(ch),
            ChannelAct::CopyLink => {
                let g = guild.map_or_else(|| "@me".to_string(), |g| g.to_string());
                self.ctx.copy_text(format!("https://discord.com/channels/{g}/{ch}"));
                self.toast(crate::i18n::tr("Link copied."), false);
            }
            ChannelAct::OpenChat => {
                self.guild_pages.open = None;
                self.select_channel(Some(ch));
                self.golive_ui.chat_open = true;
            }
            ChannelAct::Mute(secs) => {
                // Discord folds a category as it mutes it.
                if category {
                    self.set_category_collapsed(ch, true);
                }
                self.mute_channel(ch, Some(secs));
            }
            ChannelAct::Unmute => self.mute_channel(ch, None),
            ChannelAct::Notify(n) => self.set_channel_notify(ch, n),
            ChannelAct::Edit => self.open_channel_settings(ch),
            ChannelAct::Create(kind) => {
                if let Some(guild) = guild {
                    self.server_dialog = Some(crate::features::ServerDialog::CreateChannel { guild, parent, name: String::new(), kind, private: false, category: false });
                }
            }
            ChannelAct::Delete => self.server_dialog = Some(crate::features::ServerDialog::DeleteChannel { channel: ch, category }),
            ChannelAct::CopyId => {
                self.ctx.copy_text(ch.to_string());
                self.toast(crate::i18n::tr(if category { "Category ID copied." } else { "Channel ID copied." }), false);
            }
            ChannelAct::Collapse => self.set_category_collapsed(ch, !self.collapsed.contains(&ch)),
            ChannelAct::CollapseAll => {
                if let Some(guild) = guild {
                    for cat in self.guild_categories(guild) {
                        self.set_category_collapsed(cat, true);
                    }
                }
            }
            ChannelAct::MoveFirst | ChannelAct::MoveLast => {
                let Some(guild) = guild else { return };
                let others: Vec<Id> = self.guild_categories(guild).into_iter().filter(|c| *c != ch).collect();
                let target = if act == ChannelAct::MoveFirst { others.first() } else { others.last() };
                if let Some(&target) = target {
                    self.move_channel(guild, ch, target, true, act == ChannelAct::MoveLast);
                }
            }
            ChannelAct::ChannelList(add) => self.set_in_channel_list(ch, add),
        }
    }

    /// "Add to / Remove from Channel List" while "Show All Channels" is off:
    /// the opt-in flag on the channel's override, here and on Discord.
    /// Removing also clears its pin (FAVORITED), like Discord's web client.
    fn set_in_channel_list(&mut self, ch: Id, add: bool) {
        let Some(g) = self.store.channels.get(&ch).and_then(|c| c.guild_id) else { return };
        let mut flags = self.store.channel_flags.get(&ch).copied().unwrap_or(0);
        if add {
            flags |= GuildNotify::CHANNEL_OPT_IN;
        } else {
            flags &= !(GuildNotify::CHANNEL_OPT_IN | crate::store::DM_PINNED);
        }
        self.store.channel_flags.insert(ch, flags);
        let patch = json!({ "channel_overrides": { ch.to_string(): { "flags": flags } } });
        self.save_guild_settings(g, patch);
    }

    /// Mute a server channel for `secs` seconds (-1: until unmuted), or
    /// unmute it (None), here and on Discord.
    pub fn mute_channel(&mut self, ch: Id, secs: Option<i64>) {
        let Some(g) = self.store.channels.get(&ch).and_then(|c| c.guild_id) else { return };
        let over = match secs {
            None => {
                self.store.muted_channels.remove(&ch);
                self.store.channel_mute_until.remove(&ch);
                json!({ "muted": false })
            }
            Some(secs) => {
                self.store.muted_channels.insert(ch);
                let end = (secs > 0).then(|| (chrono::Utc::now() + chrono::Duration::seconds(secs)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
                match &end {
                    Some(e) => self.store.channel_mute_until.insert(ch, e.clone()),
                    None => self.store.channel_mute_until.remove(&ch),
                };
                json!({ "muted": true, "mute_config": { "selected_time_window": secs, "end_time": end } })
            }
        };
        let patch = json!({ "channel_overrides": { ch.to_string(): over } });
        self.save_guild_settings(g, patch);
    }

    /// A server channel's notification level (3: back to the category's or
    /// server's), here and on Discord.
    pub fn set_channel_notify(&mut self, ch: Id, n: u8) {
        let Some(g) = self.store.channels.get(&ch).and_then(|c| c.guild_id) else { return };
        if n == 3 {
            self.store.channel_notify.remove(&ch);
        } else {
            self.store.channel_notify.insert(ch, n);
        }
        let patch = json!({ "channel_overrides": { ch.to_string(): { "message_notifications": n } } });
        self.save_guild_settings(g, patch);
    }
}
