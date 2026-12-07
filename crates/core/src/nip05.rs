//! Post header badges (D149): the verified tick (NIP-05) and the proof of
//! work chip (NIP-13), as Android shows them.
//!
//! A header asks `verified` while it draws, so the answer has to be there
//! at once: this module keeps each person's result for the session and
//! queues a check for anyone it hasn't seen. Checks run a few at a time on
//! core's runtime, and `landings` tells the UI to redraw when they finish.
//! Proof of work needs no network: it is read off the post's own id.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;

use nostr::prelude::*;
use parking_lot::Mutex;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

/// Checks running at once: a feed page brings dozens of new authors, and
/// their domains shouldn't all be asked in the same instant.
const RUNNING: usize = 4;
/// Results kept. Past this the oldest session's worth starts over, which
/// costs a re-check, never a wrong badge.
const KEPT: usize = 5000;
/// The least proof of work shown, as on Android: lower is common by
/// accident and says nothing.
pub const POW_SHOWN: u8 = 16;

#[derive(Default)]
struct State {
    /// (the address checked, its answer). `None` is "couldn't tell":
    /// unreachable, malformed or no entry. It stays quiet, as a mismatch
    /// does (D149).
    answers: HashMap<PublicKey, (String, Option<bool>)>,
    asked: HashSet<PublicKey>,
    queue: VecDeque<(PublicKey, String)>,
    running: usize,
    landed: Option<mpsc::UnboundedSender<()>>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static RT: OnceLock<Handle> = OnceLock::new();

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::default()))
}

/// Give the checks a runtime to run on (Core::new).
pub(crate) fn init(rt: Handle) {
    let _ = RT.set(rt);
}

/// A message each time a check finishes, for the UI to redraw on. One
/// listener: a second call replaces the first.
pub fn landings() -> mpsc::UnboundedReceiver<()> {
    let (tx, rx) = mpsc::unbounded_channel();
    state().lock().landed = Some(tx);
    rx
}

/// Is `pk`'s NIP-05 address `nip05` confirmed by its domain? False until
/// the check is done, and for a mismatch or a failed check. An address not
/// yet checked is queued.
pub fn verified(pk: &PublicKey, nip05: &str) -> bool {
    let nip05 = nip05.trim();
    if nip05.is_empty() {
        return false;
    }
    let mut st = state().lock();
    if let Some((addr, answer)) = st.answers.get(pk)
        && addr.eq_ignore_ascii_case(nip05)
    {
        return *answer == Some(true);
    }
    if st.asked.insert(*pk) {
        st.queue.push_back((*pk, nip05.to_string()));
    }
    start_checks(&mut st);
    false
}

/// Start queued checks up to the running limit.
fn start_checks(st: &mut State) {
    let Some(rt) = RT.get() else {
        return;
    };
    while st.running < RUNNING {
        let Some((pk, addr)) = st.queue.pop_front() else {
            return;
        };
        st.running += 1;
        rt.spawn(async move {
            let answer = crate::manager::verify_nip05_address(&addr, &pk.to_hex()).await;
            let mut st = state().lock();
            st.running -= 1;
            st.asked.remove(&pk);
            if st.answers.len() >= KEPT {
                st.answers.clear();
            }
            st.answers.insert(pk, (addr, answer));
            if let Some(tx) = &st.landed {
                let _ = tx.send(());
            }
            start_checks(&mut st);
        });
    }
}

/// The proof of work a post shows: its id's leading zero bits, when the
/// post committed to at least that much in its `nonce` tag and it reaches
/// [`POW_SHOWN`]. A lucky id with no commitment, or one under its own
/// target, shows nothing.
pub fn pow_shown(ev: &Event) -> Option<u8> {
    pow_of(&ev.id, &ev.tags)
}

fn pow_of(id: &EventId, tags: &Tags) -> Option<u8> {
    let committed: u8 = tags
        .iter()
        .find(|t| t.kind() == "nonce")
        .and_then(|t| t.as_slice().get(2))
        .and_then(|d| d.trim().parse().ok())?;
    let bits = leading_zero_bits(id.as_bytes());
    (bits >= committed && bits >= POW_SHOWN).then_some(bits)
}

/// The leading zero bits of `bytes`.
fn leading_zero_bits(bytes: &[u8]) -> u8 {
    let mut bits = 0u8;
    for b in bytes {
        if *b == 0 {
            bits = bits.saturating_add(8);
        } else {
            return bits.saturating_add(b.leading_zeros() as u8);
        }
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_bits_are_counted_across_bytes() {
        assert_eq!(leading_zero_bits(&[0xff]), 0);
        assert_eq!(leading_zero_bits(&[0x00, 0x00, 0x1f]), 19);
        assert_eq!(leading_zero_bits(&[0x00, 0x80]), 8);
    }

    #[test]
    fn pow_needs_a_commitment_and_the_floor() {
        // An id with 18 leading zero bits: 0x00, 0x00, then 0b0011_1111.
        let mut bytes = [0xffu8; 32];
        bytes[0] = 0;
        bytes[1] = 0;
        bytes[2] = 0x3f;
        let id = EventId::from_byte_array(bytes);
        let nonce = |target: &str| Tags::from_list(vec![Tag::custom("nonce", ["42", target])]);
        assert_eq!(pow_of(&id, &nonce("16")), Some(18));
        // Under its own target: the work wasn't done.
        assert_eq!(pow_of(&id, &nonce("20")), None);
        // No nonce tag: nothing, however lucky the id.
        assert_eq!(pow_of(&id, &Tags::new()), None);
        // Under the floor: not shown, as on Android.
        let mut low = [0xffu8; 32];
        low[0] = 0;
        assert_eq!(pow_of(&EventId::from_byte_array(low), &nonce("8")), None);
    }

    #[test]
    fn an_empty_address_is_never_verified() {
        let pk = Keys::generate().public_key();
        assert!(!verified(&pk, "  "));
    }
}
