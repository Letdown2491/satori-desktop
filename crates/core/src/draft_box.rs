//! One account's drafts on this computer, and the rules for merging them
//! with the synced NIP-37 wraps (D127). No network and no signer here:
//! `manager/drafts.rs` drives it.
//!
//! The file is the truth and also the retry queue. Draft wraps never ride
//! the outbox, which resends blindly: a late resend could land on top of
//! a newer edit from another device. An unsynced draft stays `dirty`
//! instead, and every retry looks at the relays again first.
//!
//! Callers hold a HANDLE, not the wrap's `d`. A conflict moves the local
//! edit to a new `d` and the handle goes with it, so an open composer
//! keeps saving to its own text.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::nip::nip37::{self, Inner, Opened};

/// Ids of drafts imported from the old NIP-78 list. They derive from the
/// entry, so two devices importing it agree, and either may be first.
const IMPORT_PREFIX: &str = "n78-";

/// A wrap as a relay returned it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Wrap {
    /// The wrap event's id.
    pub event: String,
    pub at: u64,
    /// Its `k` tag.
    pub kind: Option<u16>,
    /// The encrypted content. Blank means deleted.
    pub cipher: String,
}

impl Wrap {
    fn blank(&self) -> bool {
        self.cipher.trim().is_empty()
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Record {
    handle: u64,
    /// Last change, for sorting.
    at: u64,
    /// `None` until decrypted.
    inner: Option<Inner>,
    /// Waiting to be decrypted.
    #[serde(default)]
    locked: Option<Wrap>,
    /// The wrap event this copy is based on, and its created_at.
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    base_at: u64,
    /// Signed wraps that may have reached a relay. Written to disk before
    /// sending, so after a crash our own wrap isn't taken for a conflict.
    #[serde(default)]
    pending: BTreeSet<String>,
    #[serde(default)]
    dirty: bool,
    #[serde(default)]
    deleted: bool,
    /// Imported and not edited since: whatever is synced wins.
    #[serde(default)]
    seed: bool,
    /// Bumped per local change.
    #[serde(default)]
    edit: u64,
}

impl Record {
    fn new(inner: Option<Inner>, at: u64) -> Self {
        Self {
            handle: new_handle(),
            at,
            inner,
            locked: None,
            base: None,
            base_at: 0,
            pending: BTreeSet::new(),
            dirty: false,
            deleted: false,
            seed: false,
            edit: 0,
        }
    }

    fn remote(wrap: Wrap) -> Self {
        Self {
            base: Some(wrap.event.clone()),
            base_at: wrap.at,
            at: wrap.at,
            locked: Some(wrap.clone()),
            ..Self::new(None, wrap.at)
        }
    }

    fn unsynced(&self) -> bool {
        self.dirty || self.deleted
    }
}

/// A draft as lists show it.
#[derive(Debug, Clone, PartialEq)]
pub struct DraftRow {
    pub handle: u64,
    pub at: u64,
    /// Known without decrypting, when the wrap says.
    pub kind: Option<u16>,
    /// `None` until decrypted.
    pub inner: Option<Inner>,
    pub synced: bool,
}

/// One change to publish, as it was when the work began.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: String,
    handle: u64,
    edit: u64,
    /// `None` deletes: a blank wrap.
    pub inner: Option<Inner>,
    /// The wrap's `k` tag.
    pub kind: u16,
    /// The wrap must be newer than this.
    pub after: u64,
    /// A wrap may already exist: look at the relays before replacing it.
    pub check: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DraftBox {
    #[serde(default)]
    records: BTreeMap<String, Record>,
    /// Old-list entries already dealt with: never imported again, or a
    /// draft since deleted or posted would come back.
    #[serde(default)]
    imported: BTreeSet<String>,
    /// The old list event last imported.
    #[serde(default)]
    pub legacy: Option<String>,
    /// The private relay list (kind 10013) last decrypted: its event id
    /// and relays. Saves a signer round trip per login.
    #[serde(default)]
    pub private: Option<(String, Vec<String>)>,
}

fn new_handle() -> u64 {
    rand::random()
}

impl DraftBox {
    /// Newest first.
    pub fn rows(&self) -> Vec<DraftRow> {
        let mut rows: Vec<DraftRow> = self
            .records
            .values()
            .filter(|r| !r.deleted)
            .map(|r| DraftRow {
                handle: r.handle,
                at: r.at,
                kind: match (&r.inner, &r.locked) {
                    (Some(inner), _) => Some(inner.kind),
                    (None, locked) => locked.as_ref().and_then(|w| w.kind),
                },
                inner: r.inner.clone(),
                synced: !r.unsynced(),
            })
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.at));
        rows
    }

    /// Changes no relay has accepted yet.
    pub fn unsynced(&self) -> usize {
        self.records.values().filter(|r| r.unsynced()).count()
    }

    pub fn ids(&self) -> Vec<String> {
        self.records.keys().cloned().collect()
    }

    fn by_handle(&mut self, handle: u64) -> Option<(String, &mut Record)> {
        self.records
            .iter_mut()
            .find(|(_, r)| r.handle == handle)
            .map(|(id, r)| (id.clone(), r))
    }

    /// Save a draft. A handle whose draft is gone, or was replaced by a
    /// newer synced version, starts a separate draft: the text is kept
    /// and nothing is overwritten. Returns the handle to use from here.
    pub fn put(&mut self, handle: Option<u64>, inner: Inner, now: u64) -> u64 {
        if let Some((_, r)) = handle.and_then(|h| self.by_handle(h))
            && !r.deleted
            && r.locked.is_none()
        {
            if r.inner.as_ref() != Some(&inner) {
                r.inner = Some(inner);
                r.at = now;
                r.dirty = true;
                r.seed = false;
                r.edit += 1;
            }
            return r.handle;
        }
        let record = Record {
            dirty: true,
            ..Record::new(Some(inner), now)
        };
        let handle = record.handle;
        self.records.insert(nip37::new_id(), record);
        handle
    }

    /// Delete a draft. One that never left this computer just goes.
    /// Returns whether anything changed.
    pub fn remove(&mut self, handle: u64) -> bool {
        let Some((id, r)) = self.by_handle(handle) else {
            return false;
        };
        if r.base.is_none() && r.pending.is_empty() && !id.starts_with(IMPORT_PREFIX) {
            self.records.remove(&id);
            return true;
        }
        let changed = !r.deleted;
        r.deleted = true;
        r.dirty = false;
        r.seed = false;
        r.edit += 1;
        changed
    }

    /// Merge the newest wrap found for a draft.
    pub fn merge(&mut self, id: &str, wrap: Wrap) {
        if id.starts_with(IMPORT_PREFIX) {
            self.imported.insert(id.to_string());
        }
        let Some(r) = self.records.get_mut(id) else {
            if !wrap.blank() {
                self.records.insert(id.to_string(), Record::remote(wrap));
            }
            return;
        };
        if r.pending.contains(&wrap.event) && wrap.at >= r.base_at {
            // Ours, and it landed. A later edit is still dirty.
            r.base = Some(wrap.event);
            r.base_at = wrap.at;
            return;
        }
        // Already known, or a relay that is behind. (Two wraps in the
        // same second: the lower id wins, NIP-01.)
        let newer = match &r.base {
            Some(base) => wrap.at > r.base_at || (wrap.at == r.base_at && wrap.event < *base),
            None => true,
        };
        if !newer || r.base.as_ref() == Some(&wrap.event) {
            return;
        }
        if r.dirty && !r.seed {
            if wrap.blank() {
                // Deleted elsewhere, edited here: the edit wins.
                r.base = Some(wrap.event);
                r.base_at = wrap.at;
                return;
            }
            // Edited in both places: keep both. Ours takes a new id and
            // keeps its handle.
            let mut mine = self
                .records
                .insert(id.to_string(), Record::remote(wrap))
                .expect("just found");
            mine.base = None;
            mine.base_at = 0;
            mine.pending.clear();
            mine.edit += 1;
            self.records.insert(nip37::new_id(), mine);
        } else if wrap.blank() {
            self.records.remove(id);
        } else {
            // Unchanged here, or deleted here but edited elsewhere.
            self.records.insert(id.to_string(), Record::remote(wrap));
        }
    }

    /// A NIP-09 delete for a draft (Dark Wisp sends one). It covers
    /// versions up to its own time; a local edit is kept, and publishes
    /// after it.
    pub fn merge_deletion(&mut self, id: &str, at: u64) {
        let Some(r) = self.records.get_mut(id) else {
            return;
        };
        if r.dirty && !r.seed {
            r.base_at = r.base_at.max(at);
        } else if r.base_at <= at {
            if id.starts_with(IMPORT_PREFIX) {
                self.imported.insert(id.to_string());
            }
            self.records.remove(id);
        }
    }

    /// Wraps still to decrypt, newest first.
    pub fn locked(&self) -> Vec<(u64, Wrap)> {
        let mut out: Vec<(u64, Wrap)> = self
            .records
            .values()
            .filter(|r| !r.deleted)
            .filter_map(|r| Some((r.handle, r.locked.clone()?)))
            .collect();
        out.sort_by_key(|(_, w)| std::cmp::Reverse(w.at));
        out
    }

    /// A wrap was decrypted. Ignored if the draft has moved on since.
    pub fn unlock(&mut self, handle: u64, event: &str, opened: Opened) {
        let Some((id, r)) = self.by_handle(handle) else {
            return;
        };
        if r.locked.as_ref().is_none_or(|w| w.event != event) {
            return;
        }
        match opened {
            Opened::Draft(inner) => {
                r.inner = Some(inner);
                r.locked = None;
            }
            Opened::Deleted => {
                self.records.remove(&id);
            }
        }
    }

    /// The next change to publish, skipping the ids in `done`.
    pub fn next_job(&self, done: &BTreeSet<String>) -> Option<Job> {
        let id = self
            .records
            .iter()
            .find(|(id, r)| r.unsynced() && !done.contains(*id))?
            .0;
        self.job(id)
    }

    /// The change waiting on this id, if there still is one.
    pub fn job(&self, id: &str) -> Option<Job> {
        let r = self.records.get(id).filter(|r| r.unsynced())?;
        let inner = if r.deleted { None } else { r.inner.clone() };
        if inner.is_none() && !r.deleted {
            return None;
        }
        let kind = match (&r.inner, &r.locked) {
            (Some(inner), _) => inner.kind,
            (None, locked) => locked.as_ref().and_then(|w| w.kind).unwrap_or(1),
        };
        Some(Job {
            id: id.to_string(),
            handle: r.handle,
            edit: r.edit,
            inner,
            kind,
            after: r.base_at,
            check: r.base.is_some() || !r.pending.is_empty() || id.starts_with(IMPORT_PREFIX),
        })
    }

    /// Note a signed wrap before it is sent. False when the draft changed
    /// while the signer worked: don't send it. Save to disk before
    /// sending.
    pub fn begin(&mut self, job: &Job, event: &str) -> bool {
        match self.records.get_mut(&job.id) {
            Some(r) if r.handle == job.handle && r.edit == job.edit && r.unsynced() => {
                r.pending.insert(event.to_string());
                true
            }
            _ => false,
        }
    }

    /// A relay accepted the wrap. An edit made meanwhile stays dirty.
    pub fn finish(&mut self, job: &Job, event: &str, at: u64) {
        let Some(r) = self.records.get_mut(&job.id) else {
            return;
        };
        if r.handle != job.handle {
            return;
        }
        if r.edit == job.edit && r.deleted {
            self.records.remove(&job.id);
            return;
        }
        if at >= r.base_at {
            r.base = Some(event.to_string());
            r.base_at = at;
        }
        r.pending.clear();
        if r.edit == job.edit {
            r.dirty = false;
            r.seed = false;
        }
    }

    /// Import one old NIP-78 entry, once. `key` identifies the entry.
    pub fn import(&mut self, key: &str, inner: Inner, at: u64) {
        let id = format!("{IMPORT_PREFIX}{key}");
        if !self.imported.insert(id.clone()) || self.records.contains_key(&id) {
            return;
        }
        let record = Record {
            dirty: true,
            seed: true,
            ..Record::new(Some(inner), at)
        };
        self.records.insert(id, record);
    }
}

// --- the file --------------------------------------------------------------

/// Where an account's drafts live. One file each, so signing in to
/// another account, or one damaged file, can't touch the rest.
pub fn path(me: &str) -> PathBuf {
    crate::config::state_file(&format!("drafts-{me}.json"))
}

/// Read the file (`load_kept`'s rules). On an error, nothing may be
/// written over it.
pub fn load(path: &Path) -> std::io::Result<DraftBox> {
    crate::sidecar::load_kept(path)
}

/// Write the file: atomic, flushed, readable by this user only.
pub fn save(path: &Path, drafts: &DraftBox) -> std::io::Result<()> {
    let body = serde_json::to_vec(drafts).map_err(std::io::Error::other)?;
    crate::sidecar::try_write_atomic(path, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(text: &str) -> Inner {
        Inner {
            kind: 1,
            content: text.into(),
            tags: Vec::new(),
        }
    }

    fn wrap(event: &str, at: u64, cipher: &str) -> Wrap {
        Wrap {
            event: event.into(),
            at,
            kind: Some(1),
            cipher: cipher.into(),
        }
    }

    fn texts(b: &DraftBox) -> Vec<String> {
        b.rows()
            .into_iter()
            .map(|r| r.inner.map_or("locked".into(), |i| i.content))
            .collect()
    }

    /// A draft both sides have: id "d", wrap "w1" at 10.
    fn synced(text: &str) -> (DraftBox, u64) {
        let mut b = DraftBox::default();
        b.merge("d", wrap("w1", 10, "c"));
        assert_eq!(texts(&b), ["locked"]);
        let handle = b.rows()[0].handle;
        b.unlock(handle, "w1", Opened::Draft(note(text)));
        assert_eq!(b.unsynced(), 0);
        (b, handle)
    }

    fn publish(b: &mut DraftBox, event: &str, at: u64) {
        let job = b.next_job(&BTreeSet::new()).unwrap();
        assert!(b.begin(&job, event));
        b.finish(&job, event, at);
    }

    #[test]
    fn unchanged_takes_the_newer_wrap() {
        let (mut b, handle) = synced("old");
        // A relay that is behind changes nothing.
        b.merge("d", wrap("w0", 5, "c"));
        b.merge("d", wrap("w0", 5, ""));
        assert_eq!(texts(&b), ["old"]);
        b.merge("d", wrap("w2", 20, "c"));
        assert_eq!(texts(&b), ["locked"]);
        // A composer still holding the old version saves beside it.
        let new = b.put(Some(handle), note("typed"), 30);
        assert_ne!(new, handle);
        assert_eq!(texts(&b), ["typed", "locked"]);
        // Deleted elsewhere.
        b.merge("d", wrap("w3", 30, ""));
        assert_eq!(texts(&b), ["typed"]);
    }

    #[test]
    fn a_save_without_changes_publishes_nothing() {
        let (mut b, handle) = synced("same");
        assert_eq!(b.put(Some(handle), note("same"), 99), handle);
        assert_eq!(b.unsynced(), 0);
        assert_eq!(b.rows()[0].at, 10);
    }

    #[test]
    fn both_edited_keeps_both_and_the_handle_follows_ours() {
        let (mut b, handle) = synced("old");
        b.put(Some(handle), note("mine"), 30);
        b.merge("d", wrap("w2", 20, "c"));
        assert_eq!(texts(&b), ["mine", "locked"]);
        // The open composer keeps writing to its own copy.
        assert_eq!(b.put(Some(handle), note("mine 2"), 31), handle);
        assert_eq!(texts(&b), ["mine 2", "locked"]);
        let job = b.next_job(&BTreeSet::new()).unwrap();
        assert!(job.id != "d" && !job.check);
        // Nothing is waiting to go over the other device's version.
        assert!(b.job("d").is_none());
    }

    #[test]
    fn an_edit_outlives_a_delete_elsewhere() {
        let (mut b, handle) = synced("old");
        b.put(Some(handle), note("mine"), 30);
        b.merge("d", wrap("w2", 20, ""));
        b.merge_deletion("d", 25);
        assert_eq!(texts(&b), ["mine"]);
        let job = b.job("d").unwrap();
        assert!(job.check && job.after == 25);
    }

    #[test]
    fn a_delete_here_loses_to_an_edit_elsewhere() {
        let (mut b, handle) = synced("old");
        assert!(b.remove(handle));
        assert!(!b.remove(handle));
        assert!(texts(&b).is_empty());
        // Saving to a deleted draft starts a new one.
        assert_eq!(b.unsynced(), 1);
        b.merge("d", wrap("w2", 20, "c"));
        assert_eq!(texts(&b), ["locked"]);
        assert_eq!(b.unsynced(), 0);
    }

    #[test]
    fn deletes_publish_blank_and_then_go() {
        let (mut b, handle) = synced("old");
        b.remove(handle);
        let job = b.job("d").unwrap();
        assert_eq!((job.inner.as_ref(), job.kind, job.check), (None, 1, true));
        publish(&mut b, "w2", 20);
        assert_eq!((b.unsynced(), b.ids().len()), (0, 0));
        // Never published: gone at once.
        let h = b.put(None, note("x"), 1);
        assert!(b.remove(h));
        assert!(b.ids().is_empty());
    }

    #[test]
    fn nip09_deletes_cover_older_versions_only() {
        let (mut b, _) = synced("old");
        b.merge_deletion("d", 9);
        assert_eq!(texts(&b), ["old"]);
        b.merge_deletion("d", 10);
        assert!(texts(&b).is_empty());
    }

    #[test]
    fn dark_wisp_deletes_remove_the_draft_once_decrypted() {
        let (mut b, handle) = synced("old");
        b.merge("d", wrap("w2", 20, "encrypted empty string"));
        let (locked, w) = b.locked().remove(0);
        assert_ne!(locked, handle);
        // A stale decrypt does nothing.
        b.unlock(locked, "w1", Opened::Draft(note("stale")));
        assert_eq!(texts(&b), ["locked"]);
        b.unlock(locked, &w.event, Opened::Deleted);
        assert!(b.ids().is_empty());
    }

    #[test]
    fn an_edit_during_a_publish_stays_unsynced() {
        let mut b = DraftBox::default();
        let h = b.put(None, note("one"), 1);
        let job = b.next_job(&BTreeSet::new()).unwrap();
        // Changed while signing: the signed wrap is not sent.
        b.put(Some(h), note("two"), 2);
        assert!(!b.begin(&job, "w1"));
        // Changed while sending: it landed, and the edit is still owed.
        let job = b.job(&job.id).unwrap();
        assert!(b.begin(&job, "w2"));
        b.put(Some(h), note("three"), 3);
        b.finish(&job, "w2", 10);
        let next = b.job(&job.id).unwrap();
        assert_eq!(next.inner, Some(note("three")));
        assert_eq!(next.after, 10);
        publish(&mut b, "w3", 11);
        assert_eq!(b.unsynced(), 0);
        // Deleted while sending: the delete is still owed.
        b.put(Some(h), note("four"), 4);
        let job = b.job(&job.id).unwrap();
        assert!(b.begin(&job, "w4"));
        b.remove(h);
        b.finish(&job, "w4", 12);
        assert_eq!(b.job(&job.id).unwrap().inner, None);
    }

    /// A crash after sending, or failed tries that landed after all: our
    /// own wraps are never a conflict.
    #[test]
    fn our_own_wraps_are_not_conflicts() {
        let mut b = DraftBox::default();
        let h = b.put(None, note("one"), 1);
        let job = b.next_job(&BTreeSet::new()).unwrap();
        assert!(b.begin(&job, "w1") && b.begin(&job, "w2"));
        let mut b: DraftBox = serde_json::from_slice(&serde_json::to_vec(&b).unwrap()).unwrap();
        for (event, at) in [("w2", 11), ("w1", 10), ("w2", 11)] {
            b.merge(&job.id, wrap(event, at, "c"));
        }
        assert_eq!(texts(&b), ["one"]);
        assert_eq!(b.job(&job.id).unwrap().after, 11);
        assert_eq!(b.put(Some(h), note("one"), 2), h);
    }

    #[test]
    fn imports_happen_once() {
        let mut b = DraftBox::default();
        b.import("k", note("old"), 5);
        b.import("k", note("old"), 5);
        assert_eq!(texts(&b), ["old"]);
        // Another device may have imported it already: look first, and
        // take its version, not a second copy.
        assert!(b.next_job(&BTreeSet::new()).unwrap().check);
        b.merge("n78-k", wrap("w1", 10, "c"));
        assert_eq!(texts(&b), ["locked"]);
        let h = b.rows()[0].handle;
        b.remove(h);
        publish(&mut b, "w2", 20);
        b.import("k", note("old"), 5);
        assert!(b.ids().is_empty());
        // Imported and deleted elsewhere before this device ever looked.
        let mut fresh = DraftBox::default();
        fresh.merge("n78-k", wrap("w2", 20, ""));
        fresh.import("k", note("old"), 5);
        assert!(fresh.ids().is_empty());
    }

    #[test]
    fn a_damaged_file_is_kept_and_never_overwritten() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("satori-drafts-{:016x}", new_handle()));
        let path = dir.join("drafts-me.json");
        assert!(load(&path).unwrap().ids().is_empty());
        let mut b = DraftBox::default();
        b.put(None, note("kept"), 1);
        save(&path, &b).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(texts(&load(&path).unwrap()), ["kept"]);

        std::fs::write(&path, "{ half a fi").unwrap();
        assert!(load(&path).unwrap().ids().is_empty());
        assert!(!path.exists());
        let kept = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
        assert_eq!(std::fs::read(kept.path()).unwrap(), b"{ half a fi");
        // Unreadable (a directory here) is an error, not an empty box.
        std::fs::create_dir(&path).unwrap();
        assert!(load(&path).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
