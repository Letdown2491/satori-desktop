//! The "Back to top" pill (#101, D152), Satori for Android's thread pill:
//! at the top center of threads, articles and profiles, shown while the
//! reader scrolls up and isn't at the top. It hides when they scroll down
//! or reach the top, and clicking it scrolls to the top.
//!
//! Only the reader's own scrolling counts. GPUI calls a list's scroll
//! handler for wheel and touchpad input alone, so the views mark it there
//! ([`TopPill::wheel`]) and the pill decides at render, where the list's
//! position can be read ([`TopPill::observe`]). Rows loading or growing
//! above the reader, a thread opening at a reply, or the window resizing
//! move the position without a wheel mark, so they never show the pill.

use gpui::{App, ListOffset, ListState, Stateful, Window, div, prelude::*, px, rgb};

use crate::a11y::A11y;
use crate::theme;

/// Where a list is scrolled to: its top row and the offset into it.
type Pos = (usize, f32);

/// One list's pill state.
#[derive(Default)]
pub struct TopPill {
    /// The position at the last render.
    last: Option<Pos>,
    /// The reader scrolled since the last render.
    wheel: bool,
    shown: bool,
}

impl TopPill {
    /// The reader scrolled the list (call from its scroll handler).
    pub fn wheel(&mut self) {
        self.wheel = true;
    }

    /// At render: read where the list is and decide. Returns whether the
    /// pill shows.
    pub fn observe(&mut self, list: &ListState) -> bool {
        let top = list.logical_scroll_top();
        let now = (top.item_ix, f32::from(top.offset_in_item));
        self.shown = decide(self.shown, self.last, now, self.wheel);
        self.last = Some(now);
        self.wheel = false;
        self.shown
    }

    /// Scroll `list` to its top and hide the pill.
    pub fn jump_to_top(&mut self, list: &ListState) {
        list.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
        self.shown = false;
        self.wheel = false;
        self.last = Some((0, 0.));
    }
}

/// The pill's rule. At the top it hides. Otherwise only the reader's own
/// scrolling changes it: up shows it, down hides it.
fn decide(shown: bool, last: Option<Pos>, now: Pos, wheel: bool) -> bool {
    if now.0 == 0 && now.1 <= 0.5 {
        return false;
    }
    let Some(last) = last else {
        return shown;
    };
    if !wheel {
        return shown;
    }
    match cmp(now, last) {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => shown,
    }
}

fn cmp(a: Pos, b: Pos) -> std::cmp::Ordering {
    a.0.cmp(&b.0)
        .then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
}

/// The pill, floated at the top center of a `relative()` parent. Drawn
/// like the new posts pill. The click is sealed so it never opens the
/// post underneath.
pub fn pill(
    id: impl Into<gpui::ElementId>,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .absolute()
        .top(px(8.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(button(id, on_click))
}

fn button(
    id: impl Into<gpui::ElementId>,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .a11y_button("Back to top")
        .cursor_pointer()
        .flex_none()
        .px_4()
        .py_1p5()
        .rounded_full()
        .border_1()
        .border_color(rgb(theme::hairline()))
        .bg(rgb(theme::washi()))
        .text_size(px(theme::T_SMALL))
        .text_color(rgb(theme::vermilion()))
        .hover(|s| {
            s.border_color(rgb(theme::vermilion()))
                .text_color(rgb(theme::ink()))
        })
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_click(window, cx);
        })
        .child("↑ Back to top")
}

#[cfg(test)]
mod tests {
    use super::decide;

    #[test]
    fn scrolling_up_shows_it_and_down_hides_it() {
        assert!(decide(false, Some((10, 5.)), (9, 40.), true));
        assert!(decide(false, Some((10, 5.)), (10, 2.), true));
        assert!(!decide(true, Some((10, 5.)), (10, 9.), true));
        assert!(!decide(true, Some((10, 5.)), (12, 0.), true));
    }

    #[test]
    fn the_top_always_hides_it() {
        assert!(!decide(true, Some((1, 0.)), (0, 0.), true));
        assert!(!decide(true, Some((1, 0.)), (0, 0.), false));
    }

    #[test]
    fn only_the_readers_scrolling_changes_it() {
        // A thread opening at a reply, earlier posts loading above, rows
        // growing or the window resizing: no wheel, no change.
        assert!(!decide(false, Some((1, 0.)), (0, 300.), false));
        assert!(!decide(false, None, (1, 0.), false));
        assert!(decide(true, Some((5, 0.)), (9, 0.), false));
        // A wheel tick that didn't move keeps the pill as it was.
        assert!(decide(true, Some((5, 0.)), (5, 0.), true));
    }
}
