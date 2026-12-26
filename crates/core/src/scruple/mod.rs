//! Scruple eCash: a wallet inside Satori, and zaps paid from it (D188).
//!
//! Ported from satori-android 1.11.0: `nostr/NipScruple.kt` ([`proto`]),
//! `repo/ScrupleRecords.kt` ([`records`]), `repo/ScrupleRepository.kt`
//! ([`wallet`]) and the queue in `viewmodel/ScrupleZaps.kt` ([`queue`]).
//! Sending, delivering and claiming zaps is `manager/scruple.rs`.
//!
//! Amounts are in grains; 1 XSL is 100,000,000 grains. They are never added
//! to sats. A mint holds the money, so Satori only uses mints the user
//! joined, and never joins one because an event names it.
//!
//! Behind the `scruple` feature, because the wallet brings a prover and
//! post-quantum signatures that a build without the wallet can leave out.

pub mod proto;
pub mod queue;
pub mod records;
pub mod wallet;

#[cfg(test)]
pub(crate) mod test_mint;
#[cfg(test)]
mod wallet_tests;

pub use proto::{Config, KIND_CONFIG, KIND_ZAP, Mint, Target};
pub use records::{Direction, Record, RecordKind, RecordStatus};
pub use wallet::{MintState, State, Wallets};

pub const GRAINS_PER_XSL: u64 = 100_000_000;

/// 100 XSL, the most the SDK lets a wallet hold at one mint.
pub const MOST_HELD: u64 = 10_000_000_000;

/// The mint new wallets use.
pub const DEFAULT_MINT: &str = "https://scruple.grownostr.org";

/// Why something with the Scruple wallet didn't work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    Tor,
    Unreachable,
    Balance,
    /// Enough money, but in too many pieces for one payment.
    Pieces,
    Full,
    NoCommonMint,
    UnknownMint,
    BadToken,
    /// A token with more than one note in it.
    SeveralNotes,
    NotYours,
    Spent,
    TooSmall,
    TooLarge,
    BadAddress,
    BadWords,
    NoWallet,
    /// Another copy of Satori has this wallet open.
    InUse,
    Storage,
    /// The connection was lost partway, and the wallet will sort it out.
    Unfinished,
    /// Paid, but no relay took the zap yet.
    Undelivered,
    /// Paid, but the zap isn't signed yet.
    NotSigned,
    /// Another zap to the same place isn't done yet.
    InFlight,
    /// Too few relays answered to know how someone takes zaps.
    NoAnswer,
    Other,
}

impl Problem {
    /// What to tell the user.
    pub fn message(self) -> &'static str {
        match self {
            Self::Tor => "Scruple can't connect through Tor, so it's paused while Tor is on.",
            Self::Unreachable => "Couldn't reach the mint. Check your connection and try again.",
            Self::Balance => "There isn't enough in your Scruple wallet.",
            Self::Pieces => {
                "Your balance is in many small pieces, so this is too much for one payment. Try a smaller amount."
            }
            Self::Full => {
                "This would put more than 100 XSL in your wallet, which is the most it can hold. Send some out first."
            }
            Self::NoCommonMint => "They use a Scruple mint that isn't in your wallet.",
            Self::UnknownMint => {
                "This comes from a mint that isn't in your wallet. You can add it in the wallet's settings if you trust it."
            }
            Self::BadToken => "There's no Scruple eCash in that text.",
            Self::SeveralNotes => {
                "Satori can't take this eCash, because it's made of several notes. Ask for it as one."
            }
            Self::NotYours => "This eCash is locked to someone else's wallet.",
            Self::Spent => "This eCash was already used.",
            Self::TooSmall => "That amount is too small.",
            Self::TooLarge => "That's more than the mint allows at once.",
            Self::BadAddress => "Check the address. It doesn't look right.",
            Self::BadWords => "Those words don't make a wallet. Check their spelling and order.",
            Self::NoWallet => "Set up a Scruple wallet first.",
            Self::InUse => "Another copy of Satori has this wallet open. Close it, then try again.",
            Self::Storage => "Couldn't open or save the wallet on this computer.",
            Self::Unfinished => {
                "The connection was lost partway. Satori finishes or undoes the payment by itself, so don't send it again."
            }
            Self::Undelivered => {
                "The money is set aside, but no relay took the zap yet. Try again from your wallet."
            }
            Self::NotSigned => {
                "The money is set aside, but the zap wasn't signed. Try again from your wallet."
            }
            Self::InFlight => "Your last zap here is still being sent.",
            Self::NoAnswer => {
                "Couldn't check how to zap them, because too few relays answered. Try again."
            }
            Self::Other => "Something went wrong with your Scruple wallet. Try again.",
        }
    }

    /// Money already left the wallet. It isn't lost, but the zap or payment
    /// must not be started again.
    pub fn is_paid(self) -> bool {
        matches!(self, Self::Unfinished | Self::Undelivered | Self::NotSigned)
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Problem {}

pub type Result<T> = std::result::Result<T, Problem>;

/// `12345678` as `12,345,678`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Grains as XSL, without zeros at the end: `150000` is `0.0015`.
pub fn xsl(grains: u64) -> String {
    let whole = grouped(grains / GRAINS_PER_XSL);
    let rest = format!("{:08}", grains % GRAINS_PER_XSL);
    match rest.trim_end_matches('0') {
        "" => whole,
        rest => format!("{whole}.{rest}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_read_as_people_write_them() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(12_345_678), "12,345,678");
        assert_eq!(xsl(0), "0");
        assert_eq!(xsl(1), "0.00000001");
        assert_eq!(xsl(150_000), "0.0015");
        assert_eq!(xsl(GRAINS_PER_XSL), "1");
        assert_eq!(xsl(1_234 * GRAINS_PER_XSL + 50_000_000), "1,234.5");
    }
}
