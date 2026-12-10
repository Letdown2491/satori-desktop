//! NIP-A3 payment targets (kind 10133, the `payto` tag) — D93.
//!
//! TODO(port): amethyst commons `PaymentTargetTypes.kt` + dark-wisp
//! `NipA3.kt` — 0.11.0 (D93). A kind-10133 replaceable event whose
//! `["payto", <type>, <authority>]` tags declare the author's payment
//! addresses for rails the lightning zap doesn't cover (venmo, iban,
//! monero, ...). Clients assemble hand-off URIs from each tag.
//!
//! The rules both reference implementations agree on (their consensus is
//! the spec's intent):
//!
//! - **Chips carry no amount.** A venmo or iban target cannot send 1000
//!   sats and there is no FX anywhere in the app; the URI never emits
//!   `amount=`, the amount is named in the external app.
//! - **The gate is capability, not symmetry.** A target renders when the
//!   client can act on it; the author's and reader's protocol support
//!   are unrelated.
//! - **Type strings are user input** — lowercase, `^[a-z0-9-]+$`, and
//!   the space is open-ended. Only known aliases collapse; everything
//!   else passes through and falls back to `payto://` (RFC 8905).
//!
//! Parsing and URI assembly only here; the chip layer lives in app-gpui.

use nostr::prelude::*;

/// The NIP-A3 event kind (replaceable, one per author).
pub const KIND: u16 = 10133;
/// The tag name: `["payto", <type>, <authority>]`.
const TAG_NAME: &str = "payto";

/// One declared payment target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentTarget {
    /// The normalized rail type (`venmo`, `bitcoin`, `iban`, ...).
    pub target_type: String,
    /// The address or handle on that rail, verbatim.
    pub authority: String,
}

/// Rail aliases that mean the SAME rail, so matching a sender's `btc`
/// against a recipient's `bitcoin` succeeds while `monero` and `bitcoin`
/// stay apart. `cashapp` predates the spec settling on `cashme`.
const ALIASES: &[(&str, &str)] = &[
    ("btc", "bitcoin"),
    ("onchain", "bitcoin"),
    ("ln", "lightning"),
    ("lnurl", "lightning"),
    ("eth", "ethereum"),
    ("xmr", "monero"),
    ("zec", "zcash"),
    ("bch", "bitcoincash"),
    ("ltc", "litecoin"),
    ("doge", "dogecoin"),
    ("sol", "solana"),
    ("trx", "tron"),
    ("xno", "nano"),
    ("cashapp", "cashme"),
    ("xsl", "scruple"),
];

/// How the UI names a recognized type: display name and ticker. The
/// table matches satori-android's `NipA3.RECOGNIZED` (#138, #139), so a
/// target reads the same in both apps. Lightning has no ticker: L-BTC is
/// Liquid's ticker, and a Lightning payment is plain BTC.
const RECOGNIZED: &[(&str, &str, Option<&str>)] = &[
    ("lightning", "Lightning", None),
    ("bitcoin", "Bitcoin", Some("BTC")),
    ("bip352", "Silent Payments", None),
    ("bip353", "DNS Address", None),
    ("monero", "Monero", Some("XMR")),
    ("ethereum", "Ethereum", Some("ETH")),
    ("solana", "Solana", Some("SOL")),
    ("litecoin", "Litecoin", Some("LTC")),
    ("zcash", "Zcash", Some("ZEC")),
    ("bitcoincash", "Bitcoin Cash", Some("BCH")),
    ("dash", "Dash", Some("DASH")),
    ("nano", "Nano", Some("XNO")),
    ("scruple", "Scruple", Some("XSL")),
    ("cashme", "Cash App", None),
    ("paypal", "PayPal", None),
    ("revolut", "Revolut", None),
    ("venmo", "Venmo", None),
];

/// The type's display name: the recognized name, or the type with its
/// first letter capitalized ("swish" → "Swish").
pub fn display_name(target_type: &str) -> String {
    if let Some((_, name, _)) = RECOGNIZED.iter().find(|(t, _, _)| *t == target_type) {
        return (*name).to_string();
    }
    let mut chars = target_type.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The type's ticker ("BTC", "XSL"), when it has one.
pub fn ticker(target_type: &str) -> Option<&'static str> {
    RECOGNIZED
        .iter()
        .find(|(t, _, _)| *t == target_type)
        .and_then(|(_, _, ticker)| *ticker)
}

/// Which network an address belongs to. Test and dev networks can't
/// receive real coins, so the UI labels them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    Main,
    Test,
    Dev,
}

/// The target's network. Bitcoin and silent payment testnet addresses
/// and Scruple's `txsl`/`dxsl` addresses are the test ones; everything
/// else counts as mainnet (no other rail is checked).
pub fn network(target: &PaymentTarget) -> Network {
    match target.target_type.as_str() {
        "bitcoin" | "bip352" if is_bitcoin_testnet(&target.authority) => Network::Test,
        "scruple" => scruple_network(&target.authority).unwrap_or(Network::Main),
        _ => Network::Main,
    }
}

/// Bitcoin test network addresses, which can't receive real BTC: bech32
/// `tb1`/`bcrt1`, silent payments `tsp1`, and base58 addresses starting
/// with m, n or 2 (satori-android's `isBitcoinTestnetAddress`).
pub fn is_bitcoin_testnet(authority: &str) -> bool {
    const BASE58: &str = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let a = authority.trim();
    let lower = a.to_lowercase();
    if ["tb1", "bcrt1", "tsp1"]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return true;
    }
    (26..=35).contains(&a.len())
        && a.starts_with(['m', 'n', '2'])
        && a.chars().all(|c| BASE58.contains(c))
}

/// The network of a Scruple address, or None when it isn't one. Bech32m
/// addresses carry an HRP (`xsl`, `txsl`, `dxsl`), a version (1 or 2), a
/// 32-byte hash and a checksum, following `src/crypto.rs` in
/// scruple-money/scruple, so a typo is caught here. The legacy
/// `xsl1:<hex>` and `xsl2:<hex>` forms name no network and are only used
/// on mainnet.
pub fn scruple_network(address: &str) -> Option<Network> {
    use bech32::{Bech32m, primitives::decode::CheckedHrpstring};
    let a = address.trim();
    if let Some(hex) = a.strip_prefix("xsl1:").or_else(|| a.strip_prefix("xsl2:")) {
        let ok = hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit());
        return ok.then_some(Network::Main);
    }
    // Checks the checksum and refuses mixed case.
    let checked = CheckedHrpstring::new::<Bech32m>(a).ok()?;
    let network = match checked.hrp().to_lowercase().as_str() {
        "xsl" => Network::Main,
        "txsl" => Network::Test,
        "dxsl" => Network::Dev,
        _ => return None,
    };
    // A version word, then 52 words of hash (the checksum is gone).
    let words: Vec<u8> = checked.fe32_iter().map(|f| f.to_u8()).collect();
    if words.len() != 53 || !matches!(words[0], 1 | 2) {
        return None;
    }
    // 52 words carry 260 bits for a 256-bit hash: the last 4 are padding.
    (words[52] & 0x0f == 0).then_some(network)
}

/// Lowercase, trim, and collapse known aliases onto one family name.
/// The result is the NIP-A3 spelling where the spec lists one, so it is
/// also what a new `payto` tag should carry.
pub fn canonical(raw_type: &str) -> String {
    let t = raw_type.trim().to_lowercase();
    for (from, to) in ALIASES {
        if *from == t {
            return (*to).to_string();
        }
    }
    t
}

/// A Lightning target whose address is the profile's own `lud16`: the
/// zap pointer already shows it, so it isn't shown twice. A Lightning
/// target with a different address still shows (satori-android's rule).
pub fn duplicates_zap_address(target: &PaymentTarget, lud16: Option<&str>) -> bool {
    target.target_type == "lightning"
        && lud16.is_some_and(|z| {
            let z = z.trim();
            !z.is_empty() && target.authority.trim().eq_ignore_ascii_case(z)
        })
}

/// Valid `payto` type: lowercase letters, digits, dashes.
fn type_is_valid(t: &str) -> bool {
    !t.is_empty()
        && t.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Valid authority: non-blank, no whitespace, no control characters
/// (the tags are user input and travel in URIs later).
fn authority_is_valid(a: &str) -> bool {
    !a.is_empty() && !a.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Parse the `payto` tags off a kind-10133 event. Junk tags drop out
/// (the tags are attacker-writable); elements past index 2 are reserved
/// for future RFC-8905 features and ignored; duplicates collapse.
/// Non-reusable lightning (bolt11 invoices, lnurl callbacks) is refused:
/// invoices expire and a target list is an address, not a payment.
pub fn parse(ev: &Event) -> Vec<PaymentTarget> {
    if u16::from(ev.kind) != KIND {
        return Vec::new();
    }
    let mut out: Vec<PaymentTarget> = Vec::new();
    // Dedupe is a set alongside the vec (linear, not the O(tags²)
    // contains-scan — attacker-writable tags), and the list is capped:
    // an event padded with thousands of valid tags renders thousands of
    // chips (D94's memory lens); a payment row with 12 rails is already
    // unusable.
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for t in ev.tags.iter() {
        let tag = t.as_slice();
        if tag.first().map(String::as_str) != Some(TAG_NAME) || tag.len() < 3 {
            continue;
        }
        let target_type = canonical(&tag[1]);
        let authority = tag[2].trim();
        if !type_is_valid(&target_type) || !authority_is_valid(authority) {
            continue;
        }
        if !is_reusable_target(&target_type, authority) {
            continue;
        }
        // A Scruple address that fails its checksum is a typo, and paying
        // it loses the coins: it doesn't render at all.
        if target_type == "scruple" && scruple_network(authority).is_none() {
            continue;
        }
        let candidate = PaymentTarget {
            target_type,
            authority: authority.to_string(),
        };
        if seen.insert((candidate.target_type.clone(), candidate.authority.clone())) {
            out.push(candidate);
            if out.len() >= MAX_TARGETS {
                break;
            }
        }
    }
    out
}

/// The most targets one event may offer (the render-side cap too — a
/// longer list is unreadable, and the tags are attacker-writable).
pub const MAX_TARGETS: usize = 12;

/// A `lightning`-family target must be a reusable address: a bolt11
/// invoice or lnurl payload expires, and a target list is an address,
/// not a payment (BOLT11/LNURL don't belong in a replaceable list; a
/// BIP-21 payload makes the mistake easy). Every other rail passes.
fn is_reusable_target(target_type: &str, authority: &str) -> bool {
    if target_type != "lightning" {
        return true;
    }
    let a = authority.to_lowercase();
    !(a.starts_with("lnbc")
        || a.starts_with("lntb")
        || a.starts_with("lnbcrt")
        || a.starts_with("lnurl"))
}

/// The hand-off URI for a target. Recognized crypto rails use their
/// native scheme (almost no desktop wallet handles `payto://`); the big
/// web services get their page; everything else falls back to RFC 8905
/// `payto://<type>/<authority>` (the URI scheme exists precisely so the
/// open-ended tail stays resolvable). No `amount=` is ever emitted.
/// Matches satori-android's `nativeUri`.
pub fn uri_for(target: &PaymentTarget) -> String {
    match target.target_type.as_str() {
        "lightning" => format!("lightning:{}", target.authority),
        "bitcoin" => format!("bitcoin:{}", target.authority),
        "bitcoincash" => format!("bitcoincash:{}", target.authority),
        "dash" => format!("dash:{}", target.authority),
        "ethereum" => format!("ethereum:{}", target.authority),
        "litecoin" => format!("litecoin:{}", target.authority),
        "monero" => format!("monero:{}", target.authority),
        "nano" => format!("nano:{}", target.authority),
        "solana" => format!("solana:{}", target.authority),
        "zcash" => format!("zcash:{}", target.authority),
        // Web pages: any browser resolves them, so they are never gated.
        "cashme" => format!("https://cash.app/{}", target.authority),
        "venmo" => format!("https://venmo.com/{}", target.authority),
        "paypal" => format!("https://paypal.me/{}", target.authority),
        "revolut" => format!("https://revolut.me/{}", target.authority),
        // BIP-352 silent payments ride a BIP-321 bitcoin: query field.
        "bip352" => format!("bitcoin:?sp={}", target.authority),
        // Scruple has no wallet that handles `scruple:` yet, so it takes
        // the payto:// fallback, as on Android; the card's QR code and
        // Copy carry the bare address.
        _ => format!("payto://{}/{}", target.target_type, target.authority),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payto_event(tags: &[&str]) -> Event {
        let keys = Keys::parse("e1d4a5b33a9d2f0c8b7e6f5a4d3c2b1a0918273645f4e3d2c1b0a99887766554")
            .unwrap();
        let tags: Vec<Tag> = tags
            .iter()
            .map(|t| {
                let parts: Vec<&str> = t.split('|').collect();
                Tag::custom(
                    parts[0].to_string(),
                    parts[1..].iter().map(|s| s.to_string()),
                )
            })
            .collect();
        let unsigned = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::now(),
            Kind::Custom(KIND),
            tags,
            String::new(),
        );
        keys.sign_event(unsigned).unwrap()
    }

    #[test]
    fn parses_tags_and_canonicalizes() {
        let ev = payto_event(&[
            "payto|venmo|alice-smith",
            "payto|monero|48jewB..",
            "payto|BTC|bc1qxyz",
            "payto|CashApp|$alice",
        ]);
        let targets = parse(&ev);
        assert_eq!(
            targets.len(),
            4,
            "aliases collapse per tag, not across tags"
        );
        assert_eq!(targets[0].target_type, "venmo");
        assert_eq!(targets[2].target_type, "bitcoin", "btc canonicalizes");
        assert_eq!(targets[2].authority, "bc1qxyz");
        assert_eq!(targets[3].target_type, "cashme", "cashapp canonicalizes");
    }

    #[test]
    fn junk_tags_drop_out() {
        let ev = payto_event(&[
            "payto|only-two-parts",
            "payto|bad type|handle",
            "payto|venmo|has space",
            "payto|venmo|",
            "payto|LIGHTNING|lnbc1invoice", // an invoice is not an address
            "note|whatever",
        ]);
        assert!(parse(&ev).is_empty());
    }

    #[test]
    fn other_kinds_parse_empty() {
        let keys = Keys::generate();
        let unsigned = UnsignedEvent::new(
            keys.public_key(),
            Timestamp::now(),
            Kind::TextNote,
            Vec::new(),
            String::new(),
        );
        let ev = keys.sign_event(unsigned).unwrap();
        assert!(parse(&ev).is_empty());
    }

    #[test]
    fn duplicates_collapse() {
        let ev = payto_event(&["payto|venmo|alice", "payto|venmo|alice"]);
        assert_eq!(parse(&ev).len(), 1);
    }

    fn target(t: &str, a: &str) -> PaymentTarget {
        PaymentTarget {
            target_type: canonical(t),
            authority: a.to_string(),
        }
    }

    #[test]
    fn lightning_hides_only_when_it_is_the_zap_address() {
        let ln = target("lightning", "alice@example.com");
        assert!(duplicates_zap_address(&ln, Some("Alice@Example.com ")));
        assert!(!duplicates_zap_address(&ln, Some("bob@example.com")));
        assert!(!duplicates_zap_address(&ln, None));
        assert!(!duplicates_zap_address(&ln, Some("")));
        let btc = target("bitcoin", "alice@example.com");
        assert!(!duplicates_zap_address(&btc, Some("alice@example.com")));
    }

    #[test]
    fn names_and_tickers_match_android() {
        assert_eq!(display_name("scruple"), "Scruple");
        assert_eq!(ticker("scruple"), Some("XSL"));
        assert_eq!(canonical("XSL"), "scruple");
        assert_eq!(display_name("cashme"), "Cash App");
        assert_eq!(display_name("swish"), "Swish");
        assert_eq!(ticker("bitcoin"), Some("BTC"));
        assert_eq!(ticker("lightning"), None, "L-BTC is Liquid's ticker");
        assert_eq!(ticker("swish"), None);
    }

    // Scruple vectors from Scruple's own Bech32m encoder (the same ones
    // satori-android's NipA3ScrupleTest uses).
    const HASH_HEX: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const XSL_V1: &str = "xsl1pqqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0saglnse";
    const XSL_V2: &str = "xsl1zqqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0s44xu7j";
    const TXSL: &str = "txsl1pqqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0sk8md0v";
    const DXSL: &str = "dxsl1pqqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0sn2wlhz";

    #[test]
    fn scruple_bech32m_reports_its_network() {
        assert_eq!(scruple_network(XSL_V1), Some(Network::Main));
        assert_eq!(scruple_network(XSL_V2), Some(Network::Main));
        assert_eq!(scruple_network(&XSL_V1.to_uppercase()), Some(Network::Main));
        assert_eq!(scruple_network(TXSL), Some(Network::Test));
        assert_eq!(scruple_network(DXSL), Some(Network::Dev));
    }

    #[test]
    fn scruple_legacy_hex_is_mainnet() {
        assert_eq!(
            scruple_network(&format!("xsl1:{HASH_HEX}")),
            Some(Network::Main)
        );
        assert_eq!(
            scruple_network(&format!("xsl2:{HASH_HEX}")),
            Some(Network::Main)
        );
    }

    #[test]
    fn scruple_typos_and_other_shapes_are_refused() {
        let mut typo = XSL_V1.to_string();
        typo.replace_range(10..11, "x");
        assert_eq!(scruple_network(&typo), None, "bad checksum");
        assert_eq!(scruple_network(&XSL_V1[..XSL_V1.len() - 1]), None);
        let mixed = format!("{}{}", &XSL_V1[..20], XSL_V1[20..].to_uppercase());
        assert_eq!(scruple_network(&mixed), None, "mixed case");
        assert_eq!(scruple_network(&format!("xsl3:{HASH_HEX}")), None);
        assert_eq!(scruple_network(&format!("xsl1:{}", &HASH_HEX[..62])), None);
        assert_eq!(
            scruple_network("bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq"),
            None
        );
        assert_eq!(scruple_network(""), None);
    }

    #[test]
    fn scruple_targets_parse_and_typos_drop_out() {
        let ev = payto_event(&[
            &format!("payto|scruple|{XSL_V1}"),
            &format!("payto|XSL|xsl2:{HASH_HEX}"),
            &format!("payto|scruple|{TXSL}"),
            "payto|scruple|xsl1notanaddress",
        ]);
        let targets = parse(&ev);
        assert_eq!(targets.len(), 3);
        assert!(targets.iter().all(|t| t.target_type == "scruple"));
        assert_eq!(network(&targets[0]), Network::Main);
        assert_eq!(network(&targets[1]), Network::Main);
        assert_eq!(network(&targets[2]), Network::Test);
        assert_eq!(uri_for(&targets[0]), format!("payto://scruple/{XSL_V1}"));
    }

    #[test]
    fn bitcoin_testnet_addresses_are_detected() {
        for a in [
            "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx",
            "TB1QW508D6QEJXTDG4Y5R3ZARVARY0C5XW7KXPJZSX",
            "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080",
            "tsp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv",
            "mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn",
            "2MzQwSSnBHWHqSAqtTVQ6v47XtaisrJa1Vc",
        ] {
            assert!(is_bitcoin_testnet(a), "{a}");
        }
        for a in [
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4",
            "1BvBMSEYstWetqTFn5Au4m4GFg7xJaNVN2",
            "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy",
            "₿alice@example.com",
        ] {
            assert!(!is_bitcoin_testnet(a), "{a}");
        }
        assert_eq!(
            network(&target("btc", "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx")),
            Network::Test
        );
        assert_eq!(
            network(&target("monero", "tb1-looks-like-testnet")),
            Network::Main,
            "only bitcoin-family rails are checked"
        );
    }

    #[test]
    fn uris_use_native_schemes_and_payto_fallback() {
        let mk = |t: &str, a: &str| PaymentTarget {
            target_type: canonical(t),
            authority: a.to_string(),
        };
        assert_eq!(uri_for(&mk("monero", "48jewB..")), "monero:48jewB..");
        assert_eq!(uri_for(&mk("btc", "bc1qxyz")), "bitcoin:bc1qxyz");
        assert_eq!(
            uri_for(&mk("venmo", "alice-smith")),
            "https://venmo.com/alice-smith"
        );
        assert_eq!(uri_for(&mk("paypal", "alice")), "https://paypal.me/alice");
        assert_eq!(uri_for(&mk("bip352", "sp1xyz")), "bitcoin:?sp=sp1xyz");
        assert_eq!(
            uri_for(&mk("ln", "alice@example.com")),
            "lightning:alice@example.com"
        );
        // The open-ended tail rides RFC 8905.
        assert_eq!(uri_for(&mk("iban", "DE4211")), "payto://iban/DE4211");
        assert_eq!(
            uri_for(&mk("swish", "0701234567")),
            "payto://swish/0701234567"
        );
    }
}
