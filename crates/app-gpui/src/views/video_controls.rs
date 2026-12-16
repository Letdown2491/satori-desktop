//! The video controls (#99, docs/design.md, Media): over the bottom of the
//! video on a dark fade, never below it, so starting or stopping a video
//! never changes the post's size.
//!
//! Play/Pause · time · progress · sound · save · full screen · close
//!
//! They show while the video is paused or has ended, and while it plays
//! they show when the pointer moves over it and fade two seconds after it
//! stops (docs/design.md, Media). A click on the bar seeks;
//! a drag moves the mark and seeks once, on release. A video of unknown
//! length says it can't be seeked instead of showing a bar that does
//! nothing. In a narrow box the time goes first, then save.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use gpui::{
    AnyElement, App, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, prelude::FluentBuilder, px, rgb,
};
use gpui_video_player::Video;
use parking_lot::Mutex;

use crate::a11y::A11y;
use crate::icons::{VideoGlyph, video_icon};
use crate::theme;

/// How long the controls stay up after the pointer last moved.
const AWAKE_FOR: Duration = Duration::from_secs(2);

/// When the pointer last moved over each playing video.
fn stirred() -> &'static Mutex<HashMap<String, std::time::Instant>> {
    static STIRRED: OnceLock<Mutex<HashMap<String, std::time::Instant>>> = OnceLock::new();
    STIRRED.get_or_init(Default::default)
}

/// The pointer moved over the video at `url`: its controls come up. True
/// when they were down, so the caller redraws.
pub fn stir(url: &str) -> bool {
    let mut book = stirred().lock();
    let was = book.get(url).is_some_and(|t| t.elapsed() < AWAKE_FOR);
    book.retain(|_, t| t.elapsed() < AWAKE_FOR);
    book.insert(url.to_string(), std::time::Instant::now());
    !was
}

fn awake(url: &str) -> bool {
    stirred()
        .lock()
        .get(url)
        .is_some_and(|t| t.elapsed() < AWAKE_FOR)
}

/// The hover group a player carries, so its controls show on hover.
pub fn group(url: &str) -> SharedString {
    SharedString::from(format!("vc-{}", short(url)))
}

/// A control's action, supplied by the host.
pub type Action = Rc<dyn Fn(&mut Window, &mut App)>;

/// What a control does beyond the player itself, supplied by the host.
#[derive(Clone)]
pub struct Hooks {
    /// Save video (#128).
    pub save: Action,
    /// Close the player.
    pub close: Action,
    /// Full screen, or back to the post: whether the player is full
    /// screen now, and what the button does. None hides the button (a
    /// full-screen video with no post to go back to).
    pub screen: Option<(bool, Action)>,
}

/// Light text on the dark fade, in both themes.
const ON_DARK: u32 = 0xf4efe6;
const ON_DARK_MUTED: u32 = 0xb8b2a6;

/// The bar's laid-out left edge and width, by video: a click's fraction.
fn bars() -> &'static Mutex<HashMap<String, (f32, f32)>> {
    static BARS: OnceLock<Mutex<HashMap<String, (f32, f32)>>> = OnceLock::new();
    BARS.get_or_init(Default::default)
}

/// A drag in progress: which video, and where the mark is (0 to 1).
fn drag() -> &'static Mutex<Option<(String, f32)>> {
    static DRAG: OnceLock<Mutex<Option<(String, f32)>>> = OnceLock::new();
    DRAG.get_or_init(Default::default)
}

fn short(url: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut h);
    h.finish()
}

/// `m:ss`, or `h:mm:ss` past an hour.
pub fn clock(t: Duration) -> String {
    let s = t.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Where along the bar `x` falls, 0 to 1.
fn fraction(url: &str, x: f32) -> Option<f32> {
    let (left, width) = bars().lock().get(url).copied()?;
    (width > 0.0).then(|| ((x - left) / width).clamp(0.0, 1.0))
}

fn seek_to(video: &Video, f: f32) {
    let length = video.duration();
    if !length.is_zero() {
        let _ = video.seek(length.mul_f32(f), false);
        if video.eos() {
            video.set_paused(false);
        }
    }
}

fn button(
    id: String,
    name: &'static str,
    glyph: VideoGlyph,
    on: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .a11y_button(name)
        .cursor_pointer()
        .flex_none()
        .p(px(4.0))
        .rounded(px(theme::R_INPUT))
        .hover(|s| s.bg(gpui::Hsla::from(rgb(ON_DARK)).opacity(0.15)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on(window, cx);
        })
        .child(video_icon(glyph, ON_DARK, 18.0))
        .into_any_element()
}

/// The controls for `video` playing at `url`, in a box `box_w` wide.
pub fn controls(url: &str, video: &Video, box_w: f32, hooks: Hooks) -> AnyElement {
    let id = short(url);
    let paused = video.paused();
    let ended = video.eos();
    let muted = video.muted();
    let length = video.duration();
    let seekable = !length.is_zero();
    let position = video
        .position()
        .min(if seekable { length } else { Duration::MAX });
    // Narrow boxes drop the time first, then save (#99).
    let show_time = box_w >= 300.0;
    let show_save = box_w >= 240.0;
    let always = paused || ended;

    let play = {
        let v = video.clone();
        let (glyph, name) = if ended {
            (VideoGlyph::Replay, "Play again")
        } else if paused {
            (VideoGlyph::Play, "Play")
        } else {
            (VideoGlyph::Pause, "Pause")
        };
        button(format!("vc-play-{id}"), name, glyph, move |window, _| {
            if v.eos() {
                let _ = v.seek(Duration::ZERO, false);
                v.set_paused(false);
            } else {
                v.set_paused(!v.paused());
            }
            window.refresh();
        })
    };
    let sound = {
        let v = video.clone();
        let (glyph, name) = if muted {
            (VideoGlyph::SoundOff, "Turn sound on")
        } else {
            (VideoGlyph::SoundOn, "Mute")
        };
        button(format!("vc-sound-{id}"), name, glyph, move |window, _| {
            v.set_muted(!v.muted());
            window.refresh();
        })
    };
    let time = if seekable {
        format!("{} / {}", clock(position), clock(length))
    } else {
        clock(position)
    };

    // The progress bar: a canvas that reads the position as it paints, so
    // the bar moves with the video without redrawing anything else, and
    // records where it is for clicks.
    let bar: AnyElement = if seekable {
        let (u_down, u_move, u_up, u_out, u_paint, u_mark) = (
            url.to_string(),
            url.to_string(),
            url.to_string(),
            url.to_string(),
            url.to_string(),
            url.to_string(),
        );
        let (v_up, v_out, v_paint) = (video.clone(), video.clone(), video.clone());
        let pct = (position.as_secs_f32() / length.as_secs_f32() * 100.0).round() as u32;
        div()
            .id(SharedString::from(format!("vc-bar-{id}")))
            .a11y_slider("Position in the video", &format!("{pct} percent"))
            .flex_1()
            .min_w(px(40.0))
            .h(px(20.0))
            .cursor_pointer()
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                cx.stop_propagation();
                if let Some(f) = fraction(&u_down, f32::from(ev.position.x)) {
                    *drag().lock() = Some((u_down.clone(), f));
                    window.refresh();
                }
            })
            .on_mouse_move(move |ev, window, _| {
                let mut d = drag().lock();
                if let Some((u, f)) = d.as_mut()
                    && *u == u_move
                    && ev.pressed_button == Some(MouseButton::Left)
                    && let Some(nf) = fraction(&u_move, f32::from(ev.position.x))
                {
                    *f = nf;
                    drop(d);
                    window.refresh();
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                finish_drag(&u_up, &v_up, window);
            })
            .on_mouse_up_out(MouseButton::Left, move |_, window, _| {
                finish_drag(&u_out, &v_out, window);
            })
            .child(
                canvas(
                    move |bounds, _, _| {
                        bars().lock().insert(
                            u_paint.clone(),
                            (f32::from(bounds.origin.x), f32::from(bounds.size.width)),
                        );
                    },
                    move |bounds, _, window, _| {
                        let length = v_paint.duration().as_secs_f32().max(0.001);
                        let f = match drag().lock().as_ref() {
                            Some((u, f)) if *u == u_mark => *f,
                            _ => (v_paint.position().as_secs_f32() / length).clamp(0.0, 1.0),
                        };
                        let mid = bounds.origin.y + bounds.size.height / 2.0;
                        let track = gpui::Bounds::new(
                            gpui::point(bounds.origin.x, mid - px(1.5)),
                            gpui::size(bounds.size.width, px(3.0)),
                        );
                        window.paint_quad(gpui::fill(
                            track,
                            gpui::Hsla::from(rgb(ON_DARK)).opacity(0.3),
                        ));
                        let done = gpui::Bounds::new(
                            track.origin,
                            gpui::size(bounds.size.width * f, px(3.0)),
                        );
                        window.paint_quad(gpui::fill(done, rgb(ON_DARK)));
                        let knob = gpui::Bounds::new(
                            gpui::point(
                                bounds.origin.x + bounds.size.width * f - px(5.0),
                                mid - px(5.0),
                            ),
                            gpui::size(px(10.0), px(10.0)),
                        );
                        window.paint_quad(gpui::fill(knob, rgb(ON_DARK)).corner_radii(px(5.0)));
                    },
                )
                .size_full(),
            )
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_w(px(40.0))
            .text_size(px(theme::T_SMALL))
            .text_color(rgb(ON_DARK_MUTED))
            .child("Can't skip in this video")
            .into_any_element()
    };

    let (save, close) = (hooks.save.clone(), hooks.close.clone());
    div()
        .id(SharedString::from(format!("vc-{id}")))
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .pt(px(28.0))
        .pb(px(4.0))
        .px_2()
        .flex()
        .items_center()
        .gap_1()
        .bg(gpui::linear_gradient(
            180.0,
            gpui::linear_color_stop(gpui::Hsla::from(rgb(0x000000)).opacity(0.0), 0.0),
            gpui::linear_color_stop(gpui::Hsla::from(rgb(0x000000)).opacity(0.75), 0.6),
        ))
        .text_color(rgb(ON_DARK))
        // While playing: up only while the pointer is over the video and
        // has moved in the last two seconds.
        .when(!always, |d| {
            let d = d.opacity(0.0);
            if awake(url) || drag().lock().as_ref().is_some_and(|(u, _)| u == url) {
                d.group_hover(group(url), |s| s.opacity(1.0))
            } else {
                d
            }
        })
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(play)
        .when(show_time, |d| {
            d.child(
                div()
                    .flex_none()
                    .px_1()
                    .text_size(px(theme::T_SMALL))
                    .child(time),
            )
        })
        .child(bar)
        .child(sound)
        .when(show_save, |d| {
            d.child(button(
                format!("vc-save-{id}"),
                "Save video",
                VideoGlyph::Save,
                move |window, cx| save(window, cx),
            ))
        })
        .when_some(hooks.screen, |d, (full, go)| {
            let (name, glyph) = if full {
                ("Exit full screen", VideoGlyph::Shrink)
            } else {
                ("Full screen", VideoGlyph::Expand)
            };
            d.child(button(
                format!("vc-screen-{id}"),
                name,
                glyph,
                move |window, cx| go(window, cx),
            ))
        })
        .child(button(
            format!("vc-close-{id}"),
            "Close video",
            VideoGlyph::Close,
            move |window, cx| close(window, cx),
        ))
        .into_any_element()
}

fn finish_drag(url: &str, video: &Video, window: &mut Window) {
    let done = {
        let mut d = drag().lock();
        match d.as_ref() {
            Some((u, f)) if u == url => {
                let f = *f;
                *d = None;
                Some(f)
            }
            _ => None,
        }
    };
    if let Some(f) = done {
        seek_to(video, f);
        window.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::clock;
    use std::time::Duration;

    #[test]
    fn times_read_like_a_player() {
        assert_eq!(clock(Duration::from_secs(5)), "0:05");
        assert_eq!(clock(Duration::from_secs(63)), "1:03");
        assert_eq!(clock(Duration::from_secs(3725)), "1:02:05");
    }
}
