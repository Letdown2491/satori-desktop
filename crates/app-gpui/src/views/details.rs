//! A post's engagement details (D147): the chevron at the end of the
//! action row opens who reacted, zapped and reposted, beneath the row, as
//! Android's expanded post does.
//!
//! The row is rebuilt every frame and has no context of its own, so each
//! open post's details are a small view of their own, created on open and
//! dropped on close. It loads the details once, and draws its avatars
//! through the media cache like any pane.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use crate::a11y::A11y;
use gpui::{App, Context, Entity, FontWeight, SharedString, Window, div, img, prelude::*, px, rgb};
use nostr::prelude::*;
use satori_core::manager::{Core, EngagementDetails, Profile};

use super::content;
use crate::{media, theme};

/// A row's way to a profile: the pane that shows the row navigates.
pub type OpenProfile = Rc<dyn Fn(PublicKey, &mut App)>;

/// The most people listed per kind; the rest are counted.
const SHOWN: usize = 30;
/// The most posts open at once. Opening one more closes the oldest, so a
/// long scroll of opened posts can't keep every list and avatar alive.
const OPEN_CAP: usize = 8;

thread_local! {
    /// The open posts' views, oldest first.
    static OPEN: RefCell<Vec<(EventId, Entity<DetailsView>)>> = const { RefCell::new(Vec::new()) };
}

/// The open view for `id`, if its details are open.
pub fn view(id: &EventId) -> Option<Entity<DetailsView>> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, v)| v.clone())
    })
}

/// Open or close `post`'s details. `open_profile` is the row's way to a
/// profile, so a click on a name navigates from the pane that shows it.
pub fn toggle(post: &Event, core: Arc<Core>, open_profile: OpenProfile, cx: &mut App) {
    let closed: Vec<Entity<DetailsView>> = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        if let Some(i) = o.iter().position(|(k, _)| *k == post.id) {
            return vec![o.remove(i).1];
        }
        let mut dropped = Vec::new();
        while o.len() >= OPEN_CAP {
            dropped.push(o.remove(0).1);
        }
        let view = cx.new(|cx| DetailsView::new(post, core, open_profile, cx));
        o.push((post.id, view));
        dropped
    });
    for view in closed {
        media::release(view.entity_id(), cx);
    }
}

pub struct DetailsView {
    core: Arc<Core>,
    details: Option<EngagementDetails>,
    profiles: HashMap<PublicKey, Profile>,
    open_profile: OpenProfile,
    key: String,
}

impl DetailsView {
    fn new(
        post: &Event,
        core: Arc<Core>,
        open_profile: OpenProfile,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut rx = core.engagement_details(post);
        cx.spawn(async move |this, cx| {
            if let Some(details) = rx.recv().await {
                let _ = this.update(cx, |view, cx| {
                    view.profiles = details
                        .profiles
                        .iter()
                        .map(|p| (p.pubkey, p.clone()))
                        .collect();
                    view.details = Some(details);
                    cx.notify();
                });
            }
        })
        .detach();
        Self {
            core,
            details: None,
            profiles: HashMap::new(),
            open_profile,
            key: post.id.to_hex(),
        }
    }

    /// One person's row: avatar and name (a click opens the profile),
    /// then what they did, on the right.
    fn person(
        &self,
        id: String,
        who: Option<PublicKey>,
        what: impl IntoElement,
        media: &media::Snapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let profile = who.and_then(|pk| self.profiles.get(&pk));
        let name = match who {
            Some(pk) => content::display_name(profile, &pk),
            None => "Anonymous".to_string(),
        };
        let picture = profile.map(|p| p.picture.clone()).unwrap_or_default();
        if !picture.is_empty() {
            media::fetch(&self.core, picture.clone(), cx.entity_id(), cx);
        }
        let open_profile = self.open_profile.clone();
        div()
            .id(SharedString::from(id))
            .flex()
            .items_center()
            .gap_2()
            .py(px(4.0))
            .when_some(who, |row, pk| {
                row.cursor_pointer()
                    .a11y_button(format!("Open {name}'s profile"))
                    .on_click(move |_, _, cx| open_profile(pk, cx))
            })
            .child(media::avatar(media, &picture, &name, 20.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::ink()))
                    .child(name),
            )
            .child(what)
    }

    /// A section's heading and its people, with a count of the rest.
    fn section(title: String, rows: Vec<gpui::AnyElement>, more: usize) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .pt(px(6.0))
                    .pb(px(2.0))
                    .text_size(px(theme::T_SMALL))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme::muted()))
                    .child(title),
            )
            .children(rows)
            .when(more > 0, |d| {
                d.child(
                    div()
                        .py(px(4.0))
                        .text_size(px(theme::T_SMALL))
                        .text_color(rgb(theme::muted()))
                        .child(format!("and {more} more")),
                )
            })
    }
}

/// A count with its noun, singular or plural.
fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Render for DetailsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = div()
            .w_full()
            .mt_2()
            .pt_1()
            .border_t_1()
            .border_color(rgb(theme::hairline()))
            .flex()
            .flex_col();
        let quiet = |text: &str| {
            div()
                .py(px(6.0))
                .text_size(px(theme::T_SMALL))
                .text_color(rgb(theme::muted()))
                .child(text.to_string())
        };
        let Some(details) = self.details.clone() else {
            return panel.child(quiet("Loading…"));
        };
        if details.is_empty() {
            return panel.child(quiet("No reactions, zaps or reposts yet."));
        }
        let media = media::Snapshot::new(cx);
        let key = self.key.clone();
        let mut panel = panel;
        if !details.reactions.is_empty() {
            let mut rows = Vec::new();
            for (i, r) in details.reactions.iter().take(SHOWN).enumerate() {
                // A custom emoji's picture once it lands, its shortcode
                // until then; a plain like shows as a heart, as on Android.
                let text = if r.content == "+" {
                    "❤️".to_string()
                } else {
                    r.content.clone()
                };
                let picture = r.emoji_url.as_ref().and_then(|url| match media.thumb(url) {
                    Some(png) => Some(img(png).size(px(18.0)).into_any_element()),
                    None => {
                        media::fetch(&self.core, url.clone(), cx.entity_id(), cx);
                        None
                    }
                });
                let what = picture.unwrap_or_else(|| {
                    let mut glyph = div().text_size(px(theme::t_body())).child(text.clone());
                    if crate::emoji::is_emoji_run(&text) {
                        glyph = glyph.font_family(theme::EMOJI);
                    }
                    glyph.into_any_element()
                });
                rows.push(
                    self.person(
                        format!("details-r-{key}-{i}"),
                        Some(r.who),
                        what,
                        &media,
                        cx,
                    )
                    .into_any_element(),
                );
            }
            let n = details.reactions.len();
            panel = panel.child(Self::section(
                counted(n, "reaction", "reactions"),
                rows,
                n.saturating_sub(SHOWN),
            ));
        }
        if !details.zaps.is_empty() {
            let total: u64 = details.zaps.iter().map(|z| z.sats).sum();
            let mut rows = Vec::new();
            for (i, z) in details.zaps.iter().take(SHOWN).enumerate() {
                let what = div()
                    .text_size(px(theme::T_SMALL))
                    .text_color(rgb(theme::ink()))
                    .child(counted(z.sats as usize, "sat", "sats"));
                rows.push(
                    self.person(format!("details-z-{key}-{i}"), z.who, what, &media, cx)
                        .into_any_element(),
                );
            }
            let n = details.zaps.len();
            panel = panel.child(Self::section(
                format!(
                    "{} · {}",
                    counted(n, "zap", "zaps"),
                    counted(total as usize, "sat", "sats")
                ),
                rows,
                n.saturating_sub(SHOWN),
            ));
        }
        if !details.reposts.is_empty() {
            let mut rows = Vec::new();
            for (i, pk) in details.reposts.iter().take(SHOWN).enumerate() {
                rows.push(
                    self.person(format!("details-p-{key}-{i}"), Some(*pk), div(), &media, cx)
                        .into_any_element(),
                );
            }
            let n = details.reposts.len();
            panel = panel.child(Self::section(
                counted(n, "repost", "reposts"),
                rows,
                n.saturating_sub(SHOWN),
            ));
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::counted;

    #[test]
    fn counts_read_as_words() {
        assert_eq!(counted(1, "zap", "zaps"), "1 zap");
        assert_eq!(counted(3, "zap", "zaps"), "3 zaps");
        assert_eq!(counted(0, "repost", "reposts"), "0 reposts");
    }
}
