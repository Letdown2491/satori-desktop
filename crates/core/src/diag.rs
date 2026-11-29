//! The diagnostic log: stderr plus a small file mirror.
//!
//! The daily-driver launch nohups the binary with stderr discarded, so a
//! plain eprintln is lost exactly when it's needed — diagnosing a login
//! handshake that stalled, or a resume that never recovered. Everything
//! on the login and suspend-watchdog paths writes through here: stderr
//! for a foreground run, the mirror for the packaged one. The mirror is
//! a plain append under the data dir, rotated at startup past 1 MiB.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;

use crate::config;

/// Rotate threshold — a diagnostic log past this is recreated on boot.
const ROTATE_BYTES: u64 = 1024 * 1024;

fn path() -> std::path::PathBuf {
    config::data_dir().join("satori.log")
}

/// Called once at startup (Core::new): keep the mirror bounded.
pub fn rotate() {
    let _ = std::fs::create_dir_all(config::data_dir());
    let Ok(meta) = std::fs::metadata(path()) else {
        return;
    };
    if meta.len() > ROTATE_BYTES {
        let _ = std::fs::remove_file(path());
    }
}

/// One diagnostic line: stderr for a foreground run, the mirror for the
/// nohup launch, each prefixed with epoch seconds so gaps (suspend!) show.
/// A failing write is silent — a log never takes the app down. The mirror
/// rotates IN PLACE once past the threshold (audit memory L-2: rotation
/// used to be startup-only, so a long session's log grew unbounded).
pub fn log(args: std::fmt::Arguments) {
    eprintln!("[satori] {args}");
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(meta) = std::fs::metadata(path())
        && meta.len() > ROTATE_BYTES
    {
        let _ = std::fs::remove_file(path());
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        // 0600 at creation (audit security: the only state file that
        // wasn't). The mirror carries no secrets by policy now — probe
        // logs are method-name-only — but 0644 by umask default is one
        // future omission away from being wrong.
        .mode(0o600)
        .open(path())
    {
        let _ = writeln!(f, "{secs} {args}");
    }
}

/// Process start for the boot markers (D116): armed by the first
/// [`boot_start`] call (main, before the boot gate) or, failing that, the
/// first mark.
static BOOT: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Arm the boot clock (call once, as early as possible).
pub fn boot_start() {
    BOOT.get_or_init(std::time::Instant::now);
}

/// Whether the boot window (the first minute, when marks are kept) is
/// still open. Lets a probe skip its own bookkeeping afterwards.
pub fn booting() -> bool {
    BOOT.get()
        .is_some_and(|s| s.elapsed() < std::time::Duration::from_secs(60))
}

/// One cold-start milestone with milliseconds since boot, through the
/// diagnostic log (stderr + the satori.log mirror): the measuring stick
/// for "feels slower to connect". Only the first few seconds matter, so
/// marks after a minute are dropped (a later bootstrap, a re-login,
/// would only add noise).
pub fn boot_mark(args: std::fmt::Arguments) {
    let start = *BOOT.get_or_init(std::time::Instant::now);
    let ms = start.elapsed().as_millis();
    if ms <= 60_000 {
        log(format_args!("boot +{ms}ms: {args}"));
    }
}

/// `boot_mark!("first paint ({} notes)", n)`.
#[macro_export]
macro_rules! boot_mark {
    ($($t:tt)*) => { $crate::diag::boot_mark(format_args!($($t)*)) };
}

/// The one-liner: `dlog!("stage: {detail}")`.
#[macro_export]
macro_rules! dlog {
    ($($t:tt)*) => { $crate::diag::log(format_args!($($t)*)) };
}

/// Crash-log size cap. Past it the file becomes `crashes.log.1`
/// (replacing the last one), so the newest reports are always kept.
const CRASH_BYTES: u64 = 64 * 1024;

/// Reports saved per run: a task that keeps panicking must not fill the
/// file and push out the panic that started it.
const CRASH_CAP: usize = 20;

/// The standard library's own panics whose messages carry runtime
/// values. Only the part listed here is ever saved.
const KNOWN_PANICS: &[&str] = &[
    "called `Result::unwrap()` on an `Err` value",
    "index out of bounds",
    "byte index",
    "start byte index",
    "end byte index",
    "range start index",
    "range end index",
    "slice index starts at",
    "already borrowed",
    "already mutably borrowed",
];

/// Save every panic to `crashes.log` in the data dir (D129). Local only:
/// nothing is sent. Call it first in main. It covers Rust panics,
/// including ones a background task survives, not signals such as a
/// crash inside a graphics driver.
pub fn install_crash_log() {
    static SAVED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Nothing here may panic (that would abort before the report is
        // written), so no eprintln and every error is ignored.
        if SAVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < CRASH_CAP {
            let at = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_default();
            let thread = std::thread::current();
            save_crash(&format!(
                "satori {} panic in thread {} at {at}: {}",
                env!("CARGO_PKG_VERSION"),
                thread.name().unwrap_or("unnamed"),
                panic_text(info.payload()),
            ));
        }
        default(info);
    }));
}

/// The part of a panic message that is safe to keep. A formatted one can
/// hold anything (a slicing bug quotes the text it was slicing, an
/// unwrap prints the error), so only text fixed in the code is saved.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> &'static str {
    if let Some(fixed) = payload.downcast_ref::<&'static str>() {
        return fixed;
    }
    payload
        .downcast_ref::<String>()
        .and_then(|text| KNOWN_PANICS.iter().find(|known| text.starts_with(**known)))
        .copied()
        .unwrap_or("(message not saved: it may hold private text)")
}

fn save_crash(line: &str) {
    let dir = config::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("crashes.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > CRASH_BYTES) {
        let _ = std::fs::rename(&path, dir.join("crashes.log.1"));
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
    {
        // One write, so reports from two threads don't interleave.
        let _ = f.write_all(format!("{secs} {line}\n").as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHILD: &str = "SATORI_CRASH_LOG_TEST_CHILD";

    /// The hook is process-wide, so the panics happen in a child run of
    /// this same test, with its own data dir.
    #[test]
    fn a_crash_is_saved_without_private_text() {
        if std::env::var_os(CHILD).is_some() {
            install_crash_log();
            let secret = std::hint::black_box(String::from("sécret note"));
            let quiet = |f: &dyn Fn()| {
                let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
                assert!(caught.is_err());
            };
            quiet(&|| {
                std::hint::black_box(&secret[..2]);
            });
            quiet(&|| {
                std::hint::black_box(Err::<(), _>(&secret)).unwrap();
            });
            quiet(&|| panic!("failed on {secret}"));
            quiet(&|| panic!("a fixed message"));
            for _ in 0..CRASH_CAP {
                quiet(&|| panic!("again"));
            }
            return;
        }
        let dir = std::env::temp_dir().join(format!("satori-crash-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "diag::tests::a_crash_is_saved_without_private_text",
            ])
            .env(CHILD, "1")
            .env("XDG_DATA_HOME", &dir)
            .output()
            .unwrap();
        assert!(child.status.success());
        let path = dir.join("satori/crashes.log");
        let saved = std::fs::read_to_string(&path).unwrap();
        let mode = std::os::unix::fs::MetadataExt::mode(&std::fs::metadata(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(mode & 0o777, 0o600);
        assert!(!saved.contains("cret"), "{saved}");
        let lines: Vec<&str> = saved.lines().collect();
        assert_eq!(lines.len(), CRASH_CAP);
        assert!(lines.iter().all(|l| l.contains("diag.rs:")), "{saved}");
        assert!(lines[0].contains("byte index"), "{saved}");
        assert!(lines[1].ends_with(KNOWN_PANICS[0]), "{saved}");
        assert!(lines[2].contains("message not saved"), "{saved}");
        assert!(lines[3].ends_with("a fixed message"), "{saved}");
    }
}
