//! The Scruple wallet: one for each account, held as files in the data
//! folder and encrypted with a random password from the secret store.
//!
//! [`Wallets`] is the only code that touches the SDK. Every operation runs
//! one at a time on a runtime of its own and carries on if its caller goes
//! away, so a closed window or a switched account never stops a payment
//! halfway. The two workers also keep the prover and key derivation off the
//! core runtime, which has only two of its own.
//!
//! The rules money depends on:
//! - A record is on disk before any money moves, with the secret of the
//!   token it pays for. A token is saved there before the SDK is told it may
//!   forget it. So whatever stops Satori in between, [`Wallets::refresh`]
//!   finds the token and the record it belongs to.
//! - The wallet's folder is locked while it's open. Two copies would each
//!   save their own older state over the other's.
//! - The SDK connects by itself and can't use a proxy. While Tor is on,
//!   everything that needs the network fails with [`Problem::Tor`] instead
//!   of connecting around it.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt as _;
use parking_lot::Mutex;
use scruple_cash_core::{
    BEARER_LOCK_HASH, Hash32, LockDescriptor, MAX_SWAP_INPUTS, MeltSpeed, MeltState,
    MintQuoteState, Network, P2pkLock, PK_LEN, TokenV1, compute_commitment, compute_context_secret,
    compute_note_id, compute_nullifier, parse_address_for_network, parse_mnemonic_24,
};
use scruple_cash_wallet::{Wallet, WalletError, WalletNoteState, WalletStore};
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::proto::{self, Config, Mint, Target, Zap, hex, unhex, unhex32};
use super::records::{Book, OutgoingZap, Record, RecordKind, RecordStatus};
use super::{DEFAULT_MINT, MOST_HELD, Problem, Result};
use crate::outbox_queue::now_secs;
use crate::{config, secrets};

/// How many unused counters in a row end the search for money when
/// importing. The SDK's own 200 is too few: each zap that was claimed before
/// the import uses one up when it's tried again.
const RESTORE_GAP: u32 = 600;
/// How long opening waits for another copy to close.
const LOCK_WAIT: Duration = Duration::from_secs(5);
const ALREADY_SPENT: u32 = 4002;

/// Where wallets live and which network they use. Tests run a mint of their
/// own on a network without real money.
#[derive(Clone)]
pub struct Options {
    pub network: Network,
    pub default_mint: String,
    /// Accept plain http mints on this computer.
    pub local_mints: bool,
}

impl Default for Options {
    fn default() -> Self {
        // Debug builds only: a test mint, with money worth nothing.
        #[cfg(debug_assertions)]
        if let Ok(mint) = std::env::var("SATORI_SCRUPLE_TEST_MINT") {
            return Self {
                network: Network::Devnet,
                default_mint: mint,
                local_mints: true,
            };
        }
        Self {
            network: Network::Mainnet,
            default_mint: DEFAULT_MINT.to_string(),
            local_mints: false,
        }
    }
}

/// A mint the wallet has joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MintState {
    pub id: String,
    pub url: String,
    pub balance: u64,
    /// The most one payment can use, with its fee. Less than `balance` when
    /// the money is in many pieces.
    pub in_one_payment: u64,
    pub fee: u64,
    pub operators: usize,
    pub threshold: usize,
    pub min_deposit: u64,
    pub max_deposit: u64,
    pub min_withdrawal: u64,
    pub max_withdrawal: u64,
    /// The most the network can charge for a withdrawal. What isn't used
    /// comes back.
    pub withdrawal_fee: u64,
}

impl MintState {
    pub fn host(&self) -> &str {
        let rest = self.url.split_once("://").map_or(&*self.url, |(_, r)| r);
        rest.split('/').next().unwrap_or(rest)
    }
}

/// Whether people can zap this account's wallet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Receiving {
    #[default]
    Unknown,
    Off,
    On,
    /// Zaps go to a wallet another app set up.
    AnotherWallet,
}

/// The signed-in account's wallet, as the UI shows it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct State {
    /// Whose wallet this is, signed in or not.
    pub account: Option<String>,
    pub exists: bool,
    /// The wallet's public key, once it's open.
    pub key: Option<String>,
    pub balance: u64,
    /// In a withdrawal that isn't finished.
    pub leaving: u64,
    /// Set aside by a payment that was interrupted.
    pub unfinished: u64,
    pub mints: Vec<MintState>,
    pub words_saved: bool,
    pub records: Arc<Vec<Record>>,
    /// Why the wallet couldn't be opened.
    pub problem: Option<Problem>,
    pub receiving: Receiving,
    /// Zaps that couldn't be claimed yet, and why.
    pub waiting: usize,
    pub waiting_for: Option<Problem>,
}

impl State {
    pub fn is_open(&self) -> bool {
        self.key.is_some()
    }

    pub fn can_zap(&self) -> bool {
        self.is_open() && !self.mints.is_empty()
    }

    pub fn record(&self, id: &str) -> Option<&Record> {
        self.records.iter().find(|r| r.id == id)
    }

    /// Payments that would be lost with the wallet, words or not.
    pub fn open_payments(&self) -> usize {
        self.records.iter().filter(|r| r.is_pending()).count()
    }
}

struct Open {
    wallet: Wallet,
    book: Book,
    key: String,
    /// Held while the wallet is open. None where files can't be locked.
    _lock: Option<File>,
}

struct Account {
    pubkey: String,
    dir: PathBuf,
    secret: String,
    slot: tokio::sync::Mutex<Option<Open>>,
}

impl Account {
    fn new(pubkey: &str) -> Self {
        Self {
            pubkey: pubkey.to_string(),
            dir: config::data_dir().join("scruple").join(pubkey),
            secret: format!("scruple-{pubkey}"),
            slot: tokio::sync::Mutex::new(None),
        }
    }

    fn exists(&self) -> bool {
        WalletStore::new(&self.dir, None).exists()
    }

    /// Where a new wallet is built, so stopping halfway leaves no half
    /// wallet behind.
    fn building(&self) -> PathBuf {
        self.dir.with_extension("new")
    }
}

struct Shared {
    options: Options,
    /// Kept for the whole run: going back to an account must find the same
    /// lock, not a second one.
    accounts: Mutex<HashMap<String, Arc<Account>>>,
    current: Mutex<Option<Arc<Account>>>,
    state: watch::Sender<State>,
}

pub struct Wallets {
    /// None only while dropping.
    rt: Option<tokio::runtime::Runtime>,
    shared: Arc<Shared>,
}

impl Drop for Wallets {
    fn drop(&mut self) {
        // Dropping a runtime inside another one panics.
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

type Work<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// One operation on one account's wallet.
struct Job {
    shared: Arc<Shared>,
    account: Arc<Account>,
}

impl Default for Wallets {
    fn default() -> Self {
        Self::new(Options::default())
    }
}

impl Wallets {
    pub fn new(options: Options) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("scruple")
            // Checking STARK proofs and SQIsign keys recurses deeply in
            // builds without optimization.
            .thread_stack_size(16 * 1024 * 1024)
            .enable_all()
            .build()
            .expect("scruple runtime");
        Self {
            rt: Some(rt),
            shared: Arc::new(Shared {
                options,
                accounts: Mutex::default(),
                current: Mutex::default(),
                state: watch::Sender::new(State::default()),
            }),
        }
    }

    pub fn state(&self) -> State {
        self.shared.state.borrow().clone()
    }

    /// Reads something from the state without copying all of it.
    pub fn with_state<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        read(&self.shared.state.borrow())
    }

    pub fn subscribe(&self) -> watch::Receiver<State> {
        self.shared.state.subscribe()
    }

    /// Shows an account's wallet, or none. The previous one closes once it
    /// has finished its work.
    pub fn attach(&self, pubkey: Option<&str>) {
        let next = pubkey.map(|pk| {
            let mut accounts = self.shared.accounts.lock();
            Arc::clone(
                accounts
                    .entry(pk.to_string())
                    .or_insert_with(|| Arc::new(Account::new(pk))),
            )
        });
        let exists = next.as_ref().is_some_and(|a| a.exists());
        let previous = std::mem::replace(&mut *self.shared.current.lock(), next.clone());
        self.shared.state.send_replace(State {
            account: pubkey.map(str::to_string),
            exists,
            words_saved: true,
            ..State::default()
        });
        let Some(old) = previous else { return };
        if next.is_some_and(|n| Arc::ptr_eq(&n, &old)) {
            return;
        }
        let shared = Arc::clone(&self.shared);
        self.spawn(async move {
            let mut slot = old.slot.lock().await;
            if !shared.is_current(&old) {
                *slot = None;
            }
        });
    }

    pub fn set_receiving(&self, receiving: Receiving) {
        self.shared.state.send_if_modified(|s| {
            let changed = s.receiving != receiving;
            s.receiving = receiving;
            changed
        });
    }

    pub fn set_waiting(&self, count: usize, problem: Option<Problem>) {
        self.shared.state.send_if_modified(|s| {
            let changed = (s.waiting, s.waiting_for) != (count, problem);
            (s.waiting, s.waiting_for) = (count, problem);
            changed
        });
    }

    pub fn is_address(&self, address: &str) -> bool {
        parse_address_for_network(address.trim(), self.shared.options.network).is_ok()
    }

    // --- the wallet itself ---------------------------------------------------

    /// Opens the wallet if there is one. Works offline and with Tor on.
    pub async fn open(&self) -> Result<()> {
        self.work(false, |job, slot| {
            Box::pin(async move {
                job.opened(slot).await?;
                job.publish(slot);
                Ok(())
            })
        })
        .await
    }

    /// Makes a new wallet. Joining the mint can fail without a connection;
    /// [`Wallets::refresh`] tries again.
    pub async fn create(&self) -> Result<()> {
        self.work(true, |job, slot| {
            Box::pin(async move {
                let (password, _making) = job.prepare().await?;
                let building = job.account.building();
                Wallet::init(
                    &building,
                    job.shared.options.network,
                    Some(password.to_string()),
                    None,
                )
                .map_err(problem_of)?;
                // The reminder to write down the words exists before the
                // wallet does, so stopping in between can't lose it.
                Book::create(&building, &password, false)?;
                job.finish_building()?;
                job.opened(slot).await?;
                job.publish(slot);
                Ok(())
            })
        })
        .await?;
        if let Err(e) = self.refresh().await {
            log("join the mint", e);
        }
        Ok(())
    }

    /// Brings back a wallet from its 24 words and returns its balance.
    /// `extra_mints` are looked at besides the default one. Nothing is kept
    /// unless every mint answered, because money at a mint that didn't would
    /// silently be missing.
    pub async fn restore(&self, text: Zeroizing<String>, extra_mints: Vec<String>) -> Result<u64> {
        let phrase = Zeroizing::new(words(&text).join(" "));
        parse_mnemonic_24(&phrase).map_err(|_| Problem::BadWords)?;
        let mut urls = vec![self.shared.options.default_mint.clone()];
        for typed in &extra_mints {
            let url = self.shared.mint_address(typed)?;
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
        self.work(true, move |job, slot| {
            Box::pin(async move {
                let (password, _making) = job.prepare().await?;
                let building = job.account.building();
                let restored = Wallet::restore_from_mnemonic(
                    &building,
                    job.shared.options.network,
                    &phrase,
                    Some(password.to_string()),
                    &urls,
                    Some(RESTORE_GAP),
                )
                .await;
                let built = restored
                    .map_err(problem_of)
                    .and_then(|_| Book::create(&building, &password, true))
                    .and_then(|_| job.finish_building());
                if let Err(e) = built {
                    let _ = std::fs::remove_dir_all(&building);
                    return Err(e);
                }
                let open = job.opened(slot).await?;
                let balance = open.balance();
                job.publish(slot);
                Ok(balance)
            })
        })
        .await
    }

    /// Joins the default mint if needed, finishes what was interrupted, and
    /// checks deposits and withdrawals.
    pub async fn refresh(&self) -> Result<()> {
        self.work(true, |job, slot| {
            Box::pin(async move {
                let open = job.opened(slot).await?;
                let done = job.catch_up(open).await;
                job.publish(slot);
                done
            })
        })
        .await
    }

    pub async fn words(&self) -> Result<Zeroizing<String>> {
        self.work(false, |job, slot| {
            Box::pin(async move {
                let open = job.opened(slot).await?;
                Ok(Zeroizing::new(open.wallet.mnemonic().to_string()))
            })
        })
        .await
    }

    pub async fn mark_words_saved(&self) -> Result<()> {
        self.edit(|book| book.set_words_saved()).await
    }

    /// Deletes this account's wallet from this computer. Without the 24
    /// words, the money in it is gone.
    pub async fn delete(&self, pubkey: &str) -> Result<()> {
        let pubkey = pubkey.to_string();
        self.work(false, move |job, slot| {
            Box::pin(async move {
                let account = &job.account;
                // Another account may have signed in since they were asked.
                if account.pubkey != pubkey {
                    return Err(Problem::NoWallet);
                }
                if slot.take().is_none() && account.exists() {
                    // It may be open elsewhere, with money on the move.
                    drop(WalletStore::try_lock_wallet_dir(&account.dir).map_err(problem_of)?);
                }
                std::fs::remove_dir_all(&account.dir).map_err(storage)?;
                secrets::delete(&account.secret);
                job.publish(slot);
                Ok(())
            })
        })
        .await
    }

    /// Adds a mint the user typed in.
    pub async fn join_mint(&self, address: &str) -> Result<()> {
        let url = self.shared.mint_address(address)?;
        self.work(true, move |job, slot| {
            Box::pin(async move {
                let open = job.opened(slot).await?;
                let joined = open.wallet.join_federation(&[url], None).await;
                job.publish(slot);
                joined.map(drop).map_err(problem_of)
            })
        })
        .await
    }

    // --- zaps ----------------------------------------------------------------

    /// Takes the money for a zap out of the wallet and locks it to the
    /// recipient. The record has the token, and stays open until
    /// [`Wallets::mark_delivered`].
    pub async fn lock_zap(&self, order: ZapOrder) -> Result<Record> {
        self.pay(move |job, slot| {
            Box::pin(async move {
                if job.account.pubkey != order.account {
                    return Err(Problem::NoWallet);
                }
                let open = job.opened(slot).await?;
                let paid = open.lock_zap(order).await;
                job.publish(slot);
                paid
            })
        })
        .await
    }

    pub async fn keep_signed(&self, id: &str, event: String) -> Result<()> {
        let id = id.to_string();
        self.edit(move |book| {
            // Unsaved, the next try would sign another event.
            book.get(&id).ok_or(Problem::NoWallet)?;
            book.edit(&id, |r| {
                if let Some(zap) = &mut r.zap {
                    zap.signed = Some(event);
                }
            })
        })
        .await
    }

    pub async fn mark_delivered(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.edit(move |book| {
            book.edit(&id, |r| {
                r.status = RecordStatus::Done;
                // The secret stays, in case the SDK brings the token up again.
                r.token = None;
                if let Some(zap) = &mut r.zap {
                    (zap.anonymous_key, zap.signed) = (None, None);
                }
            })
        })
        .await
    }

    /// Other relays took the zap. The token stays, because the recipient may
    /// never look there.
    pub async fn mark_elsewhere(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.edit(move |book| {
            book.edit(&id, |r| {
                if let Some(zap) = &mut r.zap {
                    zap.elsewhere = true;
                }
            })
        })
        .await
    }

    /// Claims a zap sent to this wallet. Returns its record, also when it was
    /// claimed before, or None if there's nothing here for this wallet.
    /// [`Problem::Spent`] if someone took it first. Checks everything it can
    /// before asking the mint.
    pub async fn claim(&self, zap: Zap) -> Result<Option<Record>> {
        self.work(false, move |job, slot| {
            Box::pin(async move {
                if job.account.pubkey != zap.recipient {
                    return Ok(None);
                }
                let open = job.opened(slot).await?;
                let claimed = open.claim(zap).await;
                job.publish(slot);
                claimed
            })
        })
        .await
    }

    // --- eCash, deposits and withdrawals ---------------------------------------

    /// What someone can do who read `secret` in another person's zap.
    #[cfg(test)]
    pub async fn pay_with_secret(&self, amount: u64, key: &str, secret: Hash32) -> Result<String> {
        let key = unhex(key).and_then(|k| k.try_into().ok()).unwrap();
        self.pay(move |job, slot| {
            Box::pin(async move {
                let open = job.opened(slot).await?;
                let (fed, _) = open.mint(&open.mints()[0].id)?;
                let lock = LockDescriptor::P2pk(P2pkLock {
                    receiver_pk: key,
                    locktime: 0,
                    refund_pk: [0; PK_LEN],
                });
                let sent = open
                    .wallet
                    .send_with_lock_and_secret(&fed, amount, "", Some(lock), Some(secret))
                    .await;
                Ok(sent.map_err(problem_of)?.token)
            })
        })
        .await
    }

    #[cfg(test)]
    pub async fn panic_while_paying(&self) -> Result<()> {
        self.pay(|_, _| Box::pin(async { panic!("a test") })).await
    }

    /// eCash anyone can redeem, to hand over outside Nostr. It stays in the
    /// records until then.
    pub async fn send_token(&self, amount: u64, mint_id: &str) -> Result<Record> {
        let mint_id = mint_id.to_string();
        self.pay(move |job, slot| {
            Box::pin(async move {
                let open = job.opened(slot).await?;
                let sent = open.send_token(amount, &mint_id).await;
                job.publish(slot);
                sent
            })
        })
        .await
    }

    /// The user handed the token over, so it no longer needs attention. The
    /// token is kept.
    pub async fn mark_shared(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.edit(move |book| book.edit(&id, |r| r.status = RecordStatus::Done))
            .await
    }

    /// Swaps pasted eCash for money of our own, and returns the grains
    /// received.
    pub async fn receive_token(&self, text: &str) -> Result<u64> {
        let token = token_in(text).ok_or(Problem::BadToken)?;
        self.work(true, move |job, slot| {
            Box::pin(async move {
                let open = job.opened(slot).await?;
                let received = open.receive_token(&token).await;
                job.publish(slot);
                received
            })
        })
        .await
    }

    /// An address to send XSL to. The money arrives on its own once it's
    /// confirmed.
    pub async fn request_deposit(&self, amount: u64, mint_id: &str) -> Result<Record> {
        let mint_id = mint_id.to_string();
        self.work(true, move |job, slot| {
            Box::pin(async move {
                let open = job.opened(slot).await?;
                let asked = open.request_deposit(amount, &mint_id).await;
                job.publish(slot);
                asked
            })
        })
        .await
    }

    pub async fn withdraw(&self, address: &str, amount: u64, mint_id: &str) -> Result<Record> {
        if !self.is_address(address) {
            return Err(Problem::BadAddress);
        }
        let (address, mint_id) = (address.trim().to_string(), mint_id.to_string());
        self.pay(move |job, slot| {
            Box::pin(async move {
                let open = job.opened(slot).await?;
                let sent = open.withdraw(address, amount, &mint_id).await;
                job.publish(slot);
                sent
            })
        })
        .await
    }

    // --- plumbing --------------------------------------------------------------

    fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> tokio::task::JoinHandle<T> {
        let rt = self.rt.as_ref().expect("only None while dropping");
        rt.spawn(work)
    }

    async fn work<T, F>(&self, online: bool, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a Job, &'a mut Option<Open>) -> Work<'a, T> + Send + 'static,
    {
        self.work_or(Problem::Other, online, work).await
    }

    /// Like `work`, for what takes money out. If it panics, nobody knows
    /// whether that happened, so nothing may say "try again".
    async fn pay<T, F>(&self, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a Job, &'a mut Option<Open>) -> Work<'a, T> + Send + 'static,
    {
        self.work_or(Problem::Unfinished, true, work).await
    }

    /// Runs `work` on the current wallet, one at a time. It carries on if the
    /// caller goes away. `panicked` is the answer if it panics.
    async fn work_or<T, F>(&self, panicked: Problem, online: bool, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a Job, &'a mut Option<Open>) -> Work<'a, T> + Send + 'static,
    {
        if online {
            require_direct()?;
        }
        let account = self.shared.current.lock().clone();
        let account = account.ok_or(Problem::NoWallet)?;
        let shared = Arc::clone(&self.shared);
        let task = self.spawn(async move {
            let mut slot = account.slot.lock().await;
            // Tor may have been turned on while this waited its turn.
            if online {
                require_direct()?;
            }
            let job = Job {
                shared,
                account: Arc::clone(&account),
            };
            let done = std::panic::AssertUnwindSafe(work(&job, &mut slot)).catch_unwind();
            let (done, unsaved) = UNSAVED
                .scope(Cell::new(false), async {
                    let done = done.await;
                    (done, UNSAVED.with(Cell::get))
                })
                .await;
            if unsaved {
                // The SDK's memory is ahead of its file now. Carrying on from
                // it could pay for something the file has never heard of.
                *slot = None;
            }
            match done {
                Ok(result) => result,
                Err(_) => {
                    // What's in memory may be half changed. The file isn't.
                    eprintln!("[scruple] an operation panicked; the wallet will be read again");
                    *slot = None;
                    Err(panicked)
                }
            }
        });
        task.await.unwrap_or(Err(panicked))
    }

    /// Changes the records only.
    async fn edit(
        &self,
        change: impl FnOnce(&mut Book) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        self.work(false, move |job, slot| {
            Box::pin(async move {
                let open = job.opened(slot).await?;
                let changed = change(&mut open.book);
                job.publish(slot);
                changed
            })
        })
        .await
    }
}

impl Shared {
    fn is_current(&self, account: &Arc<Account>) -> bool {
        let current = self.current.lock();
        current.as_ref().is_some_and(|c| Arc::ptr_eq(c, account))
    }

    /// A mint's address as the user typed it.
    fn mint_address(&self, typed: &str) -> Result<String> {
        if self.options.local_mints {
            return Ok(typed.trim().trim_end_matches('/').to_string());
        }
        let url = proto::mint_url(typed).ok_or(Problem::BadAddress)?;
        let host = url::Url::parse(&url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .ok_or(Problem::BadAddress)?;
        // Only Tor reaches these, and the SDK can't use it.
        if crate::tor::is_onion(&host) {
            return Err(Problem::Tor);
        }
        Ok(url)
    }
}

impl Job {
    async fn opened<'s>(&self, slot: &'s mut Option<Open>) -> Result<&'s mut Open> {
        if slot.is_none() {
            if !self.account.exists() {
                return Err(Problem::NoWallet);
            }
            match self.load().await {
                Ok(open) => *slot = Some(open),
                Err(problem) => {
                    if self.shared.is_current(&self.account) {
                        self.shared.state.send_modify(|s| {
                            if s.account.as_deref() == Some(&*self.account.pubkey) {
                                s.exists = true;
                                s.problem = Some(problem);
                            }
                        });
                    }
                    return Err(problem);
                }
            }
        }
        slot.as_mut().ok_or(Problem::Other)
    }

    async fn load(&self) -> Result<Open> {
        let dir = &self.account.dir;
        let deadline = std::time::Instant::now() + LOCK_WAIT;
        let lock = loop {
            match WalletStore::try_lock_wallet_dir(dir) {
                Err(WalletError::WalletInUse(_)) if std::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                other => break other.map_err(problem_of)?,
            }
        };
        let network = self.shared.options.network;
        for password in secrets::load_all(&self.account.secret).await {
            match Wallet::open(dir, network, Some(password.to_string())) {
                Ok(wallet) => {
                    let book = Book::open(dir, &password)?;
                    return Ok(Open {
                        key: hex(&wallet.sqisign_pubkey()),
                        wallet,
                        book,
                        _lock: lock,
                    });
                }
                // An older password, from a store that was away since.
                Err(WalletError::Crypto(_)) => {}
                Err(e) => return Err(problem_of(e)),
            }
        }
        eprintln!("[scruple] the wallet's password isn't in the secret store");
        Err(Problem::Storage)
    }

    /// Checks that a new wallet can be made, and returns its password once
    /// that's certain to be stored: without it the wallet could never be
    /// opened again. Keep the file until the wallet has its real name.
    async fn prepare(&self) -> Result<(Zeroizing<String>, File)> {
        let account = &self.account;
        // Another copy of Satori could be making one too, and its password
        // would replace this one.
        let parent = account.dir.parent().ok_or(Problem::Storage)?;
        std::fs::create_dir_all(parent).map_err(storage)?;
        let making = File::create(account.dir.with_extension("making")).map_err(storage)?;
        making.try_lock().map_err(|_| Problem::InUse)?;
        if account.exists() {
            return Err(Problem::Storage);
        }
        let _ = std::fs::remove_dir_all(account.building());
        if account.dir.exists() {
            // No wallet file, but something. Never delete what may be money.
            let aside = account.dir.with_extension(format!("old-{}", now_secs()));
            std::fs::rename(&account.dir, aside).map_err(storage)?;
        }
        let random: Zeroizing<[u8; 32]> = Zeroizing::new(rand::random());
        let password = Zeroizing::new(hex(random.as_slice()));
        secrets::store(&account.secret, &password)
            .await
            .map_err(|_| Problem::Storage)?;
        if !secrets::load_all(&account.secret).await.contains(&password) {
            return Err(Problem::Storage);
        }
        Ok((password, making))
    }

    /// The wallet is complete: give it its real name.
    fn finish_building(&self) -> Result<()> {
        let account = &self.account;
        std::fs::rename(account.building(), &account.dir).map_err(storage)?;
        if let Some(parent) = account.dir.parent() {
            File::open(parent)
                .and_then(|d| d.sync_all())
                .map_err(storage)?;
        }
        Ok(())
    }

    fn publish(&self, slot: &Option<Open>) {
        if !self.shared.is_current(&self.account) {
            return;
        }
        let exists = self.account.exists();
        self.shared.state.send_modify(|state| {
            // Another account may have signed in just now.
            if state.account.as_deref() != Some(&*self.account.pubkey) {
                return;
            }
            let next = match slot {
                Some(open) => open.state(),
                None => State {
                    exists,
                    words_saved: true,
                    ..State::default()
                },
            };
            *state = State {
                account: state.account.take(),
                receiving: state.receiving,
                waiting: state.waiting,
                waiting_for: state.waiting_for,
                ..next
            };
        });
    }

    async fn catch_up(&self, open: &mut Open) -> Result<()> {
        if open.wallet.data().federations.is_empty() {
            let mint = self.shared.options.default_mint.clone();
            open.wallet
                .join_federation(&[mint], None)
                .await
                .map_err(problem_of)?;
        }
        open.finish_sends().await?;
        open.find_withdrawals()?;
        open.check_deposits().await?;

        require_direct()?;
        let before: HashSet<String> = open
            .wallet
            .data()
            .notes
            .iter()
            .map(|n| n.id.clone())
            .collect();
        let summary = open.wallet.recover_pending().await.map_err(problem_of)?;
        for error in &summary.errors {
            // The SDK only gives these as text.
            if error.contains("storage error") {
                note_unsaved();
            }
            eprintln!(
                "[scruple] not finished yet: {}",
                crate::pool::clean_reason(error)
            );
        }
        open.finish_sends().await?;
        // Deposits Satori has no record of, such as a second payment to the
        // same address.
        if summary.recovered_receives.is_empty()
            && summary.recovered_sends.is_empty()
            && let Some(quote) = summary.recovered_mints.first()
        {
            let arrived = open
                .wallet
                .data()
                .notes
                .iter()
                .filter(|n| n.state == WalletNoteState::Unspent && !before.contains(&n.id))
                .fold(0u64, |sum, n| sum.saturating_add(n.amount));
            if arrived > 0 {
                open.book.put(Record {
                    status: RecordStatus::Done,
                    ..Record::new(
                        format!("deposit:{quote}"),
                        RecordKind::Deposit,
                        arrived,
                        now_secs(),
                    )
                })?;
            }
        }
        open.drop_unpaid()?;
        open.check_withdrawals().await?;

        let feds: Vec<Hash32> = open
            .wallet
            .data()
            .federations
            .values()
            .map(|f| f.info.federation_id)
            .collect();
        let mut result = Ok(());
        for fed in feds {
            require_direct()?;
            let synced = match open.wallet.sync_note_states(&fed).await {
                Ok(_) => open.wallet.sync_federation(&fed).await.map(drop),
                Err(e) => Err(e),
            };
            if let Err(e) = synced {
                result = Err(problem_of(e));
            }
        }
        result
    }
}

/// A zap to pay for. `sender` is whoever will sign it, because the token is
/// tied to them.
pub struct ZapOrder {
    /// Whose wallet pays. Another account may be signed in by the time it's
    /// this order's turn.
    pub account: String,
    pub target: Target,
    pub config: Config,
    pub amount: u64,
    pub message: String,
    pub sender: String,
    pub anonymous_key: Option<String>,
    pub relay_hint: Option<String>,
}

impl Open {
    fn balance(&self) -> u64 {
        self.wallet
            .balances()
            .iter()
            .fold(0, |sum, b| sum.saturating_add(b.unspent_grains))
    }

    fn state(&self) -> State {
        let balances = self.wallet.balances();
        let sum = |of: fn(&scruple_cash_wallet::wallet::FederationBalance) -> u64| {
            balances.iter().fold(0u64, |s, b| s.saturating_add(of(b)))
        };
        State {
            exists: true,
            key: Some(self.key.clone()),
            balance: sum(|b| b.unspent_grains),
            leaving: sum(|b| b.pending_melt_grains),
            unfinished: sum(|b| b.pending_send_grains),
            mints: self.mints(),
            words_saved: self.book.words_saved(),
            records: Arc::new(self.book.all().to_vec()),
            ..State::default()
        }
    }

    fn mints(&self) -> Vec<MintState> {
        let data = self.wallet.data();
        data.federations
            .values()
            .map(|f| {
                let info = &f.info;
                let mut trees: HashMap<u32, Vec<u64>> = HashMap::new();
                let unspent = data.notes.iter().filter(|n| {
                    n.fed_id == info.federation_id && n.state == WalletNoteState::Unspent
                });
                for note in unspent {
                    trees.entry(note.tree_id).or_default().push(note.amount);
                }
                let url = f.guardian_urls.first().map_or("", |u| u.as_str());
                MintState {
                    id: hex(&info.federation_id),
                    url: url.trim_end_matches('/').to_string(),
                    balance: self.wallet.balance_for_federation(&info.federation_id),
                    in_one_payment: trees
                        .into_values()
                        .map(most_in_one_payment)
                        .max()
                        .unwrap_or(0),
                    fee: info.fees.swap_fee_grains,
                    operators: info.custody.guardians.len(),
                    threshold: usize::from(info.custody.threshold),
                    min_deposit: info.limits.min_mint_grains,
                    max_deposit: info.limits.max_mint_grains,
                    min_withdrawal: info.limits.min_melt_grains,
                    max_withdrawal: info.limits.max_melt_grains,
                    withdrawal_fee: info.fees.min_melt_fee_reserve_grains,
                }
            })
            .collect()
    }

    fn mint(&self, id: &str) -> Result<(Hash32, MintState)> {
        let mint = self.mints().into_iter().find(|m| m.id == id);
        let mint = mint.ok_or(Problem::UnknownMint)?;
        let fed = unhex32(id).ok_or(Problem::UnknownMint)?;
        Ok((fed, mint))
    }

    async fn lock_zap(&mut self, order: ZapOrder) -> Result<Record> {
        let mint = pick_mint(&self.mints(), &order.config, order.amount)?;
        let (fed, _) = self.mint(&mint.id)?;
        let receiver_pk: [u8; PK_LEN] = unhex(&order.config.key)
            .and_then(|k| k.try_into().ok())
            .ok_or(Problem::NoCommonMint)?;
        let salt: Hash32 = rand::random();
        let context = proto::context_hash(&order.sender, &order.target).ok_or(Problem::Other)?;
        let secret = compute_context_secret(&context, 0, &salt);
        let record = Record {
            fee: mint.fee,
            person: Some(order.target.recipient.clone()),
            message: order.message,
            zap: Some(OutgoingZap {
                target: order.target,
                mint: Mint {
                    id: mint.id,
                    url: mint.url,
                },
                sender: order.sender,
                salt: hex(&salt),
                relays: order.config.relays,
                relay_hint: order.relay_hint,
                anonymous_key: order.anonymous_key,
                signed: None,
                elsewhere: false,
            }),
            ..Record::new(
                format!("zap:{}", hex(&salt)),
                RecordKind::ZapSent,
                order.amount,
                now_secs(),
            )
        };
        let lock = LockDescriptor::P2pk(P2pkLock {
            receiver_pk,
            locktime: 0,
            refund_pk: [0; PK_LEN],
        });
        self.spend(&fed, record, secret, Some(lock)).await
    }

    async fn send_token(&mut self, amount: u64, mint_id: &str) -> Result<Record> {
        let (fed, mint) = self.mint(mint_id)?;
        check_amount(amount, &mint)?;
        let id: [u8; 16] = rand::random();
        let record = Record {
            fee: mint.fee,
            ..Record::new(
                format!("token:{}", hex(&id)),
                RecordKind::TokenSent,
                amount,
                now_secs(),
            )
        };
        self.spend(&fed, record, rand::random(), None).await
    }

    /// Saves `record`, pays, and saves the token. If paying fails, the record
    /// only goes away when it's certain that no money left the wallet.
    async fn spend(
        &mut self,
        fed: &Hash32,
        mut record: Record,
        secret: Hash32,
        lock: Option<LockDescriptor>,
    ) -> Result<Record> {
        record.secret = Some(hex(&secret));
        self.book.put(record.clone())?;
        let amount = record.amount;
        let paid = self
            .wallet
            .send_with_lock_and_secret(fed, amount, "", lock, Some(secret))
            .await;
        match paid {
            Ok(sent) => {
                record.token = Some(sent.token);
                // Unsaved, the SDK still has it, and the next refresh saves it.
                self.keep(record.clone(), &sent.swap.request_id)
                    .map_err(|_| Problem::Unfinished)?;
                Ok(record)
            }
            Err(e) if self.is_paying(&secret) => {
                eprintln!("[scruple] a payment stopped partway: {}", problem_of(e));
                Err(Problem::Unfinished)
            }
            Err(e) => {
                self.book.remove(&record.id)?;
                Err(problem_of(e))
            }
        }
    }

    /// Whether the SDK is still working on, or still holds, the token with
    /// this secret.
    fn is_paying(&self, secret: &Hash32) -> bool {
        let data = self.wallet.data();
        data.pending_sends
            .values()
            .any(|p| p.recipient_secret == *secret)
            || data
                .completed_sends
                .values()
                .any(|c| token_secret(&c.result.token) == Some(*secret))
    }

    /// Saves a record with its token, then lets the SDK forget the token.
    fn keep(&mut self, record: Record, request_id: &str) -> Result<()> {
        self.book.put(record)?;
        if let Err(e) = self.wallet.confirm_send(request_id) {
            // It's kept once more than needed.
            log("confirm a payment", problem_of(e));
        }
        Ok(())
    }

    /// Finishes payments that were interrupted and gives each token back to
    /// its record.
    async fn finish_sends(&mut self) -> Result<()> {
        let data = self.wallet.data();
        let mut ids: Vec<String> = data.completed_sends.keys().cloned().collect();
        ids.extend(data.pending_sends.keys().cloned());
        for id in ids {
            require_direct()?;
            match self.wallet.resume_pending_send(&id).await {
                Ok(sent) => self.found(sent.token, &id)?,
                Err(e) => log("finish a payment", problem_of(e)),
            }
        }
        Ok(())
    }

    fn found(&mut self, token: String, request_id: &str) -> Result<()> {
        let secret = token_secret(&token).map(|s| hex(&s));
        let known = self
            .book
            .all()
            .iter()
            .find(|r| r.secret.is_some() && r.secret == secret)
            .cloned();
        let record = match known {
            // It has the token, or is done with it, so only the confirmation
            // was missing.
            Some(r) if r.token.is_some() || !r.is_pending() => r,
            Some(r) => Record {
                token: Some(token),
                status: RecordStatus::Pending,
                ..r
            },
            None => {
                let amount = TokenV1::decode_string(&token).ok().and_then(|t| total(&t));
                Record {
                    token: Some(token),
                    ..Record::new(
                        format!("token:{request_id}"),
                        RecordKind::TokenSent,
                        amount.unwrap_or(0),
                        now_secs(),
                    )
                }
            }
        };
        self.keep(record, request_id)
    }

    /// A payment the SDK knows nothing about never took any money.
    fn drop_unpaid(&mut self) -> Result<()> {
        let open: Vec<(String, Option<Hash32>)> = self
            .book
            .all()
            .iter()
            .filter(|r| {
                matches!(r.kind, RecordKind::ZapSent | RecordKind::TokenSent)
                    && r.is_waiting_for_mint()
            })
            .map(|r| (r.id.clone(), r.secret.as_deref().and_then(unhex32)))
            .collect();
        for (id, secret) in open {
            if !secret.is_some_and(|s| self.is_paying(&s)) {
                self.book.edit(&id, |r| r.status = RecordStatus::Failed)?;
            }
        }
        Ok(())
    }

    async fn receive_token(&mut self, token: &str) -> Result<u64> {
        let info = TokenV1::decode_string(token).map_err(|_| Problem::BadToken)?;
        // The SDK would join a mint it doesn't know, whoever runs it. Only
        // the user may add one.
        let (_, mint) = self.mint(&hex(&info.fed_id))?;
        let mine = self.wallet.sqisign_pubkey();
        for note in &info.notes {
            match lock_of(note)? {
                None => {}
                Some(LockDescriptor::P2pk(lock)) if lock.receiver_pk == mine => {}
                Some(_) => return Err(Problem::NotYours),
            }
        }
        // See `claim`: with more than one, the SDK can mix up two tokens.
        let [only] = &info.notes[..] else {
            return Err(Problem::SeveralNotes);
        };
        let id = format!("token:{}", hex(&nullifier_of(&info.fed_id, only)?));
        let (note, _) = self.wallet.receive(token).await.map_err(problem_of)?;
        // One of our own tokens, taken back.
        let ours = self
            .book
            .all()
            .iter()
            .find(|r| r.kind == RecordKind::TokenSent && r.token.as_deref() == Some(token));
        if let Some(id) = ours.map(|r| r.id.clone()) {
            self.book.edit(&id, |r| {
                r.status = RecordStatus::Failed;
                r.token = None;
            })?;
        }
        self.book.put(Record {
            fee: mint.fee,
            status: RecordStatus::Done,
            ..Record::new(id, RecordKind::TokenReceived, note.amount, now_secs())
        })?;
        Ok(note.amount)
    }

    async fn claim(&mut self, zap: Zap) -> Result<Option<Record>> {
        let id = format!("zap:{}", zap.id);
        if let Some(known) = self.book.get(&id) {
            return Ok((known.status == RecordStatus::Done).then(|| known.clone()));
        }
        let Ok(info) = TokenV1::decode_string(&zap.token) else {
            return Ok(None);
        };
        let fed = hex(&info.fed_id);
        let Some(mint) = self.mints().into_iter().find(|m| m.id == fed) else {
            return Ok(None);
        };
        if fed != zap.mint_id {
            return Ok(None);
        }
        // Nobody can hold this much, so the token is made up. And one that
        // only covers the fee is worth nothing.
        let worth = claimable(&info, &self.wallet.sqisign_pubkey());
        let Some(worth) = worth.filter(|w| *w <= MOST_HELD && *w > mint.fee) else {
            return Ok(None);
        };
        // Without a salt nothing shows who made the token, so anyone could
        // have put their name on it.
        let target = Target {
            recipient: zap.recipient.clone(),
            event_id: zap.event_id.clone(),
            a_tag: zap.a_tag.clone(),
            kind: None,
        };
        let is_senders = zap.salt.as_deref().and_then(unhex32).is_some_and(|salt| {
            proto::context_hash(&zap.sender, &target)
                .is_some_and(|context| has_context(&info, &context, &salt))
        });
        if zap.salt.is_some() && !is_senders {
            return Ok(None);
        }
        // The SDK knows a token by its first note, and always makes them with
        // one. A copy with another note added would spoil the real one.
        let [only] = &info.notes[..] else {
            return Ok(None);
        };
        let Ok(note) = nullifier_of(&info.fed_id, only) else {
            return Ok(None);
        };
        let note = hex(&note);
        let has_note = |r: &&Record| r.note.as_deref() == Some(&*note);
        if let Some(old) = self.book.all().iter().find(has_note).cloned() {
            // Someone else's copy was claimed first. This one shows who
            // really sent the money.
            let was_copy = old.kind == RecordKind::ZapReceived
                && old.status == RecordStatus::Done
                && old.person.is_none();
            if !(is_senders && was_copy) {
                return Ok(None);
            }
            let record = Record {
                id,
                person: Some(zap.sender),
                message: zap.message,
                created_at: zap.created_at,
                ..old.clone()
            };
            self.book.replace(&old.id, record.clone())?;
            return Ok(Some(record));
        }
        if self.book.was_handled(&id, &note) {
            return Ok(None);
        }
        // Known without asking the mint, so zaps that don't fit cost nothing.
        if mint.balance.saturating_add(worth - mint.fee) > MOST_HELD {
            return Err(Problem::Full);
        }
        // Anyone can choose the date of a copy, and a very old one would be
        // dropped from a full history at once.
        let at = if is_senders {
            zap.created_at
        } else {
            now_secs()
        };
        let record = Record {
            // Anyone can put their own words on someone else's money.
            message: if is_senders {
                zap.message
            } else {
                String::new()
            },
            person: is_senders.then_some(zap.sender),
            note: Some(note),
            ..Record::new(id, RecordKind::ZapReceived, 0, at)
        };
        require_direct()?;
        match self.wallet.receive(&zap.token).await.map_err(problem_of) {
            Ok((note, _)) => {
                let record = Record {
                    amount: note.amount,
                    status: RecordStatus::Done,
                    ..record
                };
                self.book.put(record.clone())?;
                Ok(Some(record))
            }
            Err(problem) => {
                // Taken before, maybe by another app with the same words.
                // Don't ask the mint again.
                if problem == Problem::Spent {
                    self.book.put(Record {
                        status: RecordStatus::Failed,
                        ..record
                    })?;
                }
                Err(problem)
            }
        }
    }

    async fn request_deposit(&mut self, amount: u64, mint_id: &str) -> Result<Record> {
        let (fed, mint) = self.mint(mint_id)?;
        if amount < mint.min_deposit {
            return Err(Problem::TooSmall);
        }
        if amount > mint.max_deposit {
            return Err(Problem::TooLarge);
        }
        let quote = self
            .wallet
            .mint_quote(&fed, amount)
            .await
            .map_err(problem_of)?;
        let record = Record {
            quote_id: Some(quote.quote_id.clone()),
            address: Some(quote.address),
            mint_id: Some(mint.id),
            ..Record::new(
                format!("deposit:{}", quote.quote_id),
                RecordKind::Deposit,
                amount,
                now_secs(),
            )
        };
        self.book.put(record.clone())?;
        Ok(record)
    }

    async fn check_deposits(&mut self) -> Result<()> {
        for (record, fed, quote_id) in self.under_way(RecordKind::Deposit) {
            require_direct()?;
            let quote = match self.wallet.poll_mint_quote(&fed, &quote_id).await {
                Ok(quote) => quote,
                Err(e) => {
                    log("check a deposit", problem_of(e));
                    continue;
                }
            };
            match quote.state {
                MintQuoteState::Paid => match self.wallet.mint(&fed, &quote_id).await {
                    Ok((note, _)) => self.book.put(Record {
                        amount: note.amount,
                        created_at: now_secs(),
                        status: RecordStatus::Done,
                        ..record
                    })?,
                    Err(e) => log("collect a deposit", problem_of(e)),
                },
                MintQuoteState::Issued => self
                    .book
                    .edit(&record.id, |r| r.status = RecordStatus::Done)?,
                // The mint watches an old address for a while longer, in case
                // money still comes.
                MintQuoteState::Expired => {
                    if now_secs() > quote.monitor_until_unix {
                        self.book.remove(&record.id)?;
                    }
                }
                MintQuoteState::DoubleSpendDetected => self
                    .book
                    .edit(&record.id, |r| r.status = RecordStatus::Failed)?,
                MintQuoteState::Unpaid | MintQuoteState::SeenMempool => {}
            }
        }
        Ok(())
    }

    async fn withdraw(&mut self, address: String, amount: u64, mint_id: &str) -> Result<Record> {
        let (fed, mint) = self.mint(mint_id)?;
        if amount < mint.min_withdrawal {
            return Err(Problem::TooSmall);
        }
        if amount > mint.max_withdrawal {
            return Err(Problem::TooLarge);
        }
        let needed = amount.saturating_add(mint.withdrawal_fee);
        if needed > mint.balance {
            return Err(Problem::Balance);
        }
        if needed > mint.in_one_payment {
            return Err(Problem::Pieces);
        }
        let known: HashSet<String> = self.wallet.data().pending_melts.keys().cloned().collect();
        let record = |quote_id: &str, fee: u64| Record {
            fee,
            quote_id: Some(quote_id.to_string()),
            address: Some(address.clone()),
            mint_id: Some(mint.id.clone()),
            ..Record::new(
                format!("withdrawal:{quote_id}"),
                RecordKind::Withdrawal,
                amount,
                now_secs(),
            )
        };
        let sent = self
            .wallet
            .melt(&fed, &address, amount, MeltSpeed::Batched, false)
            .await;
        match sent {
            Ok(sent) => {
                let record = record(&sent.quote.quote_id, sent.fee_reserve_grains);
                // On its way. The next refresh finds it in the wallet.
                self.book
                    .put(record.clone())
                    .map_err(|_| Problem::Unfinished)?;
                Ok(record)
            }
            Err(e) => {
                // This also notes when the SDK couldn't save.
                let problem = problem_of(e);
                // It may have reached the mint before the connection was lost.
                let melts = &self.wallet.data().pending_melts;
                let Some(started) = melts.values().find(|m| !known.contains(&m.quote_id)) else {
                    return Err(problem);
                };
                let record = record(&started.quote_id, started.fee_reserve_grains);
                self.book.put(record).map_err(|_| Problem::Unfinished)?;
                Err(Problem::Unfinished)
            }
        }
    }

    /// Withdrawals that started just before Satori was closed: the wallet has
    /// them, but the records don't.
    fn find_withdrawals(&mut self) -> Result<()> {
        // The SDK also keeps finished ones. Once the records are full, those
        // were dropped on purpose.
        let is_full = self.book.is_full();
        let missing: Vec<Record> = self
            .wallet
            .data()
            .pending_melts
            .values()
            .filter(|m| !(is_full && has_ended(m.state)))
            .map(|m| Record {
                fee: m.fee_reserve_grains,
                quote_id: Some(m.quote_id.clone()),
                address: Some(m.target_address.clone()),
                mint_id: Some(hex(&m.fed_id)),
                ..Record::new(
                    format!("withdrawal:{}", m.quote_id),
                    RecordKind::Withdrawal,
                    m.amount_grains,
                    now_secs(),
                )
            })
            .filter(|r| self.book.get(&r.id).is_none())
            .collect();
        for record in missing {
            self.book.put(record)?;
        }
        Ok(())
    }

    async fn check_withdrawals(&mut self) -> Result<()> {
        for (record, fed, quote_id) in self.under_way(RecordKind::Withdrawal) {
            // The SDK undid it, so the money is back.
            if !self.wallet.data().pending_melts.contains_key(&quote_id) {
                self.book
                    .edit(&record.id, |r| r.status = RecordStatus::Failed)?;
                continue;
            }
            require_direct()?;
            let status = match self.wallet.poll_melt(&fed, &quote_id).await {
                Ok(quote) => match quote.state {
                    MeltState::Confirmed => RecordStatus::Done,
                    MeltState::Refunded | MeltState::Expired => RecordStatus::Failed,
                    _ => continue,
                },
                Err(e) => {
                    log("check a withdrawal", problem_of(e));
                    continue;
                }
            };
            self.book.edit(&record.id, |r| r.status = status)?;
        }
        Ok(())
    }

    /// Open deposits or withdrawals, with their mint and quote.
    fn under_way(&self, kind: RecordKind) -> Vec<(Record, Hash32, String)> {
        self.book
            .all()
            .iter()
            .filter(|r| r.kind == kind && r.is_pending())
            .filter_map(|r| {
                let fed = r.mint_id.as_deref().and_then(unhex32)?;
                Some((r.clone(), fed, r.quote_id.clone()?))
            })
            .collect()
    }
}

/// The SDK can't use a proxy, so it may only connect where Satori would too.
fn require_direct() -> Result<()> {
    let host = "scruple.grownostr.org";
    match crate::tor::route(host) {
        crate::tor::Route::Direct => Ok(()),
        _ => Err(Problem::Tor),
    }
}

fn log(what: &str, problem: Problem) {
    eprintln!("[scruple] couldn't {what}: {problem:?}");
}

fn storage(e: std::io::Error) -> Problem {
    eprintln!("[scruple] storage: {e}");
    Problem::Storage
}

tokio::task_local! {
    /// Whether the SDK failed to save its file during this operation.
    static UNSAVED: Cell<bool>;
}

fn note_unsaved() {
    let _ = UNSAVED.try_with(|unsaved| unsaved.set(true));
}

fn problem_of(e: WalletError) -> Problem {
    match e {
        WalletError::InsufficientBalance { .. } => Problem::Balance,
        WalletError::SoftBalanceCapExceeded { .. } => Problem::Full,
        WalletError::Transport(_) | WalletError::Timeout(_) => Problem::Unreachable,
        WalletError::UnknownFederation(_) => Problem::UnknownMint,
        WalletError::WalletInUse(_) => Problem::InUse,
        WalletError::Storage(_) | WalletError::Crypto(_) => {
            note_unsaved();
            Problem::Storage
        }
        WalletError::Api { code, .. } if code == ALREADY_SPENT => Problem::Spent,
        // The mint is busy or broken, not saying no.
        WalletError::Api { status, .. } if status == 429 || status >= 500 => Problem::Unreachable,
        other => {
            // Never the token: these name amounts, codes and ids.
            let text = crate::pool::clean_reason(&other.to_string());
            eprintln!("[scruple] wallet: {text}");
            Problem::Other
        }
    }
}

fn has_ended(state: MeltState) -> bool {
    matches!(
        state,
        MeltState::Confirmed | MeltState::Refunded | MeltState::Expired
    )
}

/// A payment can put at most [`MAX_SWAP_INPUTS`] pieces of money together.
fn most_in_one_payment(mut pieces: Vec<u64>) -> u64 {
    pieces.sort_unstable_by_key(|p| std::cmp::Reverse(*p));
    pieces
        .iter()
        .take(MAX_SWAP_INPUTS)
        .fold(0, |sum, p| sum.saturating_add(*p))
}

/// The words in `text`, whatever separates them. Numbers of a numbered list
/// are left out.
pub fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// The first eCash token in `text`, which may be a whole message.
pub fn token_in(text: &str) -> Option<String> {
    let is_token = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    text.split(|c| !is_token(c))
        .filter_map(|part| part.find("scashA").map(|at| &part[at..]))
        .find(|t| TokenV1::decode_string(t).is_ok())
        .map(str::to_string)
}

fn token_secret(token: &str) -> Option<Hash32> {
    let token = TokenV1::decode_string(token).ok()?;
    token.notes.first().map(|n| n.secret)
}

fn total(token: &TokenV1) -> Option<u64> {
    token
        .notes
        .iter()
        .try_fold(0u64, |sum, n| sum.checked_add(n.amount))
}

fn lock_of(note: &scruple_cash_core::CompactNote) -> Result<Option<LockDescriptor>> {
    note.lock_desc
        .as_deref()
        .map(LockDescriptor::from_bytes)
        .transpose()
        .map_err(|_| Problem::BadToken)
}

/// What the mint knows the money by. The secret alone isn't enough: it can be
/// read in every zap, and anyone can pay for another note with the same one.
fn nullifier_of(fed: &Hash32, note: &scruple_cash_core::CompactNote) -> Result<Hash32> {
    let lock = lock_of(note)?.map_or(BEARER_LOCK_HASH, |lock| lock.lock_hash());
    let id = compute_note_id(&note.secret);
    let commitment = compute_commitment(fed, note.tree_id, note.amount, &lock, &id)
        .map_err(|_| Problem::BadToken)?;
    Ok(compute_nullifier(
        fed,
        note.tree_id,
        &commitment,
        &note.secret,
    ))
}

/// The grains in a token, or None if any part of it isn't `mine` for good. A
/// note with a locktime could still be taken back by its sender, so it
/// doesn't count.
fn claimable(token: &TokenV1, mine: &[u8; PK_LEN]) -> Option<u64> {
    let locked_to_me = |n| {
        matches!(lock_of(n), Ok(Some(LockDescriptor::P2pk(l)))
            if l.receiver_pk == *mine && l.locktime == 0)
    };
    if !token.notes.iter().all(locked_to_me) {
        return None;
    }
    total(token).filter(|sum| *sum > 0)
}

/// Whether the token's sender worked this context into its secrets.
fn has_context(token: &TokenV1, context: &Hash32, salt: &Hash32) -> bool {
    (0u32..)
        .zip(&token.notes)
        .all(|(i, n)| n.secret == compute_context_secret(context, i, salt))
}

/// The mint to pay from: one the recipient takes and this wallet has joined.
/// Never joins one because someone's profile names it, since whoever runs a
/// mint can keep the money.
pub fn pick_mint(joined: &[MintState], config: &Config, amount: u64) -> Result<MintState> {
    let best = joined
        .iter()
        .filter(|m| config.mints.iter().any(|c| c.id == m.id))
        .max_by_key(|m| m.in_one_payment.saturating_sub(m.fee))
        .ok_or(Problem::NoCommonMint)?;
    check_amount(amount, best)?;
    Ok(best.clone())
}

/// The recipient pays the mint's fee too, so a payment no larger than the
/// fee would be worth nothing.
fn check_amount(amount: u64, mint: &MintState) -> Result<()> {
    let needed = amount.saturating_add(mint.fee);
    if amount <= mint.fee {
        Err(Problem::TooSmall)
    } else if needed > mint.balance {
        Err(Problem::Balance)
    } else if needed > mint.in_one_payment {
        Err(Problem::Pieces)
    } else {
        Ok(())
    }
}

/// The folder with every account's wallet.
pub fn wallets_dir() -> PathBuf {
    config::data_dir().join("scruple")
}

/// Whether any account has a wallet on this computer.
pub fn any_wallet(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .filter_map(|e| e.ok())
            .any(|e| WalletStore::new(e.path(), None).exists())
    })
}
