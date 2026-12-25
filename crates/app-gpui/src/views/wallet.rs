//! The Wallet page (D20, D188): a Lightning wallet connected with NWC, and
//! the Scruple wallet inside Satori, a tab each.
//!
//! TODO(port): feather AGENTS.md, NWC zaps. The wallet is a capability, not
//! an identity: the URI's secret rides the secret store, the secret-free
//! record in wallet.json rebuilds the client across restarts. The setup
//! page follows satori-android's `WalletScreen.kt`.

use std::sync::Arc;

use gpui::{
    App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    Render, Window, div, prelude::*, px, rgb,
};
use satori_core::manager::Core;
use satori_core::net_guard::{self, RelayVerdict};
use satori_core::scruple::grouped;
use satori_core::wallet::{self, Status, WalletInfo};

use zeroize::Zeroizing;

use super::nav::{Nav, WalletTab};
use super::pay;
use super::scruple::ScrupleView;
use crate::{input::Input, theme};

pub struct WalletView {
    core: Arc<Core>,
    focus: FocusHandle,
    tab: WalletTab,
    scruple: Entity<ScrupleView>,
    uri: Entity<Input>,
    /// Mirrored wallet status (the broadcast is the truth; this pane is
    /// one viewer of it).
    status: Status,
    /// The last connect failure (cleared on the next status change).
    err: Option<String>,
    /// Paste-time relay screening refused a private relay (issue #11):
    /// the full verdicts, for the line and for the hosts that "Allow and
    /// retry" consents to. Cleared on the next status change or attempt.
    screened: Option<Vec<RelayVerdict>>,
}

impl Focusable for WalletView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EventEmitter<Nav> for WalletView {}

impl WalletView {
    pub fn new(core: Arc<Core>, tab: Option<WalletTab>, cx: &mut Context<Self>) -> Self {
        crate::theme::watch(cx);
        let status = core.wallet().status();
        // Without a tab asked for, the one that has a wallet.
        let only_scruple =
            matches!(status, Status::Disconnected) && core.scruple().with_state(|s| s.exists);
        let tab = tab.unwrap_or(if only_scruple {
            WalletTab::Scruple
        } else {
            WalletTab::Lightning
        });
        let uri = cx.new(|cx| {
            let mut i = Input::single_line("nostr+walletconnect://…", cx).tab_stop();
            // It can spend money, like a password.
            i.masked = true;
            i.secret = true;
            i
        });
        cx.observe(&uri, |_, _, cx| cx.notify()).detach();
        let scruple = cx.new(|cx| ScrupleView::new(core.clone(), cx));
        core.refresh_wallet_balance();
        let this = Self {
            focus: cx.focus_handle(),
            tab,
            scruple,
            uri,
            status,
            err: None,
            screened: None,
            core,
        };
        this.pump_wallet(cx);
        this
    }

    /// The wallet broadcast → this pane's mirror (status + connect errors).
    fn pump_wallet(&self, cx: &mut Context<Self>) {
        use tokio::sync::broadcast::error::RecvError;
        let mut rx = self.core.subscribe_wallet();
        cx.spawn(async move |this, cx| {
            loop {
                let ev = match rx.recv().await {
                    Ok(ev) => Some(ev),
                    Err(RecvError::Closed) => break,
                    // Lagged: the wallet itself knows where it is.
                    Err(RecvError::Lagged(_)) => None,
                };
                // Every event proves the pump alive: it ends with the pane.
                let alive = this.update(cx, |this, cx| {
                    match ev {
                        Some(wallet::WalletEvent::Status(s)) => this.on_status(s, cx),
                        None => this.on_status(this.core.wallet().status(), cx),
                        Some(wallet::WalletEvent::RelayScreened { verdicts }) => {
                            this.screened = Some(verdicts);
                        }
                        Some(wallet::WalletEvent::ConnectFailed(e)) => this.err = Some(e),
                        Some(_) => return,
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_status(&mut self, status: Status, cx: &mut Context<Self>) {
        if matches!(status, Status::Ready(_)) {
            // The connection is kept safe elsewhere now.
            self.uri.update(cx, |i, cx| {
                i.clear(cx);
                i.masked = true;
            });
        }
        // Why it's disconnected stays until the next try.
        if !matches!(status, Status::Disconnected) {
            self.err = None;
            self.screened = None;
        }
        self.status = status;
    }

    pub fn show_tab(&mut self, tab: WalletTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.hide_words(cx);
            self.tab = tab;
            cx.notify();
        }
    }

    /// The page is no longer in front.
    pub fn hide_words(&mut self, cx: &mut Context<Self>) {
        self.uri.update(cx, |i, cx| {
            i.masked = true;
            cx.notify();
        });
        self.scruple.update(cx, |s, cx| s.hide_words(cx));
    }

    /// Back, one step inside the page. False when the page itself closes.
    pub fn step_back(&mut self, cx: &mut Context<Self>) -> bool {
        self.tab == WalletTab::Scruple && self.scruple.update(cx, |s, cx| s.step_back(cx))
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let uri = Zeroizing::new(self.uri.read(cx).content.trim().to_string());
        // The last attempt's answer doesn't belong to this one.
        self.screened = None;
        self.err = None;
        if uri.is_empty() {
            self.err = Some("Paste the connection string your wallet app shows.".into());
        } else {
            self.core.connect_wallet(uri);
        }
        cx.notify();
    }

    fn setup(&self, cx: &mut Context<Self>) -> Div {
        let masked = self.uri.read(cx).masked;
        let empty = self.uri.read(cx).content.trim().is_empty();
        let screened = self.screened.clone();
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .w_full()
                    .pt_4()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(pay::bolt(theme::ink(), 36.))
                    .child(pay::title("Connect a Lightning wallet"))
                    .child(
                        pay::muted(
                            "Zap in sats from a wallet that supports Nostr Wallet Connect, such as Alby, Zeus, Rizful or Minibits.",
                        )
                        .text_center(),
                    ),
            )
            .child(pay::small(
                "Create a connection in your wallet app, then paste it here. It starts with nostr+walletconnect://",
            ))
            .child(pay::field("wallet-uri", &self.uri, None))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(pay::button("wallet-paste", "Paste").on_click(cx.listener(
                        |this, _, _, cx| this.uri.update(cx, Input::paste_all),
                    )))
                    .child(
                        pay::button("wallet-show", if masked { "Show" } else { "Hide" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.uri.update(cx, |i, cx| {
                                    i.masked = !i.masked;
                                    cx.notify();
                                });
                            })),
                    ),
            )
            .children(self.err.clone().map(pay::problem))
            .child(pay::main_button(
                "wallet-connect",
                "Connect",
                (!empty).then(|| cx.listener(|this, _, _, cx| this.connect(cx))),
            ))
            // The issue-#11 screen refused a private relay in the pasted
            // URI: name it, offer the consent. Allowing writes the SAME
            // ledger the relay allowlist uses, then retries (the input
            // still holds the URI).
            .when_some(screened, |d, verdicts| {
                let can_allow = verdicts.iter().all(RelayVerdict::can_allow);
                d.child(pay::problem(net_guard::relay_screen_notice(&verdicts)))
                    .when(can_allow, |d| {
                        d.child(
                            div().flex().child(
                                pay::button("wallet-allow-relay", "Allow and retry").on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        net_guard::allow_direct_relays(
                                            verdicts.iter().map(|v| v.host.as_str()),
                                        );
                                        this.connect(cx);
                                    }),
                                ),
                            ),
                        )
                    })
            })
            .child(pay::note(
                "With this connection, Satori can spend from your wallet, up to any limit you set there. It stays on this computer, with your other secrets.",
                false,
            ))
    }

    fn connected(&self, info: &WalletInfo, cx: &mut Context<Self>) -> Div {
        div()
            .w_full()
            .pt_4()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .children(info.balance_msat.map(|msat| {
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(40.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::ink()))
                            .child(grouped(msat / 1000)),
                    )
                    .child(pay::small("sats"))
            }))
            .child(pay::muted(connected_line(info)).text_center())
            .child(pay::note(
                "To add sats or see your payments, open your wallet app.",
                false,
            ))
            .child(
                pay::link("wallet-disconnect", "Disconnect wallet", theme::err()).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.core.disconnect_wallet();
                        cx.notify();
                    }),
                ),
            )
    }

    fn lightning(&self, cx: &mut Context<Self>) -> Div {
        match &self.status {
            Status::Disconnected => self.setup(cx),
            Status::Ready(info) => self.connected(info, cx),
            Status::Connecting => div()
                .w_full()
                .pt_8()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .child(
                    pay::muted("Reaching your wallet… If it asks, approve the connection there.")
                        .text_center(),
                )
                .child(
                    pay::link("wallet-cancel", "Disconnect wallet", theme::err()).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.core.disconnect_wallet();
                            cx.notify();
                        }),
                    ),
                ),
        }
    }
}

fn connected_line(info: &WalletInfo) -> String {
    if info.alias.is_empty() {
        "Connected".into()
    } else {
        format!("Connected to {}", info.alias)
    }
}

/// The Lightning wallet in one line, for Settings.
pub fn summary(status: &Status) -> String {
    match status {
        Status::Disconnected => "Not connected".into(),
        Status::Connecting => "Reaching your wallet…".into(),
        Status::Ready(info) => match info.balance_msat {
            Some(msat) => format!("{} · {}", connected_line(info), pay::sats(msat / 1000)),
            None => connected_line(info),
        },
    }
}

impl Render for WalletView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        pay::keep_focus(&self.focus, window, cx);
        let color = |on: bool| if on { theme::ink() } else { theme::muted() };
        let scruple = self.tab == WalletTab::Scruple;
        let view = cx.entity().downgrade();
        div()
            .id("wallet-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if pay::move_focus(ev, window, cx) {
                    cx.stop_propagation();
                } else if ev.keystroke.key == "enter"
                    && this.uri.read(cx).focus_handle(cx).is_focused(window)
                {
                    this.connect(cx);
                }
            }))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(460.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(pay::tabs(
                        "wallet-tab",
                        vec![
                            pay::Tab::new("Lightning", pay::bolt(color(!scruple), 14.)),
                            pay::Tab::new("Scruple", pay::scruple_mark(color(scruple), 14.)),
                        ],
                        usize::from(scruple),
                        move |i, _, cx| {
                            let tab = if i == 0 {
                                WalletTab::Lightning
                            } else {
                                WalletTab::Scruple
                            };
                            let _ = view.update(cx, |view, cx| view.show_tab(tab, cx));
                        },
                    ))
                    .child(if scruple {
                        self.scruple.clone().into_any_element()
                    } else {
                        self.lightning(cx).into_any_element()
                    }),
            )
    }
}
