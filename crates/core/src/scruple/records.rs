//! What went in and out of a Scruple wallet. The SDK keeps no history, so
//! Satori does, and it's also what a zap or payment that stopped halfway is
//! finished from. That makes these records money: they hold eCash that
//! hasn't reached anyone yet.
//!
//! They live beside the wallet file, encrypted with the wallet's own
//! password, and every save is on disk before it returns.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead as _, KeyInit as _};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use scruple_cash_core::blake3_hash;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::proto::{Mint, Target};
use super::{Problem, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    ZapSent,
    ZapReceived,
    TokenSent,
    TokenReceived,
    Deposit,
    Withdrawal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
}

impl RecordKind {
    pub fn direction(self) -> Direction {
        match self {
            Self::ZapReceived | Self::TokenReceived | Self::Deposit => Direction::In,
            Self::ZapSent | Self::TokenSent | Self::Withdrawal => Direction::Out,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordStatus {
    #[default]
    Pending,
    Done,
    Failed,
}

/// Everything needed to finish a zap later, from any point where it stopped.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct OutgoingZap {
    pub target: Target,
    pub mint: Mint,
    pub sender: String,
    pub salt: String,
    #[serde(default)]
    pub relays: Vec<String>,
    #[serde(default)]
    pub relay_hint: Option<String>,
    /// The one-time key an anonymous zap is signed with. Forgotten once it's
    /// delivered.
    #[serde(default)]
    pub anonymous_key: Option<String>,
    /// The signed event as JSON.
    #[serde(default)]
    pub signed: Option<String>,
    /// Only relays other than the recipient's have it, so they may not see
    /// it. Satori keeps trying theirs.
    #[serde(default)]
    pub elsewhere: bool,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub kind: RecordKind,
    pub amount: u64,
    pub created_at: u64,
    #[serde(default)]
    pub status: RecordStatus,
    #[serde(default)]
    pub fee: u64,
    /// Who sent or got the zap. None when they're unknown, or an incoming
    /// zap proves no sender.
    #[serde(default)]
    pub person: Option<String>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub zap: Option<OutgoingZap>,
    /// The secret inside the token this record pays for, chosen before any
    /// money moves. It says which record a token found later belongs to.
    #[serde(default)]
    pub secret: Option<String>,
    /// The eCash itself, for as long as it hasn't reached anyone.
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub quote_id: Option<String>,
    #[serde(default)]
    pub address: Option<String>,
    /// Identifies the money in a claimed zap, so the same token sent again
    /// doesn't count twice.
    #[serde(default)]
    pub note: Option<String>,
    /// Where a deposit or withdrawal is under way.
    #[serde(default)]
    pub mint_id: Option<String>,
}

/// Never prints the money or the keys.
impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Record")
            .field("kind", &self.kind)
            .field("amount", &self.amount)
            .field("status", &self.status)
            .field("has_token", &self.token.is_some())
            .finish_non_exhaustive()
    }
}

impl Record {
    pub fn new(id: String, kind: RecordKind, amount: u64, created_at: u64) -> Self {
        Self {
            id,
            kind,
            amount,
            created_at,
            status: RecordStatus::Pending,
            fee: 0,
            person: None,
            message: String::new(),
            zap: None,
            secret: None,
            token: None,
            quote_id: None,
            address: None,
            note: None,
            mint_id: None,
        }
    }

    pub fn is_pending(&self) -> bool {
        self.status == RecordStatus::Pending
    }

    /// Money has left the wallet for this zap, but none of the recipient's
    /// relays has it yet.
    pub fn is_undelivered(&self) -> bool {
        self.kind == RecordKind::ZapSent && self.is_pending() && self.token.is_some()
    }

    /// Waiting for the mint or the network. A token nobody has yet waits for
    /// the user instead.
    pub fn is_waiting_for_mint(&self) -> bool {
        self.is_pending() && self.token.is_none()
    }

    pub fn is_elsewhere(&self) -> bool {
        self.zap.as_ref().is_some_and(|z| z.elsewhere)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Contents {
    /// False from before a new wallet exists until its words are written
    /// down.
    #[serde(default)]
    words_saved: bool,
    #[serde(default)]
    records: Vec<Record>,
    /// Received zaps whose record was dropped, by [`mark_of`] their id and
    /// their money's, so nobody asks the mint about them again.
    #[serde(default)]
    handled: Vec<(String, String)>,
}

/// Enough of an id to know it again.
fn mark_of(id: &str) -> String {
    let id = id.strip_prefix("zap:").unwrap_or(id);
    id.chars().take(16).collect()
}

/// One wallet's records, newest first. Finished ones are dropped after
/// [`Book::MAX_FINISHED`]; open ones and tokens never are.
pub struct Book {
    path: PathBuf,
    key: Zeroizing<[u8; 32]>,
    contents: Contents,
}

impl Book {
    pub const FILE: &'static str = "records.enc";
    pub const MAX_FINISHED: usize = 500;
    const MAX_HANDLED: usize = 5_000;

    /// A new wallet's empty book, on disk when this returns.
    pub fn create(dir: &Path, password: &str, words_saved: bool) -> Result<Self> {
        let mut book = Self::empty(dir, password);
        book.save(Contents {
            words_saved,
            ..Contents::default()
        })?;
        Ok(book)
    }

    /// The saved records. A damaged file is set aside rather than deleted:
    /// the wallet's money is in another file and must stay within reach.
    pub fn open(dir: &Path, password: &str) -> Result<Self> {
        let mut book = Self::empty(dir, password);
        let sealed = match std::fs::read(&book.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(book),
            Err(e) => {
                eprintln!("[scruple] couldn't read the records: {e}");
                return Err(Problem::Storage);
            }
        };
        match open_sealed(&book.key, &sealed) {
            Some(contents) => book.contents = contents,
            None => {
                let aside = book.path.with_file_name(format!(
                    "records.damaged-{}",
                    crate::outbox_queue::now_secs()
                ));
                eprintln!("[scruple] the records are damaged, starting new ones");
                std::fs::rename(&book.path, aside).map_err(|_| Problem::Storage)?;
            }
        }
        Ok(book)
    }

    fn empty(dir: &Path, password: &str) -> Self {
        let seed = Zeroizing::new([b"satori-scruple-records-v1:", password.as_bytes()].concat());
        Self {
            path: dir.join(Self::FILE),
            key: Zeroizing::new(blake3_hash(&seed)),
            contents: Contents::default(),
        }
    }

    pub fn all(&self) -> &[Record] {
        &self.contents.records
    }

    pub fn get(&self, id: &str) -> Option<&Record> {
        self.all().iter().find(|r| r.id == id)
    }

    /// Whether a received zap, or the money in it, was dealt with before.
    pub fn was_handled(&self, zap: &str, note: &str) -> bool {
        let (zap, note) = (mark_of(zap), mark_of(note));
        self.contents
            .handled
            .iter()
            .any(|(z, n)| *z == zap || *n == note)
    }

    pub fn words_saved(&self) -> bool {
        self.contents.words_saved
    }

    pub fn set_words_saved(&mut self) -> Result<()> {
        let mut next = self.contents.clone();
        next.words_saved = true;
        self.save(next)
    }

    /// Adds or replaces a record. Fails if it can't be saved, so no money
    /// moves without one.
    pub fn put(&mut self, record: Record) -> Result<()> {
        let mut next = self.contents.clone();
        next.records.retain(|r| r.id != record.id);
        next.records.push(record);
        next.records
            .sort_by_key(|r| std::cmp::Reverse(r.created_at));
        self.save(next)
    }

    /// Puts a record in the place of another, in one step.
    pub fn replace(&mut self, old: &str, record: Record) -> Result<()> {
        let mut next = self.contents.clone();
        next.records.retain(|r| r.id != old && r.id != record.id);
        next.records.push(record);
        next.records
            .sort_by_key(|r| std::cmp::Reverse(r.created_at));
        self.save(next)
    }

    /// Changes a record that may have gone meanwhile.
    pub fn edit(&mut self, id: &str, change: impl FnOnce(&mut Record)) -> Result<()> {
        let Some(mut record) = self.get(id).cloned() else {
            return Ok(());
        };
        change(&mut record);
        self.put(record)
    }

    pub fn remove(&mut self, id: &str) -> Result<()> {
        let mut next = self.contents.clone();
        next.records.retain(|r| r.id != id);
        self.save(next)
    }

    /// How many finished records there are. At the limit, older ones were
    /// dropped on purpose.
    pub fn is_full(&self) -> bool {
        self.all().iter().filter(|r| !r.is_pending()).count() >= Self::MAX_FINISHED
    }

    fn save(&mut self, mut next: Contents) -> Result<()> {
        let mut finished = 0;
        let handled = &mut next.handled;
        next.records.retain(|r| {
            let stays = r.is_pending() || r.token.is_some() || {
                finished += 1;
                finished <= Self::MAX_FINISHED
            };
            if !stays && let Some(note) = &r.note {
                handled.push((mark_of(&r.id), mark_of(note)));
            }
            stays
        });
        let extra = handled.len().saturating_sub(Self::MAX_HANDLED);
        handled.drain(..extra);
        let sealed = seal(&self.key, &next).ok_or(Problem::Storage)?;
        write_private(&self.path, &sealed).map_err(|e| {
            eprintln!("[scruple] couldn't save the records: {e}");
            Problem::Storage
        })?;
        self.contents = next;
        Ok(())
    }
}

fn seal(key: &[u8; 32], contents: &Contents) -> Option<Vec<u8>> {
    let plain = Zeroizing::new(serde_json::to_vec(contents).ok()?);
    let nonce: [u8; 12] = rand::random();
    let sealed = ChaCha20Poly1305::new(Key::from_slice(key))
        .encrypt(Nonce::from_slice(&nonce), plain.as_slice())
        .ok()?;
    Some([nonce.as_slice(), &sealed].concat())
}

fn open_sealed(key: &[u8; 32], bytes: &[u8]) -> Option<Contents> {
    let (nonce, sealed) = bytes.split_at_checked(12)?;
    let plain = ChaCha20Poly1305::new(Key::from_slice(key))
        .decrypt(Nonce::from_slice(nonce), sealed)
        .ok()?;
    serde_json::from_slice(&Zeroizing::new(plain)).ok()
}

/// Replaces a file only this user can read, and waits until it's on disk.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{:016x}", rand::random::<u64>()));
    let write = || {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        // The new name has to survive a power cut too.
        match path.parent() {
            Some(dir) => std::fs::File::open(dir)?.sync_all(),
            None => Ok(()),
        }
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("satori-book-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record(id: &str, at: u64, status: RecordStatus) -> Record {
        Record {
            status,
            ..Record::new(id.into(), RecordKind::TokenSent, 10, at)
        }
    }

    #[test]
    fn records_come_back_and_are_unreadable_without_the_password() {
        let dir = dir("back");
        let mut book = Book::create(&dir, "secret", false).unwrap();
        let mut token = record("a", 1, RecordStatus::Pending);
        token.token = Some("scashAmoney".into());
        book.put(token).unwrap();
        book.put(record("b", 2, RecordStatus::Done)).unwrap();
        book.set_words_saved().unwrap();

        let again = Book::open(&dir, "secret").unwrap();
        let ids: Vec<_> = again.all().iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["b", "a"], "newest first");
        assert_eq!(
            again.get("a").unwrap().token.as_deref(),
            Some("scashAmoney")
        );
        assert!(again.words_saved());

        let bytes = std::fs::read(dir.join(Book::FILE)).unwrap();
        assert!(!bytes.windows(5).any(|w| w == b"scash"));
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.join(Book::FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!format!("{:?}", again.all()).contains("scashAmoney"));
    }

    #[test]
    fn damaged_records_are_set_aside_not_deleted() {
        let dir = dir("damaged");
        std::fs::write(dir.join(Book::FILE), b"garbage, and long enough").unwrap();
        assert!(Book::open(&dir, "secret").unwrap().all().is_empty());
        let kept = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("records.damaged-")
            });
        assert!(kept);
    }

    #[test]
    fn a_dropped_zap_is_still_known() {
        let dir = dir("handled");
        let mut book = Book::create(&dir, "secret", true).unwrap();
        let zap = |i: usize| format!("zap:{}", format!("{i:04x}").repeat(16));
        let note = |i: usize| format!("{i:04x}").repeat(16);
        let mut next = book.contents.clone();
        for i in 1..=Book::MAX_FINISHED {
            next.records
                .push(record(&zap(i), 1_000, RecordStatus::Done));
        }
        book.save(next).unwrap();
        // Older than all of them, so its record goes at once.
        let mut old = record(&zap(9_000), 1, RecordStatus::Failed);
        old.note = Some(note(9_000));
        book.put(old).unwrap();
        let book = Book::open(&dir, "secret").unwrap();
        assert!(book.get(&zap(9_000)).is_none());
        assert!(book.was_handled(&zap(9_000), &note(1)));
        assert!(book.was_handled(&zap(1), &note(9_000)), "the same money");
        assert!(!book.was_handled(&zap(1), &note(1)));
    }

    #[test]
    fn only_finished_records_are_dropped() {
        let dir = dir("limit");
        let mut book = Book::create(&dir, "secret", true).unwrap();
        let mut held = record("held", 0, RecordStatus::Done);
        held.token = Some("scashA".into());
        let mut records = vec![held, record("open", 0, RecordStatus::Pending)];
        for i in 0..Book::MAX_FINISHED as u64 {
            records.push(record(&format!("done{i}"), i + 10, RecordStatus::Done));
        }
        book.contents.records = records;
        assert!(book.is_full());
        book.put(record("new", 9_999, RecordStatus::Done)).unwrap();
        assert!(book.get("open").is_some() && book.get("held").is_some());
        assert!(book.get("new").is_some());
        assert!(book.get("done0").is_none(), "the oldest finished one goes");
        assert!(book.get("done1").is_some());
    }

    #[test]
    fn a_failed_save_changes_nothing() {
        let dir = dir("failed");
        let mut book = Book::create(&dir, "secret", true).unwrap();
        book.put(record("a", 1, RecordStatus::Done)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let failed = book.put(record("b", 2, RecordStatus::Done));
        assert_eq!(failed, Err(Problem::Storage));
        assert!(book.get("b").is_none());
    }
}
