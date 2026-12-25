// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Godwit contributors
//! Calls as the app sees them.

use godwit_core::call::{CallMember, CallVideo};

use super::*;

/// Chats whose calls we can join. A meeting's needs its organiser's details;
/// channels' calls need their post, which isn't done yet.
pub(super) fn has_calls(c: &Conversation) -> bool {
    matches!(c.kind, Kind::Direct(_) | Kind::Group)
        && c.id.starts_with("19:")
        && (!c.id.starts_with("19:meeting_") || c.meeting.is_some())
}

/// A call message older than this with no end after it is one we missed the
/// end of, not a call still going.
const CALL_AT_MOST_MS: i64 = 12 * 60 * 60 * 1000;

/// Whether an `Event/Call` message's XML says the call is over, and who it
/// lists (purple-teams reads the same `partlist`).
fn call_message(content: &str) -> (bool, Vec<(String, String)>) {
    let parts = content
        .split("<part ")
        .skip(1)
        .filter_map(|part| {
            let mri = part.split_once("identity=\"")?.1.split('"').next()?;
            let name = part
                .split_once("<displayName>")
                .and_then(|(_, rest)| rest.split_once("</displayName>"))
                .map_or("", |(name, _)| name);
            Some((mri.to_owned(), name.replace("&amp;", "&")))
        })
        .collect();
    (content.contains("<ended"), parts)
}

impl TeamsAccount {
    /// Teams says a call started or ended with a message in its chat: shows
    /// the chat as having a call, or not (sent out by the next flush).
    pub(super) fn note_call(&mut self, conversation: &str, m: &Value) {
        // The chat service and its aggregator spell the key differently.
        let kind = m["messagetype"].as_str().or_else(|| m["messageType"].as_str());
        if !kind.is_some_and(|k| k.starts_with("Event/Call")) {
            return;
        }
        let Some(at) = m["id"].as_str().and_then(|id| id.parse::<i64>().ok()) else {
            return;
        };
        let Some(room) = self.room_id(conversation) else {
            return;
        };
        if self.live_calls.get(conversation).is_some_and(|(seen, _)| *seen >= at) {
            return;
        }
        let (ended, mut people) = call_message(m["content"].as_str().unwrap_or_default());
        let live = !ended && crate::api::now_ms() - at < CALL_AT_MOST_MS;
        let was_live = self
            .live_calls
            .insert(conversation.to_owned(), (at, live))
            .is_some_and(|(_, live)| live);
        // Nothing private: whether calls are being noticed at all.
        eprintln!("note: Teams call message seen (still going: {live})");
        if live && let Some(c) = self.conversations.get_mut(conversation) {
            c.hidden = false;
        }
        if !live && !was_live {
            return;
        }
        // A start that lists nobody still names who wrote it.
        if live
            && people.is_empty()
            && let Some(author) = m["from"].as_str().and_then(mri)
        {
            people.push((author, String::new()));
        }
        if !live {
            people.clear();
        }
        let members = people
            .into_iter()
            .map(|(who, name)| CallMember {
                avatar_url: self.picture(&who).map(Into::into),
                name: if name.is_empty() { self.name(&who) } else { name }.into(),
                user: UserId::new(room.account.clone(), who),
                speaking: false,
                muted: false,
                deafened: false,
                stage: None,
                video: false,
                streaming: false,
            })
            .collect();
        self.call_news.push(Event::VoiceOccupants { room, members });
    }

    pub(super) fn join(&self, conversation: &str) -> Option<calls::Join> {
        let c = self.conversations.get(conversation).filter(|c| has_calls(c))?;
        Some(calls::Join {
            thread: c.id.clone(),
            me: self.me.clone(),
            my_name: self.name(&self.me),
            ring: match &c.kind {
                Kind::Direct(with) => Some((with.clone(), self.name(with))),
                _ => None,
            },
            meeting: c.meeting.clone(),
            settings: self.voice_settings.clone(),
        })
    }

    pub(super) fn call_event(&mut self, call: u64, event: CallEvent, out: &mut Vec<Event>) {
        let (Some((current, room)), Some(account)) = (self.call.clone(), self.account.clone()) else {
            return;
        };
        if call != current {
            return;
        }
        match event {
            CallEvent::Connected => out.push(Event::CallConnected { room }),
            CallEvent::Members(people) => {
                let members = people
                    .into_iter()
                    .map(|p| CallMember {
                        avatar_url: self.picture(&p.mri).map(Into::into),
                        name: if p.name.is_empty() { self.name(&p.mri) } else { p.name }.into(),
                        user: UserId::new(account.clone(), p.mri),
                        speaking: p.speaking,
                        muted: p.muted,
                        deafened: false,
                        stage: None,
                        video: false,
                        streaming: false,
                    })
                    .collect();
                out.push(Event::CallMembers { room, members });
            }
            CallEvent::Screen(sharer) => out.push(Event::CallVideos {
                room,
                videos: sharer
                    .into_iter()
                    .map(|mri| CallVideo {
                        sid: calls::SCREEN_SID.to_owned(),
                        user: UserId::new(account.clone(), mri),
                        screen_share: true,
                    })
                    .collect(),
            }),
            CallEvent::Ended(reason) => {
                self.call = None;
                out.push(Event::CallEnded {
                    room,
                    reason: reason.map(Into::into),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_message_says_who_and_whether_it_ended() {
        let start = r#"<partlist alt=""><part identity="8:orgid:b"><name>8:orgid:b</name><displayName>Bea &amp; Co</displayName></part></partlist>"#;
        assert_eq!(
            call_message(start),
            (false, vec![("8:orgid:b".to_owned(), "Bea & Co".to_owned())])
        );
        assert!(call_message("<ended/><partlist></partlist>").0);
    }
}
