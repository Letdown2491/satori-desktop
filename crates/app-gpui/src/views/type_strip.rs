//! The type filter (#129): All, Notes, Articles, Photos, Videos, Polls,
//! Android's list, at the top of a home feed or column. Drawn like the
//! profile's tabs. Relay feeds can't be filtered yet, so there it is
//! greyed out rather than hidden, as on Android.

use std::rc::Rc;

use gpui::{App, Div, SharedString, div, prelude::*, px, rgb};

use super::content;
use super::feed::Browse;
use crate::a11y::A11y;
use crate::theme;

/// What a pick does: the feed's type, `None` for All.
pub type OnPick = Rc<dyn Fn(Option<Browse>, &mut App)>;

/// The strip. `on_pick` is `None` where the feed can't be filtered.
pub fn strip(id: &str, selected: Option<Browse>, on_pick: Option<OnPick>) -> Div {
    let enabled = on_pick.is_some();
    let choices = std::iter::once(None).chain(Browse::TYPES.into_iter().map(Some));
    let mut row = div()
        .w_full()
        .max_w(px(content::COL_W))
        .flex()
        .flex_wrap()
        .gap_x_4()
        .gap_y_1()
        .px_4()
        .py_2();
    for ty in choices {
        let label = ty.map_or("All", Browse::label);
        let on = ty == selected;
        let mut chip = div()
            .id(SharedString::from(format!("{id}-type-{label}")))
            .text_size(px(theme::T_UI))
            .text_color(rgb(if on && enabled {
                theme::ink()
            } else {
                theme::muted()
            }))
            .when(on, |d| d.underline())
            .child(label);
        chip = match &on_pick {
            Some(pick) => {
                let pick = pick.clone();
                chip.cursor_pointer()
                    .a11y_toggle(label, on)
                    .hover(|s| s.text_color(rgb(theme::ink())))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        if !on {
                            pick(ty, cx);
                        }
                    })
            }
            None => chip
                .opacity(0.5)
                .a11y_toggle(label, on)
                .tooltip(super::shell::tip("Relay feeds can't be filtered yet")),
        };
        row = row.child(chip);
    }
    div()
        .w_full()
        .flex()
        .justify_center()
        .border_b_1()
        .border_color(rgb(theme::hairline()))
        .child(row)
}
