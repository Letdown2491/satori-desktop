//! Private keys in the wrong place (D17, D186). Satori never asks for one,
//! so text with one in it is a mistake, and must never leave the computer:
//! whoever reads it controls the account for good.
//!
//! Only the fact is ever passed on. The text itself is never logged or put
//! in an error.

/// What a search says instead of sending a key to relays.
pub const REFUSED: &str =
    "That looks like a private key, so Satori didn't send it. Never share it with anyone.";

/// Whether there's a written-out private key (`nsec1…`, or the encrypted
/// `ncryptsec1…`) anywhere in `text`, in either case. Just naming the format
/// is fine, so the prefix needs a good part of a key after it.
pub fn has_private_key(text: &str) -> bool {
    // A whole key has 58; one that lost its end still gives most of it away.
    const ENOUGH: usize = 20;
    let text = text.to_ascii_lowercase();
    ["nsec1", "ncryptsec1"].iter().any(|prefix| {
        text.match_indices(prefix).any(|(at, _)| {
            text[at + prefix.len()..]
                .bytes()
                .take_while(|b| b"qpzry9x8gf2tvdw0s3jn54khce6mua7l".contains(b))
                .count()
                >= ENOUGH
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::*;

    #[test]
    fn a_private_key_is_found_wherever_it_is() {
        let key = Keys::generate().secret_key().to_bech32().unwrap();
        for text in [
            key.clone(),
            key.to_uppercase(),
            format!("  {key}\n"),
            format!("nostr:{key}"),
            format!("by:{key} hello"),
            format!("my key is ({key}), keep it"),
            key[..40].to_string(),
            format!("ncryptsec1{}", &key[5..]),
            format!("é nsec1 and {key}"),
        ] {
            assert!(has_private_key(&text));
        }
    }

    #[test]
    fn talking_about_keys_and_public_ones_are_fine() {
        let keys = Keys::generate();
        for text in [
            String::new(),
            "never share your nsec1… with anyone".into(),
            "nsec1 vs ncryptsec1, and nsec1example".into(),
            keys.public_key().to_bech32().unwrap(),
            keys.public_key().to_hex(),
        ] {
            assert!(!has_private_key(&text), "{text}");
        }
    }
}
