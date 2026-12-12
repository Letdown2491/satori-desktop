//! Search queries (NIP-50): the operator grammar the retired webapp's
//! data/search.ts spoke, so a search typed into Satori for the web means
//! the same thing it did in 0.7.
//!
//! A query mixes free text with operators. Free text becomes the NIP-50
//! `search` field. `#tag` and `t:tag` become `#t`, `since:` and `until:`
//! become the filter's time bounds, and `by:` and `p:` name people, which
//! the caller resolves to keys (it has the profile cache and the network).
//! `has:image|video|link` and `site:<domain>` can't be said in a filter, so
//! they check the notes that come back. An unknown `word:` is free text.
//!
//! Nostr has no shared full-text index, so search asks a few dedicated
//! search relays (the defaults below, liveness-tested for 0.7); a relay
//! whose NIP-11 document says it can't search is skipped (nip11.rs).

use nostr::prelude::*;

/// Where note searches go when the user hasn't chosen.
pub const NOTE_RELAYS: [&str; 3] = [
    "wss://search.nos.today",
    "wss://relay.ditto.pub",
    "wss://antiprimal.net",
];

/// Where people searches go when the user hasn't chosen.
pub const PEOPLE_RELAYS: [&str; 3] = [
    "wss://relay.ditto.pub",
    "wss://relay.vertexlab.io",
    "wss://antiprimal.net",
];

/// What `has:` can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Has {
    Image,
    Video,
    Link,
}

/// A query split into free text and operators. Pure: nothing resolved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    /// Free text, for the NIP-50 `search` field.
    pub text: String,
    /// `#tag` or `t:tag`, lowercased (NIP-24).
    pub tags: Vec<String>,
    /// `by:` as typed: npub, nprofile, hex or a name.
    pub by: Vec<String>,
    /// `p:` as typed: the notes must mention these people.
    pub mentions: Vec<String>,
    pub since: Option<u64>,
    pub until: Option<u64>,
    pub has: Vec<Has>,
    /// `site:` domains, lowercased, without `www.`.
    pub sites: Vec<String>,
}

impl Query {
    /// Split a typed query. `now` is the clock for relative times.
    pub fn parse(q: &str, now: u64) -> Self {
        let mut out = Query::default();
        let mut free: Vec<&str> = Vec::new();
        for tok in q.split_whitespace() {
            if let Some(tag) = tok.strip_prefix('#').filter(|t| !t.is_empty()) {
                out.tags.push(tag.to_lowercase());
                continue;
            }
            if let Some((op, val)) = tok.split_once(':')
                && !op.is_empty()
                && !val.is_empty()
                && op.chars().all(|c| c.is_ascii_alphabetic())
            {
                match op.to_ascii_lowercase().as_str() {
                    "t" => {
                        out.tags.push(val.to_lowercase());
                        continue;
                    }
                    "by" => {
                        out.by.push(val.to_string());
                        continue;
                    }
                    "p" => {
                        out.mentions.push(val.to_string());
                        continue;
                    }
                    "has" => {
                        let has = match val.to_ascii_lowercase().as_str() {
                            "image" => Some(Has::Image),
                            "video" => Some(Has::Video),
                            "link" => Some(Has::Link),
                            _ => None,
                        };
                        if let Some(h) = has {
                            out.has.push(h);
                            continue;
                        }
                    }
                    "site" => {
                        let site = val.to_lowercase();
                        out.sites
                            .push(site.strip_prefix("www.").unwrap_or(&site).to_string());
                        continue;
                    }
                    "since" | "until" => {
                        if let Some(t) = parse_when(val, now) {
                            if op.eq_ignore_ascii_case("since") {
                                out.since = Some(t);
                            } else {
                                out.until = Some(t);
                            }
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            free.push(tok);
        }
        out.text = free.join(" ");
        out
    }

    /// Whether a relay can be asked anything: free text, a tag, a mention
    /// or a time. `has:` and `site:` alone can't be (no relay lists "all
    /// notes with a picture"), so such a query finds nothing.
    pub fn askable(&self) -> bool {
        !self.text.is_empty()
            || !self.tags.is_empty()
            || !self.mentions.is_empty()
            || self.since.is_some()
            || self.until.is_some()
    }

    /// The checks a relay can't make: `has:` and `site:`.
    pub fn post_filters(&self) -> bool {
        !self.has.is_empty() || !self.sites.is_empty()
    }

    /// Whether a note passes `has:` and `site:`.
    pub fn passes(&self, ev: &Event) -> bool {
        let c = &ev.content;
        for h in &self.has {
            let ok = match h {
                Has::Image => has_ext(c, IMAGE_EXTS) || has_imeta(ev, "image/"),
                Has::Video => has_ext(c, VIDEO_EXTS) || has_imeta(ev, "video/"),
                Has::Link => links(c).next().is_some(),
            };
            if !ok {
                return false;
            }
        }
        if !self.sites.is_empty() {
            let hosts: Vec<String> = links(c)
                .filter_map(|u| Url::parse(u).ok())
                .filter_map(|u| u.host_str().map(|h| h.to_lowercase()))
                .map(|h| h.strip_prefix("www.").map(str::to_string).unwrap_or(h))
                .collect();
            let hit = self.sites.iter().any(|site| {
                hosts
                    .iter()
                    .any(|h| h == site || h.ends_with(&format!(".{site}")))
            });
            if !hit {
                return false;
            }
        }
        true
    }

    /// Whether a note holds every free-text word, for searches that ask
    /// ordinary relays (an author's own), which can't search text.
    pub fn text_matches(&self, ev: &Event) -> bool {
        let content = ev.content.to_lowercase();
        self.text
            .split_whitespace()
            .all(|w| content.contains(&w.to_lowercase()))
    }
}

/// "2024-01-01" (UTC midnight) or a relative "7d", "24h", "2w", "30m".
fn parse_when(v: &str, now: u64) -> Option<u64> {
    let lower = v.to_ascii_lowercase();
    if let Some(unit) = lower.chars().last()
        && let Ok(n) = lower[..lower.len() - unit.len_utf8()].parse::<u64>()
    {
        let per = match unit {
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            'w' => 604_800,
            _ => return parse_date(v),
        };
        return Some(now.saturating_sub(n.saturating_mul(per)));
    }
    parse_date(v)
}

/// A calendar date, as seconds at its UTC midnight.
fn parse_date(v: &str) -> Option<u64> {
    let mut parts = v.split('-');
    let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return None;
    }
    let (y, m, d): (i64, u32, u32) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400).ok()
}

const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "avif", "bmp", "svg"];
const VIDEO_EXTS: &[&str] = &["mp4", "webm", "mov", "m4v", "ogv", "mkv"];

/// The http(s) links in a note's text.
fn links(content: &str) -> impl Iterator<Item = &str> {
    content.split_whitespace().filter_map(|w| {
        let start = w.find("https://").or_else(|| w.find("http://"))?;
        Some(w[start..].trim_end_matches([')', ',', '.', ';', '!', '?', '"', '\'']))
    })
}

/// Whether a link in the text ends in one of these extensions (a query
/// string after it is fine).
fn has_ext(content: &str, exts: &[&str]) -> bool {
    links(content).any(|u| {
        let path = u.split(['?', '#']).next().unwrap_or(u);
        path.rsplit_once('.')
            .is_some_and(|(_, ext)| exts.iter().any(|e| ext.eq_ignore_ascii_case(e)))
    })
}

/// Whether a NIP-92 imeta tag names a file of this type.
fn has_imeta(ev: &Event, mime: &str) -> bool {
    ev.tags.iter().any(|t| {
        let s = t.as_slice();
        s.first().is_some_and(|k| k == "imeta")
            && s.iter().skip(1).any(|p| {
                p.strip_prefix("m ")
                    .is_some_and(|m| m.to_ascii_lowercase().starts_with(mime))
            })
    })
}

/// How well a profile answers a typed name, to pick the right "jack" out
/// of many: its name or handle exactly (4), its NIP-05 name or domain (2).
/// Higher is better; 0 is no match worth taking over the relay's own
/// order.
pub fn name_score(name: &str, handle: &str, nip05: &str, typed: &str) -> u8 {
    let q = typed.to_lowercase();
    let mut score = 0;
    if name.to_lowercase() == q || handle.to_lowercase() == q {
        score += 4;
    }
    // NIP-05's "_@domain" is the domain's own name: "_@fiatjaf.com" is
    // fiatjaf.
    let nip05 = nip05.to_lowercase();
    let (local, domain) = nip05.split_once('@').unwrap_or((nip05.as_str(), ""));
    let local = if local == "_" {
        domain.split('.').next().unwrap_or_default()
    } else {
        local
    };
    if local == q || nip05 == q || domain == q {
        score += 2;
    }
    score
}

/// A key written out: hex, npub or nprofile.
pub fn key_of(s: &str) -> Option<PublicKey> {
    let s = s.strip_prefix("nostr:").unwrap_or(s);
    PublicKey::parse(s)
        .ok()
        .or_else(|| Nip19Profile::from_bech32(s).ok().map(|p| p.public_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn a_query_splits_into_words_and_operators() {
        let q = Query::parse(
            "rust #Nostr t:Bitcoin by:jack p:npub1xyz has:image has:pdf site:www.Example.com since:7d until:2026-01-02 why:not",
            NOW,
        );
        assert_eq!(q.text, "rust has:pdf why:not");
        assert_eq!(q.tags, ["nostr", "bitcoin"]);
        assert_eq!(q.by, ["jack"]);
        assert_eq!(q.mentions, ["npub1xyz"]);
        assert_eq!(q.has, [Has::Image]);
        assert_eq!(q.sites, ["example.com"]);
        assert_eq!(q.since, Some(NOW - 7 * 86_400));
        assert_eq!(q.until, Some(1_767_312_000), "2026-01-02 at UTC midnight");
        assert!(q.askable());
    }

    #[test]
    fn a_bad_time_and_a_lone_hash_stay_words() {
        let q = Query::parse("since:soon # until:2026-13-01", NOW);
        assert_eq!(q.text, "since:soon # until:2026-13-01");
        assert_eq!(q.since, None);
        assert_eq!(q.until, None);
    }

    #[test]
    fn has_and_site_alone_ask_nothing() {
        assert!(!Query::parse("has:image site:example.com", NOW).askable());
        assert!(Query::parse("#art has:image", NOW).askable());
    }

    fn note(content: &str, tags: Vec<Tag>) -> Event {
        EventBuilder::new(Kind::TextNote, content)
            .tags(tags)
            .finalize(&Keys::generate())
            .expect("signs")
    }

    #[test]
    fn has_and_site_check_the_note() {
        let pic = note("look (https://cdn.example.com/a.PNG?w=2), nice", vec![]);
        let blossom = note(
            "https://b.example/abc",
            vec![Tag::parse(["imeta", "url https://b.example/abc", "m image/jpeg"]).unwrap()],
        );
        let film = note(
            "https://www.youtube.com/watch?v=1 and https://x.example/v.mp4",
            vec![],
        );
        let words = note("no links, just a.png", vec![]);
        let image = Query::parse("has:image", NOW);
        assert!(image.passes(&pic));
        assert!(
            image.passes(&blossom),
            "an imeta tag says what a bare link is"
        );
        assert!(
            !image.passes(&words),
            "a file name that isn't a link isn't a picture"
        );
        assert!(Query::parse("has:video", NOW).passes(&film));
        assert!(Query::parse("has:link", NOW).passes(&film));
        assert!(!Query::parse("has:link", NOW).passes(&words));
        assert!(Query::parse("site:youtube.com", NOW).passes(&film));
        assert!(
            Query::parse("site:example.com", NOW).passes(&pic),
            "a subdomain counts"
        );
        assert!(!Query::parse("site:ample.com", NOW).passes(&pic));
    }

    #[test]
    fn every_word_must_be_there() {
        let ev = note("Rust on Nostr is fun", vec![]);
        assert!(Query::parse("nostr RUST", NOW).text_matches(&ev));
        assert!(!Query::parse("nostr go", NOW).text_matches(&ev));
    }

    #[test]
    fn the_right_name_wins() {
        assert_eq!(name_score("Jack", "jack", "jack@cash.app", "jack"), 6);
        assert_eq!(name_score("Jack Smith", "jsmith", "", "jack"), 0);
        assert_eq!(name_score("J", "x", "jack@example.com", "jack"), 2);
        assert_eq!(
            name_score("fiatjaf", "", "_@fiatjaf.com", "fiatjaf"),
            6,
            "_@ is the domain's name"
        );
        assert_eq!(name_score("x", "", "_@fiatjaf.com", "fiatjaf.com"), 2);
    }

    #[test]
    fn keys_are_read_in_any_form() {
        let pk = Keys::generate().public_key();
        assert_eq!(key_of(&pk.to_hex()), Some(pk));
        assert_eq!(key_of(&pk.to_bech32().unwrap()), Some(pk));
        let nprofile = Nip19Profile::new(pk, []).to_bech32().unwrap();
        assert_eq!(key_of(&format!("nostr:{nprofile}")), Some(pk));
        assert_eq!(key_of("jack"), None);
    }
}
