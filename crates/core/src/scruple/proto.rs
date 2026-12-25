//! Zaps in Scruple eCash on Nostr, as proposed in
//! <https://github.com/nostr-protocol/nips/pull/2579> and used by Scroop.
//! The zap event itself carries the money: an eCash token only the
//! recipient can spend.
//!
//! Kind 10022 says how someone takes these zaps: their wallet's key and the
//! mints they use. Kind 9322 is one zap.

use nostr::prelude::*;
use scruple_cash_core::blake3_hash;
use serde::{Deserialize, Serialize};

pub const KIND_CONFIG: u16 = 10022;
pub const KIND_ZAP: u16 = 9322;

/// Characters in a wallet key: 83 bytes as hex.
const KEY_LEN: usize = 166;
const TOKEN_PREFIX: &str = "scashA";
const CONTEXT_DOMAIN: &[u8] = b"scruple-nostr-tip-v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mint {
    pub id: String,
    pub url: String,
}

/// How someone takes Scruple zaps.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    pub key: String,
    pub previous: Vec<String>,
    pub mints: Vec<Mint>,
    pub relays: Vec<String>,
}

/// One zap as its event tells it. The token still has to be checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zap {
    pub id: String,
    pub sender: String,
    pub created_at: u64,
    pub token: String,
    pub recipient: String,
    pub mint_id: String,
    pub event_id: Option<String>,
    pub a_tag: Option<String>,
    pub message: String,
    pub salt: Option<String>,
}

/// What a zap is for. With neither an event nor an address it's for the
/// person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub recipient: String,
    #[serde(default)]
    pub event_id: Option<String>,
    #[serde(default)]
    pub a_tag: Option<String>,
    #[serde(default)]
    pub kind: Option<u16>,
}

impl Target {
    pub fn note(ev: &Event) -> Self {
        Self {
            recipient: ev.pubkey.to_hex(),
            event_id: Some(ev.id.to_hex()),
            a_tag: None,
            kind: Some(u16::from(ev.kind)),
        }
    }

    pub fn person(who: &PublicKey) -> Self {
        Self {
            recipient: who.to_hex(),
            event_id: None,
            a_tag: None,
            kind: None,
        }
    }

    /// What the feed's bolts and the profile's button know this zap by: the
    /// post's id, or the person's key.
    pub fn progress_key(&self) -> &str {
        self.event_id
            .as_deref()
            .or(self.a_tag.as_deref())
            .unwrap_or(&self.recipient)
    }
}

type RawTags = Vec<Vec<String>>;

fn raw_tags(ev: &Event) -> RawTags {
    ev.tags.iter().map(|t| t.as_slice().to_vec()).collect()
}

/// The values of every `name` tag.
fn values<'a>(tags: &'a [Vec<String>], name: &'a str) -> impl Iterator<Item = &'a str> {
    tags.iter()
        .filter(move |t| t.len() >= 2 && t[0] == name)
        .map(|t| t[1].as_str())
}

pub fn parse_config(ev: &Event) -> Option<Config> {
    if u16::from(ev.kind) != KIND_CONFIG {
        return None;
    }
    let tags = raw_tags(ev);
    let key = values(&tags, "pubkey").next().and_then(wallet_key)?;
    let mints = mints_in(&tags);
    if mints.is_empty() {
        return None;
    }
    let mut previous: Vec<String> = Vec::new();
    for old in values(&tags, "pubkey_prev").filter_map(wallet_key) {
        if old != key && !previous.contains(&old) {
            previous.push(old);
        }
    }
    let mut relays: Vec<String> = Vec::new();
    for url in values(&tags, "relay") {
        let url = url.trim().trim_end_matches('/').to_string();
        if (url.starts_with("wss://") || url.starts_with("ws://")) && !relays.contains(&url) {
            relays.push(url);
        }
    }
    Some(Config {
        key,
        previous,
        mints,
        relays,
    })
}

/// The older way to say the same, inside a kind 0 profile's content. Satori
/// reads it but doesn't write it.
pub fn parse_profile(content: &str) -> Option<Config> {
    let profile: serde_json::Value = serde_json::from_str(content).ok()?;
    let key = wallet_key(profile.get("scruple_pk")?.as_str()?)?;
    let tags: RawTags = profile
        .get("scruple_mints")?
        .as_array()?
        .iter()
        .filter_map(|m| {
            Some(vec![
                "mint".to_string(),
                m.get("fed_id")?.as_str()?.to_string(),
                m.get("url")?.as_str()?.to_string(),
            ])
        })
        .collect();
    let mints = mints_in(&tags);
    (!mints.is_empty()).then(|| Config {
        key,
        mints,
        ..Config::default()
    })
}

const MANAGED: [&str; 3] = ["pubkey", "pubkey_prev", "mint"];

fn is_managed(tag: &[String]) -> bool {
    tag.first().is_some_and(|n| MANAGED.contains(&n.as_str()))
}

fn keys_in(tags: &[Vec<String>]) -> Vec<String> {
    let mut out = Vec::new();
    for t in tags {
        if t.len() >= 2
            && (t[0] == "pubkey" || t[0] == "pubkey_prev")
            && let Some(key) = wallet_key(&t[1])
            && !out.contains(&key)
        {
            out.push(key);
        }
    }
    out
}

/// The tags of a kind 10022 event that takes zaps with `key`. A key another
/// wallet left there becomes a previous key, and relays and tags Satori
/// doesn't know are kept.
pub fn turn_on(current: &[Vec<String>], key: &str, mints: &[Mint]) -> RawTags {
    let key = key.to_lowercase();
    let mut out = vec![vec!["pubkey".to_string(), key.clone()]];
    for old in keys_in(current).into_iter().filter(|k| *k != key) {
        out.push(vec!["pubkey_prev".into(), old]);
    }
    // Only this wallet's own mints: a zap from one it hasn't joined couldn't
    // be received. An address already listed stays as it is.
    let listed = mints_in(current);
    for mint in mints {
        let mint = listed.iter().find(|m| m.id == mint.id).unwrap_or(mint);
        out.push(vec!["mint".into(), mint.id.clone(), mint.url.clone()]);
    }
    out.extend(current.iter().filter(|t| !is_managed(t)).cloned());
    out
}

/// Stops taking zaps. Without a key or a mint, apps no longer offer them.
pub fn turn_off(current: &[Vec<String>]) -> RawTags {
    keys_in(current)
        .into_iter()
        .map(|k| vec!["pubkey_prev".to_string(), k])
        .chain(current.iter().filter(|t| !is_managed(t)).cloned())
        .collect()
}

pub fn zap_tags(
    token: &str,
    target: &Target,
    mint: &Mint,
    amount: u64,
    salt: &str,
    relay_hint: Option<&str>,
) -> RawTags {
    let tag = |parts: &[&str]| parts.iter().map(|p| p.to_string()).collect::<Vec<_>>();
    let mut out = vec![
        tag(&["scash", token]),
        tag(&["salt", salt]),
        tag(&["p", &target.recipient]),
        tag(&["u", &mint.id, &mint.url]),
        tag(&["amount", &amount.to_string()]),
    ];
    if let Some(id) = &target.event_id {
        let mut e = tag(&["e", id]);
        e.extend(relay_hint.map(str::to_string));
        out.push(e);
    }
    if let Some(a) = &target.a_tag {
        out.push(tag(&["a", a]));
    }
    if let Some(kind) = target.kind {
        out.push(tag(&["k", &kind.to_string()]));
    }
    out
}

/// Only reads the event. The token inside still has to be checked and
/// claimed.
pub fn parse_zap(ev: &Event) -> Option<Zap> {
    if u16::from(ev.kind) != KIND_ZAP {
        return None;
    }
    let tags = raw_tags(ev);
    let tag = |name| values(&tags, name).next();
    let hex64 = |s: &str| Some(s.trim().to_lowercase()).filter(|s| is_hex_of(s, 64));
    let salt = match tag("salt") {
        Some(s) => Some(hex64(s)?),
        None => None,
    };
    Some(Zap {
        id: ev.id.to_hex(),
        sender: ev.pubkey.to_hex(),
        created_at: ev.created_at.as_secs(),
        token: tag("scash")
            .filter(|t| t.starts_with(TOKEN_PREFIX))?
            .to_string(),
        recipient: tag("p").and_then(hex64)?,
        mint_id: tag("u").and_then(hex64)?,
        event_id: tag("e").and_then(hex64),
        a_tag: tag("a").map(str::to_string),
        message: ev.content.clone(),
        salt,
    })
}

/// The hash that ties a token to who sent it, to whom and for what. The
/// sender works it into the token's secrets, so nobody can copy the token
/// into an event of their own. None if a key isn't hex.
pub fn context_hash(sender: &str, target: &Target) -> Option<[u8; 32]> {
    let mut data = CONTEXT_DOMAIN.to_vec();
    data.extend(unhex32(sender)?);
    data.extend(unhex32(&target.recipient)?);
    for text in [&target.event_id, &target.a_tag] {
        let text = text.as_deref().unwrap_or_default().as_bytes();
        data.extend((text.len() as u32).to_le_bytes());
        data.extend(text);
    }
    Some(blake3_hash(&data))
}

/// An address a mint can be reached at, or None. Plain http is only safe
/// for an onion address, and in a debug build for a test mint on this
/// computer.
pub fn mint_url(text: &str) -> Option<String> {
    let typed = text.trim().trim_end_matches('/');
    let url = if typed.contains("://") {
        typed.to_string()
    } else {
        format!("https://{typed}")
    };
    let parsed = url::Url::parse(&url).ok()?;
    let host = parsed.host_str()?;
    let plain_is_safe = host.ends_with(".onion") || (cfg!(debug_assertions) && host == "127.0.0.1");
    let safe = parsed.scheme() == "https" || (parsed.scheme() == "http" && plain_is_safe);
    let plain = parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none();
    // A path is part of the address, but spaces and control characters
    // aren't, and the parser quietly drops some of those.
    let clean = !url.chars().any(|c| c.is_whitespace() || c.is_control());
    (safe && plain && clean && host.contains('.')).then_some(url)
}

fn mints_in(tags: &[Vec<String>]) -> Vec<Mint> {
    let mut out: Vec<Mint> = Vec::new();
    for t in tags.iter().filter(|t| t.len() >= 3 && t[0] == "mint") {
        let id = t[1].trim().to_lowercase();
        if is_hex_of(&id, 64)
            && !out.iter().any(|m| m.id == id)
            && let Some(url) = mint_url(&t[2])
        {
            out.push(Mint { id, url });
        }
    }
    out
}

fn wallet_key(text: &str) -> Option<String> {
    Some(text.trim().to_lowercase()).filter(|k| is_hex_of(k, KEY_LEN))
}

fn is_hex_of(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

pub(crate) fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

pub(crate) fn unhex32(text: &str) -> Option<[u8; 32]> {
    unhex(text)?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "9f3a000000000000000000000000000000000000000000000000000000000001";
    const OTHER_ID: &str = "9f3a000000000000000000000000000000000000000000000000000000000002";

    fn key(c: &str) -> String {
        c.repeat(KEY_LEN)
    }

    fn tags(raw: &[&[&str]]) -> RawTags {
        raw.iter()
            .map(|t| t.iter().map(|s| s.to_string()).collect())
            .collect()
    }

    fn event(kind: u16, raw: &[Vec<String>], content: &str) -> Event {
        EventBuilder::new(Kind::Custom(kind), content)
            .tags(raw.iter().map(|t| Tag::parse(t.clone()).unwrap()))
            .finalize(&Keys::generate())
            .unwrap()
    }

    #[test]
    fn a_config_needs_a_key_and_a_mint() {
        let (a, b) = (key("a"), key("b"));
        let full = tags(&[
            &["pubkey", &a.to_uppercase()],
            &["pubkey_prev", &b],
            &["pubkey_prev", &a],
            &["mint", ID, "https://mint.example/"],
            &["mint", ID, "https://again.example"],
            &["mint", OTHER_ID, "http://plain.example"],
            &["relay", "wss://r.example/"],
            &["relay", "https://not-a-relay.example"],
        ]);
        let config = parse_config(&event(KIND_CONFIG, &full, "")).unwrap();
        assert_eq!(config.key, a);
        assert_eq!(config.previous, [b]);
        assert_eq!(
            config.mints,
            [Mint {
                id: ID.into(),
                url: "https://mint.example".into()
            }]
        );
        assert_eq!(config.relays, ["wss://r.example"]);
        assert_eq!(parse_config(&event(KIND_CONFIG, &full[..1], "")), None);
        assert_eq!(parse_config(&event(KIND_CONFIG, &full[1..], "")), None);
        assert_eq!(parse_config(&event(1, &full, "")), None);
    }

    #[test]
    fn an_old_profile_says_the_same() {
        let json = format!(
            r#"{{"name":"x","scruple_pk":"{}","scruple_mints":[{{"fed_id":"{ID}","url":"https://mint.example"}},7]}}"#,
            key("c")
        );
        let config = parse_profile(&json).unwrap();
        assert_eq!((config.key, config.mints.len()), (key("c"), 1));
        assert_eq!(parse_profile(r#"{"scruple_pk":"abc"}"#), None);
        assert_eq!(parse_profile("not json"), None);
    }

    #[test]
    fn turning_it_on_keeps_old_keys_and_unknown_tags() {
        let (mine, other, older) = (key("a"), key("b"), key("c"));
        let current = tags(&[
            &["pubkey", &other],
            &["pubkey_prev", &older],
            &["mint", ID, "https://listed.example"],
            &["mint", OTHER_ID, "https://theirs.example"],
            &["relay", "wss://r.example"],
            &["new", "thing"],
        ]);
        let mints = [Mint {
            id: ID.into(),
            url: "https://ours.example".into(),
        }];
        assert_eq!(
            turn_on(&current, &mine, &mints),
            tags(&[
                &["pubkey", &mine],
                &["pubkey_prev", &other],
                &["pubkey_prev", &older],
                &["mint", ID, "https://listed.example"],
                &["relay", "wss://r.example"],
                &["new", "thing"],
            ])
        );
        let off = turn_off(&turn_on(&current, &mine, &mints));
        assert!(off.iter().all(|t| t[0] != "pubkey" && t[0] != "mint"));
        assert_eq!(values(&off, "pubkey_prev").count(), 3);
        assert_eq!(parse_config(&event(KIND_CONFIG, &off, "")), None);
    }

    #[test]
    fn a_zap_reads_back_and_bad_ones_are_dropped() {
        let who = Keys::generate().public_key();
        let target = Target {
            event_id: Some(OTHER_ID.into()),
            kind: Some(1),
            ..Target::person(&who)
        };
        let mint = Mint {
            id: ID.into(),
            url: "https://mint.example".into(),
        };
        let raw = zap_tags(
            "scashAabc",
            &target,
            &mint,
            500,
            ID,
            Some("wss://r.example"),
        );
        let ev = event(KIND_ZAP, &raw, "hi");
        let zap = parse_zap(&ev).unwrap();
        assert_eq!(zap.recipient, who.to_hex());
        assert_eq!(zap.event_id.as_deref(), Some(OTHER_ID));
        assert_eq!((zap.message.as_str(), zap.mint_id.as_str()), ("hi", ID));
        assert_eq!(zap.salt.as_deref(), Some(ID));
        for missing in ["scash", "p", "u"] {
            let raw: Vec<_> = raw.iter().filter(|t| t[0] != missing).cloned().collect();
            assert_eq!(parse_zap(&event(KIND_ZAP, &raw, "")), None, "{missing}");
        }
        let mut bad = raw.clone();
        bad[1][1] = "xyz".into();
        assert_eq!(parse_zap(&event(KIND_ZAP, &bad, "")), None);
    }

    /// The value satori-android's test has, which was checked with the
    /// Scruple SDK other apps use.
    #[test]
    fn the_context_matches_other_apps() {
        let target = Target {
            recipient: "b".repeat(64),
            event_id: Some("e".repeat(64)),
            a_tag: None,
            kind: None,
        };
        assert_eq!(
            hex(&context_hash(&"a".repeat(64), &target).unwrap()),
            "1182e913a92f2c77033b67dab564185c674076e66fc6de5e40d8eb5d5dd4d4ac"
        );
    }

    #[test]
    fn the_context_ties_a_token_to_its_zap() {
        let (sender, recipient) = ("11".repeat(32), "22".repeat(32));
        let person = Target {
            recipient,
            event_id: None,
            a_tag: None,
            kind: Some(1),
        };
        let note = Target {
            event_id: Some(ID.into()),
            ..person.clone()
        };
        let base = context_hash(&sender, &person).unwrap();
        assert_ne!(context_hash(&sender, &note).unwrap(), base);
        assert_ne!(context_hash(&"33".repeat(32), &person).unwrap(), base);
        // The kind isn't part of it.
        let other_kind = Target {
            kind: None,
            ..person.clone()
        };
        assert_eq!(context_hash(&sender, &other_kind).unwrap(), base);
        // An event and an address with the same text differ.
        let address = Target {
            a_tag: Some(ID.into()),
            ..person.clone()
        };
        assert_ne!(
            context_hash(&sender, &address),
            context_hash(&sender, &note)
        );
        assert_eq!(context_hash("nope", &person), None);
    }

    #[test]
    fn mint_addresses_are_checked() {
        assert_eq!(
            mint_url(" mint.example/ ").as_deref(),
            Some("https://mint.example")
        );
        assert_eq!(
            mint_url("https://mint.example/path").as_deref(),
            Some("https://mint.example/path")
        );
        assert!(mint_url("http://abc.onion").is_some());
        for bad in [
            "",
            "http://mint.example",
            "https://user:pass@mint.example",
            "https://mint.example/?q=1",
            "https://mint.example/#x",
            "https://localhost",
            "ftp://mint.example",
            "https://mint.exa\nmple",
        ] {
            assert_eq!(mint_url(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(unhex(&hex(&[0, 15, 255])), Some(vec![0, 15, 255]));
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex32("ab"), None);
    }
}
