// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Godwit contributors
//! Account rail, room lists, directory and quick-switcher rows.

use super::*;
use crate::ui::FolderIcon;

/// What a rail row is.
#[derive(Clone, Debug, PartialEq)]
pub enum RailRow {
    Account(AccountId),
    Server(ServerId),
    /// A folder's own tile (account, folder id).
    Folder(AccountId, Arc<str>),
    /// A kept sign-in still connecting (see `NetworkAccount::connecting`).
    Pending(godwit_core::network::Network),
    /// An account its network signed out: sign in again (its network, and
    /// its key in `Settings::sign_in_needed`).
    SignIn(godwit_core::network::Network, String),
}

/// Home's selectable row may stand for a notes room that has not been
/// created by its network yet.
pub const NOTES_PLACEHOLDER: &str = "__godwit_notes_placeholder__";

/// The accounts in the user's rail order; the rest after, as they signed in.
pub fn ordered_accounts<'a>(state: &'a AppState, order: &[String]) -> Vec<&'a godwit_core::application::Account> {
    let mut accounts: Vec<_> = state.accounts.iter().collect();
    accounts.sort_by_key(|a| {
        order
            .iter()
            .position(|k| *k == crate::settings::account_key(&a.id))
            .unwrap_or(usize::MAX)
    });
    accounts
}

/// An account's servers in the user's order first; the rest after, as their
/// network keeps them. Every server is here, folders or not.
pub fn ordered_servers<'a>(state: &'a AppState, account: &AccountId, order: &[String]) -> Vec<&'a Arc<Server>> {
    let mut servers: Vec<&Arc<Server>> = state.servers.iter().filter(|s| s.id.account == *account).collect();
    servers.sort_by_key(|s| {
        order
            .iter()
            .position(|k| *k == crate::settings::server_key(&s.id))
            .unwrap_or(usize::MAX)
    });
    servers
}

/// The saved order of `account`'s servers after dragging rail row `row` by
/// `steps` rows (up negative), or to the very top when `top`. Every server
/// keeps its key, including those hidden in a closed folder. The drop lands
/// on the server (or, for a folder tile, on its near or far member) at the
/// target row. Servers in a folder aren't moved: folder editing isn't built.
pub fn reordered(all: &[&Arc<Server>], rows: &[RailRow], row: usize, steps: i64, top: bool) -> Option<Vec<String>> {
    let RailRow::Server(id) = rows.get(row)? else {
        return None;
    };
    let moved = all.iter().position(|s| s.id == *id)?;
    if all[moved].folder.is_some() {
        return None;
    }
    let to = if top {
        0
    } else {
        let last = i64::try_from(rows.len()).ok()? - 1;
        let target = usize::try_from((i64::try_from(row).ok()? + steps).clamp(0, last)).ok()?;
        match rows.get(target)? {
            RailRow::Server(s) if s.account == id.account => all.iter().position(|a| a.id == *s)?,
            RailRow::Folder(a, f) if *a == id.account => {
                let mut members = all
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.folder.as_ref().is_some_and(|x| x.id == *f))
                    .map(|(i, _)| i);
                if steps > 0 {
                    members.next_back()?
                } else {
                    members.next()?
                }
            }
            _ => return None,
        }
    };
    if to == moved {
        return None;
    }
    let mut keys: Vec<String> = all.iter().map(|s| crate::settings::server_key(&s.id)).collect();
    let key = keys.remove(moved);
    keys.insert(to, key);
    Some(keys)
}

/// The rail: each account's avatar heading its servers (the multi-account
/// layout "A"). An account's own unread badge only shows with several
/// accounts; with one, Home already says it.
#[allow(clippy::too_many_arguments)] // The rail's inputs, each kept by a different owner.
pub fn servers(
    state: &AppState,
    images: &mut Images,
    collapsed: &HashSet<AccountId>,
    open_folders: &HashSet<(AccountId, Arc<str>)>,
    order: &[String],
    account_order: &[String],
    pending: &[godwit_core::network::Network],
    sign_in: &[crate::settings::SignInNeeded],
) -> (Vec<ServerItem>, Vec<RailRow>) {
    let several = state.accounts.len() > 1;
    let mut rows = Vec::new();
    let mut ids = Vec::new();
    for (n, account) in ordered_accounts(state, account_order).into_iter().enumerate() {
        // Its DMs and groups, and its unmuted servers' channels.
        let servers = ordered_servers(state, &account.id, order);
        let in_server: HashSet<&RoomId> = servers.iter().flat_map(|s| s.rooms()).collect();
        let loud: HashSet<&RoomId> = servers.iter().filter(|s| !s.muted).flat_map(|s| s.rooms()).collect();
        let mine = |r: &&Arc<Room>| r.id.account == account.id && (loud.contains(&r.id) || !in_server.contains(&r.id));
        let (avatar, has_avatar) = picture(images, account.avatar_url.as_deref());
        let mentions: u32 = state.rooms.iter().filter(mine).map(|r| r.mentions).sum();
        let folded = collapsed.contains(&account.id);
        // Its badge when it alone says it: with several accounts, or folded.
        let badge = several || folded;
        rows.push(ServerItem {
            account: true,
            network: account.id.network.short_name().into(),
            collapsed: folded,
            divider_before: n > 0,
            // The tooltip says what a click does (right-click: profile).
            name: format!(
                "{} ({}) · {}",
                account.display_name,
                account.id.network.name(),
                if folded {
                    "click to show its servers"
                } else {
                    "click to fold it"
                }
            )
            .into(),
            initials: initials(&account.display_name).into(),
            icon: avatar,
            has_icon: has_avatar,
            unread: badge && state.rooms.iter().filter(mine).any(|r| r.unread),
            mentions: if badge {
                i32::try_from(mentions).unwrap_or(i32::MAX)
            } else {
                0
            },
            selected: false,
            presence: account.presence.map(presence_colour).unwrap_or_default(),
            pending: false,
            sign_in: false,
            ..ServerItem::default()
        });
        ids.push(RailRow::Account(account.id.clone()));
        if folded {
            continue;
        }
        let mut first = true;
        let server_row = |s: &Arc<Server>, in_folder: Option<slint::Color>, first: &mut bool, images: &mut Images| {
            let rooms: Vec<&Arc<Room>> = s.rooms().filter_map(|id| state.room(id)).collect();
            let mentions: u32 = rooms.iter().map(|r| r.mentions).sum();
            let (icon, has_icon) = picture(images, s.icon_url.as_deref());
            ServerItem {
                account: false,
                network: SharedString::new(),
                divider_before: std::mem::take(first),
                name: s.name.as_ref().into(),
                initials: initials(&s.name).into(),
                icon,
                has_icon,
                unread: !s.muted && rooms.iter().any(|r| r.unread),
                mentions: i32::try_from(mentions).unwrap_or(i32::MAX),
                selected: state.selected_server.as_ref() == Some(&s.id),
                presence: slint::Color::default(),
                collapsed: false,
                pending: false,
                sign_in: false,
                folder: false,
                folder_open: false,
                in_folder: in_folder.is_some(),
                folder_colour: in_folder.unwrap_or_default(),
                folder_icons: ModelRc::default(),
            }
        };
        for group in godwit_core::server::group_by_folder(servers, |s| s.folder.clone()) {
            match group {
                godwit_core::server::RailGroup::Single(s) => {
                    ids.push(RailRow::Server(s.id.clone()));
                    rows.push(server_row(s, None, &mut first, images));
                }
                godwit_core::server::RailGroup::Folder { folder, members } => {
                    let open = open_folders.contains(&(account.id.clone(), folder.id.clone()));
                    let colour = folder_colour(folder.colour);
                    let mut tile = folder_row(&folder, &members, open, colour, &mut first, images);
                    if !open {
                        // Closed, it says what its servers would: unread, and
                        // their mentions summed (as the official folder does).
                        for m in &members {
                            let rooms = m.rooms().filter_map(|id| state.room(id));
                            let (mut unread, mut mentions) = (false, 0u32);
                            for r in rooms {
                                unread |= r.unread;
                                mentions = mentions.saturating_add(r.mentions);
                            }
                            tile.unread |= !m.muted && unread;
                            tile.mentions = tile
                                .mentions
                                .saturating_add(i32::try_from(mentions).unwrap_or(i32::MAX));
                            tile.selected |= state.selected_server.as_ref() == Some(&m.id);
                        }
                    }
                    rows.push(tile);
                    ids.push(RailRow::Folder(account.id.clone(), folder.id.clone()));
                    if open {
                        for m in &members {
                            ids.push(RailRow::Server(m.id.clone()));
                            rows.push(server_row(m, Some(colour), &mut false, images));
                        }
                    }
                }
            }
        }
    }
    // Accounts that haven't connected yet: there, greyed out, instead of
    // missing until they do.
    for network in pending {
        rows.push(ServerItem {
            account: true,
            network: network.short_name().into(),
            divider_before: !rows.is_empty(),
            name: format!(
                "{}: connecting… (it keeps trying while it can't reach {})",
                network.name(),
                network.name()
            )
            .into(),
            initials: initials(network.name()).into(),
            pending: true,
            ..ServerItem::default()
        });
        ids.push(RailRow::Pending(*network));
    }
    // Accounts their network signed out: asking to sign in again, instead
    // of disappearing.
    for needed in sign_in {
        let Some(network) = godwit_core::network::Network::from_key(&needed.network) else {
            continue;
        };
        let who = if needed.name.is_empty() {
            network.name()
        } else {
            needed.name.as_str()
        };
        rows.push(ServerItem {
            account: true,
            network: network.short_name().into(),
            divider_before: !rows.is_empty(),
            name: format!(
                "{who} ({}): sign-in needed — {}. Click to sign in again.",
                network.name(),
                needed.reason
            )
            .into(),
            initials: initials(who).into(),
            sign_in: true,
            ..ServerItem::default()
        });
        ids.push(RailRow::SignIn(network, needed.account.clone()));
    }
    (rows, ids)
}

/// A folder's colour (0xRRGGBB), or the rail's neutral grey when it has none
/// (Discord's folders default to its blurple; the rail keeps to the theme).
fn folder_colour(colour: Option<u32>) -> slint::Color {
    match colour {
        Some(c) if c != 0 => slint::Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8),
        _ => slint::Color::from_rgb_u8(0x80, 0x84, 0x8e),
    }
}

/// A folder's tile: its name (else its servers' names joined) as the
/// tooltip, and up to four of its servers' pictures for a closed one.
fn folder_row(
    folder: &godwit_core::server::ServerFolder,
    members: &[&Arc<Server>],
    open: bool,
    colour: slint::Color,
    first: &mut bool,
    images: &mut Images,
) -> ServerItem {
    let name = folder
        .name
        .as_deref()
        .map(str::to_owned)
        .unwrap_or_else(|| members.iter().map(|m| m.name.as_ref()).collect::<Vec<_>>().join(", "));
    let icons: Vec<FolderIcon> = if open {
        Vec::new()
    } else {
        members
            .iter()
            .take(4)
            .map(|m| {
                let (icon, has_icon) = picture(images, m.icon_url.as_deref());
                FolderIcon {
                    icon,
                    has_icon,
                    initials: initials(&m.name).into(),
                }
            })
            .collect()
    };
    ServerItem {
        divider_before: std::mem::take(first),
        name: name.into(),
        folder: true,
        folder_open: open,
        folder_colour: colour,
        folder_icons: ModelRc::from(Rc::new(VecModel::from(icons))),
        ..ServerItem::default()
    }
}

/// Now, in Unix seconds.
fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The local time zone's offset from UTC, in seconds.
fn local_offset_secs() -> i64 {
    use chrono::Offset;
    i64::from(chrono::Local::now().offset().fix().local_minus_utc())
}

/// How a mute's end reads in the room menu: "until 14:30" today, "until
/// Nov 13, 14:30" another day, and "until I turn it back on" when it has
/// no end (or the network doesn't say).
fn muted_until_text(until: Option<i64>, now: i64, offset: i64) -> String {
    let local = |t: i64| {
        i32::try_from(offset)
            .ok()
            .and_then(chrono::FixedOffset::east_opt)
            .and_then(|zone| chrono::DateTime::from_timestamp(t, 0).map(|t| t.with_timezone(&zone)))
    };
    let (Some(end), Some(today)) = (until.and_then(local), local(now)) else {
        return "until I turn it back on".into();
    };
    if end.date_naive() == today.date_naive() {
        format!("until {}", end.format("%H:%M"))
    } else {
        format!("until {}", end.format("%b %-d, %H:%M"))
    }
}

pub(super) fn room_row(r: &Room, selected: bool, occupants: Option<&Vec<CallMember>>, images: &mut Images) -> RoomItem {
    let kind = match r.kind {
        RoomKind::Direct { .. } => 0,
        RoomKind::Group => 1,
        RoomKind::Channel { .. } => 2,
        RoomKind::Notes => 3,
    };
    let (icon, has_icon) = picture(images, r.icon_url.as_deref());
    RoomItem {
        thread: r.parent.is_some(),
        can_manage: r.capabilities.manage_channel,
        can_leave: r.capabilities.leave,
        can_close: r.capabilities.close,
        can_join_thread: r.capabilities.join_thread,
        joined_thread: r.joined_thread,
        can_notify: r.capabilities.notify_settings,
        muted: r.notify.muted,
        notify_level: r.notify.level.map_or(3, i32::from),
        muted_until: if r.notify.muted {
            muted_until_text(r.notify.muted_until, now_secs(), local_offset_secs()).into()
        } else {
            Default::default()
        },
        header: false,
        name: r.name.as_ref().into(),
        name_runs: label_runs(&r.name, images),
        kind,
        icon,
        has_icon,
        initials: initials(&r.name).into(),
        unread: r.unread,
        mentions: i32::try_from(r.mentions).unwrap_or(i32::MAX),
        selected,
        voice_channel: r.capabilities.voice_user_limit.is_some(),
        voice_since: 0,
        // The card beside a busy voice channel's row (Yapfast 0cf06a66): from
        // the occupants the rows under the channel already show.
        voice_summary: if r.capabilities.voice_user_limit.is_some() {
            occupants
                .map(|m| godwit_core::call::voice_summary(m))
                .unwrap_or_default()
                .into()
        } else {
            Default::default()
        },
        voice_count: r
            .capabilities
            .voice_user_limit
            .map_or_else(String::new, |limit| {
                let count = occupants.map_or(0, Vec::len);
                if limit == 0 {
                    format!("{count}/∞")
                } else {
                    format!("{count}/{limit}")
                }
            })
            .into(),
        presence: r.presence.map(presence_colour).unwrap_or_default(),
        has_presence: r.presence.is_some_and(|p| p != Presence::Unknown),
        subtitle: match (r.presence, &r.status, r.member_count) {
            // A voice channel with a limit: how full it is, as Discord shows it.
            _ if r.capabilities.voice_user_limit.is_some_and(|n| n > 0) => format!(
                "{}/{}",
                occupants.map_or(0, Vec::len),
                r.capabilities.voice_user_limit.unwrap_or(0)
            ),
            (_, Some(status), _) => status.to_string(),
            (Some(p), None, _) => presence_label(p).to_owned(),
            (None, None, Some(n)) => format!("{n} {}", if n == 1 { "member" } else { "members" }),
            _ => String::new(),
        }
        .into(),
        // One shared empty model for rooms without a call, so their rows
        // compare equal between refreshes (see `no_image`).
        occupants: match occupants {
            Some(m) if !m.is_empty() => occupants_model(&r.id.to_string(), call_members(m, images)),
            _ => NO_OCCUPANTS.with(Clone::clone),
        },
        // A thread: how long since it was last active ("3d"), as chats show.
        when: if r.parent.is_some() {
            last_talked(r.last_activity).into()
        } else {
            SharedString::new()
        },
        games: r.network().has_game_libraries() && matches!(r.kind, RoomKind::Direct { .. } | RoomKind::Group),
        ..RoomItem::default()
    }
}

/// A room's call occupants as one model per room, reused while they're the
/// same: a new model each refresh made the row differ every time, so the
/// sidebar rebuilt it and its members flickered.
fn occupants_model(room: &str, rows: Vec<CallMemberItem>) -> ModelRc<CallMemberItem> {
    type Kept = std::collections::HashMap<String, (Vec<CallMemberItem>, ModelRc<CallMemberItem>)>;
    thread_local! {
        static KEPT: std::cell::RefCell<Kept> = std::cell::RefCell::default();
    }
    KEPT.with(|kept| {
        let mut kept = kept.borrow_mut();
        if let Some((old, model)) = kept.get(room)
            && *old == rows
        {
            return model.clone();
        }
        let model = ModelRc::from(Rc::new(VecModel::from(rows.clone())));
        kept.insert(room.to_owned(), (rows, model.clone()));
        model
    })
}

fn header(title: &str) -> RoomItem {
    // As written, not uppercased: the official sidebar shows titles as they are.
    RoomItem {
        header: true,
        name: title.into(),
        ..RoomItem::default()
    }
}

/// The sidebar's title, its rows, the room each row opens, and each
/// heading's category key.
/// plus each heading's category id (None for rows the network can't manage).
pub type SidebarRows = (
    String,
    Vec<RoomItem>,
    Vec<Option<RoomId>>,
    Vec<Option<String>>,
    Vec<Option<Arc<str>>>,
);

/// A category as kept in settings when folded: its server's key and title.
pub fn category_key(server: &ServerId, title: &str) -> String {
    format!("{}#{title}", crate::settings::server_key(server))
}

/// A category's heading, its emoji as pictures (Discord's often have them).
fn category_header(title: &str, images: &mut Images) -> RoomItem {
    RoomItem {
        name_runs: label_runs(title, images),
        ..header(title)
    }
}

/// The sidebar: its title, its rows, and the room each row opens (None
/// for category headings).
/// `query`: Home's search ("" for none): only chats whose name, or any name
/// the person goes by on one of their networks, contains it.
/// `collapsed`: folded categories (settings' keys). Also returns each row's
/// category key (headings only), for folding it.
/// `network`: Home shows only chats on that network (its name; "" for all).
pub fn rooms(state: &AppState, images: &mut Images, query: &str, network: &str, collapsed: &[String]) -> SidebarRows {
    let mut rows = rooms_rows(state, images, query, network, collapsed);
    // Subtitles (statuses, "with …" lines) are settled by now: their emoji
    // become pictures, as the names' do.
    for row in &mut rows.1 {
        row.subtitle_runs = label_runs(&row.subtitle, images);
    }
    rows
}

fn rooms_rows(state: &AppState, images: &mut Images, query: &str, network: &str, collapsed: &[String]) -> SidebarRows {
    // Non-room pages keep the last room in core state for context (drafts,
    // profiles, returning to Home), but it isn't the currently open row.
    let selected = (!state.showing_friends
        && !state.showing_people
        && !state.showing_active
        && !state.showing_notifications
        && !state.showing_games
        && !state.showing_threads
        && state.showing_server_events.is_none())
    .then_some(state.selected.as_ref())
    .flatten();
    let mut rows = Vec::new();
    let mut ids = Vec::new();
    match state.selected_server.as_ref().and_then(|s| state.server(s)) {
        Some(server) => {
            let mut keys = Vec::new();
            let mut category_ids: Vec<Option<Arc<str>>> = Vec::new();
            for cat in &server.categories {
                let key = category_key(&server.id, &cat.title);
                let folded = !cat.title.is_empty() && collapsed.contains(&key);
                if !cat.title.is_empty() {
                    let mut heading = category_header(&cat.title, images);
                    heading.category_collapsed = folded;
                    // The heading's menu: a real category, with what the server allows.
                    heading.category_menu = cat.id.is_some();
                    heading.can_manage = cat.can_manage;
                    heading.can_reorder = cat.id.is_some() && server.rights.reorder_channels;
                    heading.can_create_here = cat.id.is_some() && server.rights.create_channels;
                    rows.push(heading);
                    ids.push(None);
                    keys.push(Some(key));
                    category_ids.push(cat.id.clone());
                }
                for id in &cat.rooms {
                    if let Some(r) = state.room(id) {
                        // Folded, as the official sidebar: the open channel,
                        // unread ones and voice channels with people stay.
                        let occupants = state.voice.get(id);
                        let keep = !folded
                            || selected == Some(id)
                            || r.unread
                            || r.mentions > 0
                            || occupants.is_some_and(|m| !m.is_empty());
                        if keep {
                            let mut row = room_row(r, selected == Some(id), occupants, images);
                            row.can_reorder = r.parent.is_none() && server.rights.reorder_channels;
                            // Its menu offers pinning to Home, or unpinning.
                            row.pinned = state.pinned_rooms.contains(id);
                            // How long its call has been going (Discord's
                            // session start), while anyone's in it.
                            if occupants.is_some_and(|m| !m.is_empty()) {
                                row.voice_since = state
                                    .voice_since
                                    .get(id)
                                    .and_then(|ms| i32::try_from(ms / 1000).ok())
                                    .unwrap_or(0);
                            }
                            rows.push(row);
                            ids.push(Some(id.clone()));
                            keys.push(None);
                            category_ids.push(None);
                        }
                    }
                }
            }
            (server.name.to_string(), rows, ids, keys, category_ids)
        }
        None => {
            // Home merges every account's chats: with several, each row
            // says whose it is (the multi-account layout). A person merged
            // across networks is one row, opening the chat on the network
            // Godwit talks to them on (or the one open now).
            let several = state.accounts.len() > 1;
            let mut done: Vec<ContactId> = Vec::new();
            // Each chat (a merged person's together): its row, the room it
            // opens, every room in it, and when it was last active.
            let mut entries: Vec<(RoomItem, RoomId, Vec<RoomId>, i64, u8)> = Vec::new();
            for r in state.direct_rooms() {
                let with = match &r.kind {
                    RoomKind::Direct { with } => Some(with),
                    _ => None,
                };
                let group: Vec<&Arc<Room>> = match with.and_then(|w| merged(state, w)) {
                    Some(c) if done.contains(&c.id) => continue,
                    Some(c) => {
                        done.push(c.id);
                        state
                            .direct_rooms()
                            .filter(|o| matches!(&o.kind, RoomKind::Direct { with } if c.identities.contains(with)))
                            .collect()
                    }
                    None => vec![r],
                };
                let best = with.and_then(|w| talk_on_network(state, w));
                let main = group
                    .iter()
                    .find(|g| selected == Some(&g.id))
                    .or_else(|| group.iter().find(|g| Some(g.network()) == best))
                    .copied()
                    .unwrap_or(r);
                let mut row = room_row(main, selected == Some(&main.id), state.voice.get(&main.id), images);
                if group.len() > 1 {
                    row.unread = group.iter().any(|g| g.unread);
                    row.mentions = i32::try_from(group.iter().map(|g| g.mentions).sum::<u32>()).unwrap_or(i32::MAX);
                }
                if let RoomKind::Direct { with } = &main.kind
                    && let Some(name) = person_name(state, with)
                {
                    row.name = name.into();
                    row.initials = initials(&row.name).into();
                }
                let mut labels: Vec<String> = Vec::new();
                for g in &group {
                    let label = match &g.kind {
                        RoomKind::Direct { with } => identity_label(state, with),
                        _ => identity_label(state, &UserId::new(g.id.account.clone(), "")),
                    };
                    if !labels.contains(&label) {
                        labels.push(label);
                    }
                }
                if several && let Some(a) = state.accounts.iter().find(|a| a.id == main.id.account) {
                    let (badge, has_badge) = picture(images, a.avatar_url.as_deref());
                    row.account_badge = badge;
                    row.has_account_badge = has_badge;
                    row.account_initials = initials(&a.display_name).into();
                    row.account_badged = true;
                }
                // A person on several networks: each, with their status there.
                if group.len() > 1 {
                    let users: Vec<&UserId> = group
                        .iter()
                        .filter_map(|g| match &g.kind {
                            RoomKind::Direct { with } => Some(with),
                            _ => None,
                        })
                        .collect();
                    row.networks = ModelRc::new(VecModel::from(compact_nets(state, &users)));
                } else if several {
                    // In words too (the same picture can be on every network).
                    let with = labels.join(" · ");
                    row.subtitle = if row.subtitle.is_empty() {
                        with.into()
                    } else {
                        format!("{with} · {}", row.subtitle).into()
                    };
                }
                let members: Vec<RoomId> = group.iter().map(|g| g.id.clone()).collect();
                let activity = group.iter().map(|g| g.last_activity).max().unwrap_or(0);
                // Their best status on any network (groups and notes count as "here").
                let status = group
                    .iter()
                    .map(|g| g.presence.map_or(1, status_rank))
                    .min()
                    .unwrap_or(1);
                row.when = last_talked(activity).into();
                entries.push((row, main.id.clone(), members, activity, status));
            }
            // Stoat creates Saved Notes on first open, so keep a selectable
            // entry visible before the API has returned its channel.
            for account in &state.accounts {
                if account.id.network.has_notes_to_self()
                    && !state
                        .rooms
                        .iter()
                        .any(|r| r.id.account == account.id && matches!(r.kind, RoomKind::Notes))
                {
                    let id = RoomId::new(account.id.clone(), NOTES_PLACEHOLDER);
                    let mut row = RoomItem {
                        name: "Saved Notes".into(),
                        kind: 3,
                        initials: "SN".into(),
                        selected: selected == Some(&id),
                        ..RoomItem::default()
                    };
                    if several {
                        row.subtitle = format!("{} · Notes to yourself", account.display_name).into();
                        let (badge, has_badge) = picture(images, account.avatar_url.as_deref());
                        row.account_badge = badge;
                        row.has_account_badge = has_badge;
                        row.account_initials = initials(&account.display_name).into();
                        row.account_badged = true;
                    }
                    entries.push((row, id.clone(), vec![id], 0, 1));
                }
            }
            // Server channels pinned to Home: their own rows, the server's
            // name beneath (only pinned ones; Home stays DMs otherwise).
            for id in &state.pinned_rooms {
                let Some(r) = state.room(id) else { continue };
                let RoomKind::Channel { server } = &r.kind else {
                    continue;
                };
                let mut row = room_row(r, selected == Some(id), state.voice.get(id), images);
                if let Some(s) = state.server(server) {
                    row.subtitle = s.name.to_string().into();
                }
                row.when = last_talked(r.last_activity).into();
                entries.push((row, id.clone(), vec![id.clone()], r.last_activity, 1));
            }
            // Pinned first, in pin order; then newest first; hidden ones in
            // their own section at the bottom, open only when asked.
            let pin = |members: &[RoomId]| {
                members
                    .iter()
                    .filter_map(|m| state.pinned_rooms.iter().position(|p| p == m))
                    .min()
            };
            let hidden = |members: &[RoomId]| members.iter().any(|m| state.hidden_rooms.contains(m));
            if !network.is_empty() {
                entries.retain(|(_, _, members, _, _)| {
                    members
                        .iter()
                        .filter_map(|m| state.room(m))
                        .any(|r| r.network().name() == network)
                });
            }
            let query = query.trim().to_lowercase();
            if !query.is_empty() {
                entries.retain(|(row, _, members, _, _)| {
                    let people: Vec<UserId> = members
                        .iter()
                        .filter_map(|m| match state.room(m).map(|r| &r.kind) {
                            Some(RoomKind::Direct { with }) => Some(with.clone()),
                            _ => None,
                        })
                        .collect();
                    row.name.to_lowercase().contains(&query)
                        || names_of(state, &people)
                            .iter()
                            .any(|n| n.to_lowercase().contains(&query))
                        || members
                            .iter()
                            .filter_map(|m| state.room(m))
                            .any(|r| r.name.to_lowercase().contains(&query))
                });
            }
            for (row, main, members, _, _) in &mut entries {
                row.pinned = pin(members).is_some();
                if row.pinned {
                    let (above, below) = state.pin_moves(main);
                    row.pins_above = i32::try_from(above).unwrap_or(i32::MAX);
                    row.pins_below = i32::try_from(below).unwrap_or(i32::MAX);
                }
                row.hidden = !row.pinned && hidden(members);
                if members.iter().any(|m| state.marked_unread.contains(m)) {
                    row.unread = true;
                }
            }
            // Then by when you last talked (today, yesterday, this week,
            // this month, before), and within that online first, then
            // away, then offline; newest first among equals.
            let today = Local::now().date_naive();
            let bucket = |ms: i64| {
                let day = Local.timestamp_millis_opt(ms).single().map(|t| t.date_naive());
                match day.map(|d| (today - d).num_days()) {
                    Some(..=0) => 0u8,
                    Some(1) => 1,
                    Some(2..=6) => 2,
                    Some(7..=30) => 3,
                    // Within a year, then older, so an online old DM cannot
                    // outrank a quieter one from this year; unknown activity
                    // (no timestamp reported) is last of all.
                    Some(31..=365) => 4,
                    Some(_) if ms > 0 => 5,
                    _ => 6,
                }
            };
            entries.sort_by(|a, b| match (pin(&a.2), pin(&b.2)) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => {
                    (bucket(a.3), a.4, std::cmp::Reverse(a.3)).cmp(&(bucket(b.3), b.4, std::cmp::Reverse(b.3)))
                }
            });
            let (shown, tucked): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| !e.0.hidden);
            let pinned = shown.iter().filter(|e| e.0.pinned).count();
            for (i, (row, main, _, _, _)) in shown.into_iter().enumerate() {
                if i == 0 && pinned > 0 {
                    rows.push(header("Pinned"));
                    ids.push(None);
                }
                if i == pinned && pinned > 0 {
                    rows.push(header("Recent"));
                    ids.push(None);
                }
                rows.push(row);
                ids.push(Some(main));
            }
            if !tucked.is_empty() {
                let mut h = header(&format!(
                    "{} Hidden — {}",
                    if state.show_hidden { "▾" } else { "▸" },
                    tucked.len()
                ));
                h.toggles_hidden = true;
                rows.push(h);
                ids.push(None);
                if state.show_hidden {
                    for (row, main, _, _, _) in tucked {
                        rows.push(row);
                        ids.push(Some(main));
                    }
                }
            }
            {
                let keys = vec![None; rows.len()];
                let categories = vec![None; rows.len()];
                ("Direct messages".into(), rows, ids, keys, categories)
            }
        }
    }
}

/// The open server's rooms we could join, by name; and which room each is.
pub fn directory(state: &AppState) -> (Vec<DirectoryItem>, Vec<RoomId>) {
    let Some(server) = &state.selected_server else {
        return (Vec::new(), Vec::new());
    };
    let mut list: Vec<&DirectoryRoom> = state
        .directory
        .get(server)
        .into_iter()
        .flatten()
        .filter(|d| state.room(&d.id).is_none())
        .collect();
    list.sort_by_cached_key(|d| d.name.to_lowercase());
    let rows = list
        .iter()
        .map(|d| DirectoryItem {
            name: d.name.as_ref().into(),
            detail: match &d.topic {
                Some(t) if !t.trim().is_empty() => t.lines().next().unwrap_or_default().into(),
                _ => format!("{} {}", d.members, if d.members == 1 { "member" } else { "members" }).into(),
            },
        })
        .collect();
    (rows, list.iter().map(|d| d.id.clone()).collect())
}

/// Quick-switcher results for `query`: rooms whose name contains it, those
/// starting with it first, then unread ones; at most eight (they fit any window).
pub fn switch_results(state: &AppState, query: &str, images: &mut Images) -> (Vec<SwitchItem>, Vec<RoomId>) {
    let needle = query.trim().to_lowercase();
    let mut found: Vec<&Arc<Room>> = state
        .rooms
        .iter()
        .filter(|r| r.name.to_lowercase().contains(&needle))
        .collect();
    found.sort_by_key(|r| (!r.name.to_lowercase().starts_with(&needle), !r.unread));
    found.truncate(8);
    let rows = found.iter().map(|r| switch_item(state, r, images)).collect();
    (rows, found.iter().map(|r| r.id.clone()).collect())
}

/// Where a message of `from` can be forwarded (the core picks the rooms), as
/// the quick switcher's rows; at most eight (they fit any window).
pub fn forward_results(
    state: &AppState,
    from: &RoomId,
    query: &str,
    images: &mut Images,
) -> (Vec<SwitchItem>, Vec<RoomId>) {
    let found = state.forward_destinations(from, query, 8);
    let rows = found.iter().map(|r| switch_item(state, r, images)).collect();
    (rows, found.iter().map(|r| r.id.clone()).collect())
}

/// One room as a row of the quick switcher or the forward picker.
fn switch_item(state: &AppState, r: &Arc<Room>, images: &mut Images) -> SwitchItem {
    let detail = match &r.kind {
        RoomKind::Channel { server } => state.server(server).map(|s| s.name.to_string()).unwrap_or_default(),
        RoomKind::Direct { .. } => "Direct message".to_owned(),
        RoomKind::Group => "Group".to_owned(),
        RoomKind::Notes => "Notes".to_owned(),
    };
    let item = room_row(r, false, None, images);
    SwitchItem {
        name: r.name.as_ref().into(),
        detail: detail.into(),
        kind: item.kind,
        initials: item.initials,
        icon: item.icon,
        has_icon: item.has_icon,
    }
}

#[cfg(test)]
mod multi_tests {
    use super::*;
    use godwit_core::application::Action;
    use godwit_core::contacts::Contacts;

    /// Order of two fresh DMs in the list, given their activity and presence.
    fn dm_order(first: (i64, Option<Presence>), second: (i64, Option<Presence>)) -> (usize, usize) {
        let (mut app, _, _) = crate::demo::world(Contacts::default());
        app.dispatch(Action::SelectServer(None));
        let mut ids = Vec::new();
        for (raw, (activity, presence)) in [("sortdm-a", first), ("sortdm-b", second)] {
            let mut room = crate::demo::room(
                raw,
                raw,
                godwit_core::room::RoomKind::Direct {
                    with: crate::demo::user(raw),
                },
                false,
                0,
            );
            room.last_activity = activity;
            room.presence = presence;
            ids.push(room.id.clone());
            app.apply(godwit_core::application::Event::RoomUpdated(room));
        }
        let mut images = Images::offline();
        let (_, _, listed, _, _) = rooms(app.state(), &mut images, "", "", &[]);
        let at = |id: &RoomId| listed.iter().position(|l| l.as_ref() == Some(id)).expect("listed DM");
        (at(&ids[0]), at(&ids[1]))
    }

    #[test]
    fn an_online_old_dm_does_not_outrank_a_newer_offline_one() {
        let now = Local::now().timestamp_millis();
        let (newer, older) = dm_order(
            (now - 90 * 86_400_000, None),
            (1_660_000_000_000, Some(Presence::Online)),
        );
        assert!(newer < older, "recency must beat presence across years");
    }

    #[test]
    fn unknown_dm_activity_sorts_after_known_old_conversations() {
        let (known, unknown) = dm_order((1_600_000_000_000, None), (0, Some(Presence::Online)));
        assert!(known < unknown, "unknown activity must sort last");
    }

    #[test]
    fn a_folded_category_keeps_only_its_open_and_unread_channels() {
        let (mut app, general, _) = crate::demo::world(Contacts::default());
        app.dispatch(Action::SelectRoom(general.clone()));
        assert!(app.state().selected_server.is_some(), "its server opened");
        let mut images = Images::offline();
        let (_, open, _, keys, _) = rooms(app.state(), &mut images, "", "", &[]);
        let heading = keys.iter().position(Option::is_some).expect("a titled category");
        let key = keys[heading].clone().unwrap_or_default();
        let (_, folded, ids, _, _) = rooms(app.state(), &mut images, "", "", &[key]);
        assert!(folded[heading].category_collapsed);
        assert!(folded.len() <= open.len());
        // What stays under the heading is unread (the demo's "dev" has mentions).
        for id in ids.iter().skip(heading + 1).flatten() {
            let room = app.state().room(id).expect("a room");
            let busy = app.state().voice.get(id).is_some_and(|m| !m.is_empty());
            assert!(*id == general || room.unread || room.mentions > 0 || busy, "{id:?}");
        }
    }

    /// The demo's second account, as `godwit --demo` and the preview show it.
    #[test]
    fn a_person_on_two_networks_is_one_row_with_both_statuses() {
        let (mut app, _, _) = crate::demo::world(Contacts::default());
        let chat = crate::demo::multi(&mut app);
        app.dispatch(Action::SelectServer(None));
        let mut images = Images::offline();
        let (_, rows, ids, _, _) = rooms(app.state(), &mut images, "", "", &[]);
        // Person 4: one Home row, opening the Steam chat (their chosen network).
        let at = ids
            .iter()
            .position(|id| id.as_ref() == Some(&chat))
            .expect("the Steam chat");
        assert!(
            !ids.iter()
                .any(|id| id.as_ref() == Some(&RoomId::new(crate::demo::account(), "dm4"))),
            "merged away"
        );
        let dots: Vec<(String, slint::Color)> = rows[at]
            .networks
            .iter()
            .map(|n| (n.label.to_string(), n.colour))
            .collect();
        assert_eq!(dots.len(), 2, "{dots:?}");
        assert!(
            dots.iter()
                .any(|(l, c)| l == "Steam" && *c == presence_colour(Presence::Online))
        );
        assert!(
            dots.iter()
                .any(|(l, c)| l == "Stoat" && *c == presence_colour(Presence::Offline))
        );

        // Friends: the merged person once, the nickname shown.
        let (friends, _) = friends(app.state(), &mut images);
        assert_eq!(friends.iter().filter(|f| f.networks.row_count() == 2).count(), 1);
        assert!(friends.iter().any(|f| f.name == "Raid lead"));

        // People: the near-identical names on two networks are suggested.
        let (_, _, merges, _) = people(app.state(), &mut images, &[]);
        assert_eq!(merges.len(), 1, "one suggestion");

        // The Steam chat's markup: an emoticon picture and a sticker.
        let t = app.state().timeline(&chat).expect("its history");
        assert!(t.messages.iter().any(|m| m.text.contains(godwit_core::rich::EMOJI)));
        assert!(t.messages.iter().any(|m| m.jumbo.len() == 1));
    }
}

#[cfg(test)]
mod rail_tests {
    use super::*;
    use godwit_core::application::Event;
    use godwit_core::contacts::Contacts;
    use godwit_core::network::Network;

    #[test]
    fn accounts_signed_out_by_their_network_ask_to_sign_in_again() {
        let (app, _, _) = crate::demo::world(Contacts::default());
        let mut images = Images::offline();
        let needed = crate::settings::SignInNeeded {
            account: "slack:T:U".into(),
            network: "slack".into(),
            name: "Xamika".into(),
            reason: "Your session ended".into(),
        };
        let (rows, ids) = servers(
            app.state(),
            &mut images,
            &HashSet::new(),
            &HashSet::new(),
            &[],
            &[],
            &[],
            &[needed],
        );
        let last = rows.last().unwrap();
        assert!(last.account && last.sign_in && !last.pending);
        assert!(last.name.contains("sign-in needed") && last.name.contains("Your session ended"));
        assert_eq!(ids.last(), Some(&RailRow::SignIn(Network::Slack, "slack:T:U".into())));
    }

    #[test]
    fn accounts_still_connecting_show_greyed_at_the_end() {
        let (app, _, _) = crate::demo::world(Contacts::default());
        let mut images = Images::offline();
        let (rows, ids) = servers(
            app.state(),
            &mut images,
            &HashSet::new(),
            &HashSet::new(),
            &[],
            &[],
            &[Network::Slack],
            &[],
        );
        let last = rows.last().unwrap();
        assert!(last.account && last.pending && &*last.network == Network::Slack.short_name());
        assert_eq!(ids.last(), Some(&RailRow::Pending(Network::Slack)));
        assert!(rows[..rows.len() - 1].iter().all(|r| !r.pending));
    }

    #[test]
    fn each_account_heads_its_own_servers_and_badges_show_with_several() {
        let (mut app, _, _) = crate::demo::world(Contacts::default());
        let mut images = Images::offline();
        let none = HashSet::new();
        let (rows, ids) = servers(app.state(), &mut images, &none, &HashSet::new(), &[], &[], &[], &[]);
        assert!(rows[0].account && ids[0] == RailRow::Account(crate::demo::account()));
        assert!(
            rows[1].divider_before && !rows[1].account,
            "a divider under the account"
        );
        assert!(rows.iter().all(|r| r.account || r.mentions >= 0));
        assert_eq!(rows[0].mentions, 0, "one account: Home says it");

        // A second account with one unread DM.
        let second = AccountId::new(Network::Stoat, "second");
        let mut dm = crate::demo::room(
            "other-dm",
            "Someone",
            godwit_core::room::RoomKind::Direct {
                with: UserId::new(second.clone(), "u"),
            },
            true,
            2,
        );
        dm.id = RoomId::new(second.clone(), "other-dm");
        app.apply(Event::AccountReady {
            account: second.clone(),
            display_name: "Second".into(),
            username: "second".into(),
            avatar_url: None,
            rooms: vec![dm],
            servers: Vec::new(),
        });
        let (rows, ids) = servers(app.state(), &mut images, &none, &HashSet::new(), &[], &[], &[], &[]);
        let at = ids.iter().position(|r| r == &RailRow::Account(second.clone())).unwrap();
        assert!(rows[at].divider_before, "sections are divided");
        assert!(rows[at].unread && rows[at].mentions == 2, "its own badge");

        app.dispatch(godwit_core::application::Action::SelectServer(None));
        // Collapsed: its servers hide, its own badge shows.
        let folded: HashSet<AccountId> = [crate::demo::account()].into();
        let (rows, ids) = servers(app.state(), &mut images, &folded, &HashSet::new(), &[], &[], &[], &[]);
        assert!(rows[0].collapsed);
        assert!(
            !ids.iter()
                .any(|r| matches!(r, RailRow::Server(s) if s.account == crate::demo::account()))
        );

        let steam: Vec<(String, i32)> = presence_choices(Network::Steam)
            .iter()
            .map(|c| (c.label.to_string(), c.value))
            .collect();
        assert_eq!(
            steam.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
            [
                "Online",
                "Busy",
                "Away",
                "Snooze",
                "Looking to trade",
                "Looking to play",
                "Invisible"
            ]
        );
        assert_eq!(presence_choices(Network::Stoat).len(), 5);

        let (_, home, _, _, _) = rooms(app.state(), &mut images, "", "", &[]);
        assert!(!home.is_empty());
        assert!(
            home.iter().filter(|r| !r.header).all(|r| r.account_badged),
            "Home says whose chat"
        );
        // Searching keeps only the chats it names, whatever the case.
        let name = home
            .iter()
            .find(|r| !r.header)
            .map(|r| r.name.to_string())
            .unwrap_or_default();
        let (_, found, ids, _, _) = rooms(app.state(), &mut images, &name.to_uppercase(), "", &[]);
        assert!(
            found
                .iter()
                .filter(|r| !r.header)
                .all(|r| r.name.to_lowercase().contains(&name.to_lowercase()))
        );
        assert!(ids.iter().flatten().count() >= 1);
        let (_, none, _, _, _) = rooms(app.state(), &mut images, "zzqqxx-nobody", "", &[]);
        assert!(none.iter().all(|r| r.header), "nothing matches");
        // The network filter keeps only that network's chats.
        let network = app.state().direct_rooms().next().map(|r| r.network()).unwrap();
        let (_, one, ids, _, _) = rooms(app.state(), &mut images, "", network.name(), &[]);
        assert!(one.iter().any(|r| !r.header), "that network's chats stay");
        assert!(
            ids.iter()
                .flatten()
                .all(|id| app.state().room(id).is_some_and(|r| r.network() == network))
        );
    }

    /// Three servers: A and B in folder "f", C plain; B has an unread room
    /// with 3 mentions.
    fn folder_world() -> godwit_core::application::Application {
        use godwit_core::server::{Category, ServerFolder};
        let (mut app, _, _) = crate::demo::world(Contacts::default());
        let account = crate::demo::account();
        let f = Some(Arc::new(ServerFolder {
            id: "f".into(),
            name: None,
            colour: Some(0xff0000),
        }));
        let make = |id: &str, folder: Option<Arc<ServerFolder>>, room: Option<&str>| Server {
            id: ServerId::new(account.clone(), id),
            name: id.into(),
            icon_url: None,
            banner_url: None,
            categories: room
                .map(|r| {
                    vec![Category {
                        id: None,
                        can_manage: false,
                        title: "".into(),
                        rooms: vec![RoomId::new(account.clone(), r)],
                    }]
                })
                .unwrap_or_default(),
            muted: false,
            folder,
            rights: Default::default(),
            scheduled_events: false,
            can_view_moderation_log: false,
            scheduled_event_count: 0,
            edit_own_profile: false,
        };
        app.apply(Event::RoomUpdated(crate::demo::room(
            "fb-room",
            "fb",
            godwit_core::room::RoomKind::Channel {
                server: ServerId::new(account.clone(), "B"),
            },
            true,
            3,
        )));
        app.apply(Event::ServersChanged {
            account: account.clone(),
            servers: vec![
                make("A", f.clone(), None),
                make("B", f, Some("fb-room")),
                make("C", None, None),
            ],
        });
        app
    }

    #[test]
    fn a_closed_folder_is_one_row_summing_its_servers_and_an_open_one_lists_them() {
        let mut app = folder_world();
        let mut images = Images::offline();
        let account = crate::demo::account();
        let (rows, ids) = servers(
            app.state(),
            &mut images,
            &HashSet::new(),
            &HashSet::new(),
            &[],
            &[],
            &[],
            &[],
        );
        assert_eq!(rows.len(), ids.len());
        let at = ids.iter().position(|r| matches!(r, RailRow::Folder(..))).unwrap();
        assert!(rows[at].folder && !rows[at].folder_open && rows[at].unread && rows[at].mentions == 3);
        assert!(
            !ids.iter()
                .any(|r| matches!(r, RailRow::Server(s) if &*s.raw == "A" || &*s.raw == "B"))
        );
        assert!(ids.iter().any(|r| matches!(r, RailRow::Server(s) if &*s.raw == "C")));
        // A selected member lights the closed tile.
        app.dispatch(godwit_core::application::Action::SelectServer(Some(ServerId::new(
            account.clone(),
            "A",
        ))));
        let (rows, _) = servers(
            app.state(),
            &mut images,
            &HashSet::new(),
            &HashSet::new(),
            &[],
            &[],
            &[],
            &[],
        );
        assert!(rows[at].selected);
        // Open: the tile, then its servers on its colour.
        let open: HashSet<_> = [(account, Arc::<str>::from("f"))].into();
        let (rows, ids) = servers(app.state(), &mut images, &HashSet::new(), &open, &[], &[], &[], &[]);
        assert_eq!(rows.len(), ids.len());
        assert!(rows[at].folder && rows[at].folder_open);
        assert!(rows[at + 1].in_folder && rows[at + 2].in_folder && !rows[at + 3].in_folder);
        assert!(matches!(&ids[at + 1], RailRow::Server(s) if &*s.raw == "A"));
    }

    #[test]
    fn moving_a_server_keeps_every_key_and_leaves_a_closed_folder_in_place() {
        let app = folder_world();
        let mut images = Images::offline();
        let account = crate::demo::account();
        let (_, ids) = servers(
            app.state(),
            &mut images,
            &HashSet::new(),
            &HashSet::new(),
            &[],
            &[],
            &[],
            &[],
        );
        let all = ordered_servers(app.state(), &account, &[]);
        let c = ids
            .iter()
            .position(|r| matches!(r, RailRow::Server(s) if &*s.raw == "C"))
            .unwrap();
        // C dragged up one row lands on the folder tile: before its first member.
        let keys = reordered(&all, &ids, c, -1, false).unwrap();
        let raw: Vec<&str> = keys.iter().filter_map(|k| k.rsplit('|').next()).collect();
        assert_eq!(
            raw,
            ["C", "A", "B"],
            "every server keeps its key; the folder stays together"
        );
        // A folder's own server isn't moved.
        let a = all.iter().position(|s| &*s.id.raw == "A").unwrap();
        assert_eq!(a, 0);
        let (_, open_ids) = servers(
            app.state(),
            &mut images,
            &HashSet::new(),
            &[(account, Arc::<str>::from("f"))].into(),
            &[],
            &[],
            &[],
            &[],
        );
        let in_folder = open_ids
            .iter()
            .position(|r| matches!(r, RailRow::Server(s) if &*s.raw == "A"))
            .unwrap();
        assert!(reordered(&all, &open_ids, in_folder, 1, false).is_none());
    }
}

#[cfg(test)]
mod mute_text_tests {
    use super::muted_until_text;

    #[test]
    fn mute_end_reads_for_the_menu() {
        // 2023-11-14 22:13:20 UTC, in UTC+1 (23:13 local).
        let now = 1_700_000_000;
        assert_eq!(muted_until_text(Some(now + 900), now, 3600), "until 23:28");
        assert_eq!(muted_until_text(Some(now + 3600), now, 3600), "until Nov 15, 00:13");
        assert_eq!(muted_until_text(None, now, 3600), "until I turn it back on");
    }
}
