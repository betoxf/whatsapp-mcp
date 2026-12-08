//! Asking WhatsApp about groups, people and your blocked list (extras.go
//! `lookups`): at most once every 10 minutes per question, so a loop over
//! many chats cannot flood your account. Queries only: nothing is sent to anyone.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use chrono::{DateTime, Local, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use whatsapp_rust::prelude::*;
use whatsapp_rust::{ProfilePictureLookup, ProfilePictureRequest, ProfilePictureTarget, ProfilePictureType, Server};

use crate::Shared;

const LOOKUP_TTL: Duration = Duration::from_secs(10 * 60);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(20);

/// When it was asked, and the answer or why it failed
type Answer = (Instant, Result<Value, String>);

#[derive(Default)]
pub(crate) struct Cache(Mutex<HashMap<String, Answer>>);

impl Cache {
    fn get(&self, key: &str) -> Option<Result<Value, String>> {
        let cache = self.0.lock().unwrap_or_else(|p| p.into_inner());
        cache.get(key).filter(|(at, _)| at.elapsed() < LOOKUP_TTL).map(|(_, v)| v.clone())
    }

    fn put(&self, key: &str, v: Result<Value, String>) {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).insert(key.to_string(), (Instant::now(), v));
    }
}

/// Runs `fetch` unless the same question was answered in the last 10 minutes
/// (failures included, like the Go bridge).
async fn cached<F>(shared: &Shared, key: &str, fetch: F) -> Result<Value>
where
    F: std::future::Future<Output = Result<Value>>,
{
    if let Some(v) = shared.state.lookups.get(key) {
        return v.map_err(|e| anyhow!(e));
    }
    let v = match tokio::time::timeout(LOOKUP_TIMEOUT, fetch).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("WhatsApp did not answer in time".to_string()),
    };
    shared.state.lookups.put(key, v.clone());
    v.map_err(|e| anyhow!(e))
}

/// A time as Go's encoding/json writes a local time.Time
fn go_time(secs: Option<u64>) -> String {
    match secs.and_then(|s| DateTime::from_timestamp(s as i64, 0)) {
        Some(t) => t.with_timezone(&Local).to_rfc3339_opts(SecondsFormat::Secs, true),
        None => "0001-01-01T00:00:00Z".to_string(),
    }
}

/// A group member as the Go bridge's `/api/group` lists them
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupMember {
    pub jid: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub phone: String,
    pub admin: bool,
    pub owner: bool,
    /// Filled in by the caller from the address book
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<String>,
}

/// A group as the Go bridge's `/api/group` answered
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupDetails {
    pub jid: String,
    pub name: String,
    pub description: String,
    pub created: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub owner: String,
    pub only_admins_send: bool,
    pub only_admins_edit_info: bool,
    pub disappearing_seconds: u32,
    pub members: Option<Vec<GroupMember>>,
}

/// extras.go `Group`: members, admins, description and settings
pub(crate) async fn group(shared: &Shared, jid: &Jid) -> Result<GroupDetails> {
    let v = cached(shared, &format!("group:{jid}"), async {
        let groups = shared.client.groups();
        let mut g = groups.fetch_metadata(jid).await.map_err(|e| anyhow!("{e}"))?;
        groups.resolve_participant_addresses(&mut g).await;
        let members: Vec<GroupMember> = g
            .participants
            .iter()
            .map(|p| GroupMember {
                jid: p.jid.to_non_ad_string(),
                phone: p.phone_number.as_ref().map(|j| j.user.to_string()).unwrap_or_default(),
                admin: p.is_admin() || p.is_super_admin(),
                owner: p.is_super_admin(),
                name: None,
            })
            .collect();
        let d = GroupDetails {
            jid: jid.to_non_ad_string(),
            name: g.subject.clone().unwrap_or_default(),
            description: g.description.clone().unwrap_or_default(),
            created: go_time(g.creation_time),
            owner: g.creator_pn.as_ref().or(g.creator.as_ref()).map(|j| j.user.to_string()).unwrap_or_default(),
            only_admins_send: g.is_announcement,
            only_admins_edit_info: g.is_locked,
            disappearing_seconds: g.ephemeral.as_ref().and_then(|e| e.expiration).unwrap_or_default(),
            members: (!members.is_empty()).then_some(members),
        };
        Ok(serde_json::to_value(d)?)
    })
    .await?;
    Ok(serde_json::from_value(v)?)
}

/// Your blocked list as WhatsApp gives it, cached
async fn blocklist(shared: &Shared) -> Result<Vec<Jid>> {
    let v = cached(shared, "blocklist", async {
        let list = shared.client.blocking().get_blocklist().await.map_err(|e| anyhow!("{e}"))?;
        Ok(serde_json::to_value(list.iter().map(|e| e.jid.to_non_ad_string()).collect::<Vec<_>>())?)
    })
    .await?;
    let jids: Vec<String> = serde_json::from_value(v)?;
    Ok(jids.iter().filter_map(|j| j.parse().ok()).collect())
}

/// Both user parts (phone number and private ID) of a person, when known
async fn both_users(shared: &Shared, jid: &Jid) -> (Option<String>, Option<String>) {
    let entry = shared.client.get_lid_pn_entry(jid).await.ok().flatten();
    match jid.server {
        Server::Lid => (entry.map(|e| e.phone_number.to_string()), Some(jid.user.to_string())),
        _ => (Some(jid.user.to_string()), entry.map(|e| e.lid.to_string())),
    }
}

/// extras.go `blockedNumbers`: one entry per person, by phone number when
/// known (WhatsApp can list the same person by phone number and by private ID)
pub(crate) async fn blocked_numbers(shared: &Shared) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for jid in blocklist(shared).await? {
        let (pn, lid) = both_users(shared, &jid).await;
        let Some(id) = pn.clone().or(lid.clone()).filter(|u| !u.is_empty()) else { continue };
        let known = seen.contains(&id) || lid.as_ref().is_some_and(|l| seen.contains(l));
        seen.insert(id.clone());
        if let Some(l) = lid {
            seen.insert(l);
        }
        if !known {
            out.push(id);
        }
    }
    Ok(out)
}

/// A person as the Go bridge's `/api/person` answered
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonDetails {
    pub jid: String,
    pub about: String,
    pub has_picture: bool,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub picture_url: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub business_name: String,
    pub blocked: bool,
    /// Filled in by the caller from the address book
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<String>,
}

/// extras.go `Person`: about text, profile picture, business name, blocked
pub(crate) async fn person(shared: &Shared, jid: &Jid) -> Result<PersonDetails> {
    let v = cached(shared, &format!("person:{jid}"), async {
        let mut d = PersonDetails {
            jid: jid.to_non_ad_string(),
            about: String::new(),
            has_picture: false,
            picture_url: String::new(),
            business_name: String::new(),
            blocked: false,
            name: None,
        };
        let info = shared.client.contacts().get_user_info(std::slice::from_ref(jid)).await.map_err(|e| anyhow!("{e}"))?;
        if let Some(u) = info.get(jid).or_else(|| info.values().next()) {
            d.about = u.status.clone().unwrap_or_default();
            d.has_picture = u.picture_id.as_deref().is_some_and(|p| !p.is_empty());
            if let Some(v) = &u.verified_name {
                d.business_name = v.name.clone().unwrap_or_default();
            }
        }
        let req = ProfilePictureRequest::new(ProfilePictureTarget::Contact(jid), ProfilePictureType::Full);
        if let Ok(ProfilePictureLookup::Found(p)) = shared.client.pictures().lookup(req).await {
            d.has_picture = true;
            d.picture_url = p.url.clone();
        }
        Ok(serde_json::to_value(d)?)
    })
    .await?;
    let mut d: PersonDetails = serde_json::from_value(v)?;
    if let Ok(list) = blocklist(shared).await {
        let (pn, lid) = both_users(shared, jid).await;
        for b in &list {
            let (bpn, blid) = both_users(shared, b).await;
            let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
            if same(&pn, &bpn) || same(&lid, &blid) || b.user == jid.user {
                d.blocked = true;
            }
        }
    }
    Ok(d)
}
