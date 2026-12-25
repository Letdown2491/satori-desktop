//! The pieces the zap sheet and the wallet page are built from (D188,
//! docs/design.md, Zaps and wallets): the large amount, the tabs, the main
//! button, the switch. Everything here that can be clicked has a name for
//! screen readers and can be reached with Tab ([`move_focus`]).

use gpui::{
    AnyElement, App, ClickEvent, Div, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    SharedString, Stateful, Window, div, prelude::*, px, rgb, svg,
};
use satori_core::scruple::{grouped, xsl};

use crate::a11y::A11y;
use crate::input::Input;
use crate::{icons, theme};

/// Scruple has its own mark, the one its payment target uses.
pub fn scruple_mark(color: u32, size: f32) -> AnyElement {
    svg()
        .path("payto/scruple.svg")
        .size(px(size))
        .flex_none()
        .text_color(rgb(color))
        .into_any_element()
}

pub fn bolt(color: u32, size: f32) -> AnyElement {
    div()
        .size(px(size))
        .flex_none()
        .child(icons::bolt_icon_sized(color, size))
        .into_any_element()
}

/// Tab and Shift-Tab. Call from the view's key handler. True when it moved.
pub fn move_focus(ev: &KeyDownEvent, window: &mut Window, cx: &mut App) -> bool {
    if ev.keystroke.key != "tab" {
        return false;
    }
    if ev.keystroke.modifiers.shift {
        window.focus_prev(cx);
    } else {
        window.focus_next(cx);
    }
    true
}

/// Clicking a button can take it off the page, and the keyboard would go
/// with it: Esc and Tab would do nothing. Call when rendering `page`, to
/// give it the keyboard back when that happens.
pub fn keep_focus(page: &FocusHandle, window: &mut Window, cx: &mut App) {
    if page.contains_focused(window, cx) {
        let page = page.clone();
        window.on_next_frame(move |window, cx| {
            if !page.contains_focused(window, cx) {
                window.focus(&page, cx);
            }
        });
    }
}

/// Something to click: named, reachable with Tab, and outlined when the
/// keyboard is on it.
pub fn control(id: impl Into<SharedString>, name: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id.into())
        .a11y_button(name)
        .tab_index(0)
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|s| s.border_color(rgb(theme::ink())))
        .cursor_pointer()
}

/// The page's one main button, as wide as the page. Without a click handler
/// it's disabled, and says so to screen readers by not being a button.
pub fn main_button(
    id: &'static str,
    label: impl Into<SharedString>,
    click: Option<impl Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
) -> AnyElement {
    let label: SharedString = label.into();
    let shape = |d: Stateful<Div>| {
        d.w_full()
            .flex()
            .justify_center()
            .py(px(10.))
            .px_3()
            .rounded(px(theme::R_INPUT))
            .text_size(px(theme::T_BODY))
            .font_weight(FontWeight::SEMIBOLD)
            .text_center()
            .child(label.clone())
    };
    match click {
        Some(click) => shape(control(id, label.clone()))
            .bg(rgb(theme::vermilion()))
            .text_color(rgb(theme::washi()))
            .hover(|s| s.opacity(0.9))
            .on_click(click)
            .into_any_element(),
        None => shape(div().id(id))
            .border_1()
            .border_color(rgb(theme::hairline()))
            .bg(rgb(theme::panel()))
            .text_color(rgb(theme::muted()))
            .into_any_element(),
    }
}

/// A smaller button with a border.
pub fn button(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Stateful<Div> {
    let label: SharedString = label.into();
    control(id, label.clone())
        .flex_none()
        .border_color(rgb(theme::hairline()))
        .hover(|s| s.border_color(rgb(theme::muted())))
        .px_3()
        .py_1()
        .rounded(px(theme::R_EMBED))
        .text_size(px(theme::T_UI))
        .text_color(rgb(theme::ink()))
        .child(label)
}

/// A button that reads as a link: the lesser choice next to a main one.
pub fn link(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    color: u32,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    control(id, label.clone())
        .flex_none()
        .px_1()
        .py_1()
        .rounded(px(theme::R_EMBED))
        .text_size(px(theme::T_UI))
        .text_color(rgb(color))
        .hover(|s| s.bg(theme::hover_wash()))
        .child(label)
}

/// One of a row of tabs or choices that share the width.
pub struct Tab {
    pub label: SharedString,
    pub icon: Option<AnyElement>,
}

impl Tab {
    pub fn new(label: impl Into<SharedString>, icon: AnyElement) -> Self {
        Self {
            label: label.into(),
            icon: Some(icon),
        }
    }

    pub fn text(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            icon: None,
        }
    }
}

pub fn tabs(
    id: &'static str,
    tabs: Vec<Tab>,
    selected: usize,
    pick: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    div()
        .w_full()
        .flex()
        .gap_1()
        .p(px(3.))
        .rounded(px(theme::R_INPUT))
        .bg(rgb(theme::panel()))
        .children(tabs.into_iter().enumerate().map(|(i, tab)| {
            let on = i == selected;
            let pick = pick.clone();
            div()
                .id(SharedString::from(format!("{id}-{i}")))
                .a11y_tab(tab.label.clone(), on)
                .tab_index(0)
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .gap_1p5()
                .py_1()
                .rounded(px(theme::R_EMBED))
                .border_1()
                .border_color(gpui::transparent_black())
                .when(on, |d| {
                    d.bg(rgb(theme::washi()))
                        .border_color(rgb(theme::hairline()))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .focus_visible(|s| s.border_color(rgb(theme::ink())))
                .cursor_pointer()
                .text_size(px(theme::T_UI))
                .text_color(rgb(if on { theme::ink() } else { theme::muted() }))
                .on_click(move |_, window, cx| pick(i, window, cx))
                .children(tab.icon)
                .child(tab.label)
        }))
}

/// The amount, large, and what it's in. Clicking anywhere on the row types
/// in it.
pub fn amount_field(input: &Entity<Input>, unit: impl Into<SharedString>, cx: &App) -> Div {
    let unit: SharedString = unit.into();
    let field = input.clone();
    let (long, empty) = {
        let i = input.read(cx);
        (i.content.len() > 9, i.amount() == 0)
    };
    div()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .id("amount-field")
                .w_full()
                .h(px(56.))
                .line_height(px(56.))
                .overflow_hidden()
                .cursor_text()
                .text_size(px(if long { 34. } else { 44. }))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(if empty {
                    theme::muted()
                } else {
                    theme::vermilion()
                }))
                .on_click(move |_, window, cx| {
                    let focus = field.read(cx).focus_handle(cx);
                    window.focus(&focus, cx);
                })
                .child(input.clone()),
        )
        .child(small(unit))
}

/// What an amount of grains is in: "grains · 0.0001 XSL".
pub fn grains_unit(grains: u64) -> String {
    format!("grains · {} XSL", xsl(grains))
}

/// "1 grain" or "10,000 grains".
pub fn grains(n: u64) -> String {
    amount_of(n, "grain")
}

pub fn sats(n: u64) -> String {
    amount_of(n, "sat")
}

fn amount_of(n: u64, unit: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{} {unit}{s}", grouped(n))
}

/// A field with a border, one line or as tall as `height` asks.
pub fn field(id: &'static str, input: &Entity<Input>, height: Option<f32>) -> Stateful<Div> {
    let target = input.clone();
    div()
        .id(id)
        .w_full()
        .min_w_0()
        .when_some(height, |d, h| d.min_h(px(h)))
        .when(height.is_none(), |d| d.h(px(34.)).overflow_hidden())
        .px_2()
        .py(px(5.))
        .rounded(px(theme::R_INPUT))
        .bg(rgb(theme::panel()))
        .border_1()
        .border_color(rgb(theme::hairline()))
        .cursor_text()
        .text_size(px(theme::T_BODY))
        .on_click(move |_, window, cx| {
            let focus = target.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        })
        .child(input.clone())
}

pub fn panel() -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .rounded(px(theme::R_MEDIA))
        .bg(rgb(theme::panel()))
        .border_1()
        .border_color(rgb(theme::hairline()))
}

pub fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(theme::T_OPENED))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::ink()))
        .child(text.into())
}

/// A quiet line.
pub fn small(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(theme::T_SMALL))
        .text_color(rgb(theme::muted()))
        .child(text.into())
}

/// A sentence the page explains itself with.
pub fn muted(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(theme::T_UI))
        .text_color(rgb(theme::muted()))
        .child(text.into())
}

pub fn problem(text: impl Into<SharedString>) -> Div {
    div()
        .w_full()
        .text_size(px(theme::T_UI))
        .text_color(rgb(theme::err()))
        .child(text.into())
}

/// Something to know before going on. A warning has a bar in the warning
/// color.
pub fn note(text: impl Into<SharedString>, warns: bool) -> Div {
    div()
        .w_full()
        .pl_2()
        .border_l_2()
        .border_color(rgb(if warns {
            theme::warn()
        } else {
            theme::hairline()
        }))
        .text_size(px(theme::T_UI))
        .text_color(rgb(if warns { theme::ink() } else { theme::muted() }))
        .child(text.into())
}

/// A setting that's on or off, with what it does under its name.
pub fn switch_row(
    id: &'static str,
    label: &'static str,
    help: impl Into<SharedString>,
    on: bool,
    click: Option<impl Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
) -> Stateful<Div> {
    let row = div()
        .id(id)
        .a11y_toggle(label, on)
        .w_full()
        .flex()
        .items_center()
        .gap_3()
        .p_3()
        .rounded(px(theme::R_MEDIA))
        .bg(rgb(theme::panel()))
        .border_1()
        .border_color(rgb(theme::hairline()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_size(px(theme::T_UI))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::ink()))
                        .child(label),
                )
                .child(small(help)),
        )
        .child(knob(on));
    match click {
        Some(click) => row
            .tab_index(0)
            .focus_visible(|s| s.border_color(rgb(theme::ink())))
            .cursor_pointer()
            .on_click(click),
        None => row.opacity(0.6),
    }
}

fn knob(on: bool) -> Div {
    div()
        .flex_none()
        .w(px(34.))
        .h(px(20.))
        .p(px(2.))
        .flex()
        .when(on, |d| d.justify_end())
        .rounded_full()
        .bg(rgb(if on {
            theme::vermilion()
        } else {
            theme::hairline()
        }))
        .child(div().size(px(16.)).rounded_full().bg(rgb(theme::washi())))
}

/// The dialogs' shape (docs/design.md, States): a title that's a question,
/// a sentence, and the buttons at the end with the main one last.
pub fn question(
    title_text: impl Into<SharedString>,
    body: impl Into<SharedString>,
    buttons: Vec<AnyElement>,
) -> Div {
    panel()
        .p_3()
        .gap_2()
        .child(
            div()
                .text_size(px(theme::T_BODY))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::ink()))
                .child(title_text.into()),
        )
        .child(muted(body))
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .children(buttons),
        )
}

/// How many of something: "1 payment", "2 payments".
pub fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The strip that says a private key was kept out of a field (D17).
pub fn key_warning(cx: &App) -> Option<AnyElement> {
    cx.try_global::<crate::input::NsecWarn>()
        .is_some_and(|w| w.0)
        .then(|| {
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .rounded(px(theme::R_EMBED))
                .border_1()
                .border_color(rgb(theme::err()))
                .px_3()
                .py_2()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(theme::err()))
                        .child("That looks like a private key (nsec…). Nothing was pasted. A key has no business here."),
                )
                .child(
                    link("nsec-dismiss", "Dismiss", theme::muted())
                        .on_click(|_, _, cx| cx.set_global(crate::input::NsecWarn(false))),
                )
                .into_any_element()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_agree_with_their_unit() {
        assert_eq!(grains(1), "1 grain");
        assert_eq!(grains(10_000), "10,000 grains");
        assert_eq!(sats(0), "0 sats");
        assert_eq!(grains_unit(10_000), "grains · 0.0001 XSL");
        assert_eq!(count(1, "zap is", "zaps are"), "1 zap is");
    }
}
