//! The zap sheet: every way to pay someone, in one place (D188).
//!
//! Ported from satori-android 1.11.0's `ZapDialog.kt`. A tab each for
//! Lightning, Scruple eCash and the person's payment targets, showing only
//! what they take. The large amount is the input, saved amounts fill it in,
//! and one button says what it will send. How a zap ends is told by the
//! bolt and the shell's notice, because the sheet is closed by then.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    Render, SharedString, Stateful, Window, div, prelude::*, px, rgb,
};
use nostr::prelude::*;
use satori_core::manager::Core;
use satori_core::nip::payto::{self, Network, PaymentTarget};
use satori_core::scruple::{Config, Problem, State, Target, grouped, wallet::pick_mint};
use satori_core::wallet::{self, MESSAGE_CAP, Status, ZapPrivacy};

use super::nav::{Nav, WalletTab};
use super::{content, pay, payto as targets_ui};
use crate::prefs::{self, ZapPreset, ZapUnit};
use crate::{icons, input::Input, theme};

/// Above these, Satori asks first. The same as Android's.
pub const ASK_ABOVE_SATS: u64 = 10_000;
const ASK_ABOVE_GRAINS: u64 = 1_000_000;
const MOST_SATS: u64 = 1_000_000;
const FIRST_GRAINS: u64 = 10_000;
const LOOK_FOR: Duration = Duration::from_millis(1_200);

/// What gets the zap: a post, or a person (D92).
enum ZapTarget {
    Note(Box<Event>),
    Person,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Lightning,
    Scruple,
    Other,
}

/// What decides which tab is open.
#[derive(Debug, Clone, Copy, Default)]
struct Ways {
    lightning: bool,
    scruple: bool,
    other: bool,
    /// Something hasn't answered yet, and it's worth waiting for.
    looking: bool,
    lightning_ready: bool,
    scruple_ready: bool,
}

impl Ways {
    fn all(self) -> Vec<Method> {
        [
            (self.lightning, Method::Lightning),
            (self.scruple, Method::Scruple),
            (self.other, Method::Other),
        ]
        .into_iter()
        .filter_map(|(on, m)| on.then_some(m))
        .collect()
    }

    /// The tab to show: the one picked, or the first that works right away.
    /// Otherwise it waits for the answers, for a moment.
    fn open(self, picked: Option<Method>) -> Option<Method> {
        let all = self.all();
        picked
            .filter(|m| all.contains(m))
            .or_else(|| (self.lightning && self.lightning_ready).then_some(Method::Lightning))
            .or_else(|| (self.scruple && self.scruple_ready).then_some(Method::Scruple))
            .or_else(|| all.first().copied().filter(|_| !self.looking))
    }
}

/// The saved amounts being edited.
struct Editing {
    unit: ZapUnit,
    rows: Vec<(Entity<Input>, Entity<Input>)>,
    one_click: bool,
}

pub struct ZapSheet {
    core: Arc<Core>,
    target: ZapTarget,
    who: PublicKey,
    focus: FocusHandle,
    /// The amount takes the focus on the next render that has one.
    focus_amount: bool,
    started: bool,
    lightning: Status,
    scruple: State,
    config: Option<Config>,
    targets: Vec<PaymentTarget>,
    /// Lookups that haven't answered.
    looking: usize,
    /// Too few relays answered to say whether they take Scruple.
    unsure: bool,
    /// They had their time: show what's known, more tabs may follow.
    waited: bool,
    picked: Option<Method>,
    // Kept per unit, so switching tabs doesn't lose what was typed.
    sats: Entity<Input>,
    grains: Entity<Input>,
    message: Entity<Input>,
    sats_saved: Vec<ZapPreset>,
    grains_saved: Vec<ZapPreset>,
    privacy: ZapPrivacy,
    editing: Option<Editing>,
    /// Asking before a zap this large. Another amount asks again.
    confirming: Option<u64>,
    /// Two quick clicks must not pay twice.
    sent: bool,
    open_target: Option<(PaymentTarget, Entity<targets_ui::PaymentCard>)>,
    copied: bool,
}

impl Focusable for ZapSheet {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EventEmitter<Nav> for ZapSheet {}

impl ZapSheet {
    pub fn new(core: Arc<Core>, note: Event, cx: &mut Context<Self>) -> Self {
        let who = note.pubkey;
        Self::build(core, ZapTarget::Note(Box::new(note)), who, cx)
    }

    pub fn new_profile(core: Arc<Core>, who: PublicKey, cx: &mut Context<Self>) -> Self {
        Self::build(core, ZapTarget::Person, who, cx)
    }

    fn build(core: Arc<Core>, target: ZapTarget, who: PublicKey, cx: &mut Context<Self>) -> Self {
        crate::theme::watch(cx);
        cx.observe_global::<crate::input::NsecWarn>(|_, cx| cx.notify())
            .detach();
        let amount = |n: u64, name, cx: &mut Context<Self>| {
            let input = cx.new(|cx| {
                let mut i = Input::amount_line(name, cx);
                i.centered = true;
                i.seed_amount(n, cx);
                i
            });
            // The button repeats the amount.
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input
        };
        let sats = amount(prefs::zap_instant_sats(), "Amount in sats", cx);
        let grains = amount(FIRST_GRAINS, "Amount in grains", cx);
        let message = cx.new(|cx| message_input("Add a message (optional)", cx));
        cx.observe(&message, |_, _, cx| cx.notify()).detach();
        let mut sheet = Self {
            focus: cx.focus_handle(),
            focus_amount: true,
            started: false,
            lightning: core.wallet().status(),
            scruple: core.scruple().state(),
            config: None,
            targets: Vec::new(),
            looking: 0,
            unsure: false,
            waited: false,
            picked: None,
            sats,
            grains,
            message,
            sats_saved: saved(ZapUnit::Sats),
            grains_saved: saved(ZapUnit::Grains),
            privacy: ZapPrivacy::Attributed,
            editing: None,
            confirming: None,
            sent: false,
            open_target: None,
            copied: false,
            core,
            target,
            who,
        };
        sheet.look(cx);
        sheet.wait_a_moment(cx);
        sheet.pump(cx);
        sheet
    }

    /// Finds out how this person can be paid.
    fn look(&mut self, cx: &mut Context<Self>) {
        self.looking = 1;
        super::payto::want_targets(&self.core, self.who, cx, {
            let answered = std::cell::Cell::new(false);
            move |sheet, targets, cx| {
                sheet.targets = targets;
                // It can answer twice, when the relays know a newer list.
                if !answered.replace(true) {
                    sheet.looking -= 1;
                }
                cx.notify();
            }
        });
        if self.core.profile_of(&self.who).is_none() {
            self.looking += 1;
            let mut rx = self.core.ensure_profiles(vec![self.who]);
            cx.spawn(async move |this, cx| {
                while rx.recv().await.is_some() {}
                let _ = this.update(cx, Self::answered);
            })
            .detach();
        }
        let takes_scruple = match &self.target {
            ZapTarget::Note(ev) => Core::takes_scruple_zaps(ev),
            ZapTarget::Person => true,
        };
        if takes_scruple {
            self.looking += 1;
            let asked = self.core.scruple_config(self.who);
            cx.spawn(async move |this, cx| {
                let found = asked.await.unwrap_or(Err(Problem::Other));
                let _ = this.update(cx, |sheet, cx| {
                    sheet.unsure = found.is_err();
                    sheet.config = found.ok().flatten();
                    sheet.answered(cx);
                });
            })
            .detach();
        }
    }

    /// A relay that's down must not hold back what's already known.
    fn wait_a_moment(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOOK_FOR).await;
            let _ = this.update(cx, |sheet, cx| {
                sheet.waited = true;
                cx.notify();
            });
        })
        .detach();
    }

    fn answered(&mut self, cx: &mut Context<Self>) {
        self.looking -= 1;
        cx.notify();
    }

    /// Both wallets' states, and a fresh balance from each.
    fn pump(&self, cx: &mut Context<Self>) {
        self.core.refresh_wallet_balance();
        let mut rx = self.core.subscribe_wallet();
        cx.spawn(async move |this, cx| {
            loop {
                let status = match rx.recv().await {
                    Ok(wallet::WalletEvent::Status(s)) => Some(s),
                    Ok(_) => None,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(_) => None,
                };
                let alive = this.update(cx, |sheet, cx| {
                    if let Some(s) = status {
                        sheet.lightning = s;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        super::scruple::follow(&self.core, cx, |sheet, state, _| sheet.scruple = state);
        super::scruple::open_wallet(&self.core, cx);
    }

    /// Esc, or a click outside: closes what's open inside the sheet first.
    /// False when only the sheet itself is left to close.
    pub fn step_back(&mut self, cx: &mut Context<Self>) -> bool {
        let stepped = self.open_target.take().is_some()
            || self.editing.take().is_some()
            || self.confirming.take().is_some();
        if stepped {
            self.focus_amount = true;
            cx.notify();
        }
        stepped
    }

    /// Who just got a zap that no post shows: the shell tells how it went.
    pub fn zapped_person(&self) -> Option<PublicKey> {
        (self.sent && matches!(self.target, ZapTarget::Person)).then_some(self.who)
    }

    fn name(&self) -> String {
        content::display_name(self.core.profile_of(&self.who).as_ref(), &self.who)
    }

    fn address(&self) -> Option<String> {
        self.core
            .profile_of(&self.who)
            .map(|p| p.lud)
            .filter(|l| !l.trim().is_empty())
    }

    /// How many people a post splits its zaps between (NIP-57). Zero when it
    /// doesn't.
    fn split_between(&self) -> usize {
        match &self.target {
            ZapTarget::Note(ev) => wallet::zap_splits(ev).len(),
            ZapTarget::Person => 0,
        }
    }

    /// The targets the Lightning tab doesn't already pay.
    fn other_targets(&self) -> Vec<PaymentTarget> {
        let lud = self.address();
        self.targets
            .iter()
            .filter(|t| !payto::duplicates_zap_address(t, lud.as_deref()))
            .cloned()
            .collect()
    }

    fn ways(&self) -> Ways {
        Ways {
            lightning: self.address().is_some() || self.split_between() > 0,
            scruple: self.config.is_some(),
            other: !self.other_targets().is_empty(),
            looking: self.looking > 0 && !self.waited,
            lightning_ready: matches!(self.lightning, Status::Ready(_)),
            scruple_ready: self.scruple.can_zap(),
        }
    }

    fn method(&self) -> Option<Method> {
        self.ways().open(self.picked)
    }

    fn unit(method: Method) -> ZapUnit {
        match method {
            Method::Scruple => ZapUnit::Grains,
            _ => ZapUnit::Sats,
        }
    }

    fn input(&self, unit: ZapUnit) -> &Entity<Input> {
        match unit {
            ZapUnit::Sats => &self.sats,
            ZapUnit::Grains => &self.grains,
        }
    }

    fn saved_amounts(&self, unit: ZapUnit) -> &[ZapPreset] {
        match unit {
            ZapUnit::Sats => &self.sats_saved,
            ZapUnit::Grains => &self.grains_saved,
        }
    }

    /// Why this zap can't be sent, if it can't.
    fn blocked(&self, method: Method, cx: &App) -> Option<String> {
        let amount = self.input(Self::unit(method)).read(cx).amount();
        if self.message.read(cx).content.trim().chars().count() > MESSAGE_CAP {
            return Some(format!("A message can be up to {MESSAGE_CAP} characters."));
        }
        match method {
            Method::Lightning if amount > MOST_SATS => {
                Some(format!("At most {} per zap.", pay::sats(MOST_SATS)))
            }
            Method::Scruple => {
                let config = self.config.as_ref()?;
                pick_mint(&self.scruple.mints, config, amount)
                    .err()
                    .map(|p| p.message().to_string())
            }
            _ => None,
        }
    }

    /// The main button, or Enter. `sure` is the answer to the question about
    /// a large amount.
    fn submit(&mut self, sure: bool, cx: &mut Context<Self>) {
        let Some(method) = self.method() else {
            return;
        };
        let amount = self.input(Self::unit(method)).read(cx).amount();
        let ready = match method {
            Method::Lightning => matches!(self.lightning, Status::Ready(_)),
            Method::Scruple => self.scruple.can_zap(),
            Method::Other => false,
        };
        let asking = self.confirming == Some(amount);
        if !ready || amount == 0 || asking != sure || self.blocked(method, cx).is_some() {
            return;
        }
        let ask_above = match method {
            Method::Scruple => ASK_ABOVE_GRAINS,
            _ => ASK_ABOVE_SATS,
        };
        if amount > ask_above && !sure {
            self.confirming = Some(amount);
            cx.notify();
        } else {
            self.send(method, amount, cx);
        }
    }

    fn send(&mut self, method: Method, amount: u64, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.sent, true) {
            return;
        }
        let message = self.message.read(cx).content.trim().to_string();
        let core = &self.core;
        match (method, &self.target) {
            (Method::Lightning, ZapTarget::Note(ev)) => {
                core.zap((**ev).clone(), amount * 1000, message, self.privacy);
            }
            (Method::Lightning, ZapTarget::Person) => {
                let lud = self.address().unwrap_or_default();
                core.zap_profile(self.who, lud, amount * 1000, message, self.privacy);
            }
            (Method::Scruple, target) => {
                let target = match target {
                    ZapTarget::Note(ev) => Target::note(ev),
                    ZapTarget::Person => Target::person(&self.who),
                };
                // It carries on without anyone waiting for it.
                drop(core.zap_scruple(target, amount, message, self.privacy));
            }
            (Method::Other, _) => return,
        }
        self.close(cx);
    }

    /// Closes the sheet, whatever is open inside it.
    fn close(&mut self, cx: &mut Context<Self>) {
        self.open_target = None;
        self.editing = None;
        self.confirming = None;
        cx.emit(Nav::Pop);
    }

    /// Uses a saved amount, and its message unless the user typed their own.
    fn pick(&mut self, unit: ZapUnit, preset: &ZapPreset, cx: &mut Context<Self>) {
        self.input(unit)
            .clone()
            .update(cx, |i, cx| i.seed_amount(preset.amount, cx));
        let typed = self.message.read(cx).content.clone();
        let from_preset = self
            .saved_amounts(unit)
            .iter()
            .any(|p| !p.message.is_empty() && p.message == typed);
        if typed.trim().is_empty() || from_preset {
            let message = preset.message.clone();
            self.message.update(cx, |m, cx| m.set_text(&message, cx));
        }
        self.focus_amount = true;
        cx.notify();
    }

    fn edit_saved(&mut self, unit: ZapUnit, cx: &mut Context<Self>) {
        let saved = self.saved_amounts(unit).to_vec();
        let rows = saved
            .iter()
            .map(|p| preset_row_inputs(Some(p), cx))
            .collect();
        self.editing = Some(Editing {
            unit,
            rows,
            one_click: prefs::zap_instant(),
        });
        cx.notify();
    }

    fn save_edited(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        let typed = editing.rows.iter().map(|(amount, message)| ZapPreset {
            amount: amount.read(cx).amount(),
            message: message.read(cx).content.trim().to_string(),
        });
        let list = tidy(typed.collect());
        prefs::save_zap_presets(editing.unit, &list);
        if editing.one_click != prefs::zap_instant() {
            prefs::set_bool("zap_instant", editing.one_click);
        }
        // An empty list means the usual amounts.
        let list = saved(editing.unit);
        match editing.unit {
            ZapUnit::Sats => self.sats_saved = list,
            ZapUnit::Grains => self.grains_saved = list,
        }
        self.focus_amount = true;
        cx.notify();
    }

    fn open_target(&mut self, target: PaymentTarget, cx: &mut Context<Self>) {
        let card = cx.new(|cx| targets_ui::PaymentCard::new(target.clone(), cx).embedded());
        self.open_target = Some((target, card));
        cx.notify();
    }

    fn copy_address(&mut self, address: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(address));
        self.copied = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let two = Duration::from_secs(2);
            cx.background_executor().timer(two).await;
            let _ = this.update(cx, |sheet, cx| {
                sheet.copied = false;
                cx.notify();
            });
        })
        .detach();
    }

    // --- pieces -------------------------------------------------------------

    fn header(&self, method: Option<Method>, cx: &mut Context<Self>) -> Div {
        let name = self.name();
        let others = self.other_targets().len();
        let split = self.split_between();
        let (title, under) = match method {
            Some(Method::Other) => (
                format!("Pay {name}"),
                Some(pay::count(others, "other way to pay", "other ways to pay")),
            ),
            Some(Method::Scruple) => (format!("Zap {name}"), Some("Scruple eCash".into())),
            Some(Method::Lightning) if split > 0 => (
                format!("Zap {name}"),
                Some(format!(
                    "This post splits its zaps between {}",
                    pay::count(split, "person", "people")
                )),
            ),
            Some(Method::Lightning) => (format!("Zap {name}"), self.address()),
            None => (format!("Zap {name}"), None),
        };
        let address = (method == Some(Method::Lightning) && split == 0)
            .then(|| self.address())
            .flatten();
        div()
            .w_full()
            .flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(pay::title(title).truncate())
                    .children(under.map(|u| pay::small(u).truncate())),
            )
            .children(address.map(|address| {
                pay::button(
                    "zap-copy",
                    if self.copied {
                        "Copied"
                    } else {
                        "Copy address"
                    },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.copy_address(address.clone(), cx);
                }))
            }))
            .child(
                pay::control("zap-close", "Close")
                    .px_2()
                    .rounded(px(theme::R_EMBED))
                    .text_size(px(theme::T_OPENED))
                    .text_color(rgb(theme::muted()))
                    .hover(|s| s.text_color(rgb(theme::ink())))
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                    .child("×"),
            )
    }

    fn tab_row(&self, methods: &[Method], open: Method, cx: &mut Context<Self>) -> Div {
        let tabs = methods
            .iter()
            .map(|m| {
                let color = if *m == open {
                    theme::ink()
                } else {
                    theme::muted()
                };
                match m {
                    Method::Lightning => pay::Tab::new("Lightning", pay::bolt(color, 14.)),
                    Method::Scruple => pay::Tab::new("Scruple", pay::scruple_mark(color, 14.)),
                    Method::Other => pay::Tab::text("Other"),
                }
            })
            .collect();
        let selected = methods.iter().position(|m| *m == open).unwrap_or(0);
        let methods = methods.to_vec();
        let sheet = cx.entity().downgrade();
        pay::tabs("zap-tab", tabs, selected, move |i, _, cx| {
            let method = methods[i];
            let _ = sheet.update(cx, |sheet, cx| {
                sheet.picked = Some(method);
                sheet.confirming = None;
                sheet.focus_amount = true;
                cx.notify();
            });
        })
    }

    /// What's missing, and the button that fixes it.
    fn needs_wallet(
        &self,
        mark: AnyElement,
        title: &'static str,
        body: String,
        button: &'static str,
        tab: WalletTab,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .pt_2()
            .child(mark)
            .child(pay::title(title))
            .child(pay::muted(body).text_center().pb_2())
            .child(pay::main_button(
                "zap-set-up",
                button,
                Some(cx.listener(move |_, _, _, cx| cx.emit(Nav::OpenWallet(Some(tab))))),
            ))
    }

    fn lightning_tab(&self, cx: &mut Context<Self>) -> Div {
        let info = match &self.lightning {
            Status::Ready(info) => info,
            Status::Connecting => {
                return div()
                    .w_full()
                    .py_4()
                    .child(pay::muted("Reaching your wallet…").text_center());
            }
            Status::Disconnected => {
                return self.needs_wallet(
                    pay::bolt(theme::ink(), 36.),
                    "Wallet not connected",
                    "Connect a Lightning wallet to send zaps.".into(),
                    "Connect a wallet",
                    WalletTab::Lightning,
                    cx,
                );
            }
        };
        let amount = self.sats.read(cx).amount();
        let balance = info.balance_msat.map(|m| m / 1000);
        let line = balance.map(|b| {
            let short = amount > b;
            self.balance_line(
                format!("{}Balance {}", not_enough(short), pay::sats(b)),
                short,
                WalletTab::Lightning,
                cx,
            )
        });
        self.zap_form(Method::Lightning, "sats".into(), line, cx)
    }

    fn scruple_tab(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.scruple;
        if !state.exists {
            return self.needs_wallet(
                pay::scruple_mark(theme::ink(), 36.),
                "You need a Scruple wallet",
                format!(
                    "{} takes zaps in Scruple. Create a wallet in Satori, or import the 24 words of one you have.",
                    self.name()
                ),
                "Set up Scruple",
                WalletTab::Scruple,
                cx,
            );
        }
        let amount = self.grains.read(cx).amount();
        let picked = self
            .config
            .as_ref()
            .map(|c| pick_mint(&state.mints, c, amount));
        let short = matches!(picked, Some(Err(Problem::Balance)));
        // The wallet page says what's wrong, and can try again.
        let line = if let Some(p) = state.problem {
            self.balance_line(p.message().into(), true, WalletTab::Scruple, cx)
        } else if !state.is_open() {
            pay::small("Opening your wallet…")
                .text_center()
                .into_any_element()
        } else if state.mints.is_empty() {
            self.balance_line(
                Problem::Unreachable.message().into(),
                true,
                WalletTab::Scruple,
                cx,
            )
        } else {
            let fee = match &picked {
                Some(Ok(mint)) => mint.fee,
                _ => state.mints.first().map_or(0, |m| m.fee),
            };
            self.balance_line(
                format!(
                    "{}Balance {} · Mint fee {}",
                    not_enough(short),
                    pay::grains(state.balance),
                    pay::grains(fee)
                ),
                short,
                WalletTab::Scruple,
                cx,
            )
        };
        self.zap_form(Method::Scruple, pay::grains_unit(amount), Some(line), cx)
    }

    /// The balance under the button. Clicking it opens that wallet.
    fn balance_line(
        &self,
        text: String,
        wrong: bool,
        tab: WalletTab,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let color = if wrong { theme::err() } else { theme::muted() };
        pay::control("zap-balance", format!("{text}. Open the wallet"))
            .w_full()
            .flex()
            .justify_center()
            .px_2()
            .py_1()
            .rounded(px(theme::R_EMBED))
            .text_size(px(theme::T_SMALL))
            .text_center()
            .text_color(rgb(color))
            .hover(|s| s.text_color(rgb(theme::ink())))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Nav::OpenWallet(Some(tab)))))
            .child(format!("{text} ›"))
            .into_any_element()
    }

    /// The amount, the saved ones, the message, who can see it, and the
    /// button. `line` goes under the button.
    fn zap_form(
        &self,
        method: Method,
        unit_text: String,
        line: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> Div {
        let unit = Self::unit(method);
        let input = self.input(unit).clone();
        let amount = input.read(cx).amount();
        let ready = method == Method::Lightning || self.scruple.can_zap();
        let blocked = ready.then(|| self.blocked(method, cx)).flatten();
        let words = |n: u64| match unit {
            ZapUnit::Sats => pay::sats(n),
            ZapUnit::Grains => pay::grains(n),
        };
        let can_send = ready && amount > 0 && blocked.is_none();
        let anonymous = self.privacy == ZapPrivacy::Anonymous;
        let seen = match (method, anonymous) {
            (Method::Scruple, false) => "Your name, message and amount are public.",
            (Method::Scruple, true) => "Your name isn't shown. The message and amount are public.",
            (_, false) => "Your name shows on the zap.",
            (_, true) => "Your name isn't shown, not even to them.",
        };
        let sheet = cx.entity().downgrade();
        let action = if self.confirming == Some(amount) {
            pay::question(
                format!("Zap {}?", words(amount)),
                "This is a large amount, double-check before sending.",
                vec![
                    pay::button("zap-cancel", "Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.step_back(cx);
                        }))
                        .into_any_element(),
                    pay::button("zap-confirm", "Send")
                        .text_color(rgb(theme::vermilion()))
                        .border_color(rgb(theme::vermilion()))
                        .on_click(cx.listener(|this, _, _, cx| this.submit(true, cx)))
                        .into_any_element(),
                ],
            )
            .into_any_element()
        } else {
            pay::main_button(
                "zap-go",
                format!("Zap {}", words(amount)),
                can_send.then(|| cx.listener(|this, _, _, cx| this.submit(false, cx))),
            )
        };
        // Said by the balance line already, in red.
        let blocked = blocked.filter(|b| amount > 0 && b != Problem::Balance.message());
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(pay::amount_field(&input, unit_text, cx))
            .child(self.saved_row(unit, amount, cx))
            .child(pay::field("zap-message", &self.message, None))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(pay::tabs(
                        "zap-privacy",
                        vec![pay::Tab::text("Public"), pay::Tab::text("Anonymous")],
                        usize::from(anonymous),
                        move |i, _, cx| {
                            let _ = sheet.update(cx, |sheet, cx| {
                                sheet.privacy = match i {
                                    0 => ZapPrivacy::Attributed,
                                    _ => ZapPrivacy::Anonymous,
                                };
                                cx.notify();
                            });
                        },
                    ))
                    .child(pay::small(seen)),
            )
            .child(action)
            .children(blocked.map(|b| pay::problem(b).text_center()))
            .children(line)
    }

    fn saved_row(&self, unit: ZapUnit, amount: u64, cx: &mut Context<Self>) -> Div {
        div()
            .w_full()
            .flex()
            .items_start()
            .gap_2()
            .child(div().flex_1().flex().flex_wrap().gap_1p5().children(
                self.saved_amounts(unit).iter().map(|p| {
                    let on = p.amount == amount;
                    let preset = p.clone();
                    pay::button(format!("zap-saved-{}", p.amount), short(p.amount))
                        .when(on, |d| {
                            d.border_color(rgb(theme::vermilion()))
                                .bg(rgb(theme::panel()))
                        })
                        .aria_label(SharedString::from(match unit {
                            ZapUnit::Sats => pay::sats(p.amount),
                            ZapUnit::Grains => pay::grains(p.amount),
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.pick(unit, &preset, cx);
                        }))
                }),
            ))
            .child(
                pay::control("zap-edit-saved", "Edit saved amounts")
                    .p_1()
                    .rounded(px(theme::R_EMBED))
                    .hover(|s| s.bg(theme::hover_wash()))
                    .on_click(cx.listener(move |this, _, _, cx| this.edit_saved(unit, cx)))
                    .child(icons::pen_icon(theme::muted())),
            )
    }

    fn editing_view(&self, editing: &Editing, cx: &mut Context<Self>) -> Div {
        let unit = editing.unit;
        let rows = editing
            .rows
            .iter()
            .enumerate()
            .map(|(i, (amount, message))| {
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(120.)).flex_none().child(numbered_field(
                        "saved-amount",
                        i,
                        amount,
                    )))
                    .child(div().flex_1().min_w_0().child(numbered_field(
                        "saved-message",
                        i,
                        message,
                    )))
                    .child(
                        pay::link(format!("saved-remove-{i}"), "Remove", theme::muted()).on_click(
                            cx.listener(move |this, _, _, cx| {
                                if let Some(e) = &mut this.editing
                                    && i < e.rows.len()
                                {
                                    e.rows.remove(i);
                                }
                                cx.notify();
                            }),
                        ),
                    )
            });
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(pay::title("Saved amounts"))
            .child(pay::small(match unit {
                ZapUnit::Sats => "Amounts in sats, each with an optional message.",
                ZapUnit::Grains => "Amounts in grains, each with an optional message.",
            }))
            .children(rows)
            .when(editing.rows.len() < prefs::MAX_ZAP_PRESETS, |d| {
                d.child(
                    div().flex().child(
                        pay::button("saved-add", "Add an amount").on_click(cx.listener(
                            |this, _, window, cx| {
                                let row = preset_row_inputs(None, cx);
                                let focus = row.0.read(cx).focus_handle(cx);
                                if let Some(e) = &mut this.editing {
                                    e.rows.push(row);
                                    window.focus(&focus, cx);
                                }
                                cx.notify();
                            },
                        )),
                    ),
                )
            })
            // One-click zaps are always Lightning.
            .when(unit == ZapUnit::Sats, |d| {
                d.child(pay::switch_row(
                    "zap-one-click",
                    "Zap with one click",
                    format!(
                        "The bolt sends {} right away. Hold it or right-click for this sheet. Settings, Wallet has the amount.",
                        pay::sats(prefs::zap_instant_sats())
                    ),
                    editing.one_click,
                    Some(cx.listener(|this, _, _, cx| {
                        if let Some(e) = &mut this.editing {
                            e.one_click = !e.one_click;
                        }
                        cx.notify();
                    })),
                ))
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        pay::button("saved-cancel", "Cancel").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.step_back(cx);
                            },
                        )),
                    )
                    .child(
                        pay::button("saved-done", "Save")
                            .text_color(rgb(theme::vermilion()))
                            .border_color(rgb(theme::vermilion()))
                            .on_click(cx.listener(|this, _, _, cx| this.save_edited(cx))),
                    ),
            )
    }

    fn other_tab(&self, cx: &mut Context<Self>) -> Div {
        let targets = self.other_targets();
        let name = self.name();
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(pay::muted(format!(
                "Pay {name} from another app. Satori can't see these payments, so they won't show up as a zap."
            )))
            .child(pay::panel().children(targets.into_iter().enumerate().map(|(i, t)| {
                let name = targets_ui::name_in_sheet(&t);
                let network = targets_ui::network_label(payto::network(&t));
                let test = payto::network(&t) != Network::Main;
                pay::control(format!("zap-other-{i}"), name.clone())
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(px(theme::R_MEDIA))
                    .hover(|s| s.bg(theme::hover_wash()))
                    .text_size(px(theme::T_BODY))
                    .text_color(rgb(theme::ink()))
                    .child(targets_ui::glyph(&t.target_type, theme::ink(), 18.))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .children(payto::ticker(&t.target_type).map(pay::small))
                    .when(test, |d| {
                        d.children(network.map(|n| pay::small(n).text_color(rgb(theme::warn()))))
                    })
                    .child(pay::small("›"))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_target(t.clone(), cx)))
            })))
    }
}

fn not_enough(short: bool) -> &'static str {
    if short { "Not enough. " } else { "" }
}

/// A one-line field for a message. A private key pasted by accident is kept
/// out (D17).
fn message_input(placeholder: &str, cx: &mut Context<Input>) -> Input {
    let mut i = Input::single_line(placeholder, cx).tab_stop();
    i.tripwire = true;
    i
}

fn preset_row_inputs(
    preset: Option<&ZapPreset>,
    cx: &mut Context<ZapSheet>,
) -> (Entity<Input>, Entity<Input>) {
    let amount = cx.new(|cx| {
        let mut i = Input::amount_line("Saved amount", cx);
        if let Some(p) = preset {
            i.set_text(&grouped(p.amount), cx);
        }
        i
    });
    let message = cx.new(|cx| {
        let mut i = message_input("Message", cx);
        if let Some(p) = preset {
            i.set_text(&p.message, cx);
        }
        i
    });
    (amount, message)
}

/// The ids inside only have to differ from their neighbours'.
fn numbered_field(id: &'static str, i: usize, input: &Entity<Input>) -> Stateful<Div> {
    div()
        .w_full()
        .id((id, i))
        .child(pay::field(id, input, None))
}

fn saved(unit: ZapUnit) -> Vec<ZapPreset> {
    let mut list = prefs::zap_presets(unit);
    list.sort_by_key(|p| p.amount);
    list
}

/// What's left of an edited list: no empty rows, one of each amount (the
/// last one typed), smallest first.
fn tidy(typed: Vec<ZapPreset>) -> Vec<ZapPreset> {
    let mut out: Vec<ZapPreset> = Vec::new();
    for mut p in typed.into_iter().filter(|p| p.amount > 0) {
        p.message = p.message.chars().take(MESSAGE_CAP).collect();
        out.retain(|q| q.amount != p.amount);
        out.push(p);
    }
    out.sort_by_key(|p| p.amount);
    out
}

/// An amount short enough for a small button: `2.1K`, `1M`. One that would
/// need rounding is written out.
fn short(n: u64) -> String {
    for (size, letter) in [(1_000_000, 'M'), (1_000, 'K')] {
        if n >= size && n.is_multiple_of(size / 10) {
            let tenths = n / (size / 10);
            return match tenths % 10 {
                0 => format!("{}{letter}", grouped(tenths / 10)),
                t => format!("{}.{t}{letter}", grouped(tenths / 10)),
            };
        }
    }
    grouped(n)
}

impl Render for ZapSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Until there's a field to type in, the sheet itself has the
        // keyboard: letters must not reach the page behind it.
        if !std::mem::replace(&mut self.started, true) {
            window.focus(&self.focus, cx);
        }
        pay::keep_focus(&self.focus, window, cx);
        let ways = self.ways();
        let method = ways.open(self.picked);
        // A better way found later adds a tab. It doesn't take over the
        // sheet under the reader's click.
        self.picked = self.picked.or(method);
        let inside = self.open_target.is_some() || self.editing.is_some();
        let has_amount = match method {
            Some(Method::Lightning) => ways.lightning_ready,
            Some(Method::Scruple) => self.scruple.exists,
            _ => false,
        };
        if self.focus_amount && has_amount && !inside {
            self.focus_amount = false;
            if let Some(m) = method {
                let focus = self.input(Self::unit(m)).read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            }
        }

        let body = if let Some((target, card)) = &self.open_target {
            let title = format!(
                "Pay {} with {}",
                self.name(),
                targets_ui::name_in_sheet(target)
            );
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            pay::control("zap-other-back", "Back")
                                .px_2()
                                .rounded(px(theme::R_EMBED))
                                .text_size(px(theme::T_OPENED))
                                .text_color(rgb(theme::muted()))
                                .hover(|s| s.text_color(rgb(theme::ink())))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.step_back(cx);
                                }))
                                .child("‹"),
                        )
                        .child(pay::title(title).flex_1().min_w_0().truncate()),
                )
                .child(card.clone())
        } else if let Some(editing) = &self.editing {
            self.editing_view(editing, cx)
        } else {
            let methods = ways.all();
            let content = match method {
                Some(Method::Lightning) => self.lightning_tab(cx),
                Some(Method::Scruple) => self.scruple_tab(cx),
                Some(Method::Other) => self.other_tab(cx),
                None => div().w_full().py_4().child(
                    pay::muted(if self.looking > 0 {
                        "Looking for ways to pay…".to_string()
                    } else if self.unsure {
                        format!(
                            "Couldn't find out how to zap {}, because too few relays answered. Try again in a moment.",
                            self.name()
                        )
                    } else {
                        format!("{} hasn't set up a way to be zapped yet.", self.name())
                    })
                    .text_center(),
                ),
            };
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_3()
                .child(self.header(method, cx))
                .when_some(method.filter(|_| methods.len() > 1), |d, open| {
                    d.child(self.tab_row(&methods, open, cx))
                })
                .child(content)
        };

        div()
            .id("zap-sheet")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if pay::move_focus(ev, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                let typing = [&this.sats, &this.grains, &this.message]
                    .iter()
                    .any(|i| i.read(cx).focus_handle(cx).is_focused(window));
                if ev.keystroke.key == "enter" && typing {
                    this.submit(false, cx);
                }
            }))
            .px_4()
            .py_4()
            .child(body)
            .children(pay::key_warning(cx).map(|w| div().pt_3().child(w)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_way_that_works_opens_and_nothing_jumps_while_looking() {
        let ways = Ways {
            lightning: true,
            scruple: true,
            other: true,
            looking: true,
            ..Ways::default()
        };
        // Nothing works right away, and there may be more to come.
        assert_eq!(ways.open(None), None);
        let found = Ways {
            looking: false,
            ..ways
        };
        assert_eq!(found.open(None), Some(Method::Lightning));
        let scruple = Ways {
            scruple_ready: true,
            ..ways
        };
        assert_eq!(scruple.open(None), Some(Method::Scruple));
        let both = Ways {
            lightning_ready: true,
            ..scruple
        };
        assert_eq!(both.open(None), Some(Method::Lightning));
        assert_eq!(both.open(Some(Method::Other)), Some(Method::Other));
        // What was picked can go away.
        let gone = Ways {
            other: false,
            ..both
        };
        assert_eq!(gone.open(Some(Method::Other)), Some(Method::Lightning));
        assert_eq!(Ways::default().open(None), None);
    }

    #[test]
    fn a_ready_wallet_doesnt_open_a_tab_they_cant_take() {
        let ways = Ways {
            other: true,
            lightning_ready: true,
            scruple_ready: true,
            ..Ways::default()
        };
        assert_eq!(ways.all(), [Method::Other]);
        assert_eq!(ways.open(None), Some(Method::Other));
    }

    #[test]
    fn saved_amounts_are_short_but_never_rounded() {
        let cases = [
            (21, "21"),
            (1_000, "1K"),
            (2_100, "2.1K"),
            (2_150, "2,150"),
            (100_000, "100K"),
            (1_000_000, "1M"),
            (1_250_000, "1,250K"),
            (1_234_567, "1,234,567"),
        ];
        for (n, text) in cases {
            assert_eq!(short(n), text);
        }
    }

    #[test]
    fn an_edited_list_is_tidied() {
        let p = |amount, message: &str| ZapPreset {
            amount,
            message: message.into(),
        };
        let typed = vec![p(500, ""), p(0, "empty"), p(21, "old"), p(21, "new")];
        assert_eq!(tidy(typed), [p(21, "new"), p(500, "")]);
    }
}
