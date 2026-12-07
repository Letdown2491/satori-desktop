//! The action row: reply · like · zap · repost (with Quote in its menu) · bookmark.
//!
//! TODO(port): src/render/actions.ts (and the GTK note_card's action row) —
//! the timeline's row, extracted (#16) so the thread pane's notes wear the
//! same affordances instead of the reply-only button. One row, many
//! surfaces; notifications compact cards can adopt it later.
//!
//! The row is state-blind (§1.2: views are projections of state; the
//! mutation is the host's business). The glyph states ride in as
//! [`ActionState`]; the toggles go out through the [`ActionHost`] trait —
//! `Feed` keeps its optimistic mirrors, `ThreadView` keeps its own, both
//! funnel publishes through `core` (commit()).

use std::sync::Arc;
use std::time::Duration;

use crate::a11y::A11y;
use gpui::{
    AnimationExt, Context, Div, Entity, SharedString, anchored, deferred, div, prelude::*, px, rgb,
};
use nostr::prelude::*;

use super::nav::Nav;
use crate::desktop;
use crate::{icons, theme};

/// Hold (~500ms) or right-click = the amount sheet; tap = 21 sats.
const ZAP_HOLD: Duration = Duration::from_millis(500);

/// The zap button's press in progress: which button, and when the press
/// began. It lives outside the row because the row is rebuilt on every
/// render, and a render between press and release (a focus change does
/// it) used to lose the start time and drop the click (#125). One mouse,
/// so one press at a time.
mod zap_press {
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    thread_local! {
        static PRESS: RefCell<Option<(String, Instant)>> = const { RefCell::new(None) };
    }

    pub fn begin(key: &str, at: Instant) {
        PRESS.with(|p| *p.borrow_mut() = Some((key.to_string(), at)));
    }

    /// The release on `key`'s button: `Some(held)` if a press on that same
    /// button is pending, which it consumes, so one press can only zap once.
    pub fn end(key: &str, at: Instant, hold: Duration) -> Option<bool> {
        PRESS.with(|p| {
            let mut p = p.borrow_mut();
            match p.take() {
                Some((k, t0)) if k == key => Some(at.saturating_duration_since(t0) >= hold),
                other => {
                    *p = other;
                    None
                }
            }
        })
    }

    /// Released somewhere else: the press is abandoned.
    pub fn cancel(key: &str) {
        PRESS.with(|p| {
            let mut p = p.borrow_mut();
            if p.as_ref().is_some_and(|(k, _)| k == key) {
                *p = None;
            }
        });
    }
}

/// The row's open popup, by key: the repost menu (Repost or Undo repost,
/// then Quote) or Add to List. Like the zap press it lives outside the
/// rebuilt row, and one popup is open at a time.
mod row_menu {
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    /// How long after a press outside closed a popup a click on its own
    /// button still counts as that same press.
    const SAME_PRESS: Duration = Duration::from_millis(500);

    thread_local! {
        static OPEN: RefCell<Option<String>> = const { RefCell::new(None) };
        /// The popup a press outside just closed, and when.
        static CLOSED_OUTSIDE: RefCell<Option<(String, Instant)>> = const { RefCell::new(None) };
    }

    pub fn is_open(key: &str) -> bool {
        OPEN.with(|o| o.borrow().as_deref() == Some(key))
    }

    /// Open `key`'s menu, or close it if it is the one open. A click on
    /// the button of a popup that the same press just closed (the press
    /// lands outside the popup first) leaves it closed.
    pub fn toggle(key: &str) {
        let just_closed = CLOSED_OUTSIDE.with(|c| {
            c.borrow_mut()
                .take()
                .is_some_and(|(k, at)| k == key && at.elapsed() < SAME_PRESS)
        });
        if just_closed {
            return;
        }
        OPEN.with(|o| {
            let mut o = o.borrow_mut();
            *o = if o.as_deref() == Some(key) {
                None
            } else {
                Some(key.to_string())
            };
        });
    }

    /// A press outside `key`'s open popup: close it, and remember that,
    /// so the press's click on the popup's own button doesn't reopen it.
    pub fn close_outside(key: &str) {
        if is_open(key) {
            CLOSED_OUTSIDE.with(|c| *c.borrow_mut() = Some((key.to_string(), Instant::now())));
        }
        close(key);
    }

    /// Close `key`'s menu if it is the one open.
    pub fn close(key: &str) {
        OPEN.with(|o| {
            let mut o = o.borrow_mut();
            if o.as_deref() == Some(key) {
                *o = None;
            }
        });
    }
}

/// One row of the repost menu.
fn repost_menu_row(
    id: String,
    label: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
        .a11y_button(label)
        .cursor_pointer()
        .px(px(12.0))
        .py(px(8.0))
        .text_size(px(theme::T_UI))
        .text_color(rgb(theme::ink()))
        .hover(|s| s.bg(rgb(theme::hairline())))
        .on_click(on_click)
        .child(label)
}

/// What the row's toggles DO on their host. The host owns the optimistic
/// mirrors and the core publishes; the row only calls.
pub trait ActionHost: super::engagement::Host {
    fn toggle_like(&mut self, ev: &Event, cx: &mut Context<Self>);
    /// The heart's right-click: open/close the row's reaction quick-set.
    fn toggle_reaction_picker(&mut self, id: EventId, cx: &mut Context<Self>);
    /// A picked quick-set reaction (positive unicode glyphs; the heart
    /// stays the plain click).
    fn react_with(&mut self, ev: &Event, content: &str, cx: &mut Context<Self>);
    fn toggle_repost(&mut self, ev: &Event, cx: &mut Context<Self>);
    fn toggle_bookmark(&mut self, ev: &Event, cx: &mut Context<Self>);
    fn zap_tap(&mut self, ev: &Event, cx: &mut Context<Self>);
}

/// The glyph states at paint time (the host's mirrors, snapshotted per row).
#[derive(Clone, Copy)]
pub struct ActionState {
    pub liked: bool,
    pub reposted: bool,
    pub bookmarked: bool,
    pub zapped: bool,
    /// A zap is in flight on this note (the Feather one-per-note rule).
    pub zapping: bool,
    /// No wallet behind the tap → the dim glyph opens the wallet pane.
    pub wallet_ready: bool,
    /// Comment/reply count for the bubble (0 = bare glyph).
    pub replies: usize,
    /// The reaction quick-set is open on this row (the heart's
    /// right-click).
    pub picker_open: bool,
    pub reduced_motion: bool,
}

/// The reaction quick-set (the heart's right-click): fixed, positive —
/// the house posture never sends a negative reaction, and the heart
/// itself stays the plain click's default. Content `"+"` = the heart
/// (NIP-25's like marker, what every compatible client already counts);
/// the rest ride as their unicode body.
const QUICKSET: &[(&str, &str)] = &[
    ("👍", "thumbs up"),
    ("❤️", "heart"),
    ("😂", "laugh"),
    ("😮", "wow"),
    ("😢", "sad"),
];

/// The row: body→actions at S3 (8px), glyph buttons with the hover wash.
/// `key` seeds the element ids (the note id hex — unique per subtree).
pub(crate) fn action_row<H: ActionHost>(
    key: &str,
    ev: &Arc<Event>,
    st: ActionState,
    handle: Entity<H>,
) -> Div {
    let ev_for_reply = ev.clone();
    let ev_for_like = ev.clone();
    let ev_for_bookmark = ev.clone();
    let ev_for_repost = ev.clone();
    let ev_for_quote = ev.clone();
    let ev_for_zap = ev.clone();
    let handle_reply = handle.clone();
    let handle_like = handle.clone();
    let handle_picker = handle.clone();
    let handle_bookmark = handle.clone();
    let handle_repost = handle.clone();
    let handle_quote = handle.clone();
    let handle_zap = handle.clone();

    let details_open = super::details::view(&ev.id);
    let ev_for_details = ev.clone();
    let handle_details = handle.clone();
    let row = div()
        .w_full()
        .flex()
        .gap_5()
        .items_center()
        .mt_1()
        // The reply door (thread.rs reply-to): opens the composer carrying
        // this note as the parent.
        .child(
            div()
                .id(SharedString::from(format!("reply-{key}")))
                .a11y_button(if st.replies > 0 {
                    format!("Reply, {} replies", st.replies)
                } else {
                    "Reply".to_string()
                })
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let ev = ev_for_reply.clone();
                    handle_reply.update(cx, |_, cx| {
                        // The reply sheet (#21): replying never navigates
                        // away — a floating card over the current pane.
                        cx.emit(Nav::OpenReply((*ev).clone()));
                    });
                })
                .hover(|s| s.bg(theme::hover_wash()))
                .flex()
                .items_center()
                .gap_1()
                .child(icons::bubble_icon(theme::muted()))
                .children((st.replies > 0).then(|| {
                    div()
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(theme::muted()))
                        .child(st.replies.to_string())
                })),
        )
        .child(
            div()
                .id(SharedString::from(format!("like-{key}")))
                .a11y_toggle("Like", st.liked)
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let ev = ev_for_like.clone();
                    handle_like.update(cx, |host, cx| host.toggle_like(&ev, cx));
                })
                // Right-click = the reaction quick-set (more than just the
                // heart): the bolt's pattern, one pane-local strip.
                .on_mouse_down(gpui::MouseButton::Right, {
                    let id = ev.id;
                    let handle_picker = handle_picker.clone();
                    move |_, _, cx| {
                        handle_picker.update(cx, |host, cx| host.toggle_reaction_picker(id, cx));
                    }
                })
                .hover(|s| s.bg(theme::hover_wash()))
                // The heart doubles as the quick-set's door; the click alone
                // doesn't say so.
                .tooltip(super::shell::tip(
                    "React: click to like, right-click for more",
                ))
                .child(icons::heart_icon(if st.liked {
                    theme::vermilion()
                } else {
                    theme::muted()
                })),
        )
        // The bolt (NIP-57, D20): tap = 21 sats, no dialog; hold (~500ms)
        // or right-click = the amount sheet. States: dim (no wallet) /
        // muted (idle) / amber breathing (in flight) / vermilion (settled).
        .child({
            let color = if st.zapping {
                theme::warn()
            } else if st.zapped {
                theme::vermilion()
            } else if !st.wallet_ready {
                theme::hairline()
            } else {
                theme::muted()
            };
            let press_key = format!("zap-{key}");
            let bolt = div()
                .id(SharedString::from(format!("zap-{key}")))
                .a11y_button(if st.zapped { "Zapped" } else { "Zap" })
                .cursor_pointer()
                .hover(|s| s.bg(theme::hover_wash()))
                // Right-click opens the sheet at once.
                .on_mouse_down(gpui::MouseButton::Right, {
                    let ev = ev_for_zap.clone();
                    let handle = handle_zap.clone();
                    move |_, _, cx| {
                        handle.update(cx, |_, cx| {
                            cx.emit(Nav::OpenZapSheet((*ev).clone()));
                        });
                    }
                })
                // Left: remember when the press began; the release decides
                // tap vs hold (no timer machinery, the decision is honest
                // at release). The press survives re-renders (zap_press).
                .on_mouse_down(gpui::MouseButton::Left, {
                    let press_key = press_key.clone();
                    move |_, _, _| zap_press::begin(&press_key, std::time::Instant::now())
                })
                .on_mouse_up_out(gpui::MouseButton::Left, {
                    let press_key = press_key.clone();
                    move |_, _, _| zap_press::cancel(&press_key)
                })
                .on_mouse_up(gpui::MouseButton::Left, {
                    let press_key = press_key.clone();
                    let ev = ev_for_zap.clone();
                    let handle = handle_zap.clone();
                    move |_, _, cx| {
                        let Some(held) =
                            zap_press::end(&press_key, std::time::Instant::now(), ZAP_HOLD)
                        else {
                            return;
                        };
                        handle.update(cx, |host, cx| {
                            if held {
                                cx.emit(Nav::OpenZapSheet((*ev).clone()));
                            } else {
                                host.zap_tap(&ev, cx);
                            }
                        });
                    }
                })
                .child(icons::bolt_icon(color));
            // In flight and motion allowed: breathe (a slow opacity
            // triangle — payment pending, nothing more).
            if st.zapping && !st.reduced_motion {
                bolt.with_animation(
                    SharedString::from(format!("zap-pulse-{key}")),
                    gpui::Animation::new(Duration::from_millis(900)).repeat(),
                    |el, delta| el.opacity(0.55 - 0.25 * (2.0 * delta - 1.0).abs()),
                )
                .into_any_element()
            } else if st.zapping {
                // Reduced motion: a steady mid-amber, no pulsing.
                div().opacity(0.7).child(bolt).into_any_element()
            } else {
                bolt.into_any_element()
            }
        })
        // Repost and Quote share one button, as on Android: a click opens
        // a small menu with Repost (or Undo repost) and Quote.
        .child({
            let menu_key = format!("repost-{key}");
            let open = row_menu::is_open(&menu_key);
            let mut button = div()
                .id(SharedString::from(menu_key.clone()))
                .a11y_button(if st.reposted {
                    "Reposted, more options"
                } else {
                    "Repost or quote"
                })
                .cursor_pointer()
                .on_click({
                    let menu_key = menu_key.clone();
                    let handle = handle_repost.clone();
                    move |_, _, cx| {
                        row_menu::toggle(&menu_key);
                        handle.update(cx, |_, cx| cx.notify());
                    }
                })
                .hover(|s| s.bg(theme::hover_wash()))
                .child(icons::repost_icon(if st.reposted {
                    theme::vermilion()
                } else {
                    theme::muted()
                }));
            if open {
                let card = div()
                    .occlude()
                    .w(px(160.0))
                    .rounded(px(theme::R_INPUT))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .bg(rgb(theme::washi()))
                    .shadow_md()
                    .py(px(4.0))
                    .on_mouse_down_out({
                        let menu_key = menu_key.clone();
                        let handle = handle_repost.clone();
                        move |_, _, cx| {
                            row_menu::close_outside(&menu_key);
                            handle.update(cx, |_, cx| cx.notify());
                        }
                    })
                    .child(repost_menu_row(
                        format!("repost-do-{key}"),
                        if st.reposted { "Undo repost" } else { "Repost" },
                        {
                            let menu_key = menu_key.clone();
                            let handle = handle_repost.clone();
                            move |_, _, cx| {
                                row_menu::close(&menu_key);
                                let ev = ev_for_repost.clone();
                                handle.update(cx, |host, cx| host.toggle_repost(&ev, cx));
                            }
                        },
                    ))
                    .child(repost_menu_row(format!("repost-quote-{key}"), "Quote", {
                        let menu_key = menu_key.clone();
                        move |_, _, cx| {
                            row_menu::close(&menu_key);
                            let ev = ev_for_quote.clone();
                            handle_quote.update(cx, |_, cx| {
                                cx.emit(Nav::OpenQuote((*ev).clone()));
                            });
                        }
                    }));
                button = button.child(deferred(
                    anchored()
                        .snap_to_window_with_margin(px(8.0))
                        .child(div().mt(px(22.0)).child(card)),
                ));
            }
            button
        })
        // Add to List (D148): Bookmarks, then your bookmark lists, each
        // with a check, as Android's dialog has them.
        .child({
            let menu_key = format!("lists-{key}");
            let open = row_menu::is_open(&menu_key);
            let mut button = div()
                .id(SharedString::from(menu_key.clone()))
                .a11y_button("Add to list")
                .cursor_pointer()
                .on_click({
                    let menu_key = menu_key.clone();
                    let ev = ev_for_bookmark.clone();
                    let handle = handle_bookmark.clone();
                    move |_, _, cx| {
                        row_menu::toggle(&menu_key);
                        if row_menu::is_open(&menu_key) {
                            let core = handle.read(cx).core().clone();
                            super::list_picker::open(&ev, core, cx);
                        } else {
                            super::list_picker::close();
                        }
                        handle.update(cx, |_, cx| cx.notify());
                    }
                })
                .hover(|s| s.bg(theme::hover_wash()))
                .child(icons::bookmark_icon(if st.bookmarked {
                    theme::vermilion()
                } else {
                    theme::muted()
                }));
            if open {
                let card = div()
                    .occlude()
                    .w(px(240.0))
                    .rounded(px(theme::R_INPUT))
                    .border_1()
                    .border_color(rgb(theme::hairline()))
                    .bg(rgb(theme::washi()))
                    .shadow_md()
                    .py(px(4.0))
                    .on_mouse_down_out({
                        let menu_key = menu_key.clone();
                        let handle = handle_bookmark.clone();
                        move |_, _, cx| {
                            row_menu::close_outside(&menu_key);
                            super::list_picker::close();
                            handle.update(cx, |_, cx| cx.notify());
                        }
                    })
                    .child(
                        div()
                            .px(px(12.0))
                            .pt(px(6.0))
                            .pb(px(2.0))
                            .text_size(px(theme::T_SMALL))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(theme::muted()))
                            .child("Add to list"),
                    )
                    .child(
                        super::list_picker::check_row(
                            SharedString::from(format!("lists-bookmarks-{key}")),
                            "Bookmarks".to_string(),
                            st.bookmarked,
                            None,
                        )
                        .on_click({
                            let ev = ev_for_bookmark.clone();
                            let handle = handle_bookmark.clone();
                            move |_, _, cx| {
                                let ev = ev.clone();
                                handle.update(cx, |host, cx| host.toggle_bookmark(&ev, cx));
                            }
                        }),
                    )
                    .children(super::list_picker::view(&ev.id));
                button = button.child(deferred(
                    anchored()
                        .snap_to_window_with_margin(px(8.0))
                        .child(div().mt(px(22.0)).child(card)),
                ));
            }
            button
        })
        // The chevron (D147): who reacted, zapped and reposted, opened
        // beneath the row. Fetched on open, so feeds don't pay for it.
        .child(div().flex_1())
        .child(
            div()
                .id(SharedString::from(format!("details-{key}")))
                .a11y_toggle("Reactions, zaps and reposts", details_open.is_some())
                .cursor_pointer()
                .hover(|s| s.bg(theme::hover_wash()))
                .on_click(move |_, _, cx| {
                    let core = handle_details.read(cx).core().clone();
                    let to_profile = handle_details.clone();
                    let open_profile: super::details::OpenProfile =
                        std::rc::Rc::new(move |pk, cx| {
                            to_profile.update(cx, |_, cx| cx.emit(Nav::OpenProfile(pk)));
                        });
                    super::details::toggle(&ev_for_details, core, open_profile, cx);
                    handle_details.update(cx, |_, cx| cx.notify());
                })
                .child(icons::chevron_icon(details_open.is_some(), theme::muted())),
        );
    // The quick-set strip (the heart's right-click): pane-local, beneath
    // the row — no overlay sheet for a five-glyph choice. A pick closes
    // it (react_with); a second right-click toggles it.
    if st.picker_open {
        let mut strip = div().flex().gap_3().items_center().mt_1();
        for (glyph, label) in QUICKSET {
            let ev = ev.clone();
            let handle = handle.clone();
            strip = strip.child(
                div()
                    .id(SharedString::from(format!("react-{key}-{label}")))
                    .a11y_button(*label)
                    .cursor_pointer()
                    .px_1()
                    .rounded(px(theme::R_EMBED))
                    .hover(|s| s.bg(theme::hover_wash()))
                    .on_click(move |_, _, cx| {
                        let ev = ev.clone();
                        let content = (*glyph).to_string();
                        handle.update(cx, |host, cx| host.react_with(&ev, &content, cx));
                    })
                    .text_size(px(theme::t_body()))
                    // The color emoji face as the run's primary font (see
                    // theme::EMOJI): through the UI face these five paint
                    // as DejaVu/Adwaita monochrome outlines.
                    .font_family(theme::EMOJI)
                    .tooltip(super::shell::tip(label))
                    .child(*glyph),
            );
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .child(row)
            .child(strip)
            .children(details_open)
    } else {
        div()
            .w_full()
            .flex()
            .flex_col()
            .child(row)
            .children(details_open)
    }
}

/// The paint-time reduced-motion pref (desktop.rs's portal read; the same
/// mirror feed.rs's render uses).
pub(crate) fn reduced_motion(cx: &mut gpui::App) -> bool {
    desktop::Desktop::get(cx).reduced_motion
}

#[cfg(test)]
mod tests {
    use super::{ZAP_HOLD, row_menu, zap_press};
    use std::time::{Duration, Instant};

    #[test]
    fn a_press_is_resolved_once_on_its_own_button() {
        let t0 = Instant::now();
        zap_press::begin("zap-a", t0);
        // A re-render between press and release used to lose the press;
        // the press is no longer tied to the rendered row.
        assert_eq!(zap_press::end("zap-b", t0, ZAP_HOLD), None);
        assert_eq!(
            zap_press::end("zap-a", t0 + Duration::from_millis(80), ZAP_HOLD),
            Some(false)
        );
        // The press was consumed: a second release can't zap again.
        assert_eq!(
            zap_press::end("zap-a", t0 + Duration::from_millis(90), ZAP_HOLD),
            None
        );
    }

    #[test]
    fn clicking_an_open_popups_button_closes_it() {
        row_menu::toggle("repost-a");
        assert!(row_menu::is_open("repost-a"));
        // The press lands outside the popup first and closes it; the
        // click on the button that follows must not open it again.
        row_menu::close_outside("repost-a");
        row_menu::toggle("repost-a");
        assert!(!row_menu::is_open("repost-a"));
        // The next click opens it as usual.
        row_menu::toggle("repost-a");
        assert!(row_menu::is_open("repost-a"));
        // A press outside that lands on another button opens that one.
        row_menu::close_outside("repost-a");
        row_menu::toggle("lists-a");
        assert!(row_menu::is_open("lists-a"));
        row_menu::close("lists-a");
    }

    #[test]
    fn holding_opens_the_sheet_and_releasing_elsewhere_cancels() {
        let t0 = Instant::now();
        zap_press::begin("zap-a", t0);
        assert_eq!(zap_press::end("zap-a", t0 + ZAP_HOLD, ZAP_HOLD), Some(true));
        zap_press::begin("zap-a", t0);
        zap_press::cancel("zap-a");
        assert_eq!(zap_press::end("zap-a", t0, ZAP_HOLD), None);
    }
}
