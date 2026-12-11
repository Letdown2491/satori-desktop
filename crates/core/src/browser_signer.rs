//! NIP-07 signing through the user's browser, for satori-web only (D155,
//! #132). Desktop never enables the `browser` feature, so D17 holds there.
//!
//! The core can't reach a browser extension itself. Each request (sign an
//! event, NIP-44 encrypt or decrypt) goes out on a channel the web app
//! reads; the web app asks the extension through hext.js and hands the
//! answer back with [`BrowserSigner::resolve`]. The waiting call resumes
//! then, or fails when the timeout passes.
//!
//! Failures split the way the bunker's do (D103): no browser to ask, or no
//! answer in time, means the signer is unreachable; a refusal or a bad
//! answer means it answered. Every signed event is checked before use: its
//! id must be the unsigned event's, its author must be ours, and its
//! signature must verify.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nostr::prelude::*;
use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};

use crate::error::LoginError;
use crate::signer::SignFailure;

/// How long a request waits for the browser. NIP-07 extensions may ask
/// the user first, so this allows time to read and click.
pub const BROWSER_TIMEOUT: Duration = Duration::from_secs(90);

/// What the web app is asked to get from the extension.
#[derive(Debug, Clone)]
pub enum BrowserOp {
    /// `window.nostr.signEvent`; answer with the signed event's JSON.
    SignEvent(UnsignedEvent),
    /// `window.nostr.nip44.encrypt`; answer with the payload.
    Nip44Encrypt { peer: PublicKey, plaintext: String },
    /// `window.nostr.nip44.decrypt`; answer with the plaintext.
    Nip44Decrypt { peer: PublicKey, payload: String },
    /// `window.nostr.nip04.decrypt` (old direct messages, read only);
    /// answer with the plaintext.
    Nip04Decrypt { peer: PublicKey, payload: String },
    /// Many `nip44.decrypt` calls in one round trip (hext.js's
    /// `nip44_decrypt_batch`); answer with its `results` array as JSON:
    /// `[{"ok": true, "value": "…"}, {"ok": false}, …]`, one per item.
    Nip44DecryptBatch(Vec<(PublicKey, String)>),
    /// [`BrowserOp::Nip44DecryptBatch`] for `nip04.decrypt`.
    Nip04DecryptBatch(Vec<(PublicKey, String)>),
}

/// One request for the web app to carry to the browser. `id` goes back
/// with the answer to [`BrowserSigner::resolve`].
#[derive(Debug, Clone)]
pub struct BrowserRequest {
    pub id: u64,
    pub op: BrowserOp,
}

/// The browser's answer as the web app received it: the result string, or
/// the extension's error (a refusal, a missing permission).
pub type BrowserAnswer = std::result::Result<String, String>;

pub struct BrowserSigner {
    pubkey: PublicKey,
    timeout: Duration,
    next_id: AtomicU64,
    requests: mpsc::UnboundedSender<BrowserRequest>,
    pending: Mutex<HashMap<u64, oneshot::Sender<BrowserAnswer>>>,
}

impl BrowserSigner {
    /// A signer for the key the extension reported (`getPublicKey`), and
    /// the receiver the web app reads requests from.
    pub fn new(pubkey: PublicKey) -> (Self, mpsc::UnboundedReceiver<BrowserRequest>) {
        Self::with_timeout(pubkey, BROWSER_TIMEOUT)
    }

    pub fn with_timeout(
        pubkey: PublicKey,
        timeout: Duration,
    ) -> (Self, mpsc::UnboundedReceiver<BrowserRequest>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let signer = Self {
            pubkey,
            timeout,
            next_id: AtomicU64::new(1),
            requests: tx,
            pending: Mutex::new(HashMap::new()),
        };
        (signer, rx)
    }

    pub fn public_key(&self) -> PublicKey {
        self.pubkey
    }

    /// Hand the browser's answer to the request waiting for it. Returns
    /// false when nothing is waiting: an unknown id, a repeat answer, or a
    /// request that already timed out.
    pub fn resolve(&self, id: u64, answer: BrowserAnswer) -> bool {
        match self.pending.lock().remove(&id) {
            Some(waiter) => waiter.send(answer).is_ok(),
            None => false,
        }
    }

    async fn ask(&self, op: BrowserOp) -> std::result::Result<String, SignFailure> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id, tx);
        if self.requests.send(BrowserRequest { id, op }).is_err() {
            self.pending.lock().remove(&id);
            return Err(transport("no browser is connected"));
        }
        let answer = tokio::time::timeout(self.timeout, rx).await;
        self.pending.lock().remove(&id);
        match answer {
            Ok(Ok(Ok(text))) => Ok(text),
            Ok(Ok(Err(refused))) => Err(answered(refused)),
            Ok(Err(_)) => Err(transport("the browser went away")),
            Err(_) => Err(transport("the browser didn't answer in time")),
        }
    }

    pub async fn sign_event(
        &self,
        unsigned: UnsignedEvent,
    ) -> std::result::Result<Event, SignFailure> {
        if unsigned.pubkey != self.pubkey {
            return Err(answered("the event isn't by this account"));
        }
        let mut expected = unsigned.clone();
        expected.ensure_id();
        let json = self.ask(BrowserOp::SignEvent(unsigned)).await?;
        let event =
            Event::from_json(&json).map_err(|e| answered(format!("not a signed event: {e}")))?;
        check_signed(&event, expected.id, self.pubkey)?;
        Ok(event)
    }

    pub async fn nip44_encrypt(
        &self,
        peer: &PublicKey,
        plaintext: &str,
    ) -> std::result::Result<String, SignFailure> {
        self.ask(BrowserOp::Nip44Encrypt {
            peer: *peer,
            plaintext: plaintext.to_owned(),
        })
        .await
    }

    pub async fn nip44_decrypt(
        &self,
        peer: &PublicKey,
        payload: &str,
    ) -> std::result::Result<String, SignFailure> {
        self.ask(BrowserOp::Nip44Decrypt {
            peer: *peer,
            payload: payload.to_owned(),
        })
        .await
    }

    pub async fn nip04_decrypt(
        &self,
        peer: &PublicKey,
        payload: &str,
    ) -> std::result::Result<String, SignFailure> {
        self.ask(BrowserOp::Nip04Decrypt {
            peer: *peer,
            payload: payload.to_owned(),
        })
        .await
    }

    /// Decrypt many NIP-44 payloads in one round trip.
    pub async fn nip44_decrypt_batch(
        &self,
        items: &[(PublicKey, String)],
    ) -> std::result::Result<Vec<Option<String>>, SignFailure> {
        let json = self
            .ask(BrowserOp::Nip44DecryptBatch(items.to_vec()))
            .await?;
        batch_results(&json, items.len())
    }

    /// Decrypt many NIP-04 payloads in one round trip.
    pub async fn nip04_decrypt_batch(
        &self,
        items: &[(PublicKey, String)],
    ) -> std::result::Result<Vec<Option<String>>, SignFailure> {
        let json = self
            .ask(BrowserOp::Nip04DecryptBatch(items.to_vec()))
            .await?;
        batch_results(&json, items.len())
    }
}

/// A batch answer: one entry per item asked, `None` where that item
/// failed. Anything else is a bad answer.
fn batch_results(
    json: &str,
    asked: usize,
) -> std::result::Result<Vec<Option<String>>, SignFailure> {
    #[derive(serde::Deserialize)]
    struct Item {
        ok: bool,
        #[serde(default)]
        value: Option<String>,
    }
    let items: Vec<Item> =
        serde_json::from_str(json).map_err(|e| answered(format!("not a batch answer: {e}")))?;
    if items.len() != asked {
        return Err(answered(format!(
            "the batch answer has {} results for {asked} items",
            items.len()
        )));
    }
    Ok(items
        .into_iter()
        .map(|i| if i.ok { i.value } else { None })
        .collect())
}

/// The signed event must be exactly the one asked for, by us, and valid.
fn check_signed(
    event: &Event,
    expected: Option<EventId>,
    me: PublicKey,
) -> std::result::Result<(), SignFailure> {
    if Some(event.id) != expected {
        return Err(answered("the browser signed a different event"));
    }
    if event.pubkey != me {
        return Err(answered("the browser signed with a different key"));
    }
    event
        .verify()
        .map_err(|_| answered("the browser's signature doesn't verify"))
}

fn answered(msg: impl Into<String>) -> SignFailure {
    SignFailure::Answered(LoginError::Browser(msg.into()))
}

fn transport(msg: &str) -> SignFailure {
    SignFailure::Transport(LoginError::Browser(msg.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(author: PublicKey) -> UnsignedEvent {
        UnsignedEvent::new(
            author,
            Timestamp::now(),
            Kind::TextNote,
            Vec::<Tag>::new(),
            "hello",
        )
    }

    /// Plays the browser: answers every request with `answer`.
    fn browser(
        mut rx: mpsc::UnboundedReceiver<BrowserRequest>,
        signer: std::sync::Arc<BrowserSigner>,
        answer: impl Fn(&BrowserOp) -> BrowserAnswer + Send + 'static,
    ) {
        tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                signer.resolve(req.id, answer(&req.op));
            }
        });
    }

    fn setup(
        keys: &Keys,
        timeout: Duration,
    ) -> (
        std::sync::Arc<BrowserSigner>,
        mpsc::UnboundedReceiver<BrowserRequest>,
    ) {
        let (s, rx) = BrowserSigner::with_timeout(keys.public_key(), timeout);
        (std::sync::Arc::new(s), rx)
    }

    #[tokio::test]
    async fn signs_through_the_browser() {
        let keys = Keys::generate();
        let (signer, rx) = setup(&keys, BROWSER_TIMEOUT);
        let k = keys.clone();
        browser(rx, signer.clone(), move |op| match op {
            BrowserOp::SignEvent(u) => Ok(k.sign_event(u.clone()).unwrap().as_json()),
            _ => Err("unexpected".into()),
        });
        let ev = signer
            .sign_event(note(keys.public_key()))
            .await
            .ok()
            .unwrap();
        assert_eq!(ev.pubkey, keys.public_key());
        assert_eq!(ev.content, "hello");
    }

    #[tokio::test]
    async fn rejects_a_different_event() {
        let keys = Keys::generate();
        let (signer, rx) = setup(&keys, BROWSER_TIMEOUT);
        let k = keys.clone();
        browser(rx, signer.clone(), move |_| {
            Ok(EventBuilder::new(Kind::TextNote, "swapped")
                .finalize(&k)
                .unwrap()
                .as_json())
        });
        let got = signer.sign_event(note(keys.public_key())).await;
        assert!(matches!(got, Err(SignFailure::Answered(_))));
    }

    #[tokio::test]
    async fn rejects_another_key() {
        let keys = Keys::generate();
        let other = Keys::generate();
        let (signer, rx) = setup(&keys, BROWSER_TIMEOUT);
        browser(rx, signer.clone(), move |op| match op {
            // Same content, signed by someone else: a different id too,
            // but the key check must hold on its own as well.
            BrowserOp::SignEvent(u) => {
                let mut forged = u.clone();
                forged.pubkey = other.public_key();
                forged.id = None;
                Ok(other.sign_event(forged).unwrap().as_json())
            }
            _ => Err("unexpected".into()),
        });
        let got = signer.sign_event(note(keys.public_key())).await;
        assert!(matches!(got, Err(SignFailure::Answered(_))));
    }

    #[test]
    fn a_bad_signature_fails_the_check() {
        let keys = Keys::generate();
        let good = keys.sign_event(note(keys.public_key())).unwrap();
        let mut json: serde_json::Value = serde_json::from_str(&good.as_json()).unwrap();
        let sig = json["sig"].as_str().unwrap().to_owned();
        let flipped = if sig.starts_with('0') { "1" } else { "0" };
        json["sig"] = serde_json::Value::String(format!("{flipped}{}", &sig[1..]));
        let bad = Event::from_json(json.to_string()).unwrap();
        assert!(check_signed(&bad, Some(good.id), keys.public_key()).is_err());
        assert!(check_signed(&good, Some(good.id), keys.public_key()).is_ok());
    }

    #[tokio::test]
    async fn a_refusal_is_an_answer() {
        let keys = Keys::generate();
        let (signer, rx) = setup(&keys, BROWSER_TIMEOUT);
        browser(rx, signer.clone(), |_| Err("user rejected".into()));
        let got = signer.sign_event(note(keys.public_key())).await;
        assert!(matches!(got, Err(SignFailure::Answered(_))));
    }

    #[tokio::test]
    async fn silence_is_unreachable_and_late_answers_are_dropped() {
        let keys = Keys::generate();
        let (signer, mut rx) = setup(&keys, Duration::from_millis(50));
        let got = signer.sign_event(note(keys.public_key())).await;
        assert!(matches!(got, Err(SignFailure::Transport(_))));
        let req = rx.recv().await.unwrap();
        assert!(!signer.resolve(req.id, Ok("late".into())));
    }

    #[tokio::test]
    async fn no_browser_is_unreachable() {
        let keys = Keys::generate();
        let (signer, rx) = setup(&keys, BROWSER_TIMEOUT);
        drop(rx);
        let got = signer.nip44_encrypt(&keys.public_key(), "x").await;
        assert!(matches!(got, Err(SignFailure::Transport(_))));
    }

    #[tokio::test]
    async fn encrypts_and_decrypts_through_the_browser() {
        let keys = Keys::generate();
        let (signer, rx) = setup(&keys, BROWSER_TIMEOUT);
        let k = keys.clone();
        browser(rx, signer.clone(), move |op| match op {
            BrowserOp::Nip44Encrypt { peer, plaintext } => {
                nip44::encrypt(k.secret_key(), peer, plaintext, nip44::Version::V2)
                    .map_err(|e| e.to_string())
            }
            BrowserOp::Nip44Decrypt { peer, payload } => {
                nip44::decrypt(k.secret_key(), peer, payload).map_err(|e| e.to_string())
            }
            _ => Err("unexpected".into()),
        });
        let me = keys.public_key();
        let sealed = signer
            .nip44_encrypt(&me, "private list")
            .await
            .ok()
            .unwrap();
        assert_eq!(
            signer.nip44_decrypt(&me, &sealed).await.ok().unwrap(),
            "private list"
        );
    }

    #[tokio::test]
    async fn refuses_to_sign_for_another_account() {
        let keys = Keys::generate();
        let (signer, _rx) = setup(&keys, BROWSER_TIMEOUT);
        let got = signer.sign_event(note(Keys::generate().public_key())).await;
        assert!(matches!(got, Err(SignFailure::Answered(_))));
    }

    /// A browser that really decrypts, with `keys`, one result per item.
    fn decrypting_browser(keys: Keys) -> impl Fn(&BrowserOp) -> BrowserAnswer + Send + 'static {
        move |op| {
            let (items, v04) = match op {
                BrowserOp::Nip44DecryptBatch(items) => (items, false),
                BrowserOp::Nip04DecryptBatch(items) => (items, true),
                _ => return Err("unexpected".into()),
            };
            let results: Vec<serde_json::Value> = items
                .iter()
                .map(|(peer, payload)| {
                    let got = if v04 {
                        nostr::nips::nip04::decrypt(keys.secret_key(), peer, payload).ok()
                    } else {
                        nostr::nips::nip44::decrypt(keys.secret_key(), peer, payload).ok()
                    };
                    match got {
                        Some(v) => serde_json::json!({ "ok": true, "value": v }),
                        None => serde_json::json!({ "ok": false }),
                    }
                })
                .collect();
            Ok(serde_json::Value::Array(results).to_string())
        }
    }

    #[tokio::test]
    async fn decrypts_a_batch_in_one_round_trip() {
        let me = Keys::generate();
        let alice = Keys::generate();
        let (signer, rx) = setup(&me, BROWSER_TIMEOUT);
        browser(
            rx,
            std::sync::Arc::clone(&signer),
            decrypting_browser(me.clone()),
        );
        let v2 = nostr::nips::nip44::Version::V2;
        let good =
            nostr::nips::nip44::encrypt(alice.secret_key(), &me.public_key(), "hi", v2).unwrap();
        let items = vec![
            (alice.public_key(), good),
            (alice.public_key(), "not a payload".to_string()),
        ];
        let got = signer.nip44_decrypt_batch(&items).await.ok().unwrap();
        assert_eq!(got, vec![Some("hi".to_string()), None]);

        let old = nostr::nips::nip04::encrypt(alice.secret_key(), &me.public_key(), "old").unwrap();
        let got = signer
            .nip04_decrypt_batch(&[(alice.public_key(), old)])
            .await
            .ok()
            .unwrap();
        assert_eq!(got, vec![Some("old".to_string())]);
    }

    #[tokio::test]
    async fn a_batch_answer_of_the_wrong_length_is_refused() {
        let keys = Keys::generate();
        let (signer, rx) = setup(&keys, BROWSER_TIMEOUT);
        browser(rx, std::sync::Arc::clone(&signer), |_| Ok("[]".into()));
        let items = vec![(Keys::generate().public_key(), "x".to_string())];
        assert!(matches!(
            signer.nip44_decrypt_batch(&items).await,
            Err(SignFailure::Answered(_))
        ));
    }
}
