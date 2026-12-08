//! Turns library events into `StoreEvent`s, one at a time and in arrival
//! order, so an edit or reaction never reaches the store before its message.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::mpsc;
use wa_types::{CallOutcome, GroupChangeKind, MessageChange, NameSource, ReceiptKind, StoreEvent};
use whatsapp_rust::prelude::*;
use whatsapp_rust::types::events::LazyHistorySync;
use whatsapp_rust::wacore::store::traits::{MsgSecretEntry, MsgSecretStore};
use whatsapp_rust::wacore::stanza::groups::{GroupNotificationAction, GroupParticipantInfo};
use whatsapp_rust::wacore::types::call::CallAction;
use whatsapp_rust::wacore::types::presence::{ChatActivity, PresenceStatus};
use whatsapp_rust::wacore_binary::JidExt;
use whatsapp_rust::wacore::types::presence::ReceiptType;
use whatsapp_rust::{AppStateResyncMode, MessageSecret, PollVoteCiphertext, Server, Timestamp, WAPatchName};

use crate::Shared;
use crate::presence;
use crate::convert::{self, Origin};

/// Marks that the one-time full read of chat settings (mute, archive, pin,
/// read marks, stars, labels, deletes) is done, like the Go bridge's
/// `phone_state_synced` meta key. A new name from v0.2: stores read before
/// stars, labels and deletes were kept read everything once more.
const SETTINGS_SYNCED: &str = "wa-client-phone-state-synced";

#[derive(Default)]
pub(crate) struct State {
    /// Poll ID -> (creator, secret) for polls this computer sent
    own_polls: Mutex<HashMap<String, (Jid, [u8; 32])>>,
    /// Last push name sent to the store per JID
    push_names: Mutex<HashMap<String, String>>,
    /// LID <-> phone pairs already reported
    lid_phone: Mutex<HashSet<(String, String)>>,
    /// Groups whose name was looked up this run
    named_groups: Mutex<HashSet<String>>,
    settings_sync_started: std::sync::atomic::AtomicBool,
    /// Typing and online status while a watch runs
    pub(crate) presence: Mutex<presence::Watch>,
    /// Answers to group, person and blocklist questions, for 10 minutes
    pub(crate) lookups: crate::lookups::Cache,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) fn time_of(t: Timestamp) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(t.as_millis()).unwrap_or_else(Utc::now)
}

pub(crate) async fn run(shared: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<Arc<Event>>) {
    while let Some(event) = rx.recv().await {
        handle(&shared, &event).await;
    }
}

async fn handle(shared: &Arc<Shared>, event: &Event) {
    match event {
        Event::Connected(_) => {
            log::info!("Connected to WhatsApp");
            shared.connected.store(true, Ordering::Relaxed);
            start_settings_sync(shared);
        }
        Event::Disconnected(_) => {
            shared.connected.store(false, Ordering::Relaxed);
            log::info!("Disconnected from WhatsApp; the library reconnects on its own");
        }
        Event::LoggedOut(_) => {
            shared.logged_out.store(true, Ordering::Relaxed);
            log::error!("WhatsApp logged this device out. Link this computer again.");
        }
        Event::Messages(batch) => {
            for m in batch.iter() {
                inbound(shared, m).await;
            }
        }
        Event::HistorySync(h) => history(shared, h).await,
        Event::Receipt(r) => {
            // Receipts from your own devices are about their messages, not yours
            if r.source.is_from_me {
                return;
            }
            let kind = match r.r#type {
                ReceiptType::Delivered => ReceiptKind::Delivered,
                ReceiptType::Read => ReceiptKind::Read,
                ReceiptType::Played => ReceiptKind::Played,
                _ => return,
            };
            shared
                .emit(StoreEvent::Receipt {
                    chat_jid: r.source.chat.to_non_ad_string(),
                    message_ids: r.message_ids.iter().map(|id| id.to_string()).collect(),
                    kind,
                    at: time_of(r.timestamp),
                })
                .await;
        }
        Event::MuteUpdate(u) => {
            let mute = convert::mute_value(u.action.muted.unwrap_or_default(), u.action.mute_end_timestamp);
            shared
                .emit(StoreEvent::ChatSettings { jid: u.jid.to_non_ad_string(), mute: Some(mute), archived: None, pinned: None })
                .await;
        }
        Event::ArchiveUpdate(u) => {
            shared
                .emit(StoreEvent::ChatSettings {
                    jid: u.jid.to_non_ad_string(),
                    mute: None,
                    archived: Some(u.action.archived.unwrap_or_default()),
                    pinned: None,
                })
                .await;
        }
        Event::PinUpdate(u) => {
            shared
                .emit(StoreEvent::ChatSettings {
                    jid: u.jid.to_non_ad_string(),
                    mute: None,
                    archived: None,
                    pinned: Some(u.action.pinned.unwrap_or_default()),
                })
                .await;
        }
        Event::MarkChatAsReadUpdate(u) => {
            let chat_jid = u.jid.to_non_ad_string();
            if u.action.read != Some(true) {
                shared.emit(StoreEvent::MarkedUnread { chat_jid, unread: true }).await;
                return;
            }
            let last = u.action.message_range.as_option().and_then(|r| r.last_message_timestamp);
            shared.emit(StoreEvent::ReadUntil { chat_jid, until: range_end(last, u.timestamp) }).await;
        }
        Event::StarUpdate(u) => {
            shared
                .emit(StoreEvent::Star {
                    chat_jid: u.chat_jid.to_non_ad_string(),
                    message_id: u.message_id.clone(),
                    starred: u.action.starred.unwrap_or_default(),
                })
                .await;
        }
        Event::DeleteMessageForMeUpdate(u) => {
            shared
                .emit(StoreEvent::DeleteForMe {
                    chat_jid: u.chat_jid.to_non_ad_string(),
                    message_id: u.message_id.clone(),
                    from_full_sync: u.from_full_sync,
                })
                .await;
        }
        Event::ClearChatUpdate(u) => {
            let last = u.action.message_range.as_option().and_then(|r| r.last_message_timestamp);
            shared
                .emit(StoreEvent::ClearChat {
                    chat_jid: u.jid.to_non_ad_string(),
                    until: range_end(last, u.timestamp),
                    delete_chat: false,
                    from_full_sync: u.from_full_sync,
                })
                .await;
        }
        Event::DeleteChatUpdate(u) => {
            let last = u.action.message_range.as_option().and_then(|r| r.last_message_timestamp);
            shared
                .emit(StoreEvent::ClearChat {
                    chat_jid: u.jid.to_non_ad_string(),
                    until: range_end(last, u.timestamp),
                    delete_chat: true,
                    from_full_sync: u.from_full_sync,
                })
                .await;
        }
        Event::LabelEditUpdate(u) => {
            shared
                .emit(StoreEvent::Label {
                    id: u.label_id.clone(),
                    name: u.action.name.clone().unwrap_or_default(),
                    color: u.action.color.unwrap_or_default(),
                    deleted: u.action.deleted.unwrap_or_default(),
                })
                .await;
        }
        Event::LabelAssociationUpdate(u) => {
            shared
                .emit(StoreEvent::ChatLabel {
                    chat_jid: u.chat_jid.to_non_ad_string(),
                    label_id: u.label_id.clone(),
                    on: u.action.labeled.unwrap_or_default(),
                })
                .await;
        }
        Event::IncomingCall(c) => call(shared, c).await,
        Event::MissedCall(m) => {
            // An offer that rang while this computer was offline
            shared
                .emit(StoreEvent::CallOffer {
                    call_id: m.call_id.clone(),
                    caller: m.from.user.to_string(),
                    group_jid: String::new(),
                    video: false,
                    group: false,
                    at: time_of(m.timestamp),
                })
                .await;
        }
        Event::ChatPresence(p) => {
            let state = match p.state {
                ChatActivity::Typing => "typing",
                ChatActivity::RecordingAudio => "recording",
                _ => "",
            };
            presence::note_typing(&shared.state.presence, &p.source.chat.to_non_ad_string(), state);
        }
        Event::Presence(p) => {
            let last_seen = p.last_seen.map(time_of);
            presence::note_online(&shared.state.presence, &p.from.user, p.status == PresenceStatus::Available, last_seen);
        }
        Event::ContactUpdate(u) => {
            let name = u
                .action
                .full_name
                .clone()
                .filter(|n| !n.is_empty())
                .or_else(|| u.action.first_name.clone().filter(|n| !n.is_empty()));
            let lid = u.action.lid_jid.clone().or_else(|| u.jid.is_lid().then(|| u.jid.to_non_ad_string()));
            let pn = u.action.pn_jid.clone().or_else(|| (u.jid.server == Server::Pn).then(|| u.jid.to_non_ad_string()));
            let phone = pn.as_deref().map(|p| convert::user_part(p).to_string()).unwrap_or_default();
            if let Some(lid) = &lid
                && !phone.is_empty()
            {
                lid_phone(shared, lid, &phone).await;
            }
            if let Some(name) = name {
                for jid in [pn, lid].into_iter().flatten() {
                    shared
                        .emit(StoreEvent::Contact { jid, phone: phone.clone(), name: name.clone(), source: NameSource::AddressBook })
                        .await;
                }
            }
        }
        Event::GroupUpdate(u) => {
            let group_jid = u.group_jid.to_non_ad_string();
            if let GroupNotificationAction::Subject { subject, .. } = &*u.action
                && !subject.is_empty()
            {
                shared.emit(StoreEvent::Chat { jid: group_jid.clone(), name: Some(subject.clone()), last_message_time: None }).await;
            }
            if let Some(change) = group_change(&u.action) {
                let by = u.participant_pn.as_ref().or(u.participant.as_ref()).map(|j| j.user.to_string()).unwrap_or_default();
                shared.emit(StoreEvent::GroupChange { group_jid, by, at: time_of(u.timestamp), changes: vec![change] }).await;
            }
        }
        Event::BusinessStatusUpdate(u) => {
            if let Some(name) = u.verified_name.clone().filter(|n| !n.is_empty()) {
                let phone = if u.jid.server == Server::Pn { u.jid.user.to_string() } else { String::new() };
                shared
                    .emit(StoreEvent::Contact { jid: u.jid.to_non_ad_string(), phone, name, source: NameSource::Business })
                    .await;
            }
        }
        _ => {}
    }
}

/// Reports a private ID and its phone number once per run.
async fn lid_phone(shared: &Shared, lid_jid: &str, phone: &str) {
    let lid = format!("{}@lid", convert::user_part(lid_jid));
    let phone = convert::user_part(phone).to_string();
    if phone.is_empty() || lid == "@lid" {
        return;
    }
    if !lock(&shared.state.lid_phone).insert((lid.clone(), phone.clone())) {
        return;
    }
    shared.emit(StoreEvent::LidPhone { lid, phone }).await;
}

/// phonestate.go `rangeEnd`: the newest message a clear or read covered, or
/// when it happened
fn range_end(last_message_seconds: Option<i64>, at: Timestamp) -> DateTime<Utc> {
    last_message_seconds.filter(|s| *s > 0).and_then(|s| DateTime::from_timestamp(s, 0)).unwrap_or_else(|| time_of(at))
}

/// The people of a group change, by phone number when WhatsApp gives it
fn people(list: &[GroupParticipantInfo]) -> Vec<String> {
    list.iter().map(|p| p.phone_number.as_ref().unwrap_or(&p.jid).user.to_string()).collect()
}

/// extras.go `handleGroupInfo`: what a group notification changed, if it is
/// one of the changes kept
fn group_change(action: &GroupNotificationAction) -> Option<GroupChangeKind> {
    Some(match action {
        GroupNotificationAction::Subject { subject, .. } => GroupChangeKind::Name(subject.clone()),
        GroupNotificationAction::Description { description, .. } => {
            GroupChangeKind::Description(description.clone().unwrap_or_default())
        }
        GroupNotificationAction::Add { participants, .. } => GroupChangeKind::Joined(people(participants)),
        GroupNotificationAction::Remove { participants, .. } => GroupChangeKind::Left(people(participants)),
        GroupNotificationAction::Promote { participants, .. } => GroupChangeKind::MadeAdmin(people(participants)),
        GroupNotificationAction::Demote { participants, .. } => GroupChangeKind::NoLongerAdmin(people(participants)),
        GroupNotificationAction::Announce => GroupChangeKind::OnlyAdminsSend(true),
        GroupNotificationAction::NotAnnounce => GroupChangeKind::OnlyAdminsSend(false),
        GroupNotificationAction::Locked { .. } => GroupChangeKind::OnlyAdminsEditInfo(true),
        GroupNotificationAction::Unlocked => GroupChangeKind::OnlyAdminsEditInfo(false),
        GroupNotificationAction::Ephemeral { expiration, .. } => GroupChangeKind::Disappearing(*expiration),
        GroupNotificationAction::Delete { .. } => GroupChangeKind::Deleted,
        _ => return None,
    })
}

/// extras.go `handleCallEvent`: calls as WhatsApp reports them
async fn call(shared: &Shared, c: &whatsapp_rust::wacore::types::call::IncomingCall) {
    let at = c.timestamp.map(time_of).unwrap_or_else(Utc::now);
    if let Some(event) = call_event(&c.action, &c.from, at) {
        shared.emit(event).await;
    }
}

/// What a call stanza means for the calls table: offered, accepted,
/// rejected or ended (with WhatsApp's reason)
fn call_event(action: &CallAction, from: &Jid, at: DateTime<Utc>) -> Option<StoreEvent> {
    let caller = |creator: &Jid| if creator.user.is_empty() { from.user.to_string() } else { creator.user.to_string() };
    Some(match action {
        CallAction::Offer { call_id, call_creator, caller_pn, is_video, group_jid, .. } => StoreEvent::CallOffer {
            call_id: call_id.clone(),
            caller: caller_pn.as_ref().map(|p| p.user.to_string()).unwrap_or_else(|| caller(call_creator)),
            group_jid: group_jid.as_ref().map(|g| g.to_non_ad_string()).unwrap_or_default(),
            video: *is_video,
            group: false,
            at,
        },
        CallAction::OfferNotice { call_id, call_creator, is_video, is_group } => StoreEvent::CallOffer {
            call_id: call_id.clone(),
            caller: caller(call_creator),
            group_jid: String::new(),
            video: *is_video,
            group: *is_group,
            at,
        },
        CallAction::Accept { call_id, .. } => StoreEvent::CallUpdate { call_id: call_id.clone(), outcome: CallOutcome::Accepted, at },
        CallAction::Reject { call_id, .. } => StoreEvent::CallUpdate { call_id: call_id.clone(), outcome: CallOutcome::Rejected, at },
        CallAction::Terminate { call_id, reason, .. } => StoreEvent::CallUpdate {
            call_id: call_id.clone(),
            outcome: CallOutcome::Ended(reason.clone().unwrap_or_default()),
            at,
        },
        _ => return None,
    })
}

/// The phone number user part for a JID, from the JID itself or its
/// alternate address.
fn phone_of(jid: &Jid, alt: Option<&Jid>) -> String {
    if jid.server == Server::Pn {
        return jid.user.to_string();
    }
    alt.filter(|a| a.server == Server::Pn).map(|a| a.user.to_string()).unwrap_or_default()
}

async fn push_name(shared: &Shared, jid: &Jid, alt: Option<&Jid>, name: &str) {
    if name.is_empty() {
        return;
    }
    let key = jid.to_non_ad_string();
    {
        let mut seen = lock(&shared.state.push_names);
        if seen.get(&key).is_some_and(|n| n == name) {
            return;
        }
        seen.insert(key.clone(), name.to_string());
    }
    shared
        .emit(StoreEvent::Contact { jid: key, phone: phone_of(jid, alt), name: name.to_string(), source: NameSource::Push })
        .await;
}

async fn inbound(shared: &Arc<Shared>, m: &InboundMessage) {
    let info = &m.info;
    let src = &info.source;
    if let Some(alt) = &src.sender_alt {
        match (src.sender.server, alt.server) {
            (Server::Lid, Server::Pn) => lid_phone(shared, &src.sender.user, &alt.user).await,
            (Server::Pn, Server::Lid) => lid_phone(shared, &alt.user, &src.sender.user).await,
            _ => {}
        }
    }
    if !src.is_from_me {
        push_name(shared, &src.sender, src.sender_alt.as_ref(), &info.push_name).await;
    }
    let origin = Origin {
        id: info.id.to_string(),
        chat_jid: src.chat.to_non_ad_string(),
        sender: src.sender.user.to_string(),
        from_me: src.is_from_me,
        time: time_of(info.timestamp),
    };
    if m.message.get_base_message().poll_update_message.is_set() {
        poll_vote(shared, &origin, &src.chat, &src.sender, &m.message).await;
        return;
    }
    if apply(shared, &origin, &m.message, true).await && src.chat.is_group() {
        name_group(shared, &src.chat);
    }
}

/// Looks a group's name up once per run (like the Go bridge's GetGroupInfo
/// for a chat without a name). A query, not a message: nothing is sent to
/// the group.
fn name_group(shared: &Arc<Shared>, group: &Jid) {
    let jid = group.to_non_ad();
    if !lock(&shared.state.named_groups).insert(jid.to_non_ad_string()) {
        return;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        match shared.client.groups().fetch_metadata(&jid).await {
            Ok(meta) => {
                if let Some(name) = meta.subject.filter(|s| !s.is_empty()) {
                    shared.emit(StoreEvent::Chat { jid: jid.to_non_ad_string(), name: Some(name), last_message_time: None }).await;
                }
            }
            Err(e) => log::debug!("could not look up a group's name: {e}"),
        }
    });
}

/// Sends what one message changes: its chat first (messages point to it),
/// the message, a poll's option names, and for your own messages that you
/// have read the chat up to then.
async fn apply(shared: &Shared, origin: &Origin, msg: &wa::Message, with_chat: bool) -> bool {
    let timer = convert::disappearing(msg);
    let Some(change) = convert::message_change(origin, msg, &shared.own_ids()) else {
        if let Some(seconds) = timer {
            shared.emit(StoreEvent::Disappearing { chat_jid: origin.chat_jid.clone(), seconds }).await;
        }
        return false;
    };
    let stored = matches!(change, MessageChange::Store(_));
    if stored && with_chat {
        shared
            .emit(StoreEvent::Chat { jid: origin.chat_jid.clone(), name: None, last_message_time: Some(origin.time) })
            .await;
    }
    shared.emit(StoreEvent::Message(change)).await;
    if let Some(seconds) = timer {
        shared.emit(StoreEvent::Disappearing { chat_jid: origin.chat_jid.clone(), seconds }).await;
    }
    if stored {
        if let Some(names) = convert::poll_options(msg) {
            shared.emit(StoreEvent::PollOptions { poll_id: origin.id.clone(), chat_jid: origin.chat_jid.clone(), names }).await;
        }
        if origin.from_me && with_chat {
            // Writing in a chat means you have read it
            shared.emit(StoreEvent::ReadUntil { chat_jid: origin.chat_jid.clone(), until: origin.time }).await;
        }
    }
    true
}

/// The other address (LID <-> phone) of a person, when known.
async fn swapped(shared: &Shared, jid: &Jid) -> Option<Jid> {
    let entry = shared.client.get_lid_pn_entry(jid).await.ok().flatten()?;
    match jid.server {
        Server::Lid => Some(Jid::new(&*entry.phone_number, Server::Pn)),
        Server::Pn => Some(Jid::new(&*entry.lid, Server::Lid)),
        _ => None,
    }
}

/// A poll's secret: ours from memory, else the one the library saved when
/// the poll arrived, under either address of its chat and creator.
async fn poll_secret(shared: &Shared, poll_id: &str, chat: &Jid, creator: &Jid) -> Option<Vec<u8>> {
    if let Some((_, secret)) = lock(&shared.state.own_polls).get(poll_id) {
        return Some(secret.to_vec());
    }
    let mut chats = vec![chat.to_non_ad()];
    if !chat.is_group()
        && let Some(alt) = swapped(shared, chat).await
    {
        chats.push(alt);
    }
    let mut creators = vec![creator.to_non_ad()];
    if let Some(alt) = swapped(shared, creator).await {
        creators.push(alt);
    }
    for c in &chats {
        for s in &creators {
            match shared.backend.get_msg_secret(&c.to_non_ad_string(), &s.to_non_ad_string(), poll_id).await {
                Ok(Some(secret)) => return Some(secret),
                Ok(None) => {}
                Err(e) => log::debug!("poll secret lookup failed: {e}"),
            }
        }
    }
    None
}

/// Decrypts a live vote and sends the option names it picked.
async fn poll_vote(shared: &Shared, origin: &Origin, chat: &Jid, voter: &Jid, msg: &wa::Message) {
    let Some(update) = msg.get_base_message().poll_update_message.as_option() else {
        return;
    };
    let Some(key) = update.poll_creation_message_key.as_option() else {
        return;
    };
    let Some(poll_id) = key.id.clone().filter(|i| !i.is_empty()) else {
        return;
    };
    let Some(vote) = update.vote.as_option() else {
        return;
    };
    let creator: Option<Jid> = if key.from_me == Some(true) {
        lock(&shared.state.own_polls)
            .get(&poll_id)
            .map(|(c, _)| c.clone())
            .or_else(|| shared.client.pn().map(|j| j.to_non_ad()))
    } else if let Some(p) = key.participant.as_deref().filter(|p| !p.is_empty()) {
        p.parse().ok()
    } else if chat.is_group() {
        None
    } else {
        key.remote_jid.as_deref().and_then(|r| r.parse().ok()).or_else(|| Some(chat.to_non_ad()))
    };
    let Some(creator) = creator else {
        log::warn!("a poll vote did not say who made the poll; skipped");
        return;
    };
    let Some(secret) = poll_secret(shared, &poll_id, chat, &creator).await else {
        log::warn!("a vote arrived for a poll whose secret this computer does not have; skipped");
        return;
    };
    let ciphertext = PollVoteCiphertext {
        enc_payload: vote.enc_payload.as_deref().unwrap_or_default(),
        enc_iv: vote.enc_iv.as_deref().unwrap_or_default(),
    };
    let hashes = match shared.client.polls().decrypt_vote_raw(ciphertext, &secret, &poll_id, &creator, voter).await {
        Ok(h) => h,
        Err(e) => {
            log::warn!("could not decrypt a poll vote: {e}");
            return;
        }
    };
    shared
        .emit(StoreEvent::PollVote {
            poll_id,
            chat_jid: origin.chat_jid.clone(),
            voter: origin.sender.clone(),
            hashes,
            at: origin.time,
        })
        .await;
}

/// Who reacted or voted in a history message: you, the participant, or the
/// person of a one-to-one chat.
fn history_actor(key: Option<&wa::MessageKey>, chat_jid: &str, own_user: &str) -> (String, bool) {
    let from_me = key.and_then(|k| k.from_me).unwrap_or_default();
    if from_me {
        return (own_user.to_string(), true);
    }
    let participant = key.and_then(|k| k.participant.as_deref()).filter(|p| !p.is_empty());
    let user = participant.map(convert::user_part).unwrap_or_else(|| convert::user_part(chat_jid));
    (user.to_string(), false)
}

async fn history(shared: &Shared, h: &LazyHistorySync) {
    let own_user = shared.own_user();
    let mut stream = h.stream();
    let mut stored = 0usize;
    loop {
        let conv = match stream.next_conversation() {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(e) => {
                log::warn!("could not read a history sync: {e}");
                return;
            }
        };
        stored += history_conversation(shared, &conv, &own_user).await;
    }
    match stream.remainder() {
        Ok(rest) => {
            for p in &rest.pushnames {
                let (Some(id), Some(name)) = (p.id.as_deref(), p.pushname.as_deref()) else {
                    continue;
                };
                if let Ok(jid) = id.parse::<Jid>() {
                    push_name(shared, &jid, None, name).await;
                }
            }
            for m in &rest.phone_number_to_lid_mappings {
                if let (Some(pn), Some(lid)) = (m.pn_jid.as_deref(), m.lid_jid.as_deref()) {
                    lid_phone(shared, lid, pn).await;
                }
            }
        }
        Err(e) => log::warn!("could not read the rest of a history sync: {e}"),
    }
    log::info!("History sync: stored {stored} messages");
}

async fn history_conversation(shared: &Shared, conv: &wa::Conversation, own_user: &str) -> usize {
    let Ok(chat) = conv.id.parse::<Jid>() else {
        log::warn!("skipping a history conversation with an unreadable JID");
        return 0;
    };
    let chat_jid = chat.to_non_ad_string();
    if let (Some(pn), Some(lid)) = (conv.pn_jid.as_deref(), conv.lid_jid.as_deref()) {
        lid_phone(shared, lid, pn).await;
    }
    let mut entries = Vec::new();
    for hm in &conv.messages {
        let Some(wmi) = hm.message.as_option() else { continue };
        let Some(msg) = wmi.message.as_option() else { continue };
        let Some(origin) = convert::history_origin(&chat_jid, wmi, own_user) else { continue };
        entries.push((origin, msg, wmi));
    }
    let last = entries.iter().map(|(o, _, _)| o.time).max();
    let group_name = if chat.is_group() {
        conv.display_name.clone().filter(|n| !n.is_empty()).or_else(|| conv.name.clone().filter(|n| !n.is_empty()))
    } else {
        None
    };
    if last.is_none() && group_name.is_none() {
        return 0;
    }
    // The chat row comes first: messages point to it
    shared.emit(StoreEvent::Chat { jid: chat_jid.clone(), name: group_name, last_message_time: last }).await;

    let mut stored = 0;
    let mut read_until: Option<DateTime<Utc>> = None;
    for (origin, msg, wmi) in &entries {
        if apply(shared, origin, msg, false).await {
            stored += 1;
            if origin.from_me {
                read_until = read_until.max(Some(origin.time));
            }
        }
        for r in &wmi.reactions {
            let (sender, from_me) = history_actor(r.key.as_option(), &chat_jid, own_user);
            let at = r.sender_timestamp_ms.and_then(convert::from_millis).unwrap_or(origin.time);
            shared
                .emit(StoreEvent::Message(MessageChange::Reaction {
                    message_id: origin.id.clone(),
                    chat_jid: chat_jid.clone(),
                    sender,
                    from_me,
                    emoji: r.text.clone().unwrap_or_default(),
                    at,
                }))
                .await;
        }
        if !wmi.poll_updates.is_empty() {
            for u in &wmi.poll_updates {
                let (voter, _) = history_actor(u.poll_update_message_key.as_option(), &chat_jid, own_user);
                let hashes = u.vote.as_option().map(|v| v.selected_options.clone()).unwrap_or_default();
                let at = u.sender_timestamp_ms.and_then(convert::from_millis).unwrap_or(origin.time);
                shared
                    .emit(StoreEvent::PollVote {
                        poll_id: origin.id.clone(),
                        chat_jid: chat_jid.clone(),
                        voter,
                        hashes,
                        at,
                    })
                    .await;
            }
        }
    }
    if let Some(until) = read_until {
        shared.emit(StoreEvent::ReadUntil { chat_jid, until }).await;
    }
    stored
}

/// Saves what this computer sent: the server does not echo our own sends.
pub(crate) async fn note_sent(shared: &Shared, result: &SendResult) -> crate::Sent {
    let time = Utc::now();
    let origin = Origin {
        id: result.message_id.to_string(),
        chat_jid: result.to.to_non_ad_string(),
        sender: shared.own_user(),
        from_me: true,
        time,
    };
    apply(shared, &origin, &result.message, true).await;
    crate::Sent { id: origin.id, time }
}

/// Keeps a sent poll's secret, in memory and in the library's store, so
/// votes on it can be decrypted now and after a restart.
pub(crate) async fn remember_own_poll(
    shared: &Shared,
    result: &SendResult,
    creator: &Jid,
    secret: MessageSecret,
) {
    let id = result.message_id.to_string();
    let bytes = secret.into_bytes();
    lock(&shared.state.own_polls).insert(id.clone(), (creator.to_non_ad(), bytes));
    let entry = MsgSecretEntry::new(&result.to.to_non_ad(), &creator.to_non_ad(), &id, bytes, 0, Utc::now().timestamp());
    if let Err(e) = shared.backend.put_msg_secrets(vec![entry]).await {
        log::warn!("could not save a poll's secret; votes after a restart cannot be read: {e}");
    }
}

/// The first time this store connects, read all chat settings once, like the
/// Go bridge: WhatsApp only sends changes, and `link` stops before the
/// library's own first sync.
fn start_settings_sync(shared: &Arc<Shared>) {
    let marker = shared.store_dir.join(SETTINGS_SYNCED);
    if marker.exists() || shared.state.settings_sync_started.swap(true, Ordering::Relaxed) {
        return;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        // Give the phone time to share the app-state keys after a new link
        for wait in [20u64, 60, 180] {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let collections = [WAPatchName::RegularHigh, WAPatchName::RegularLow, WAPatchName::Regular];
            match shared.client.resync_app_state(collections, AppStateResyncMode::Snapshot).await {
                Ok(report) if report.all_synced() => {
                    if let Err(e) = std::fs::write(&marker, Utc::now().to_rfc3339()) {
                        log::warn!("could not note that chat settings were read: {e}");
                    }
                    log::info!("Read all chat settings");
                    return;
                }
                Ok(_) => log::warn!("chat settings were only partly read; trying again"),
                Err(e) => log::warn!("could not read chat settings: {e}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_actors() {
        let mut k = wa::MessageKey::default();
        assert_eq!(history_actor(Some(&k), "222@s.whatsapp.net", "111"), ("222".into(), false));
        k.participant = Some("333:1@lid".into());
        assert_eq!(history_actor(Some(&k), "g@g.us", "111"), ("333".into(), false));
        k.from_me = Some(true);
        assert_eq!(history_actor(Some(&k), "g@g.us", "111"), ("111".into(), true));
    }

    #[test]
    fn range_end_prefers_the_last_message() {
        let at = Timestamp::from_millis(5_000_000).unwrap();
        assert_eq!(range_end(Some(1000), at), DateTime::from_timestamp(1000, 0).unwrap());
        assert_eq!(range_end(Some(0), at), time_of(at));
        assert_eq!(range_end(None, at), time_of(at));
    }

    #[test]
    fn group_changes_name_people_by_phone() {
        let lid = Jid::new("999", Server::Lid);
        let pn = Jid::new("15550100", Server::Pn);
        let with_phone = GroupParticipantInfo::builder().jid(lid.clone()).phone_number(pn).build();
        let lid_only = GroupParticipantInfo::builder().jid(Jid::new("888", Server::Lid)).build();
        assert_eq!(
            group_change(&GroupNotificationAction::add().participants(vec![with_phone.clone(), lid_only]).build()),
            Some(GroupChangeKind::Joined(vec!["15550100".into(), "888".into()]))
        );
        assert_eq!(
            group_change(&GroupNotificationAction::promote().participants(vec![with_phone]).build()),
            Some(GroupChangeKind::MadeAdmin(vec!["15550100".into()]))
        );
        assert_eq!(group_change(&GroupNotificationAction::ephemeral().expiration(86400).build()), Some(GroupChangeKind::Disappearing(86400)));
        assert_eq!(group_change(&GroupNotificationAction::Announce), Some(GroupChangeKind::OnlyAdminsSend(true)));
        assert_eq!(group_change(&GroupNotificationAction::Unlocked), Some(GroupChangeKind::OnlyAdminsEditInfo(false)));
        assert_eq!(
            group_change(&GroupNotificationAction::description().id("d1".into()).build()),
            Some(GroupChangeKind::Description(String::new()))
        );
        assert_eq!(group_change(&GroupNotificationAction::delete().build()), Some(GroupChangeKind::Deleted));
        assert_eq!(group_change(&GroupNotificationAction::invite().code("x".into()).build()), None);
    }

    #[test]
    fn calls_from_stanzas() {
        let from = Jid::new("15550100", Server::Pn);
        let at = DateTime::from_timestamp(100, 0).unwrap();
        let terminate = CallAction::Terminate {
            call_id: "C1".into(),
            call_creator: from.clone(),
            reason: Some("timeout".into()),
            duration: None,
            audio_duration: None,
        };
        assert_eq!(
            call_event(&terminate, &from, at),
            Some(StoreEvent::CallUpdate { call_id: "C1".into(), outcome: CallOutcome::Ended("timeout".into()), at })
        );
        let notice = CallAction::OfferNotice { call_id: "C2".into(), call_creator: Jid::new("", Server::Pn), is_video: true, is_group: true };
        assert_eq!(
            call_event(&notice, &from, at),
            Some(StoreEvent::CallOffer { call_id: "C2".into(), caller: "15550100".into(), group_jid: String::new(), video: true, group: true, at })
        );
    }

    #[test]
    fn phone_from_jid_or_alt() {
        let pn = Jid::new("15550100", Server::Pn);
        let lid = Jid::new("999", Server::Lid);
        assert_eq!(phone_of(&pn, None), "15550100");
        assert_eq!(phone_of(&lid, Some(&pn)), "15550100");
        assert_eq!(phone_of(&lid, None), "");
    }
}
