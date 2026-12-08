//! Typing and online status while you wait for someone (presence.go).
//! WhatsApp only sends these to devices that are online, so a watch marks you
//! online: your contacts can see it. The server only starts one when the
//! settings allow it, and this computer goes offline again when it ends.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore_binary::JidExt;

use crate::Shared;

/// The longest a watch lasts
const MAX_WATCH: Duration = Duration::from_secs(15 * 60);
/// WhatsApp repeats "composing" while someone types
const TYPING_FRESH: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct Watch {
    until: Option<Instant>,
    /// By chat JID: "typing", "recording" or "" (stopped), and when
    typing: HashMap<String, (String, Instant, DateTime<Utc>)>,
    /// By user part: online, last seen, and when it was heard
    online: HashMap<String, (bool, Option<DateTime<Utc>>, Instant)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypingState {
    /// "typing" or "recording"
    pub state: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OnlineState {
    pub online: bool,
    pub last_seen: Option<DateTime<Utc>>,
}

/// What is known now about a person's chats (presence.go `watchStatus`)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WatchStatus {
    pub watching: bool,
    /// Only while it is fresh
    pub typing: Option<TypingState>,
    pub online: Option<OnlineState>,
}

fn lock(m: &Mutex<Watch>) -> std::sync::MutexGuard<'_, Watch> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) fn note_typing(w: &Mutex<Watch>, chat: &str, state: &str) {
    lock(w).typing.insert(chat.to_string(), (state.to_string(), Instant::now(), Utc::now()));
}

pub(crate) fn note_online(w: &Mutex<Watch>, user: &str, online: bool, last_seen: Option<DateTime<Utc>>) {
    lock(w).online.insert(user.to_string(), (online, last_seen, Instant::now()));
}

fn user_part(jid: &str) -> &str {
    let user = jid.split('@').next().unwrap_or(jid);
    user.split(':').next().unwrap_or(user)
}

/// presence.go `Watch`: goes online and subscribes to the chats for a while;
/// a later watch extends the time. Groups are not subscribed (their typing
/// arrives anyway while online).
pub(crate) async fn watch(shared: &Arc<Shared>, jids: &[Jid], d: Duration) -> Result<()> {
    let d = if d.is_zero() || d > MAX_WATCH { MAX_WATCH } else { d };
    let starting = lock(&shared.state.presence).until.is_none_or(|u| u <= Instant::now());
    if starting {
        shared.client.presence().set_available().await.map_err(|e| anyhow!("could not go online: {e}"))?;
    }
    for jid in jids.iter().filter(|j| !j.is_group()) {
        if let Err(e) = shared.client.presence().subscribe(jid.clone()).await {
            log::warn!("could not watch a chat's typing: {e}");
        }
    }
    let until = Instant::now() + d;
    {
        let mut w = lock(&shared.state.presence);
        if w.until.is_some_and(|u| u >= until) {
            return Ok(());
        }
        w.until = Some(until);
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        tokio::time::sleep(d).await;
        {
            let mut w = lock(&shared.state.presence);
            if w.until.is_some_and(|u| u > Instant::now()) {
                return; // extended meanwhile
            }
            w.until = None;
        }
        if let Err(e) = shared.client.presence().set_unavailable().await {
            log::warn!("could not go offline again: {e}");
        }
    });
    Ok(())
}

/// presence.go `Status`: what is known now about any of the chats (a
/// person's phone-number chat and private-ID chat are watched together)
pub(crate) fn status(w: &Mutex<Watch>, jids: &[String]) -> WatchStatus {
    let w = lock(w);
    let now = Instant::now();
    let mut st = WatchStatus { watching: w.until.is_some_and(|u| u > now), ..Default::default() };
    let mut typing_seen: Option<Instant> = None;
    let mut online_seen: Option<Instant> = None;
    for jid in jids {
        if let Some((state, heard, at)) = w.typing.get(jid.as_str())
            && !state.is_empty()
            && now.duration_since(*heard) < TYPING_FRESH
            && typing_seen.is_none_or(|t| *heard > t)
        {
            typing_seen = Some(*heard);
            st.typing = Some(TypingState { state: state.clone(), at: *at });
        }
        if let Some((online, last_seen, heard)) = w.online.get(user_part(jid))
            && online_seen.is_none_or(|t| *heard > t)
        {
            online_seen = Some(*heard);
            st.online = Some(OnlineState { online: *online, last_seen: *last_seen });
        }
    }
    st
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_keeps_fresh_typing_and_latest_online() {
        let w = Mutex::new(Watch::default());
        assert_eq!(status(&w, &["1@s.whatsapp.net".into()]), WatchStatus::default());
        note_typing(&w, "9@lid", "typing");
        note_online(&w, "1", false, None);
        note_online(&w, "9", true, None);
        let st = status(&w, &["1@s.whatsapp.net".into(), "9@lid".into()]);
        assert_eq!(st.typing.map(|t| t.state).as_deref(), Some("typing"));
        assert_eq!(st.online.map(|o| o.online), Some(true));
        note_typing(&w, "9@lid", "");
        assert!(status(&w, &["9@lid".into()]).typing.is_none());
    }
}
