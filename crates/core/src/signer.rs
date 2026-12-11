//! Signing — port of `src/data/signer.ts` semantics, minus everything the
//! browser forced. Two modes on desktop (DESIGN.md D2), and a third for the web:
//!
//! - `Bunker`: NIP-46 remote signing via the nostr-connect client. The app
//!   never sees the user's key; only its own ephemeral client keypair does.
//! - `Local`: opt-in nsec, sealed in the secret store.
//! - `Browser`: NIP-07 through the user's browser, for satori-web only
//!   (D155, #132; behind the `browser` feature, so desktop never has it).

use std::str::FromStr;
use std::sync::Arc;

use nostr::prelude::*;
use nostr_connect::prelude::*;

use crate::error::{LoginError, Result};

#[derive(Clone)]
pub enum Signer {
    Bunker(Arc<NostrConnect>),
    Local(Keys),
    #[cfg(feature = "browser")]
    Browser(Arc<crate::browser_signer::BrowserSigner>),
}

/// The verdict of a bunker sign round-trip (D103): a transport-class
/// failure (the request ate the timeout, or fired before the transport
/// revived — twice, so the SDK's auto-reconnect got its chance) means
/// the signer is UNREACHABLE; any other error means the signer ANSWERED
/// and refused (a denied request, a bad event) — it is reachable.
/// Local keys can only ever be "answered": there is no transport.
pub enum SignFailure {
    Answered(LoginError),
    Transport(LoginError),
}

impl SignFailure {
    pub fn into_error(self) -> LoginError {
        match self {
            Self::Answered(e) | Self::Transport(e) => e,
        }
    }
}

impl Signer {
    pub async fn public_key(&self) -> Result<PublicKey> {
        match self {
            Self::Bunker(c) => c
                .get_public_key_async()
                .await
                .map_err(|e| LoginError::Connect(e.to_string())),
            Self::Local(k) => Ok(k.public_key()),
            #[cfg(feature = "browser")]
            Self::Browser(b) => Ok(b.public_key()),
        }
    }

    pub async fn sign_event(&self, unsigned: UnsignedEvent) -> Result<Event> {
        self.sign_event_classified(unsigned)
            .await
            .map_err(SignFailure::into_error)
    }

    /// The classified sign: the one the shell's signer bar rides
    /// (Active::sign_report). The D85 retry lives here — the grace
    /// gives the SDK's auto-reconnect (10-60s backoff cycle) a chance
    /// before a transport verdict is final.
    pub async fn sign_event_classified(
        &self,
        unsigned: UnsignedEvent,
    ) -> std::result::Result<Event, SignFailure> {
        match self {
            Self::Bunker(c) => match c.sign_event_async(unsigned.clone()).await {
                Ok(ev) => Ok(ev),
                Err(e) => {
                    // A sign round-trip spanning a suspend is LOST: the
                    // signer's reply is an ephemeral NIP-46 event that is
                    // never replayed, so the request eats the full timeout
                    // before erroring (D85). And a request fired before the
                    // transport finished reviving fails fast (the relay is
                    // not ready yet).
                    if !Self::transport_err(&e) {
                        return Err(SignFailure::Answered(LoginError::Connect(e.to_string())));
                    }
                    eprintln!("[core] bunker: sign timed out (transport reviving?); one retry");
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    c.sign_event_async(unsigned)
                        .await
                        .map_err(|e| match Self::transport_err(&e) {
                            true => SignFailure::Transport(LoginError::Connect(e.to_string())),
                            false => SignFailure::Answered(LoginError::Connect(e.to_string())),
                        })
                }
            },
            Self::Local(k) => k
                .sign_event(unsigned)
                .map_err(|e| SignFailure::Answered(LoginError::Connect(e.to_string()))),
            #[cfg(feature = "browser")]
            Self::Browser(b) => b.sign_event(unsigned).await,
        }
    }

    /// Transport-class errors: the timeout kind, or the fail-fast
    /// "not ready" of a request racing the transport's revival.
    fn transport_err(e: &nostr_connect::error::Error) -> bool {
        e.kind() == nostr_connect::error::ErrorKind::Timeout
            || e.to_string().to_lowercase().contains("not ready")
    }

    /// NIP-44 encrypt to self (private lists — NIP-51).
    pub async fn nip44_encrypt_self(&self, me: &PublicKey, plaintext: &str) -> Result<String> {
        self.nip44_encrypt_to(me, plaintext).await
    }

    /// NIP-44 decrypt from self.
    pub async fn nip44_decrypt_self(&self, me: &PublicKey, payload: &str) -> Result<String> {
        self.nip44_decrypt_from(me, payload).await
    }

    /// NIP-44 encrypt for `peer` (a NIP-17 seal's content).
    pub async fn nip44_encrypt_to(&self, peer: &PublicKey, plaintext: &str) -> Result<String> {
        match self {
            Self::Bunker(c) => c
                .nip44_encrypt_async(peer, plaintext)
                .await
                .map_err(|e| LoginError::Connect(e.to_string())),
            Self::Local(k) => nostr::nips::nip44::encrypt(
                k.secret_key(),
                peer,
                plaintext,
                nostr::nips::nip44::Version::V2,
            )
            .map_err(|e| LoginError::Connect(e.to_string())),
            #[cfg(feature = "browser")]
            Self::Browser(b) => b
                .nip44_encrypt(peer, plaintext)
                .await
                .map_err(SignFailure::into_error),
        }
    }

    /// NIP-44 decrypt a payload `peer` encrypted for us.
    pub async fn nip44_decrypt_from(&self, peer: &PublicKey, payload: &str) -> Result<String> {
        match self {
            Self::Bunker(c) => c
                .nip44_decrypt_async(peer, payload)
                .await
                .map_err(|e| LoginError::Connect(e.to_string())),
            Self::Local(k) => nostr::nips::nip44::decrypt(k.secret_key(), peer, payload)
                .map_err(|e| LoginError::Connect(e.to_string())),
            #[cfg(feature = "browser")]
            Self::Browser(b) => b
                .nip44_decrypt(peer, payload)
                .await
                .map_err(SignFailure::into_error),
        }
    }

    /// NIP-04 decrypt (old direct messages, read only: Satori never sends
    /// NIP-04).
    pub async fn nip04_decrypt_from(&self, peer: &PublicKey, payload: &str) -> Result<String> {
        match self {
            Self::Bunker(c) => c
                .nip04_decrypt_async(peer, payload)
                .await
                .map_err(|e| LoginError::Connect(e.to_string())),
            Self::Local(k) => nostr::nips::nip04::decrypt(k.secret_key(), peer, payload)
                .map_err(|e| LoginError::Connect(e.to_string())),
            #[cfg(feature = "browser")]
            Self::Browser(b) => b
                .nip04_decrypt(peer, payload)
                .await
                .map_err(SignFailure::into_error),
        }
    }

    /// Decrypt many NIP-44 payloads, each from its own peer. A browser gets
    /// them in batches, one round trip each, instead of one per payload; a
    /// bunker and local keys go one by one. A payload that won't decrypt
    /// is `None`; an unreachable signer fails the whole call.
    pub async fn nip44_decrypt_many(
        &self,
        items: &[(PublicKey, String)],
    ) -> Result<Vec<Option<String>>> {
        self.decrypt_many(items, Scheme::Nip44).await
    }

    /// [`Signer::nip44_decrypt_many`] for NIP-04 payloads.
    pub async fn nip04_decrypt_many(
        &self,
        items: &[(PublicKey, String)],
    ) -> Result<Vec<Option<String>>> {
        self.decrypt_many(items, Scheme::Nip04).await
    }

    async fn decrypt_many(
        &self,
        items: &[(PublicKey, String)],
        scheme: Scheme,
    ) -> Result<Vec<Option<String>>> {
        #[cfg(feature = "browser")]
        if let Self::Browser(b) = self {
            let mut out = Vec::with_capacity(items.len());
            for chunk in items.chunks(DECRYPT_BATCH) {
                let got = match scheme {
                    Scheme::Nip44 => b.nip44_decrypt_batch(chunk).await,
                    Scheme::Nip04 => b.nip04_decrypt_batch(chunk).await,
                }
                .map_err(SignFailure::into_error)?;
                out.extend(got);
            }
            return Ok(out);
        }
        let mut out = Vec::with_capacity(items.len());
        for (peer, payload) in items {
            let got = match scheme {
                Scheme::Nip44 => self.nip44_decrypt_from(peer, payload).await,
                Scheme::Nip04 => self.nip04_decrypt_from(peer, payload).await,
            };
            match got {
                Ok(text) => out.push(Some(text)),
                // A bunker that stopped answering fails the call, so the
                // caller tries again later instead of skipping messages.
                Err(e) if matches!(self, Self::Bunker(_)) && is_unreachable(&e) => return Err(e),
                Err(_) => out.push(None),
            }
        }
        Ok(out)
    }
}

#[derive(Clone, Copy)]
enum Scheme {
    Nip44,
    Nip04,
}

/// How many payloads go to the browser in one round trip (hext.js takes up
/// to 1,024 by default; smaller batches keep each step's answer short).
#[cfg(feature = "browser")]
const DECRYPT_BATCH: usize = 200;

/// A bunker error that means nobody answered, as opposed to a refusal.
fn is_unreachable(e: &LoginError) -> bool {
    let text = e.to_string().to_lowercase();
    text.contains("timeout") || text.contains("timed out") || text.contains("not ready")
}

/// Parse an nsec (NIP-19 bech32) or hex secret key.
pub fn parse_local_secret(secret: &str) -> Result<Keys> {
    Keys::parse(secret.trim()).map_err(|_| LoginError::InvalidNsec)
}

/// Rebuild client keys from the persisted transport secret (hex).
pub fn client_keys_from_secret(secret: &str) -> Result<Keys> {
    let sk = SecretKey::from_str(secret.trim())
        .map_err(|_| LoginError::Resume("bad client secret".into()))?;
    Ok(Keys::new(sk))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Any 32-byte value; this is a throwaway test key, never used for identity.
    const TEST_HEX: &str = "e1d4a5b33a9d2f0c8b7e6f5a4d3c2b1a0918273645f4e3d2c1b0a99887766554";

    #[test]
    fn parses_hex_secret() {
        let keys = parse_local_secret(TEST_HEX).expect("hex should parse");
        assert_eq!(keys.public_key().to_string().len(), 64);
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(
            parse_local_secret("not a key"),
            Err(LoginError::InvalidNsec)
        ));
    }
}
