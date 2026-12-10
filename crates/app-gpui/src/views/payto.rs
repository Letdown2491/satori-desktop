//! The NIP-A3 payment-target surface (D93): the chip, the payment card
//! it opens (#138), and the fetch-once scaffold. The zap sheet and the
//! profile header both render "other ways to pay" — born as verbatim
//! twins in the zap milestone, extracted at the D94 audit before they
//! could drift (one already had: the text sizes).
//!
//! The card follows satori-android's `PaymentTargetSheet`: the name and
//! ticker, a QR code of the bare address, the address with Copy, and
//! "Open in wallet" when something can open the URI. Every target is
//! payable from a phone this way, whether or not the desktop has a
//! wallet for its scheme.

use std::sync::Arc;
use std::time::Duration;

use std::borrow::Cow;

use gpui::{
    AnyElement, AssetSource, Context, Div, EventEmitter, Image, SharedString, Stateful, WeakEntity,
    div, img, prelude::*, px, rgb, svg,
};
use nostr::prelude::PublicKey;
use satori_core::manager::Core;
use satori_core::nip::payto::{self, Network, PaymentTarget};

use super::nav::Nav;
use crate::{icons, theme};

/// The payment target marks (`assets/payto`), the same ones
/// satori-android draws: coins from spothq/cryptocurrency-icons (CC0),
/// Scruple's own mark (MIT). They are the app's only SVG assets, so
/// this is the app's asset source.
const MARKS: &[(&str, &[u8])] = &[
    ("bitcoin", include_bytes!("../../assets/payto/bitcoin.svg")),
    (
        "bitcoincash",
        include_bytes!("../../assets/payto/bitcoincash.svg"),
    ),
    ("dash", include_bytes!("../../assets/payto/dash.svg")),
    (
        "ethereum",
        include_bytes!("../../assets/payto/ethereum.svg"),
    ),
    (
        "litecoin",
        include_bytes!("../../assets/payto/litecoin.svg"),
    ),
    ("monero", include_bytes!("../../assets/payto/monero.svg")),
    ("nano", include_bytes!("../../assets/payto/nano.svg")),
    ("scruple", include_bytes!("../../assets/payto/scruple.svg")),
    ("solana", include_bytes!("../../assets/payto/solana.svg")),
    ("zcash", include_bytes!("../../assets/payto/zcash.svg")),
];

/// The asset source serving [`MARKS`] at `payto/<type>.svg`.
pub struct Marks;

impl AssetSource for Marks {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let name = path
            .strip_prefix("payto/")
            .and_then(|p| p.strip_suffix(".svg"));
        Ok(MARKS
            .iter()
            .find(|(t, _)| Some(*t) == name)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(MARKS
            .iter()
            .map(|(t, _)| SharedString::from(format!("payto/{t}.svg")))
            .filter(|p| p.starts_with(path))
            .collect())
    }
}

/// A target's mark, as satori-android's `PaymentTargetGlyph` draws it:
/// the coin's mark, the zap bolt for Lightning, the Bitcoin mark for
/// silent payments and DNS addresses (both are Bitcoin formats), and a
/// two-letter lettermark for everything else.
pub(crate) fn glyph(target_type: &str, color: u32, size: f32) -> AnyElement {
    let mark = match target_type {
        "bip352" | "bip353" => Some("bitcoin"),
        t => MARKS.iter().find(|(m, _)| *m == t).map(|(m, _)| *m),
    };
    if target_type == "lightning" {
        return div()
            .size(px(size))
            .child(icons::bolt_icon_sized(color, size))
            .into_any_element();
    }
    if let Some(m) = mark {
        return svg()
            .path(format!("payto/{m}.svg"))
            .size(px(size))
            .flex_none()
            .text_color(rgb(color))
            .into_any_element();
    }
    div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px((size * 0.55).round()))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(letters(target_type))
        .into_any_element()
}

/// The lettermark for a type with no mark: the initials of a two-word
/// name ("Cash App" → "CA"), else its first two letters ("Venmo" → "Ve").
fn letters(target_type: &str) -> String {
    let name = payto::display_name(target_type);
    let words: Vec<&str> = name.split([' ', '-']).filter(|w| !w.is_empty()).collect();
    if words.len() >= 2 {
        return words[..2]
            .iter()
            .filter_map(|w| w.chars().next())
            .flat_map(char::to_uppercase)
            .collect();
    }
    name.chars().take(2).collect()
}

/// The chip's label: the display name, with the ticker when there is
/// one ("Scruple · XSL"), and the network when it isn't mainnet.
pub(crate) fn label(t: &PaymentTarget) -> String {
    let mut s = payto::display_name(&t.target_type);
    if let Some(ticker) = payto::ticker(&t.target_type) {
        s.push_str(" · ");
        s.push_str(ticker);
    }
    if let Some(net) = network_label(payto::network(t)) {
        s.push_str(" · ");
        s.push_str(net);
    }
    s
}

/// "Testnet" or "Devnet"; None on mainnet.
fn network_label(n: Network) -> Option<&'static str> {
    match n {
        Network::Main => None,
        Network::Test => Some("Testnet"),
        Network::Dev => Some("Devnet"),
    }
}

/// The chip: click opens the payment card, right-click copies the bare
/// address (no amount is ever attached, D93). `host` is the view that
/// carries the chip row; the card opens through its Nav. `text_size` is
/// the host row's scale (the sheet's pills run T_UI, the profile
/// header's row T_SMALL).
pub(crate) fn chip<V: EventEmitter<Nav> + 'static>(
    t: &PaymentTarget,
    text_size: f32,
    host: WeakEntity<V>,
) -> Stateful<Div> {
    let test_net = payto::network(t) != Network::Main;
    div()
        .id(SharedString::from(format!(
            "payto-{}-{}",
            t.target_type, t.authority
        )))
        .cursor_pointer()
        .px_2()
        .py_0p5()
        .rounded(px(theme::R_EMBED))
        .border_1()
        .border_color(rgb(if test_net {
            theme::warn()
        } else {
            theme::hairline()
        }))
        .hover(|s| s.border_color(rgb(theme::muted())))
        .flex()
        .items_center()
        .gap_1()
        .text_size(px(text_size))
        .text_color(rgb(theme::muted()))
        .on_click({
            let t = t.clone();
            move |_, _, cx| {
                let t = t.clone();
                let _ = host.update(cx, |_, cx| cx.emit(Nav::OpenPaymentTarget(t)));
            }
        })
        .on_mouse_down(gpui::MouseButton::Right, {
            let address = t.authority.clone();
            move |_, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(address.clone()));
            }
        })
        .child(glyph(&t.target_type, theme::muted(), text_size + 2.0))
        .child(label(t))
}

/// The profile header's targets, laid out like satori-android's
/// profile: each extra Lightning address on its own row (it is short and
/// readable, so it shows inline), then the rest in three columns of mark
/// and name (the address is on the card). Click opens the card,
/// right-click copies the address. The caller has already dropped a
/// Lightning target that repeats the zap pointer.
pub(crate) fn profile_block<V: EventEmitter<Nav> + 'static>(
    targets: &[PaymentTarget],
    host: WeakEntity<V>,
) -> Div {
    let (lightning, grid): (Vec<&PaymentTarget>, Vec<&PaymentTarget>) =
        targets.iter().partition(|t| t.target_type == "lightning");
    let rows = lightning.into_iter().map(|t| {
        target_hit(t, host.clone(), "row")
            .w_full()
            .gap_2()
            .child(glyph(&t.target_type, theme::muted(), 17.0))
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(theme::ink()))
                    .child(payto::display_name(&t.target_type)),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(t.authority.clone()),
            )
    });
    let cells = grid.into_iter().map(|t| {
        let net = network_label(payto::network(t));
        target_hit(t, host.clone(), "cell")
            .w(gpui::relative(1. / 3.))
            .gap_1p5()
            .pr_2()
            .child(glyph(&t.target_type, theme::muted(), 16.0))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(rgb(theme::ink()))
                    .child(payto::display_name(&t.target_type)),
            )
            .children(net.map(|n| div().flex_none().text_color(rgb(theme::warn())).child(n)))
    });
    div()
        .w_full()
        .flex()
        .flex_col()
        .text_size(px(theme::T_SMALL))
        .text_color(rgb(theme::muted()))
        .children(rows)
        .child(div().w_full().flex().flex_wrap().children(cells))
}

/// A clickable target on the profile: opens the card, right-click
/// copies the address.
fn target_hit<V: EventEmitter<Nav> + 'static>(
    t: &PaymentTarget,
    host: WeakEntity<V>,
    kind: &str,
) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!(
            "payto-{kind}-{}-{}",
            t.target_type, t.authority
        )))
        .cursor_pointer()
        .flex()
        .items_center()
        .py_1()
        .rounded(px(theme::R_EMBED))
        .hover(|s| s.text_color(rgb(theme::vermilion())))
        .on_click({
            let t = t.clone();
            move |_, _, cx| {
                let t = t.clone();
                let _ = host.update(cx, |_, cx| cx.emit(Nav::OpenPaymentTarget(t)));
            }
        })
        .on_mouse_down(gpui::MouseButton::Right, {
            let address = t.authority.clone();
            move |_, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(address.clone()));
            }
        })
}

/// One fetch at view construction (store-first inside core; the
/// session negative cache makes repeats free), then one check against
/// the relays per author per session, so a list changed in another app
/// shows up. `store` lands the targets on the view, again when the
/// relays had a newer list; a view that dies before the fetch lands
/// just drops the result (the failed weak update).
pub(crate) fn want_targets<V: 'static>(
    core: &Arc<Core>,
    who: PublicKey,
    cx: &mut Context<V>,
    store: impl Fn(&mut V, Vec<PaymentTarget>, &mut Context<V>) + 'static,
) {
    let core = Arc::clone(core);
    let this = cx.entity().downgrade();
    cx.spawn(async move |_, cx| {
        let targets = core.payment_targets(who).await;
        if this
            .update(cx, |view, cx| store(view, targets, cx))
            .is_err()
        {
            return;
        }
        if let Some(fresh) = core.refresh_payment_targets(who).await {
            let _ = this.update(cx, |view, cx| store(view, fresh, cx));
        }
    })
    .detach();
}

/// Whether the system can open `uri`, so "Open in wallet" only shows
/// when it leads somewhere (D93). Blocking: run it off the main thread.
/// Web pages always open in a browser. Inside the Flatpak the host's
/// handlers aren't visible, and the OpenURI portal offers its own app
/// chooser, so the button always shows there. A native build asks
/// `xdg-mime` for the scheme's default handler.
fn can_open(uri: &str) -> bool {
    if uri.starts_with("https://") {
        return true;
    }
    if std::path::Path::new("/.flatpak-info").exists() {
        return true;
    }
    let Some((scheme, _)) = uri.split_once(':') else {
        return false;
    };
    std::process::Command::new("xdg-mime")
        .args(["query", "default", &format!("x-scheme-handler/{scheme}")])
        .output()
        .is_ok_and(|out| out.status.success() && !out.stdout.trim_ascii().is_empty())
}

/// The payment card (#138): opened by a chip, floating over the pane
/// like the zap sheet.
pub struct PaymentCard {
    target: PaymentTarget,
    uri: String,
    qr: Option<Arc<Image>>,
    /// None while the handler check runs; the button waits for it.
    can_open: Option<bool>,
    copied: bool,
}

impl EventEmitter<Nav> for PaymentCard {}

impl PaymentCard {
    pub fn new(target: PaymentTarget, cx: &mut Context<Self>) -> Self {
        let uri = payto::uri_for(&target);
        // The QR carries the bare address with no amount (D93), as on
        // Android: any wallet that scans it fills in the rest.
        let qr = super::login::qr_image(&target.authority);
        let check = uri.clone();
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move { can_open(&check) })
                .await;
            let _ = this.update(cx, |card, cx| {
                card.can_open = Some(ok);
                cx.notify();
            });
        })
        .detach();
        Self {
            target,
            uri,
            qr,
            can_open: None,
            copied: false,
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            self.target.authority.clone(),
        ));
        self.copied = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |card, cx| {
                card.copied = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn button(id: &'static str, label: &'static str) -> Stateful<Div> {
        div()
            .id(id)
            .cursor_pointer()
            .px_3()
            .py_1()
            .rounded(px(theme::R_EMBED))
            .border_1()
            .border_color(rgb(theme::hairline()))
            .hover(|s| s.border_color(rgb(theme::muted())))
            .text_size(px(theme::T_UI))
            .text_color(rgb(theme::ink()))
            .child(label)
    }
}

impl Render for PaymentCard {
    fn render(&mut self, _window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.target;
        let name = payto::display_name(&t.target_type);
        let ticker = payto::ticker(&t.target_type);
        let network = payto::network(t);
        let warning = match network {
            Network::Main => None,
            Network::Test | Network::Dev => Some(format!(
                "This is a {} address. It can't receive real {}.",
                network_label(network).unwrap_or_default().to_lowercase(),
                ticker.unwrap_or("coins"),
            )),
        };
        let uri = self.uri.clone();

        div()
            .id("payto-card")
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(glyph(&t.target_type, theme::ink(), 20.0))
                    .child(
                        div()
                            .text_size(px(theme::T_OPENED))
                            .text_color(rgb(theme::ink()))
                            .child(name.clone()),
                    )
                    .children(ticker.map(|tk| {
                        div()
                            .text_size(px(theme::T_UI))
                            .text_color(rgb(theme::muted()))
                            .child(tk)
                    }))
                    .children(network_label(network).map(|n| {
                        div()
                            .px_1()
                            .rounded(px(theme::R_EMBED))
                            .border_1()
                            .border_color(rgb(theme::warn()))
                            .text_size(px(theme::T_SMALL))
                            .text_color(rgb(theme::warn()))
                            .child(n)
                    })),
            )
            .children(self.qr.clone().map(|code| {
                // Dark modules on white in both themes: phone scanners
                // want the contrast, and the PNG carries its quiet zone.
                div()
                    .rounded(px(theme::R_MEDIA))
                    .overflow_hidden()
                    .child(img(code).size(px(240.0)))
            }))
            .children(warning.map(|w| {
                div()
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::warn()))
                    .child(w)
            }))
            .child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded(px(theme::R_EMBED))
                    .bg(rgb(theme::panel()))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .font_family(theme::MONO)
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::ink()))
                    // Addresses are long and unbroken: wrap anywhere.
                    .whitespace_normal()
                    .child(
                        t.authority
                            .chars()
                            .flat_map(|c| [c, '\u{200B}'])
                            .collect::<String>(),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Self::button("payto-copy", if self.copied { "Copied" } else { "Copy" })
                            .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                    )
                    .when(self.can_open == Some(true), |d| {
                        d.child(
                            Self::button("payto-open", "Open in wallet")
                                .on_click(move |_, _, cx| cx.open_url(&uri)),
                        )
                    })
                    .child(
                        Self::button("payto-close", "Close")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Nav::Pop))),
                    ),
            )
    }
}
