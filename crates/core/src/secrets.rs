//! Secret storage: Secret Service first, 0600 file fallback.
//!
//! Port of the web app's at-rest posture (`src/store.ts` kept the NIP-46
//! transport secret in a 0600 sessions.json): here the Secret Service is the
//! primary store (DESIGN.md D2), and the file fallback preserves the 0600
//! convention for systems without one. The master key never lives here —
//! D17 removed the nsec login door; the `NSEC` slot survives only so the
//! test fixture's local mode can read old session files.
//!
//! Every install keeps its own keyring entries (D139, #123): the user
//! name is the slot plus the data folder's install id, so the Flatpak, a
//! native install and a run with another `XDG_DATA_HOME` never read,
//! replace or delete each other's secrets. Entries from before D139 had
//! no install id and were shared: [`load`] copies them into this
//! install's entry and leaves them in place, because another install may
//! still need them.
//!
//! Server mode (#133, satori-web in a container, D155) skips the keyring
//! entirely: there's no Secret Service there, so every secret goes
//! straight to its 0600 file and no call waits out the keyring deadline.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use crate::config;
use crate::error::{LoginError, Result};
use zeroize::Zeroizing;

// Renamed with the app ID (D12).
const SERVICE: &str = "io.github.Letdown2491.satori";
/// The pre-D12 service string. Read-only, like the shared entries.
const LEGACY_SERVICE: &str = "io.github.Letdown2491.Satori";
/// The file in the data folder that names this install (D139).
const INSTALL_ID_FILE: &str = "install-id";
pub const BUNKER_CLIENT_SECRET: &str = "bunker-client-secret";
/// The NIP-46 pairing secret: the one the pairing URI carried (generated
/// client-side in the nostrconnect flow, taken from the bunker:// URI in
/// the paste flow). Stored so a resumed session's reconnect handshake can
/// carry it back: some signers (kumaOS's panel) require it on EVERY
/// connect, refusing a secretless reconnect from the paired client key
/// ("the connect did not carry the secret the pairing URI carries"). The
/// spec says signers SHOULD ignore replayed old secrets, so carrying it
/// is correct against both lenient (ack) and strict (echo-validate)
/// signers.
pub const BUNKER_PAIRING_SECRET: &str = "bunker-pairing-secret";
pub const NSEC: &str = "nsec";
/// The NWC wallet's connection secret (NIP-47). D20: a separate, revocable
/// wallet credential — NOT identity material (D17 is untouched).
pub const NWC_SECRET: &str = "nwc-connection-secret";

/// The keyring, behind a seam: tests share one in-memory keyring across
/// "installs" (data folders), which the real one can't be in CI.
mod vault {
    #[cfg(not(test))]
    use crate::error::Result;

    #[cfg(not(test))]
    pub fn get(service: &str, user: &str) -> Result<Option<String>> {
        match keyring::Entry::new(service, user)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    #[cfg(not(test))]
    pub fn set(service: &str, user: &str, secret: &str) -> Result<()> {
        Ok(keyring::Entry::new(service, user)?.set_password(secret)?)
    }

    #[cfg(not(test))]
    pub fn delete(service: &str, user: &str) -> Result<()> {
        match keyring::Entry::new(service, user)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    #[cfg(test)]
    pub use mem::{delete, get, set};

    #[cfg(test)]
    pub(super) mod mem {
        use crate::error::{LoginError, Result};
        use parking_lot::Mutex;
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicBool, Ordering};

        static ENTRIES: Mutex<Option<HashMap<(String, String), String>>> = Mutex::new(None);
        /// No Secret Service: every call fails, so the file fallback runs.
        pub static DOWN: AtomicBool = AtomicBool::new(false);

        fn up() -> Result<()> {
            if DOWN.load(Ordering::SeqCst) {
                Err(LoginError::Store("no secret service".into()))
            } else {
                Ok(())
            }
        }

        pub fn get(service: &str, user: &str) -> Result<Option<String>> {
            up()?;
            let map = ENTRIES.lock();
            Ok(map
                .as_ref()
                .and_then(|m| m.get(&(service.into(), user.into())).cloned()))
        }

        pub fn set(service: &str, user: &str, secret: &str) -> Result<()> {
            up()?;
            ENTRIES
                .lock()
                .get_or_insert_with(HashMap::new)
                .insert((service.into(), user.into()), secret.into());
            Ok(())
        }

        pub fn delete(service: &str, user: &str) -> Result<()> {
            up()?;
            if let Some(m) = ENTRIES.lock().as_mut() {
                m.remove(&(service.into(), user.into()));
            }
            Ok(())
        }
    }
}

/// Tests: act as if there is no Secret Service, so the file fallback
/// runs. Returns the previous state.
#[cfg(test)]
pub(crate) fn keyring_down_for_test(down: bool) -> bool {
    vault::mem::DOWN.swap(down, std::sync::atomic::Ordering::SeqCst)
}

/// This install's id: random, kept in the data folder, so it survives
/// updates and restarts and moves with the folder (D139). The AppImage's
/// mount path changes on every run, so nothing path-based about the
/// binary can name an install. If the file can't be written, a hash of
/// the data folder's path stands in: stable while the folder stays put.
pub fn install_id() -> String {
    let dir = config::data_dir();
    let path = dir.join(INSTALL_ID_FILE);
    let read = |p: &std::path::Path| {
        std::fs::read_to_string(p)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    if let Some(id) = read(&path) {
        return id;
    }
    let fresh = format!("{:032x}", rand::random::<u128>());
    let _ = std::fs::create_dir_all(&dir);
    // Written under another name first and then linked, so the file is
    // never seen half written: someone reading it empty would use the
    // path's hash, and lose what they store under it (D188). A link never
    // replaces a file, so two racing on a new folder agree on the winner's
    // id, and a planted link is never followed.
    let tmp = dir.join(format!("{INSTALL_ID_FILE}.{fresh}"));
    let wrote = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| {
            writeln!(f, "{fresh}")?;
            f.sync_all()?;
            std::fs::hard_link(&tmp, &path)
        });
    let _ = std::fs::remove_file(&tmp);
    match wrote {
        Ok(()) => fresh,
        Err(_) => read(&path).unwrap_or_else(|| path_hash(&dir)),
    }
}

/// FNV-1a over the path's bytes, twice with different seeds: stable
/// across Rust versions, unlike std's hasher.
fn path_hash(dir: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let fnv = |seed: u64| {
        dir.as_os_str().as_bytes().iter().fold(seed, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
        })
    };
    format!(
        "{:016x}{:016x}",
        fnv(0xcbf2_9ce4_8422_2325),
        fnv(0x6c62_272e_07bb_0142)
    )
}

static FILES_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Server mode: keep every secret in its 0600 file and never touch the
/// keyring (#133). Call once at startup, before any sign-in; desktop
/// never calls it.
pub fn use_files_only() {
    FILES_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn files_only() -> bool {
    FILES_ONLY.load(std::sync::atomic::Ordering::SeqCst)
}

/// This install's keyring user name for a slot.
fn user(name: &str) -> String {
    format!("{name}:{}", install_id())
}

/// The keyring path can BLOCK for the D-Bus timeout on systems without a
/// Secret Service (niri sessions without gnome-keyring). Every keyring op
/// runs on a blocking thread with a hard 2s deadline; then we fall back.
async fn with_deadline<T: Send + 'static>(
    op: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::task::spawn_blocking(op),
    )
    .await
    {
        Ok(Ok(res)) => res,
        Ok(Err(join)) => Err(LoginError::Store(format!("{join}"))),
        Err(_) => Err(LoginError::Store("secret service timed out".into())),
    }
}

fn fallback_path(name: &str) -> PathBuf {
    config::data_dir().join(format!("{name}.secret"))
}

/// Best-effort store: Secret Service (2s deadline), falling back to a
/// 0600 file.
pub async fn store(name: &str, secret: &str) -> Result<()> {
    // A pending fire-and-forget delete (logout) must not eat this fresh
    // secret: taking a ticket supersedes it (see delete).
    take_ticket(name);
    let name = name.to_string();
    // Zeroized on drop: our copy of the secret never lingers in freed heap.
    let secret = Zeroizing::new(secret.to_string());
    if files_only() {
        return file_store(&name, &secret);
    }
    let stored: bool = {
        let (u, v) = (user(&name), secret.clone());
        with_deadline(move || vault::set(SERVICE, &u, &v).map(|_| true))
            .await
            .unwrap_or(false) // no service / timeout → file fallback
    };
    if !stored {
        file_store(&name, &secret)?;
    }
    Ok(())
}

/// Load a secret; `None` when never stored. Looks in this install's
/// keyring entry, then its fallback file (both are this install's own),
/// then the entries every install shared before D139: the current
/// service's, then the pre-D12 one's. A shared hit is copied into this
/// install's entry and left in place for installs that haven't updated.
///
/// Only an install with a saved sign-in or wallet ever loads, so a new
/// install never adopts another one's shared secrets.
///
/// The round-trip copy is `Zeroizing`: dropped memory is wiped (#31
/// hardening).
pub async fn load(name: &str) -> Result<Option<Zeroizing<String>>> {
    if files_only() {
        return file_load(name);
    }
    let own: Option<Zeroizing<String>> = {
        let u = user(name);
        with_deadline(move || Ok(vault::get(SERVICE, &u)?.map(Zeroizing::new)))
            .await
            .unwrap_or(None) // no service / timeout → file fallback
    };
    if let Some(v) = own {
        return Ok(Some(v));
    }
    if let Some(v) = file_load(name)? {
        return Ok(Some(v));
    }
    Ok(adopt_shared(name).await)
}

/// Every value this install has for `name`: the keyring's, then the
/// fallback file's. They differ if the keyring was away for one store and
/// back for the next, and what a Scruple wallet is encrypted with must be
/// found either way (D188).
#[cfg(feature = "scruple")]
pub async fn load_all(name: &str) -> Vec<Zeroizing<String>> {
    let mut out = Vec::new();
    if !files_only() {
        let u = user(name);
        let found = with_deadline(move || Ok(vault::get(SERVICE, &u)?.map(Zeroizing::new)));
        out.extend(found.await.ok().flatten());
    }
    if let Ok(Some(v)) = file_load(name)
        && !out.contains(&v)
    {
        out.push(v);
    }
    out
}

/// The pre-D139 shared entry for `name`, copied into this install's own
/// entry. Never deleted: another install may still be using it. Any
/// keyring trouble is a clean miss.
async fn adopt_shared(name: &str) -> Option<Zeroizing<String>> {
    let (name, own) = (name.to_string(), user(name));
    with_deadline(move || {
        for service in [SERVICE, LEGACY_SERVICE] {
            if let Ok(Some(secret)) = vault::get(service, &name) {
                let secret = Zeroizing::new(secret);
                if vault::set(SERVICE, &own, &secret).is_err() {
                    eprintln!("[secrets] couldn't copy a shared entry; will retry next launch");
                }
                return Ok(Some(secret));
            }
        }
        Ok(None)
    })
    .await
    .unwrap_or(None)
}

/// Best-effort delete of this install's entry and fallback file. The
/// pre-D139 shared entries stay: another install may still need them
/// (D139). Fire-and-forget thread: safe from the UI thread, immune to
/// D-Bus hangs.
///
/// Ordered against stores by ticket (#33's CI catch): logout's slow delete
/// used to land after a FAST logout→login's fresh store and eat the new
/// secret (re-login died with `CredentialGone("local key")` — a real
/// sign-out-then-sign-in race in the app too). Every store and delete
/// takes a ticket per slot; a spawned delete only fires while its ticket
/// is still current, so any newer store or delete supersedes it.
pub fn delete(name: &str) {
    let ticket = take_ticket(name);
    // Named now: the data folder (and so the install) is the caller's.
    let own = user(name);
    let file = fallback_path(name);
    let name = name.to_string();
    std::thread::spawn(move || {
        if !ticket_live(&name, ticket) {
            return; // superseded: a newer store or delete owns this slot
        }
        if !files_only() {
            let _ = vault::delete(SERVICE, &own);
        }
        if ticket_live(&name, ticket) {
            let _ = std::fs::remove_file(&file);
        }
    });
}

fn tickets() -> &'static Mutex<HashMap<String, u64>> {
    static TICKETS: std::sync::OnceLock<Mutex<HashMap<String, u64>>> = std::sync::OnceLock::new();
    TICKETS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn take_ticket(name: &str) -> u64 {
    let mut map = tickets().lock();
    let slot = map.entry(name.to_string()).or_insert(0);
    *slot += 1;
    *slot
}

fn ticket_live(name: &str, ticket: u64) -> bool {
    tickets().lock().get(name).copied() == Some(ticket)
}

fn file_store(name: &str, secret: &str) -> Result<()> {
    let path = fallback_path(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| LoginError::Store(e.to_string()))?;
    }
    // Write to a fresh 0600 temp sibling and rename over (audit security
    // L3): plain create() FOLLOWS a pre-planted symlink, and the mode flag
    // is a no-op on an existing file. The rename replaces whatever sits at
    // the path - link or file - without following it.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let tmp = path.with_extension(format!("tmp-{}-{nanos}", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| LoginError::Store(e.to_string()))?;
    writeln!(f, "{secret}").map_err(|e| LoginError::Store(e.to_string()))?;
    drop(f);
    std::fs::rename(&tmp, &path).map_err(|e| LoginError::Store(e.to_string()))?;
    Ok(())
}

fn file_load(name: &str) -> Result<Option<Zeroizing<String>>> {
    let path = fallback_path(name);
    if !path.exists() {
        return Ok(None);
    }
    let s = Zeroizing::new(
        std::fs::read_to_string(&path).map_err(|e| LoginError::Store(e.to_string()))?,
    );
    Ok(Some(Zeroizing::new(s.trim().to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The re-login race (#33): a delete spawned by logout must not eat a
    /// secret stored AFTER it. The sequence logout→login ran back-to-back
    /// (the login_then_notifications_has_session test, and a real user
    /// signing out then back in): the old delete thread landed on the new
    /// store and the re-login died with CredentialGone. The ticket makes
    /// the ordering deterministic — repeat it hard to prove it.
    #[test]
    fn delete_then_store_keeps_the_new_secret() {
        let env = crate::test_env::EnvGuard::new("secrets-ticket");
        let name = "nsec"; // the fixture's slot; the guard isolates the dir
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for round in 0..50 {
            rt.block_on(async {
                store(name, &format!("old-{round}")).await.expect("store");
            });
            delete(name); // fire-and-forget, like logout
            rt.block_on(async {
                store(name, &format!("new-{round}")).await.expect("store");
            });
            // Give the superseded delete every chance to land wrongly.
            std::thread::sleep(std::time::Duration::from_millis(2));
            let got = rt.block_on(load(name)).expect("load").expect("present");
            assert_eq!(
                got.as_str(),
                format!("new-{round}"),
                "round {round}: delete ate the fresh secret"
            );
        }
        let _ = env;
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// Point the data folder at `dir` (the guard restores it).
    fn use_install(dir: &std::path::Path) {
        std::fs::create_dir_all(dir).unwrap();
        unsafe { std::env::set_var("XDG_DATA_HOME", dir) };
    }

    /// delete() is fire-and-forget: wait for its thread to land.
    fn settle() {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    fn load_now(rt: &tokio::runtime::Runtime, name: &str) -> Option<String> {
        rt.block_on(load(name))
            .expect("load")
            .map(|v| v.as_str().to_string())
    }

    #[test]
    fn the_install_id_is_stable_and_differs_between_data_folders() {
        let env = crate::test_env::EnvGuard::new("secrets-id");
        let (a, b) = (env.dir().join("a"), env.dir().join("b"));
        use_install(&a);
        let id = install_id();
        assert_eq!(id.len(), 32);
        assert_eq!(install_id(), id, "the same folder keeps its id");
        use_install(&b);
        assert_ne!(install_id(), id, "another folder is another install");
        use_install(&a);
        assert_eq!(install_id(), id);
    }

    /// Everyone asking a new folder at the same time gets the same id: a
    /// secret stored under another one would be lost.
    #[test]
    fn a_new_install_gets_one_id_however_many_ask() {
        let env = crate::test_env::EnvGuard::new("secrets-id-race");
        for round in 0..30 {
            use_install(&env.dir().join(format!("new-{round}")));
            let ids: Vec<String> = std::thread::scope(|s| {
                let asked: Vec<_> = (0..8).map(|_| s.spawn(install_id)).collect();
                asked.into_iter().map(|t| t.join().unwrap()).collect()
            });
            assert!(ids.iter().all(|id| *id == install_id()), "{ids:?}");
            assert_ne!(ids[0], path_hash(&config::data_dir()));
        }
    }

    /// #123: signing in, signing out and changing the wallet in one
    /// install must leave another install's secrets alone.
    #[test]
    fn installs_keep_separate_entries() {
        let env = crate::test_env::EnvGuard::new("secrets-separate");
        let rt = rt();
        let (a, b) = (env.dir().join("flatpak"), env.dir().join("native"));
        use_install(&a);
        rt.block_on(store(BUNKER_CLIENT_SECRET, "a-client"))
            .unwrap();
        rt.block_on(store(NWC_SECRET, "a-wallet")).unwrap();
        use_install(&b);
        assert_eq!(
            load_now(&rt, BUNKER_CLIENT_SECRET),
            None,
            "b never adopts a's"
        );
        rt.block_on(store(BUNKER_CLIENT_SECRET, "b-client"))
            .unwrap();
        rt.block_on(store(NWC_SECRET, "b-wallet")).unwrap();
        // b signs out and disconnects its wallet.
        delete(BUNKER_CLIENT_SECRET);
        delete(NWC_SECRET);
        settle();
        assert_eq!(load_now(&rt, BUNKER_CLIENT_SECRET), None);
        use_install(&a);
        assert_eq!(
            load_now(&rt, BUNKER_CLIENT_SECRET).as_deref(),
            Some("a-client")
        );
        assert_eq!(load_now(&rt, NWC_SECRET).as_deref(), Some("a-wallet"));
    }

    /// Two installs that shared the pre-D139 entries both keep working
    /// after updating, whichever updates first, and one signing out
    /// doesn't sign the other out.
    #[test]
    fn shared_entries_from_before_the_update_are_copied_not_taken() {
        let env = crate::test_env::EnvGuard::new("secrets-upgrade");
        let rt = rt();
        vault::set(SERVICE, BUNKER_CLIENT_SECRET, "shared-client").unwrap();
        vault::set(LEGACY_SERVICE, BUNKER_PAIRING_SECRET, "old-pairing").unwrap();
        let (a, b) = (env.dir().join("a"), env.dir().join("b"));
        use_install(&a);
        assert_eq!(
            load_now(&rt, BUNKER_CLIENT_SECRET).as_deref(),
            Some("shared-client")
        );
        assert_eq!(
            load_now(&rt, BUNKER_PAIRING_SECRET).as_deref(),
            Some("old-pairing")
        );
        delete(BUNKER_CLIENT_SECRET);
        delete(BUNKER_PAIRING_SECRET);
        settle();
        // a's own copies are gone; the shared entries are untouched.
        assert_eq!(
            vault::get(SERVICE, &user(BUNKER_CLIENT_SECRET)).unwrap(),
            None
        );
        use_install(&b);
        assert_eq!(
            load_now(&rt, BUNKER_CLIENT_SECRET).as_deref(),
            Some("shared-client")
        );
        assert_eq!(
            load_now(&rt, BUNKER_PAIRING_SECRET).as_deref(),
            Some("old-pairing")
        );
        assert_eq!(
            vault::get(SERVICE, &user(BUNKER_CLIENT_SECRET))
                .unwrap()
                .as_deref(),
            Some("shared-client"),
            "b now has its own copy"
        );
        vault::delete(SERVICE, BUNKER_CLIENT_SECRET).unwrap();
        vault::delete(LEGACY_SERVICE, BUNKER_PAIRING_SECRET).unwrap();
    }

    /// This install's fallback file is its own, so it beats a shared
    /// entry another install may have written.
    #[test]
    fn the_fallback_file_beats_a_shared_entry() {
        use std::sync::atomic::Ordering;
        let env = crate::test_env::EnvGuard::new("secrets-file");
        let rt = rt();
        use_install(&env.dir().join("a"));
        vault::mem::DOWN.store(true, Ordering::SeqCst);
        let stored = rt.block_on(store(NWC_SECRET, "from-file"));
        vault::mem::DOWN.store(false, Ordering::SeqCst);
        stored.unwrap();
        vault::set(SERVICE, NWC_SECRET, "someone-elses").unwrap();
        assert_eq!(load_now(&rt, NWC_SECRET).as_deref(), Some("from-file"));
        vault::delete(SERVICE, NWC_SECRET).unwrap();
    }

    /// Server mode (#133): secrets live only in the file, even with a
    /// working keyring, and a keyring entry is never read.
    #[test]
    fn server_mode_uses_only_the_file() {
        use std::sync::atomic::Ordering;
        let env = crate::test_env::EnvGuard::new("secrets-server");
        let rt = rt();
        use_install(&env.dir().join("web"));
        vault::set(SERVICE, &user(NWC_SECRET), "in-the-keyring").unwrap();
        FILES_ONLY.store(true, Ordering::SeqCst);
        let result = std::panic::catch_unwind(|| {
            assert_eq!(load_now(&rt, NWC_SECRET), None, "the keyring isn't read");
            rt.block_on(store(BUNKER_CLIENT_SECRET, "client")).unwrap();
            assert!(fallback_path(BUNKER_CLIENT_SECRET).exists());
            assert_eq!(
                vault::get(SERVICE, &user(BUNKER_CLIENT_SECRET)).unwrap(),
                None
            );
            assert_eq!(
                load_now(&rt, BUNKER_CLIENT_SECRET).as_deref(),
                Some("client")
            );
            delete(BUNKER_CLIENT_SECRET);
            settle();
            assert!(!fallback_path(BUNKER_CLIENT_SECRET).exists());
        });
        FILES_ONLY.store(false, Ordering::SeqCst);
        vault::delete(SERVICE, &user(NWC_SECRET)).unwrap();
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
