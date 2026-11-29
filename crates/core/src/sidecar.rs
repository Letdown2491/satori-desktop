//! The D33 bounded-JSON sidecar kernel — the one home for the plumbing
//! every sidecar (seen, seen_event, hints, deletions) had copy-pasted:
//! the 0600 temp-sibling write, the park_timeout flusher thread, and
//! the bounded relay-list LRU with its relay screen. The audit's
//! third-drifting-copy rule: the copies had already drifted once
//! (deletions serializes outside its lock; the other three didn't), so
//! the invariant lives here and each sidecar keeps only its OWN
//! semantics (keying, caps, what its values mean).
//!
//! What the kernel does NOT own: the empty/absent-value policy per
//! sidecar, deletions' newest-by-time hydrate (its values are times,
//! not recency lists — and its serialize-outside-lock stays: that
//! mutex gates every is_deleted render lookup).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::config;
use crate::outbox;

/// Flush cadence (the D33 discipline's 10s debounce, all sidecars).
pub(crate) const FLUSH_SECS: u64 = 10;

/// Write `body` to `path` via a temp sibling + rename, 0600 — the
/// state-file discipline: never rewrite in place (a crash mid-write
/// left an EMPTY session.json, i.e. a silent sign-out; review Nov 27
/// 2026), never follow a planted link. A failed open or write removes
/// the temp and leaves the previous file intact.
pub(crate) fn write_atomic(path: PathBuf, body: &str) {
    let _ = try_write_atomic(&path, body.as_bytes());
}

/// `write_atomic` with the error kept (callers that report it: the
/// session save). The temp is fsync'd before the rename, so the swap
/// never exposes a name pointing at unflushed bytes.
pub fn try_write_atomic(path: &std::path::Path, body: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp-{}-{nanos}", std::process::id()));
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    let result = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(body)?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Read a file whose contents can't be fetched again (drafts, queued
/// posts). Missing is empty. A damaged one is moved aside and kept; if it
/// can't be read or moved, that is an error and nothing may be written
/// over it. The log gets the line number, never the contents.
pub(crate) fn load_kept<T: Default + serde::de::DeserializeOwned>(
    path: &std::path::Path,
) -> std::io::Result<T> {
    let body = match std::fs::read(path) {
        Ok(body) => body,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e),
    };
    match serde_json::from_slice(&body) {
        Ok(value) => Ok(value),
        Err(e) => {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            let aside = path.with_extension(format!("damaged-{}-{nanos}", std::process::id()));
            std::fs::rename(path, &aside)?;
            eprintln!(
                "[core] saved file damaged (line {}), kept as {}",
                e.line(),
                aside.display()
            );
            Ok(T::default())
        }
    }
}

/// The disk side of a list of posts waiting to go out (the outbox queue
/// and scheduled posts): `load_kept` and `try_write_atomic`, plus what
/// two writers need (D130).
pub(crate) struct PostFile {
    file: &'static str,
    pub(crate) dirty: AtomicBool,
    /// The file was there but couldn't be read: don't replace it.
    blocked: AtomicBool,
    /// One write at a time, so an older snapshot never lands last.
    writing: parking_lot::Mutex<()>,
}

impl PostFile {
    pub(crate) const fn new(file: &'static str) -> Self {
        Self {
            file,
            dirty: AtomicBool::new(false),
            blocked: AtomicBool::new(false),
            writing: parking_lot::Mutex::new(()),
        }
    }

    pub(crate) fn load<T: Default + serde::de::DeserializeOwned>(&self) -> T {
        let res = load_kept(&config::state_file(self.file));
        self.blocked.store(res.is_err(), Ordering::SeqCst);
        res.unwrap_or_else(|e| {
            eprintln!(
                "[core] {}: can't be read ({}), left alone",
                self.file,
                e.kind()
            );
            T::default()
        })
    }

    /// `snapshot` runs after `dirty` is cleared, so a change made during
    /// the write is saved by the next one. A failed write stays dirty.
    pub(crate) fn save<T: serde::Serialize>(
        &self,
        snapshot: impl FnOnce() -> T,
    ) -> std::io::Result<()> {
        if self.blocked.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("the saved file can't be read"));
        }
        let _writing = self.writing.lock();
        self.dirty.store(false, Ordering::SeqCst);
        let res = serde_json::to_vec(&snapshot())
            .map_err(std::io::Error::other)
            .and_then(|body| try_write_atomic(&config::state_file(self.file), &body));
        if let Err(e) = &res {
            self.dirty.store(true, Ordering::SeqCst);
            eprintln!("[core] {}: not saved ({})", self.file, e.kind());
        }
        res
    }
}

/// The flusher thread: park_timeout wakeups scanning the module's dirty
/// flag — no runtime dependency, no timer churn (a missed window just
/// rides the next wake; the data is a learned cache, at most FLUSH_SECS
/// stale on exit). One thread per sidecar, named for the census.
pub(crate) fn spawn_flusher(thread_name: &str, dirty: &'static AtomicBool, write: fn()) {
    std::thread::Builder::new()
        .name(thread_name.into())
        .spawn(move || {
            loop {
                std::thread::park_timeout(std::time::Duration::from_secs(FLUSH_SECS));
                if dirty.swap(false, Ordering::Relaxed) {
                    write();
                }
            }
        })
        .ok();
}

/// A relay sidecar's url screen (all of them share it): non-routable
/// urls never persist — a persisted hint must never teach the client a
/// loopback/LAN relay, even once (outbox::routable_relay is the same
/// screen routed queries pass) — and indexers never record: they're
/// queried on every fetch anyway, so recording them would only crowd
/// out the interesting niche relays under the cap. Yields the
/// normalized relay key when the url passes.
pub(crate) fn screen_relay(url: &str) -> Option<String> {
    let key = outbox::relay_key(url);
    (outbox::routable_relay(&key) && !indexer_keys().contains(&key)).then_some(key)
}

/// The indexer keys, parsed once (the screen runs on every ingested
/// event; re-lowercasing five constants per event was the audit's
/// arithmetic waste).
fn indexer_keys() -> &'static std::collections::HashSet<String> {
    static KEYS: std::sync::OnceLock<std::collections::HashSet<String>> =
        std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        crate::pool::INDEXERS
            .iter()
            .map(|i| outbox::relay_key(i))
            .collect()
    })
}

/// Read a persisted relay map (key → relay list) as insertion-ordered
/// pairs; a missing or corrupt file hydrates to nothing.
pub(crate) fn read_relay_pairs(file: &str) -> Vec<(String, Vec<String>)> {
    let Ok(raw) = std::fs::read_to_string(config::state_file(file)) else {
        return Vec::new();
    };
    serde_json::from_str::<HashMap<String, Vec<String>>>(&raw)
        .map(|m| m.into_iter().collect())
        .unwrap_or_default()
}

/// Serialize key → relay-list entries as the sidecar file's body (an
/// object of string arrays). Built under the caller's lock hold, as
/// before; the disk write itself stays outside it.
pub(crate) fn relay_json(entries: impl IntoIterator<Item = (String, Vec<String>)>) -> String {
    let mut out = serde_json::Map::new();
    for (key, relays) in entries {
        out.insert(key, serde_json::to_value(&relays).unwrap_or_default());
    }
    serde_json::Value::Object(out).to_string()
}

/// The bounded LRU every relay-list sidecar shares: key → recency-ordered
/// relay list (most recent LAST, the TS Set's insertion order), `order`
/// holding the keys in use order (front = oldest). Recency policy is the
/// CALLER's per record call — `touch` re-inserts MRU (seen.rs / hints.rs,
/// the TS delete + set), `touch_fifo` never scans (seen_event's audit
/// policy: the consumer doesn't care which capped keys stay, and the
/// per-event O(cap) scan under the mutex was millions of compares per
/// page load). The recency-across-restarts cost of the FIFO variant is a
/// recorded audit watch item.
pub(crate) struct RelayLru {
    pub map: HashMap<String, Vec<String>>,
    pub order: VecDeque<String>,
}

impl RelayLru {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Hydrate from disk pairs: keep each entry's newest tail under the
    /// per-entry cap (TS slice(-cap)), skip empty entries, then drop the
    /// OLDEST keys over the global cap.
    pub fn hydrate(&mut self, pairs: Vec<(String, Vec<String>)>, per: usize, global: usize) {
        for (key, relays) in pairs {
            let tail: Vec<String> = relays.iter().rev().take(per).rev().cloned().collect();
            if !tail.is_empty() {
                self.map.insert(key.clone(), tail);
                self.order.push_back(key);
            }
        }
        self.evict_to(global);
    }

    /// Re-insert the key most-recently-used (TS: delete + set), then
    /// evict over the global cap.
    pub fn touch(&mut self, key: &str, global: usize) {
        self.order.retain(|k| k != key);
        self.order.push_back(key.to_string());
        self.evict_to(global);
    }

    /// The FIFO variant (seen_event's audit policy): a NEW key joins the
    /// back of the order deque; an existing key's position never moves —
    /// no O(cap) scan per ingest.
    pub fn touch_fifo(&mut self, key: &str, global: usize) {
        if !self.map.contains_key(key) {
            self.order.push_back(key.to_string());
        }
        self.evict_to(global);
    }

    /// Push a relay onto an entry's recency-ordered list (most recent
    /// last; a re-seen relay moves to the end), dropping the oldest over
    /// the per-entry cap.
    pub fn push_relay(&mut self, key: &str, relay: String, per: usize) {
        let set = self.map.entry(key.to_string()).or_default();
        set.retain(|x| x != &relay);
        set.push(relay); // most recent last
        while set.len() > per {
            set.remove(0); // drop oldest relay
        }
    }

    /// Evict keys from the FRONT (oldest) until the order deque is at
    /// most `cap` long.
    pub fn evict_to(&mut self, cap: usize) {
        while self.order.len() > cap {
            let old = self.order.pop_front();
            if let Some(old) = old {
                self.map.remove(&old);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state-file discipline: replace in place via rename, 0600, and
    /// no temp siblings left behind (review Nov 27 2026: session.json,
    /// prefs.json and the zap ledger used to truncate-then-write).
    #[test]
    fn write_atomic_replaces_whole_and_cleans_up() {
        use std::os::unix::fs::PermissionsExt;
        let env = crate::test_env::EnvGuard::new("atomic");
        let path = env.dir().join("state.json");
        try_write_atomic(&path, b"{\"a\":1,\"long\":\"xxxxxxxx\"}").unwrap();
        try_write_atomic(&path, b"{\"a\":2}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"a\":2}");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let leftovers = std::fs::read_dir(env.dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .count();
        assert_eq!(leftovers, 0);
        // A write that cannot land (the target is a directory) leaves no
        // temp behind either, and reports the failure.
        let dir_target = env.dir().join("is-a-dir");
        std::fs::create_dir_all(&dir_target).unwrap();
        assert!(try_write_atomic(&dir_target, b"x").is_err());
        let leftovers = std::fs::read_dir(env.dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .count();
        assert_eq!(leftovers, 0);
    }

    /// Damaged posts are set aside, an unreadable file is never replaced,
    /// and a failed save stays due.
    #[test]
    fn a_post_file_never_loses_what_it_cannot_read() {
        let env = crate::test_env::EnvGuard::new("post-file");
        let posts = PostFile::new("posts.json");
        let path = config::state_file("posts.json");
        assert!(posts.load::<Vec<String>>().is_empty());
        posts.save(|| ["kept"]).unwrap();
        assert_eq!(posts.load::<Vec<String>>(), ["kept"]);

        // A parse error that quotes a multi-byte character used to panic.
        let damaged = format!("\"{}", "\u{e9}".repeat(200));
        std::fs::write(&path, &damaged).unwrap();
        assert!(posts.load::<Vec<String>>().is_empty());
        let aside = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| e.file_name().to_string_lossy().contains("damaged-"))
            .unwrap();
        assert_eq!(std::fs::read_to_string(aside.path()).unwrap(), damaged);

        // Unreadable (a directory here).
        std::fs::create_dir(&path).unwrap();
        assert!(posts.load::<Vec<String>>().is_empty());
        assert!(posts.save(|| ["new"]).is_err());
        assert!(path.is_dir());

        // Readable at load, but the write can't land.
        let other = PostFile::new("other.json");
        assert!(other.load::<Vec<String>>().is_empty());
        std::fs::create_dir(config::state_file("other.json")).unwrap();
        assert!(other.save(|| ["new"]).is_err());
        assert!(other.dirty.load(Ordering::SeqCst));
        drop(env);
    }

    /// Kernel semantics the sidecars lean on: hydrate keeps tails and
    /// drops oldest keys; touch re-inserts MRU; touch_fifo never scans
    /// (existing position frozen); push_relay recency-orders and caps.
    #[test]
    fn lru_shapes() {
        let mut lru = RelayLru::new();
        let pairs = vec![
            ("k1".into(), vec!["a".into(), "b".into(), "c".into()]),
            ("k2".into(), vec![]),
            ("k3".into(), vec!["x".into()]),
        ];
        lru.hydrate(pairs, 2, 3);
        // k2 empty: skipped; k1 tail keeps the newest 2.
        assert_eq!(
            lru.map.get("k1").unwrap(),
            &["b".to_string(), "c".to_string()]
        );
        assert_eq!(lru.order, ["k1", "k3"]);

        // MRU touch moves the key to the back.
        lru.touch("k1", 3);
        assert_eq!(lru.order, ["k3", "k1"]);
        // Global cap: the oldest key falls off.
        lru.touch("k4", 2);
        assert!(!lru.map.contains_key("k3"));
        assert_eq!(lru.order, ["k1", "k4"]);

        // FIFO touch: an existing key's position never moves.
        let mut fifo = RelayLru::new();
        fifo.hydrate(vec![("a".into(), vec!["x".into()])], 2, 10);
        fifo.touch_fifo("a", 10);
        assert_eq!(fifo.order, ["a"]);
        fifo.touch_fifo("b", 10);
        assert_eq!(fifo.order, ["a", "b"]);

        // push_relay: re-seen moves to the end, cap drops the oldest.
        lru.push_relay("k4", "r1".into(), 2);
        lru.push_relay("k4", "r2".into(), 2);
        lru.push_relay("k4", "r1".into(), 2);
        assert_eq!(
            lru.map.get("k4").unwrap(),
            &["r2".to_string(), "r1".to_string()]
        );
        lru.push_relay("k4", "r3".into(), 2);
        assert_eq!(
            lru.map.get("k4").unwrap(),
            &["r1".to_string(), "r3".to_string()]
        );
    }

    /// The screen: non-routable and indexer urls never pass; a real url
    /// yields its normalized key.
    #[test]
    fn screen_screens() {
        assert_eq!(screen_relay("ws://127.0.0.1:8080"), None);
        assert_eq!(screen_relay("wss://relay.damus.io/"), None);
        assert_eq!(
            screen_relay("wss://A.example/"),
            Some("wss://a.example".into())
        );
    }
}
