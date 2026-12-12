//! Cross-NIP single-tag fields — the small render-side accessors that
//! several NIPs hang off one tag: NIP-36 `content-warning` (sensitive
//! content never renders raw), NIP-31 `alt` (a kind's self-description
//! for clients that don't implement it), NIP-14/NIP-24 `subject`/`title`
//! (a kind-1 row header), NIP-30 `emoji` (shortcode → image url).

use nostr::prelude::*;

/// The one tag-value kernel (audit dup: three drifted copies —
/// notifications' filtered empty, fields'/goal's raw). Returns the tag's
/// first value slot, trimmed; the EMPTY-VALUE policy belongs to the call
/// site (alt filters it out, a coordinate treats it as absent) so one
/// helper can serve both.
pub(crate) fn tag_value(ev: &Event, name: &str) -> Option<String> {
    ev.tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some(name))
        .and_then(|t| t.as_slice().get(1).cloned())
        .map(|v| v.trim().to_string())
}

/// NIP-36: the content warning's reason (the tag's value may be absent
/// or empty — the veil renders a generic line then; the tag's PRESENCE
/// is the warning).
pub fn content_warning(ev: &Event) -> Option<String> {
    ev.tags
        .iter()
        .find(|t| {
            matches!(
                t.as_slice().first().map(String::as_str),
                Some("content-warning") | Some("cw")
            )
        })
        .map(|t| {
            t.as_slice()
                .get(1)
                .map(|r| r.trim().to_string())
                .unwrap_or_default()
        })
}

/// NIP-31: the `alt` tag — a one-line, human-readable description of
/// what the event is, written by its author for clients that don't
/// implement the kind. Empty values are no description.
pub fn alt_description(ev: &Event) -> Option<String> {
    tag_value(ev, "alt").filter(|a| !a.is_empty())
}

/// NIP-14 (and NIP-24's carryover): a kind-1 subject line. `subject` is
/// the spec spelling; `title` is what some clients send. Long-form and
/// media kinds carry real title fields (NIP-23 `title`, NIP-71 first
/// line) and never reach for this.
pub fn subject_title(ev: &Event) -> Option<String> {
    tag_value(ev, "subject")
        .or_else(|| tag_value(ev, "title"))
        .filter(|s| !s.is_empty())
}

/// NIP-30: the event's own `["emoji", <shortcode>, <url>]` tags, in tag
/// order. Shortcodes resolve per event: the tags ride the note, and the
/// kind-10030 profile set is the COMPOSER's palette (a separate surface).
pub fn emoji_tags(ev: &Event) -> Vec<(String, String)> {
    ev.tags
        .iter()
        .filter(|t| t.as_slice().first().map(String::as_str) == Some("emoji"))
        .filter_map(|t| {
            let code = t.as_slice().get(1)?.to_string();
            let url = t.as_slice().get(2)?.to_string();
            (!code.is_empty() && !url.is_empty()).then_some((code, url))
        })
        .collect()
}

/// An ISO 8601 calendar date (`YYYY-MM-DD`) as seconds at its UTC
/// midnight: a search's `since:2026-01-31`, a NIP-52 date event's day.
pub fn iso_date(v: &str) -> Option<u64> {
    let mut parts = v.split('-');
    let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
    if !v.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        return None;
    }
    if parts.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return None;
    }
    let (y, m, d): (i64, u32, u32) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + u32::from(leap),
        _ => return None,
    };
    if !(1..=days).contains(&d) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_dates_are_utc_midnights() {
        assert_eq!(iso_date("1970-01-01"), Some(0));
        assert_eq!(iso_date("2020-09-06"), Some(1_599_350_400));
        assert_eq!(iso_date("2024-02-29"), Some(1_709_164_800));
        assert_eq!(iso_date("2020-9-6"), None);
        assert_eq!(iso_date("2020-13-01"), None);
        assert_eq!(iso_date("1599350400"), None);
        assert_eq!(iso_date("2026-02-29"), None);
        assert_eq!(iso_date("2026-04-31"), None);
        assert_eq!(iso_date("2026-+1-01"), None);
    }

    fn ev_with(tags: Vec<Tag>) -> Event {
        let keys = Keys::generate();
        let unsigned = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::now(),
            Kind::TextNote,
            tags,
            String::new(),
        );
        keys.sign_event(unsigned).unwrap()
    }

    #[test]
    fn content_warning_reads_reason_and_tolerates_empty() {
        let ev = ev_with(vec![Tag::custom(
            "content-warning",
            ["graphic war footage".to_string()],
        )]);
        assert_eq!(content_warning(&ev).as_deref(), Some("graphic war footage"));
        // An empty reason is still a warning (the veil shows a generic
        // line), and the `cw` spelling some clients use counts.
        let bare = ev_with(vec![Tag::custom("content-warning", Vec::<String>::new())]);
        assert_eq!(content_warning(&bare).as_deref(), Some(""));
        let cw = ev_with(vec![Tag::custom("cw", ["sensitive".to_string()])]);
        assert_eq!(content_warning(&cw).as_deref(), Some("sensitive"));
        assert!(content_warning(&ev_with(vec![])).is_none());
    }

    #[test]
    fn alt_description_requires_non_empty() {
        let ev = ev_with(vec![Tag::custom(
            "alt",
            ["a kind-2222 reply: a riddle".to_string()],
        )]);
        assert_eq!(
            alt_description(&ev).as_deref(),
            Some("a kind-2222 reply: a riddle")
        );
        let bare = ev_with(vec![Tag::custom("alt", ["  ".to_string()])]);
        assert!(alt_description(&bare).is_none());
    }

    #[test]
    fn subject_prefers_subject_then_title() {
        let both = ev_with(vec![
            Tag::custom("title", ["the NIP-24 spelling".to_string()]),
            Tag::custom("subject", ["the NIP-14 spelling".to_string()]),
        ]);
        assert_eq!(subject_title(&both).as_deref(), Some("the NIP-14 spelling"));
        let titled = ev_with(vec![Tag::custom("title", ["fallback".to_string()])]);
        assert_eq!(subject_title(&titled).as_deref(), Some("fallback"));
        assert!(subject_title(&ev_with(vec![])).is_none());
    }

    #[test]
    fn emoji_tags_in_order_junk_dropped() {
        let ev = ev_with(vec![
            Tag::custom(
                "emoji",
                ["sox".to_string(), "https://a/sox.png".to_string()],
            ),
            Tag::custom("emoji", ["broken".to_string()]),
            Tag::custom("emoji", Vec::<String>::new()),
            Tag::custom("p", ["not".to_string(), "an emoji".to_string()]),
            Tag::custom(
                "emoji",
                ["bounce".to_string(), "https://a/bounce.png".to_string()],
            ),
        ]);
        let tags = emoji_tags(&ev);
        assert_eq!(
            tags,
            vec![
                ("sox".to_string(), "https://a/sox.png".to_string()),
                ("bounce".to_string(), "https://a/bounce.png".to_string()),
            ]
        );
    }
}
