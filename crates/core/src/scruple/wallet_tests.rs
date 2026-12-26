//! The wallet against a mint of our own (`test_mint`).

use scruple_cash_core::TokenV1;
use zeroize::Zeroizing;

use super::proto::{Config, Mint, Target, Zap, hex};
use super::test_mint::{Fault, TestMint};
use super::wallet::{Wallets, ZapOrder, token_in, words};
use super::{Problem, Record, RecordKind, RecordStatus};
use crate::test_env::EnvGuard;

const SWAP: &str = "/v1/swap";

fn someone() -> String {
    hex(&rand::random::<[u8; 32]>())
}

async fn new_wallet(mint: &TestMint) -> (Wallets, String) {
    let who = someone();
    let wallets = Wallets::new(mint.options());
    wallets.attach(Some(&who));
    wallets.create().await.unwrap();
    assert!(wallets.state().can_zap());
    (wallets, who)
}

fn config_of(wallets: &Wallets) -> Config {
    let state = wallets.state();
    Config {
        key: state.key.unwrap(),
        previous: vec![],
        mints: state
            .mints
            .iter()
            .map(|m| Mint {
                id: m.id.clone(),
                url: m.url.clone(),
            })
            .collect(),
        relays: vec![],
    }
}

fn order(from: &str, to: &str, config: Config, amount: u64) -> ZapOrder {
    ZapOrder {
        account: from.to_string(),
        target: Target {
            recipient: to.to_string(),
            event_id: Some("e".repeat(64)),
            a_tag: None,
            kind: Some(1),
        },
        config,
        amount,
        message: "thanks".into(),
        sender: from.to_string(),
        anonymous_key: None,
        relay_hint: None,
    }
}

/// The zap as its recipient reads it.
fn arrives(record: &Record) -> Zap {
    let sent = record.zap.as_ref().unwrap();
    Zap {
        id: someone(),
        sender: sent.sender.clone(),
        created_at: record.created_at,
        token: record.token.clone().unwrap(),
        recipient: sent.target.recipient.clone(),
        mint_id: sent.mint.id.clone(),
        event_id: sent.target.event_id.clone(),
        a_tag: None,
        message: record.message.clone(),
        salt: Some(sent.salt.clone()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_zap_goes_from_one_wallet_to_another() {
    let _env = EnvGuard::new("scruple-zap");
    let mint = TestMint::start(1).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    let deposit = mint.fund(&alice, 50_000).await;
    assert_eq!(deposit.status, RecordStatus::Done);
    assert_eq!(alice.state().balance, 50_000);

    let paid = alice
        .lock_zap(order(&a, &b, config_of(&bob), 10_000))
        .await
        .unwrap();
    assert!(paid.is_undelivered());
    assert_eq!(alice.state().balance, 50_000 - 10_000 - 1);
    assert_eq!(alice.state().unfinished, 0, "the SDK was told it's saved");

    // Not for this wallet, or changed on the way.
    let zap = arrives(&paid);
    assert_eq!(alice.claim(zap.clone()).await, Ok(None));
    for broken in [
        Zap {
            sender: someone(),
            ..zap.clone()
        },
        Zap {
            event_id: None,
            ..zap.clone()
        },
        Zap {
            mint_id: someone(),
            ..zap.clone()
        },
        Zap {
            token: "scashAnonsense".into(),
            ..zap.clone()
        },
    ] {
        assert_eq!(bob.claim(broken).await, Ok(None));
    }
    assert_eq!(bob.state().balance, 0);

    let got = bob.claim(zap.clone()).await.unwrap().unwrap();
    assert_eq!((got.amount, got.person.as_ref()), (9_999, Some(&a)));
    assert_eq!(got.message, "thanks");
    assert_eq!(bob.state().balance, 9_999);
    // The same event again gives the same record, and the same money under
    // another event gives nothing.
    assert_eq!(bob.claim(zap.clone()).await.unwrap().unwrap().id, got.id);
    let copy = Zap {
        id: someone(),
        ..zap
    };
    assert_eq!(bob.claim(copy).await, Ok(None));
    assert_eq!(bob.state().balance, 9_999);

    alice.mark_delivered(&paid.id).await.unwrap();
    let state = alice.state();
    let sent = state.record(&paid.id).unwrap();
    assert_eq!((sent.status, &sent.token), (RecordStatus::Done, &None));
    assert!(
        sent.secret.is_some(),
        "so the SDK can't bring it back as new"
    );
}

/// A zap is public, so anyone can copy its token into an event of their own.
fn copy_of(zap: &Zap, token: String) -> Zap {
    Zap {
        id: someone(),
        sender: someone(),
        created_at: zap.created_at + 60,
        token,
        message: "from me!".into(),
        salt: None,
        ..zap.clone()
    }
}

/// The SDK knows a token by its first note, so a copy with one more would
/// have kept the real zap from ever being claimed.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_with_more_in_it_cannot_block_a_zap() {
    let _env = EnvGuard::new("scruple-doctored");
    let mint = TestMint::start(13).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    mint.fund(&alice, 50_000).await;
    let pay = async || {
        let paid = alice.lock_zap(order(&a, &b, config_of(&bob), 10_000));
        arrives(&paid.await.unwrap())
    };
    let old = pay().await;
    bob.claim(old.clone()).await.unwrap().unwrap();
    let zap = pay().await;
    let token = |text: &str| TokenV1::decode_string(text).unwrap();
    let spent = token(&old.token).notes[0].clone();
    let own = token(&zap.token).notes[0].clone();
    for extra in [spent, own] {
        let mut doctored = token(&zap.token);
        doctored.notes.push(extra);
        let doctored = doctored.encode_string().unwrap();
        let pasted = bob.receive_token(&doctored).await;
        assert_eq!(pasted, Err(Problem::SeveralNotes));
        let claimed = bob.claim(copy_of(&zap, doctored)).await;
        assert_eq!(claimed, Ok(None));
    }
    let got = bob.claim(zap).await.unwrap().unwrap();
    assert_eq!((got.amount, got.person), (9_999, Some(a)));
}

/// The secret is public in every zap. Someone can pay a little with the same
/// one and be claimed first, and the real zap still has to be collected.
#[tokio::test(flavor = "multi_thread")]
async fn a_small_payment_with_the_same_secret_does_not_hide_a_zap() {
    let _env = EnvGuard::new("scruple-same-secret");
    let mint = TestMint::start(17).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    let (eve, _) = new_wallet(&mint).await;
    tokio::join!(mint.fund(&alice, 50_000), mint.fund(&eve, 50_000));
    let paid = alice.lock_zap(order(&a, &b, config_of(&bob), 10_000));
    let zap = arrives(&paid.await.unwrap());
    let secret = TokenV1::decode_string(&zap.token).unwrap().notes[0].secret;
    let small = eve
        .pay_with_secret(100, &config_of(&bob).key, secret)
        .await
        .unwrap();
    let got = bob.claim(copy_of(&zap, small)).await.unwrap().unwrap();
    assert_eq!((got.amount, got.person), (99, None));
    let got = bob.claim(zap).await.unwrap().unwrap();
    assert_eq!((got.amount, got.person), (9_999, Some(a)));
    assert_eq!(bob.state().balance, 9_999 + 99);
}

/// Nobody knows whether money left, so nobody is told to try again.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_while_paying_is_not_called_a_failure() {
    let _env = EnvGuard::new("scruple-crash");
    let mint = TestMint::start(18).await;
    let (wallet, _) = new_wallet(&mint).await;
    let crashed = wallet.panic_while_paying().await.unwrap_err();
    assert_eq!(crashed, Problem::Unfinished);
    assert!(crashed.is_paid());
    wallet.refresh().await.unwrap();
}

/// Made-up zaps that don't fit in the wallet never reach the mint.
#[tokio::test(flavor = "multi_thread")]
async fn a_zap_that_does_not_fit_costs_nothing() {
    let _env = EnvGuard::new("scruple-too-full");
    let mint = TestMint::start(16).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    let (_, _) = tokio::join!(mint.fund(&alice, 50_000), mint.fund(&bob, 50_000));
    let paid = alice.lock_zap(order(&a, &b, config_of(&bob), 10_000));
    let zap = arrives(&paid.await.unwrap());
    let mut token = TokenV1::decode_string(&zap.token).unwrap();
    token.notes[0].amount = super::MOST_HELD;
    let huge = copy_of(&zap, token.encode_string().unwrap());
    drop(mint);
    assert_eq!(bob.claim(huge).await, Err(Problem::Full));
}

/// Whoever copies a zap and is claimed first gets neither the credit nor
/// their words shown.
#[tokio::test(flavor = "multi_thread")]
async fn a_copied_zap_goes_back_to_its_real_sender() {
    let _env = EnvGuard::new("scruple-copied");
    let mint = TestMint::start(14).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    mint.fund(&alice, 50_000).await;
    let paid = alice.lock_zap(order(&a, &b, config_of(&bob), 10_000));
    let zap = arrives(&paid.await.unwrap());
    let copy = copy_of(&zap, zap.token.clone());
    let got = bob.claim(copy.clone()).await.unwrap().unwrap();
    assert_eq!((got.person, got.message.as_str()), (None, ""));
    let got = bob.claim(zap.clone()).await.unwrap().unwrap();
    assert_eq!((got.person, got.message.as_str()), (Some(a), "thanks"));
    assert_eq!(got.id, format!("zap:{}", zap.id));
    // Counted once, and the copy can't take it back.
    assert_eq!(bob.claim(copy).await, Ok(None));
    let state = bob.state();
    assert_eq!((state.balance, state.records.len()), (9_999, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_never_loses_or_repeats_a_payment() {
    let _env = EnvGuard::new("scruple-lost");
    let mint = TestMint::start(2).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    mint.fund(&alice, 50_000).await;

    mint.fail_next(SWAP, Fault::LoseAnswer);
    let first = alice.lock_zap(order(&a, &b, config_of(&bob), 10_000)).await;
    assert!(mint.has_failed());
    // Whether the SDK recovered by itself or not, one refresh later there is
    // exactly one paid zap, with its token.
    if let Err(problem) = first {
        assert_eq!(problem, Problem::Unfinished);
        assert!(problem.is_paid());
        alice.refresh().await.unwrap();
    }
    let state = alice.state();
    let zaps: Vec<_> = state.records.iter().filter(|r| r.zap.is_some()).collect();
    assert_eq!(zaps.len(), 1);
    assert!(zaps[0].is_undelivered());
    assert_eq!((state.balance, state.unfinished), (39_999, 0));
    let got = bob.claim(arrives(zaps[0])).await.unwrap().unwrap();
    assert_eq!(got.amount, 9_999);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_request_leaves_the_books_balanced() {
    let _env = EnvGuard::new("scruple-unsent");
    let mint = TestMint::start(3).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    mint.fund(&alice, 50_000).await;
    mint.fail_next(SWAP, Fault::LoseRequest);
    let _ = alice.lock_zap(order(&a, &b, config_of(&bob), 10_000)).await;
    assert!(mint.has_failed());
    alice.refresh().await.unwrap();
    let state = alice.state();
    assert_eq!(state.unfinished, 0);
    let paid = state.records.iter().filter(|r| r.is_undelivered()).count();
    assert_eq!(paid, 1, "the same request went out again");
    let left = 50_000 - 10_001 * paid as u64;
    assert_eq!(state.balance, left, "money and records agree");
    assert!(!state.records.iter().any(|r| r.is_waiting_for_mint()));
}

/// Swaps a file for a folder, so nothing can be saved in its place.
struct Unsavable(std::path::PathBuf, std::path::PathBuf);

impl Unsavable {
    fn new(file: std::path::PathBuf) -> Self {
        let aside = file.with_extension("aside");
        std::fs::rename(&file, &aside).unwrap();
        std::fs::create_dir_all(file.join("x")).unwrap();
        Self(file, aside)
    }
}

impl Drop for Unsavable {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
        std::fs::rename(&self.1, &self.0).unwrap();
    }
}

/// What the wallet couldn't save must not be paid for later: after a crash
/// nothing would know about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_payment_that_was_not_saved_never_happens() {
    let _env = EnvGuard::new("scruple-unsaved");
    let mint = TestMint::start(12).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    mint.fund(&alice, 50_000).await;
    let full = Unsavable::new(super::wallet::wallets_dir().join(&a).join("wallet.json"));
    let paid = alice.lock_zap(order(&a, &b, config_of(&bob), 10_000)).await;
    assert!(paid.is_err());
    drop(full);
    alice.refresh().await.unwrap();
    let state = alice.state();
    assert_eq!((state.balance, state.unfinished), (50_000, 0));
    assert!(!state.records.iter().any(|r| r.is_undelivered()));
    // And the wallet still works.
    let paid = alice.lock_zap(order(&a, &b, config_of(&bob), 10_000)).await;
    assert!(paid.unwrap().token.is_some());
}

/// The same for money sent on-chain: it must never leave after it was shown
/// as failed.
#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawal_that_was_not_saved_never_happens() {
    let _env = EnvGuard::new("scruple-unsaved-withdrawal");
    let mint = TestMint::start(15).await;
    let (wallet, who) = new_wallet(&mint).await;
    mint.fund(&wallet, 100_000).await;
    let at = wallet.state().mints[0].id.clone();
    let address = scruple_cash_core::format_address_bech32m(
        scruple_cash_core::Network::Devnet,
        scruple_cash_core::ADDR_VERSION_SQISIGN_L1,
        &[7; 32],
    );
    let full = Unsavable::new(super::wallet::wallets_dir().join(&who).join("wallet.json"));
    assert!(wallet.withdraw(&address, 20_000, &at).await.is_err());
    // Goes on as if the disk were still full.
    let _ = wallet.refresh().await;
    drop(full);
    wallet.refresh().await.unwrap();
    mint.pay_out();
    wallet.refresh().await.unwrap();
    let state = wallet.state();
    assert_eq!((state.balance, state.unfinished), (100_000, 0));
    let ended = |r: &Record| r.kind != RecordKind::Withdrawal || r.status == RecordStatus::Failed;
    assert!(state.records.iter().all(ended));
}

/// The window or the account can go away while a payment runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_payment_carries_on_without_its_caller() {
    let _env = EnvGuard::new("scruple-dropped");
    let mint = TestMint::start(4).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    mint.fund(&alice, 50_000).await;
    {
        let pay = alice.lock_zap(order(&a, &b, config_of(&bob), 10_000));
        let soon = std::time::Duration::from_millis(5);
        assert!(tokio::time::timeout(soon, pay).await.is_err());
    }
    // Another account signs in at once, and then the first comes back.
    alice.attach(Some(&someone()));
    assert!(!alice.state().exists);
    assert!(alice.state().records.is_empty());
    alice.attach(Some(&a));
    alice.open().await.unwrap();
    let state = alice.state();
    assert!(state.records.iter().any(|r| r.is_undelivered()));
    assert_eq!(state.balance, 39_999);
    // An order that waited too long doesn't pay from the wrong wallet.
    let late = alice.lock_zap(order(&b, &a, config_of(&bob), 10)).await;
    assert_eq!(late, Err(Problem::NoWallet));
}

#[tokio::test(flavor = "multi_thread")]
async fn ecash_can_be_handed_over_and_taken_back() {
    let _env = EnvGuard::new("scruple-token");
    let mint = TestMint::start(5).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    mint.fund(&alice, 50_000).await;
    let at = alice.state().mints[0].id.clone();

    assert_eq!(alice.send_token(1, &at).await, Err(Problem::TooSmall));
    assert_eq!(alice.send_token(50_000, &at).await, Err(Problem::Balance));
    let elsewhere = alice.send_token(10, &someone()).await;
    assert_eq!(elsewhere, Err(Problem::UnknownMint));
    assert_eq!(alice.state().balance, 50_000);
    assert_eq!(alice.state().open_payments(), 0);

    let sent = alice.send_token(10_000, &at).await.unwrap();
    let token = sent.token.clone().unwrap();
    let message = format!("Here you go: {token}, enjoy!");
    assert_eq!(token_in(&message).as_ref(), Some(&token));
    assert_eq!(bob.receive_token(&message).await, Ok(9_999));
    assert_eq!(bob.state().balance, 9_999);
    alice.mark_shared(&sent.id).await.unwrap();
    assert!(!alice.state().record(&sent.id).unwrap().is_pending());
    let again = alice.receive_token(&token).await;
    assert_eq!(again, Err(Problem::Spent));
    assert_eq!(bob.receive_token("no money").await, Err(Problem::BadToken));

    // Nobody used this one, so it can come back.
    let unused = alice.send_token(1_000, &at).await.unwrap();
    let back = alice.receive_token(unused.token.as_deref().unwrap()).await;
    assert_eq!(back, Ok(999));
    let state = alice.state();
    let returned = state.record(&unused.id).unwrap();
    assert_eq!(returned.status, RecordStatus::Failed);
    assert_eq!(returned.token, None);

    // Money locked to someone else says so.
    let zap = alice.lock_zap(order(&a, &b, config_of(&bob), 100)).await;
    let locked = zap.unwrap().token.unwrap();
    assert_eq!(alice.receive_token(&locked).await, Err(Problem::NotYours));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wallet_comes_back_from_its_words() {
    let _env = EnvGuard::new("scruple-words");
    let mint = TestMint::start(6).await;
    let (alice, _) = new_wallet(&mint).await;
    assert!(!alice.state().words_saved, "there's a reminder at first");
    alice.mark_words_saved().await.unwrap();
    assert!(alice.state().words_saved);
    mint.fund(&alice, 50_000).await;
    let phrase = alice.words().await.unwrap();
    assert_eq!(words(&phrase).len(), 24);

    // As a numbered list, the way people keep them.
    let list: String = words(&phrase)
        .iter()
        .enumerate()
        .map(|(i, w)| format!("{}. {}\n", i + 1, w.to_uppercase()))
        .collect();
    let other = Wallets::new(mint.options());
    other.attach(Some(&someone()));
    let mut wrong = words(&phrase);
    wrong.swap(0, 1);
    for bad in ["one two three".to_string(), wrong.join(" ")] {
        let tried = other.restore(Zeroizing::new(bad), vec![]).await;
        assert_eq!(tried, Err(Problem::BadWords));
    }
    // One mint that doesn't answer stops the import: what's there would be
    // missing without a word.
    let dead = vec!["http://127.0.0.1:9".to_string()];
    assert!(
        other
            .restore(Zeroizing::new(list.clone()), dead)
            .await
            .is_err()
    );
    assert!(!other.state().exists);
    let found = other.restore(Zeroizing::new(list), vec![]).await;
    assert_eq!(found, Ok(50_000));
    let state = other.state();
    assert_eq!(state.key, alice.state().key);
    assert!(state.words_saved);
    assert_eq!(state.balance, 50_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_copy_of_satori_at_a_time_has_the_wallet() {
    let _env = EnvGuard::new("scruple-lock");
    let mint = TestMint::start(7).await;
    let (first, who) = new_wallet(&mint).await;
    let second = Wallets::new(mint.options());
    second.attach(Some(&who));
    assert!(second.state().exists);
    assert_eq!(second.open().await, Err(Problem::InUse));
    assert_eq!(second.state().problem, Some(Problem::InUse));
    assert_eq!(second.delete(&who).await, Err(Problem::InUse));
    assert!(first.words().await.is_ok());
    // Signing out lets go of it.
    first.attach(None);
    second.open().await.unwrap();
    assert_eq!(second.state().problem, None);
    assert!(second.state().can_zap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_wallet_is_gone_and_a_new_one_can_follow() {
    let _env = EnvGuard::new("scruple-delete");
    let mint = TestMint::start(8).await;
    let (wallet, who) = new_wallet(&mint).await;
    let dir = super::wallet::wallets_dir();
    assert!(super::wallet::any_wallet(&dir));
    let old = wallet.state().key;
    assert_eq!(
        wallet.create().await,
        Err(Problem::Storage),
        "never replaced"
    );
    assert_eq!(wallet.state().key, old);
    let other = wallet.delete(&someone()).await;
    assert_eq!(other, Err(Problem::NoWallet), "only the account that asked");
    assert_eq!(wallet.state().key, old);
    wallet.delete(&who).await.unwrap();
    assert!(!wallet.state().exists);
    assert!(!dir.join(&who).exists());
    assert_eq!(wallet.words().await, Err(Problem::NoWallet));
    wallet.create().await.unwrap();
    assert_ne!(wallet.state().key, old);
    assert!(!wallet.state().words_saved);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawal_is_followed_to_its_end() {
    let _env = EnvGuard::new("scruple-withdraw");
    let mint = TestMint::start(9).await;
    let (wallet, _) = new_wallet(&mint).await;
    mint.fund(&wallet, 100_000).await;
    let at = wallet.state().mints[0].id.clone();
    let address = scruple_cash_core::format_address_bech32m(
        scruple_cash_core::Network::Devnet,
        scruple_cash_core::ADDR_VERSION_SQISIGN_L1,
        &[7; 32],
    );
    assert!(wallet.is_address(&address) && !wallet.is_address("nope"));
    let bad = wallet.withdraw("nope", 20_000, &at).await;
    assert_eq!(bad, Err(Problem::BadAddress));
    let much = wallet.withdraw(&address, 99_000, &at).await;
    assert_eq!(much, Err(Problem::Balance));

    let sent = wallet.withdraw(&address, 20_000, &at).await.unwrap();
    assert!(sent.is_pending());
    let state = wallet.state();
    assert_eq!(state.balance, 0, "the change comes with the confirmation");
    assert!(state.leaving > 0);
    mint.pay_out();
    wallet.refresh().await.unwrap();
    let state = wallet.state();
    assert_eq!(state.record(&sent.id).unwrap().status, RecordStatus::Done);
    assert_eq!((state.balance, state.leaving), (75_000, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn tor_pauses_everything_that_connects() {
    let _env = EnvGuard::new("scruple-tor");
    let mint = TestMint::start(10).await;
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&mint), new_wallet(&mint));
    mint.fund(&alice, 50_000).await;
    let zap = arrives(
        &alice
            .lock_zap(order(&a, &b, config_of(&bob), 100))
            .await
            .unwrap(),
    );
    let at = alice.state().mints[0].id.clone();
    let before = alice.state();
    *crate::tor::TEST_SETUP.lock() =
        Some((Some("127.0.0.1:9"), crate::privacy::PrivacyMode::Balanced));
    let paused = std::panic::AssertUnwindSafe(async {
        assert_eq!(alice.refresh().await, Err(Problem::Tor));
        assert_eq!(alice.send_token(100, &at).await, Err(Problem::Tor));
        assert_eq!(bob.claim(zap.clone()).await, Err(Problem::Tor));
        assert_eq!(alice.join_mint(&mint.url).await, Err(Problem::Tor));
        // What's on this computer still works.
        assert!(alice.words().await.is_ok());
    });
    let done = futures_util::FutureExt::catch_unwind(paused).await;
    *crate::tor::TEST_SETUP.lock() = None;
    done.unwrap();
    assert_eq!(alice.state().balance, before.balance);
    assert_eq!(alice.state().records.len(), before.records.len());
    assert_eq!(bob.claim(zap).await.unwrap().unwrap().amount, 99);
}

/// A second mint is only ever added by the user.
#[tokio::test(flavor = "multi_thread")]
async fn money_from_an_unknown_mint_waits_for_the_user() {
    let _env = EnvGuard::new("scruple-mints");
    let (one, two) = tokio::join!(TestMint::start(11), TestMint::start(120));
    let ((alice, a), (bob, b)) = tokio::join!(new_wallet(&one), new_wallet(&two));
    one.fund(&alice, 50_000).await;
    let refused = alice.lock_zap(order(&a, &b, config_of(&bob), 100)).await;
    assert_eq!(refused, Err(Problem::NoCommonMint));
    let at = alice.state().mints[0].id.clone();
    let token = alice.send_token(1_000, &at).await.unwrap().token.unwrap();
    assert_eq!(bob.receive_token(&token).await, Err(Problem::UnknownMint));
    assert_eq!(bob.state().mints.len(), 1);
    bob.join_mint(&one.url).await.unwrap();
    assert_eq!(bob.receive_token(&token).await, Ok(999));
    let state = bob.state();
    assert_eq!(state.mints.len(), 2);
    let received = state.records.iter().find(|r| r.amount == 999).unwrap();
    assert_eq!(received.kind, RecordKind::TokenReceived);
    // Now they have one in common.
    alice
        .lock_zap(order(&a, &b, config_of(&bob), 100))
        .await
        .unwrap();
}
