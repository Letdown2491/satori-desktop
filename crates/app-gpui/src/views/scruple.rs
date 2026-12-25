//! The Scruple tab of the Wallet page (D188), ported from satori-android
//! 1.11.0's `ScrupleWalletScreen.kt`: set up or import a wallet, its
//! balance, sending and receiving, recent payments, and its settings.
//!
//! The 24 words are only in this view while their page is open, covered
//! until asked for, and wiped when it closes.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, Context, Div, Entity, EventEmitter, Focusable, FontWeight, Image, KeyDownEvent,
    Render, SharedString, Window, div, img, prelude::*, px, rgb,
};
use nostr::prelude::PublicKey;
use satori_core::manager::Core;
use satori_core::manager::scruple::ReceivingEdit;
use satori_core::scruple::wallet::Receiving;
use satori_core::scruple::{
    Direction, MintState, Problem, Record, RecordKind, RecordStatus, State, grouped, xsl,
};
use zeroize::Zeroizing;

use super::nav::Nav;
use super::{content, pay};
use crate::{icons, input::Input, theme};

const WORD_COUNT: usize = 24;
/// While a payment waits for the mint and the page is open.
const CHECK_EVERY: Duration = Duration::from_secs(10);
/// A QR code with more than this is too dense for a phone's camera.
const MAX_QR_LEN: usize = 1_200;
/// Recent payments on the first page.
const RECENT: usize = 5;

/// Keeps a view's copy of the Scruple wallet's state fresh.
pub fn follow<V: 'static>(
    core: &Arc<Core>,
    cx: &mut Context<V>,
    store: impl Fn(&mut V, State, &mut Context<V>) + 'static,
) {
    let mut rx = core.scruple().subscribe();
    cx.spawn(async move |this, cx| {
        while rx.changed().await.is_ok() {
            let state = rx.borrow_and_update().clone();
            let alive = this.update(cx, |view, cx| {
                store(view, state, cx);
                cx.notify();
            });
            if alive.is_err() {
                break;
            }
        }
    })
    .detach();
}

/// Opens the wallet if there is one and it isn't open. What goes wrong shows
/// up in its state.
pub fn open_wallet<V: 'static>(core: &Arc<Core>, cx: &mut Context<V>) {
    let state = core.scruple().state();
    if !state.exists || state.is_open() {
        return;
    }
    let core = Arc::clone(core);
    cx.spawn(async move |_, _| {
        let _ = core.scruple().open().await;
    })
    .detach();
}

#[derive(Debug, Clone, PartialEq)]
enum Page {
    /// The balance, or setting up a wallet when there's none.
    Home,
    Words {
        new: bool,
    },
    Ready {
        restored: Option<u64>,
    },
    Send,
    Receive,
    History,
    Settings,
    Record {
        id: String,
        from_history: bool,
    },
}

/// A question that has to be answered before going on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    Replace,
    Delete,
    /// Zaps couldn't be turned off first.
    DeleteAnyway,
}

pub struct ScrupleView {
    core: Arc<Core>,
    state: State,
    page: Page,
    /// Send and Receive: on-chain, or as eCash.
    as_ecash: bool,
    ask: Option<Ask>,
    busy: bool,
    /// How many times the Wallet page was left.
    left: usize,
    /// Whether the page is on screen.
    in_front: bool,
    error: Option<String>,
    phrase: Entity<Input>,
    mint: Entity<Input>,
    has_mint: bool,
    amount: Entity<Input>,
    address: Entity<Input>,
    token: Entity<Input>,
    /// The mint to send from or receive at, when there are several.
    mint_id: Option<String>,
    received: Option<u64>,
    words: Option<Zeroizing<String>>,
    words_shown: bool,
    /// The amount takes the keyboard on the next render.
    focus_amount: bool,
    /// The choice on the "wallet is ready" page.
    wants_zaps: bool,
    qr: Option<(String, Option<Arc<Image>>)>,
    copied: bool,
    asked_profiles: HashSet<PublicKey>,
}

impl EventEmitter<Nav> for ScrupleView {}

impl ScrupleView {
    pub fn new(core: Arc<Core>, cx: &mut Context<Self>) -> Self {
        crate::theme::watch(cx);
        crate::timefmt::watch(cx);
        cx.observe_global::<crate::input::NsecWarn>(|_, cx| cx.notify())
            .detach();
        let line = |placeholder: &str, cx: &mut Context<Self>| {
            let input = cx.new(|cx| {
                let mut i = Input::single_line(placeholder, cx).tab_stop();
                i.tripwire = true;
                i
            });
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input
        };
        let phrase = cx.new(|cx| {
            let mut i = Input::new(cx)
                .placeholder("Have a wallet? Enter its 24 words, with spaces between them.")
                .tab_stop();
            i.single_paragraph = true;
            i.tripwire = true;
            i.masked = true;
            i.secret = true;
            i
        });
        cx.observe(&phrase, |_, _, cx| cx.notify()).detach();
        let token = cx.new(|cx| {
            let mut i = Input::new(cx)
                .placeholder("Paste eCash. It starts with scash.")
                .tab_stop();
            i.single_paragraph = true;
            i.tripwire = true;
            i.secret = true;
            i
        });
        cx.observe(&token, |this, token, cx| {
            // Typing starts over. The field also empties by itself once the
            // eCash is in.
            if !token.read(cx).content.is_empty() {
                this.received = None;
            }
            cx.notify();
        })
        .detach();
        let amount = cx.new(|cx| {
            let mut i = Input::amount_line("Amount in grains", cx);
            i.centered = true;
            i
        });
        cx.observe(&amount, |_, _, cx| cx.notify()).detach();
        let mint = line("Mint address", cx);
        let address = line("Scruple address", cx);
        let mut view = Self {
            state: core.scruple().state(),
            page: Page::Home,
            as_ecash: false,
            ask: None,
            busy: false,
            left: 0,
            in_front: false,
            error: None,
            phrase,
            mint,
            has_mint: false,
            amount,
            address,
            token,
            mint_id: None,
            received: None,
            words: None,
            words_shown: false,
            focus_amount: false,
            wants_zaps: true,
            qr: None,
            copied: false,
            asked_profiles: HashSet::new(),
            core,
        };
        follow(&view.core, cx, Self::on_state);
        open_wallet(&view.core, cx);
        view.want_profiles(cx);
        view.check(cx);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CHECK_EVERY).await;
                let alive = this.update(cx, |view, cx| {
                    if view.in_front && view.state.records.iter().any(Record::is_waiting_for_mint) {
                        view.check(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        view
    }

    fn on_state(&mut self, state: State, cx: &mut Context<Self>) {
        // Another account's words, amounts and payments don't belong here.
        // Nor does a page of a wallet that has been deleted.
        if state.account != self.state.account || (self.state.exists && !state.exists) {
            self.show(Page::Home, cx);
        }
        self.state = state;
        self.want_profiles(cx);
    }

    /// Asks the mint how things stand.
    fn check(&self, cx: &mut Context<Self>) {
        if !self.state.exists {
            return;
        }
        let core = Arc::clone(&self.core);
        cx.spawn(async move |_, _| {
            let _ = core.scruple().refresh().await;
        })
        .detach();
    }

    fn want_profiles(&mut self, cx: &mut Context<Self>) {
        let unknown: Vec<PublicKey> = self
            .state
            .records
            .iter()
            .filter_map(|r| PublicKey::from_hex(r.person.as_deref()?).ok())
            .filter(|pk| self.core.profile_of(pk).is_none() && self.asked_profiles.insert(*pk))
            .collect();
        if unknown.is_empty() {
            return;
        }
        let mut rx = self.core.ensure_profiles(unknown);
        cx.spawn(async move |this, cx| {
            while rx.recv().await.is_some() {}
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    // --- moving around ------------------------------------------------------

    fn show(&mut self, page: Page, cx: &mut Context<Self>) {
        // The words don't stay behind.
        self.words = None;
        self.words_shown = false;
        self.phrase.update(cx, |i, cx| {
            i.clear(cx);
            i.masked = true;
        });
        self.token.update(cx, Input::clear);
        self.qr = None;
        if matches!(page, Page::Send | Page::Receive) {
            let first = if page == Page::Receive { 1_000_000 } else { 0 };
            self.as_ecash = false;
            self.mint_id = None;
            self.received = None;
            self.address.update(cx, Input::clear);
            self.amount.update(cx, |i, cx| match first {
                0 => i.clear(cx),
                n => i.seed_amount(n, cx),
            });
        }
        self.focus_amount = matches!(page, Page::Send | Page::Receive);
        self.ask = None;
        self.error = None;
        self.copied = false;
        self.page = page;
        cx.notify();
    }

    /// The words are gone as soon as nobody is looking at them.
    pub fn hide_words(&mut self, cx: &mut Context<Self>) {
        self.left += 1;
        self.in_front = false;
        self.qr = None;
        if let Page::Words { new } = self.page {
            let to = if new {
                Page::Ready { restored: None }
            } else {
                Page::Settings
            };
            self.show(to, cx);
        }
    }

    /// Back, one step. False on the first page: the Wallet page closes.
    pub fn step_back(&mut self, cx: &mut Context<Self>) -> bool {
        if self.ask.take().is_some() {
            cx.notify();
            return true;
        }
        let to = match &self.page {
            Page::Home => return false,
            // Not marked as saved, so the reminder stays.
            Page::Words { new: true } => Page::Ready { restored: None },
            Page::Words { new: false } => Page::Settings,
            Page::Record {
                from_history: true, ..
            } => Page::History,
            _ => Page::Home,
        };
        self.show(to, cx);
        true
    }

    /// Runs something with the wallet, one at a time. It carries on if you go
    /// to another page, and then its answer doesn't take you back: the balance
    /// and the history show what came of it.
    fn run<T: 'static, E: std::fmt::Display + 'static>(
        &mut self,
        work: impl Future<Output = Result<T, E>> + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let account = self.state.account.clone();
        let asked_from = self.page.clone();
        cx.spawn(async move |this, cx| {
            let done = work.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                cx.notify();
                // An answer for the account before this one says nothing.
                if view.core.scruple().with_state(|s| s.account != account)
                    || view.page != asked_from
                {
                    return;
                }
                match done {
                    Ok(v) => then(view, v, cx),
                    Err(e) => view.error = Some(e.to_string()),
                }
            });
        })
        .detach();
    }

    // --- what the buttons do ------------------------------------------------

    fn create(&mut self, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        let left = self.left;
        self.run(
            async move { core.scruple().create().await },
            move |view, (), cx| {
                // Without anyone looking, the reminder asks for them later.
                if view.left == left {
                    view.show_words(true, cx);
                }
            },
            cx,
        );
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        let phrase = Zeroizing::new(self.phrase.read(cx).content.clone());
        let mint = self.mint.read(cx).content.trim().to_string();
        let mints = Vec::from_iter((self.has_mint && !mint.is_empty()).then_some(mint));
        let core = Arc::clone(&self.core);
        self.run(
            async move { core.scruple().restore(phrase, mints).await },
            |view, found, cx| {
                view.wants_zaps = true;
                view.show(
                    Page::Ready {
                        restored: Some(found),
                    },
                    cx,
                );
            },
            cx,
        );
    }

    fn show_words(&mut self, new: bool, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        let left = self.left;
        self.run(
            async move { core.scruple().words().await },
            move |view, words, cx| {
                if view.left != left {
                    return;
                }
                view.wants_zaps = true;
                view.show(Page::Words { new }, cx);
                view.words = Some(words);
            },
            cx,
        );
    }

    fn words_saved(&mut self, new: bool, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        self.run(
            async move { core.scruple().mark_words_saved().await },
            move |view, (), cx| {
                let to = if new {
                    Page::Ready { restored: None }
                } else {
                    Page::Settings
                };
                view.show(to, cx);
            },
            cx,
        );
    }

    /// Turns zaps on or off. That also finishes the setup.
    fn set_receiving(&mut self, on: bool, replace: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let asked = self.core.set_scruple_receiving(on, replace);
        self.run(
            async move {
                asked
                    .await
                    .unwrap_or_else(|_| Err(Problem::Other.to_string()))
            },
            |view, edit, cx| match edit {
                ReceivingEdit::Saved => {
                    if matches!(view.page, Page::Ready { .. }) {
                        view.show(Page::Home, cx);
                    }
                }
                ReceivingEdit::AnotherWallet => view.ask = Some(Ask::Replace),
            },
            cx,
        );
    }

    fn add_mint(&mut self, cx: &mut Context<Self>) {
        let url = self.mint.read(cx).content.trim().to_string();
        let core = Arc::clone(&self.core);
        self.run(
            async move { core.scruple().join_mint(&url).await },
            |view, (), cx| {
                view.has_mint = false;
                view.mint.update(cx, Input::clear);
            },
            cx,
        );
    }

    /// Turns zaps off first, or people would pay a wallet that's gone.
    fn delete(&mut self, anyway: bool, cx: &mut Context<Self>) {
        self.ask = None;
        let core = Arc::clone(&self.core);
        let receiving = self.state.receiving;
        let account = self.state.account.clone().unwrap_or_default();
        self.run(
            async move {
                if !anyway && receiving != Receiving::Off {
                    let off = core.set_scruple_receiving(false, false).await;
                    // Another wallet's zaps aren't this one's to turn off.
                    if !matches!(off, Ok(Ok(_))) {
                        return Ok(false);
                    }
                }
                core.scruple().delete(&account).await.map(|()| true)
            },
            |view, deleted, cx| {
                if deleted {
                    view.show(Page::Home, cx);
                } else {
                    view.ask = Some(Ask::DeleteAnyway);
                }
            },
            cx,
        );
    }

    fn open_payment(&mut self, record: Record, cx: &mut Context<Self>) {
        self.show(
            Page::Record {
                id: record.id,
                from_history: false,
            },
            cx,
        );
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let Some(mint) = self.current_mint().map(|m| m.id.clone()) else {
            return;
        };
        let amount = self.amount.read(cx).amount();
        let address = self.address.read(cx).content.trim().to_string();
        let as_ecash = self.as_ecash;
        let core = Arc::clone(&self.core);
        self.run(
            async move {
                if as_ecash {
                    core.scruple().send_token(amount, &mint).await
                } else {
                    core.scruple().withdraw(&address, amount, &mint).await
                }
            },
            |view, record, cx| view.open_payment(record, cx),
            cx,
        );
    }

    fn receive(&mut self, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        if self.as_ecash {
            let token = Zeroizing::new(self.token.read(cx).content.clone());
            self.run(
                async move { core.scruple().receive_token(&token).await },
                |view, got, cx| {
                    view.token.update(cx, Input::clear);
                    view.received = Some(got);
                },
                cx,
            );
            return;
        }
        let Some(mint) = self.current_mint().map(|m| m.id.clone()) else {
            return;
        };
        let amount = self.amount.read(cx).amount();
        self.run(
            async move { core.scruple().request_deposit(amount, &mint).await },
            |view, record, cx| view.open_payment(record, cx),
            cx,
        );
    }

    fn retry(&mut self, id: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let tried = self.core.retry_scruple(id);
        self.run(
            async move { tried.await.unwrap_or(Err(Problem::Other)) },
            |_, (), _| {},
            cx,
        );
    }

    fn copy(&mut self, text: String, shares: Option<String>, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.copied = true;
        cx.notify();
        let core = Arc::clone(&self.core);
        cx.spawn(async move |this, cx| {
            if let Some(id) = shares {
                let _ = core.scruple().mark_shared(&id).await;
            }
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |view, cx| {
                view.copied = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn current_mint(&self) -> Option<&MintState> {
        let mints = &self.state.mints;
        mints
            .iter()
            .find(|m| Some(&m.id) == self.mint_id.as_ref())
            .or_else(|| mints.iter().max_by_key(|m| m.balance))
    }

    fn name_of(&self, person: Option<&str>) -> String {
        person
            .and_then(|p| PublicKey::from_hex(p).ok())
            .map(|pk| content::display_name(self.core.profile_of(&pk).as_ref(), &pk))
            .unwrap_or_else(|| "someone".into())
    }

    // --- pages --------------------------------------------------------------

    fn error_line(&self) -> Option<Div> {
        self.error.clone().map(pay::problem)
    }

    /// Paste and Show, under a field for something secret.
    fn field_buttons(&self, input: &Entity<Input>, hides: bool, cx: &mut Context<Self>) -> Div {
        let (paste, show) = (input.clone(), input.clone());
        let masked = input.read(cx).masked;
        div()
            .flex()
            .gap_2()
            .child(
                pay::button("field-paste", "Paste")
                    .on_click(cx.listener(move |_, _, _, cx| paste.update(cx, Input::paste_all))),
            )
            .when(hides, |d| {
                d.child(
                    pay::button("field-show", if masked { "Show" } else { "Hide" }).on_click(
                        cx.listener(move |_, _, _, cx| {
                            show.update(cx, |i, cx| {
                                i.masked = !i.masked;
                                cx.notify();
                            });
                        }),
                    ),
                )
            })
    }

    fn home(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        if !state.exists {
            return self.setup(cx);
        }
        let mut page = column();
        if !state.words_saved && state.is_open() {
            page = page.child(
                pay::note("You haven't saved your 24 words yet.", true).child(
                    div().pt_1().flex().child(
                        pay::button("scruple-save-words", "Save them")
                            .on_click(cx.listener(|this, _, _, cx| this.show_words(false, cx))),
                    ),
                ),
            );
        }
        if let Some(p) = state.waiting_for {
            let zaps = pay::count(state.waiting, "zap is", "zaps are");
            page = page.child(pay::note(
                format!("{zaps} waiting to be collected. {}", p.message()),
                true,
            ));
        }
        if !state.is_open() {
            return match state.problem {
                Some(p) if !self.busy => page
                    .child(pay::problem(p.message()).text_center())
                    .child(pay::main_button(
                        "scruple-open",
                        "Try again",
                        Some(cx.listener(|this, _, _, cx| {
                            let core = Arc::clone(&this.core);
                            this.run(
                                async move { core.scruple().open().await },
                                // The state has what went wrong.
                                |_, (), _| {},
                                cx,
                            );
                        })),
                    ))
                    .child(self.delete_row(cx)),
                _ => page.child(pay::muted("Opening your wallet…").text_center().py_8()),
            };
        }
        let moving = state.leaving + state.unfinished;
        page = page
            .child(balance(state.balance))
            .when(moving > 0, |d| {
                d.child(
                    pay::small(format!(
                        "{} set aside for a payment that isn't finished. What isn't used comes back.",
                        pay::grains(moving)
                    ))
                    .text_center(),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .gap_2()
                    .child(
                        pay::button("scruple-send", "Send")
                            .on_click(cx.listener(|this, _, _, cx| this.show(Page::Send, cx))),
                    )
                    .child(
                        pay::button("scruple-receive", "Receive")
                            .on_click(cx.listener(|this, _, _, cx| this.show(Page::Receive, cx))),
                    )
                    .child(
                        pay::button("scruple-settings", "Settings")
                            .on_click(cx.listener(|this, _, _, cx| this.show(Page::Settings, cx))),
                    ),
            );
        let shown: Vec<&Record> = shown(&state.records).take(RECENT + 1).collect();
        if !shown.is_empty() {
            let more = shown.len() > RECENT;
            page = page
                .child(
                    div()
                        .w_full()
                        .pt_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(pay::small("Recent payments"))
                        .when(more, |d| {
                            d.child(
                                pay::link("scruple-history", "View all", theme::muted()).on_click(
                                    cx.listener(|this, _, _, cx| this.show(Page::History, cx)),
                                ),
                            )
                        }),
                )
                .child(self.record_list(shown.into_iter().take(RECENT), false, cx));
        }
        page
    }

    fn setup(&self, cx: &mut Context<Self>) -> Div {
        let count = word_count(&self.phrase.read(cx).content);
        let importing = count > 0;
        let can_import = count == WORD_COUNT && !self.busy;
        column()
            .child(
                column()
                    .items_center()
                    .gap_1()
                    .child(pay::scruple_mark(theme::ink(), 36.))
                    .child(pay::title("Scruple eCash"))
                    .child(
                        pay::muted("A small wallet inside Satori, for zaps in Scruple (XSL).")
                            .text_center(),
                    ),
            )
            .when(!importing, |d| {
                d.child(
                    pay::panel()
                        .p_3()
                        .gap_2()
                        .child(heading("New to Scruple?"))
                        .child(pay::muted(
                            "Satori makes a wallet on this computer and shows you 24 words to write down.",
                        ))
                        .child(pay::main_button(
                            "scruple-create",
                            if self.busy {
                                "Creating your wallet…"
                            } else {
                                "Create wallet"
                            },
                            (!self.busy).then(|| cx.listener(|this, _, _, cx| this.create(cx))),
                        )),
                )
            })
            .child(
                pay::panel()
                    .p_3()
                    .gap_2()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .justify_between()
                            .child(heading("Import a wallet"))
                            .when(importing, |d| {
                                d.child(
                                    pay::small(format!("{count} of {WORD_COUNT} words"))
                                        .when(count == WORD_COUNT, |d| {
                                            d.text_color(rgb(theme::ok()))
                                        }),
                                )
                            }),
                    )
                    .child(
                        pay::field("scruple-phrase", &self.phrase, Some(76.))
                            .bg(rgb(theme::washi())),
                    )
                    .child(self.field_buttons(&self.phrase, true, cx))
                    .when(importing, |d| {
                        d.child(pay::note(
                            "Use these words in one app at a time. With two apps spending from them, a payment can fail or money can get lost.",
                            true,
                        ))
                        .child(pay::note(
                            "Finds the Scruple eCash these words hold, including from Scroop and the Scruple app. On-chain XSL stays where it is.",
                            false,
                        ))
                        .child(pay::note(
                            "The words stay on this computer, encrypted. Satori never sends them anywhere.",
                            false,
                        ))
                        .child(if self.has_mint {
                            pay::field("scruple-mint", &self.mint, None)
                                .bg(rgb(theme::washi()))
                                .into_any_element()
                        } else {
                            div()
                                .flex()
                                .child(
                                    pay::link(
                                        "scruple-other-mint",
                                        "Used another mint? Add its address",
                                        theme::muted(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.has_mint = true;
                                        cx.notify();
                                    })),
                                )
                                .into_any_element()
                        })
                    })
                    .children(pay::key_warning(cx))
                    .when(importing, |d| {
                        d.child(pay::main_button(
                            "scruple-import",
                            if self.busy {
                                "Looking for your eCash…"
                            } else {
                                "Import wallet"
                            },
                            can_import.then(|| cx.listener(|this, _, _, cx| this.restore(cx))),
                        ))
                    }),
            )
            .children(self.error_line())
            .when(!importing, |d| {
                d.child(pay::note(
                    "Your balance is held by a mint, scruple.grownostr.org. It's run by 5 operators, and 4 have to agree on every payment.",
                    false,
                ))
                .child(experimental())
            })
    }

    fn words_page(&self, new: bool, cx: &mut Context<Self>) -> Div {
        let shown = self.words_shown;
        let saved = self.state.words_saved;
        let cells = self
            .words
            .iter()
            .flat_map(|w| w.split_whitespace())
            .enumerate()
            .map(|(i, word)| {
                div().w(gpui::relative(1. / 3.)).p(px(3.)).child(
                    div()
                        .w_full()
                        .flex()
                        .gap_2()
                        .px_2()
                        .py_1p5()
                        .rounded(px(theme::R_EMBED))
                        .bg(rgb(theme::panel()))
                        .text_size(px(theme::T_UI))
                        .child(
                            div()
                                .w(px(18.))
                                .flex_none()
                                .text_color(rgb(theme::muted()))
                                .child(format!("{}", i + 1)),
                        )
                        // Never shortened: a word cut off is money lost.
                        .child(div().min_w_0().child(if shown {
                            SharedString::from(word.to_string())
                        } else {
                            "•••••".into()
                        })),
                )
            });
        column()
            .child(pay::title(if saved {
                "Your 24 words"
            } else {
                "Write down these 24 words"
            }))
            .child(pay::muted(
                "They're the only way to get your balance back if you lose this computer. Anyone who has them can spend it.",
            ))
            .child(div().w_full().flex().flex_wrap().children(cells))
            .child(
                div().flex().child(
                    pay::button("words-show", if shown { "Hide words" } else { "Show words" })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.words_shown = !this.words_shown;
                            cx.notify();
                        })),
                ),
            )
            .child(pay::note(
                "Paper is safest. Make sure nobody can see your screen, and don't take a screenshot.",
                false,
            ))
            .children(self.error_line())
            .when(!saved, |d| {
                d.child(pay::main_button(
                    "words-saved",
                    "I've written them down",
                    // Nobody writes down what they haven't seen.
                    (shown && !self.busy)
                        .then(|| cx.listener(move |this, _, _, cx| this.words_saved(new, cx))),
                ))
            })
            .when(new, |d| {
                d.child(
                    div().w_full().flex().justify_center().child(
                        pay::link("words-later", "Remind me later", theme::muted()).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.step_back(cx);
                            }),
                        ),
                    ),
                )
            })
    }

    fn ready(&self, restored: Option<u64>, cx: &mut Context<Self>) -> Div {
        let wants = self.wants_zaps;
        let mints: Vec<&str> = self.state.mints.iter().map(MintState::host).collect();
        let page = column()
            .items_center()
            .pt_4()
            .child(pay::scruple_mark(theme::ink(), 40.))
            .child(pay::title(match restored {
                None => "Your wallet is ready",
                Some(_) => "Your wallet is back",
            }));
        match restored {
            None => page.child(
                pay::muted("Add some XSL to start zapping, or wait for someone to zap you.")
                    .text_center(),
            ),
            Some(found) => page
                .child(balance(found))
                .when(!mints.is_empty(), |d| {
                    d.child(pay::small(format!("Found on {}", mints.join(", "))))
                }),
        }
        .child(pay::switch_row(
            "ready-receiving",
            "Get zapped in Scruple",
            GET_ZAPPED,
            wants,
            (!self.busy).then(|| {
                cx.listener(move |this, _, _, cx| {
                    this.wants_zaps = !wants;
                    cx.notify();
                })
            }),
        ))
        .child(pay::note(
            "If another app, such as Scroop, set up a different Scruple key for you, Satori asks before replacing it.",
            false,
        ))
        .children(self.question(cx))
        .children(self.error_line())
        .child(pay::main_button(
            "ready-done",
            if self.busy { "Publishing…" } else { "Done" },
            (!self.busy && self.ask.is_none()).then(|| {
                cx.listener(move |this, _, _, cx| {
                    if this.wants_zaps && this.state.receiving != Receiving::On {
                        this.set_receiving(true, false, cx);
                    } else {
                        this.show(Page::Home, cx);
                    }
                })
            }),
        ))
        .when(self.error.is_some(), |d| {
            d.child(
                pay::link("ready-skip", "Do this later", theme::muted())
                    .on_click(cx.listener(|this, _, _, cx| this.show(Page::Home, cx))),
            )
        })
    }

    fn chain_or_ecash(&self, cx: &mut Context<Self>) -> Div {
        let view = cx.entity().downgrade();
        pay::tabs(
            "scruple-way",
            vec![pay::Tab::text("On-chain"), pay::Tab::text("eCash")],
            usize::from(self.as_ecash),
            move |i, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.as_ecash = i == 1;
                    view.focus_amount = view.page == Page::Send || i == 0;
                    view.error = None;
                    cx.notify();
                });
            },
        )
    }

    /// Shown once there's more than one mint to pick from.
    fn mint_picker(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.state.mints.len() < 2 {
            return None;
        }
        let current = self.current_mint().map(|m| m.id.clone());
        Some(
            pay::panel().children(self.state.mints.iter().enumerate().map(|(i, m)| {
                let on = current.as_ref() == Some(&m.id);
                let id = m.id.clone();
                pay::control(format!("mint-{i}"), m.host().to_string())
                    .aria_selected(on)
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded(px(theme::R_MEDIA))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(theme::T_UI))
                            .child(m.host().to_string())
                            .child(pay::small(format!("Balance {}", pay::grains(m.balance)))),
                    )
                    .when(on, |d| d.child(icons::check_icon(theme::vermilion())))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mint_id = Some(id.clone());
                        cx.notify();
                    }))
            })),
        )
    }

    fn send_page(&self, cx: &mut Context<Self>) -> Div {
        let amount = self.amount.read(cx).amount();
        let address = self.address.read(cx).content.trim().to_string();
        let good_address = self.core.scruple().is_address(&address);
        let mint = self.current_mint();
        let ready = mint.is_some() && amount > 0 && !self.busy && (self.as_ecash || good_address);
        let label = match (self.busy, self.as_ecash) {
            (true, true) => "Creating…",
            (true, false) => "Sending…",
            (false, true) => "Create eCash",
            (false, false) => "Send",
        };
        column()
            .child(pay::title("Send"))
            .child(self.chain_or_ecash(cx))
            .child(pay::amount_field(&self.amount, pay::grains_unit(amount), cx))
            .children(self.mint_picker(cx))
            .when(!self.as_ecash, |d| {
                d.child(pay::field("scruple-address", &self.address, None))
                    .when(!address.is_empty() && !good_address, |d| {
                        d.child(pay::problem(Problem::BadAddress.message()))
                    })
                    .children(mint.map(|m| {
                        pay::note(
                            format!(
                                "At least {}. Up to {} more pay network fees. More of your balance can be held until the payment is sent, and what isn't used comes back.",
                                pay::grains(m.min_withdrawal),
                                grouped(m.withdrawal_fee)
                            ),
                            false,
                        )
                    }))
            })
            .when(self.as_ecash, |d| {
                d.child(pay::note(
                    "Makes a piece of text that is the money. Whoever pastes it into their Scruple wallet first gets it.",
                    false,
                ))
            })
            .children(pay::key_warning(cx))
            .children(self.error_line())
            .child(pay::main_button(
                "scruple-send-go",
                label,
                ready.then(|| cx.listener(|this, _, _, cx| this.send(cx))),
            ))
            .child(
                pay::small(format!("Balance {}", pay::grains(mint.map_or(0, |m| m.balance))))
                    .text_center(),
            )
    }

    fn receive_page(&self, cx: &mut Context<Self>) -> Div {
        let amount = self.amount.read(cx).amount();
        let mint = self.current_mint();
        let page = column()
            .child(pay::title("Receive"))
            .child(self.chain_or_ecash(cx));
        let (page, ready, label) = if self.as_ecash {
            let empty = self.token.read(cx).content.trim().is_empty();
            let page = page
                .child(pay::field("scruple-token", &self.token, Some(92.)))
                .child(self.field_buttons(&self.token, false, cx))
                .children(self.received.map(|n| {
                    pay::muted(format!("{} received", pay::grains(n))).text_color(rgb(theme::ok()))
                }));
            (page, !empty, "Receive")
        } else {
            let page = page
                .child(pay::amount_field(
                    &self.amount,
                    pay::grains_unit(amount),
                    cx,
                ))
                .children(self.mint_picker(cx))
                .children(mint.map(|m| {
                    pay::note(
                        format!(
                            "At least {}. Send exactly this amount to the address you get.",
                            pay::grains(m.min_deposit)
                        ),
                        false,
                    )
                }));
            let enough = mint.is_some_and(|m| amount >= m.min_deposit);
            (page, enough, "Get an address")
        };
        page.children(pay::key_warning(cx))
            .children(self.error_line())
            .child(pay::main_button(
                "scruple-receive-go",
                if self.busy { "Working…" } else { label },
                (ready && !self.busy).then(|| cx.listener(|this, _, _, cx| this.receive(cx))),
            ))
    }

    fn history(&self, cx: &mut Context<Self>) -> Div {
        column()
            .child(pay::title("Payments"))
            .child(self.record_list(shown(&self.state.records), true, cx))
    }

    fn record_list<'a>(
        &self,
        records: impl Iterator<Item = &'a Record>,
        from_history: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .w_full()
            .flex()
            .flex_col()
            .children(records.map(|r| self.record_row(r, from_history, cx)))
    }

    fn record_row(&self, r: &Record, from_history: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = r.id.clone();
        let title = self.record_title(r);
        let status = status(r);
        let when = crate::timefmt::stamp(r.created_at, cx);
        let done = r.status == RecordStatus::Done;
        let amount = signed_amount(r);
        let glyph = match r.kind {
            RecordKind::ZapSent | RecordKind::ZapReceived => pay::bolt(theme::muted(), 16.),
            _ => pay::scruple_mark(theme::muted(), 16.),
        };
        pay::control(
            format!("record-{}", r.id),
            format!("{title}, {amount} grains, {}", status.unwrap_or(&when)),
        )
        .w_full()
        .flex()
        .items_center()
        .gap_3()
        .px_1()
        .py_2()
        .rounded(px(theme::R_EMBED))
        .hover(|s| s.bg(theme::hover_wash()))
        .on_click(cx.listener(move |this, _, _, cx| {
            let id = id.clone();
            this.show(Page::Record { id, from_history }, cx);
        }))
        .child(glyph)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme::T_BODY))
                        .text_color(rgb(theme::ink()))
                        .child(title),
                )
                .child(
                    pay::small(status.map_or(when, str::to_string))
                        .when(r.is_undelivered(), |d| d.text_color(rgb(theme::err()))),
                ),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(theme::T_BODY))
                // Not in the balance, or not any more.
                .text_color(rgb(if done { theme::ink() } else { theme::muted() }))
                .child(amount),
        )
        .into_any_element()
    }

    fn record_title(&self, r: &Record) -> String {
        match r.kind {
            RecordKind::ZapSent => format!("Zap to {}", self.name_of(r.person.as_deref())),
            RecordKind::ZapReceived => format!("Zap from {}", self.name_of(r.person.as_deref())),
            RecordKind::TokenSent => "Sent as eCash".into(),
            RecordKind::TokenReceived => "Received as eCash".into(),
            RecordKind::Deposit if r.status == RecordStatus::Done => "Added from on-chain".into(),
            RecordKind::Deposit => "On-chain deposit".into(),
            RecordKind::Withdrawal => "Sent on-chain".into(),
        }
    }

    fn record_page(&mut self, id: &str, cx: &mut Context<Self>) -> Div {
        let Some(r) = self.state.record(id).cloned() else {
            return column().child(pay::muted("This payment isn't in your wallet any more."));
        };
        let waiting = r.is_pending();
        let copyable = copyable(&r);
        let qr = copyable
            .as_ref()
            .filter(|t| r.kind != RecordKind::Withdrawal && t.len() <= MAX_QR_LEN)
            .and_then(|t| self.qr_of(t));
        let says = match r.kind {
            RecordKind::Deposit if waiting => Some(
                "Send the exact amount to this address. It shows up here once the network confirms it.",
            ),
            RecordKind::Withdrawal if waiting => Some(
                "The mint sends this in batches, so it can take a while. Fees that aren't used come back.",
            ),
            RecordKind::TokenSent if r.token.is_some() => Some(
                "Anyone who sees this can take the money. If nobody has used it, you can paste it under Receive to get it back.",
            ),
            // Trying again just said it.
            _ if r.is_undelivered() && self.error.is_none() => Some(if r.is_elsewhere() {
                "Delivered to public relays, but not to theirs yet, so they may not see it. Satori keeps trying for a week."
            } else if r.zap.as_ref().is_none_or(|z| z.signed.is_none()) {
                Problem::NotSigned.message()
            } else {
                "The money is set aside, but no relay took the zap yet."
            }),
            _ => None,
        };
        let when = crate::timefmt::stamp(r.created_at, cx);
        let line = match status(&r) {
            Some(s) => format!("{when} · {s}"),
            None => when,
        };
        let shares = (r.kind == RecordKind::TokenSent).then(|| r.id.clone());
        column()
            .items_center()
            .child(pay::title(self.record_title(&r)).text_center())
            .child(balance(r.amount))
            .child(pay::small(line))
            .when(!r.message.is_empty(), |d| {
                d.child(
                    div()
                        .w_full()
                        .text_center()
                        .text_size(px(theme::t_body()))
                        .text_color(rgb(theme::ink()))
                        .child(r.message.clone()),
                )
            })
            .children(qr.map(|code| {
                div()
                    .rounded(px(theme::R_MEDIA))
                    .overflow_hidden()
                    .child(img(code).size(px(240.)))
            }))
            .children(copyable.as_ref().map(|t| {
                let short: String = if t.len() > 160 {
                    format!("{}…", t.chars().take(160).collect::<String>())
                } else {
                    t.clone()
                };
                pay::panel()
                    .p_2()
                    .font_family(theme::MONO)
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::ink()))
                    // Unbroken text: wrap anywhere.
                    .child(
                        short
                            .chars()
                            .flat_map(|c| [c, '\u{200B}'])
                            .collect::<String>(),
                    )
            }))
            .children(says.map(|s| pay::muted(s).text_center()))
            .children(self.error_line())
            .when_some(copyable, |d, text| {
                let label = match (self.copied, r.kind) {
                    (true, _) => "Copied",
                    (_, RecordKind::TokenSent) => "Copy eCash",
                    _ => "Copy address",
                };
                d.child(pay::main_button(
                    "record-copy",
                    label,
                    Some(cx.listener(move |this, _, _, cx| {
                        this.copy(text.clone(), shares.clone(), cx);
                    })),
                ))
            })
            .when(r.is_undelivered(), |d| {
                let id = r.id.clone();
                d.child(pay::main_button(
                    "record-retry",
                    if self.busy { "Trying…" } else { "Try again" },
                    (!self.busy)
                        .then(|| cx.listener(move |this, _, _, cx| this.retry(id.clone(), cx))),
                ))
            })
    }

    fn qr_of(&mut self, text: &str) -> Option<Arc<Image>> {
        if self.qr.as_ref().is_none_or(|(t, _)| t != text) {
            self.qr = Some((text.to_string(), super::login::qr_image(text)));
        }
        self.qr.as_ref().and_then(|(_, image)| image.clone())
    }

    fn settings(&self, cx: &mut Context<Self>) -> Div {
        let receiving = self.state.receiving;
        let on = receiving == Receiving::On;
        let mints = self.state.mints.iter().map(|m| {
            div()
                .w_full()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(theme::hairline()))
                .text_size(px(theme::T_UI))
                .text_color(rgb(theme::ink()))
                .child(m.host().to_string())
                .child(pay::small(format!(
                    "{} · {} of {} operators must agree",
                    pay::grains(m.balance),
                    m.threshold,
                    m.operators
                )))
        });
        let has_mint = self.has_mint;
        let typed = !self.mint.read(cx).content.trim().is_empty();
        column()
            .child(pay::title("Scruple settings"))
            .child(pay::switch_row(
                "scruple-receiving",
                "Get zapped in Scruple",
                GET_ZAPPED,
                on,
                (!self.busy && self.state.can_zap() && self.ask.is_none()).then(|| {
                    cx.listener(move |this, _, _, cx| this.set_receiving(!on, false, cx))
                }),
            ))
            .when(
                receiving == Receiving::AnotherWallet && self.ask.is_none(),
                |d| {
                    d.child(pay::note(
                        "Your zaps go to a wallet another app set up. Turn this on to get them here instead.",
                        false,
                    ))
                },
            )
            .when(self.ask == Some(Ask::Replace), |d| {
                d.children(self.question(cx))
            })
            .children(self.error_line())
            .child(
                div().flex().child(
                    pay::button("scruple-words", "Show my 24 words")
                        .on_click(cx.listener(|this, _, _, cx| this.show_words(false, cx))),
                ),
            )
            .child(pay::small("Mints").pt_2())
            .child(
                pay::panel().children(mints).child(
                    div()
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when(!has_mint, |d| {
                            d.child(div().flex().child(
                                pay::button("scruple-add-mint", "Add a mint").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.has_mint = true;
                                        cx.notify();
                                    }),
                                ),
                            ))
                        })
                        .when(has_mint, |d| {
                            d.child(pay::muted(
                                "A mint holds the money you keep there, and could lose or keep it. Only add one you trust.",
                            ))
                            .child(
                                pay::field("scruple-new-mint", &self.mint, None)
                                    .bg(rgb(theme::washi())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(pay::button("mint-cancel", "Cancel").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.has_mint = false;
                                            this.error = None;
                                            this.mint.update(cx, Input::clear);
                                            cx.notify();
                                        }),
                                    ))
                                    .when(typed && !self.busy, |d| {
                                        d.child(pay::button("mint-add", "Add").on_click(
                                            cx.listener(|this, _, _, cx| this.add_mint(cx)),
                                        ))
                                    }),
                            )
                        }),
                ),
            )
            .child(experimental())
            .child(self.delete_row(cx))
    }

    fn delete_row(&self, cx: &mut Context<Self>) -> Div {
        div()
            .w_full()
            .pt_2()
            .flex()
            .flex_col()
            .items_start()
            .when(self.ask.is_none(), |d| {
                d.child(
                    pay::link(
                        "scruple-delete",
                        "Delete wallet from this computer",
                        theme::err(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ask = Some(Ask::Delete);
                        this.error = None;
                        cx.notify();
                    })),
                )
            })
            .when(
                matches!(self.ask, Some(Ask::Delete | Ask::DeleteAnyway)),
                |d| d.children(self.question(cx)),
            )
    }

    fn question(&self, cx: &mut Context<Self>) -> Option<Div> {
        let ask = self.ask?;
        let no = match ask {
            Ask::Replace => "Keep the other one",
            _ => "Cancel",
        };
        let yes = match ask {
            Ask::Replace => "Replace",
            Ask::Delete => "Delete wallet",
            Ask::DeleteAnyway => "Delete anyway",
        };
        let (title, body) = match ask {
            Ask::Replace => (
                "Replace your other Scruple wallet?",
                "Another app set up a different wallet for your zaps. If you replace it, new zaps come here. Zaps already sent to the other wallet stay there.".to_string(),
            ),
            Ask::Delete => ("Delete this wallet?", delete_warning(&self.state)),
            Ask::DeleteAnyway => (
                "Delete this wallet?",
                "Couldn't turn off zaps in Scruple. If you delete the wallet now, people can still zap it, and you'd need your 24 words to get that money.".to_string(),
            ),
        };
        let danger = theme::vermilion();
        Some(pay::question(
            title,
            body,
            vec![
                pay::button("ask-no", no)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ask = None;
                        // Keeping the other wallet finishes the setup.
                        if matches!(this.page, Page::Ready { .. }) {
                            this.show(Page::Home, cx);
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
                pay::button("ask-yes", yes)
                    .text_color(rgb(danger))
                    .border_color(rgb(danger))
                    .when(self.busy, |d| d.opacity(0.5))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // The question waits for what's still running.
                        if this.busy {
                            return;
                        }
                        this.ask = None;
                        match ask {
                            Ask::Replace => this.set_receiving(true, true, cx),
                            Ask::Delete => this.delete(false, cx),
                            Ask::DeleteAnyway => this.delete(true, cx),
                        }
                    }))
                    .into_any_element(),
            ],
        ))
    }
}

const GET_ZAPPED: &str = "Publishes your Scruple key and mint on Nostr, so people can zap you even while you're offline.";

fn experimental() -> Div {
    pay::note(
        "Scruple eCash is experimental. Keep only what you can afford to lose.",
        true,
    )
}

fn heading(text: &'static str) -> Div {
    div()
        .text_size(px(theme::T_BODY))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::ink()))
        .child(text)
}

fn column() -> Div {
    div().w_full().flex().flex_col().gap_3()
}

fn balance(amount: u64) -> Div {
    let text = grouped(amount);
    div()
        .w_full()
        .pt_2()
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .text_size(px(if text.len() > 11 { 32. } else { 40. }))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(theme::ink()))
                .child(text),
        )
        .child(pay::small(format!("grains · {} XSL", xsl(amount))))
}

/// Zaps to us that couldn't be claimed never became money, so there's
/// nothing to show.
fn shown(records: &[Record]) -> impl Iterator<Item = &Record> {
    records.iter().filter(|r| r.amount > 0)
}

fn signed_amount(r: &Record) -> String {
    let sign = match r.kind.direction() {
        Direction::In => '+',
        Direction::Out => '-',
    };
    format!("{sign}{}", grouped(r.amount))
}

/// None once there's nothing left to say.
fn status(r: &Record) -> Option<&'static str> {
    match r.status {
        RecordStatus::Done => None,
        RecordStatus::Failed if r.kind == RecordKind::Deposit => Some("Failed"),
        RecordStatus::Failed => Some("Didn't go through"),
        RecordStatus::Pending if r.is_undelivered() => Some("Not delivered yet"),
        RecordStatus::Pending if r.kind == RecordKind::Deposit => {
            Some("Waiting for the XSL to arrive")
        }
        RecordStatus::Pending if r.kind == RecordKind::TokenSent && r.token.is_some() => {
            Some("Not shared yet")
        }
        RecordStatus::Pending => Some("Pending"),
    }
}

/// The eCash or address a payment's page offers to copy.
fn copyable(r: &Record) -> Option<String> {
    match r.kind {
        RecordKind::TokenSent => r.token.clone(),
        RecordKind::Deposit if r.is_pending() => r.address.clone(),
        RecordKind::Withdrawal => r.address.clone(),
        _ => None,
    }
}

fn delete_warning(state: &State) -> String {
    let mut text = if state.is_open() {
        format!(
            "It holds {}. Without your 24 words, they're gone for good. People can no longer zap you in Scruple.",
            pay::grains(state.balance + state.leaving + state.unfinished)
        )
    } else {
        "This wallet isn't open, so Satori can't say how much it holds. Without your 24 words, it's gone for good.".into()
    };
    // The words bring back money in the wallet, not money that's on its way.
    let open = state.open_payments();
    if open > 0 {
        let it = if open == 1 { "it" } else { "them" };
        text.push_str(&format!(
            " {} finished. Your words may not bring {it} back.",
            pay::count(open, "payment isn't", "payments aren't")
        ));
    }
    text
}

impl Render for ScrupleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.in_front = true;
        if std::mem::take(&mut self.focus_amount) {
            let focus = self.amount.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        let page = match self.page.clone() {
            Page::Home => self.home(cx),
            Page::Words { new } => self.words_page(new, cx),
            Page::Ready { restored } => self.ready(restored, cx),
            Page::Send => self.send_page(cx),
            Page::Receive => self.receive_page(cx),
            Page::History => self.history(cx),
            Page::Settings => self.settings(cx),
            Page::Record { id, .. } => self.record_page(&id, cx),
        };
        div()
            .id("scruple-page")
            .w_full()
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                // Enter in the address field sends nothing by itself: money
                // that leaves on-chain can't come back.
                if ev.keystroke.key == "enter"
                    && this.page == Page::Settings
                    && this.mint.read(cx).focus_handle(cx).is_focused(window)
                {
                    this.add_mint(cx);
                }
            }))
            .child(page)
    }
}

/// Whether the account has a wallet, and what to say about it in Settings.
pub fn summary(state: &State) -> String {
    if !state.exists {
        "Not set up".into()
    } else if let Some(p) = state.problem {
        p.message().into()
    } else if state.is_open() {
        pay::grains(state.balance)
    } else {
        "Opening your wallet…".into()
    }
}

/// How many words are in the field, counted without making a readable copy
/// of each.
fn word_count(text: &str) -> usize {
    text.split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use satori_core::scruple::wallet;

    fn record(kind: RecordKind, status: RecordStatus) -> Record {
        let mut r = Record::new("id".into(), kind, 1_500, 0);
        r.status = status;
        r
    }

    #[test]
    fn payments_say_where_they_are() {
        use RecordKind::*;
        use RecordStatus::*;
        assert_eq!(status(&record(ZapSent, Done)), None);
        assert_eq!(status(&record(ZapSent, Failed)), Some("Didn't go through"));
        assert_eq!(status(&record(ZapSent, Pending)), Some("Pending"));
        assert_eq!(status(&record(Deposit, Failed)), Some("Failed"));
        assert_eq!(
            status(&record(Deposit, Pending)),
            Some("Waiting for the XSL to arrive")
        );
        let mut paid = record(ZapSent, Pending);
        paid.token = Some("scashA".into());
        assert_eq!(status(&paid), Some("Not delivered yet"));
        let mut token = record(TokenSent, Pending);
        token.token = Some("scashA".into());
        assert_eq!(status(&token), Some("Not shared yet"));
    }

    #[test]
    fn amounts_say_which_way_they_went() {
        let done = RecordStatus::Done;
        assert_eq!(signed_amount(&record(RecordKind::Deposit, done)), "+1,500");
        assert_eq!(signed_amount(&record(RecordKind::ZapSent, done)), "-1,500");
    }

    #[test]
    fn only_money_that_can_be_used_or_an_address_is_offered_to_copy() {
        let mut deposit = record(RecordKind::Deposit, RecordStatus::Pending);
        deposit.address = Some("xsl1".into());
        assert!(copyable(&deposit).is_some());
        // Paying an old deposit address could lose the money.
        deposit.status = RecordStatus::Done;
        assert_eq!(copyable(&deposit), None);
        let mut zap = record(RecordKind::ZapSent, RecordStatus::Pending);
        zap.token = Some("scashA".into());
        assert_eq!(copyable(&zap), None);
    }

    #[test]
    fn deleting_says_what_would_be_lost() {
        let mut state = State {
            exists: true,
            key: Some("key".into()),
            balance: 12_000,
            ..State::default()
        };
        let text = delete_warning(&state);
        assert!(text.contains("12,000 grains") && !text.contains("finished"));
        state.records = Arc::new(vec![record(RecordKind::Withdrawal, RecordStatus::Pending)]);
        assert!(delete_warning(&state).contains("1 payment isn't finished"));
        state.key = None;
        assert!(delete_warning(&state).contains("can't say how much"));
    }

    #[test]
    fn words_are_counted_the_way_the_wallet_reads_them() {
        for text in ["abandon  zoo,\n able", "", "1. Abandon 2. ZOO"] {
            assert_eq!(word_count(text), wallet::words(text).len(), "{text:?}");
        }
    }
}
