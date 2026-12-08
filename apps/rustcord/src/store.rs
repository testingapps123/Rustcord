//! In-memory client state: guilds, channels, bounded message caches,
//! permissions and typing indicators.

use discord::model::{
    channel_kind, permissions, Activity, Channel, DisplayNameStyle, Guild, Id, Message, Presence, Reaction, ReactionEmoji,
    Relationship, Role, User,
};
use discord::settings_proto::{CustomStatus, Folder};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub const MAX_MESSAGES_PER_CHANNEL: usize = 300;

/// The first possible message id of today (local midnight): messages from
/// today are never trimmed from memory, and opening a channel loads back
/// at least to here.
pub fn today_start_id() -> Id {
    use chrono::TimeZone;
    let today = chrono::Local::now().date_naive();
    let midnight = today.and_hms_opt(0, 0, 0).and_then(|t| chrono::Local.from_local_datetime(&t).earliest());
    Id::from_timestamp_ms(midnight.map_or(0, |m| m.timestamp_millis().max(0) as u64))
}
/// Channels whose messages stay in memory at once (least recently viewed
/// go first; their newest page is still on disk, see `cache`).
pub const MAX_LOADED_CHANNELS: usize = 40;
const TYPING_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct ChannelMessages {
    /// Sorted oldest → newest.
    pub list: Vec<Message>,
    pub loaded: bool,
    pub loading: bool,
    pub has_more: bool,
    /// Loaded before a reconnect; refetch the latest page when viewed.
    pub stale: bool,
    /// Showing the page cached on disk until the fresh one arrives.
    pub from_cache: bool,
    pub error: Option<String>,
    /// Last time the channel was opened (or prefetched).
    pub viewed: Option<Instant>,
}

pub struct GuildState {
    pub guild: Guild,
    pub channels: Vec<Id>,
}

pub enum ChannelRow {
    Category { id: Id, name: String },
    Channel { id: Id, name: String, kind: u8, parent: Option<Id> },
    /// A thread you've joined, under its channel. `category`: the channel's
    /// category (rows fold away with it); `last`: the channel's last thread.
    Thread { id: Id, name: String, category: Option<Id>, last: bool },
}

pub struct Typist {
    pub user: Id,
    pub name: String,
    pub since: Instant,
}

/// One row of a server's member list (Discord's lazy member list).
#[derive(Clone, Debug)]
pub enum ListItem {
    /// A role group ("online"/"offline" or a role id) and how many are in it.
    Group { id: String, count: u32 },
    Member {
        user: User,
        nick: Option<String>,
        roles: Vec<Id>,
        styles: Option<DisplayNameStyle>,
        presence: Presence,
        /// When they started boosting the server (ISO 8601), if they do.
        boosting_since: Option<String>,
    },
}

#[derive(Clone, Debug, Default)]
pub struct MemberList {
    pub items: Vec<Option<ListItem>>,
    pub member_count: u32,
    pub online_count: u32,
    /// Group sizes ("online", "offline", role ids). Discord sends these in
    /// the update's `groups`; the group rows themselves don't carry them.
    pub group_counts: HashMap<String, u32>,
}

/// What RustCord knows of someone's membership in a server (for name colours,
/// nicknames and role icons in chat).
#[derive(Clone, Debug, Default)]
pub struct MemberInfo {
    pub nick: Option<String>,
    pub roles: Vec<Id>,
    /// The display name style they set for this server.
    pub styles: Option<DisplayNameStyle>,
}

/// A member object's own display name style (`display_name_styles`).
fn member_styles(member: &Value) -> Option<DisplayNameStyle> {
    DisplayNameStyle::deserialize(&member["display_name_styles"]).ok()
}

fn parse_list_item(v: &Value) -> Option<ListItem> {
    if let Some(g) = v.get("group") {
        return Some(ListItem::Group {
            id: g["id"].as_str().map(String::from).or_else(|| Id::from_value(&g["id"]).map(|i| i.to_string()))?,
            count: g["count"].as_u64().unwrap_or(0) as u32,
        });
    }
    let m = v.get("member")?;
    let user = User::deserialize(&m["user"]).ok()?;
    let presence = m.get("presence").and_then(parse_presence).map(|(_, p)| p).unwrap_or_default();
    Some(ListItem::Member {
        user,
        nick: m["nick"].as_str().map(String::from),
        roles: ids(&m["roles"]),
        styles: member_styles(m),
        presence,
        boosting_since: m["premium_since"].as_str().map(String::from),
    })
}

/// Discord's member list id for a channel: "everyone" when @everyone can see
/// it, else a murmur3 hash of the view-channel overwrites. Ported from Serein
/// (crates/model/src/permissions.rs, MIT OR Apache-2.0), which follows
/// discord.py-self.
pub fn member_list_id(everyone: u64, overwrites: &[discord::model::PermissionOverwrite]) -> String {
    let view = permissions::VIEW_CHANNEL;
    if everyone & view != 0 && !overwrites.iter().any(|o| o.deny_bits() & view != 0) {
        return "everyone".into();
    }
    let mut entries: Vec<String> = overwrites
        .iter()
        .filter_map(|o| {
            if o.allow_bits() & view != 0 {
                Some(format!("allow:{}", o.id))
            } else if o.deny_bits() & view != 0 {
                Some(format!("deny:{}", o.id))
            } else {
                None
            }
        })
        .collect();
    entries.sort();
    murmur3(entries.join(",").as_bytes()).to_string()
}

fn murmur3(bytes: &[u8]) -> u32 {
    let mix = |n: u32| n.wrapping_mul(0xcc9e2d51).rotate_left(15).wrapping_mul(0x1b873593);
    let mut hash = 0u32;
    let chunks = bytes.chunks_exact(4);
    let remainder = chunks.remainder();
    for part in chunks {
        hash ^= mix(u32::from_le_bytes([part[0], part[1], part[2], part[3]]));
        hash = hash.rotate_left(13).wrapping_mul(5).wrapping_add(0xe6546b64);
    }
    let tail = remainder.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (i * 8)));
    if !remainder.is_empty() {
        hash ^= mix(tail);
    }
    hash ^= bytes.len() as u32;
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x85ebca6b);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0xc2b2ae35);
    hash ^ (hash >> 16)
}

/// Where you've read up to in a channel, and unread mentions.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadState {
    pub last_read: Option<Id>,
    pub mentions: u32,
}

/// A server's notification settings beyond the level and mute.
#[derive(Clone, Debug)]
pub struct GuildNotify {
    pub suppress_everyone: bool,
    pub suppress_roles: bool,
    /// Highlights: 0 Discord's default, 1 off, 2 on.
    pub highlights: u8,
    /// "Mute New Events".
    pub mute_events: bool,
    pub mobile_push: bool,
    pub flags: u64,
    /// When a timed server mute ends (ISO 8601).
    pub mute_until: Option<String>,
}

impl Default for GuildNotify {
    /// Discord's defaults for a server you never changed anything in.
    fn default() -> Self {
        Self { suppress_everyone: false, suppress_roles: false, highlights: 0, mute_events: false, mobile_push: true, flags: 0, mute_until: None }
    }
}

impl GuildNotify {
    /// Server flag: only opted-in channels show ("Show All Channels" off).
    pub const OPT_IN_CHANNELS_ON: u64 = 1 << 14;
    /// Channel override flag: this channel (or category) is opted in.
    pub const CHANNEL_OPT_IN: u64 = 1 << 12;
}

#[derive(Default)]
pub struct Store {
    pub me: Option<User>,
    /// Gateway session (button / select interactions need it).
    pub session_id: Option<String>,
    pub guild_order: Vec<Id>,
    pub guilds: HashMap<Id, GuildState>,
    pub channels: HashMap<Id, Channel>,
    pub messages: HashMap<Id, ChannelMessages>,
    /// Your own role ids per guild, for permission checks.
    pub my_roles: HashMap<Id, Vec<Id>>,
    pub users: HashMap<Id, User>,
    pub typing: HashMap<Id, Vec<Typist>>,
    pub read_states: HashMap<Id, ReadState>,
    pub muted_guilds: HashSet<Id>,
    pub muted_channels: HashSet<Id>,
    /// When a timed channel mute ends (RFC 3339), for "Muted until …".
    pub channel_mute_until: HashMap<Id, String>,
    /// Threads you are a member of (Discord lists these under their channel).
    pub joined_threads: HashSet<Id>,
    /// DMs pinned to the top of the list. Discord keeps this as the FAVORITED flag
    /// (2048) of the DM's channel override in the private ("@me") notification settings.
    pub pinned_dms: HashSet<Id>,
    /// Those overrides' flags, so pinning changes one bit and keeps the rest.
    pub dm_flags: HashMap<Id, u64>,
    /// Servers where muted channels are hidden from the list.
    pub hide_muted: HashSet<Id>,
    /// Notification level per server: 0 all, 1 @mentions, 2 nothing.
    pub notify_level: HashMap<Id, u8>,
    /// Each server's default notification level (0 all, 1 only @mentions).
    pub default_notify: HashMap<Id, u8>,
    /// Per-channel notification overrides (0 all, 1 @mentions, 2 nothing; absent = category / server default).
    pub channel_notify: HashMap<Id, u8>,
    /// The rest of each server's notification settings (the server menus' toggles).
    pub guild_notify: HashMap<Id, GuildNotify>,
    /// Flags of each server channel's notification override (opted in, favourited…).
    pub channel_flags: HashMap<Id, u64>,
    pub presences: HashMap<Id, Presence>,
    pub relationships: HashMap<Id, Relationship>,
    pub folders: Vec<Folder>,
    /// Pinned DMs and the Favourites server (account settings).
    pub favorites: discord::settings_proto::Favorites,
    /// Your own status as others see it (it turns "idle" while you're away)
    /// and custom status.
    pub my_status: String,
    pub my_custom: Option<CustomStatus>,
    /// The status picked in your settings ("" until they arrive): what a
    /// change of custom status keeps.
    pub chosen_status: String,
    /// Your own activities (see `own_activities`): Discord sends no presence
    /// updates about yourself, only your sessions.
    pub my_activities: Vec<Activity>,
    /// Lazy member lists by (guild, list id).
    pub member_lists: HashMap<(Id, String), MemberList>,
    /// Known server members by (guild, user).
    pub members: HashMap<(Id, Id), MemberInfo>,
    /// Members already asked for (op 8), so RustCord doesn't ask twice.
    pub members_requested: HashSet<(Id, Id)>,
    /// Who's in which voice channel: channel → users.
    pub voice: HashMap<Id, Vec<Id>>,
    /// Where each person is in voice, per server (`None`: DM and group calls).
    /// Discord keeps one voice state per server, so a bot can be in several
    /// servers' calls at once.
    voice_at: HashMap<(Option<Id>, Id), Id>,
    /// When the shown presence was processed (`processed_at_timestamp`).
    presence_ts: HashMap<Id, u64>,
    /// Mute / deafen / stream flags of everyone in voice, by (channel, user):
    /// see [`Self::voice_flags_in`].
    pub voice_flags: HashMap<(Id, Id), VoiceFlags>,
}

/// See [`Store::guild_voice_users`].
#[derive(Default)]
pub struct GuildVoiceUsers {
    pub stage: Vec<Id>,
    pub voice: Vec<Id>,
    pub streaming: Vec<Id>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct VoiceFlags {
    pub muted: bool,
    pub deafened: bool,
    /// Muted / deafened by a moderator (Discord draws those red).
    pub server_muted: bool,
    /// The moderator flags on their own (the context menu's Server Mute / Server Deafen).
    pub server_mute: bool,
    pub server_deaf: bool,
    pub streaming: bool,
    pub video: bool,
}

fn parse_presence(v: &Value) -> Option<(Id, Presence)> {
    let id = Id::from_value(&v["user"]["id"]).or_else(|| Id::from_value(&v["user_id"]))?;
    let status = v["status"].as_str().unwrap_or("offline").to_string();
    // Dev aid: RUSTCORD_TRACE_USER=<id> logs every presence seen for that user.
    static TRACE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    if *TRACE.get_or_init(|| crate::diagnostics::dev_var("RUSTCORD_TRACE_USER").ok().and_then(|s| s.parse().ok())) == Some(id.0) {
        log::info!("presence for {id}: {v}");
    }
    let activities = parse_activities(&v["activities"]);
    let client_status = discord::model::ClientStatus::deserialize(&v["client_status"]).unwrap_or_default();
    Some((id, Presence { status, activities, client_status }))
}

/// A presence's or session's activities. One odd activity mustn't drop the rest.
fn parse_activities(v: &Value) -> Vec<Activity> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| match Activity::deserialize(x) {
                    Ok(a) => Some(a),
                    Err(e) => {
                        log::debug!("skipped activity ({e}): {x}");
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Your own activities from your sessions (READY's `sessions`, then each
/// SESSIONS_REPLACE), the way Discord web's SelfPresenceStore builds them:
/// this session's own (the games and Spotify RustCord shares; none while
/// you're invisible), then the first other active session's (say, the
/// desktop app you're playing on) but its custom status; one per type,
/// application and name, ordered as Discord orders activities, and a single
/// game.
fn own_activities(sessions: &[Value], mine: Option<&str>, invisible: bool) -> Vec<Activity> {
    let local = sessions.iter().find(|s| mine.is_some() && s["session_id"].as_str() == mine).filter(|_| !invisible);
    let remote = sessions.iter().find(|s| s["active"].as_bool() == Some(true) && s["session_id"].as_str() != mine);
    let mut all: Vec<Activity> = local.map(|s| parse_activities(&s["activities"])).unwrap_or_default();
    all.extend(remote.map(|s| parse_activities(&s["activities"])).unwrap_or_default().into_iter().filter(|a| a.kind != 4));
    // Custom status, competing, streaming, playing, then the rest.
    let rank = |a: &Activity| match a.kind {
        4 => 0,
        5 => 1,
        1 => 2,
        0 => 3,
        _ => 4,
    };
    all.sort_by_key(rank);
    let mut seen = HashSet::new();
    all.retain(|a| seen.insert((a.kind, a.application_id, a.name.clone())));
    let mut game = false;
    all.retain(|a| a.kind != 0 || !std::mem::replace(&mut game, true));
    all
}

/// Accepts `{entries: [...]}` or a bare array.
/// A versioned READY list's entries (`{version, partial, entries}`), or a plain list.
pub(crate) fn entries(v: &Value) -> Vec<Value> {
    v.get("entries")
        .and_then(Value::as_array)
        .or_else(|| v.as_array())
        .cloned()
        .unwrap_or_default()
}

fn ids(v: &Value) -> Vec<Id> {
    v.as_array()
        .map(|a| a.iter().filter_map(Id::from_value).collect())
        .unwrap_or_default()
}

/// Discord's channel-override flag FAVORITED: on a DM, "pinned".
pub const DM_PINNED: u64 = 2048;

/// A timed mute whose end time (RFC 3339, from Discord) has passed.
fn mute_ran_out(end: Option<&String>) -> bool {
    end.and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok()).is_some_and(|t| t < chrono::Utc::now())
}

impl Store {
    pub fn me_id(&self) -> Option<Id> {
        self.me.as_ref().map(|u| u.id)
    }

    // ---- READY / guilds / channels -------------------------------------

    pub fn load_ready(&mut self, d: &Value) {
        let reconnect = self.me.is_some();
        self.me = User::deserialize(&d["user"]).ok();
        if let Some(locale) = d["user"]["locale"].as_str() {
            discord::http::set_account_locale(locale);
            crate::i18n::set_locale(locale);
        }
        self.session_id = d["session_id"].as_str().map(str::to_string);
        let me = self.me_id();

        // The compact READY lists everyone once; DMs, friends and members
        // then name them by ID.
        for u in d["users"].as_array().into_iter().flatten() {
            if let Ok(u) = User::deserialize(u) {
                self.users.insert(u.id, u);
            }
        }

        self.guild_order.clear();
        self.guilds.clear();
        self.channels.clear();
        self.my_roles.clear();
        // Before the servers: their threads carry your membership (`member`).
        self.joined_threads.clear();

        let merged = d["merged_members"].as_array();
        if let Some(guilds) = d["guilds"].as_array() {
            for (i, g) in guilds.iter().enumerate() {
                let Some(gid) = self.upsert_guild(g) else { continue };
                let members = merged.and_then(|m| m.get(i)).and_then(Value::as_array);
                if let (Some(members), Some(me)) = (members, me) {
                    for m in members {
                        let uid = Id::from_value(&m["user_id"]).or_else(|| Id::from_value(&m["user"]["id"]));
                        if uid == Some(me) {
                            self.my_roles.insert(gid, ids(&m["roles"]));
                        }
                    }
                }
            }
        }

        for c in d["private_channels"].as_array().into_iter().flatten() {
            self.add_private_channel(c);
        }

        // Servers in Discord's order: the ones in no folder yet (new ones) on
        // top, then the order of your folders. That comes from the classic
        // READY's settings, or from the account settings (all that READY has
        // with capabilities, and already taken from it: see `folders`).
        let in_folders: Vec<Id> = match d["user_settings"]["guild_folders"].as_array() {
            Some(folders) => folders.iter().flat_map(|f| ids(&f["guild_ids"])).collect(),
            None => self.folders.iter().flat_map(|f| f.guild_ids.iter().copied()).collect(),
        };
        let mut order: Vec<Id> = self.guild_order.iter().copied().filter(|g| !in_folders.contains(g)).collect();
        for id in in_folders {
            if self.guilds.contains_key(&id) && !order.contains(&id) {
                order.push(id);
            }
        }
        self.guild_order = order;

        // Read states: unread markers and mention counts. Only channels'
        // (type 0); the others are for events, the inbox, onboarding…
        self.read_states.clear();
        for e in entries(&d["read_state"]) {
            if e["read_state_type"].as_u64().or_else(|| e["type"].as_u64()).unwrap_or(0) != 0 {
                continue;
            }
            let Some(ch) = Id::from_value(&e["id"]) else { continue };
            let last_read = Id::from_value(&e["last_message_id"]).filter(|id| id.0 != 0);
            let mentions = e["mention_count"].as_u64().or_else(|| e["badge_count"].as_u64()).unwrap_or(0) as u32;
            self.read_states.insert(ch, ReadState { last_read, mentions });
        }

        // Muted servers / channels.
        self.muted_guilds.clear();
        self.muted_channels.clear();
        self.channel_mute_until.clear();
        self.pinned_dms.clear();
        self.dm_flags.clear();
        for s in entries(&d["user_guild_settings"]) {
            self.apply_guild_settings(&s);
        }

        // Server presences, then friends' (see `put_presence` for why).
        self.presences.clear();
        self.presence_ts.clear();
        self.voice.clear();
        self.voice_at.clear();
        self.voice_flags.clear();
        if let Some(guilds) = d["guilds"].as_array() {
            for g in guilds {
                let gid = Id::from_value(&g["id"]);
                for vs in g["voice_states"].as_array().into_iter().flatten() {
                    self.voice_state_in(gid, vs);
                }
                for p in g["presences"].as_array().into_iter().flatten() {
                    self.put_presence(p);
                }
            }
        }
        let friends = d["merged_presences"]["friends"].as_array().or_else(|| d["presences"].as_array());
        for p in friends.into_iter().flatten() {
            self.put_presence(p);
        }

        self.relationships.clear();
        for r in d["relationships"].as_array().into_iter().flatten() {
            if let Ok(mut rel) = Relationship::deserialize(r) {
                if rel.user.is_none() {
                    rel.user = self.users.get(&rel.id).cloned();
                }
                if let Some(u) = &rel.user {
                    self.users.insert(u.id, u.clone());
                }
                self.relationships.insert(rel.id, rel);
            }
        }

        // Your own status from the sessions list (what other clients show you as).
        if let Some(s) = d["sessions"].as_array().and_then(|a| a.first()) {
            if let Some(st) = s["status"].as_str() {
                self.my_status = st.to_string();
            }
        }
        if self.my_status.is_empty() {
            self.my_status = "online".into();
        }
        let sessions = d["sessions"].as_array().map_or(&[][..], Vec::as_slice);
        self.my_activities = own_activities(sessions, self.session_id.as_deref(), self.my_status == "invisible");

        if reconnect {
            for cm in self.messages.values_mut() {
                cm.stale = true;
            }
        }
    }

    /// A DM or group DM as READY lists it: with its people, or (the compact
    /// READY) their IDs, the people themselves being in READY's `users`.
    pub fn add_private_channel(&mut self, c: &Value) {
        let Ok(mut ch) = Channel::deserialize(c) else { return };
        if ch.recipients.is_empty() {
            ch.recipients = ids(&c["recipient_ids"]).into_iter().filter_map(|id| self.users.get(&id).cloned()).collect();
        }
        self.channels.insert(ch.id, ch);
    }

    /// Insert or replace a guild from a READY / GUILD_CREATE payload.
    /// GUILD_UPDATE: name / icon / owner changed (channels and roles come
    /// in their own events, so only these are taken).
    pub fn guild_update(&mut self, d: &Value) {
        let Some(gs) = Id::from_value(&d["id"]).and_then(|id| self.guilds.get_mut(&id)) else { return };
        if let Some(n) = d["name"].as_str() {
            gs.guild.name = n.to_string();
        }
        if d.get("icon").is_some() {
            gs.guild.icon = d["icon"].as_str().map(String::from);
        }
        if let Some(o) = Id::from_value(&d["owner_id"]) {
            gs.guild.owner_id = Some(o);
        }
        gs.guild.apply_extras(d);
    }

    /// GUILD_EMOJIS_UPDATE: the server's full emoji list.
    pub fn guild_emojis_update(&mut self, d: &Value) {
        let Some(gs) = Id::from_value(&d["guild_id"]).and_then(|id| self.guilds.get_mut(&id)) else { return };
        if let Ok(list) = Vec::<discord::model::GuildEmoji>::deserialize(&d["emojis"]) {
            gs.guild.emojis = list;
        }
    }

    /// GUILD_STICKERS_UPDATE: the server's full sticker list.
    pub fn guild_stickers_update(&mut self, d: &Value) {
        let Some(gs) = Id::from_value(&d["guild_id"]).and_then(|id| self.guilds.get_mut(&id)) else { return };
        if let Ok(list) = Vec::<discord::model::Sticker>::deserialize(&d["stickers"]) {
            gs.guild.stickers = list;
        }
    }

    /// MESSAGE_POLL_VOTE_ADD / _REMOVE.
    /// MESSAGE_REACTION_ADD_MANY / MESSAGE_POLL_VOTE_ADD_MANY: a burst of
    /// reactions (or votes) on one message that Discord sends as one event,
    /// each `{users: [ids], emoji | answer_id}`. Taken one by one.
    pub fn add_many(&mut self, event: &str, v: &Value) {
        let (list, what) = if event == "MESSAGE_POLL_VOTE_ADD_MANY" { (&v["votes"], "answer_id") } else { (&v["reactions"], "emoji") };
        for entry in list.as_array().into_iter().flatten() {
            for user in entry["users"].as_array().into_iter().flatten() {
                let one = serde_json::json!({ "channel_id": v["channel_id"], "message_id": v["message_id"], "user_id": user, what: entry[what] });
                match what {
                    "answer_id" => self.poll_vote_event(true, &one),
                    _ => self.reaction_event("MESSAGE_REACTION_ADD", &one),
                }
            }
        }
    }

    /// PASSIVE_UPDATE_V2: what changed in a server that isn't open, gathered
    /// into one event: channels' newest messages (what makes them unread),
    /// who is in voice now and who left, and the members involved.
    pub fn passive_update(&mut self, d: &Value) {
        let Some(guild) = Id::from_value(&d["guild_id"]) else { return };
        for c in d["updated_channels"].as_array().into_iter().flatten() {
            let (Some(id), Some(last)) = (Id::from_value(&c["id"]), Id::from_value(&c["last_message_id"])) else { continue };
            if let Some(ch) = self.channels.get_mut(&id) {
                ch.last_message_id = Some(last);
            }
        }
        for m in d["updated_members"].as_array().into_iter().flatten() {
            self.remember_member(guild, m);
            if let Ok(u) = User::deserialize(&m["user"]) {
                self.users.entry(u.id).or_insert(u);
            }
        }
        for vs in d["updated_voice_states"].as_array().into_iter().flatten() {
            self.voice_state_in(Some(guild), vs);
        }
        // Left voice in this server (they may still be in a call elsewhere).
        for user in ids(&d["removed_voice_states"]) {
            if let Some(channel) = self.voice_at.remove(&(Some(guild), user)) {
                self.leave_voice_channel(channel, user);
            }
        }
    }

    pub fn poll_vote_event(&mut self, add: bool, v: &Value) {
        let (Some(ch), Some(mid)) = (Id::from_value(&v["channel_id"]), Id::from_value(&v["message_id"])) else { return };
        let Some(answer) = v["answer_id"].as_u64() else { return };
        let mine = self.me_id().is_some() && Id::from_value(&v["user_id"]) == self.me_id();
        if let Some(poll) = self.message_mut(ch, mid).and_then(|m| m.poll.as_mut()) {
            poll.apply_vote(answer as u32, add, mine);
        }
    }

    pub fn upsert_guild(&mut self, g: &Value) -> Option<Id> {
        let id = Id::from_value(&g["id"])?;
        let mut guild = Guild::deserialize(g).unwrap_or_default();
        // Boost count etc. sit next to `properties` on user READY guilds.
        guild.apply_extras(g);
        if let Some(n) = g["default_message_notifications"].as_u64().or_else(|| g["properties"]["default_message_notifications"].as_u64()) {
            self.default_notify.insert(id, n as u8);
        }
        if let Some(p) = g.get("properties") {
            if let Some(n) = p["name"].as_str() {
                guild.name = n.to_string();
            }
            guild.icon = p["icon"].as_str().map(String::from);
            guild.owner_id = Id::from_value(&p["owner_id"]);
            guild.apply_extras(p);
        }
        if guild.unavailable && guild.name.is_empty() {
            return None;
        }
        guild.id = id;

        let mut channel_ids = Vec::new();
        for mut c in std::mem::take(&mut guild.channels) {
            c.guild_id = Some(id);
            channel_ids.push(c.id);
            self.channels.insert(c.id, c);
        }
        // Active threads you're in come with the server.
        for t in g["threads"].as_array().into_iter().flatten() {
            if let Ok(mut c) = Channel::deserialize(t) {
                c.guild_id = Some(id);
                if t["member"].is_object() {
                    self.joined_threads.insert(c.id);
                }
                channel_ids.push(c.id);
                self.channels.insert(c.id, c);
            }
        }
        // Your roles here (classic READY / GUILD_CREATE list your own member),
        // needed to hide channels you can't see.
        if let Some(me) = self.me_id() {
            for m in g["members"].as_array().into_iter().flatten() {
                let uid = Id::from_value(&m["user"]["id"]).or_else(|| Id::from_value(&m["user_id"]));
                if uid == Some(me) {
                    self.my_roles.insert(id, ids(&m["roles"]));
                }
            }
        }
        self.guilds.insert(id, GuildState { guild, channels: channel_ids });
        // A server not seen before goes in front of the others, as in
        // Discord's client (so of those in no folder, the last listed is first).
        if !self.guild_order.contains(&id) {
            self.guild_order.insert(0, id);
        }
        Some(id)
    }

    pub fn remove_guild(&mut self, id: Id) {
        if let Some(g) = self.guilds.remove(&id) {
            for c in g.channels {
                self.channels.remove(&c);
            }
        }
        self.guild_order.retain(|g| *g != id);
        self.my_roles.remove(&id);
    }

    pub fn upsert_channel(&mut self, v: &Value) {
        let Ok(ch) = Channel::deserialize(v) else { return };
        // A thread sent with your membership of it: you're in it.
        if v["member"].is_object() && channel_kind::is_thread(ch.kind) {
            self.joined_threads.insert(ch.id);
        }
        if let Some(gid) = ch.guild_id {
            if let Some(g) = self.guilds.get_mut(&gid) {
                if !g.channels.contains(&ch.id) {
                    g.channels.push(ch.id);
                }
            }
        }
        self.channels.insert(ch.id, ch);
    }

    /// CHANNEL_RECIPIENT_ADD / CHANNEL_RECIPIENT_REMOVE: someone joined or
    /// left a group DM (`{channel_id, user}`).
    pub fn group_recipient(&mut self, v: &Value, added: bool) {
        let (Some(channel), Ok(user)) = (Id::from_value(&v["channel_id"]), User::deserialize(&v["user"])) else { return };
        let Some(ch) = self.channels.get_mut(&channel) else { return };
        ch.recipients.retain(|u| u.id != user.id);
        if added && Some(user.id) != self.me.as_ref().map(|m| m.id) {
            ch.recipients.push(user);
        }
    }

    /// Drop a channel and its cached per-channel state (messages, read state,
    /// DM pin, typing, voice roster) from the local store.
    pub fn remove_channel_by_id(&mut self, id: Id) {
        if let Some(ch) = self.channels.remove(&id) {
            if let Some(g) = ch.guild_id.and_then(|g| self.guilds.get_mut(&g)) {
                g.channels.retain(|c| *c != id);
            }
        }
        self.messages.remove(&id);
        self.joined_threads.remove(&id);
        self.pinned_dms.remove(&id);
        self.dm_flags.remove(&id);
        self.read_states.remove(&id);
        self.typing.remove(&id);
        self.voice.remove(&id);
        self.voice_at.retain(|_, ch| *ch != id);
        self.voice_flags.retain(|(ch, _), _| *ch != id);
    }

    /// THREAD_LIST_SYNC: the active threads of a server (or of the channels
    /// named), and which of them you're in.
    pub fn thread_list_sync(&mut self, v: &Value) {
        let gid = Id::from_value(&v["guild_id"]);
        for t in v["threads"].as_array().into_iter().flatten() {
            let mut t = t.clone();
            if let (Some(g), Some(o)) = (gid, t.as_object_mut()) {
                o.entry("guild_id").or_insert_with(|| Value::String(g.to_string()));
            }
            self.upsert_channel(&t);
        }
        for m in v["members"].as_array().into_iter().flatten() {
            if let Some(id) = Id::from_value(&m["id"]) {
                self.joined_threads.insert(id);
            }
        }
    }

    /// THREAD_MEMBERS_UPDATE: people joined or left a thread; RustCord only
    /// tracks your own.
    pub fn thread_members_update(&mut self, v: &Value) {
        let (Some(id), Some(me)) = (Id::from_value(&v["id"]), self.me_id()) else { return };
        if v["added_members"].as_array().into_iter().flatten().any(|m| Id::from_value(&m["user_id"]) == Some(me)) {
            self.joined_threads.insert(id);
        }
        if v["removed_member_ids"].as_array().into_iter().flatten().any(|u| Id::from_value(u) == Some(me)) {
            self.joined_threads.remove(&id);
        }
    }

    /// A channel RustCord can open: one it knows, of a kind Discord's channel
    /// list shows (so not the server hub), or a thread.
    pub fn can_open(&self, id: Id) -> bool {
        self.channels.get(&id).is_some_and(|c| {
            c.guild_id.is_none() || ((channel_kind::is_listed(c.kind) || channel_kind::is_thread(c.kind)) && c.flags & Channel::FLAG_OBFUSCATED == 0)
        })
    }


    /// A channel RustCord may open by itself (a server's last or first
    /// channel): one you can see. While your roles there aren't known, locked
    /// channels (hidden from @everyone, like moderator rooms) don't count.
    pub fn can_open_unasked(&self, id: Id) -> bool {
        self.can_open(id)
            && self.channels.get(&id).is_some_and(|c| match c.guild_id {
                None => true,
                Some(g) => match self.base_perms(g) {
                    Some(base) => self.channel_perms_from(c, base).is_some_and(|p| p & permissions::VIEW_CHANNEL != 0),
                    None => !self.is_private(c),
                },
            })
    }

    pub fn upsert_role(&mut self, v: &Value) {
        let (Some(gid), Ok(role)) = (Id::from_value(&v["guild_id"]), Role::deserialize(&v["role"])) else { return };
        if let Some(g) = self.guilds.get_mut(&gid) {
            g.guild.roles.retain(|r| r.id != role.id);
            g.guild.roles.push(role);
        }
    }

    pub fn remove_role(&mut self, v: &Value) {
        let (Some(gid), Some(rid)) = (Id::from_value(&v["guild_id"]), Id::from_value(&v["role_id"])) else { return };
        if let Some(g) = self.guilds.get_mut(&gid) {
            g.guild.roles.retain(|r| r.id != rid);
        }
    }

    pub fn member_update(&mut self, v: &Value) {
        let me = self.me_id();
        if Id::from_value(&v["user"]["id"]) == me && me.is_some() {
            if let Some(gid) = Id::from_value(&v["guild_id"]) {
                self.my_roles.insert(gid, ids(&v["roles"]));
            }
        }
    }

    // ---- permissions ----------------------------------------------------

    /// Your server-wide permissions (all of them for the owner / admins).
    pub fn guild_perms(&self, gid: Id) -> u64 {
        let (Some(g), Some(me)) = (self.guilds.get(&gid), self.me_id()) else { return 0 };
        if g.guild.owner_id == Some(me) {
            return u64::MAX;
        }
        let mine = self.my_roles.get(&gid);
        let perms = g
            .guild
            .roles
            .iter()
            .filter(|r| r.id == gid || mine.is_some_and(|m| m.contains(&r.id)))
            .fold(0, |p, r| p | r.permission_bits());
        if perms & permissions::ADMINISTRATOR != 0 {
            u64::MAX
        } else {
            perms
        }
    }

    pub fn has_perm(&self, gid: Id, perm: u64) -> bool {
        self.guild_perms(gid) & perm != 0
    }

    /// Who gets the crown in the server's member list: the owner, unless a
    /// role with Administrator is shown separately (hoisted), whether or not
    /// anyone has it. That is Discord's rule.
    pub fn crowned_owner(&self, gid: Id) -> Option<Id> {
        let g = self.guilds.get(&gid)?;
        let hoisted_admin = g.guild.roles.iter().any(|r| r.hoist && r.permission_bits() & permissions::ADMINISTRATOR != 0);
        g.guild.owner_id.filter(|_| !hoisted_admin)
    }

    /// Position of your highest role (roles below it are ones you can manage).
    pub fn my_top_role(&self, gid: Id) -> i64 {
        let Some(g) = self.guilds.get(&gid) else { return 0 };
        if g.guild.owner_id.is_some() && g.guild.owner_id == self.me_id() {
            return i64::MAX;
        }
        let mine = self.my_roles.get(&gid);
        g.guild.roles.iter().filter(|r| mine.is_some_and(|m| m.contains(&r.id))).map(|r| r.position as i64).max().unwrap_or(0)
    }

    /// Hidden from @everyone (Discord draws a lock on its #).
    pub fn is_private(&self, ch: &Channel) -> bool {
        let Some(g) = ch.guild_id else { return false };
        ch.permission_overwrites.iter().any(|o| o.id == g && !o.is_member() && o.deny_bits() & permissions::VIEW_CHANNEL != 0)
    }

    /// Whether you can see a channel. Unknown data errs on showing it.
    pub fn can_view(&self, ch: &Channel) -> bool {
        self.channel_perms(ch).map_or(true, |p| p & permissions::VIEW_CHANNEL != 0)
    }

    /// Whether you may post in a channel (DMs: yes). Unknown data errs on yes.
    pub fn can_send(&self, ch: &Channel) -> bool {
        const SEND_IN_THREADS: u64 = 1 << 38;
        let thread = channel_kind::is_thread(ch.kind);
        let need = if thread { SEND_IN_THREADS } else { permissions::SEND_MESSAGES };
        self.channel_perms(ch).map_or(true, |p| p & need != 0)
    }

    /// Whether you may add new reactions in a channel (Discord's
    /// `disableReactionCreates`, web module 707985): in DMs and group DMs
    /// (not Discord's own system DM) and where you have Add Reactions; never
    /// on media posts, nor in an archived thread you couldn't reopen (locked,
    /// or no Send Messages in Threads). Reacting with a reaction already on a
    /// message needs no permission. Unknown permissions err on yes.
    pub fn can_add_reactions(&self, ch: &Channel) -> bool {
        const ADD_REACTIONS: u64 = 1 << 6;
        const SEND_IN_THREADS: u64 = 1 << 38;
        if ch.kind == channel_kind::MEDIA_THREAD {
            return false;
        }
        if ch.guild_id.is_none() {
            return !(ch.kind == channel_kind::DM && ch.recipients.first().is_some_and(|u| u.system));
        }
        let perms = self.channel_perms(ch);
        let has = |bit: u64| perms.is_none_or(|p| p & bit != 0);
        if channel_kind::is_thread(ch.kind) && ch.archived() && (ch.locked() || !has(SEND_IN_THREADS)) {
            return false;
        }
        has(ADD_REACTIONS)
    }

    /// Your permissions in a server channel, overwrites applied (Discord's
    /// algorithm: @everyone, roles, member). None for DMs or when RustCord doesn't
    /// know enough yet.
    pub fn channel_perms(&self, ch: &Channel) -> Option<u64> {
        let base = self.base_perms(ch.guild_id?)?;
        self.channel_perms_from(ch, base)
    }

    /// Your server-wide permissions before any channel overwrite (@everyone
    /// plus your roles), `u64::MAX` for the owner and administrators. None
    /// when RustCord doesn't know enough yet. The same for every channel of a
    /// server, so callers scanning many channels compute it once.
    pub fn base_perms(&self, gid: Id) -> Option<u64> {
        let (g, me) = (self.guilds.get(&gid)?, self.me_id()?);
        if g.guild.owner_id == Some(me) {
            return Some(u64::MAX);
        }
        let my_roles = self.my_roles.get(&gid)?;
        let mut perms = 0;
        for r in &g.guild.roles {
            if r.id == gid || my_roles.contains(&r.id) {
                perms |= r.permission_bits();
            }
        }
        if perms & permissions::ADMINISTRATOR != 0 {
            return Some(u64::MAX);
        }
        Some(perms)
    }

    /// [`channel_perms`] with the server-wide part ([`base_perms`]) given.
    pub fn channel_perms_from(&self, ch: &Channel, base: u64) -> Option<u64> {
        if base == u64::MAX {
            return Some(u64::MAX);
        }
        let gid = ch.guild_id?;
        let me = self.me_id()?;
        let my_roles = self.my_roles.get(&gid)?;
        // Threads follow their parent channel's overwrites.
        let ch = match ch.parent_id.filter(|_| channel_kind::is_thread(ch.kind)).and_then(|p| self.channels.get(&p)) {
            Some(parent) => parent,
            None => ch,
        };
        let mut perms = base;

        let ows = &ch.permission_overwrites;
        if ows.is_empty() {
            return Some(perms);
        }
        if let Some(o) = ows.iter().find(|o| o.id == gid && !o.is_member()) {
            perms &= !o.deny_bits();
            perms |= o.allow_bits();
        }
        let (mut allow, mut deny) = (0u64, 0u64);
        for o in ows.iter().filter(|o| !o.is_member() && o.id != gid && my_roles.contains(&o.id)) {
            allow |= o.allow_bits();
            deny |= o.deny_bits();
        }
        perms &= !deny;
        perms |= allow;
        if let Some(o) = ows.iter().find(|o| o.is_member() && o.id == me) {
            perms &= !o.deny_bits();
            perms |= o.allow_bits();
        }
        Some(perms)
    }

    // ---- lookups ----------------------------------------------------------

    pub fn channel_name(&self, id: Id) -> String {
        self.channels.get(&id).map(|c| self.label(c)).unwrap_or_else(|| "unknown".into())
    }

    pub fn channel_label(c: &Channel) -> String {
        Self::label_with(c, |u| u.display_name())
    }

    /// A channel's name as you see it: [`Self::channel_label`], with your
    /// friend nicknames in place of the names of the people in a DM or an
    /// unnamed group (Discord's channel name: the DM list, the chat header,
    /// "Message @…").
    pub fn label<'a>(&'a self, c: &'a Channel) -> String {
        Self::label_with(c, |u| self.friend_nickname(u.id).unwrap_or_else(|| u.display_name()))
    }

    fn label_with<'a>(c: &'a Channel, name: impl Fn(&'a User) -> &'a str) -> String {
        if let Some(n) = c.name.as_deref().filter(|n| !n.is_empty()) {
            return n.to_string();
        }
        let names: Vec<&str> = c.recipients.iter().map(name).collect();
        if names.is_empty() {
            crate::i18n::tr("Unnamed").into()
        } else {
            names.join(", ")
        }
    }

    /// Your private name for someone (Discord's "Friend Nickname"), shown
    /// instead of theirs in DMs, group DMs and the Friends list.
    pub fn friend_nickname(&self, user: Id) -> Option<&str> {
        self.relationships.get(&user)?.nickname.as_deref().filter(|n| !n.is_empty())
    }

    /// A DM or group DM: where friend nicknames are used.
    pub fn is_dm_channel(&self, channel: Id) -> bool {
        self.channels.get(&channel).is_some_and(|c| matches!(c.kind, channel_kind::DM | channel_kind::GROUP_DM))
    }

    /// Someone's nickname where they're seen (Discord's
    /// NicknameUtils.getNickname): their server nickname in `guild`, else,
    /// in a DM or group DM, your friend nickname for them.
    pub fn nick_in(&self, guild: Option<Id>, channel: Option<Id>, user: Id) -> Option<String> {
        if let Some(g) = guild {
            return self.members.get(&(g, user)).and_then(|m| m.nick.clone()).filter(|n| !n.is_empty());
        }
        channel.filter(|c| self.is_dm_channel(*c)).and_then(|_| self.friend_nickname(user)).map(String::from)
    }

    /// [`Self::nick_in`], else their display name (NicknameUtils.getName).
    pub fn name_in(&self, guild: Option<Id>, channel: Option<Id>, user: &User) -> String {
        self.nick_in(guild, channel, user.id).unwrap_or_else(|| user.display_name().to_string())
    }

    pub fn role_name(&self, guild: Option<Id>, role: Id) -> Option<String> {
        let g = self.guilds.get(&guild?)?;
        g.guild.roles.iter().find(|r| r.id == role).map(|r| r.name.clone())
    }

    /// Visible channel rows for a guild's sidebar, in Discord's order.
    pub fn channel_rows(&self, gid: Id) -> Vec<ChannelRow> {
        let Some(g) = self.guilds.get(&gid) else { return Vec::new() };
        let chans: Vec<&Channel> = g
            .channels
            .iter()
            .filter_map(|id| self.channels.get(id))
            // (Discord's list: no server hub, nothing it sent RustCord blanked.)
            .filter(|c| channel_kind::is_listed(c.kind) && c.flags & Channel::FLAG_OBFUSCATED == 0)
            .collect();
        // A channel's row, then the threads of it you're in.
        // (Grouped once: this runs every frame, for every channel.)
        let mut threads: HashMap<Id, Vec<&Channel>> = HashMap::new();
        for t in self.joined_threads.iter().filter_map(|id| self.channels.get(id)).filter(|t| t.guild_id == Some(gid) && !t.archived()) {
            if let Some(p) = t.parent_id {
                threads.entry(p).or_default().push(t);
            }
        }
        for list in threads.values_mut() {
            list.sort_by_key(|c| std::cmp::Reverse(c.last_message_id.unwrap_or(c.id)));
        }
        let row = |c: &Channel| {
            let mut out = vec![ChannelRow::Channel { id: c.id, name: Self::channel_label(c), kind: c.kind, parent: c.parent_id }];
            if let Some(list) = threads.get(&c.id) {
                out.extend(list.iter().enumerate().map(|(i, t)| ChannelRow::Thread {
                    id: t.id,
                    name: Self::channel_label(t),
                    category: c.parent_id,
                    last: i + 1 == list.len(),
                }));
            }
            out
        };
        // "Hide Muted Channels" (server menu).
        let hide_muted = self.hide_muted.contains(&gid);
        let chans: Vec<&Channel> = chans.into_iter().filter(|c| !(hide_muted && self.muted_channels.contains(&c.id))).collect();
        // "Show All Channels" off (Community servers): only the channels you
        // picked, or whose category you picked.
        let opt_in = self.guild_notify.get(&gid).is_some_and(|n| n.flags & GuildNotify::OPT_IN_CHANNELS_ON != 0);
        let picked = |id: Id| self.channel_flags.get(&id).is_some_and(|f| f & GuildNotify::CHANNEL_OPT_IN != 0);
        let chans: Vec<&Channel> = if opt_in {
            chans.into_iter().filter(|c| c.kind == channel_kind::GUILD_CATEGORY || picked(c.id) || c.parent_id.is_some_and(picked)).collect()
        } else {
            chans
        };
        let order = |c: &&Channel| (channel_kind::is_voice(c.kind) as u8, c.position, c.id);
        // (`can_view`, with the server-wide part worked out once for all of them.)
        let base = self.base_perms(gid);
        let can_view = |c: &Channel| base.and_then(|b| self.channel_perms_from(c, b)).is_none_or(|p| p & permissions::VIEW_CHANNEL != 0);

        let mut rows = Vec::new();
        let mut top: Vec<&Channel> = chans
            .iter()
            .copied()
            .filter(|c| c.kind != channel_kind::GUILD_CATEGORY && c.parent_id.is_none() && can_view(c))
            .collect();
        top.sort_by_key(order);
        rows.extend(top.into_iter().flat_map(&row));

        let mut cats: Vec<&Channel> = chans.iter().copied().filter(|c| c.kind == channel_kind::GUILD_CATEGORY).collect();
        cats.sort_by_key(|c| (c.position, c.id));
        for cat in cats {
            let mut children: Vec<&Channel> = chans
                .iter()
                .copied()
                .filter(|c| c.parent_id == Some(cat.id) && can_view(c))
                .collect();
            if children.is_empty() {
                continue;
            }
            children.sort_by_key(order);
            rows.push(ChannelRow::Category { id: cat.id, name: Self::channel_label(cat) });
            rows.extend(children.into_iter().flat_map(&row));
        }
        rows
    }

    /// DMs and group DMs, most recently active first.
    pub fn dm_list(&self) -> Vec<Id> {
        let mut dms: Vec<&Channel> = self
            .channels
            .values()
            .filter(|c| c.guild_id.is_none() && !c.is_message_request && matches!(c.kind, channel_kind::DM | channel_kind::GROUP_DM))
            .collect();
        dms.sort_by_key(|c| std::cmp::Reverse(c.last_message_id.unwrap_or(c.id)));
        dms.into_iter().map(|c| c.id).collect()
    }

    /// Favourited server channels you can still see (the Favourites server).
    pub fn favorite_channels(&self) -> Vec<&discord::settings_proto::Favorite> {
        self.favorites
            .channels
            .iter()
            .filter(|f| f.category || self.channels.get(&f.id).is_some_and(|c| c.guild_id.is_some() && self.can_view(c)))
            .collect()
    }

    pub fn has_favorites_server(&self) -> bool {
        self.favorites.guild_visible != Some(false) && self.favorite_channels().iter().any(|f| !f.category)
    }

    pub fn first_text_channel(&self, guild: Option<Id>) -> Option<Id> {
        if guild == Some(crate::app::FAVORITES) {
            return self
                .favorite_channels()
                .into_iter()
                .find(|f| !f.category && self.channels.get(&f.id).is_some_and(|c| channel_kind::is_text(c.kind)))
                .map(|f| f.id);
        }
        match guild {
            None => self.dm_list().first().copied(),
            Some(g) => self.channel_rows(g).into_iter().find_map(|r| match r {
                ChannelRow::Channel { id, kind, .. } if channel_kind::is_text(kind) && self.can_open_unasked(id) => Some(id),
                _ => None,
            }),
        }
    }

    // ---- read states ------------------------------------------------------

    /// New messages since you last read the channel?
    pub fn is_unread(&self, ch: Id) -> bool {
        let Some(c) = self.channels.get(&ch) else { return false };
        // (Permissions only matter for a channel without a read state.)
        let base = if self.read_states.contains_key(&ch) { None } else { c.guild_id.and_then(|g| self.base_perms(g)) };
        self.is_unread_with(c, base)
    }

    /// [`is_unread`] with the server's [`base_perms`] already known.
    fn is_unread_with(&self, c: &Channel, base: Option<u64>) -> bool {
        if !channel_kind::is_text(c.kind) || self.channel_muted(c.id) {
            return false;
        }
        // A thread you never joined isn't yours to read: as in Discord, it
        // doesn't light up its server (the list doesn't even show it).
        if channel_kind::is_thread(c.kind) && !self.joined_threads.contains(&c.id) {
            return false;
        }
        let Some(last) = c.last_message_id else { return false };
        match self.read_states.get(&c.id) {
            Some(rs) => rs.last_read.is_none_or(|r| last > r),
            // No read state at all: Discord treats DMs as read, guild channels
            // as unread (when you can see them; unknown data errs on showing).
            None => {
                c.guild_id.is_some()
                    && match base {
                        Some(b) => self.channel_perms_from(c, b).map_or(true, |p| p & permissions::VIEW_CHANNEL != 0),
                        None => true,
                    }
            }
        }
    }

    pub fn mentions(&self, ch: Id) -> u32 {
        self.read_states.get(&ch).map_or(0, |r| r.mentions)
    }

    fn guild_channel_ids(&self, gid: Id) -> impl Iterator<Item = Id> + '_ {
        self.guilds.get(&gid).into_iter().flat_map(|g| g.channels.iter().copied())
    }

    /// Drawn for every server every frame: the role scan happens once per
    /// server here, not once per channel.
    pub fn guild_unread(&self, gid: Id) -> bool {
        !self.guild_muted(gid) && self.guild_has_unread(gid)
    }

    /// Any unread channel in the server, muted server or not: what its "Mark
    /// as Read" clears (the channel list shows them even when it's muted).
    pub fn guild_has_unread(&self, gid: Id) -> bool {
        let base = self.base_perms(gid);
        self.guild_channel_ids(gid).any(|c| self.channels.get(&c).is_some_and(|c| self.is_unread_with(c, base)))
    }

    /// The server's red number, counted as Discord counts it
    /// ([`Self::countable_mentions`]).
    pub fn guild_mentions(&self, gid: Id) -> u32 {
        let base = self.base_perms(gid);
        self.guild_channel_ids(gid).filter_map(|c| self.channels.get(&c)).map(|c| self.countable_mentions(c, base)).sum()
    }

    /// Your mentions in every server and DM: the taskbar badge's number, as
    /// Discord totals it. A channel RustCord doesn't know doesn't count.
    pub fn badge_mentions(&self) -> u32 {
        let mut bases: HashMap<Id, Option<u64>> = HashMap::new();
        self.read_states
            .iter()
            .filter(|(_, r)| r.mentions > 0)
            .filter_map(|(id, _)| self.channels.get(id))
            .map(|c| {
                let base = c.guild_id.and_then(|g| *bases.entry(g).or_insert_with(|| self.base_perms(g)));
                self.countable_mentions(c, base)
            })
            .sum()
    }

    /// A channel's mentions as Discord's red numbers count them (web's
    /// GuildReadStateStore): none from a server's resource channel, or from a
    /// server channel you can't open (View Channel, and Connect for a voice
    /// channel). Muting a channel or server, and "Show All Channels", leave out
    /// only channels without mentions, so neither hides any here.
    /// (`base`: the server-wide permissions, from `base_perms`.)
    fn countable_mentions(&self, c: &Channel, base: Option<u64>) -> u32 {
        const GUILD_RESOURCE_CHANNEL: u32 = 1 << 7;
        const CONNECT: u64 = 1 << 20;
        let n = self.mentions(c.id);
        if n == 0 || c.flags & GUILD_RESOURCE_CHANNEL != 0 {
            return 0;
        }
        if c.guild_id.is_none() {
            return n;
        }
        let needed = if channel_kind::is_voice(c.kind) { permissions::VIEW_CHANNEL | CONNECT } else { permissions::VIEW_CHANNEL };
        let allowed = base.and_then(|b| self.channel_perms_from(c, b)).is_none_or(|p| p & needed == needed);
        if allowed {
            n
        } else {
            0
        }
    }

    /// Mark a channel read locally. Returns the message to ack, if it changed.
    pub fn mark_read(&mut self, ch: Id) -> Option<Id> {
        let last = self.channels.get(&ch)?.last_message_id?;
        let rs = self.read_states.entry(ch).or_default();
        if rs.last_read.is_some_and(|r| r >= last) && rs.mentions == 0 {
            return None;
        }
        rs.last_read = Some(last);
        rs.mentions = 0;
        Some(last)
    }

    /// Mark unread from `msg` (inclusive).
    pub fn mark_unread_from(&mut self, ch: Id, msg: Id) {
        let rs = self.read_states.entry(ch).or_default();
        rs.last_read = Some(Id(msg.0.saturating_sub(1)));
    }

    /// Does `m` ping you, as Discord counts it (the red badge, "Only
    /// @mentions"): every DM message, a direct @mention, and @everyone / @here
    /// or one of your roles unless the server's "Suppress …" setting is on.
    pub fn pings_me(&self, m: &Message) -> bool {
        let Some(me) = self.me_id() else { return false };
        if m.author.id == me {
            return false;
        }
        let Some(g) = m.guild_id else { return true };
        let n = self.guild_notify.get(&g);
        m.mentions.iter().any(|u| u.id == me)
            || (m.mention_everyone && !n.is_some_and(|n| n.suppress_everyone))
            || (!n.is_some_and(|n| n.suppress_roles) && self.my_roles.get(&g).is_some_and(|r| m.mention_roles.iter().any(|id| r.contains(id))))
    }

    /// Whether `m` alerts you (sound, notification), from your notification
    /// settings as Discord applies them: nothing from muted channels, categories
    /// or servers; in a server, the level from [`notify_level_for`].
    pub fn should_alert(&self, m: &Message) -> bool {
        if self.me_id().is_none_or(|me| m.author.id == me) {
            return false;
        }
        if self.channel_muted(m.channel_id) || m.guild_id.is_some_and(|g| self.guild_muted(g)) {
            return false;
        }
        if m.guild_id.is_none() {
            return true;
        }
        match self.notify_level_for(m.channel_id) {
            0 => true,
            1 => self.pings_me(m),
            _ => false,
        }
    }

    /// The notification level for `ch` (0 all messages, 1 only @mentions,
    /// 2 nothing), worked out as Discord does: the channel's own override, then
    /// its category's (a thread: its channel's, then that category's), then the
    /// server's setting, then the server's default. A thread you haven't joined
    /// alerts at most for @mentions.
    pub fn notify_level_for(&self, ch: Id) -> u8 {
        let c = self.channels.get(&ch);
        let parent = c.and_then(|c| c.parent_id);
        let grand = parent.and_then(|p| self.channels.get(&p)).and_then(|p| p.parent_id);
        let own = [Some(ch), parent, grand].into_iter().flatten().find_map(|id| self.channel_notify.get(&id).copied().filter(|n| *n <= 2));
        let g = c.and_then(|c| c.guild_id);
        let level = own
            .or_else(|| g.and_then(|g| self.notify_level.get(&g).copied().filter(|n| *n <= 2)))
            .or_else(|| g.and_then(|g| self.default_notify.get(&g).copied().filter(|n| *n <= 1)))
            .unwrap_or(1);
        let unjoined_thread = c.is_some_and(|c| channel_kind::is_thread(c.kind)) && !self.joined_threads.contains(&ch);
        if unjoined_thread {
            level.max(1)
        } else {
            level
        }
    }

    /// Is `ch` muted: by itself, through its category, or (a thread) through
    /// its channel or that channel's category? A timed mute that has run out
    /// doesn't count (Discord checks the end time itself).
    pub fn channel_muted(&self, ch: Id) -> bool {
        let muted = |id: Id| self.muted_channels.contains(&id) && !mute_ran_out(self.channel_mute_until.get(&id));
        let parent = self.channels.get(&ch).and_then(|c| c.parent_id);
        let grand = parent.and_then(|p| self.channels.get(&p)).and_then(|p| p.parent_id);
        [Some(ch), parent, grand].into_iter().flatten().any(muted)
    }

    /// Is the server muted (and not a timed mute that has run out)?
    pub fn guild_muted(&self, g: Id) -> bool {
        self.muted_guilds.contains(&g) && !mute_ran_out(self.guild_notify.get(&g).and_then(|n| n.mute_until.as_ref()))
    }

    pub fn message_ack(&mut self, v: &Value) {
        let Some(ch) = Id::from_value(&v["channel_id"]) else { return };
        let rs = self.read_states.entry(ch).or_default();
        let id = Id::from_value(&v["message_id"]);
        // Like Discord's ReadStateStore: only a manual ack ("Mark Unread",
        // here or on another device) moves the marker back. Otherwise an
        // ack's echo arriving after a newer one (RustCord's: acks go out while
        // messages keep coming) made a channel you were reading unread again.
        let manual = v["manual"].as_bool().unwrap_or(false);
        if !manual && id.is_some_and(|id| rs.last_read.is_some_and(|r| id < r)) {
            return;
        }
        rs.last_read = id.or(rs.last_read);
        rs.mentions = v["mention_count"].as_u64().unwrap_or(0) as u32;
    }

    pub fn apply_guild_settings(&mut self, s: &Value) {
        let Some(gid) = Id::from_value(&s["guild_id"]) else {
            // The private settings (no server): which DMs are pinned or muted.
            for o in s["channel_overrides"].as_array().into_iter().flatten() {
                if let Some(ch) = Id::from_value(&o["channel_id"]) {
                    if o["muted"].as_bool() == Some(true) {
                        self.muted_channels.insert(ch);
                    } else {
                        self.muted_channels.remove(&ch);
                    }
                    match o["mute_config"]["end_time"].as_str() {
                        Some(end) => self.channel_mute_until.insert(ch, end.to_string()),
                        None => self.channel_mute_until.remove(&ch),
                    };
                    let flags = o["flags"].as_u64().unwrap_or(0);
                    self.dm_flags.insert(ch, flags);
                    if flags & DM_PINNED != 0 {
                        self.pinned_dms.insert(ch);
                    } else {
                        self.pinned_dms.remove(&ch);
                    }
                }
            }
            return;
        };
        if s["muted"].as_bool() == Some(true) {
            self.muted_guilds.insert(gid);
        } else {
            self.muted_guilds.remove(&gid);
        }
        if s["hide_muted_channels"].as_bool() == Some(true) {
            self.hide_muted.insert(gid);
        } else {
            self.hide_muted.remove(&gid);
        }
        if let Some(n) = s["message_notifications"].as_u64() {
            self.notify_level.insert(gid, n as u8);
        }
        self.guild_notify.insert(
            gid,
            GuildNotify {
                suppress_everyone: s["suppress_everyone"].as_bool().unwrap_or(false),
                suppress_roles: s["suppress_roles"].as_bool().unwrap_or(false),
                highlights: s["notify_highlights"].as_u64().unwrap_or(0) as u8,
                mute_events: s["mute_scheduled_events"].as_bool().unwrap_or(false),
                mobile_push: s["mobile_push"].as_bool().unwrap_or(true),
                flags: s["flags"].as_u64().unwrap_or(0),
                mute_until: s["mute_config"]["end_time"].as_str().map(String::from),
            },
        );
        for o in s["channel_overrides"].as_array().into_iter().flatten() {
            if let Some(ch) = Id::from_value(&o["channel_id"]) {
                self.channel_flags.insert(ch, o["flags"].as_u64().unwrap_or(0));
                if o["muted"].as_bool() == Some(true) {
                    self.muted_channels.insert(ch);
                } else {
                    self.muted_channels.remove(&ch);
                }
                match o["mute_config"]["end_time"].as_str() {
                    Some(end) => self.channel_mute_until.insert(ch, end.to_string()),
                    None => self.channel_mute_until.remove(&ch),
                };
                match o["message_notifications"].as_u64() {
                    Some(n @ 0..=2) => {
                        self.channel_notify.insert(ch, n as u8);
                    }
                    _ => {
                        self.channel_notify.remove(&ch);
                    }
                }
            }
        }
    }

    // ---- member list & voice ----------------------------------------------

    /// The member list id for a guild channel.
    pub fn list_id_for(&self, channel: Id) -> Option<(Id, String)> {
        let c = self.channels.get(&channel)?;
        let gid = c.guild_id?;
        let everyone = self.guilds.get(&gid)?.guild.roles.iter().find(|r| r.id == gid).map(Role::permission_bits).unwrap_or(0);
        Some((gid, member_list_id(everyone, &c.permission_overwrites)))
    }

    /// GUILD_MEMBER_LIST_UPDATE: SYNC / INSERT / UPDATE / DELETE / INVALIDATE.
    pub fn member_list_update(&mut self, v: &Value) {
        let Some(gid) = Id::from_value(&v["guild_id"]) else { return };
        let Some(list_id) = v["id"].as_str() else { return };
        let mut fresh_presences = Vec::new();
        let list = self.member_lists.entry((gid, list_id.to_string())).or_default();
        if let Some(n) = v["member_count"].as_u64() {
            list.member_count = n as u32;
        }
        if let Some(n) = v["online_count"].as_u64() {
            list.online_count = n as u32;
        }
        if let Some(groups) = v["groups"].as_array() {
            list.group_counts = groups
                .iter()
                .filter_map(|g| {
                    let id = g["id"].as_str().map(String::from).or_else(|| Id::from_value(&g["id"]).map(|i| i.to_string()))?;
                    Some((id, g["count"].as_u64().unwrap_or(0) as u32))
                })
                .collect();
        }
        // A list has a row per member and per group heading; an index past
        // that (plus slack for counts that lag behind) is not one to grow to.
        let max_len = list.member_count as usize + list.group_counts.len() + 1024;
        let index = |v: &Value| v.as_u64().map_or(0, |n| n.min(max_len as u64) as usize);
        for op in v["ops"].as_array().into_iter().flatten() {
            match op["op"].as_str().unwrap_or("") {
                "SYNC" => {
                    let start = index(&op["range"][0]);
                    for (i, item) in op["items"].as_array().into_iter().flatten().enumerate() {
                        let idx = start + i;
                        if idx >= max_len {
                            break;
                        }
                        if list.items.len() <= idx {
                            list.items.resize(idx + 1, None);
                        }
                        list.items[idx] = parse_list_item(item);
                    }
                }
                "INSERT" => {
                    let idx = index(&op["index"]).min(list.items.len());
                    list.items.insert(idx, parse_list_item(&op["item"]));
                }
                "UPDATE" => {
                    let idx = index(&op["index"]);
                    if idx >= max_len {
                        continue;
                    }
                    if list.items.len() <= idx {
                        list.items.resize(idx + 1, None);
                    }
                    list.items[idx] = parse_list_item(&op["item"]);
                }
                "DELETE" => {
                    let idx = index(&op["index"]);
                    if idx < list.items.len() {
                        list.items.remove(idx);
                    }
                }
                "INVALIDATE" => {
                    let (a, b) = (index(&op["range"][0]), index(&op["range"][1]));
                    for slot in list.items.iter_mut().take(b.saturating_add(1)).skip(a) {
                        *slot = None;
                    }
                }
                _ => {}
            }
        }
        // Keep the shared presence/user/member caches warm from the list.
        let mut fresh_members = Vec::new();
        for item in list.items.iter().flatten() {
            if let ListItem::Member { user, presence, nick, roles, styles, .. } = item {
                fresh_presences.push((user.clone(), presence.clone()));
                fresh_members.push((user.id, MemberInfo { nick: nick.clone(), roles: roles.clone(), styles: styles.clone() }));
            }
        }
        for (u, p) in fresh_presences {
            // People RustCord already tracks get live PRESENCE_UPDATEs; the list's
            // copy is this server's view and mustn't replace theirs.
            if !self.presence_ts.contains_key(&u.id) && (p.status != "offline" || self.presences.contains_key(&u.id)) {
                self.presences.insert(u.id, p);
            }
            self.users.entry(u.id).or_insert(u);
        }
        for (uid, info) in fresh_members {
            self.members.insert((gid, uid), info);
        }
    }

    /// Remember a member object (`{user, nick, roles}`) from any event.
    pub fn remember_member(&mut self, guild: Id, m: &Value) {
        let Some(uid) = Id::from_value(&m["user"]["id"]).or_else(|| Id::from_value(&m["user_id"])) else { return };
        self.members.insert((guild, uid), MemberInfo { nick: m["nick"].as_str().map(String::from), roles: ids(&m["roles"]), styles: member_styles(m) });
    }

    /// The display name style `user` set for `guild`, when they set one.
    pub fn member_style(&self, guild: Option<Id>, user: Id) -> Option<&DisplayNameStyle> {
        self.members.get(&(guild?, user))?.styles.as_ref()
    }

    /// Authors in a server's messages RustCord has no member info for yet.
    pub fn unknown_members(&self, guild: Id, msgs: &[Message]) -> Vec<Id> {
        let mut out: Vec<Id> = msgs
            .iter()
            .filter(|m| m.member.is_none() && !m.author.bot && !self.members.contains_key(&(guild, m.author.id)))
            .map(|m| m.author.id)
            .collect();
        out.sort();
        out.dedup();
        out.retain(|u| !self.members_requested.contains(&(guild, *u)));
        out
    }

    /// The voice channel `user` is in (in servers you share), if any.
    pub fn voice_channel_of(&self, user: Id) -> Option<Id> {
        self.voice.iter().find(|(_, users)| users.contains(&user)).map(|(c, _)| *c)
    }

    /// A voice state (VOICE_STATE_UPDATE): where someone is, and their
    /// mute / deafen / stream / camera flags.
    pub fn voice_state_update(&mut self, v: &Value) {
        self.voice_state_in(Id::from_value(&v["guild_id"]), v);
    }

    /// A voice state of `guild` (READY and READY_SUPPLEMENTAL list them per
    /// server, without the server's id; `None` for a DM or group call, or to
    /// go by the channel's server). Like Discord's VoiceStateStore, it moves
    /// the person within that server only: a bot can be in a call in each
    /// server, and leaving one doesn't take it out of the others.
    pub fn voice_state_in(&mut self, guild: Option<Id>, v: &Value) {
        let Some(user) = Id::from_value(&v["user_id"]) else { return };
        let channel = Id::from_value(&v["channel_id"]);
        let guild = guild.or_else(|| channel.and_then(|c| self.channels.get(&c)).and_then(|c| c.guild_id));
        let before = match channel {
            Some(ch) => self.voice_at.insert((guild, user), ch),
            None => self.voice_at.remove(&(guild, user)),
        };
        if before != channel {
            if let Some(old) = before {
                self.leave_voice_channel(old, user);
            }
        }
        if let Some(ch) = channel {
            let list = self.voice.entry(ch).or_default();
            if !list.contains(&user) {
                list.push(user);
            }
            let flag = |k: &str| v[k].as_bool().unwrap_or(false);
            self.voice_flags.insert(
                (ch, user),
                VoiceFlags {
                    muted: flag("self_mute") || flag("mute"),
                    deafened: flag("self_deaf") || flag("deaf"),
                    server_muted: flag("mute") || flag("deaf"),
                    server_mute: flag("mute"),
                    server_deaf: flag("deaf"),
                    streaming: flag("self_stream"),
                    video: flag("self_video"),
                },
            );
        }
        let member = &v["member"];
        if let Ok(m) = User::deserialize(&member["user"]) {
            if !m.username.is_empty() {
                if let Some(g) = Id::from_value(&v["guild_id"]) {
                    let info = MemberInfo { nick: member["nick"].as_str().map(str::to_string), roles: ids(&member["roles"]), styles: member_styles(member) };
                    self.members.insert((g, m.id), info);
                }
                self.users.insert(m.id, m);
            }
        }
    }

    /// Takes `user` out of a voice channel's list, with their flags there.
    fn leave_voice_channel(&mut self, channel: Id, user: Id) {
        if let Some(list) = self.voice.get_mut(&channel) {
            list.retain(|u| *u != user);
            if list.is_empty() {
                self.voice.remove(&channel);
            }
        }
        self.voice_flags.remove(&(channel, user));
    }

    /// Mute / deafen / stream / camera flags of `user` in `channel` (all off
    /// when they aren't there).
    pub fn voice_flags_in(&self, channel: Id, user: Id) -> VoiceFlags {
        self.voice_flags.get(&(channel, user)).copied().unwrap_or_default()
    }

    /// People in voice channels of `guild` RustCord has no user / member info for.
    pub fn unknown_voice_members(&self, guild: Id) -> Vec<Id> {
        let gs = match self.guilds.get(&guild) {
            Some(gs) => gs,
            None => return Vec::new(),
        };
        let mut out: Vec<Id> = gs
            .channels
            .iter()
            .filter_map(|c| self.voice.get(c))
            .flatten()
            .copied()
            .filter(|u| (!self.users.contains_key(u) || !self.members.contains_key(&(guild, *u))) && !self.members_requested.contains(&(guild, *u)))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    // ---- presence & friends -----------------------------------------------

    /// A PRESENCE_UPDATE, or one entry of READY_SUPPLEMENTAL's presences.
    pub fn presence_update(&mut self, v: &Value) {
        if let Ok(u) = User::deserialize(&v["user"]) {
            if !u.username.is_empty() && Some(u.id) != self.me_id() {
                self.users.insert(u.id, u);
            }
        }
        self.put_presence(v);
    }

    /// Someone has a presence per shared server plus one as a friend, and
    /// they can differ (a server can hide activities). Discord shows the most
    /// recently processed copy and, on a tie, the first one it got — servers
    /// come before friends. (Checked against the web client.)
    fn put_presence(&mut self, v: &Value) {
        let Some((id, p)) = parse_presence(v) else { return };
        if Some(id) == self.me_id() {
            return;
        }
        let old = self.presence_ts.get(&id).copied();
        let ts = match v["processed_at_timestamp"].as_u64() {
            Some(ts) if old.is_some_and(|old| ts <= old) => return,
            Some(ts) => ts,
            // Unstamped: it's live, so it applies (keeping the last stamp).
            None => old.unwrap_or(0),
        };
        self.presence_ts.insert(id, ts);
        self.presences.insert(id, p);
    }

    /// `status_of`, but "mobile" when they're online only on their phone
    /// (what the status dot draws).
    pub fn dot_status(&self, user: Id) -> &str {
        match self.presences.get(&user) {
            Some(p) if Some(user) != self.me_id() && p.on_mobile() => "mobile",
            _ => self.status_of(user),
        }
    }

    pub fn status_of(&self, user: Id) -> &str {
        if Some(user) == self.me_id() {
            return if self.my_status == "invisible" { "offline" } else { &self.my_status };
        }
        self.presences.get(&user).map_or("offline", |p| p.status.as_str())
    }

    /// RELATIONSHIP_ADD / RELATIONSHIP_UPDATE. An update replaces the
    /// nickname (one it lacks is gone, as in Discord's store); the user,
    /// `since` and `user_ignored` it leaves out stay as they were.
    pub fn relationship_add(&mut self, v: &Value) {
        if let Ok(mut rel) = Relationship::deserialize(v) {
            if let Some(u) = &rel.user {
                self.users.insert(u.id, u.clone());
            }
            if let Some(old) = self.relationships.get(&rel.id) {
                if rel.user.is_none() {
                    rel.user = old.user.clone();
                }
                if v.get("since").is_none() {
                    rel.since = old.since.clone();
                }
                if v.get("user_ignored").is_none() {
                    rel.user_ignored = old.user_ignored;
                }
            }
            self.relationships.insert(rel.id, rel);
        }
    }

    pub fn relationship_remove(&mut self, v: &Value) {
        if let Some(id) = Id::from_value(&v["id"]) {
            self.relationships.remove(&id);
        }
    }

    /// The servers with someone in one of their voice channels (for the
    /// rail, which asks once a frame rather than once per server).
    pub fn guilds_in_voice(&self) -> std::collections::HashSet<Id> {
        self.voice.iter().filter(|(_, users)| !users.is_empty()).filter_map(|(c, _)| self.channels.get(c)?.guild_id).collect()
    }

    /// Who is in a server's voice and stage channels, for its rail tooltip:
    /// (on stage, in voice, streaming), channels in list order. Like
    /// Discord's tooltip, someone streaming is counted only as streaming.
    pub fn guild_voice_users(&self, guild: Id) -> GuildVoiceUsers {
        let mut channels: Vec<&Channel> = self
            .voice
            .iter()
            .filter(|(_, users)| !users.is_empty())
            .filter_map(|(c, _)| self.channels.get(c))
            .filter(|c| c.guild_id == Some(guild))
            .collect();
        channels.sort_by_key(|c| (c.position, c.id));
        let mut out = GuildVoiceUsers::default();
        for c in channels {
            for &u in self.voice.get(&c.id).into_iter().flatten() {
                if self.voice_flags_in(c.id, u).streaming {
                    out.streaming.push(u);
                } else if c.kind == channel_kind::GUILD_STAGE_VOICE {
                    out.stage.push(u);
                } else {
                    out.voice.push(u);
                }
            }
        }
        out
    }

    pub fn incoming_requests(&self) -> usize {
        self.relationships.values().filter(|r| r.kind == 3).count()
    }

    pub fn sessions_replace(&mut self, v: &Value) {
        let list = v.as_array();
        let all = list.and_then(|a| a.iter().find(|s| s["session_id"] == "all")).or_else(|| list.and_then(|a| a.first()));
        if let Some(st) = all.and_then(|s| s["status"].as_str()) {
            self.my_status = st.to_string();
        }
        self.my_activities = own_activities(list.map_or(&[][..], Vec::as_slice), self.session_id.as_deref(), self.my_status == "invisible");
    }

    /// What someone is doing; for you, `my_activities`.
    pub fn activities_of(&self, user: Id) -> &[Activity] {
        if Some(user) == self.me_id() {
            return &self.my_activities;
        }
        self.presences.get(&user).map_or(&[][..], |p| p.activities.as_slice())
    }

    // ---- messages ---------------------------------------------------------

    /// Note that `channel` is being viewed, and keep the number of channels
    /// held in memory bounded by dropping the least recently viewed ones
    /// (their newest page stays on disk). Channels with unsent messages or
    /// with MessageLogger history are kept.
    pub fn touch_messages(&mut self, channel: Id) {
        let now = Instant::now();
        self.messages.entry(channel).or_default().viewed = Some(now);
        if self.messages.len() <= MAX_LOADED_CHANNELS {
            return;
        }
        let keep = |m: &Message| m.meta.pending || m.meta.failed || m.meta.deleted || !m.meta.edit_history.is_empty();
        let mut victims: Vec<(Instant, Id)> = self
            .messages
            .iter()
            .filter(|(id, cm)| **id != channel && !cm.loading && !cm.list.iter().any(keep))
            .map(|(id, cm)| (cm.viewed.unwrap_or(now), *id))
            .collect();
        victims.sort();
        for (_, id) in victims.into_iter().take(self.messages.len() - MAX_LOADED_CHANNELS) {
            self.messages.remove(&id);
        }
    }

    pub fn message(&self, channel: Id, id: Id) -> Option<&Message> {
        let list = &self.messages.get(&channel)?.list;
        list.binary_search_by_key(&id, |m| m.id).ok().map(|i| &list[i])
    }

    pub fn message_mut(&mut self, channel: Id, id: Id) -> Option<&mut Message> {
        let list = &mut self.messages.get_mut(&channel)?.list;
        let i = list.binary_search_by_key(&id, |m| m.id).ok()?;
        Some(&mut list[i])
    }

    pub fn remove_message(&mut self, channel: Id, id: Id) {
        if let Some(cm) = self.messages.get_mut(&channel) {
            cm.list.retain(|m| m.id != id);
        }
    }

    /// Insert a live message. Ignored (returns false) if the channel's history
    /// hasn't been loaded yet, so RustCord never shows a channel with a gap.
    pub fn insert_message(&mut self, mut m: Message) -> bool {
        // Messages from channels that aren't open are dropped (and their
        // authors not remembered): on a big account that's most traffic.
        if !self.messages.get(&m.channel_id).is_some_and(|cm| cm.loaded) {
            return false;
        }
        self.keep_thread(&mut m);
        let Some(cm) = self.messages.get_mut(&m.channel_id) else { return false };
        self.users.insert(m.author.id, m.author.clone());
        // Replace RustCord's optimistic copy when the gateway echoes it back.
        if let Some(nonce) = m.nonce_string() {
            cm.list.retain(|x| !(x.meta.pending && x.nonce_string().as_deref() == Some(nonce.as_str())));
        }
        match cm.list.binary_search_by_key(&m.id, |x| x.id) {
            Ok(i) => cm.list[i] = m,
            Err(i) => cm.list.insert(i, m),
        }
        // Bounded, but today's messages always stay.
        if cm.list.len() > MAX_MESSAGES_PER_CHANNEL {
            let today = today_start_id();
            let older = cm.list.iter().take_while(|m| m.id < today).count();
            let extra = (cm.list.len() - MAX_MESSAGES_PER_CHANNEL).min(older);
            if extra > 0 {
                cm.list.drain(..extra);
                cm.has_more = true;
            }
        }
        true
    }

    /// A thread started from a message comes with it (archived ones too, which
    /// nothing else sends): keep it with the channels, for the message's
    /// thread card.
    fn keep_thread(&mut self, m: &mut Message) {
        if let Some(t) = m.thread.take() {
            self.channels.insert(t.id, *t);
        }
    }

    /// Merge a REST page (newest-first) into the cache.
    pub fn add_history(&mut self, channel: Id, before: Option<Id>, mut msgs: Vec<Message>) {
        for m in &mut msgs {
            self.users.insert(m.author.id, m.author.clone());
            self.keep_thread(m);
        }
        let cm = self.messages.entry(channel).or_default();
        // The disk-cached page is replaced by the real one (it may have
        // messages deleted since).
        if before.is_none() && cm.from_cache {
            cm.list.retain(|m| m.meta.pending);
            cm.from_cache = false;
            cm.loaded = false;
        }
        if before.is_some() || !cm.loaded {
            cm.has_more = msgs.len() >= 50;
        }
        cm.loaded = true;
        cm.loading = false;
        cm.stale = false;
        cm.error = None;
        for m in msgs {
            match cm.list.binary_search_by_key(&m.id, |x| x.id) {
                // Keep local plugin state (MessageLogger history) on refetch.
                Ok(i) => {
                    let meta = std::mem::take(&mut cm.list[i].meta);
                    cm.list[i] = m;
                    cm.list[i].meta = meta;
                }
                Err(i) => cm.list.insert(i, m),
            }
        }
    }

    /// Name colour from the highest coloured role, like Discord.
    pub fn role_color(&self, guild: Option<Id>, roles: &[Id]) -> Option<u32> {
        let g = self.guilds.get(&guild?)?;
        g.guild
            .roles
            .iter()
            .filter(|r| r.color != 0 && roles.contains(&r.id))
            .max_by_key(|r| r.position)
            .map(|r| crate::ui::custom_color(r.color))
    }

    /// Role icon (image or Unicode emoji) of the highest role that has one.
    pub fn role_icon(&self, guild: Option<Id>, roles: &[Id]) -> Option<String> {
        let g = self.guilds.get(&guild?)?;
        let role = g
            .guild
            .roles
            .iter()
            .filter(|r| roles.contains(&r.id) && (r.icon.is_some() || r.unicode_emoji.is_some()))
            .max_by_key(|r| r.position)?;
        role.icon_url()
            .or_else(|| role.unicode_emoji.as_deref().map(crate::emoji::twemoji_url))
    }

    // ---- reactions --------------------------------------------------------

    pub fn reaction_event(&mut self, event: &str, v: &Value) {
        let (Some(ch), Some(mid)) = (Id::from_value(&v["channel_id"]), Id::from_value(&v["message_id"])) else { return };
        let mine = self.me_id().is_some() && Id::from_value(&v["user_id"]) == self.me_id();
        let emoji = ReactionEmoji::deserialize(&v["emoji"]).unwrap_or_default();
        let Some(m) = self.message_mut(ch, mid) else { return };
        let pos = m.reactions.iter().position(|r| r.emoji.same(&emoji));
        match (event, pos) {
            ("MESSAGE_REACTION_ADD", Some(i)) => {
                let r = &mut m.reactions[i];
                if mine && r.me {
                    return;
                }
                r.count += 1;
                r.me |= mine;
            }
            ("MESSAGE_REACTION_ADD", None) => m.reactions.push(Reaction { count: 1, me: mine, emoji }),
            ("MESSAGE_REACTION_REMOVE", Some(i)) => {
                let r = &mut m.reactions[i];
                if mine {
                    if !r.me {
                        return;
                    }
                    r.me = false;
                }
                r.count = r.count.saturating_sub(1);
                if r.count == 0 {
                    m.reactions.remove(i);
                }
            }
            ("MESSAGE_REACTION_REMOVE_ALL", _) => m.reactions.clear(),
            ("MESSAGE_REACTION_REMOVE_EMOJI", Some(i)) => {
                m.reactions.remove(i);
            }
            _ => {}
        }
    }

    // ---- typing -----------------------------------------------------------

    pub fn typing_start(&mut self, v: &Value) {
        let (Some(ch), Some(user)) = (Id::from_value(&v["channel_id"]), Id::from_value(&v["user_id"])) else { return };
        if Some(user) == self.me_id() {
            return;
        }
        let friend_nick = self.is_dm_channel(ch).then(|| self.friend_nickname(user)).flatten();
        let name = v["member"]["nick"]
            .as_str()
            .or(friend_nick)
            .or_else(|| v["member"]["user"]["global_name"].as_str())
            .or_else(|| v["member"]["user"]["username"].as_str())
            .map(String::from)
            .or_else(|| self.users.get(&user).map(|u| u.display_name().to_string()))
            .unwrap_or_else(|| crate::i18n::tr("Someone").into());
        let list = self.typing.entry(ch).or_default();
        list.retain(|t| t.user != user);
        list.push(Typist { user, name, since: Instant::now() });
    }

    pub fn typing_stop(&mut self, channel: Id, user: Id) {
        if let Some(list) = self.typing.get_mut(&channel) {
            list.retain(|t| t.user != user);
        }
    }

    pub fn typing_names(&self, channel: Id) -> Vec<String> {
        self.typing
            .get(&channel)
            .map(|l| {
                l.iter()
                    .filter(|t| t.since.elapsed() < TYPING_TIMEOUT)
                    .map(|t| t.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rows(store: &Store, gid: Id) -> Vec<String> {
        store
            .channel_rows(gid)
            .into_iter()
            .map(|r| match r {
                ChannelRow::Category { name, .. } => format!("[{name}]"),
                ChannelRow::Channel { name, .. } => name,
                ChannelRow::Thread { name, last, .. } => format!("  {name}{}", if last { " (last)" } else { "" }),
            })
            .collect()
    }

    /// Opening a server by itself never lands in a channel you can't see:
    /// with your roles unknown, locked channels are skipped; once known, a
    /// locked channel your role is let into counts again.
    #[test]
    fn a_server_opens_in_a_channel_you_can_see() {
        let mut store = Store::default();
        store.me = Some(discord::model::User { id: Id(1), ..Default::default() });
        let view = permissions::VIEW_CHANNEL.to_string();
        let gid = store
            .upsert_guild(&json!({
                "id": "500", "name": "Server",
                "roles": [
                    { "id": "500", "name": "@everyone", "permissions": view, "position": 0 },
                    { "id": "600", "name": "Mods", "permissions": "0", "position": 1 },
                ],
                "channels": [
                    { "id": "10", "type": 0, "name": "mod-chat", "position": 0,
                      "permission_overwrites": [
                          { "id": "500", "type": 0, "allow": "0", "deny": view },
                          { "id": "600", "type": 0, "allow": view, "deny": "0" },
                      ] },
                    { "id": "11", "type": 0, "name": "general", "position": 1 },
                ],
            }))
            .unwrap();
        assert_eq!(store.first_text_channel(Some(gid)), Some(Id(11)), "roles unknown: the locked room is skipped");
        store.my_roles.insert(gid, vec![]);
        assert_eq!(store.first_text_channel(Some(gid)), Some(Id(11)));
        assert!(!store.can_open_unasked(Id(10)));
        store.my_roles.insert(gid, vec![Id(600)]);
        assert!(store.can_open_unasked(Id(10)), "a moderator may be put back in it");
    }

    /// A friend nickname names them in DMs and group DMs (channel names,
    /// authors, typing) and never in a server, where the server nickname rules.
    #[test]
    fn friend_nicknames_show_only_in_dms() {
        let mut store = Store::default();
        store.me = Some(discord::model::User { id: Id(1), ..Default::default() });
        store.relationship_add(&json!({ "id": "2", "type": 1, "nickname": "Bestie", "user": { "id": "2", "username": "pat", "global_name": "Pat" } }));
        store.relationship_add(&json!({ "id": "3", "type": 1, "nickname": null, "user": { "id": "3", "username": "sam" } }));
        store.add_private_channel(&json!({ "id": "100", "type": 1, "recipient_ids": ["2"] }));
        store.add_private_channel(&json!({ "id": "101", "type": 3, "recipient_ids": ["2", "3"] }));
        let gid = store
            .upsert_guild(&json!({ "id": "500", "name": "Server", "channels": [{ "id": "10", "type": 0, "name": "general", "position": 0 }] }))
            .unwrap();
        let pat = store.users[&Id(2)].clone();

        assert_eq!(store.channel_name(Id(100)), "Bestie");
        assert_eq!(store.channel_name(Id(101)), "Bestie, sam");
        assert_eq!(Store::channel_label(&store.channels[&Id(100)]), "Pat", "the plain label ignores nicknames");
        assert_eq!(store.name_in(None, Some(Id(100)), &pat), "Bestie");
        assert_eq!(store.name_in(Some(gid), Some(Id(10)), &pat), "Pat", "not in a server");
        store.typing_start(&json!({ "channel_id": "100", "user_id": "2" }));
        store.typing_start(&json!({ "channel_id": "10", "user_id": "2", "member": { "user": { "id": "2", "username": "pat", "global_name": "Pat" } } }));
        assert_eq!(store.typing_names(Id(100)), ["Bestie"]);
        assert_eq!(store.typing_names(Id(10)), ["Pat"]);

        // RELATIONSHIP_UPDATE carries no user: the nickname goes, the user stays.
        store.relationship_add(&json!({ "id": "2", "type": 1, "nickname": null }));
        assert_eq!(store.channel_name(Id(100)), "Pat");
        assert!(store.relationships[&Id(2)].user.is_some());
    }

    /// "Add Reaction" follows Discord's rule: DMs yes (not Discord's system
    /// DM), server channels with Add Reactions, archived threads only when
    /// they could be unarchived, media posts never.
    #[test]
    fn reactions_follow_the_permission() {
        let mut store = Store::default();
        store.me = Some(discord::model::User { id: Id(1), ..Default::default() });
        let everyone = (permissions::VIEW_CHANNEL | permissions::SEND_MESSAGES | (1 << 6) | (1 << 38)).to_string();
        let gid = store
            .upsert_guild(&json!({
                "id": "500", "name": "Server",
                "roles": [{ "id": "500", "name": "@everyone", "permissions": everyone, "position": 0 }],
                "channels": [
                    { "id": "10", "type": 0, "name": "general", "position": 0 },
                    { "id": "11", "type": 0, "name": "no-reactions", "position": 1,
                      "permission_overwrites": [{ "id": "500", "type": 0, "allow": "0", "deny": "64" }] },
                ],
            }))
            .unwrap();
        store.my_roles.insert(gid, vec![]);
        for (id, kind, archived, locked) in [(20, 11, false, false), (21, 11, true, false), (22, 11, true, true), (23, 19, false, false)] {
            store.upsert_channel(&json!({ "id": id.to_string(), "type": kind, "guild_id": "500", "parent_id": "10", "name": "thread",
                                          "thread_metadata": { "archived": archived, "locked": locked } }));
        }
        store.add_private_channel(&json!({ "id": "100", "type": 1, "recipients": [{ "id": "2", "username": "pat" }] }));
        store.add_private_channel(&json!({ "id": "101", "type": 1, "recipients": [{ "id": "3", "username": "Discord", "system": true }] }));
        let can = |id: u64| store.can_add_reactions(&store.channels[&Id(id)]);
        assert!(can(10));
        assert!(!can(11), "Add Reactions denied");
        assert!(can(20) && can(21), "open, or archived but could be reopened");
        assert!(!can(22), "archived and locked");
        assert!(!can(23), "media post");
        assert!(can(100));
        assert!(!can(101), "Discord's system DM");
    }

    /// A server's tag comes in its READY `properties.profile` and goes away
    /// on a GUILD_UPDATE with `profile: null`; it needs the GUILD_TAGS feature.
    #[test]
    fn server_tag_follows_the_guild_object() {
        let mut store = Store::default();
        let gid = store
            .upsert_guild(&json!({
                "id": "500",
                "properties": { "name": "Server", "features": ["GUILD_TAGS"], "profile": { "tag": "SOL", "badge": "abc" } },
            }))
            .unwrap();
        let tag = store.guilds[&gid].guild.tag().map(|(t, b)| (t.to_string(), b));
        assert_eq!(tag, Some(("SOL".into(), Some("https://cdn.discordapp.com/guild-tag-badges/500/abc.png?size=32".into()))));
        store.guild_update(&json!({ "id": "500", "features": [] }));
        assert!(store.guilds[&gid].guild.tag().is_none());
        store.guild_update(&json!({ "id": "500", "features": ["GUILD_TAGS"], "profile": null }));
        assert!(store.guilds[&gid].guild.tag().is_none());
    }

    /// Discord's channel list leaves out the server hub (type 20), channels
    /// sent blanked, and kinds it doesn't know; joined threads sit under
    /// their channel, archived ones don't.
    #[test]
    fn channel_list_matches_discord() {
        let mut store = Store::default();
        let gid = store
            .upsert_guild(&json!({
                "id": "500", "name": "Server",
                "channels": [
                    { "id": "10", "type": 20, "name": "server-hub", "position": 0, "flags": 0 },
                    { "id": "11", "type": 0, "name": "general", "position": 1 },
                    { "id": "12", "type": 15, "name": "help", "position": 2, "available_tags": null, "flags": null },
                    { "id": "13", "type": 0, "name": "___hidden___", "position": 3, "flags": 131072 },
                    { "id": "14", "type": 99, "name": "from-the-future", "position": 4 },
                ],
                "threads": [
                    { "id": "20", "type": 11, "name": "older", "parent_id": "11", "last_message_id": "30", "member": {} },
                    { "id": "21", "type": 11, "name": "newer", "parent_id": "11", "last_message_id": "40", "member": {} },
                    { "id": "22", "type": 11, "name": "archived", "parent_id": "11", "member": {}, "thread_metadata": { "archived": true } },
                    { "id": "23", "type": 11, "name": "a post", "parent_id": "12", "member": {} },
                ],
            }))
            .unwrap();
        assert_eq!(rows(&store, gid), ["general", "  newer", "  older (last)", "help", "  a post (last)"]);
        assert_eq!(store.first_text_channel(Some(gid)), Some(Id(11)));
        assert!(!store.can_open(Id(10)), "the server hub can't be opened");
        assert!(store.can_open(Id(12)) && store.can_open(Id(20)));

        // Leaving a thread, or its deletion, takes it off the list.
        store.me = Some(User { id: Id(7), ..Default::default() });
        store.thread_members_update(&json!({ "id": "21", "guild_id": "500", "removed_member_ids": ["7"] }));
        store.remove_channel_by_id(Id(23));
        assert_eq!(rows(&store, gid), ["general", "  older (last)", "help"]);
        store.thread_list_sync(&json!({ "guild_id": "500", "threads": [{ "id": "24", "type": 11, "name": "synced", "parent_id": "12" }], "members": [{ "id": "24", "user_id": "7" }] }));
        assert_eq!(rows(&store, gid), ["general", "  older (last)", "help", "  synced (last)"]);
    }

    /// READY's threads say which ones you're in (`member`), as Discord's
    /// JoinedThreadsStore reads them on CONNECTION_OPEN; the rest of READY
    /// (server settings included) mustn't drop them, and the next READY
    /// starts over.
    #[test]
    fn threads_you_are_in_from_ready_stay_listed() {
        let ready = |member: bool| {
            let mut joined = json!({ "id": "20", "type": 11, "name": "added by a bot", "parent_id": "11" });
            if member {
                joined["member"] = json!({ "flags": 1, "muted": false, "join_timestamp": "2026-12-06T05:00:00+00:00" });
            }
            json!({
                "user": { "id": "1", "username": "me" },
                "guilds": [{
                    "id": "500", "properties": { "name": "S" }, "roles": [],
                    "channels": [{ "id": "11", "type": 0, "name": "general", "position": 0 }],
                    "threads": [joined, { "id": "21", "type": 11, "name": "not yours", "parent_id": "11" }],
                }],
                "user_guild_settings": { "version": 1, "partial": false, "entries": [{ "guild_id": "500", "muted": false }] },
            })
        };
        let mut store = Store::default();
        store.load_ready(&ready(true));
        assert!(store.joined_threads.contains(&Id(20)) && !store.joined_threads.contains(&Id(21)));
        assert_eq!(rows(&store, Id(500)), ["general", "  added by a bot (last)"]);
        store.load_ready(&ready(false));
        assert!(store.joined_threads.is_empty(), "a new READY replaces the old memberships");
        assert_eq!(rows(&store, Id(500)), ["general"]);
    }

    /// Your own activities come from your sessions, as in Discord web (no
    /// presence update is sent about yourself): what this session shares,
    /// then the other active session's (its custom status aside), one game.
    #[test]
    fn your_own_activities_come_from_your_sessions() {
        let mut store = Store::default();
        let game = |id: &str, name: &str| json!({ "type": 0, "name": name, "application_id": id });
        let custom = json!({ "type": 4, "name": "Custom Status", "state": "hi" });
        let spotify = json!({ "type": 2, "name": "Spotify", "details": "Song" });
        store.load_ready(&json!({
            "user": { "id": "1", "username": "me" },
            "session_id": "mine",
            "sessions": [
                { "session_id": "all", "status": "online", "activities": [game("9", "Everything")] },
                { "session_id": "mine", "status": "online", "activities": [custom.clone(), spotify.clone()] },
            ],
        }));
        let names = |store: &Store| store.activities_of(Id(1)).iter().map(|a| a.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&store), ["Custom Status", "Spotify"], "not the combined \"all\" session");

        // The desktop app plays a game; RustCord's own Rich Presence has one too.
        store.sessions_replace(&json!([
            { "session_id": "all", "status": "dnd", "activities": [] },
            { "session_id": "mine", "status": "dnd", "activities": [custom.clone(), game("7", "Mine"), spotify.clone()] },
            { "session_id": "phone", "status": "dnd", "activities": [] },
            { "session_id": "desktop", "status": "dnd", "active": true, "activities": [{ "type": 4, "name": "Custom Status", "state": "other" }, game("8", "Theirs"), spotify] },
        ]));
        assert_eq!(names(&store), ["Custom Status", "Mine", "Spotify"], "one game, the same song once, their custom status left out");

        // Invisible: only the other session's.
        store.sessions_replace(&json!([
            { "session_id": "all", "status": "invisible" },
            { "session_id": "mine", "status": "invisible", "activities": [game("7", "Mine")] },
            { "session_id": "desktop", "status": "invisible", "active": true, "activities": [game("8", "Theirs")] },
        ]));
        assert_eq!(names(&store), ["Theirs"]);
        store.sessions_replace(&json!([{ "session_id": "all", "status": "online" }]));
        assert!(store.activities_of(Id(1)).is_empty(), "the game ended");
        assert!(store.activities_of(Id(2)).is_empty());
    }

    /// Discord's crown rule: the owner has it unless a role with
    /// Administrator is displayed separately, even one nobody has.
    #[test]
    fn the_owner_loses_the_crown_to_a_hoisted_admin_role() {
        let crowned = |roles: serde_json::Value| {
            let mut store = Store::default();
            store.load_ready(&json!({
                "user": { "id": "1", "username": "me" },
                "guilds": [{ "id": "500", "properties": { "name": "S", "owner_id": "2" }, "roles": roles, "channels": [] }],
            }));
            store.crowned_owner(Id(500))
        };
        let admin = (1u64 << 3).to_string();
        assert_eq!(crowned(json!([])), Some(Id(2)));
        assert_eq!(crowned(json!([{ "id": "7", "name": "Mods", "hoist": true, "permissions": "8192" }])), Some(Id(2)), "hoisted, not admin");
        assert_eq!(crowned(json!([{ "id": "7", "name": "Admin", "hoist": false, "permissions": admin }])), Some(Id(2)), "admin, not hoisted");
        assert_eq!(crowned(json!([{ "id": "7", "name": "Admin", "hoist": true, "permissions": admin }])), None);
    }

    /// The compact READY (IDENTIFY with capabilities): everyone once in
    /// `users` and named by ID elsewhere, your own members in `merged_members`,
    /// a server's details under `properties`, read states that aren't
    /// channels, and no settings but the account's own (already in `folders`).
    #[test]
    fn the_compact_ready_loads_like_the_classic_one() {
        let mut store = Store::default();
        store.folders = vec![discord::settings_proto::Folder { guild_ids: vec![Id(600)], ..Default::default() }];
        let third = json!({ "id": "700", "properties": { "name": "Third" }, "roles": [], "channels": [] });
        store.load_ready(&json!({
            "user": { "id": "1", "username": "me" },
            "users": [{ "id": "2", "username": "friend" }, { "id": "3", "username": "stranger" }],
            "guilds": [
                { "id": "500", "properties": { "name": "First", "owner_id": "2" }, "roles": [], "channels": [{ "id": "10", "type": 0, "name": "general" }] },
                { "id": "600", "properties": { "name": "Second" }, "roles": [], "channels": [] },
                third,
            ],
            "merged_members": [[{ "user_id": "1", "roles": ["700"] }], [{ "user_id": "1", "roles": [] }], []],
            "private_channels": [{ "id": "20", "type": 1, "recipient_ids": ["2"] }],
            "relationships": [{ "id": "2", "type": 1, "user_id": "2" }],
            "read_state": { "version": 3, "partial": false, "entries": [
                { "id": "10", "read_state_type": 0, "last_message_id": "99", "mention_count": 2 },
                // A server's events: not a channel.
                { "id": "500", "read_state_type": 1, "last_acked_id": 0, "badge_count": 4 },
            ] },
            "user_guild_settings": { "version": 1, "partial": false, "entries": [{ "guild_id": "600", "muted": true }] },
        }));
        assert_eq!(store.guild_order, [Id(700), Id(500), Id(600)], "servers in no folder on top (the last listed first), then the folders'");
        assert_eq!(store.guilds[&Id(500)].guild.name, "First");
        assert_eq!(store.guilds[&Id(500)].guild.owner_id, Some(Id(2)));
        assert_eq!(store.my_roles[&Id(500)], [Id(700)]);
        assert_eq!(store.channels[&Id(20)].recipients[0].username, "friend");
        assert_eq!(store.relationships[&Id(2)].user.as_ref().map(|u| u.username.as_str()), Some("friend"));
        assert_eq!(store.read_states[&Id(10)].mentions, 2);
        assert!(!store.read_states.contains_key(&Id(500)));
        assert!(store.muted_guilds.contains(&Id(600)));
    }

    /// PASSIVE_UPDATE_V2 carries a closed server's news in one event.
    #[test]
    fn a_passive_update_moves_unread_marks_and_voice() {
        let mut store = Store::default();
        store.upsert_guild(&json!({ "id": "500", "name": "S", "channels": [
            { "id": "10", "type": 0, "name": "general", "last_message_id": "5" },
            { "id": "11", "type": 2, "name": "Voice" },
        ] }));
        store.upsert_guild(&json!({ "id": "600", "name": "T", "channels": [{ "id": "12", "type": 2, "name": "Voice" }] }));
        store.voice_state_update(&json!({ "user_id": "2", "channel_id": "11" }));
        store.voice_state_update(&json!({ "user_id": "3", "channel_id": "12" }));
        store.passive_update(&json!({
            "guild_id": "500",
            "updated_channels": [{ "id": "10", "last_message_id": "9" }],
            "updated_voice_states": [{ "user_id": "4", "channel_id": "11", "self_mute": true }],
            // 3 is in the other server's call, which this event isn't about.
            "removed_voice_states": ["2", "3"],
            "updated_members": [{ "user": { "id": "4", "username": "four" }, "nick": "Four", "roles": [] }],
        }));
        assert_eq!(store.channels[&Id(10)].last_message_id, Some(Id(9)));
        assert_eq!(store.voice[&Id(11)], [Id(4)]);
        assert_eq!(store.voice[&Id(12)], [Id(3)]);
        assert!(store.voice_flags_in(Id(11), Id(4)).muted);
        assert!(!store.voice_flags.contains_key(&(Id(11), Id(2))) && store.voice_flags.contains_key(&(Id(12), Id(3))));
        assert_eq!(store.members[&(Id(500), Id(4))].nick.as_deref(), Some("Four"));
        assert_eq!(store.users[&Id(4)].username, "four");
    }

    /// A bot can be in a call in every server at once, as Discord keeps one
    /// voice state per server: each server's call lists it with its own
    /// flags, and it leaving one server's call leaves the others alone.
    #[test]
    fn a_bot_is_in_a_call_in_each_server() {
        let mut store = Store::default();
        store.upsert_guild(&json!({ "id": "500", "name": "S", "channels": [{ "id": "11", "type": 2, "name": "Lofi" }] }));
        store.upsert_guild(&json!({ "id": "600", "name": "T", "channels": [
            { "id": "12", "type": 2, "name": "Music" },
            { "id": "13", "type": 2, "name": "Chill" },
        ] }));
        // READY_SUPPLEMENTAL: per server, without the server's id.
        store.voice_state_in(Some(Id(500)), &json!({ "user_id": "7", "channel_id": "11", "self_deaf": true }));
        store.voice_state_in(Some(Id(600)), &json!({ "user_id": "7", "channel_id": "12", "mute": true }));
        assert_eq!(store.voice[&Id(11)], [Id(7)]);
        assert_eq!(store.voice[&Id(12)], [Id(7)]);
        assert!(store.voice_flags_in(Id(11), Id(7)).deafened && !store.voice_flags_in(Id(11), Id(7)).server_mute);
        assert!(store.voice_flags_in(Id(12), Id(7)).server_mute && !store.voice_flags_in(Id(12), Id(7)).deafened);

        // Moving within a server moves it there only.
        store.voice_state_update(&json!({ "guild_id": "600", "user_id": "7", "channel_id": "13" }));
        assert!(!store.voice.contains_key(&Id(12)) && !store.voice_flags.contains_key(&(Id(12), Id(7))));
        assert_eq!(store.voice[&Id(13)], [Id(7)]);
        assert_eq!(store.voice[&Id(11)], [Id(7)]);

        // Leaving one server's call.
        store.voice_state_update(&json!({ "guild_id": "600", "user_id": "7", "channel_id": null }));
        assert!(!store.voice.contains_key(&Id(13)));
        assert_eq!(store.voice[&Id(11)], [Id(7)]);
        assert!(store.voice_flags_in(Id(11), Id(7)).deafened);

        // And the other one, in a passive update.
        store.passive_update(&json!({ "guild_id": "500", "removed_voice_states": ["7"] }));
        assert!(store.voice.is_empty() && store.voice_flags.is_empty());
    }

    /// A thread you never joined doesn't light up its server; one you're in does.
    #[test]
    fn only_joined_threads_make_a_server_unread() {
        let mut store = Store::default();
        store.upsert_guild(&json!({ "id": "500", "name": "S",
            "channels": [{ "id": "10", "type": 0, "name": "general", "last_message_id": "5" }],
            "threads": [{ "id": "20", "type": 11, "name": "t", "parent_id": "10", "last_message_id": "9" }],
        }));
        store.read_states.insert(Id(10), ReadState { last_read: Some(Id(5)), mentions: 0 });
        assert!(!store.guild_unread(Id(500)));
        store.upsert_channel(&json!({ "id": "20", "type": 11, "name": "t", "guild_id": "500", "parent_id": "10", "last_message_id": "9", "member": {} }));
        assert!(store.guild_unread(Id(500)));
    }

    /// Notification settings decide alerts as in Discord: the channel's level,
    /// else its category's, else the server's (then its default); Suppress
    /// @everyone stops those pings; a muted category mutes its channels, a timed
    /// mute that ran out doesn't count, and a DM muted in Discord stays quiet.
    #[test]
    fn notification_settings_decide_alerts_like_discord() {
        let mut store = Store::default();
        store.me = Some(User { id: Id(1), ..Default::default() });
        store.upsert_guild(&json!({ "id": "500", "name": "S", "default_message_notifications": 1, "channels": [
            { "id": "30", "type": 4, "name": "cat" },
            { "id": "10", "type": 0, "name": "a", "parent_id": "30" },
            { "id": "11", "type": 0, "name": "b" },
        ] }));
        let msg = |ch: &str, everyone: bool, mention_me: bool| {
            Message::deserialize(&json!({
                "id": "99", "channel_id": ch, "guild_id": if ch == "40" { Value::Null } else { json!("500") },
                "author": { "id": "2", "username": "a" }, "content": "hi", "timestamp": "2026-01-01T00:00:00+00:00",
                "mention_everyone": everyone, "mentions": if mention_me { json!([{ "id": "1", "username": "me" }]) } else { json!([]) },
            }))
            .unwrap()
        };
        // The server's default: only @mentions.
        assert!(!store.should_alert(&msg("11", false, false)));
        assert!(store.should_alert(&msg("11", false, true)));
        // "All Messages" on the category reaches its channel, not the other one.
        store.apply_guild_settings(&json!({ "guild_id": "500", "message_notifications": 3, "channel_overrides": [{ "channel_id": "30", "message_notifications": 0 }] }));
        assert!(store.should_alert(&msg("10", false, false)));
        assert!(!store.should_alert(&msg("11", false, false)));
        // @everyone pings until the server suppresses it.
        assert!(store.should_alert(&msg("11", true, false)));
        store.apply_guild_settings(&json!({ "guild_id": "500", "suppress_everyone": true, "channel_overrides": [] }));
        assert!(!store.pings_me(&msg("11", true, false)) && !store.should_alert(&msg("11", true, false)));
        // A muted category mutes its channel; once its timed mute has run out, it doesn't.
        store.apply_guild_settings(&json!({ "guild_id": "500", "channel_overrides": [{ "channel_id": "30", "muted": true, "mute_config": { "end_time": "2999-01-01T00:00:00+00:00" } }] }));
        assert!(store.channel_muted(Id(10)) && !store.should_alert(&msg("10", false, true)));
        store.apply_guild_settings(&json!({ "guild_id": "500", "channel_overrides": [{ "channel_id": "30", "muted": true, "mute_config": { "end_time": "2000-01-01T00:00:00+00:00" } }] }));
        assert!(!store.channel_muted(Id(10)));
        // A DM muted in Discord's private settings doesn't alert.
        store.apply_guild_settings(&json!({ "guild_id": null, "channel_overrides": [{ "channel_id": "40", "muted": true }] }));
        assert!(!store.should_alert(&msg("40", false, false)));
    }

    /// A muted server shows no unread dot, yet its unread channels can be marked read.
    #[test]
    fn a_muted_server_can_still_be_marked_read() {
        let mut store = Store::default();
        store.upsert_guild(&json!({ "id": "500", "name": "S",
            "channels": [{ "id": "10", "type": 0, "name": "general", "last_message_id": "9" }],
        }));
        store.read_states.insert(Id(10), ReadState { last_read: Some(Id(5)), mentions: 0 });
        store.apply_guild_settings(&json!({ "guild_id": "500", "muted": true, "channel_overrides": [] }));
        assert!(!store.guild_unread(Id(500)));
        assert!(store.guild_has_unread(Id(500)));
    }

    /// A burst of reactions sent as one event counts each person once.
    #[test]
    fn reactions_sent_together_are_each_counted() {
        let mut store = Store::default();
        store.me = Some(User { id: Id(1), ..Default::default() });
        let message = json!({ "id": "30", "channel_id": "10", "author": { "id": "2", "username": "a" }, "content": "hi", "timestamp": "2026-01-01T00:00:00+00:00" });
        store.messages.entry(Id(10)).or_default().loaded = true;
        store.insert_message(Message::deserialize(&message).unwrap());
        store.add_many("MESSAGE_REACTION_ADD_MANY", &json!({
            "channel_id": "10", "message_id": "30",
            "reactions": [{ "users": ["1", "2", "3"], "emoji": { "id": null, "name": "+1" } }, { "users": ["2"], "emoji": { "id": "77", "name": "wave" } }],
        }));
        let reactions = &store.message(Id(10), Id(30)).unwrap().reactions;
        assert_eq!(reactions.iter().map(|r| (r.count, r.me)).collect::<Vec<_>>(), [(3, true), (1, false)]);
    }

    /// An ack's late echo doesn't make a channel you've read unread again;
    /// a manual one ("Mark Unread") still moves the marker back.
    #[test]
    fn late_ack_echo_keeps_channel_read() {
        let mut store = Store::default();
        let ch = Id(11);
        store.message_ack(&json!({ "channel_id": "11", "message_id": "50", "mention_count": 0 }));
        store.message_ack(&json!({ "channel_id": "11", "message_id": "40", "mention_count": 2 }));
        assert_eq!(store.read_states[&ch].last_read, Some(Id(50)));
        assert_eq!(store.read_states[&ch].mentions, 0);
        store.message_ack(&json!({ "channel_id": "11", "message_id": "60", "mention_count": 0 }));
        assert_eq!(store.read_states[&ch].last_read, Some(Id(60)));
        store.message_ack(&json!({ "channel_id": "11", "message_id": "30", "mention_count": 1, "manual": true }));
        assert_eq!(store.read_states[&ch].last_read, Some(Id(30)));
        assert_eq!(store.read_states[&ch].mentions, 1);
    }

    #[test]
    fn leaving_group_dm_removes_channel_and_state() {
        let mut store = Store::default();
        store.me = Some(User { id: Id(1), ..Default::default() });
        store.add_private_channel(&json!({
            "id": "30", "type": 1, "last_message_id": "100",
            "recipients": [{ "id": "2", "username": "ferris" }]
        }));
        store.add_private_channel(&json!({
            "id": "31", "type": 3, "name": "crab rave", "last_message_id": "200",
            "recipients": [{ "id": "2", "username": "ferris" }, { "id": "3", "username": "corro" }]
        }));
        let group = Id(31);
        store.pinned_dms.insert(group);
        store.dm_flags.insert(group, DM_PINNED);
        store.messages.entry(group).or_default().loaded = true;
        store.message_ack(&json!({ "channel_id": "31", "message_id": "150", "mention_count": 2, "manual": true }));
        store.typing_start(&json!({ "channel_id": "31", "user_id": "2" }));
        store.voice_state_update(&json!({ "user_id": "2", "channel_id": "31" }));

        assert_eq!(store.dm_list(), [Id(31), Id(30)]);
        store.remove_channel_by_id(group);
        assert!(!store.channels.contains_key(&group));
        assert_eq!(store.dm_list(), [Id(30)]);
        assert!(!store.pinned_dms.contains(&group));
        assert!(!store.dm_flags.contains_key(&group));
        assert!(!store.messages.contains_key(&group));
        assert!(!store.read_states.contains_key(&group));
        assert!(!store.typing.contains_key(&group));
        assert!(!store.voice.contains_key(&group));

        // Idempotent if CHANNEL_DELETE arrives after local removal.
        store.remove_channel_by_id(Id(31));
        assert_eq!(store.dm_list(), [Id(30)]);
    }

    /// The red numbers count mentions the way Discord's do: not from a channel
    /// you can't open (a voice channel needs Connect too), a server's resource
    /// channel, or one RustCord doesn't know; DMs too. Muting and "Show All
    /// Channels" hide none.
    #[test]
    fn badges_count_mentions_like_discord() {
        let mut store = Store::default();
        let (view, connect) = (permissions::VIEW_CHANNEL, 1u64 << 20);
        store.load_ready(&json!({
            "user": { "id": "1", "username": "me" },
            "users": [{ "id": "2", "username": "friend" }],
            "guilds": [{ "id": "500", "properties": { "name": "S", "owner_id": "2" }, "roles": [{ "id": "500", "name": "@everyone", "permissions": (view | connect).to_string(), "position": 0 }], "channels": [
                { "id": "10", "type": 0, "name": "general" },
                { "id": "11", "type": 0, "name": "staff", "permission_overwrites": [{ "id": "500", "type": 0, "allow": "0", "deny": view.to_string() }] },
                { "id": "12", "type": 2, "name": "locked-voice", "permission_overwrites": [{ "id": "500", "type": 0, "allow": "0", "deny": connect.to_string() }] },
                { "id": "13", "type": 2, "name": "voice" },
                { "id": "14", "type": 0, "name": "rules", "flags": 128 },
                { "id": "15", "type": 0, "name": "muted" },
            ] }],
            "merged_members": [[{ "user_id": "1", "roles": [] }]],
            "private_channels": [{ "id": "20", "type": 1, "recipient_ids": ["2"] }],
            "read_state": { "version": 3, "partial": false, "entries": [
                { "id": "10", "read_state_type": 0, "last_message_id": "9", "mention_count": 1 },
                { "id": "11", "read_state_type": 0, "last_message_id": "9", "mention_count": 3 },
                { "id": "12", "read_state_type": 0, "last_message_id": "9", "mention_count": 4 },
                { "id": "13", "read_state_type": 0, "last_message_id": "9", "mention_count": 1 },
                { "id": "14", "read_state_type": 0, "last_message_id": "9", "mention_count": 6 },
                { "id": "15", "read_state_type": 0, "last_message_id": "9", "mention_count": 2 },
                { "id": "20", "read_state_type": 0, "last_message_id": "9", "mention_count": 2 },
                { "id": "30", "read_state_type": 0, "last_message_id": "9", "mention_count": 5 },
            ] },
            "user_guild_settings": { "version": 1, "partial": false, "entries": [{
                "guild_id": "500", "muted": true, "flags": GuildNotify::OPT_IN_CHANNELS_ON,
                "channel_overrides": [{ "channel_id": "15", "muted": true }],
            }] },
        }));
        assert_eq!(store.guild_mentions(Id(500)), 4, "general 1, voice 1, the muted channel's 2");
        assert_eq!(store.badge_mentions(), 6, "the server's 4 and the DM's 2");
    }
}
