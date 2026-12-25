// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Godwit contributors
//! Audio calls in chats, with others' shared screens. Everything goes through
//! Teams' media server, 1:1 calls too. The order of a call follows rusty-teams
//! (MIT, `crates/calling/src/call`: https://github.com/danieldaeschle/rusty-teams):
//! offer, `epconv`, the server's `acceptance` callback, then its
//! renegotiations; a screen is only sent once asked for.
//!
//! Not done: our camera and screen, others' cameras, incoming rings, channel
//! calls and meetings joined by link.

pub mod signal;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use godwit_voice::call::VoiceSettings;
use godwit_voice::peer::{IceServer, Peer, PeerEvent, RtcConfiguration, RtcVideoTrack};
use reqwest::Method;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::api::Api;
use signal::{Callbacks, Me, Roster};

const NET: &str = "teams";
const TOKENS: &str = "https://teams.microsoft.com/trap/tokens";
const RELAY: &str = "gateway-world.az.relay.teams.cloud.microsoft";
/// The receive lines between the camera and the screen (mids 2 to 10).
const SLOTS: usize = 9;
const SHARE_MID: &str = "11";
/// The web client's name for itself to the calling services.
const CLIENT: &str = "SkypeSpaces/1415/26091712213/os=windows; osVer=NT 10.0; deviceType=computer; browser=chrome; browserVer=155.0.0.0/TsCallingVersion=2026.36.01.5/Ovb=97a9cc3f0dd74681da27f28dfcebcf05da30ef6e";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(45);
/// What watched screens are keyed by in the app.
pub const SCREEN_SID: &str = "teams:screen";

pub struct Join {
    /// The chat whose call this is.
    pub thread: String,
    pub me: String,
    pub my_name: String,
    /// Whom to ring: the other person of a 1:1 chat.
    pub ring: Option<(String, String)>,
    /// A meeting's `(tenant, organiser)`.
    pub meeting: Option<(String, String)>,
    pub settings: VoiceSettings,
}

pub enum CallCmd {
    Leave,
    Muted(bool),
    Deafened(bool),
    Settings(Box<VoiceSettings>),
}

/// Someone in the call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub mri: String,
    pub name: String,
    pub muted: bool,
    pub speaking: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEvent {
    Connected,
    Members(Vec<Person>),
    /// Whose screen is shown, if anyone's.
    Screen(Option<String>),
    /// Over; `None` when we left or it ended, else why it failed.
    Ended(Option<String>),
}

/// The push connection's side of a call: what's posted to our callbacks.
pub struct Hook {
    /// `("call/acceptance", body)` and the like.
    pub news: mpsc::UnboundedSender<(String, Value)>,
    pub call_id: String,
    /// Sent back in the acknowledgement of an `acceptance`.
    pub reply: String,
}

struct Session {
    api: Arc<Api>,
    chain: String,
    token: String,
}

impl Session {
    /// A request to the calling services; `url` may come from their answers.
    async fn send(&self, what: &str, method: Method, url: &str, body: Option<&Value>) -> Result<Value> {
        let url = signal::routed(url).with_context(|| format!("{what}: not a Teams address"))?;
        let mut request = self
            .api
            .http()
            .request(method, &url)
            .bearer_auth(&self.token)
            .header("X-Microsoft-Skype-Chain-ID", &self.chain)
            .header("X-Microsoft-Skype-Message-ID", crate::backend::uuid())
            .header("X-Microsoft-Skype-Client", CLIENT)
            .header("MS-Teams-Region", self.api.region().unwrap_or("emea"))
            .header("MS-Teams-Ring", "general")
            .header("X-MS-Migration", "True");
        if url == TOKENS {
            request = request.header("api-version", "2");
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let answer = godwit_core::net::stream(NET, godwit_core::net::Class::Auth, request)
            .await
            .map_err(|_| anyhow!("{what}: can't reach Teams"))?;
        let status = answer.status().as_u16();
        let text = answer.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            // Only the service's error code and phrase: bodies may echo links.
            let v: Value = serde_json::from_str(&text).unwrap_or_default();
            let why = v["phrase"].as_str().or_else(|| v["errorCode"].as_str()).unwrap_or("");
            bail!("{what} answered {status} {} {why}", v["subCode"].as_u64().unwrap_or(0));
        }
        Ok(serde_json::from_str(&text).unwrap_or_default())
    }

    async fn post(&self, what: &str, url: &str, body: &Value) -> Result<Value> {
        self.send(what, Method::POST, url, Some(body)).await
    }

    /// The media relay's short-lived login.
    async fn relay(&self) -> Result<IceServer> {
        let v = self.send("asking for a media relay", Method::GET, TOKENS, None).await?;
        let (Some(username), Some(password)) =
            (v["tokens"][0]["username"].as_str(), v["tokens"][0]["password"].as_str())
        else {
            bail!("Teams gave no media relay.");
        };
        Ok(IceServer {
            urls: vec![
                format!("turn:{RELAY}:3478?transport=udp"),
                format!("turn:{RELAY}:443?transport=tcp"),
                format!("turns:{RELAY}:443"),
            ],
            username: username.to_owned(),
            password: password.to_owned(),
        })
    }
}

/// The screen line of the media server's description.
struct Slot {
    mid: String,
    stream: u32,
}

/// The last screen line that names a stream: a folded one expands to several.
fn screen_slot(sdp: &str, lines: &[teams_sdp::SignaledLine]) -> Option<Slot> {
    teams_sdp::stream_lines(sdp, lines)
        .ok()?
        .into_iter()
        .filter(|s| s.role == teams_sdp::LineRole::ScreenShare)
        .filter_map(|s| {
            Some(Slot {
                mid: s.browser_mid,
                stream: s.source_stream_id?,
            })
        })
        .next_back()
}

/// Sets the directions of the media sections `mids`: we only receive there.
fn receive_only(sdp: &str, mids: &[String]) -> String {
    let mut out = String::with_capacity(sdp.len());
    let mut section: Vec<&str> = Vec::new();
    let flush = |section: &mut Vec<&str>, out: &mut String| {
        let ours = section.iter().any(|l| {
            l.trim_end()
                .strip_prefix("a=mid:")
                .is_some_and(|m| mids.iter().any(|x| x == m))
        });
        for line in section.drain(..) {
            match (ours, line.trim_end()) {
                (true, "a=sendrecv") => out.push_str("a=recvonly\r\n"),
                (true, "a=sendonly") => out.push_str("a=inactive\r\n"),
                _ => out.push_str(line),
            }
        }
    };
    for line in sdp.split_inclusive('\n') {
        if line.starts_with("m=") {
            flush(&mut section, &mut out);
        }
        section.push(line);
    }
    flush(&mut section, &mut out);
    out
}

/// The call, from joining to leaving.
pub async fn run(
    api: Arc<Api>,
    join: Join,
    mut cmds: mpsc::UnboundedReceiver<CallCmd>,
    emit: impl Fn(CallEvent) + Send + Sync,
    repaint: Arc<dyn Fn() + Send + Sync>,
) {
    let call_id = crate::backend::uuid();
    let result = call(api.clone(), call_id.clone(), join, &mut cmds, &emit, repaint).await;
    api.end_call(&call_id);
    godwit_voice::video::stop(SCREEN_SID);
    emit(CallEvent::Ended(result.err().map(|e| {
        let why = format!("{e:#}");
        eprintln!("note: Teams call failed: {why}");
        why
    })));
}

struct Call {
    session: Session,
    me: Me,
    callbacks: Callbacks,
    leg: String,
    peer: Peer,
    offer_sdp: String,
    offered: teams_sdp::SignaledOffer,
    plan: teams_sdp::OfferPlan,
    links: BTreeMap<String, String>,
    conversation: BTreeMap<String, String>,
    roster: Roster,
    slot: Option<Slot>,
    videos: HashMap<String, RtcVideoTrack>,
    /// The screen being watched: who, which source, and the decoder.
    watching: Option<(String, u32, tokio::task::JoinHandle<()>)>,
    sequence: u64,
    connected: bool,
    /// We sounded like we were speaking.
    spoke: bool,
}

async fn call(
    api: Arc<Api>,
    call_id: String,
    join: Join,
    cmds: &mut mpsc::UnboundedReceiver<CallCmd>,
    emit: &(impl Fn(CallEvent) + Send + Sync),
    repaint: Arc<dyn Fn() + Send + Sync>,
) -> Result<()> {
    let token = api
        .tokens()
        .calling
        .context("This sign-in got no calling token from Microsoft.")?;
    let push = api
        .push_url()
        .context("Teams' push connection isn't up yet. Try again in a moment.")?;
    let callbacks = Callbacks::new(&push, &call_id);
    let (news_tx, mut news) = mpsc::unbounded_channel();
    api.set_call(Hook {
        news: news_tx,
        call_id,
        reply: signal::acceptance_reply(&callbacks),
    });
    let session = Session {
        api: api.clone(),
        chain: crate::backend::uuid(),
        token,
    };
    let relay = session.relay().await?;

    let (peer_tx, mut peer_events) = mpsc::unbounded_channel();
    let mut config = RtcConfiguration::default();
    config.ice_servers = vec![relay];
    let peer = Peer::with_config(&join.settings, peer_tx, config)?;
    peer.add_video_lines(SLOTS)?;
    let offer_sdp = teams_sdp::with_teams_red_payload(&peer.offer().await?);
    peer.set_local_offer(&offer_sdp).await?;
    let plan = teams_sdp::OfferPlan {
        screen_share_mids: vec![SHARE_MID.to_owned()],
        ..teams_sdp::OfferPlan::default()
    };
    let mut numbers = rand::random::<u32>;
    let offered = teams_sdp::to_teams_offer(&offer_sdp, &plan, &mut numbers)?;

    let me = Me {
        mri: join.me,
        name: join.my_name,
        endpoint: api.endpoint().to_owned(),
        participant: crate::backend::uuid(),
    };
    let leg = crate::backend::uuid().replace('-', "").to_ascii_uppercase();
    let ring = join.ring.as_ref().map(|(mri, name)| (mri.as_str(), name.as_str()));
    let meeting = join.meeting.as_ref().map(|(t, o)| (t.as_str(), o.as_str()));
    let body = signal::invitation(&me, &callbacks, &join.thread, meeting, ring, &offered.sdp, &leg);
    let mut conversation = BTreeMap::new();
    let mut roster = Roster::default();
    let mut take = |answer: &Value, roster: &mut Roster| {
        for (name, url) in answer["links"].as_object().into_iter().flatten() {
            if let Some(url) = url.as_str() {
                conversation.insert(name.clone(), url.to_owned());
            }
        }
        roster.apply(&answer["roster"]);
    };
    // A meeting is subscribed to first; its answer says where to join.
    let mut to = signal::EPCONV.to_owned();
    if let Some(meeting) = meeting {
        let body = signal::subscription(&me, &callbacks, &join.thread, meeting);
        let answer = session.post("finding the meeting", &to, &body).await?;
        take(&answer, &mut roster);
        to = answer["conversationController"]
            .as_str()
            .context("Teams didn't say where the meeting is")?
            .to_owned();
    }
    let answer = session.post("starting the call", &to, &body).await?;
    take(&answer, &mut roster);
    let mut call = Call {
        session,
        me,
        callbacks,
        leg,
        peer,
        offer_sdp,
        offered,
        plan,
        links: BTreeMap::new(),
        conversation,
        roster,
        slot: None,
        videos: HashMap::new(),
        watching: None,
        sequence: 0,
        connected: false,
        spoke: false,
    };
    // The long poll that keeps us subscribed to the conversation.
    let broker = call.conversation.get("subscribe").cloned().map(|mut url| {
        let session = Session {
            api: api.clone(),
            chain: call.session.chain.clone(),
            token: call.session.token.clone(),
        };
        tokio::spawn(async move {
            loop {
                match session.send("staying subscribed", Method::GET, &url, None).await {
                    Ok(v) => match v["nextSubscribeUrl"].as_str() {
                        Some(next) => url = next.to_owned(),
                        None => tokio::time::sleep(Duration::from_secs(10)).await,
                    },
                    Err(_) => tokio::time::sleep(Duration::from_secs(10)).await,
                }
            }
        })
    });

    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    let mut keep_alive: Option<(Instant, Duration)> = None;
    let result = loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(CallCmd::Leave) | None => break Ok(()),
                Some(CallCmd::Muted(muted)) => call.peer.set_muted(muted),
                Some(CallCmd::Deafened(deafened)) => call.peer.set_deafened(deafened),
                Some(CallCmd::Settings(settings)) => call.peer.update(&settings),
            },
            Some((event, body)) = news.recv() => match event.as_str() {
                "call/acceptance" => {
                    if let Err(e) = call.accepted(&body).await {
                        break Err(e);
                    }
                    let seconds = body["callAcceptance"]["callKeepAliveInterval"].as_u64().unwrap_or(2700).max(60);
                    let period = Duration::from_secs(seconds * 9 / 10);
                    keep_alive = Some((Instant::now() + period, period));
                    call.roster_changed(emit, repaint.clone()).await;
                }
                "call/mediaRenegotiation" => {
                    // A failed renegotiation leaves the call as it was.
                    if let Err(e) = call.renegotiate(&body).await {
                        eprintln!("note: Teams call: renegotiation failed: {e:#}");
                    }
                    call.roster_changed(emit, repaint.clone()).await;
                }
                "conversation/rosterUpdate" => {
                    if call.roster.apply(&body) {
                        call.roster_changed(emit, repaint.clone()).await;
                    }
                }
                "call/rejection" => break Err(anyhow!("Teams refused the call ({}).", end_reason(&body))),
                "call/end" | "conversation/conversationEnd" => {
                    let code = body["callEnd"]["code"].as_u64().unwrap_or(0);
                    if call.connected || code == 0 {
                        break Ok(());
                    }
                    break Err(anyhow!("The call ended before it connected ({}).", end_reason(&body)));
                }
                other => eprintln!("note: Teams call: ignoring {other}"),
            },
            Some(event) = peer_events.recv() => match event {
                PeerEvent::Connected => {
                    call.connected = true;
                    emit(CallEvent::Connected);
                    call.members(emit);
                }
                PeerEvent::Lost => break Err(anyhow!("The call's media connection was lost.")),
                PeerEvent::Track { track, .. } => call.peer.play(track, "teams".to_owned()),
                // A screen's track can arrive after the roster naming its sharer.
                PeerEvent::Video { track, mid } => {
                    call.videos.insert(mid, track);
                    call.roster_changed(emit, repaint.clone()).await;
                }
            },
            _ = tick.tick() => {
                if !call.connected && Instant::now() > deadline {
                    break Err(anyhow!("The call didn't connect."));
                }
                if let Some((at, period)) = keep_alive
                    && Instant::now() >= at
                {
                    keep_alive = Some((Instant::now() + period, period));
                    if let Some(url) = call.links.get("callLeg")
                        && let Err(e) = call.session.post("keeping the call", url, &serde_json::json!({"callParticipantUpdate": {}})).await
                    {
                        eprintln!("note: Teams call: {e:#}");
                    }
                }
                // The others arrive mixed: only our own voice is told apart.
                let (speaking, _) = call.peer.speaking();
                if speaking != call.spoke {
                    call.spoke = speaking;
                    call.members(emit);
                }
            }
        }
    };
    if let Some(broker) = broker {
        broker.abort();
    }
    if let Some((.., decoder)) = call.watching.take() {
        decoder.abort();
    }
    if let Some(url) = call.conversation.get("leave")
        && let Err(e) = tokio::time::timeout(
            Duration::from_secs(5),
            call.session.post("leaving", url, &signal::leave(&call.me)),
        )
        .await
        .unwrap_or_else(|_| Err(anyhow!("leaving timed out")))
    {
        eprintln!("note: Teams call: {e:#}");
    }
    result
}

fn end_reason(body: &Value) -> String {
    let end = if body["callEnd"].is_object() {
        &body["callEnd"]
    } else {
        &body["callRejection"]
    };
    format!(
        "{} {}",
        end["code"].as_u64().unwrap_or(0),
        end["phrase"].as_str().unwrap_or("no reason given")
    )
}

impl Call {
    /// The media server's answer to our offer.
    async fn accepted(&mut self, body: &Value) -> Result<()> {
        let accepted = &body["callAcceptance"];
        let sdp = accepted["mediaContent"]["blob"]
            .as_str()
            .context("Teams' acceptance had no media description")?;
        let answer = teams_sdp::to_browser_answer(sdp, &self.offered, &self.offer_sdp)?;
        self.peer.set_remote_answer(&answer).await?;
        self.links.extend(signal::links(body));
        self.slot = screen_slot(sdp, &self.offered.lines);
        eprintln!(
            "note: Teams call: accepted; screen slot {}, request link {}",
            self.slot.is_some(),
            self.links.contains_key("applyChannelParameters")
        );
        Ok(())
    }

    /// The media server's new offer: answered on the same connection.
    async fn renegotiate(&mut self, body: &Value) -> Result<()> {
        let holder = signal::media_holder(body).context("no media description")?;
        let sdp = holder["mediaContent"]["blob"]
            .as_str()
            .context("no media description")?;
        self.links.extend(signal::links(body));
        let remote = teams_sdp::translate_offer(sdp, Some(&self.plan))?;
        let shares: Vec<String> = remote
            .lines
            .iter()
            .filter(|l| l.role == teams_sdp::LineRole::ScreenShare)
            .flat_map(|l| l.browser_mids.iter().cloned())
            .collect();
        let answer = self
            .peer
            .answer_offer(&remote.browser_sdp, |answer| receive_only(&answer, &shares))
            .await?;
        let mut numbers = rand::random::<u32>;
        let signaled = teams_sdp::to_teams_answer(&answer, &remote, &mut numbers)?;
        let url = self
            .links
            .get("mediaAnswer")
            .context("no address for the media answer")?;
        let reply = self
            .session
            .post(
                "answering the media server",
                url,
                &signal::media_answer(&self.me, &self.callbacks, &signaled.sdp, &self.leg),
            )
            .await?;
        self.links.extend(signal::links(&reply));
        if let Some(slot) = screen_slot(sdp, &remote.lines) {
            self.slot = Some(slot);
        }
        Ok(())
    }

    fn members(&self, emit: &(impl Fn(CallEvent) + Send + Sync)) {
        let mut people: Vec<Person> = self
            .roster
            .0
            .iter()
            .filter(|(mri, _)| **mri != self.me.mri)
            .map(|(mri, m)| Person {
                mri: mri.clone(),
                name: m.name.clone(),
                muted: m.muted,
                speaking: false,
            })
            .collect();
        people.insert(
            0,
            Person {
                mri: self.me.mri.clone(),
                name: self.me.name.clone(),
                muted: false,
                speaking: self.spoke,
            },
        );
        emit(CallEvent::Members(people));
    }

    /// Tells the app who is in, and asks for a screen when someone starts
    /// sharing (or stops asking when they stop).
    async fn roster_changed(
        &mut self,
        emit: &(impl Fn(CallEvent) + Send + Sync),
        repaint: Arc<dyn Fn() + Send + Sync>,
    ) {
        self.members(emit);
        let wanted = self
            .roster
            .sharing(&self.me.mri)
            .map(|(mri, source)| (mri.to_owned(), source));
        let current = self.watching.as_ref().map(|(mri, source, _)| (mri.clone(), *source));
        if wanted == current {
            return;
        }
        let (Some(slot), Some(url)) = (&self.slot, self.links.get("applyChannelParameters")) else {
            return;
        };
        let Some(track) = self.videos.get(&slot.mid) else {
            return;
        };
        self.sequence += 1;
        let source = wanted.as_ref().map(|(_, source)| *source);
        let body = signal::screen_request(&slot.mid, slot.stream, source, self.sequence);
        if let Err(e) = self.session.post("asking for the shared screen", url, &body).await {
            eprintln!("note: Teams call: {e:#}");
            return;
        }
        if let Some((.., decoder)) = self.watching.take() {
            decoder.abort();
        }
        emit(CallEvent::Screen(None));
        if let Some((mri, source)) = wanted {
            let decoder = godwit_voice::video::watch_rtc(track.clone(), SCREEN_SID.to_owned(), repaint);
            emit(CallEvent::Screen(Some(mri.clone())));
            self.watching = Some((mri, source, decoder));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_named_sections_stop_sending() {
        let sdp = "v=0\r\nm=audio 9 x 1\r\na=mid:0\r\na=sendrecv\r\nm=video 9 x 2\r\na=sendrecv\r\na=mid:11\r\n";
        let out = receive_only(sdp, &["11".to_owned()]);
        assert_eq!(out, sdp.replace("a=sendrecv\r\na=mid:11", "a=recvonly\r\na=mid:11"));
    }
}
