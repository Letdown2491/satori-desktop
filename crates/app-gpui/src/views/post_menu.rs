//! The post menu (docs/design.md, Posts: Header; D146): one menu, in
//! Android's order, opened by the ⋮ button in a post's header or by a
//! right-click anywhere on the post. This module is the trigger side,
//! shared by every layout that shows a post; the shell draws the menu
//! and carries out the pick (`Nav::OpenPostMenu`).

use gpui::{
    Entity, EventEmitter, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, rgb,
};
use nostr::prelude::*;

use super::nav::Nav;
use crate::a11y::A11y;
use crate::{icons, theme};

/// The hover group a post's row carries, so its ⋮ shows on hover.
pub fn group(id_prefix: &str) -> SharedString {
    format!("post-{id_prefix}").into()
}

/// The ⋮ button for a post's header. It stays hidden until the post's row
/// (carrying [`group`]) is hovered, or while it is itself hovered.
pub fn button<V: EventEmitter<Nav> + 'static>(
    id_prefix: &str,
    ev: &Event,
    handle: Entity<V>,
) -> impl IntoElement {
    let ev = ev.clone();
    let group_name = group(id_prefix);
    div()
        .id(SharedString::from(format!("{id_prefix}-menu")))
        .a11y_button("Post menu")
        .cursor_pointer()
        .flex_none()
        .px(px(2.0))
        .rounded(px(theme::R_INPUT))
        .opacity(0.0)
        .group_hover(group_name, |s| s.opacity(1.0))
        .hover(|s| s.opacity(1.0).bg(rgb(theme::panel())))
        .on_click(move |click, _, cx| {
            cx.stop_propagation();
            let at = click.position();
            let ev = Box::new(ev.clone());
            handle.update(cx, |_, cx| cx.emit(Nav::OpenPostMenu(ev, at)));
        })
        .child(icons::dots_icon(theme::muted()))
}

/// Right-click anywhere on a post opens the same menu at the pointer.
pub fn on_right_click<E, V>(el: E, ev: &Event, handle: Entity<V>) -> E
where
    E: InteractiveElement + FluentBuilder,
    V: EventEmitter<Nav> + 'static,
{
    let ev = ev.clone();
    el.on_mouse_down(MouseButton::Right, move |down, _, cx| {
        cx.stop_propagation();
        let at = down.position;
        let ev = Box::new(ev.clone());
        handle.update(cx, |_, cx| cx.emit(Nav::OpenPostMenu(ev, at)));
    })
}

/// One menu pick.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    CopyText,
    CopyId,
    CopyLink,
    CopyJson,
    MuteThread,
    UnmuteThread,
    MuteAuthor,
    Pin,
    Unpin,
    Delete,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::CopyText => "Copy text",
            Action::CopyId => "Copy post ID",
            Action::CopyLink => "Copy link",
            Action::CopyJson => "Copy JSON",
            Action::MuteThread => "Mute thread",
            Action::UnmuteThread => "Unmute thread",
            Action::MuteAuthor => "Mute author",
            Action::Pin => "Pin to profile",
            Action::Unpin => "Unpin from profile",
            Action::Delete => "Delete",
        }
    }

    /// Delete is destructive: vermilion, and it asks first.
    pub fn destructive(self) -> bool {
        self == Action::Delete
    }
}

/// The menu's items for a post, in Android's order (D146): the copies,
/// then muting (another person's post) or pinning and deleting (yours).
pub fn items(own: bool, thread_muted: bool, pinned: bool) -> Vec<Action> {
    let mut v = vec![
        Action::CopyText,
        Action::CopyId,
        Action::CopyLink,
        Action::CopyJson,
        if thread_muted {
            Action::UnmuteThread
        } else {
            Action::MuteThread
        },
    ];
    if own {
        v.push(if pinned { Action::Unpin } else { Action::Pin });
        v.push(Action::Delete);
    } else {
        v.push(Action::MuteAuthor);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn someone_elses_post() {
        assert_eq!(
            items(false, false, false),
            vec![
                Action::CopyText,
                Action::CopyId,
                Action::CopyLink,
                Action::CopyJson,
                Action::MuteThread,
                Action::MuteAuthor,
            ]
        );
    }

    #[test]
    fn your_own_post() {
        let v = items(true, true, true);
        assert!(v.contains(&Action::UnmuteThread));
        assert!(v.contains(&Action::Unpin));
        assert_eq!(v.last(), Some(&Action::Delete));
        assert!(!v.contains(&Action::MuteAuthor));
    }
}
