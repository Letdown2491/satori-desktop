//! Satori's GPUI front-end (D13). One window, sumi-e ink on washi, driven by
//! the untouched `crates/core`.
//!
//! NOTE: shares the LMDB store with the GTK app — run one at a time until P4.

mod a11y;
mod audio;
mod desktop;
mod emoji;
mod icons;
mod input;
mod markdown;
mod media;
mod media_guard;
mod og;
mod poster;
mod prefs;
mod room;
#[cfg(test)]
mod scroll_tests;
mod theme;
mod timefmt;
mod uris;
mod video;
mod views;

use std::sync::Arc;

use gpui::{
    App, Application, Bounds, Context, Entity, Render, Window, WindowBounds, WindowOptions, div,
    prelude::*, px, rgb, size,
};
use satori_core::manager::{Core, FeedEvent};

use crate::{
    input::bind_input_keys,
    uris::{Instance, UriTarget, uri_target},
    views::{
        composer::bind_composer_keys,
        login::{Login, LoginView},
        shell::{Shell, ShellEvent},
    },
};

/// The window root: the login doors until a session exists, then the shell.
/// The swap happens on Login::Approved — the shell focuses itself on first
/// render (shell.rs focused_once).
struct Root {
    core: Arc<Core>,
    login: Option<Entity<LoginView>>,
    shell: Option<Entity<Shell>>,
    /// A `nostr:` URI that arrived before there was a shell to open it in
    /// (pre-login click-through, or argv on a fresh machine) — parked here
    /// until Approved, then routed (NIP-21 seam).
    pending: Option<UriTarget>,
}

impl Root {
    fn new(
        core: Arc<Core>,
        argv_uri: Option<String>,
        uri_rx: Option<tokio::sync::mpsc::UnboundedReceiver<String>>,
        cx: &mut Context<Self>,
    ) -> Self {
        // The session resume runs OFF the UI thread (review Nov 27 2026):
        // it reads the keyring over D-Bus (a locked keyring prompts) and
        // opens the pool, and it used to run before the window existed, so
        // a slow keyring meant no window at all. The window paints the
        // washi at once; the doors or the shell arrive when it answers.
        {
            let core = core.clone();
            cx.spawn(async move |this, cx| {
                let (session, err) = cx
                    .background_executor()
                    .spawn(async move { core.init() })
                    .await;
                if err.is_some() {
                    eprintln!("[satori-gpui] resume error (surfaced on the login doors)");
                }
                let _ = this.update(cx, |root, cx| root.resumed(session.is_some(), err, cx));
            })
            .detach();
        }
        // The single-instance socket pump: forwarded URIs (and bare
        // "activate" pings) arrive here on a tokio channel and route into
        // whatever the window is showing.
        if let Some(mut rx) = uri_rx {
            cx.spawn(async move |this, cx| {
                while let Some(uri) = rx.recv().await {
                    let _ = this.update(cx, |root, cx| root.route(&uri, cx));
                    // A URI arriving from outside should raise the window.
                    cx.update(|app| app.activate(true));
                }
            })
            .detach();
        }
        satori_core::boot_mark!("window created");
        // UI stall watchdog (D116): the core runtime has its own; this
        // one catches the UI thread blocking during the first minute.
        cx.spawn(async move |_, cx| {
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(60) {
                let t = std::time::Instant::now();
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let late = t.elapsed().as_millis().saturating_sub(100);
                if late >= 300 {
                    satori_core::boot_mark!("UI thread stalled {late}ms");
                }
            }
        })
        .detach();
        let mut root = Self {
            core,
            login: None,
            shell: None,
            pending: None,
        };
        // argv parks until the resume answers (route_target parks while
        // there is no shell); resumed() routes it.
        if let Some(uri) = argv_uri {
            root.route(&uri, cx);
        }
        root
    }

    /// The resume answered: the shell for a live session, else the doors
    /// (with the resume failure, if any — the user must know why they're
    /// back here; login.rs set_resume_error).
    fn resumed(&mut self, session: bool, resume_error: Option<String>, cx: &mut Context<Self>) {
        if session {
            let shell = cx.new(|cx| Shell::new(self.core.clone(), cx));
            satori_core::boot_mark!("shell built");
            Self::watch_shell(shell.clone(), cx);
            self.shell = Some(shell);
            if let Some(t) = self.pending.take() {
                self.route_target(t, cx);
            }
        } else {
            let login = cx.new(|cx| LoginView::new(self.core.clone(), resume_error, cx));
            Self::watch_login(&login, cx);
            self.login = Some(login);
        }
        cx.notify();
    }

    /// A `nostr:` URI arrived (socket or argv): parse and route.
    fn route(&mut self, uri: &str, cx: &mut Context<Self>) {
        match uri_target(uri) {
            Some(t) => self.route_target(t, cx),
            None => eprintln!("[satori-gpui] ignored unhandled URI: {uri:.80}"),
        }
    }

    fn route_target(&mut self, target: UriTarget, cx: &mut Context<Self>) {
        let Some(shell) = self.shell.clone() else {
            self.pending = Some(target);
            return;
        };
        match target {
            UriTarget::Thread(id) => shell.update(cx, |s, cx| s.open_thread(id, cx)),
            UriTarget::Profile(who) => shell.update(cx, |s, cx| s.open_profile(who, cx)),
            UriTarget::Article {
                kind,
                author,
                identifier,
                relays,
            } => {
                // naddr: resolve against relays first (newest wins, NIP-01
                // addressable semantics), then open what came back — an
                // article for 30023, the thread containing it for anything
                // else that resolved.
                let mut rx = self
                    .core
                    .event_by_address_hinted(kind, author, identifier, relays);
                let shell2 = shell.clone();
                cx.spawn(async move |_, cx| {
                    let Some(FeedEvent::One(Some(ev), _)) = rx.recv().await else {
                        return;
                    };
                    if u16::from(ev.kind) == 30023 {
                        shell2.update(cx, |s, cx| s.open_article(ev, cx));
                    } else {
                        shell2.update(cx, |s, cx| s.open_thread(ev.id, cx));
                    }
                })
                .detach();
            }
        }
    }

    /// Login-to-root subscription: the approved login swaps the window to
    /// the shell. Attached per login view — sign-out builds a new one, so
    /// the attachment must be born with it (a startup-only subscribe is
    /// what stranded every post-sign-out login on the doors).
    fn watch_login(login: &Entity<LoginView>, cx: &mut Context<Self>) {
        cx.subscribe(login, |this, _, _: &Login, cx| {
            // Stand down any sibling handshake (bunker paste while the QR
            // flow ran): a no-op for the flow that won — pending was cleared
            // via ptr-eq on resolve — and a shutdown for the one that lost,
            // instead of a zombie socket subscribed to 24133 forever.
            this.core.cancel_login();
            this.login = None;
            let shell = cx.new(|cx| Shell::new(this.core.clone(), cx));
            Self::watch_shell(shell.clone(), cx);
            this.shell = Some(shell);
            // A URI clicked while the doors were up opens right after
            // sign-in — same behavior as the session-resume path.
            if let Some(t) = this.pending.take() {
                this.route_target(t, cx);
            }
            cx.notify();
        })
        .detach();
    }

    /// Shell-to-root subscription: sign-out clears the core (done by the
    /// shell before it emits) and the window returns to the login doors.
    fn watch_shell(shell: Entity<Shell>, cx: &mut Context<Self>) {
        cx.subscribe(&shell, |this, _, ev: &ShellEvent, cx| match ev {
            ShellEvent::SignedOut => {
                this.shell = None;
                let login = cx.new(|cx| LoginView::new(this.core.clone(), None, cx));
                // The new doors need their own subscription: without it the
                // next Approved is emitted with no listener and the window
                // sits on the login page forever (the "frozen doors" bug —
                // every login after a sign-out, on any build).
                Self::watch_login(&login, cx);
                this.login = Some(login);
                cx.notify();
            }
        })
        .detach();
    }
}

impl Render for Root {
    fn render(&mut self, _window: &mut gpui::Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(login) = self.login.clone() {
            login.into_any_element()
        } else if let Some(shell) = self.shell.clone() {
            shell.into_any_element()
        } else {
            // Resuming: the bare washi, never an unpainted window.
            div()
                .size_full()
                .bg(rgb(crate::theme::washi()))
                .into_any_element()
        }
    }
}

/// Allocator: mimalloc owns every Rust-side allocation (nostr-sdk serde
/// churn, event deserialization, gpui element trees). glibc's per-thread
/// arenas were the multi-GB RSS source: 37 arenas x ~50MB of freed-but-
/// retained churn after an evening of feed use (audit Nov 2026) — mimalloc
/// keeps per-thread pages compact and hands them back to the OS eagerly.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Every relay connection takes three open files, and the usual limit is
/// 1,024. At the limit nothing connects until a restart. Some launchers
/// also pass on hundreds of their own open files (#147). A program that
/// doesn't use `select` may raise its limit as far as the system allows.
fn raise_file_limit() {
    const ENOUGH: libc::rlim_t = 65_536;
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: both calls get a valid rlimit.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return;
        }
        let want = limit.rlim_max.min(ENOUGH);
        if limit.rlim_cur < want {
            limit.rlim_cur = want;
            let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

fn main() {
    // Before anything that could panic (D129).
    satori_core::diag::install_crash_log();
    // Before anything is written there (D130).
    satori_core::config::secure_data_dir();
    // The cold-start clock (D116): every boot mark measures from here.
    satori_core::diag::boot_start();
    raise_file_limit();
    // The vacuum door (WS3, issue #23): an offline store rebuild, run
    // INSTEAD of the app — two writers on one LMDB is corruption. The
    // rebuild copies every surviving event into a fresh env, verifies
    // the counts, and swaps the directories (details in store::vacuum).
    if std::env::args().any(|arg| arg == "--vacuum") {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("vacuum runtime");
        match rt.block_on(satori_core::store::vacuum()) {
            Ok(report) => {
                println!(
                    "vacuum: {} events rebuilt, data.mdb {:.1} MB -> {:.1} MB",
                    report.events,
                    report.bytes_before as f64 / 1048576.0,
                    report.bytes_after as f64 / 1048576.0
                );
                println!(
                    "the previous store is parked at events.prev; boot Satori once to clear it"
                );
            }
            Err(err) => {
                eprintln!("vacuum failed (the live store is untouched): {err}");
                std::process::exit(1);
            }
        }
        return;
    }
    // NIP-21 (D25 follow-up): the .desktop handler passes a nostr: URI
    // as argv. Own the single-instance socket FIRST — before the boot
    // gate below (D84 audit): two near-simultaneous launches would
    // otherwise both run the gate on one store, and the swap window is
    // not guarded across processes. If another Satori is live, forward
    // the URI to it and exit; never a second window.
    let argv = std::env::args().nth(1).filter(|a| uri_target(a).is_some());
    let uri_rx = match uris::acquire(argv.as_deref()) {
        Instance::Forwarded => std::process::exit(0),
        Instance::Primary(uri_rx) => uri_rx,
    };
    // The boot gate (WS3, issue #4): the store-rebuild trigger, checked in
    // the same exclusive window --vacuum uses (the store is not open yet).
    // First boot just records a watermark; growth past 1.5x AND +64 MiB
    // used to run the verified offline rebuild here — D87 changed that
    // (the owner, mid-rebuild: "the store optimization shouldn't run at
    // startup"): the gate now STAGES a copy and defers the walk to the
    // background (spawned at Pool::open); a later boot adopts the
    // finished copy (delta + renames, bounded by one session's writes).
    let mut preopen = None;
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("boot-gate runtime")
        .block_on(satori_core::store::boot_gate())
    {
        Ok(satori_core::store::GateAction::Swapped(report, store)) => {
            println!(
                "boot gate: store rebuilt, {} events, data.mdb {:.1} MB -> {:.1} MB",
                report.events,
                report.bytes_before as f64 / 1048576.0,
                report.bytes_after as f64 / 1048576.0
            );
            preopen = Some(store);
        }
        Ok(satori_core::store::GateAction::Migrated(report, store)) => {
            println!(
                "boot gate: store migrated to schema v{}, {} events",
                satori_core::store::CODE_SCHEMA,
                report.events
            );
            preopen = Some(store);
        }
        Ok(satori_core::store::GateAction::Deferred) => {
            println!(
                "boot gate: store rebuild deferred to the background; the slimmer store applies at a later launch"
            );
        }
        Ok(satori_core::store::GateAction::Refused(version)) => {
            // The downgrade stop (D100): the store on disk was written
            // by a newer Satori. Open nothing — show the quiet screen.
            schema_refusal(version);
            return;
        }
        Ok(satori_core::store::GateAction::Idle) => {}
        Err(err) => {
            eprintln!("boot gate: rebuild failed (the live store is untouched): {err}");
        }
    }
    // The C side (glib, gstreamer, lmdb) keeps glibc malloc: cap its arena
    // count so its retention stays bounded too (default 8x ncores = 96
    // possible 64MB arenas). The malloc_trim loop below keeps cycling it.
    // glibc-only knobs: musl's mallocng hands pages back eagerly and has
    // no arena tunables (the alpine/musl build, issue #23).
    #[cfg(target_env = "gnu")]
    unsafe {
        let _ = libc::mallopt(libc::M_ARENA_MAX, 4);
    }
    // D35/P5: the snapshot moved the platform out of Application::new();
    // the Linux platform (wgpu renderer) comes from gpui_linux.
    // The payment target marks are the app's only SVG assets (#138).
    let app = Application::with_platform(gpui_linux::current_platform(false))
        .with_assets(crate::views::payto::Marks);
    app.run(move |cx: &mut App| {
        // Return glibc arena heap to the OS on a slow clock. gpui's image
        // work allocates/frees large blocks on many threads; glibc retains
        // the freed arenas (RSS stays at the high-water mark otherwise).
        // malloc_trim(0) walks the arenas and gives the untouched pages
        // back — cheap every 5 minutes, invisible otherwise.
        #[cfg(target_env = "gnu")]
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(300))
                    .await;
                unsafe {
                    libc::malloc_trim(0);
                }
            }
        })
        .detach();
        // Inter and Source Serif 4 (theme.rs), before the first window.
        crate::theme::register_fonts(cx);
        bind_input_keys(cx);
        bind_composer_keys(cx);
        // Shared decoded-image cache (media.rs) — avatars, tiles and the
        // lightbox all key off it.
        cx.default_global::<media::Cache>();
        // The nsec tripwire's shared alert (input.rs): off until a paste
        // in a tripwired field finds a key.
        cx.set_global(input::NsecWarn(false));
        // The desktop's appearance (portal): the system scheme the `dark:
        // None` pref follows, and the reduced-motion flag the login
        // screen's breathing ensō honors. One blocking round trip, before
        // the first frame.
        let desktop = crate::desktop::probe();
        // Palette before the first frame: the pref wins; unset follows the
        // desktop's color-scheme (falls back to the night paper).
        if let Some(false) = crate::prefs::load().dark.or(desktop.dark) {
            crate::theme::select(crate::theme::LIGHT)
        }
        crate::prefs::apply_text_prefs();
        cx.set_global(desktop);
        let core = Arc::new(Core::new());
        // Attestr's relay for attestations (#148): off unless turned on.
        satori_core::nip::attestation::set_use_attestr_relay(crate::prefs::get_bool_or(
            "attestr_relay",
            false,
        ));
        // The last draft save may still be on its way to disk. On the app,
        // not a view: the window's views can be gone before the quit.
        let drafts = core.clone();
        cx.on_app_quit(move |_| {
            drafts.flush_drafts();
            async {}
        })
        .detach();
        // The boot gate's hand-through (D100): a migrated or adopted
        // store rides into the pool as the live env, never a reopen.
        if let Some(store) = preopen.take() {
            core.preopen_store(store);
        }
        // Header badges (D149): redraw when NIP-05 checks land. A feed
        // page's checks finish close together, so they're gathered for a
        // moment into one redraw.
        let mut landings = satori_core::nip05::landings();
        cx.spawn(async move |cx| {
            while landings.recv().await.is_some() {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
                while landings.try_recv().is_ok() {}
                cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
        // The connection watchdog (DESIGN.md §3.4): after sleep or a
        // network change, replace the connections that died with it.
        core.spawn_connection_watchdog();
        // Store retention: prune past-retention events shortly after
        // launch, then daily.
        core.spawn_store_prune();
        // Relay-list refresher: hourly, refetch the follows' stale
        // kind:10002 lists so routed reads heal themselves.
        core.spawn_list_refresher();
        // The blocktime bridge (timefmt.rs): the core handle + ask dedup
        // behind every tappable timestamp, before any window renders.
        crate::timefmt::init(core.clone(), cx);
        // NIP-21 (D25 follow-up): the .desktop handler passes a nostr: URI
        // as argv. The single-instance socket was owned BEFORE the boot
        // gate (D84 audit) — acquire ran at the top of main().
        // TODO(port): crates/app/src/shell.rs window geometry + state — P1.
        let bounds = Bounds::centered(None, size(px(460.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Satori".into()),
                    ..Default::default()
                }),
                // The window's Wayland app_id — byte-identical to the
                // .desktop file's ID so GNOME matches dash icon, grouping,
                // and startup notification to this window (D12).
                app_id: Some(satori_core::config::APP_ID.into()),
                ..Default::default()
            },
            |_window, cx| cx.new(|cx| Root::new(core, argv, uri_rx, cx)),
        )
        .expect("failed to open Satori window");
        cx.activate(true);
    });
}

/// The downgrade refusal screen (D100): the store on disk was written
/// by a NEWER Satori, and opening it would be the silent corruption the
/// schema machinery exists to prevent. No core, no pool, no store — a
/// quiet window with the one honest sentence and the two exits.
struct SchemaRefusal {
    version: u32,
}

impl Render for SchemaRefusal {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(crate::theme::panel()))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                div()
                    .text_size(px(crate::theme::t_body()))
                    .text_color(rgb(crate::theme::ink()))
                    .child("This store was written by a newer Satori"),
            )
            .child(
                div()
                    .text_size(px(crate::theme::T_UI))
                    .text_color(rgb(crate::theme::muted()))
                    .child(format!(
                        "Your data is safe. Update Satori to keep this library, or sign in fresh to start a new one (store schema v{}, this Satori speaks v{}).",
                        self.version,
                        satori_core::store::CODE_SCHEMA
                    )),
            )
    }
}

fn schema_refusal(version: u32) {
    Application::with_platform(gpui_linux::current_platform(false)).run(move |cx: &mut App| {
        crate::theme::register_fonts(cx);
        let bounds = Bounds::centered(None, size(px(480.), px(180.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Satori".into()),
                    ..Default::default()
                }),
                app_id: Some(satori_core::config::APP_ID.into()),
                ..Default::default()
            },
            |_window, cx| cx.new(|_cx| SchemaRefusal { version }),
        )
        .expect("failed to open the refusal window");
        cx.activate(true);
    });
}
