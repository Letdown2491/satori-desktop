//! Relay capability memory (NIP-11 Relay Information Documents): what each
//! relay ADVERTISES it can do, fetched with `Accept: application/nostr+json`
//! and cached in a sidecar so capability-dependent surfaces can whisper
//! "this relay can't do X" honestly (0.2-research deficiency 9 — search.rs's
//! NIP-50 note generalized; the retired webapp's relay-info.ts).
//!
//! Honesty rules: absence of a document (never fetched, fetch failed, or a
//! non-NIP-11 answer) is UNKNOWN (`Option::None`), never "unsupported" — a
//! relay that doesn't describe itself is not accused of anything. Only
//! what Satori shows or acts on is stored: the relay's name and
//! description (relay pages), its supported NIPs, whether it wants a
//! sign-in or payment, and whether it can search (NIP-50: `limitation.
//! search`, or else a NIP list with or without 50 in it). Persisted (0600
//! temp+rename, the D33 sidecar discipline — capabilities are static, so
//! the write is write-through on each fetch, rare by construction:
//! TTL-gated sweeps). A relay that didn't answer isn't asked again for a
//! while (`RETRY_SECS`, in memory only).
//!
//! A name and description come from the relay itself, so they're cleaned
//! before anyone sees them: capped, with control and invisible formatting
//! characters removed, so a name can't pose as another host's with
//! right-to-left overrides or zero-width tricks.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::OnceLock;

/// A capability document outlives a session (relay metadata changes in
/// human time); the refresher re-asks after a week.
const TTL_SECS: u64 = 7 * 24 * 3600;
/// Per-relay fetch budget: a relay that doesn't answer its own HTTP
/// description is treated as unknown, not dead (its websocket health is
/// relay_latency.rs's business, not ours).
const FETCH_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);
/// A relay that didn't answer is left alone this long.
const RETRY_SECS: u64 = 2 * 3600;
const NAME_CAP: usize = 64;
const DESCRIPTION_CAP: usize = 280;

/// One relay's remembered capabilities. `search: None` = unknown.
#[derive(Debug, Clone)]
pub struct RelayCaps {
    pub url: String,
    /// NIP-11 `limitation.search` — the relay says it serves NIP-50
    /// `search` filters.
    pub search: Option<bool>,
    /// When the document was fetched (epoch secs; 0 = pre-sidecar entry).
    pub at: u64,
}

/// What a relay says about itself, cleaned (see the module note).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayInfo {
    pub url: String,
    pub name: Option<String>,
    pub description: Option<String>,
    /// `supported_nips`, when advertised.
    pub nips: Option<Vec<u16>>,
    /// `limitation.auth_required`: it wants a NIP-42 sign-in.
    pub auth: Option<bool>,
    /// `limitation.payment_required`.
    pub payment: Option<bool>,
    pub search: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    search: Option<bool>,
    #[serde(default)]
    at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nips: Option<Vec<u16>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auth: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    payment: Option<bool>,
}

/// Relays that didn't answer, and when (epoch secs). In memory: a restart
/// may ask again.
static MISSED: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
/// Relays being asked right now, so two callers don't ask twice.
static ASKING: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();

fn missed() -> &'static Mutex<HashMap<String, u64>> {
    MISSED.get_or_init(Default::default)
}

fn asking() -> &'static Mutex<std::collections::HashSet<String>> {
    ASKING.get_or_init(Default::default)
}

static MAP: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();

fn map() -> &'static Mutex<HashMap<String, Entry>> {
    MAP.get_or_init(|| {
        let raw =
            std::fs::read_to_string(crate::config::state_file(crate::config::files::RELAY_INFO))
                .unwrap_or_default();
        let parsed: HashMap<String, Entry> = serde_json::from_str(&raw).unwrap_or_default();
        Mutex::new(parsed)
    })
}

fn write_disk(map: &HashMap<String, Entry>) {
    let path = crate::config::state_file(crate::config::files::RELAY_INFO);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let tmp = path.with_extension(format!("tmp-{}-{nanos}", std::process::id()));
    let body = match serde_json::to_string(map) {
        Ok(b) => b,
        Err(_) => return,
    };
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(mut f) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
    else {
        return;
    };
    if f.write_all(body.as_bytes()).is_ok() {
        drop(f);
        let _ = std::fs::rename(&tmp, &path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Snapshot of every remembered relay, unordered (the manager's free
/// accessor hands it to capability-dependent surfaces).
pub fn snapshot() -> Vec<RelayCaps> {
    let held = map().lock();
    held.iter()
        .map(|(url, e)| RelayCaps {
            url: url.clone(),
            search: e.search,
            at: e.at,
        })
        .collect()
}

/// The advertised NIP-50 search support for one relay (None = unknown).
pub fn search(relay: &str) -> Option<bool> {
    let held = map().lock();
    held.get(&crate::outbox::relay_key(relay))
        .and_then(|e| e.search)
}

/// Fetch one relay's document and remember `limitation.search`. Any
/// failure (no answer, non-JSON, hostile size) leaves the entry unknown —
/// a relay that won't describe itself is not described by us. Returns
/// whether a fresh document landed.
pub async fn refresh(relay: &str) -> bool {
    let landed = fetch(relay).await;
    if !landed {
        missed()
            .lock()
            .insert(crate::outbox::relay_key(relay), now_secs());
    }
    landed
}

async fn fetch(relay: &str) -> bool {
    // wss://host/path → https://host/path (NIP-11 is plain HTTPS).
    let url = if let Some(rest) = relay.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = relay.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        return false;
    };
    let url = url.trim_end_matches('/').to_string();
    // PR #6: the fetch rides the guarded media client (SafeResolver on
    // every hop, per-hop re-validation, hop cap 5) — a hostile relay-list
    // entry can no longer 302 the document fetch at an internal or
    // cleartext URL. The initial GET keeps admitting ws:// relays' plain-
    // http documents (user-chosen, like the relay dial itself); only the
    // hops are held to the full URL guard.
    // NIP-11: the document is served only to this Accept header; without
    // it a relay answers with its web page.
    let ask = crate::media::client()
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/nostr+json");
    let mut res = match tokio::time::timeout(FETCH_BUDGET, ask.send()).await {
        Ok(Ok(res)) => res,
        _ => return false,
    };
    if !res.status().is_success() {
        return false;
    }
    // Relay documents are small; refuse to read more than a sane body.
    const CAP: usize = 256 * 1024;
    let read = async {
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = res.chunk().await.ok()? {
            if body.len() + chunk.len() > CAP {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        Some(body)
    };
    let Ok(Some(body)) = tokio::time::timeout(FETCH_BUDGET, read).await else {
        return false;
    };
    let doc: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(d) => d,
        Err(_) => return false,
    };
    let Some(entry) = parse(&doc, now_secs()) else {
        return false;
    };
    let key = crate::outbox::relay_key(relay);
    let mut held = map().lock();
    held.insert(key, entry);
    write_disk(&held);
    true
}

/// A NIP-11 document, read and cleaned. Not an object: no document.
fn parse(doc: &serde_json::Value, at: u64) -> Option<Entry> {
    let doc = doc.as_object()?;
    let limitation = doc.get("limitation");
    let flag = |k: &str| limitation.and_then(|l| l.get(k)).and_then(|v| v.as_bool());
    let nips: Option<Vec<u16>> = doc
        .get("supported_nips")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|n| n.as_u64().and_then(|n| u16::try_from(n).ok()))
                .take(256)
                .collect()
        });
    let search = flag("search").or_else(|| {
        nips.as_ref()
            .filter(|n| !n.is_empty())
            .map(|n| n.contains(&50))
    });
    Some(Entry {
        search,
        at,
        name: clean(doc.get("name"), NAME_CAP),
        description: clean(doc.get("description"), DESCRIPTION_CAP),
        nips,
        auth: flag("auth_required"),
        payment: flag("payment_required"),
    })
}

/// An untrusted string field: control and invisible formatting characters
/// out, whitespace runs folded, capped. Empty after that: absent.
fn clean(v: Option<&serde_json::Value>, cap: usize) -> Option<String> {
    let raw = v?.as_str()?;
    let kept: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| !is_format(*c))
        .collect();
    let folded = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    let capped: String = folded.chars().take(cap).collect();
    (!capped.is_empty()).then_some(capped)
}

/// Unicode's invisible formatting characters (category Cf) that turn up in
/// spoofing: bidi overrides and isolates, zero-width joiners and spaces,
/// the word joiner family, the byte-order mark, soft hyphen.
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

/// What one relay says about itself, if it has said (None = unknown).
pub fn info(relay: &str) -> Option<RelayInfo> {
    let held = map().lock();
    let e = held.get(&crate::outbox::relay_key(relay))?;
    Some(RelayInfo {
        url: relay.to_string(),
        name: e.name.clone(),
        description: e.description.clone(),
        nips: e.nips.clone(),
        auth: e.auth,
        payment: e.payment,
        search: e.search,
    })
}

/// Ask the relays whose documents are missing or old, waiting at most
/// `wait`: the ones still answering after that keep going and land for
/// next time. A relay that didn't answer lately, or that someone is
/// already asking, is skipped.
pub async fn ensure(relays: &[String], wait: std::time::Duration) {
    let now = now_secs();
    let due: Vec<String> = {
        let held = map().lock();
        let missed = missed().lock();
        let mut asking = asking().lock();
        relays
            .iter()
            .filter(|u| {
                let key = crate::outbox::relay_key(u);
                let fresh = held
                    .get(&key)
                    .is_some_and(|e| now.saturating_sub(e.at) <= TTL_SECS);
                let resting = missed
                    .get(&key)
                    .is_some_and(|at| now.saturating_sub(*at) <= RETRY_SECS);
                !fresh && !resting && asking.insert(key)
            })
            .cloned()
            .collect()
    };
    if due.is_empty() {
        return;
    }
    let sweep = tokio::spawn(async move {
        let asks = due.iter().map(|u| async move {
            refresh(u).await;
            asking().lock().remove(&crate::outbox::relay_key(u));
        });
        futures_util::future::join_all(asks).await;
    });
    let _ = tokio::time::timeout(wait, sweep).await;
}

/// TTL-gated sweep over a whole relay set (the read set connects → the
/// manager spawns this): relays fetched inside the TTL are skipped, the
/// rest are asked concurrently. A relay that answers keeps its new
/// document; one that doesn't keeps the old (until the next sweep).
pub async fn refresh_stale(relays: &[String]) {
    let now = now_secs();
    let stale: Vec<String> = {
        let held = map().lock();
        relays
            .iter()
            .filter(|u| {
                held.get(&crate::outbox::relay_key(u))
                    .is_none_or(|e| now.saturating_sub(e.at) > TTL_SECS)
            })
            .cloned()
            .collect()
    };
    if stale.is_empty() {
        return;
    }
    let sweeps = stale.iter().map(|u| refresh(u));
    let _ = futures_util::future::join_all(sweeps).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::EnvGuard;

    #[test]
    fn unknown_stays_unknown_and_snapshot_roundtrips() {
        let _env = EnvGuard::new("nip11-caps");
        // Never fetched: unknown, not unsupported.
        assert_eq!(search("wss://quiet.example"), None);
        // A stored entry round-trips through snapshot().
        let key = crate::outbox::relay_key("wss://r.example");
        map().lock().insert(
            key,
            Entry {
                search: Some(true),
                at: now_secs(),
                ..Default::default()
            },
        );
        assert_eq!(search("wss://r.example"), Some(true));
        let snap = snapshot();
        let hit = snap.iter().find(|c| c.url == "wss://r.example").unwrap();
        assert_eq!(hit.search, Some(true));
        assert!(hit.at > 0);
    }

    #[test]
    fn a_document_is_read_and_cleaned() {
        let doc = serde_json::json!({
            "name": "  Good\u{202E}lay \n relay\u{200B} ",
            "description": "x".repeat(400),
            "supported_nips": [1, 11, 42, -3, 70000, 65],
            "limitation": { "auth_required": true, "payment_required": false },
        });
        let e = parse(&doc, 7).unwrap();
        assert_eq!(
            e.name.as_deref(),
            Some("Goodlay relay"),
            "no override, no zero-width space"
        );
        assert_eq!(
            e.description.map(|d| d.chars().count()),
            Some(DESCRIPTION_CAP)
        );
        assert_eq!(e.nips, Some(vec![1, 11, 42, 65]));
        assert_eq!((e.auth, e.payment), (Some(true), Some(false)));
        assert_eq!(e.search, Some(false), "a NIP list without 50 can't search");
        assert_eq!(e.at, 7);
    }

    #[test]
    fn search_is_said_or_listed_or_unknown() {
        let said = serde_json::json!({ "supported_nips": [1], "limitation": { "search": true } });
        assert_eq!(
            parse(&said, 0).unwrap().search,
            Some(true),
            "the explicit flag wins"
        );
        let listed = serde_json::json!({ "supported_nips": [1, 50] });
        assert_eq!(parse(&listed, 0).unwrap().search, Some(true));
        let quiet = serde_json::json!({ "name": "r" });
        assert_eq!(parse(&quiet, 0).unwrap().search, None);
        assert_eq!(
            parse(&serde_json::json!({ "name": "\u{200B}" }), 0)
                .unwrap()
                .name,
            None
        );
        assert!(parse(&serde_json::json!(["not", "a", "document"]), 0).is_none());
    }

    #[test]
    fn a_relay_that_did_not_answer_rests() {
        let _env = EnvGuard::new("nip11-rest");
        let rt = tokio::runtime::Runtime::new().unwrap();
        // Not a websocket address: no answer, so it rests.
        assert!(!rt.block_on(refresh("https://rest.example")));
        assert!(
            missed()
                .lock()
                .contains_key(&crate::outbox::relay_key("https://rest.example"))
        );
        // ensure() skips it without asking (and so without waiting).
        let started = std::time::Instant::now();
        rt.block_on(ensure(
            &["https://rest.example".to_string()],
            std::time::Duration::from_secs(5),
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(asking().lock().is_empty());
    }

    #[test]
    fn refresh_rejects_non_ws_urls_without_network() {
        let _env = EnvGuard::new("nip11-refresh");
        // Not a websocket url → no document, no entry, no panic.
        assert!(
            !tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(refresh("https://x.example"))
        );
        assert_eq!(search("https://x.example"), None);
    }
}
