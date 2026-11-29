//! NIP-88 polls — tag parsing slice of `src/data/polls.ts` +
//! `src/render/poll.ts`.

use nostr::prelude::*;
use std::collections::HashMap;

pub struct PollData {
    /// `(option_id, label)` in event order.
    pub options: Vec<(String, String)>,
    /// Multiple selections allowed (`polltype: multiplechoice`).
    pub multiple: bool,
    /// `endsAt` timestamp, if a voting window was set.
    pub ends_at: Option<u64>,
}

pub fn parse(ev: &Event) -> Option<PollData> {
    let mut options = Vec::new();
    let mut multiple = false;
    let mut ends_at = None;
    // Tag names per the publisher (manager.rs post_poll) and the TS
    // reference (nip88.ts parsePollOptions/parsePollType/parseEndsAt):
    // `option`, `polltype`, `endsAt`. (The first cut read "poll-option" /
    // "poll-multiple" / "poll-end" — tags nothing ever wrote, so satori's
    // own polls fell back to note cards in its own feed.)
    for tag in ev.tags.clone().to_vec() {
        let parts = tag.as_slice();
        match parts.first().map(String::as_str) {
            Some("option") if parts.len() >= 3 => {
                options.push((parts[1].clone(), parts[2..].join(" ")));
            }
            Some("polltype") => {
                multiple = parts.get(1).map(String::as_str) == Some("multiplechoice");
            }
            Some("endsAt") => {
                ends_at = parts.get(1).and_then(|v| v.parse().ok());
            }
            _ => {}
        }
    }
    (!options.is_empty()).then_some(PollData {
        options,
        multiple,
        ends_at,
    })
}

/// Each voter's ballot: their newest kind:1018 for this poll, dated
/// before it closed. A later one replaces it.
fn ballots<'a>(poll: &Event, data: &PollData, votes: &'a [Event]) -> HashMap<PublicKey, &'a Event> {
    let mut latest: HashMap<PublicKey, &Event> = HashMap::new();
    for ev in votes {
        let counts = u16::from(ev.kind) == 1018
            && ev.tags.event_ids().any(|id| id == poll.id)
            && data
                .ends_at
                .is_none_or(|end| ev.created_at.as_secs() <= end);
        if !counts {
            continue;
        }
        let newest = latest.entry(ev.pubkey).or_insert(ev);
        if (ev.created_at, ev.id) > (newest.created_at, newest.id) {
            *newest = ev;
        }
    }
    latest
}

/// The options a ballot picks: each once, and only the first response
/// in a single-choice poll. Ids the poll doesn't have are dropped.
fn picks(data: &PollData, ballot: &Event) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let responses = ballot.tags.iter().filter_map(|t| match t.as_slice() {
        [name, id, ..] if name == "response" => Some(id),
        _ => None,
    });
    for id in responses.take(if data.multiple { usize::MAX } else { 1 }) {
        if !out.contains(id) && data.options.iter().any(|(o, _)| o == id) {
            out.push(id.clone());
        }
    }
    out
}

/// What one voter picked. None when they have no ballot that counts.
pub fn picked(poll: &Event, votes: &[Event], voter: &PublicKey) -> Option<Vec<String>> {
    let data = parse(poll)?;
    let ballot = *ballots(poll, &data, votes).get(voter)?;
    Some(picks(&data, ballot)).filter(|p| !p.is_empty())
}

/// Votes per option id, one ballot per voter.
pub fn tally(poll: &Event, votes: &[Event]) -> Vec<(String, u32)> {
    let Some(data) = parse(poll) else {
        return Vec::new();
    };
    let mut counts: HashMap<String, u32> = HashMap::new();
    for ballot in ballots(poll, &data, votes).values() {
        for id in picks(&data, ballot) {
            *counts.entry(id).or_insert(0) += 1;
        }
    }
    let mut out: Vec<(String, u32)> = counts.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A poll shaped exactly as post_poll signs it (manager.rs): `option`
    /// tags with random ids, a `polltype`, an absolute `endsAt`.
    fn poll_event(multi: bool) -> Event {
        let keys = Keys::generate();
        let unsigned = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::from_secs(1),
            Kind::Custom(1068),
            vec![
                Tag::custom("option", ["opta1b2c3d".to_string(), "yes".to_string()]),
                Tag::custom("option", ["opte4f5g6h".to_string(), "no".to_string()]),
                Tag::custom(
                    "polltype",
                    [if multi {
                        "multiplechoice"
                    } else {
                        "singlechoice"
                    }
                    .to_string()],
                ),
                Tag::custom("endsAt", ["1770000000".to_string()]),
            ],
            "yes or no",
        );
        keys.sign_event(unsigned).unwrap()
    }

    #[test]
    fn parse_reads_the_publisher_tags() {
        let single = parse(&poll_event(false)).expect("a tagged poll parses");
        assert_eq!(single.options.len(), 2);
        assert_eq!(single.options[0].1, "yes");
        assert!(!single.multiple);
        assert_eq!(single.ends_at, Some(1_770_000_000));

        let multi = parse(&poll_event(true)).expect("a tagged poll parses");
        assert!(multi.multiple);
    }

    #[test]
    fn an_optionless_poll_is_not_a_poll() {
        let keys = Keys::generate();
        let unsigned = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::from_secs(1),
            Kind::Custom(1068),
            Vec::<Tag>::new(),
            "not really a poll",
        );
        let ev = keys.sign_event(unsigned).unwrap();
        assert!(parse(&ev).is_none());
    }

    fn vote(keys: &Keys, poll: &Event, at: u64, responses: &[&str]) -> Event {
        let mut tags = vec![Tag::event(poll.id)];
        tags.extend(responses.iter().map(|r| Tag::custom("response", [*r])));
        let at = Timestamp::from_secs(at);
        let unsigned = UnsignedEvent::new(keys.public_key(), at, Kind::Custom(1018), tags, "");
        keys.sign_event(unsigned).unwrap()
    }

    #[test]
    fn the_newest_ballot_before_the_close_counts() {
        let (yes, no) = ("opta1b2c3d", "opte4f5g6h");
        let (poll, me) = (poll_event(false), Keys::generate());
        let mut votes = vec![
            vote(&me, &poll, 20, &[no, yes]),
            vote(&me, &poll, 10, &[yes]),
            vote(&me, &poll, 1_770_000_001, &[yes]),
            vote(&me, &poll_event(true), 30, &[yes]),
        ];
        // Whatever order they arrive in.
        for _ in 0..votes.len() {
            votes.rotate_left(1);
            let mine = picked(&poll, &votes, &me.public_key());
            assert_eq!(mine, Some(vec![no.to_string()]));
            assert_eq!(tally(&poll, &votes), [(no.to_string(), 1)]);
        }
        assert_eq!(picked(&poll, &votes, &Keys::generate().public_key()), None);
        // An option the poll doesn't have is no vote.
        let stray = [vote(&me, &poll, 5, &["other"])];
        assert_eq!(picked(&poll, &stray, &me.public_key()), None);

        let multi = poll_event(true);
        let both = [vote(&me, &multi, 5, &[yes, yes, no])];
        let mine = picked(&multi, &both, &me.public_key());
        assert_eq!(mine, Some(vec![yes.to_string(), no.to_string()]));
        assert_eq!(tally(&multi, &both).len(), 2);
    }
}
