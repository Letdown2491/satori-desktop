//! Attestations (kind 31871): one person's verdict on another event or on
//! a person (#148). Satori shows what the issuer claims and never checks
//! it. The only one it writes is the user's vouch for a person
//! ([`vouch_tags`]).
//!
//! The format follows Attestr's Attestation NIP (a draft, not merged) and
//! Amethyst's Quartz model (`experimental/attestations/AttestationEvent.kt`),
//! which Feather also follows. Real events come in more shapes than the
//! draft names; a sample from wss://relay.attestr.xyz (Dec 2026) showed:
//!
//! - Attestr / Quartz: `d`, one `e` (regular events) or `a` (addressable
//!   and replaceable ones), `s` = valid | invalid | revoked | verifying,
//!   optional `valid_from` / `valid_to` / `expiration`.
//! - WalletScrutiny: `validity` in place of `s`.
//! - Brainstorm's "Trust vouch": no `e` or `a`, a lone `p` (the person
//!   vouched for) and `s` = vouched.
//! - Nevermore's key migration (the BitFest 2026 "Your Key Got Owned"
//!   design): `e` = the new key's claim note with `p` for both keys and
//!   `t` = key-migration; or, for a key compromised with no successor,
//!   `a` = `0:<key>:`, `s` = invalid and `t` = key-compromised.
//!
//! The draft's revocation example carries only `d` and `s`, so a version
//! can name nothing: [`current_about`] keeps it when an older version of
//! the same attestation was about the person.
//!
//! So the parse is forgiving: the status reads `s`, then `validity`; the
//! target is a well-formed `a`, then a 64-hex `e`, then a lone `p`. An
//! unrecognized status is [`Status::Unknown`], shown, never dropped.

use std::collections::{HashMap, HashSet};

use nostr::prelude::*;

/// The attestation kind.
pub const KIND: u16 = 31871;

/// The latest time a validity date may carry (9999-12-31): anything past
/// it is garbage, not a date (Feather's bound).
const MAX_TIME: u64 = 253_402_300_799;

/// Attestr's relay: it keeps attestations and sweeps them from public
/// relays, and Attestr publishes there. Satori asks it only when the user
/// turns that on ([`set_use_attestr_relay`]), since it's a relay they
/// didn't choose and each profile panel tells it whose attestations they
/// look at.
pub const ATTESTR_RELAY: &str = "wss://relay.attestr.xyz";

static USE_ATTESTR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Also read attestations from, and publish vouches to, Attestr's relay.
/// Each app sets it from its own settings at start and on change.
pub fn set_use_attestr_relay(on: bool) {
    USE_ATTESTR.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn use_attestr_relay() -> bool {
    USE_ATTESTR.load(std::sync::atomic::Ordering::Relaxed)
}

/// The `t` tag that marks a compromised key (Nevermore's).
const COMPROMISED_TOPIC: &str = "key-compromised";

/// The issuer's stated status. A claim, never Satori's finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Valid,
    Invalid,
    Revoked,
    Verifying,
    Unknown,
}

impl Status {
    fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            // Brainstorm's person vouch says "vouched": the same claim.
            "valid" | "vouched" => Status::Valid,
            "invalid" => Status::Invalid,
            "revoked" => Status::Revoked,
            "verifying" => Status::Verifying,
            _ => Status::Unknown,
        }
    }

    /// The word the card shows after "Attestation: ".
    pub fn label(self) -> &'static str {
        match self {
            Status::Valid => "Valid",
            Status::Invalid => "Invalid",
            Status::Revoked => "Revoked",
            Status::Verifying => "Verifying",
            Status::Unknown => "Unknown",
        }
    }
}

/// What the attestation is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A regular event (`e`), with the relay hint and author when given.
    Event {
        id: EventId,
        relay: Option<String>,
        author: Option<PublicKey>,
    },
    /// An addressable or replaceable event (`a` = kind:author:d).
    Address {
        kind: u16,
        author: PublicKey,
        d: String,
        relay: Option<String>,
    },
    /// A person, when the event names no event at all (a lone `p`).
    Person(PublicKey),
}

impl Target {
    /// The person this is about, when it's about a person rather than a
    /// post: a lone `p`, or their profile (`a` = `0:<key>:`, the spec's
    /// way to name someone, which Satori's vouches and Nevermore use).
    pub fn person(&self) -> Option<PublicKey> {
        match self {
            Target::Person(pk) => Some(*pk),
            Target::Address {
                kind: 0, author, ..
            } => Some(*author),
            _ => None,
        }
    }

    /// The author of what was attested, when the tags say.
    pub fn author(&self) -> Option<PublicKey> {
        match self {
            Target::Event { author, .. } => *author,
            Target::Address { author, .. } => Some(*author),
            Target::Person(pk) => Some(*pk),
        }
    }

    /// The bech32 entity a quote embed resolves (nevent / naddr), with
    /// the hints riding along. A person (a lone `p` or their profile's
    /// coordinate) has none: the card names them instead.
    pub fn bech32(&self) -> Option<String> {
        if self.person().is_some() {
            return None;
        }
        let relays = |r: &Option<String>| -> Vec<RelayUrl> {
            r.as_deref()
                .and_then(|u| RelayUrl::parse(u).ok())
                .into_iter()
                .collect()
        };
        match self {
            Target::Event { id, relay, author } => Nip19::Event(Nip19Event {
                event_id: *id,
                author: *author,
                kind: None,
                relays: relays(relay),
            })
            .to_bech32()
            .ok(),
            Target::Address {
                kind,
                author,
                d,
                relay,
            } => Nip19::Coordinate(Nip19Coordinate {
                coordinate: Coordinate {
                    kind: Kind::from_u16(*kind),
                    public_key: *author,
                    identifier: d.clone(),
                },
                relays: relays(relay),
            })
            .to_bech32()
            .ok(),
            Target::Person(_) => None,
        }
    }
}

/// One parsed attestation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attestation {
    pub status: Status,
    /// `None` when the event names nothing usable, or only itself.
    pub target: Option<Target>,
    pub valid_from: Option<u64>,
    pub valid_to: Option<u64>,
    /// The issuer's explanation (the event content, trimmed).
    pub note: String,
    /// It says the key was compromised: `s` = invalid with
    /// `t` = key-compromised (Nevermore's marker).
    pub compromised: bool,
}

impl Attestation {
    /// The status in words, naming a compromised key as such.
    pub fn label(&self) -> &'static str {
        if self.compromised {
            "Key compromised"
        } else {
            self.status.label()
        }
    }
}

fn tag_value<'a>(ev: &'a Event, name: &str) -> Option<&'a str> {
    ev.tags.iter().find_map(|t| {
        let s = t.as_slice();
        (s.first().map(String::as_str) == Some(name))
            .then(|| s.get(1).map(String::as_str))
            .flatten()
    })
}

fn time_value(ev: &Event, name: &str) -> Option<u64> {
    tag_value(ev, name)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|t| *t <= MAX_TIME)
}

/// A relay hint, if it looks like one (ws or wss). Anything else is
/// dropped rather than handed to the fetch path.
fn hint(raw: Option<&String>) -> Option<String> {
    raw.filter(|u| u.starts_with("wss://") || u.starts_with("ws://"))
        .cloned()
}

fn address_target(raw: &str, relay: Option<String>) -> Option<Target> {
    let mut parts = raw.splitn(3, ':');
    let kind: u16 = parts.next()?.parse().ok()?;
    let author = PublicKey::from_hex(parts.next()?).ok()?;
    let d = parts.next()?.to_string();
    let k = Kind::from_u16(kind);
    // Addressable (30000s) or replaceable (10000s, kind 0 and 3): the only
    // kinds a coordinate can name.
    (k.is_addressable() || k.is_replaceable()).then_some(Target::Address {
        kind,
        author,
        d,
        relay,
    })
}

/// The event's own coordinate, for the self-reference check.
fn own_address(ev: &Event) -> String {
    format!(
        "{}:{}:{}",
        u16::from(ev.kind),
        ev.pubkey.to_hex(),
        ev.tags.identifier().unwrap_or_default()
    )
}

/// Parse a kind 31871 event. `None` for any other kind.
pub fn parse(ev: &Event) -> Option<Attestation> {
    if u16::from(ev.kind) != KIND {
        return None;
    }
    let status = tag_value(ev, "s")
        .or_else(|| tag_value(ev, "validity"))
        .map(Status::parse)
        .unwrap_or(Status::Unknown);
    let mut address = None;
    let mut event = None;
    let mut people: Vec<PublicKey> = Vec::new();
    for tag in ev.tags.iter() {
        let s = tag.as_slice();
        match (s.first().map(String::as_str), s.get(1)) {
            (Some("a"), Some(v)) if address.is_none() => {
                address = address_target(v, hint(s.get(2)));
            }
            (Some("e"), Some(v)) if event.is_none() && v.len() == 64 => {
                if let Ok(id) = EventId::from_hex(v) {
                    event = Some(Target::Event {
                        id,
                        relay: hint(s.get(2)),
                        author: s.get(3).and_then(|a| PublicKey::from_hex(a).ok()),
                    });
                }
            }
            (Some("p"), Some(v)) => {
                if let Ok(pk) = PublicKey::from_hex(v)
                    && !people.contains(&pk)
                {
                    people.push(pk);
                }
            }
            _ => {}
        }
    }
    // A lone p is a person attestation; several are ambiguous, so none.
    let person = (people.len() == 1).then(|| Target::Person(people[0]));
    let target = address.or(event).or(person).filter(|t| match t {
        Target::Event { id, .. } => *id != ev.id,
        Target::Address {
            kind, author, d, ..
        } => format!("{kind}:{}:{d}", author.to_hex()) != own_address(ev),
        Target::Person(_) => true,
    });
    Some(Attestation {
        status,
        target,
        valid_from: time_value(ev, "valid_from"),
        valid_to: time_value(ev, "valid_to"),
        note: ev.content.trim().to_string(),
        compromised: status == Status::Invalid
            && ev.tags.iter().any(|t| {
                let s = t.as_slice();
                s.first().map(String::as_str) == Some("t")
                    && s.get(1).map(String::as_str) == Some(COMPROMISED_TOPIC)
            }),
    })
}

/// The newest version of each attestation: one per (author, `d`), newest
/// `created_at`, lowest id on a tie (Feather's rule), so an update or a
/// revocation never shows beside the version it replaced. Order follows
/// the input.
pub fn newest(events: Vec<Event>) -> Vec<Event> {
    let mut best: HashMap<(PublicKey, String), (Timestamp, EventId)> = HashMap::new();
    for ev in &events {
        let key = (
            ev.pubkey,
            ev.tags.identifier().unwrap_or_default().to_string(),
        );
        let candidate = (ev.created_at, ev.id);
        best.entry(key)
            .and_modify(|cur| {
                if candidate.0 > cur.0 || (candidate.0 == cur.0 && candidate.1 < cur.1) {
                    *cur = candidate;
                }
            })
            .or_insert(candidate);
    }
    let keep: HashSet<EventId> = best.values().map(|(_, id)| *id).collect();
    let mut seen = HashSet::new();
    events
        .into_iter()
        .filter(|ev| keep.contains(&ev.id) && seen.insert(ev.id))
        .collect()
}

/// What the user says about a person (#148).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vouch {
    /// I vouch for them (`s` = valid).
    Vouch,
    /// I no longer vouch for them (`s` = revoked).
    Withdraw,
    /// Their key was compromised (`s` = invalid, `t` = key-compromised).
    Compromised,
}

/// The tags of the user's vouch for `subject` (#148), in the draft's shape:
/// `a` = their profile (`0:<key>:`, the spec's required target) and `p`
/// so clients can find it by person. `d` is their hex key, so each person
/// has one and every change replaces it. Withdrawing republishes rather
/// than deletes, and keeps the target, so the change reaches everyone who
/// saw the vouch (a NIP-09 deletion is a request relays may ignore).
/// `alt` (NIP-31) tells apps that don't know the kind what it is.
pub fn vouch_tags(subject: &PublicKey, vouch: Vouch) -> Vec<Tag> {
    let hex = subject.to_hex();
    let npub = subject.to_bech32().unwrap_or_else(|_| hex.clone());
    let (status, alt) = match vouch {
        Vouch::Vouch => ("valid", format!("Vouch for {npub}")),
        Vouch::Withdraw => ("revoked", format!("Withdrawn vouch for {npub}")),
        Vouch::Compromised => ("invalid", format!("Says the key {npub} was compromised")),
    };
    let mut tags = vec![
        vec!["d".to_string(), hex.clone()],
        vec!["a".to_string(), format!("0:{hex}:")],
        vec!["p".to_string(), hex],
        vec!["s".to_string(), status.to_string()],
    ];
    if vouch == Vouch::Compromised {
        tags.push(vec!["t".to_string(), COMPROMISED_TOPIC.to_string()]);
    }
    tags.push(vec!["alt".to_string(), alt]);
    tags.into_iter()
        .filter_map(|t| Tag::parse(t).ok())
        .collect()
}

/// The user's current word on `subject` among `events`: their newest
/// attestation about that person (any app's, as long as it names the
/// person). `None` = they've said nothing, or something else (a verifying
/// or an invalid claim that isn't a compromise).
pub fn vouch_state(events: &[Event], me: &PublicKey, subject: &PublicKey) -> Option<Vouch> {
    let (_, a) = events
        .iter()
        .filter(|ev| ev.pubkey == *me)
        .filter_map(|ev| parse(ev).map(|a| (ev, a)))
        .filter(|(_, a)| a.target.as_ref().and_then(Target::person) == Some(*subject))
        .max_by(|(x, _), (y, _)| x.created_at.cmp(&y.created_at).then(y.id.cmp(&x.id)))?;
    match a.status {
        Status::Valid => Some(Vouch::Vouch),
        Status::Revoked => Some(Vouch::Withdraw),
        Status::Invalid if a.compromised => Some(Vouch::Compromised),
        _ => None,
    }
}

/// The attestations about `who`, current versions only: the newest of
/// each (author, `d`), kept when any version of it was about them. A
/// bare revocation (the draft's example names nothing) still replaces
/// the claim it withdraws.
pub fn current_about(events: Vec<Event>, who: &PublicKey, notes: &HashSet<EventId>) -> Vec<Event> {
    let about: HashSet<(PublicKey, String)> = events
        .iter()
        .filter(|ev| is_about(ev, who, notes))
        .map(|ev| {
            (
                ev.pubkey,
                ev.tags.identifier().unwrap_or_default().to_string(),
            )
        })
        .collect();
    newest(events)
        .into_iter()
        .filter(|ev| {
            about.contains(&(
                ev.pubkey,
                ev.tags.identifier().unwrap_or_default().to_string(),
            ))
        })
        .collect()
}

/// What a set of attestations says, for a panel's title: how many
/// different people made them, and whether every one is valid. One
/// person attesting a post and the profile is one voucher, not two.
pub struct Summary {
    pub people: usize,
    pub attestations: usize,
    pub all_valid: bool,
    /// People whose every attestation here is withdrawn (revoked). They
    /// don't count as vouching, and the title names them apart.
    pub withdrew: usize,
    /// People who say the key was compromised, named apart too.
    pub compromised: usize,
}

impl Summary {
    /// A profile panel's title about `name`, from what the user's network
    /// says: "2 people in your network vouch for Alice" when every claim
    /// is valid, else a count of attestations.
    pub fn title(&self, name: &str) -> String {
        let mut title = match (self.attestations, self.people) {
            (0, _) if self.withdrew + self.compromised > 0 => {
                format!("No one in your network vouches for {name}")
            }
            (0, _) => format!("Attestations about {name}"),
            (_, 1) if self.all_valid => format!("1 person in your network vouches for {name}"),
            (_, n) if self.all_valid => format!("{n} people in your network vouch for {name}"),
            (1, _) => format!("1 attestation about {name} from your network"),
            (n, _) => format!("{n} attestations about {name} from your network"),
        };
        match self.compromised {
            0 => {}
            1 => title.push_str(" · 1 says their key was compromised"),
            n => title.push_str(&format!(" · {n} say their key was compromised")),
        }
        if self.withdrew > 0 {
            title.push_str(&format!(" · {} withdrew", self.withdrew));
        }
        title
    }
}

pub fn summary<'a>(events: impl IntoIterator<Item = &'a Event>) -> Summary {
    // Per person: counted claims (not withdrawn, not a compromise), any
    // withdrawal, any compromise.
    #[derive(Default)]
    struct Person {
        counted: usize,
        revoked: bool,
        compromised: bool,
    }
    let mut by: HashMap<PublicKey, Person> = HashMap::new();
    let (mut attestations, mut all_valid) = (0, true);
    for ev in events {
        let a = parse(ev);
        let status = a.as_ref().map(|a| a.status);
        let p = by.entry(ev.pubkey).or_default();
        if a.as_ref().is_some_and(|a| a.compromised) {
            p.compromised = true;
        } else if status == Some(Status::Revoked) {
            p.revoked = true;
        } else {
            p.counted += 1;
            attestations += 1;
            all_valid &= status == Some(Status::Valid);
        }
    }
    Summary {
        people: by.values().filter(|p| p.counted > 0).count(),
        attestations,
        all_valid,
        withdrew: by
            .values()
            .filter(|p| p.counted == 0 && p.revoked && !p.compromised)
            .count(),
        compromised: by.values().filter(|p| p.compromised).count(),
    }
}

/// Whether an attestation is about `who`: a person attestation of them,
/// a target they authored, one of their notes in `notes`, or a `p` tag
/// naming them (some issuers tag the attested event's author).
pub fn is_about(ev: &Event, who: &PublicKey, notes: &HashSet<EventId>) -> bool {
    let Some(a) = parse(ev) else {
        return false;
    };
    let by_target = match &a.target {
        Some(Target::Event { id, author, .. }) => {
            notes.contains(id) || author.as_ref() == Some(who)
        }
        Some(t) => t.author().as_ref() == Some(who),
        None => false,
    };
    by_target || ev.tags.public_keys().any(|pk| pk == *who)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(keys: &Keys, tags: Vec<Vec<&str>>, content: &str, at: u64) -> Event {
        let tags: Vec<Tag> = tags
            .into_iter()
            .map(|t| Tag::parse(t.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap())
            .collect();
        let unsigned = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::from_secs(at),
            Kind::Custom(KIND),
            tags,
            content,
        );
        keys.sign_event(unsigned).unwrap()
    }

    fn hex(n: u8) -> String {
        format!("{n:02x}").repeat(32)
    }

    #[test]
    fn vouch_tags_follow_the_draft_and_replace_each_other() {
        let me = Keys::generate();
        let alice = Keys::generate().public_key();
        let signed_tags = |tags: Vec<Tag>, content: &str, at: u64| {
            let strs: Vec<Vec<String>> = tags.into_iter().map(|t| t.to_vec()).collect();
            let refs = strs
                .iter()
                .map(|t| t.iter().map(String::as_str).collect())
                .collect();
            signed(&me, refs, content, at)
        };
        let vouch = signed_tags(vouch_tags(&alice, Vouch::Vouch), "", 10);
        let a = parse(&vouch).unwrap();
        assert_eq!(a.status, Status::Valid);
        // The draft's required target: her profile's coordinate.
        assert_eq!(
            a.target,
            Some(Target::Address {
                kind: 0,
                author: alice,
                d: String::new(),
                relay: None
            })
        );
        assert_eq!(a.target.as_ref().and_then(Target::person), Some(alice));
        assert!(vouch.tags.public_keys().any(|pk| pk == alice));
        assert_eq!(vouch.tags.identifier(), Some(alice.to_hex()));
        let gone = signed_tags(vouch_tags(&alice, Vouch::Withdraw), "", 20);
        assert_eq!(parse(&gone).unwrap().status, Status::Revoked);
        let owned = signed_tags(vouch_tags(&alice, Vouch::Compromised), "Key leaked", 30);
        assert!(parse(&owned).unwrap().compromised);
        let me_pk = me.public_key();
        assert_eq!(
            vouch_state(std::slice::from_ref(&vouch), &me_pk, &alice),
            Some(Vouch::Vouch)
        );
        assert_eq!(
            vouch_state(&[vouch.clone(), gone.clone()], &me_pk, &alice),
            Some(Vouch::Withdraw)
        );
        assert_eq!(
            vouch_state(&[vouch, gone.clone(), owned.clone()], &me_pk, &alice),
            Some(Vouch::Compromised)
        );
        assert_eq!(vouch_state(&[], &me_pk, &alice), None);
        let s = summary(&[gone]);
        assert_eq!((s.people, s.attestations, s.withdrew), (0, 0, 1));
        assert_eq!(
            s.title("Alice"),
            "No one in your network vouches for Alice · 1 withdrew"
        );
        let s = summary(&[owned]);
        assert_eq!(
            s.title("Alice"),
            "No one in your network vouches for Alice · 1 says their key was compromised"
        );
    }

    #[test]
    fn a_bare_revocation_replaces_the_claim_it_withdraws() {
        let bob = Keys::generate();
        let alice = Keys::generate().public_key();
        let hex = alice.to_hex();
        let vouch = signed(
            &bob,
            vec![vec!["d", "x"], vec!["p", &hex], vec!["s", "valid"]],
            "",
            10,
        );
        // The draft's revocation example: d and s only.
        let bare = signed(&bob, vec![vec!["d", "x"], vec!["s", "revoked"]], "", 20);
        let unrelated = signed(&bob, vec![vec!["d", "y"], vec!["s", "revoked"]], "", 20);
        let kept = current_about(
            vec![vouch, bare.clone(), unrelated],
            &alice,
            &HashSet::new(),
        );
        assert_eq!(kept.iter().map(|e| e.id).collect::<Vec<_>>(), vec![bare.id]);
    }

    #[test]
    fn summary_counts_people_not_attestations() {
        let bob = Keys::generate();
        let carol = Keys::generate();
        let id = "a".repeat(64);
        let evs = [
            signed(
                &bob,
                vec![vec!["d", "1"], vec!["e", &id], vec!["s", "valid"]],
                "",
                10,
            ),
            signed(
                &bob,
                vec![
                    vec!["d", "2"],
                    vec!["p", &carol.public_key().to_hex()],
                    vec!["s", "vouched"],
                ],
                "",
                11,
            ),
        ];
        let s = summary(&evs);
        assert_eq!((s.people, s.attestations, s.all_valid), (1, 2, true));
        let more = [signed(
            &carol,
            vec![vec!["d", "3"], vec!["e", &id], vec!["s", "invalid"]],
            "",
            12,
        )];
        let s = summary(evs.iter().chain(&more));
        assert_eq!((s.people, s.attestations, s.all_valid), (2, 3, false));
        assert_eq!(
            s.title("Alice"),
            "3 attestations about Alice from your network"
        );
        let one = summary(&evs);
        assert_eq!(
            one.title("Alice"),
            "1 person in your network vouches for Alice"
        );
        assert_eq!(summary(&[]).title("Alice"), "Attestations about Alice");
    }

    #[test]
    fn attestr_shape() {
        let k = Keys::generate();
        let ev = signed(
            &k,
            vec![
                vec!["d", "x"],
                vec!["e", &hex(1), "wss://relay.example"],
                vec!["s", "valid"],
                vec!["valid_from", "100"],
                vec!["valid_to", "200"],
            ],
            "  Confirmed on a call.  ",
            1,
        );
        let a = parse(&ev).unwrap();
        assert_eq!(a.status, Status::Valid);
        assert_eq!(a.valid_from, Some(100));
        assert_eq!(a.valid_to, Some(200));
        assert_eq!(a.note, "Confirmed on a call.");
        match a.target.unwrap() {
            Target::Event { id, relay, author } => {
                assert_eq!(id.to_hex(), hex(1));
                assert_eq!(relay.as_deref(), Some("wss://relay.example"));
                assert_eq!(author, None);
            }
            t => panic!("{t:?}"),
        }
    }

    #[test]
    fn walletscrutiny_validity_tag() {
        let k = Keys::generate();
        let ev = signed(
            &k,
            vec![
                vec!["d", "x"],
                vec!["e", &hex(2)],
                vec!["validity", "valid"],
            ],
            "",
            1,
        );
        assert_eq!(parse(&ev).unwrap().status, Status::Valid);
    }

    #[test]
    fn brainstorm_person_vouch() {
        let k = Keys::generate();
        let who = Keys::generate().public_key();
        let ev = signed(
            &k,
            vec![
                vec!["d", &who.to_hex()],
                vec!["p", &who.to_hex(), "wss://nos.lol/"],
                vec!["s", "vouched"],
            ],
            "",
            1,
        );
        let a = parse(&ev).unwrap();
        assert_eq!(a.status, Status::Valid);
        assert_eq!(a.target, Some(Target::Person(who)));
        assert!(is_about(&ev, &who, &HashSet::new()));
    }

    #[test]
    fn address_beats_event_and_unknown_status_stays() {
        let k = Keys::generate();
        let author = Keys::generate().public_key();
        let coord = format!("30023:{}:post", author.to_hex());
        let ev = signed(
            &k,
            vec![
                vec!["d", "x"],
                vec!["e", &hex(3)],
                vec!["a", &coord],
                vec!["s", "maybe"],
            ],
            "",
            1,
        );
        let a = parse(&ev).unwrap();
        assert_eq!(a.status, Status::Unknown);
        assert!(matches!(
            a.target,
            Some(Target::Address { kind: 30023, .. })
        ));
        assert!(a.target.unwrap().bech32().unwrap().starts_with("naddr1"));
    }

    #[test]
    fn missing_status_is_unknown_and_bad_dates_drop() {
        let k = Keys::generate();
        let ev = signed(
            &k,
            vec![
                vec!["d", ""],
                vec!["e", &hex(4)],
                vec!["valid_to", "999999999999999"],
                vec!["valid_from", "soon"],
            ],
            "",
            1,
        );
        let a = parse(&ev).unwrap();
        assert_eq!(a.status, Status::Unknown);
        assert_eq!(a.valid_to, None);
        assert_eq!(a.valid_from, None);
    }

    #[test]
    fn rejects_self_reference_and_bad_coordinates() {
        let k = Keys::generate();
        // An `a` naming this very attestation.
        let own = format!("{KIND}:{}:me", k.public_key().to_hex());
        let ev = signed(&k, vec![vec!["d", "me"], vec!["a", &own]], "", 1);
        assert_eq!(parse(&ev).unwrap().target, None);
        // A regular kind can't be a coordinate; a short e isn't an id.
        let bad = format!("1:{}:x", k.public_key().to_hex());
        let ev = signed(
            &k,
            vec![vec!["d", "y"], vec!["a", &bad], vec!["e", "abc"]],
            "",
            1,
        );
        assert_eq!(parse(&ev).unwrap().target, None);
    }

    #[test]
    fn several_people_are_not_a_person_target() {
        let k = Keys::generate();
        let (a, b) = (Keys::generate().public_key(), Keys::generate().public_key());
        let ev = signed(
            &k,
            vec![
                vec!["d", "x"],
                vec!["p", &a.to_hex()],
                vec!["p", &b.to_hex()],
            ],
            "",
            1,
        );
        assert_eq!(parse(&ev).unwrap().target, None);
    }

    #[test]
    fn other_kinds_do_not_parse() {
        let k = Keys::generate();
        let ev = k
            .sign_event(UnsignedEvent::new(
                k.public_key(),
                Timestamp::from_secs(1),
                Kind::TextNote,
                Vec::<Tag>::new(),
                "hi",
            ))
            .unwrap();
        assert!(parse(&ev).is_none());
    }

    #[test]
    fn newest_keeps_one_version_per_address() {
        let k = Keys::generate();
        let old = signed(&k, vec![vec!["d", "x"], vec!["s", "valid"]], "", 1);
        let new = signed(&k, vec![vec!["d", "x"], vec!["s", "revoked"]], "", 2);
        let other = signed(&k, vec![vec!["d", "y"], vec!["s", "valid"]], "", 1);
        let kept = newest(vec![old.clone(), new.clone(), other.clone(), new.clone()]);
        assert_eq!(kept.len(), 2);
        assert!(kept.contains(&new) && kept.contains(&other) && !kept.contains(&old));
    }

    #[test]
    fn is_about_by_note_author_and_p() {
        let k = Keys::generate();
        let who = Keys::generate().public_key();
        let note = EventId::from_hex(&hex(5)).unwrap();
        let by_note = signed(&k, vec![vec!["d", "x"], vec!["e", &hex(5)]], "", 1);
        let mut notes = HashSet::new();
        assert!(!is_about(&by_note, &who, &notes));
        notes.insert(note);
        assert!(is_about(&by_note, &who, &notes));
        let by_author = signed(
            &k,
            vec![vec!["d", "y"], vec!["e", &hex(6), "", &who.to_hex()]],
            "",
            1,
        );
        assert!(is_about(&by_author, &who, &HashSet::new()));
        let by_p = signed(
            &k,
            vec![vec!["d", "z"], vec!["e", &hex(7)], vec!["p", &who.to_hex()]],
            "",
            1,
        );
        assert!(is_about(&by_p, &who, &HashSet::new()));
    }
}
