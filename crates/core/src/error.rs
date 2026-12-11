//! Login/session errors.

use std::fmt;

#[derive(Debug)]
pub enum LoginError {
    InvalidBunkerUri(String),
    /// Paste-time relay screening refused a private-network relay in the
    /// pasted URI (issue #11): the full verdicts cross the boundary (the
    /// dialog derives the notice and the refused hosts from them; review
    /// Tier 2.5). Nothing was dialed.
    RelayScreened(Vec<crate::net_guard::RelayVerdict>),
    InvalidNsec,
    /// The remote signer failed or refused. Anything else (relays, the
    /// disk, limits) is `Other`: this one's text blames the bunker.
    Connect(String),
    Store(String),
    Resume(String),
    /// The stored credential is definitively gone (deleted store, orphaned
    /// keyring entry): resume can never succeed by retrying. Unlike `Resume`
    /// (relay down at launch, transient store trouble), the session should
    /// be forgotten and the user signs in again.
    CredentialGone(&'static str),
    /// The sign-in gate refused this account (`Core::set_sign_in_gate`).
    NotAllowed,
    /// The browser extension failed, refused or didn't answer
    /// (satori-web's NIP-07 signer, #132).
    #[cfg(feature = "browser")]
    Browser(String),
    Other(String),
}

impl fmt::Display for LoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBunkerUri(s) => write!(f, "not a valid bunker:// URI: {s}"),
            Self::RelayScreened(verdicts) => {
                write!(f, "{}", crate::net_guard::relay_screen_notice(verdicts))
            }
            Self::InvalidNsec => write!(f, "not a valid nsec or hex secret key"),
            Self::Connect(s) => write!(f, "bunker connect failed: {s}"),
            Self::Store(s) => write!(f, "secret store: {s}"),
            Self::Resume(s) => write!(f, "session resume failed: {s}"),
            Self::CredentialGone(what) => write!(f, "{what} is gone from the secret store"),
            Self::NotAllowed => write!(f, "this account may not sign in here"),
            #[cfg(feature = "browser")]
            Self::Browser(s) => write!(f, "browser signer: {s}"),
            Self::Other(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for LoginError {}

impl From<keyring::Error> for LoginError {
    fn from(e: keyring::Error) -> Self {
        Self::Store(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, LoginError>;
