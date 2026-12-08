//! Who may be sent to and whether the account may go online, from the
//! environment (`checkRecipient` in security.go, `onlineAllowed` in presence.go).

use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Result, bail};

/// The settings the rules depend on. Read once with [`Policy::from_env`], or
/// build one directly (tests do, so they never change the process environment).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    /// `WHATSAPP_READ_ONLY`: refuse every send and never go online.
    pub read_only: bool,
    /// `WHATSAPP_ALLOW_ONLINE`: watching typing may mark the account online.
    pub allow_online: bool,
    /// `WHATSAPP_ALLOWED_RECIPIENTS`: when set, sends go only to these phone
    /// numbers or JIDs (a leading `+` already removed). An empty list refuses
    /// everyone.
    pub allowed_recipients: Option<Vec<String>>,
    /// `WHATSAPP_MEDIA_ROOTS`: when set, the folders files may be sent from,
    /// instead of the outbox. Entries are trimmed and made absolute by
    /// [`crate::media_roots`].
    pub media_roots: Option<Vec<PathBuf>>,
}

impl Policy {
    /// Reads the policy from the process environment.
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var_os(key))
    }

    /// Reads the policy through `get`, which returns a variable's value.
    pub fn from_lookup(get: impl Fn(&str) -> Option<OsString>) -> Self {
        let text = |key: &str| {
            get(key)
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let allowed_recipients = {
            let list = text("WHATSAPP_ALLOWED_RECIPIENTS");
            let list = list.trim();
            (!list.is_empty()).then(|| {
                list.split(',')
                    .map(|item| item.trim())
                    .map(|item| item.strip_prefix('+').unwrap_or(item).to_string())
                    .filter(|item| !item.is_empty())
                    .collect()
            })
        };
        let media_roots = get("WHATSAPP_MEDIA_ROOTS")
            .filter(|v| !v.is_empty())
            .map(|v| std::env::split_paths(&v).collect());
        Policy {
            read_only: truthy(&text("WHATSAPP_READ_ONLY")),
            allow_online: truthy(&text("WHATSAPP_ALLOW_ONLINE")),
            allowed_recipients,
            media_roots,
        }
    }
}

fn truthy(value: &str) -> bool {
    matches!(value.to_lowercase().as_str(), "1" | "true" | "yes")
}

/// Refuses recipients an agent should never reach on its own: your Status (it
/// goes to every contact), broadcast lists, channels and bots. Read-only mode
/// refuses every send; an allowlist limits sends to its entries.
pub fn check_recipient(policy: &Policy, user: &str, server: &str) -> Result<()> {
    if policy.read_only {
        bail!("sending is turned off (WHATSAPP_READ_ONLY)");
    }
    if matches!(server, "broadcast" | "newsletter" | "bot") {
        bail!(
            "refusing to send to {user}@{server}: Status, broadcast lists, channels and bots are not allowed"
        );
    }
    if let Some(list) = &policy.allowed_recipients {
        let jid = format!("{user}@{server}");
        let listed = list
            .iter()
            .any(|item| *item == jid || (!item.contains('@') && item == user));
        if !listed {
            bail!("refusing to send to {jid}: not in WHATSAPP_ALLOWED_RECIPIENTS");
        }
    }
    Ok(())
}

/// Watching typing marks the account online for its contacts, so it needs
/// `WHATSAPP_ALLOW_ONLINE` and is never allowed in read-only mode.
pub fn online_allowed(policy: &Policy) -> Result<()> {
    if policy.read_only {
        bail!("watching typing marks you online, which read-only mode does not allow");
    }
    if !policy.allow_online {
        bail!(
            "watching typing marks you online for your contacts; set WHATSAPP_ALLOW_ONLINE=1 to allow it"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn policy(vars: &[(&str, &str)]) -> Policy {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        Policy::from_lookup(|k| vars.get(k).cloned())
    }

    #[test]
    fn check_recipient_rules() {
        let open = policy(&[]);
        for s in ["broadcast", "newsletter", "bot"] {
            assert!(check_recipient(&open, "status", s).is_err(), "{s} accepted");
        }
        check_recipient(&open, "15551234", "s.whatsapp.net").expect("normal recipient refused");

        let mut listed = policy(&[("WHATSAPP_ALLOWED_RECIPIENTS", "+15551234, 1203@g.us")]);
        assert!(check_recipient(&listed, "15551234", "s.whatsapp.net").is_ok());
        assert!(check_recipient(&listed, "1203", "g.us").is_ok());
        assert!(
            check_recipient(&listed, "1555123", "s.whatsapp.net").is_err(),
            "recipient outside the allowlist accepted"
        );
        // A bare number allows that number on any server; a JID only itself
        assert!(check_recipient(&listed, "1203", "s.whatsapp.net").is_err());

        listed.read_only = true;
        assert!(
            check_recipient(&listed, "15551234", "s.whatsapp.net").is_err(),
            "send allowed in read-only mode"
        );
    }

    #[test]
    fn allowlist_of_only_separators_refuses_everyone() {
        let p = policy(&[("WHATSAPP_ALLOWED_RECIPIENTS", " , ")]);
        assert_eq!(p.allowed_recipients, Some(vec![]));
        assert!(check_recipient(&p, "15551234", "s.whatsapp.net").is_err());
    }

    #[test]
    fn env_values() {
        for v in ["1", "true", "TRUE", "yes", "Yes"] {
            assert!(policy(&[("WHATSAPP_READ_ONLY", v)]).read_only, "{v}");
        }
        for v in ["", "0", "no", " 1", "on"] {
            assert!(!policy(&[("WHATSAPP_READ_ONLY", v)]).read_only, "{v:?}");
        }
        assert_eq!(policy(&[("WHATSAPP_MEDIA_ROOTS", "")]).media_roots, None);
        let sep = if cfg!(windows) { ";" } else { ":" };
        let p = policy(&[("WHATSAPP_MEDIA_ROOTS", &format!("/a{sep}/b"))]);
        assert_eq!(
            p.media_roots,
            Some(vec![PathBuf::from("/a"), PathBuf::from("/b")])
        );
    }

    #[test]
    fn going_online_needs_permission() {
        assert!(
            online_allowed(&policy(&[("WHATSAPP_ALLOW_ONLINE", "")])).is_err(),
            "went online without WHATSAPP_ALLOW_ONLINE"
        );
        assert!(online_allowed(&policy(&[("WHATSAPP_ALLOW_ONLINE", "1")])).is_ok());
        assert!(
            online_allowed(&policy(&[
                ("WHATSAPP_ALLOW_ONLINE", "1"),
                ("WHATSAPP_READ_ONLY", "1"),
            ]))
            .is_err(),
            "went online in read-only mode"
        );
    }
}
