//! The room a pane really has (#98): its width and height as laid out, so
//! pictures and videos size to the column they're in rather than to the
//! 640px reading column. The shell lays a [`track`] over each pane; the
//! pane's own rows read [`of`] by the pane's entity id. A change re-renders
//! that pane once, on the next frame.

use std::collections::HashMap;
use std::sync::OnceLock;

use gpui::{EntityId, IntoElement, Styled, canvas};
use parking_lot::Mutex;

/// The room before a pane's first layout: the reading column, a tall
/// window.
const DEFAULT: (f32, f32) = (crate::views::content::COL_W, 900.0);

static ROOM: OnceLock<Mutex<HashMap<EntityId, (f32, f32)>>> = OnceLock::new();

fn book() -> &'static Mutex<HashMap<EntityId, (f32, f32)>> {
    ROOM.get_or_init(Default::default)
}

/// The pane's (width, height) as last laid out.
pub fn of(pane: EntityId) -> (f32, f32) {
    book().lock().get(&pane).copied().unwrap_or(DEFAULT)
}

static WHOLE: OnceLock<Mutex<std::collections::HashSet<EntityId>>> = OnceLock::new();

/// Mark a pane as one that shows pictures whole (#98): the opened post's
/// thread. Feeds cut very tall pictures; this pane never does.
pub fn set_whole(pane: EntityId) {
    WHOLE.get_or_init(Default::default).lock().insert(pane);
}

/// Whether `pane` shows pictures whole.
pub fn whole(pane: EntityId) -> bool {
    WHOLE.get().is_some_and(|w| w.lock().contains(&pane))
}

/// Forget a closed pane's room and mark.
pub fn forget(pane: EntityId) {
    book().lock().remove(&pane);
    if let Some(w) = WHOLE.get() {
        w.lock().remove(&pane);
    }
}

/// An invisible layer filling the pane that records its size at layout,
/// and re-renders the pane when the size changed by a pixel or more.
pub fn track(pane: EntityId) -> impl IntoElement {
    canvas(
        move |bounds, _window, cx| {
            let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let changed = {
                let mut book = book().lock();
                let old = book.insert(pane, size);
                old.is_none_or(|(w, h)| (w - size.0).abs() >= 1.0 || (h - size.1).abs() >= 1.0)
            };
            if changed {
                cx.notify(pane);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}
