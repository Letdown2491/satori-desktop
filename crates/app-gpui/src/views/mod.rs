pub mod actions;
pub mod back_to_top;
pub mod cards;
pub mod composer;
pub mod content;
pub mod details;
pub mod drafts;
pub mod edit_profile;
pub mod engagement;
pub mod feed;
pub mod list_picker;
pub mod lists;
pub mod login;
pub mod long_note;
pub mod nav;
pub mod network;
pub mod notifications;
pub mod pay;
pub mod payto;
pub mod post_menu;
pub mod profile;
pub mod quotes;
pub mod reader;
pub(crate) mod replies;
pub mod scruple;
pub mod search;
pub mod settings;
pub mod shell;
pub mod states;
pub mod thread;
pub mod video_controls;
pub mod wallet;
pub mod wire;
pub mod zap;

/// The row to show at the top after a list's rows change (#100): rows
/// before `first` keep their number, and a row from `first` on is found
/// again by its id. `before` and `now` are those rows' ids, the list's
/// order before and after the change. Clamped to `rows`.
pub(crate) fn same_row<T: PartialEq>(
    top: usize,
    first: usize,
    before: &[T],
    now: &[T],
    rows: usize,
) -> usize {
    let found = top
        .checked_sub(first)
        .and_then(|i| before.get(i))
        .and_then(|id| now.iter().position(|n| n == id))
        .map(|i| i + first);
    found.unwrap_or(top).min(rows.saturating_sub(1))
}
