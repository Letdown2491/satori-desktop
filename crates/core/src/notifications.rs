//! Notification helpers — port of `src/data/notifications.ts` semantics.
//!
//! The stream itself lives in manager.rs `notifications()` (replies +
//! mentions, kind 1/1111 #p; zaps 9735 #p, verified; poll votes 1018
//! #e poll ids; reactions 7 behind the reactionNotifs pref, dislikes
//! never). Bell dot = anything newer than the read high-water, muted
//! actors excluded. This module carries the zap-receipt parser: the
//! zapper identity AND the claimed amount both live in the embedded
//! kind:9734 request (the `description` tag), which ANYONE can forge in
//! a receipt tagged to you — so the request's signature and its p/e/a
//! tags are verified, and the amount comes from the bolt11 invoice
//! (what was actually paid). An unverifiable request yields an
//! ANONYMOUS zap — real sats from the invoice, no name, never a
//! spoofed identity.

use crate::nip::fields::tag_value;
use nostr::prelude::*;

/// Who zapped, how much (sats), and what they said. `sender: None` =
/// anonymous — the receipt didn't carry a verifiable 9734. `message` is
/// the 9734's content (the zap sheet's message field); empty = none.
#[derive(Debug, Clone, Default)]
pub struct ZapInfo {
    pub sender: Option<PublicKey>,
    pub sats: u64,
    pub message: String,
}

/// Who a notification is from. A zap receipt is signed by the recipient's
/// wallet server, so a zap is from the sender its receipt names; an
/// anonymous zap, or anything else, is from its author. Memoized, since
/// reading a receipt checks a signature.
pub fn actor(ev: &Event) -> PublicKey {
    if ev.kind != Kind::Custom(9735) {
        return ev.pubkey;
    }
    const CAP: usize = 4096;
    static MEMO: std::sync::OnceLock<
        parking_lot::Mutex<std::collections::HashMap<EventId, PublicKey>>,
    > = std::sync::OnceLock::new();
    let memo = MEMO.get_or_init(Default::default);
    if let Some(pk) = memo.lock().get(&ev.id) {
        return *pk;
    }
    let pk = parse_zap_receipt(ev).sender.unwrap_or(ev.pubkey);
    let mut m = memo.lock();
    if m.len() >= CAP {
        m.clear();
    }
    m.insert(ev.id, pk);
    pk
}

/// Millisats from a bolt11 invoice's human-readable part
/// (notifications.ts msatsFromBolt11): `lnbc<digits>[munp]1…`.
/// Also the receipt-side amount authority for the wallet's LNURL check (D20).
pub(crate) fn msats_from_bolt11(invoice: &str) -> u64 {
    let s = invoice.to_lowercase();
    let Some(rest) = s.strip_prefix("lnbc") else {
        return 0;
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return 0;
    }
    let after = &rest[digits.len()..];
    let amount: u64 = digits.parse().unwrap_or(0);
    if amount == 0 {
        return 0;
    }
    // Multiplier in msats (BOLT-11: m = 10^-3 BTC, u = 10^-6, n = 10^-9,
    // p = 10^-12; 1 BTC = 10^11 msat). Pico needs the divide, not a multiply.
    let (mult, tail) = match after.chars().next() {
        Some('m') => (100_000_000u64, &after[1..]),
        Some('u') => (100_000, &after[1..]),
        Some('n') => (100, &after[1..]),
        Some('p') => (0, &after[1..]),
        _ => (100_000_000_000, after), // bare = whole BTC
    };
    // The signature separator must follow (the regex's `1`).
    if !tail.starts_with('1') {
        return 0;
    }
    if mult == 0 {
        amount / 10
    } else {
        amount.checked_mul(mult).unwrap_or(0)
    }
}

/// Sender + sats from a kind:9735 receipt, the reference's verifyZap:
/// the embedded 9734 must verify and its p/e/a tags must match the
/// receipt's; the bolt11 (actually paid) amount is authoritative over
/// the request's self-declared one.
pub fn parse_zap_receipt(ev: &Event) -> ZapInfo {
    let paid = tag_value(ev, "bolt11")
        .map(|b| msats_from_bolt11(&b))
        .unwrap_or(0);
    let desc = tag_value(ev, "description");
    let mut info = ZapInfo::default();
    if let Some(desc) = desc
        && let Ok(req) = serde_json::from_str::<Event>(&desc)
    {
        let matches = |name: &str| match tag_value(ev, name) {
            Some(on) => tag_value(&req, name).as_deref() == Some(on.as_str()),
            None => true,
        };
        if u16::from(req.kind) == 9734
            && req.verify().is_ok()
            && matches("p")
            && matches("e")
            && matches("a")
        {
            info.sender = Some(req.pubkey);
            info.sats = tag_value(&req, "amount")
                .and_then(|a| a.parse::<u64>().ok())
                .unwrap_or(0);
            info.message = req.content.trim().to_string();
        }
    }
    if paid > 0 {
        info.sats = paid / 1000;
    } else {
        info.sats /= 1000;
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bolt11_amounts() {
        // 21 sats = lnbc210n (nano-BTC × 100 msat).
        assert_eq!(msats_from_bolt11("lnbc210n1xyz"), 21_000);
        // 1 mBTC = 100k sats = 10^8 msat; 1 µBTC = 100 sats = 10^5 msat.
        assert_eq!(msats_from_bolt11("lnbc1m1xyz"), 100_000_000);
        assert_eq!(msats_from_bolt11("lnbc1u1xyz"), 100_000);
        // 2100 pico-BTC = 210 msat.
        assert_eq!(msats_from_bolt11("lnbc2100p1xyz"), 210);
        assert_eq!(msats_from_bolt11("lnbc1234567890"), 0); // no separator
        assert_eq!(msats_from_bolt11("not-an-invoice"), 0);
    }

    #[test]
    fn forged_request_is_anonymous() {
        // A receipt whose embedded 9734 has a junk signature (not signed
        // by anyone real) parses to anonymous, 0 sats (no bolt11).
        let keys = Keys::generate();
        let unsigned = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::now(),
            Kind::Custom(9735),
            [
                Tag::custom("p", [keys.public_key().to_string()]),
                Tag::custom(
                    "description",
                    [
                        r#"{"kind":9734,"sig":"junk","pubkey":"0000000000000000000000000000000000000000000000000000000000000000","tags":[["amount","2100"]]}"#,
                    ],
                ),
            ],
            "",
        );
        let receipt = keys.sign_event(unsigned).unwrap();
        let info = parse_zap_receipt(&receipt);
        assert!(info.sender.is_none());
        assert_eq!(info.sats, 0);
    }

    #[test]
    fn message_rides_the_verified_request() {
        // The 9734's content IS the zap message (D92): a valid embedded
        // request's content surfaces; an unverifiable one's does not
        // (a forged receipt can't be made to say things).
        let signer = Keys::generate();
        let recipient = Keys::generate().public_key();
        let req = |content: &str| {
            let unsigned = UnsignedEvent::new(
                signer.public_key(),
                Timestamp::now(),
                Kind::Custom(9734),
                [
                    Tag::custom("p", [recipient.to_string()]),
                    Tag::custom("amount", ["21000"]),
                ],
                content,
            );
            signer.sign_event(unsigned).unwrap()
        };
        let receipt_for = |req: &Event| {
            let unsigned = UnsignedEvent::new(
                signer.public_key(),
                Timestamp::now(),
                Kind::Custom(9735),
                [
                    Tag::custom("p", [recipient.to_string()]),
                    Tag::custom("description", [serde_json::to_string(req).unwrap()]),
                    Tag::custom("bolt11", ["lnbc210n1xyz"]),
                ],
                "",
            );
            signer.sign_event(unsigned).unwrap()
        };
        let info = parse_zap_receipt(&receipt_for(&req("great post")));
        assert_eq!(info.message, "great post");
        assert_eq!(info.sats, 21);
        let info = parse_zap_receipt(&receipt_for(&req("  ")));
        assert_eq!(info.message, "", "blank message stays empty");
        // Forged: the message does not survive a failed verify.
        let mut forged = req("great post");
        forged.sig = Signature::from_hex(&"f".repeat(128)).unwrap();
        let info = parse_zap_receipt(&receipt_for(&forged));
        assert_eq!(info.message, "");
    }

    /// A zap is from the person who sent it, not the wallet server that
    /// signed the receipt ("Zapper zapped 21 sats").
    #[test]
    fn a_zap_is_from_its_sender() {
        let sender = Keys::generate();
        let wallet = Keys::generate();
        let recipient = Keys::generate().public_key();
        let request = sender
            .sign_event(UnsignedEvent::new(
                sender.public_key(),
                Timestamp::now(),
                Kind::Custom(9734),
                [
                    Tag::custom("p", [recipient.to_string()]),
                    Tag::custom("amount", ["21000"]),
                ],
                "",
            ))
            .unwrap();
        let receipt = |description: String| {
            wallet
                .sign_event(UnsignedEvent::new(
                    wallet.public_key(),
                    Timestamp::now(),
                    Kind::Custom(9735),
                    [
                        Tag::custom("p", [recipient.to_string()]),
                        Tag::custom("description", [description]),
                        Tag::custom("bolt11", ["lnbc210n1xyz"]),
                    ],
                    "",
                ))
                .unwrap()
        };
        let zap = receipt(serde_json::to_string(&request).unwrap());
        assert_eq!(actor(&zap), sender.public_key());
        // No readable request: the receipt's signer is all there is.
        let bare = receipt(String::new());
        assert_eq!(actor(&bare), wallet.public_key());
        // Anything else is from its author.
        assert_eq!(actor(&request), sender.public_key());
    }
}
