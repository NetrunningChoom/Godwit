// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Godwit contributors
//! What a Teams call says and hears: the callback addresses, the request
//! bodies and the participant list. The shapes are rusty-teams' (MIT,
//! `crates/calling/src/{signaling,trouter_events,roster,video_layout}.rs`:
//! https://github.com/danieldaeschle/rusty-teams).

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

/// Where a conversation is created or joined.
pub const EPCONV: &str = "https://api.flightproxy.teams.microsoft.com/api/v2/epconv";
/// The proxy that reaches the calling backends (`*.skype.com`) from outside.
const PROXY: &str = "https://api.flightproxy.teams.microsoft.com/api/v2/ep";
/// Capability bit sets the web client announces.
const ENDPOINT_CAPABILITIES: u64 = 73463;
const CLIENT_CAPABILITIES: u64 = 47_150_826;
const SDP_TYPE: &str = "application/sdp-ngc-1.0";

/// The address a request for `url` goes to, or `None` when it isn't
/// Microsoft's: our token only goes there. `url` comes from server answers.
pub fn routed(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let host = authority.strip_suffix(":443").unwrap_or(authority).to_ascii_lowercase();
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return None;
    }
    if host == "teams.microsoft.com" || host.ends_with(".teams.microsoft.com") {
        Some(url.to_owned())
    } else if host.ends_with(".skype.com") {
        Some(format!("{PROXY}/{host}{path}"))
    } else {
        None
    }
}

/// Callback addresses made up under the push connection's own; Teams routes
/// what's posted to them back over that connection.
#[derive(Clone, Debug)]
pub struct Callbacks {
    base: String,
}

impl Callbacks {
    pub fn new(push_url: &str, call_id: &str) -> Self {
        Self {
            base: format!("{}/callAgent/{call_id}/", push_url.trim_end_matches('/')),
        }
    }

    fn links(&self, scope: &str, events: &[&str]) -> Map<String, Value> {
        events
            .iter()
            .map(|event| {
                let tag = format!("{:08x}", rand::random::<u32>());
                (
                    (*event).to_owned(),
                    Value::String(format!("{}{tag}/{scope}/{event}/", self.base)),
                )
            })
            .collect()
    }
}

/// `(call id, "scope/event")` of a callback's address.
pub fn callback(url: &str) -> Option<(&str, String)> {
    let (_, path) = url.split_once("callAgent/")?;
    let mut parts = path.trim_end_matches('/').split('/');
    let (call, _tag, scope, event) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    Some((call, format!("{scope}/{event}")))
}

/// Us, as the calling service names a participant.
#[derive(Clone, Debug)]
pub struct Me {
    pub mri: String,
    pub name: String,
    pub endpoint: String,
    pub participant: String,
}

impl Me {
    pub fn wire(&self) -> Value {
        json!({
            "id": self.mri,
            "displayName": self.name,
            "endpointId": self.endpoint,
            "participantId": self.participant,
            "languageId": "en-US",
        })
    }
}

const CONVERSATION_EVENTS: [&str; 11] = [
    "conversationEnd",
    "conversationUpdate",
    "localParticipantUpdate",
    "addParticipantSuccess",
    "addParticipantFailure",
    "addModalitySuccess",
    "addModalityFailure",
    "confirmUnmute",
    "receiveMessage",
    "contentSharingUpdate",
    "contentSharingEnd",
];

/// What we ask for and may do: listen, speak and watch screens.
fn modalities() -> Value {
    json!(["Audio", "ScreenViewer"])
}

fn media_content(sdp: &str, leg: &str) -> Value {
    json!({"contentType": SDP_TYPE, "blob": sdp, "clientLocation": "DE", "mediaLegId": leg})
}

fn controller_links(callbacks: &Callbacks) -> Map<String, Value> {
    callbacks.links("call", &["controlVideoStreaming", "csrcInfo"])
}

fn roster_request(callbacks: &Callbacks) -> Value {
    json!({"type": "Delta", "rosterUpdate": callbacks.links("conversation", &["rosterUpdate"])["rosterUpdate"]})
}

fn conversation_request(callbacks: &Callbacks, ringing: bool) -> Value {
    json!({
        "conversationType": null,
        "subject": null,
        "suppressDialout": !ringing,
        "roster": roster_request(callbacks),
        "properties": {
            "allowConversationWithoutHost": true,
            "enableGroupCallEventMessages": true,
            "enableGroupCallUpgradeMessage": false,
            "enableGroupCallMeetupGeneration": false,
        },
        "links": callbacks.links("conversation", &CONVERSATION_EVENTS),
    })
}

fn endpoint_state() -> Value {
    json!({
        "endpointStateSequenceNumber": 2,
        "endpointProperties": {"additionalEndpointProperties": {"infoShownInReportMode": "FullInformation"}},
    })
}

/// A meeting's chat, as its calls name it (`"0"` is the meeting itself).
fn group_chat(thread: &str, meeting: Option<(&str, &str)>) -> Value {
    json!({"threadId": thread, "messageId": meeting.map(|_| "0")})
}

fn meeting_info(meeting: Option<(&str, &str)>) -> Value {
    meeting.map_or(
        Value::Null,
        |(tenant, organiser)| json!({"tenantId": tenant, "organizerId": organiser}),
    )
}

/// Watches meeting `(tenant, organiser)`'s roster, before joining it.
pub fn subscription(me: &Me, callbacks: &Callbacks, thread: &str, meeting: (&str, &str)) -> Value {
    json!({
        "conversationRequest": {
            "roster": roster_request(callbacks),
            "properties": conversation_request(callbacks, false)["properties"],
            "links": callbacks.links("conversation", &CONVERSATION_EVENTS),
        },
        "participants": {"from": me.wire()},
        "groupChat": group_chat(thread, Some(meeting)),
        "meetingInfo": meeting_info(Some(meeting)),
        "endpointState": endpoint_state(),
    })
}

/// Starts or joins the call of chat `thread`. `ring` rings that person (a
/// 1:1 call); without it nobody's phone rings.
pub fn invitation(
    me: &Me,
    callbacks: &Callbacks,
    thread: &str,
    meeting: Option<(&str, &str)>,
    ring: Option<(&str, &str)>,
    offer: &str,
    leg: &str,
) -> Value {
    let to: Vec<Value> = ring
        .iter()
        .map(|(mri, name)| json!({"id": mri, "displayName": name}))
        .collect();
    let mut content = media_content(offer, leg);
    content["mediaDescriptions"] = json!({"descriptions": [], "requestId": 1});
    json!({
        "conversationRequest": conversation_request(callbacks, !to.is_empty()),
        "contentSharing": null,
        "participants": {"from": me.wire(), "to": to},
        "capabilities": null,
        "endpointCapabilities": ENDPOINT_CAPABILITIES,
        "clientEndpointCapabilities": CLIENT_CAPABILITIES,
        "endpointMetadata": {"holographicCapabilities": 3},
        "groupContext": null,
        "groupChat": group_chat(thread, meeting),
        "meetingInfo": meeting_info(meeting),
        "meetingData": null,
        "endpointState": endpoint_state(),
        "callInvitation": {
            "callModalities": modalities(),
            "replaces": null,
            "transferor": null,
            "clientTransferContext": null,
            "customContext": null,
            "links": callbacks.links("call", &["progress", "mediaAnswer", "acceptance", "redirection", "end"]),
            "clientContentForMediaController": controller_links(callbacks),
            "pstnContent": {"emergencyCallCountry": "", "platformName": crate::api::USER_AGENT, "publicApiCall": false},
            "emergencyContent": null,
            "mediaContent": content,
        },
    })
}

/// The body our acknowledgement of an `acceptance` callback carries.
pub fn acceptance_reply(callbacks: &Callbacks) -> String {
    json!({"callAcceptanceAcknowledgement": {"links": callbacks.links(
        "call",
        &[
            "mediaRenegotiation",
            "transfer",
            "replacement",
            "balanceUpdate",
            "retargetCompletion",
            "controlVideoStreaming",
            "updateMediaDescriptions",
        ],
    )}})
    .to_string()
}

/// Our answer to the media server's new offer.
pub fn media_answer(me: &Me, callbacks: &Callbacks, answer: &str, leg: &str) -> Value {
    json!({"mediaAnswer": {
        "callModalities": modalities(),
        "sender": me.wire(),
        "links": callbacks.links("call", &["mediaAcknowledgement"]),
        "clientContentForMediaController": controller_links(callbacks),
        "mediaContent": media_content(answer, leg),
    }})
}

pub fn leave(me: &Me) -> Value {
    json!({
        "participants": {"from": me.wire()},
        "conversationTransactionEnd": {"reason": "noError", "code": 0, "phrase": "ConversationEndNoModalityConnected"},
        "callTransactionEnd": {"code": 0, "subCode": 0, "phrase": "CallEndReasonLocalUserInitiated", "resultCategories": ["Success"]},
    })
}

/// Asks for the screen shared as `source` (none: stop) in the slot
/// `(mid, stream)`, at up to 1080p and 15 frames a second.
pub fn screen_request(mid: &str, stream: u32, source: Option<u32>, sequence: u64) -> Value {
    let control = json!({"controlVideoStreaming": {
        "sequenceNumber": sequence,
        "controlInfo": {
            "sourceId": source.map_or(-1, i64::from),
            "streamMsid": stream,
            "fmtParams": [{"max-fs": 8160, "max-mbps": 135_000, "max-fps": 1500, "profile-level-id": "64001f"}],
        },
    }});
    json!({"applyChannelParameters": {"multiChannelParameter": {
        "mids": [mid],
        "mediaParameter": control.to_string(),
    }}})
}

/// Every `name: "https://…"` under any `links` object of `body`.
pub fn links(body: &Value) -> BTreeMap<String, String> {
    fn walk(value: &Value, depth: usize, out: &mut BTreeMap<String, String>) {
        let Some(map) = value.as_object() else {
            return;
        };
        for (key, child) in map {
            if key == "links" {
                for (name, url) in child.as_object().into_iter().flatten() {
                    if let Some(url) = url.as_str() {
                        out.insert(name.clone(), url.to_owned());
                    }
                }
            } else if depth < 4 {
                walk(child, depth + 1, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(body, 0, &mut out);
    out
}

/// The object of `body` (itself or a child) holding `mediaContent`.
pub fn media_holder(body: &Value) -> Option<&Value> {
    if body.get("mediaContent").is_some() {
        return Some(body);
    }
    body.as_object()?.values().find(|v| v.get("mediaContent").is_some())
}

/// Someone in the call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub muted: bool,
    /// The source of their shared screen, while they share one.
    pub screen: Option<u32>,
    version: u64,
}

/// Who is in the call, by MRI.
#[derive(Debug, Default)]
pub struct Roster(pub BTreeMap<String, Member>);

impl Roster {
    /// Takes a roster update or snapshot; true when something changed.
    pub fn apply(&mut self, body: &Value) -> bool {
        let before = self.0.clone();
        for (mri, p) in body["participants"].as_object().into_iter().flatten() {
            if p.is_null() || p["state"] == "inactive" {
                self.0.remove(mri);
                continue;
            }
            let previous = self.0.get(mri);
            let version = p["version"].as_u64().unwrap_or(0);
            if previous.is_some_and(|m| version < m.version) {
                continue;
            }
            let name = p["details"]["displayName"]
                .as_str()
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .or_else(|| previous.map(|m| m.name.clone()))
                .unwrap_or_default();
            // Updates without endpoints only change the person, not their media.
            let Some(endpoints) = p["endpoints"].as_object() else {
                if let Some(m) = self.0.get_mut(mri) {
                    m.name = name;
                    m.version = version;
                }
                continue;
            };
            let calls: Vec<&Value> = endpoints
                .values()
                .map(|e| &e["call"])
                .filter(|c| c.is_object())
                .collect();
            if calls.is_empty() {
                // In the lobby, or only watching the roster: not in the call.
                self.0.remove(mri);
                continue;
            }
            let streams = || {
                calls
                    .iter()
                    .flat_map(|c| c["mediaStreams"].as_array().into_iter().flatten())
            };
            let screen = streams()
                .filter(|s| {
                    s["type"] == "applicationsharing-video"
                        || (s["type"] == "video" && s["label"] == "applicationsharing-video")
                })
                .filter(|s| matches!(s["direction"].as_str(), Some("sendonly" | "sendrecv")))
                .find_map(|s| {
                    let id = &s["sourceId"];
                    id.as_u64()
                        .or_else(|| id.as_str()?.parse().ok())
                        .and_then(|id| u32::try_from(id).ok())
                });
            let muted = endpoints.values().filter(|e| e["call"].is_object()).all(|e| {
                e["endpointState"]["state"]["isMuted"] == true
                    || e["call"]["mediaStreams"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|s| s["type"] == "audio" && s["serverMuted"] == true)
            });
            self.0.insert(
                mri.clone(),
                Member {
                    name,
                    muted,
                    screen,
                    version,
                },
            );
        }
        self.0 != before
    }

    /// Whose screen is shown: the first person sharing other than us.
    pub fn sharing(&self, me: &str) -> Option<(&str, u32)> {
        self.0
            .iter()
            .filter(|(mri, _)| mri.as_str() != me)
            .find_map(|(mri, m)| Some((mri.as_str(), m.screen?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_only_go_to_microsoft() {
        assert_eq!(
            routed("https://teams.microsoft.com/trap/tokens").as_deref(),
            Some("https://teams.microsoft.com/trap/tokens")
        );
        assert_eq!(
            routed("https://cc.euno.cc.skype.com/cc/v1/x?i=2").as_deref(),
            Some("https://api.flightproxy.teams.microsoft.com/api/v2/ep/cc.euno.cc.skype.com/cc/v1/x?i=2")
        );
        for url in [
            "http://teams.microsoft.com/x",
            "https://evil.example/x.teams.microsoft.com",
            "https://evil.example?.skype.com",
            "https://a.teams.microsoft.com:x@evil.example/",
            "https://evil.example\\.teams.microsoft.com/x",
            "https://skype.com.evil.example/x",
        ] {
            assert_eq!(routed(url), None, "{url}");
        }
    }

    #[test]
    fn callbacks_come_back_as_their_call_and_event() {
        let callbacks = Callbacks::new("https://x.trouter.teams.microsoft.com/v4/f/abc/", "call-1");
        let links = callbacks.links("call", &["acceptance"]);
        let url = links["acceptance"].as_str().expect("a link");
        assert_eq!(callback(url), Some(("call-1", "call/acceptance".to_owned())));
        assert_eq!(callback("/v4/f/abc/messaging"), None);
    }

    #[test]
    fn the_roster_tells_who_is_in_and_who_shares() {
        let mut roster = Roster::default();
        let joined = json!({"participants": {"8:orgid:bea": {"version": 2, "details": {"displayName": "Bea"},
            "endpoints": {"e": {"endpointState": {"state": {"isMuted": true}}, "call": {"mediaStreams": [
                {"type": "applicationsharing-video", "direction": "sendonly", "sourceId": 212}]}}}}}});
        assert!(roster.apply(&joined));
        assert_eq!(roster.sharing("8:orgid:me"), Some(("8:orgid:bea", 212)));
        assert!(roster.0["8:orgid:bea"].muted);
        assert_eq!(roster.sharing("8:orgid:bea"), None);
        assert!(!roster.apply(&joined));
        assert!(roster.apply(&json!({"participants": {"8:orgid:bea": {"state": "inactive"}}})));
        assert!(roster.0.is_empty());
    }

    #[test]
    fn only_a_one_to_one_call_rings_anyone() {
        let me = Me {
            mri: "8:orgid:me".into(),
            name: "Me".into(),
            endpoint: "e".into(),
            participant: "p".into(),
        };
        let callbacks = Callbacks::new("https://t.example", "c");
        let group = invitation(&me, &callbacks, "19:g@thread.v2", None, None, "v=0", "leg");
        assert_eq!(group["conversationRequest"]["suppressDialout"], true);
        assert_eq!(group["participants"]["to"], json!([]));
        let one = invitation(
            &me,
            &callbacks,
            "19:d",
            None,
            Some(("8:orgid:bea", "Bea")),
            "v=0",
            "leg",
        );
        let meeting = invitation(&me, &callbacks, "19:meeting_x", Some(("t", "o")), None, "v=0", "leg");
        assert_eq!(meeting["meetingInfo"], json!({"tenantId": "t", "organizerId": "o"}));
        assert_eq!(meeting["groupChat"]["messageId"], "0");
        assert_eq!(one["participants"]["to"][0]["id"], "8:orgid:bea");
    }

    #[test]
    fn links_are_found_at_any_depth() {
        let body = json!({"callAcceptance": {"links": {"callLeg": "https://a"}, "x": {"links": {"b": "https://b"}}}});
        assert_eq!(links(&body).len(), 2);
    }
}
