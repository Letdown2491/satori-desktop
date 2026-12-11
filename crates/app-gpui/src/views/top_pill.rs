//! The back-to-top button (#101, D161): a round button at the bottom
//! right of every feed, thread, article and profile, shown once the
//! reader is a few rows down. Clicking it scrolls to the top.
//!
//! Desktop keeps its round button where Satori for Android has a pill
//! that shows while scrolling up: with a mouse, a fixed corner target is
//! easier to reach, and scrolling up with the wheel doesn't mean "take me
//! back" the way a flick does. Each view reads its list's position at
//! render ([`TopPill::observe`]), so there is no state to fall out of
//! step with the list.

use gpui::{App, ListOffset, ListState, Stateful, Window, div, prelude::*, px, rgb};

use crate::a11y::A11y;
use crate::{icons, theme};

/// How many rows down the button appears: a few, not a dozen (the owner
/// kept scrolling before thinking "where is it").
pub(crate) const DEEP_AT: usize = 3;

/// One list's button state.
#[derive(Default)]
pub struct TopPill {
    shown: bool,
}

impl TopPill {
    /// At render: read where the list is. Returns whether the button
    /// shows.
    pub fn observe(&mut self, list: &ListState) -> bool {
        self.shown = deep(list.logical_scroll_top().item_ix);
        self.shown
    }

    /// The reader scrolled (call from the list's scroll handler, with the
    /// top visible row). Returns whether the button changed, so the view
    /// repaints.
    pub fn scrolled(&mut self, top_row: usize) -> bool {
        let now = deep(top_row);
        std::mem::replace(&mut self.shown, now) != now
    }

    /// Scroll `list` to its top and hide the button.
    pub fn jump_to_top(&mut self, list: &ListState) {
        list.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
        self.shown = false;
    }
}

/// The button's rule: the reader's top row is a few rows down.
pub(crate) fn deep(top_row: usize) -> bool {
    top_row >= DEEP_AT
}

/// The button, floated at the bottom right of a `relative()` parent. The
/// click is sealed: the button floats over the posts, and an unsealed
/// click falls through to the post beneath (the owner saw a thread open
/// instead). 44px, not 38: a round target this small catches edge misses
/// on the card under it.
pub fn pill(
    id: impl Into<gpui::ElementId>,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    button(id, on_click)
}

fn button(
    id: impl Into<gpui::ElementId>,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .a11y_button("Back to top")
        .absolute()
        .bottom(px(20.))
        .right(px(24.))
        .size(px(44.))
        .rounded_full()
        .cursor_pointer()
        .border_1()
        .border_color(rgb(theme::hairline()))
        .bg(rgb(theme::washi()))
        .hover(|s| s.border_color(rgb(theme::vermilion())))
        .flex()
        .items_center()
        .justify_center()
        .tooltip(crate::views::shell::tip("Back to top"))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_click(window, cx);
        })
        // The arrow in vermilion: on a quiet washi circle a quiet glyph
        // reads as furniture.
        .child(icons::arrow_up_icon(theme::vermilion()))
}

#[cfg(test)]
mod tests {
    use super::deep;

    #[test]
    fn it_shows_a_few_rows_down() {
        assert!(!deep(0));
        assert!(!deep(2));
        assert!(deep(3));
        assert!(deep(400));
    }
}
