// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Godwit contributors
//! Commands from the app.

use super::*;

impl StoatAccount {
    fn security_command(&mut self, command: Command) -> Vec<Event> {
        let Command::AccountSecurity(action) = command else {
            return Vec::new();
        };
        use godwit_core::account_security::{ProofKind, SecurityAction as A};
        let to_response = |(kind, secret): (ProofKind, godwit_core::application::Secret)| match kind {
            ProofKind::Password => crate::api::MfaResponse::Password(secret.0),
            ProofKind::Authenticator => crate::api::MfaResponse::Totp(secret.0),
            ProofKind::Recovery => crate::api::MfaResponse::Recovery(secret.0),
        };
        let mut out = Vec::new();
        match action {
            A::Load => {
                self.security_view.loading = true;
                self.net.send(Cmd::Settings(SettingsCmd::FetchEmail));
                self.net.send(Cmd::Settings(SettingsCmd::FetchMfaStatus));
                if let Some(account) = self.account.clone() {
                    out.push(Event::AccountSecurity {
                        account,
                        view: godwit_core::account_security::SecurityView {
                            loading: true,
                            ..Default::default()
                        },
                    });
                }
            }
            A::ChangeUsername {
                username,
                password,
                proof,
            } => self.net.send(Cmd::Settings(SettingsCmd::ChangeAccount {
                change: crate::backend::AccountChange::Username {
                    username,
                    password: password.0,
                },
                proof: proof.map(to_response),
            })),
            A::ChangeEmail {
                email,
                current_password,
                proof,
            } => self.net.send(Cmd::Settings(SettingsCmd::ChangeAccount {
                change: crate::backend::AccountChange::Email {
                    email,
                    current_password: current_password.0,
                },
                proof: proof.map(to_response),
            })),
            A::ChangePassword {
                password,
                current_password,
                proof,
            } => self.net.send(Cmd::Settings(SettingsCmd::ChangeAccount {
                change: crate::backend::AccountChange::Password {
                    password: password.0,
                    current_password: current_password.0,
                },
                proof: proof.map(to_response),
            })),
            A::BeginTotp { proof } => self.net.send(Cmd::Settings(SettingsCmd::MfaAction {
                action: crate::backend::MfaAction::TotpSecret,
                response: to_response(proof),
            })),
            A::ConfirmTotp { code } => self.net.send(Cmd::Settings(SettingsCmd::EnableTotp { code: code.0 })),
            A::ViewRecovery { proof } => self.net.send(Cmd::Settings(SettingsCmd::MfaAction {
                action: crate::backend::MfaAction::ViewRecovery,
                response: to_response(proof),
            })),
            A::RegenerateRecovery { proof } => self.net.send(Cmd::Settings(SettingsCmd::MfaAction {
                action: crate::backend::MfaAction::GenerateRecovery,
                response: to_response(proof),
            })),
            A::RemoveTotp { proof } => self.net.send(Cmd::Settings(SettingsCmd::MfaAction {
                action: crate::backend::MfaAction::RemoveTotp,
                response: to_response(proof),
            })),
        }
        out
    }
    /// Block or unblock someone else (the server refuses ourselves anyway).
    fn relationship_command(&mut self, user: &UserId, action: RelationshipAction) -> Vec<Event> {
        if self.store.me.as_deref() != Some(user.raw.as_ref()) {
            self.net.send(Cmd::People(PeopleCmd::Relationship {
                user: user.raw.to_string(),
                action,
            }));
        }
        Vec::new()
    }

    pub(super) fn run_command(&mut self, command: Command) -> Vec<Event> {
        match command {
            Command::EditFolders(edit) => {
                let Some(account) = self.account.as_ref() else { return Vec::new() };
                if edit.server_ids().iter().any(|s| &s.account != account) {
                    return Vec::new();
                }
                let new_id = crate::store::new_folder_id();
                let apply = move |list: &mut Vec<Value>| crate::store::apply_folder_edit(list, &edit, new_id);
                let Some(value) = self.store.edit_folders(apply) else {
                    return vec![Event::Error("Your Stoat settings haven't loaded yet; try again in a moment.".into())];
                };
                self.net.send(Cmd::Settings(SettingsCmd::SetSyncedSetting { key: "server-folders".into(), value }));
                let mut out = Vec::new();
                self.sync_servers(&mut out);
                out
            }
            // Stoat does not provide message component buttons.
            Command::ActivateMessageButton { .. } => Vec::new(),
            Command::AccountSecurity(_) => self.security_command(command),
            Command::CreateServer { name } => {
                // The official for-web CreateServer modal follows DataCreateServer.name (1–32 characters):
                // https://github.com/stoatchat/for-web/blob/main/packages/client/components/modal/modals/CreateServer.tsx
                let name = name.trim();
                if name.is_empty() || name.chars().count() > 32 {
                    return vec![Event::Error("A server name is 1 to 32 characters.".into())];
                }
                self.net.send(Cmd::Server(ServerCmd::CreateServer { name: name.to_owned() }));
                Vec::new()
            }
            Command::AutoDelete(command) => self.autodelete_command(command),
            // Stoat's privacy switches aren't offered here (yet).
            Command::LoadPrivacy | Command::SetPrivacy { .. } | Command::SetPreferences(_) => Vec::new(),
            // Stoat keeps no favourites (`Network::keeps_favourites`).
            Command::SetFavourite { .. } => Vec::new(),
            // Contact nicknames stay in Godwit's local contact model here.
            Command::SetNickname { .. } => Vec::new(),
            Command::LoadSessions => {
                let Some(account) = self.account.clone() else { return Vec::new() };
                self.net.send(Cmd::Settings(SettingsCmd::FetchSessions));
                vec![Event::Sessions {
                    account,
                    view: godwit_core::privacy::SessionsView { loading: true, ..Default::default() },
                }]
            }
            // Stoat requires an MFA ticket before revoking a session. The
            // simple action cannot provide that proof.
            Command::LogOutSession(_) => Vec::new(),
            Command::LogOutSessionWithProof { target, proof } => {
                self.session_revoke_pending = true;
                let response = match proof {
                    godwit_core::privacy::SessionProof::Password(value) => crate::api::MfaResponse::Password(value.0),
                    godwit_core::privacy::SessionProof::Authenticator(value) => crate::api::MfaResponse::Totp(value.0),
                    godwit_core::privacy::SessionProof::Recovery(value) => crate::api::MfaResponse::Recovery(value.0),
                };
                let target = match target {
                    godwit_core::privacy::SessionTarget::One(session) => {
                        crate::backend::RevokeTarget::One(session.to_string())
                    }
                    godwit_core::privacy::SessionTarget::Others => crate::backend::RevokeTarget::Others,
                };
                self.net.send(Cmd::Settings(SettingsCmd::RevokeSessions {
                    target,
                    response,
                }));
                self.account.clone().map(|account| Event::SessionActionPending { account }).into_iter().collect()
            }
            Command::RenameSession { session, name } => {
                self.net.send(Cmd::Settings(SettingsCmd::RenameSession {
                    id: session.to_string(),
                    name: name.to_string(),
                }));
                Vec::new()
            }
            // Stoat keeps no game libraries.
            Command::LoadGameLibraries { .. } => Vec::new(),
            Command::ServerAdmin { server, op } => self.server_admin(server, op),
            // Stoat never holds a request back for a confirmation.
            Command::StepUpAnswer { .. } | Command::StepUpCancel { .. } => Vec::new(),
            Command::LoadChannelOverview { .. }
            | Command::SaveChannelOverview { .. }
            | Command::DeleteChannel { .. }
            | Command::SetChannelOverride { .. } => {
                self.channel_command(command)
            }
            Command::LoadWebhooks { room } => {
                if self.account.as_ref() == Some(&room.account) && self.store.channels.get(&*room.raw).is_some_and(|c| c.server.is_some()) && self.store.can(&room.raw, MANAGE_WEBHOOKS) {
                    self.webhook_room = Some(room.clone());
                    self.webhook_refreshing = false;
                    self.net.send(Cmd::Webhook(WebhookCmd::FetchWebhooks { channel: room.raw.to_string() }));
                }
                Vec::new()
            }
            Command::ChangeWebhook { room, change } => {
                let valid = self.account.as_ref() == Some(&room.account) && self.store.can(&room.raw, MANAGE_WEBHOOKS)
                    && match &change {
                        godwit_core::webhooks::WebhookChange::Create { name } => !name.trim().is_empty(),
                        godwit_core::webhooks::WebhookChange::Rename { id, name } => !name.trim().is_empty() && self.store.channels.get(&*room.raw).is_some_and(|c| c.server.is_some()) && !id.trim().is_empty(),
                        godwit_core::webhooks::WebhookChange::Delete { id } => !id.trim().is_empty() && self.store.channels.get(&*room.raw).is_some_and(|c| c.server.is_some()),
                        // Stoat's webhook list holds no URLs to copy.
                        godwit_core::webhooks::WebhookChange::CopyUrl { .. } => false,
                    };
                if !valid { return Vec::new(); }
                let cmd = match change {
                    godwit_core::webhooks::WebhookChange::Create { name } => WebhookEditCmd::CreateWebhook { channel: room.raw.to_string(), name: name.to_string() },
                    godwit_core::webhooks::WebhookChange::Rename { id, name } => WebhookEditCmd::EditWebhook { id: id.to_string(), body: serde_json::json!({ "name": name }), avatar: None },
                    godwit_core::webhooks::WebhookChange::Delete { id } => WebhookEditCmd::DeleteWebhook { id: id.to_string() },
                    godwit_core::webhooks::WebhookChange::CopyUrl { .. } => return Vec::new(),
                };
                self.webhook_room = Some(room);
                self.net.send(Cmd::Webhook(WebhookCmd::Edit(cmd)));
                Vec::new()
            }
            Command::LoadServerOverview { server, request } => {
                let result = self.server_overview(&server).ok_or_else(|| "This server is no longer available.".into());
                vec![Event::ServerOverview { server, request, result }]
            }
            Command::SaveServerOverview { server, request, edit } => {
                let failed = |error: &str| vec![Event::ServerOverview { server: server.clone(), request, result: Err(error.into()) }];
                if self.account.as_ref() != Some(&server.account) || !self.store.can_in_server(&server.raw, crate::permissions::MANAGE_SERVER) {
                    return failed("You no longer have permission to manage this server.");
                }
                if let Some(channels) = &edit.system_channels {
                    let Some(current) = self.store.servers.get(server.raw.as_ref()) else { return failed("This server is no longer available.") };
                    if channels.iter().flatten().any(|ch| !current.channels.iter().any(|id| id == ch.as_ref())) {
                        return failed("A selected system message channel is no longer in this server.");
                    }
                }
                let limits = self.config.as_ref().and_then(|c| c.features.limits.as_ref()).map(|l| l.default.file_upload_size_limits.clone()).unwrap_or_default();
                match crate::server_edit::prepare(*edit, &limits) {
                    Ok(p) => { self.net.send(Cmd::Server(ServerCmd::SaveServerOverview { server: server.raw.to_string(), request, body: p.body, icon: p.icon, banner: p.banner })); Vec::new() }
                    Err(error) => failed(&error),
                }
            }
            Command::LoadOwnProfile => {
                if let Some(account) = &self.account {
                    self.net.send(Cmd::People(PeopleCmd::FetchOwnProfile { user: account.user.to_string(), after_save: false }));
                }
                Vec::new()
            }
            Command::SaveOwnProfile(edit) => {
                let Some(account) = self.account.clone() else { return Vec::new() };
                let limits = self.config.as_ref().and_then(|c| c.features.limits.as_ref())
                    .map(|limits| limits.default.file_upload_size_limits.clone()).unwrap_or_default();
                match crate::profile_edit::prepare(edit, &limits) {
                    Ok(request) => {
                        self.net.send(Cmd::Settings(SettingsCmd::SaveProfile { user: None, body: request.body, avatar: request.avatar, banner: request.banner }));
                        Vec::new()
                    }
                    Err(error) => vec![Event::OwnProfileSaved { account, result: Err(error.into()) }],
                }
            }
            Command::LoadServerProfile { server } => {
                let result = self.own_server_profile(&server.raw);
                vec![Event::ServerProfileLoaded { server, result }]
            }
            Command::SaveServerProfile { server, edit } => {
                let Some(me) = self.store.me.clone() else { return Vec::new() };
                let raw = server.raw.to_string();
                let can = |bit| self.store.can_in_server(&raw, bit);
                // Stoat's server identity: nickname and avatar, each behind its own permission.
                let (nick, avatar) = (
                    can(crate::permissions::CHANGE_NICKNAME),
                    can(crate::permissions::CHANGE_AVATAR),
                );
                let limits = self
                    .config
                    .as_ref()
                    .and_then(|c| c.features.limits.as_ref())
                    .map(|limits| limits.default.file_upload_size_limits.clone())
                    .unwrap_or_default();
                match crate::server_profile::prepare(*edit, nick, avatar, &limits) {
                    Ok(p) => {
                        self.net.send(Cmd::Member(MemberCmd::SaveOwnProfile {
                            server: raw,
                            user: me.to_string(),
                            body: p.body,
                            avatar: p.avatar,
                        }));
                        Vec::new()
                    }
                    Err(error) => vec![Event::ServerProfileSaved { server, result: Err(error.into()) }],
                }
            }
            // Stoat has no end-to-end encryption, so nothing to unlock.
            // Our status object keeps its text: the PATCH replaces it whole.
            Command::SetPresence { presence, .. } => {
                let value = match presence {
                    Presence::Idle => "Idle",
                    Presence::Busy => "Busy",
                    Presence::Focus => "Focus",
                    Presence::Invisible | Presence::Offline => "Invisible",
                    Presence::Online | Presence::Unknown => "Online",
                };
                let text = self.store.me.as_deref().and_then(|me| self.status_text(me));
                let mut status = serde_json::json!({ "presence": value });
                if let Some(text) = text {
                    status["text"] = serde_json::json!(text.as_ref());
                }
                self.net.send(Cmd::Settings(SettingsCmd::EditMe(serde_json::json!({ "status": status }))));
                Vec::new()
            }
            // The official custom status: the text alone, or removed.
            Command::SetStatusText(text) => {
                // The PATCH replaces the status whole: keep our presence in it.
                let presence = match self.own_presence {
                    Some(Presence::Idle) => "Idle",
                    Some(Presence::Busy) => "Busy",
                    Some(Presence::Focus) => "Focus",
                    Some(Presence::Invisible | Presence::Offline) => "Invisible",
                    _ => "Online",
                };
                let body = match text {
                    Some(text) => serde_json::json!({ "status": { "text": text, "presence": presence } }),
                    None => serde_json::json!({ "remove": ["StatusText"] }),
                };
                self.net.send(Cmd::Settings(SettingsCmd::EditMe(body)));
                Vec::new()
            }
            Command::SetRoomNotify { room, change } => {
                use godwit_core::room::RoomNotifyChange as Change;
                let channel = room.raw.to_string();
                if !self.store.channels.contains_key(&channel) {
                    return Vec::new();
                }
                let now_ms = chrono::Utc::now().timestamp_millis();
                let own_level = self.store.notification_prefs.channel.get(&channel).cloned();
                // An older client's "muted" level is a mute, so unmuting clears it.
                let was_muted_level = own_level.as_deref() == Some("muted");
                let changes = match change {
                    Change::Level(level) => {
                        // for-web's channel states: all, mention, none; None follows the server.
                        let value = match level {
                            None => None,
                            Some(0) => Some(serde_json::json!("all")),
                            Some(1) => Some(serde_json::json!("mention")),
                            Some(2) => Some(serde_json::json!("none")),
                            Some(_) => return Vec::new(),
                        };
                        // As the server menu (server_admin.rs SetNotify): a level
                        // chosen also lifts the channel's mute, so it is heard.
                        vec![("channel_mutes", None), ("channel", value)]
                    }
                    Change::Mute { seconds } => {
                        // Synced mutes are { until: epoch_ms }, or {} for until turned off
                        // (as the server mute in server_admin.rs writes).
                        let value = match seconds {
                            Some(s) => {
                                serde_json::json!({ "until": now_ms.saturating_add(i64::from(s) * 1000) })
                            }
                            None => serde_json::json!({}),
                        };
                        vec![("channel_mutes", Some(value))]
                    }
                    Change::Unmute => {
                        let mut v = vec![("channel_mutes", None)];
                        if was_muted_level {
                            v.push(("channel", None));
                        }
                        v
                    }
                };
                let mut saved = None;
                for (kind, value) in changes {
                    let Some(value) = self.store.set_notification(kind, &channel, value) else {
                        return vec![Event::Error(
                            "Your Stoat settings haven't loaded yet; try again in a moment.".into(),
                        )];
                    };
                    saved = Some(value);
                }
                if let Some(value) = saved {
                    self.net.send(Cmd::Settings(SettingsCmd::SetSyncedSetting {
                        key: "notifications".into(),
                        value,
                    }));
                }
                self.account
                    .as_ref()
                    .and_then(|account| self.store.channels.get(&channel).map(|c| Event::RoomUpdated(self.room(account, c))))
                    .into_iter()
                    .collect()
            }
            Command::UnlockWithKey { .. }
            | Command::StartVerification
            | Command::AnswerVerification { .. }
            | Command::CancelVerification
            | Command::AcceptVerification
            // Stoat has no invites to answer this way.
            | Command::AnswerInvite { .. }
            // Servers' channels are all listed already.
            | Command::LoadDirectory { .. }
            | Command::JoinRoom { .. }
            | Command::JoinThread { .. }
            | Command::LeaveThread { .. } => Vec::new(),
            Command::Focus { room } => {
                self.viewing = room.map(|r| r.raw.to_string());
                Vec::new()
            }
            Command::SetCallShown(shown) => {
                self.call_shown = shown;
                if let Some(call) = &self.call {
                    self.net.send(Cmd::Voice(VoiceCommand::Voice(VoiceCmd::Watch(if shown {
                        call.video_sids.clone()
                    } else {
                        Vec::new()
                    }))));
                }
                Vec::new()
            }
            Command::LoadProfile { user, room } => {
                let user = user.raw.to_string();
                let group = room.as_ref().and_then(|r| self.store.channels.get(&*r.raw))
                    .filter(|c| c.channel_type == "Group")
                    .map(|c| c.id.clone());
                let server = room
                    .and_then(|r| self.store.channels.get(&*r.raw))
                    .and_then(|c| c.server.clone());
                // The bio and banner come from one request per person per session.
                if !self.store.profiles.contains_key(&user) {
                    self.store.profiles.insert(user.clone(), None);
                    self.net.send(Cmd::People(PeopleCmd::FetchProfile { user: user.clone() }));
                }
                if !self.store.mutuals.contains_key(&user) {
                    self.store.mutuals.insert(user.clone(), None);
                    self.net.send(Cmd::People(PeopleCmd::FetchMutual { user: user.clone() }));
                }
                self.profile_for = Some((user, server, group));
                self.profile().map(Event::Profile).into_iter().collect()
            }
            Command::InviteToActivity { .. } => Vec::new(),
            Command::RemoveGroupMember { room, user } => {
                let channel = room.raw.to_string();
                let target = user.raw.to_string();
                let allowed = self.profile_for.as_ref().is_some_and(|(shown, _, group)| {
                    shown == &target && group.as_deref() == Some(channel.as_str())
                }) && self.store.channels.get(&channel).is_some_and(|c| {
                    c.channel_type == "Group"
                        && c.owner.as_deref() != Some(target.as_str())
                        && c.recipients.iter().any(|u| u == &target)
                        && self.store.me.as_deref() != Some(target.as_str())
                        && (c.owner.as_deref() == self.store.me.as_deref()
                            || self.store.can(&channel, crate::permissions::MANAGE_CHANNEL))
                });
                if allowed {
                    self.group_member_pending = Some(GroupMemberAction::Remove {
                        channel: channel.clone(),
                        user: target.clone(),
                    });
                    self.net.send(Cmd::Member(MemberCmd::RemoveRecipient { channel, user: target }));
                }
                Vec::new()
            }
            // The current UI can add recipients only on accounts that advertise profile-card moderation.
            Command::AddGroupMember { .. } | Command::CloseRoom { .. } => Vec::new(),
            Command::LeaveGroup { room } => {
                if self.store.channels.get(&*room.raw).is_some_and(|c| c.channel_type == "Group") {
                    self.net.send(Cmd::Channel(ChannelCmd::LeaveChannel {
                        channel: room.raw.to_string(),
                        silent: false,
                    }));
                }
                Vec::new()
            }
            Command::TransferGroupOwnership { room, user } => {
                let channel = room.raw.to_string();
                let target = user.raw.to_string();
                let allowed = self.profile_for.as_ref().is_some_and(|(shown, _, group)| {
                    shown == &target && group.as_deref() == Some(channel.as_str())
                }) && self.store.channels.get(&channel).is_some_and(|c| {
                    c.channel_type == "Group"
                        && c.owner.as_deref() == self.store.me.as_deref()
                        && self.store.me.as_deref() != Some(target.as_str())
                        && c.recipients.iter().any(|u| u == &target)
                });
                if allowed {
                    self.group_member_pending = Some(GroupMemberAction::Transfer {
                        channel: channel.clone(),
                        user: target.clone(),
                    });
                    self.net.send(Cmd::Member(MemberCmd::TransferGroup { channel, user: target }));
                }
                Vec::new()
            }
            // Stoat sends whole member lists, not ranges.
            // Stoat loads every member of a server, so the member list's own filter finds them all
            // (`member_search` stays off).
            Command::MemberRows { .. } | Command::SearchMembers { .. } => Vec::new(),
            Command::LoadMembers { room } => {
                let channel = room.raw.to_string();
                // One member-list request per server per session, as officially.
                if let Some(server) = self.store.channels.get(&channel).and_then(|c| c.server.clone())
                    && self.store.members_requested.insert(server.clone())
                {
                    let large = self
                        .store
                        .servers
                        .get(&server)
                        .and_then(|s| s.approximate_member_count)
                        .unwrap_or(0);
                    self.net.send(Cmd::People(PeopleCmd::FetchMembers {
                        server,
                        online_only: large > LARGE_SERVER,
                    }));
                }
                self.members_room = Some(channel);
                self.members_sent = None;
                let mut out = Vec::new();
                self.sync_members(&mut out);
                out
            }
            Command::JoinCall { room } => {
                let channel = room.raw.to_string();
                self.next_call = self.next_call.wrapping_add(1);
                let generation = self.next_call;
                self.call = Some(LiveCall {
                    generation,
                    channel: channel.clone(),
                    participants: Vec::new(),
                    speaking: Vec::new(),
                    muted: HashMap::new(),
                    video_sids: Vec::new(),
                    videos: Vec::new(),
                    watching: std::collections::HashSet::new(),
                });
                let auth = self.moved_call.take().filter(|(to, _)| *to == channel).map(|(_, auth)| auth);
                self.net.send(Cmd::Voice(VoiceCommand::JoinVoice {
                    auth,
                    generation,
                    channel,
                    settings: Box::new(self.voice_settings.clone()),
                }));
                Vec::new()
            }
            Command::PlaySound { .. } => Vec::new(),
            Command::LoadCallSounds { .. } | Command::Stage { .. } => Vec::new(),
            // Stoat calls don't ring: nothing to turn down.
            Command::DeclineCall { .. } => Vec::new(),
            // Stoat's pins aren't wired up (its rooms don't offer them).
            // Pins and search go through Stoat's search, as the official
            // pinned and search sidebars do; `key` says which answer is which.
            Command::LoadPins { room } => {
                let channel = room.raw.to_string();
                self.net.send(Cmd::Message(MessageCmd::SearchMessages {
                    key: format!("pins{KEY_SEP}{channel}"),
                    channel,
                    body: serde_json::json!({ "pinned": true, "limit": 50, "sort": "Latest" }),
                }));
                Vec::new()
            }
            // Stoat's filters aren't mapped (it advertises none), and it
            // has one page: the text only.
            Command::SearchMessages { offset, .. } if offset > 0 => Vec::new(),
            Command::SearchMessages { room, query, .. } => {
                let query = query.text;
                let channel = room.raw.to_string();
                // Stoat takes at most 64 characters.
                let asked: String = query.chars().take(64).collect();
                self.net.send(Cmd::Message(MessageCmd::SearchMessages {
                    key: format!("search{KEY_SEP}{channel}{KEY_SEP}{query}"),
                    channel,
                    body: serde_json::json!({ "query": asked, "limit": 50, "sort": "Latest" }),
                }));
                Vec::new()
            }
            Command::SetPinned { room, message, pinned } => {
                self.net.send(Cmd::Message(MessageCmd::Pin {
                    channel: room.raw.to_string(),
                    id: message.0.to_string(),
                    pin: pinned,
                }));
                Vec::new()
            }
            // Stoat has no polls or threads.
            // Stoat has no polls (its rooms leave `polls` off).
            Command::VotePoll { .. } | Command::SendSticker { .. } | Command::CreatePoll { .. } | Command::EndPoll { .. } | Command::CreateThread { .. } => Vec::new(),
            Command::LeaveCall => {
                self.net.send(Cmd::Voice(VoiceCommand::Voice(VoiceCmd::Leave)));
                Vec::new()
            }
            Command::SetMuted(muted) => {
                self.net.send(Cmd::Voice(VoiceCommand::Voice(VoiceCmd::SetMuted(muted))));
                Vec::new()
            }
            Command::SetDeafened(deafened) => {
                self.net.send(Cmd::Voice(VoiceCommand::Voice(VoiceCmd::SetDeafened(deafened))));
                Vec::new()
            }
            Command::StartScreenShare { quality } => {
                let Some(call) = &self.call else { return Vec::new() };
                let Some(resolution) = self.video_limit().filter(|_| self.store.can(&call.channel, crate::permissions::VIDEO)) else {
                    return vec![Event::Error("Video is not allowed in this call.".into())];
                };
                let quality = match quality {
                    godwit_core::call::ScreenShareQuality::Low => godwit_voice::screen::ScreenQuality::Low,
                    godwit_core::call::ScreenShareQuality::High => godwit_voice::screen::ScreenQuality::High,
                    godwit_core::call::ScreenShareQuality::Text => godwit_voice::screen::ScreenQuality::Text,
                };
                self.net.send(Cmd::Voice(VoiceCommand::Voice(VoiceCmd::StartScreenShare(godwit_voice::screen::ScreenOptions::new(quality, resolution)))));
                Vec::new()
            }
            Command::SetCamera(active) | Command::SetScreenShare(active) => {
                let Some(call) = &self.call else { return Vec::new() };
                let camera = matches!(command, Command::SetCamera(_));
                let resolution = self.video_limit();
                if active && (resolution.is_none() || !self.store.can(&call.channel, crate::permissions::VIDEO)) {
                    return vec![Event::Error("Video is not allowed in this call.".into())];
                }
                let resolution = resolution.unwrap_or([1280, 720]);
                self.net.send(Cmd::Voice(VoiceCommand::Voice(if camera {
                    VoiceCmd::SetCamera { active, resolution }
                } else if active {
                    VoiceCmd::StartScreenShare(godwit_voice::screen::ScreenOptions::new(self.voice_settings.screen_quality, resolution))
                } else { VoiceCmd::StopScreenShare })));
                Vec::new()
            }
            Command::AddFriend { user } => {
                // The official addFriend sends the tag, accepting or asking alike.
                if let Some(u) = self.store.users.get(&*user.raw) {
                    self.net.send(Cmd::People(PeopleCmd::FriendRequest {
                        request: None,
                        username: format!("{}#{}", u.username, u.discriminator),
                    }));
                }
                Vec::new()
            }
            Command::LoadInvite { code } => {
                self.net.send(Cmd::Server(ServerCmd::FetchInvite { code: code.to_string() }));
                Vec::new()
            }
            Command::LoadGifCategories => {
                self.net.send(Cmd::Media(MediaCmd::GifCategories));
                Vec::new()
            }
            Command::SearchGifs { query, position } => {
                self.net.send(Cmd::Media(MediaCmd::SearchGifs { query, position }));
                Vec::new()
            }
            Command::JoinInvite { code } => {
                self.net.send(Cmd::Server(ServerCmd::JoinInvite { code: code.to_string() }));
                Vec::new()
            }
            Command::SendFriendRequest { request, name } => {
                self.net.send(Cmd::People(PeopleCmd::FriendRequest { request: Some(request), username: name }));
                Vec::new()
            }
            Command::Report { target, reason, detail } => {
                self.net.send(Cmd::Settings(SettingsCmd::Report(crate::report::body(&target, reason, &detail))));
                Vec::new()
            }
            Command::RemoveFriend { user } => {
                self.net.send(Cmd::People(PeopleCmd::Relationship {
                    user: user.raw.to_string(),
                    action: RelationshipAction::RemoveFriend,
                }));
                Vec::new()
            }
            Command::BlockUser { user } => self.relationship_command(&user, RelationshipAction::Block),
            Command::UnblockUser { user } => self.relationship_command(&user, RelationshipAction::Unblock),
            // Stoat has no separate ignore operation.
            Command::IgnoreUser { .. } | Command::UnignoreUser { .. } => Vec::new(),
            // Stoat has no private notes (can_note is never set).
            Command::SetNote { .. } => Vec::new(),
            Command::OpenDirect { user } => {
                self.net.send(Cmd::People(PeopleCmd::OpenDm {
                    user: user.raw.to_string(),
                }));
                Vec::new()
            }
            Command::CreateGroup { name, users } => {
                let Some(account) = self.account.as_ref() else { return Vec::new() };
                if users.len() < 2 || users.iter().any(|u| &u.account != account) {
                    return Vec::new();
                }
                self.net.send(Cmd::Server(ServerCmd::CreateGroup {
                    name,
                    users: users.into_iter().map(|u| u.raw.to_string()).collect(),
                }));
                Vec::new()
            }
            Command::SendMessage {
                room,
                text,
                nonce,
                reply_to,
                files,
            } => {
                self.net.send(Cmd::Message(MessageCmd::Send {
                    channel: room.raw.to_string(),
                    content: text,
                    // Replies don't mention their author unless asked, as Godwit did.
                    replies: reply_to
                        .map(|id| ReplyIntent {
                            id: id.0.to_string(),
                            mention: false,
                        })
                        .into_iter()
                        .collect(),
                    files: files
                        .into_iter()
                        .map(|f| Upload {
                            // for-web's de5379b sends spoiler uploads with this filename prefix.
                            name: if f.spoiler {
                                format!("SPOILER_{}", f.name)
                            } else {
                                f.name.to_string()
                            },
                            size: f.size,
                            source: UploadSource::Path(f.path),
                        })
                        .collect(),
                    nonce: nonce.to_string(),
                }));
                Vec::new()
            }
            Command::CancelSend { nonce, .. } => {
                self.net.send(Cmd::Message(MessageCmd::CancelSend {
                    nonce: nonce.to_string(),
                }));
                Vec::new()
            }
            Command::EditMessage { room, message, text } => {
                self.net.send(Cmd::Message(MessageCmd::Edit {
                    channel: room.raw.to_string(),
                    id: message.0.to_string(),
                    content: text,
                }));
                Vec::new()
            }
            Command::DeleteMessage { room, message } => {
                self.net.send(Cmd::Message(MessageCmd::Delete {
                    channel: room.raw.to_string(),
                    id: message.0.to_string(),
                }));
                Vec::new()
            }
            Command::DeleteMessages { room, messages } => {
                self.net.send(Cmd::Message(MessageCmd::DeleteMany {
                    channel: room.raw.to_string(),
                    ids: messages.iter().map(|m| m.0.to_string()).collect(),
                }));
                Vec::new()
            }
            Command::React {
                room,
                message,
                emoji,
                add,
            } => {
                self.net.send(Cmd::Message(MessageCmd::React {
                    channel: room.raw.to_string(),
                    id: message.0.to_string(),
                    emoji: emoji.to_string(),
                    add,
                }));
                Vec::new()
            }
            Command::LoadReactors { room, message, emoji } => {
                let channel = room.raw.to_string();
                let server = self.store.channels.get(&channel).and_then(|c| c.server.as_deref());
                let users = self.store.messages.get(&channel).and_then(|messages| messages.messages.get(&message.0.to_string())).and_then(|m| m.reactions.get(&emoji.to_string())).cloned().unwrap_or_default();
                let people = users.iter()
                    .map(|id| godwit_core::application::Person {
                    id: UserId::new(room.account.clone(), id.as_str()),
                        name: self.store.display_name(id, server).into(),
                        avatar_url: Some(self.avatar_url(id, server).into()),
                        online: self.store.users.get(id).and_then(|u| u.online).unwrap_or(false),
                    }).collect();
                vec![Event::Reactors { room, message, emoji, people }]
            }
            Command::RemoveReactions { room, message, emoji } => {
                let cmd = match emoji {
                    Some(emoji) => Cmd::Message(MessageCmd::RemoveReaction {
                        channel: room.raw.to_string(),
                        id: message.0.to_string(),
                        emoji: emoji.to_string(),
                    }),
                    None => Cmd::Message(MessageCmd::ClearReactions {
                        channel: room.raw.to_string(),
                        id: message.0.to_string(),
                    }),
                };
                self.net.send(cmd);
                Vec::new()
            }
            Command::Typing { room } => {
                // At most one typing signal per channel every few seconds.
                let now = Instant::now();
                let channel = room.raw.to_string();
                if self
                    .typing_sent
                    .get(&channel)
                    .is_none_or(|t| now.duration_since(*t) >= TYPING_EVERY)
                {
                    self.typing_sent.insert(channel.clone(), now);
                    self.net.send(Cmd::Message(MessageCmd::Typing { channel }));
                }
                Vec::new()
            }
            Command::LoadAround { room, message } => {
                self.net.send(Cmd::Message(MessageCmd::FetchMessagesNearby {
                    channel: room.raw.to_string(),
                    around: message.0.to_string(),
                }));
                Vec::new()
            }
            Command::LoadHistory { room, before } => {
                self.net.send(Cmd::Message(MessageCmd::FetchMessages {
                    channel: room.raw.to_string(),
                    before: before.map(|b| b.0.to_string()),
                }));
                Vec::new()
            }
            Command::MarkRoomRead { room } => {
                let channel = room.raw.to_string();
                let last = self.store.channels.get(&channel).and_then(|c| c.last_message_id.clone());
                let mut out = Vec::new();
                if let Some(last) = last {
                    self.store.mark_read(&channel, &last);
                    self.net.send(Cmd::Message(MessageCmd::Ack { channel, message: last }));
                    self.sync_rooms(&mut out);
                }
                out
            }
            // Stoat has no forwarding (its rooms leave forward_from/forward_to off).
            Command::ForwardMessage { .. } => Vec::new(),
            Command::MarkUnread { room, last_read } => {
                let channel = room.raw.to_string();
                // Before the first message: everything is unread. ULIDs sort,
                // so the empty id is before them all.
                let last = last_read.map(|m| m.0.to_string()).unwrap_or_default();
                self.store.mark_unread_after(&channel, &last);
                if !last.is_empty() {
                    self.net.send(Cmd::Message(MessageCmd::Ack { channel, message: last }));
                }
                let mut out = Vec::new();
                self.sync_rooms(&mut out);
                out
            }
            Command::MarkRead { room, last } => {
                let channel = room.raw.to_string();
                // Up to the channel's newest message, as the official client's
                // `channel.ack()` (its lastMessageId): a deleted or unshown
                // newest message would otherwise keep the chat unread for good.
                // ULIDs sort by time.
                let message = self
                    .store
                    .channels
                    .get(&channel)
                    .and_then(|c| c.last_message_id.clone())
                    .filter(|newest| newest.as_str() > last.0.as_ref())
                    .unwrap_or_else(|| last.0.to_string());
                self.store.mark_read(&channel, &message);
                self.net.send(Cmd::Message(MessageCmd::Ack { channel, message }));
                let mut out = Vec::new();
                self.sync_rooms(&mut out);
                out
            }
            Command::SetActivity(_) | Command::LoadThreads { .. } | Command::LoadForum { .. }
            | Command::LoadServerEvents { .. } | Command::SetServerEventInterest { .. } | Command::LoadModerationLog { .. } => Vec::new(),
        }
    }
}
