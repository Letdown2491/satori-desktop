//! NIP-52 calendar events: tag parsing slice of `src/data/polls.ts` +
//! `src/render/calendar.ts`. A date event (31922) gives its days as ISO
//! dates (`YYYY-MM-DD`), a time event (31923) as Unix seconds; either
//! `end` is exclusive. RSVPs are kind:31925 with an `a` tag, a `d` tag
//! and a `status` tag (accepted | tentative | declined).

use nostr::prelude::*;
use sha2::{Digest, Sha256};

pub struct CalendarData {
    pub title: String,
    /// The first moment: a date event's first day at UTC midnight.
    pub start: u64,
    /// Exclusive: a date event's day after its last.
    pub end: Option<u64>,
    pub location: Option<String>,
    pub description: String,
    /// `d` identifier: the addressable half of the RSVP `a` tag.
    pub d: String,
    /// 31922 (date) or 31923 (time).
    pub kind: u16,
}

impl CalendarData {
    /// Whether the event is whole days (31922) rather than times.
    pub fn is_dates(&self) -> bool {
        self.kind == 31922
    }

    /// The last moment to show, when it differs from the start: a date
    /// event's last day (its `end` is the day after), a time event's end.
    pub fn shown_end(&self) -> Option<u64> {
        let end = if self.is_dates() {
            self.end?.checked_sub(86_400)?
        } else {
            self.end?
        };
        (end > self.start).then_some(end)
    }
}

/// A `start` or `end` value: an ISO date for a date event, Unix seconds
/// for a time event. A date event with seconds, as some clients wrote
/// before the spec settled, still reads.
fn when(kind: u16, v: &str) -> Option<u64> {
    if kind == 31922 {
        crate::nip::fields::iso_date(v).or_else(|| v.parse().ok())
    } else {
        v.parse().ok()
    }
}

pub fn parse(ev: &Event) -> Option<CalendarData> {
    let kind = u16::from(ev.kind);
    let mut title = String::new();
    let mut name = String::new();
    let mut start = None;
    let mut end = None;
    let mut location = None;
    let mut d = String::new();
    for tag in ev.tags.iter() {
        let parts = tag.as_slice();
        match parts.first().map(String::as_str) {
            Some("title") if parts.len() >= 2 => title = parts[1..].join(" "),
            // Deprecated, for when there's no title.
            Some("name") if parts.len() >= 2 => name = parts[1..].join(" "),
            Some("start") if parts.len() >= 2 => start = when(kind, &parts[1]),
            Some("end") if parts.len() >= 2 => end = when(kind, &parts[1]),
            Some("location") if parts.len() >= 2 && location.is_none() => {
                location = Some(parts[1..].join(" "))
            }
            Some("d") if parts.len() >= 2 => d = parts[1].clone(),
            _ => {}
        }
    }
    Some(CalendarData {
        title: if title.is_empty() { name } else { title },
        start: start?,
        end,
        location,
        description: ev.content.clone(),
        d,
        kind,
    })
}

/// The `a` tag value addressing this event: `<kind>:<pubkey>:<d>`.
pub fn a_tag(data: &CalendarData, author: &PublicKey) -> String {
    format!("{}:{}:{}", data.kind, author, data.d)
}

/// An RSVP's tags (NIP-52 kind 31925). Its `d` comes from the event's
/// address, so answering the same event again replaces the answer, and
/// answers to different events never replace each other.
pub fn rsvp_tags(calendar: &Event, data: &CalendarData, status: &str) -> Vec<Tag> {
    let a = a_tag(data, &calendar.pubkey);
    let d: String = Sha256::digest(a.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    vec![
        Tag::identifier(d),
        Tag::custom("a", [a]),
        Tag::event(calendar.id),
        Tag::public_key(calendar.pubkey),
        Tag::custom("status", [status.to_string()]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: u16, tags: &[&[&str]]) -> Event {
        let tags = tags
            .iter()
            .map(|t| Tag::parse(t.iter().copied()).expect("tag"));
        EventBuilder::new(Kind::from(kind), "")
            .tags(tags)
            .finalize(&Keys::generate())
            .expect("signs")
    }

    #[test]
    fn a_date_event_reads_its_days() {
        let ev = event(
            31922,
            &[
                &["d", "run"],
                &["title", "Run"],
                &["start", "2020-09-06"],
                &["end", "2020-09-07"],
            ],
        );
        let c = parse(&ev).expect("parses");
        assert_eq!(c.start, 1_599_350_400);
        assert_eq!(c.end, Some(1_599_436_800));
        // One day: the end is the day after, so nothing more to show.
        assert_eq!(c.shown_end(), None);
        let ev = event(
            31922,
            &[
                &["d", "x"],
                &["start", "2020-09-06"],
                &["end", "2020-09-09"],
            ],
        );
        assert_eq!(
            parse(&ev).and_then(|c| c.shown_end()),
            Some(1_599_350_400 + 2 * 86_400)
        );
    }

    #[test]
    fn a_time_event_reads_seconds() {
        let ev = event(
            31923,
            &[
                &["d", "t"],
                &["name", "Old name"],
                &["start", "1700000000"],
                &["end", "1700003600"],
            ],
        );
        let c = parse(&ev).expect("parses");
        assert_eq!(
            (c.start, c.shown_end()),
            (1_700_000_000, Some(1_700_003_600))
        );
        assert_eq!(c.title, "Old name");
        assert!(parse(&event(31923, &[&["d", "t"], &["start", "2020-09-06"]])).is_none());
    }

    #[test]
    fn an_rsvp_names_its_event_and_keeps_one_answer_per_event() {
        let one = event(31923, &[&["d", "a"], &["start", "1700000000"]]);
        let two = event(31923, &[&["d", "b"], &["start", "1700000000"]]);
        let d_of = |ev: &Event, status: &str| {
            let tags = rsvp_tags(ev, &parse(ev).expect("parses"), status);
            let find = |name: &str| {
                tags.iter()
                    .find(|t| t.as_slice()[0] == name)
                    .map(|t| t.as_slice()[1].clone())
                    .expect(name)
            };
            assert_eq!(find("a"), format!("31923:{}:{}", ev.pubkey, find_d(ev)));
            assert_eq!(find("status"), status);
            find("d")
        };
        fn find_d(ev: &Event) -> String {
            parse(ev).expect("parses").d
        }
        assert_eq!(d_of(&one, "accepted"), d_of(&one, "declined"));
        assert_ne!(d_of(&one, "accepted"), d_of(&two, "accepted"));
        assert_eq!(d_of(&one, "accepted").len(), 64);
    }
}
