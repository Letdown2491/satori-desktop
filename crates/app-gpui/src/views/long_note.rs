//! Long notes in lists (#97, D142): a note whose text runs past about
//! [`LONG_LINES`] lines shows its first [`SHOWN_LINES`], faded, with a
//! Show more button that expands it in place.
//!
//! The text is cut before `word_flow` builds an element per word, so a
//! huge note costs no more to scroll past than a short one. The cut keeps
//! a little more than is shown ([`KEEP_LINES`]) and the body clamps the
//! rest by height, so narrow columns, which wrap more, still show about
//! twelve full lines. Lines are estimated at the reading column's width;
//! the estimate only has to be close, because the threshold leaves room.
//!
//! Expanded notes are remembered per view (a page or a column) and note,
//! until the app closes.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};

use gpui::{EntityId, ListOffset, ListState, px};
use nostr::prelude::EventId;
use unicode_segmentation::UnicodeSegmentation;

/// Notes estimated longer than this are shortened, so Show more always
/// reveals at least several lines.
pub const LONG_LINES: f32 = 18.0;
/// What a shortened note shows.
pub const SHOWN_LINES: f32 = 12.0;
/// What the cut keeps: a little over [`SHOWN_LINES`], so the height clamp,
/// not the cut, ends the text in a narrow column.
const KEEP_LINES: f32 = 15.0;
/// Characters per line at the reading column's text width.
const PER_LINE: f32 = 72.0;
/// A blank line is a paragraph gap: less than a line of text.
const GAP: f32 = 0.75;

/// Where to cut `text`, or None when it isn't long. `folded` says which
/// trimmed lines render outside the text (a media link shown in the
/// gallery, a quoted note shown as a card), so they cost nothing.
pub fn cut(text: &str, folded: impl Fn(&str) -> bool) -> Option<usize> {
    let cost = |line: &str| {
        let t = line.trim();
        if t.is_empty() {
            GAP
        } else if folded(t) {
            0.0
        } else {
            (cells(t) as f32 / PER_LINE).ceil().max(1.0)
        }
    };
    let total: f32 = text.split('\n').map(cost).sum();
    if total <= LONG_LINES {
        return None;
    }
    let mut used = 0.0;
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        let c = cost(line);
        if used + c <= KEEP_LINES {
            used += c;
            pos += line.len();
            continue;
        }
        let room = ((KEEP_LINES - used) * PER_LINE) as usize;
        let at = pos + cut_line(line.trim_end_matches('\n'), room);
        return Some(text[..at].trim_end().len());
    }
    None
}

/// Where to cut one line so it fills about `room` cells: at a space when
/// one is near, else between whole characters (text without spaces, one
/// huge word). Never inside a link, a mention or a custom emoji.
fn cut_line(line: &str, room: usize) -> usize {
    let mut used = 0;
    let mut at = line.len();
    for (i, g) in line.grapheme_indices(true) {
        used += cells(g);
        if used > room {
            at = i;
            break;
        }
    }
    if at >= line.len() {
        return line.len();
    }
    let token_start = line[..at]
        .rfind(char::is_whitespace)
        .map(|i| i + line[i..].chars().next().map_or(1, char::len_utf8))
        .unwrap_or(0);
    // A space in the last third of the room: cut there, between words.
    if token_start > 0 && token_start * 3 >= at * 2 {
        return token_start;
    }
    let token = &line[token_start..];
    let token = token
        .split(char::is_whitespace)
        .next()
        .unwrap_or(token)
        .trim_start_matches(|c: char| !c.is_alphanumeric() && c != ':');
    if protected(token) { token_start } else { at }
}

/// A token that must stay whole: cut in two it would show as broken text.
fn protected(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    [
        "http://",
        "https://",
        "blossom:",
        "nostr:",
        "npub1",
        "nprofile1",
        "note1",
        "nevent1",
        "naddr1",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
        || (token.starts_with(':') && token[1..].contains(':'))
}

/// How many character cells `s` takes: two for wide characters (CJK,
/// fullwidth forms, most emoji), one otherwise.
fn cells(s: &str) -> usize {
    s.graphemes(true)
        .map(|g| {
            let wide = g.chars().any(|c| {
                matches!(c as u32,
                    0x1100..=0x115F
                    | 0x2E80..=0xA4CF
                    | 0xAC00..=0xD7A3
                    | 0xF900..=0xFAFF
                    | 0xFE30..=0xFE4F
                    | 0xFF00..=0xFF60
                    | 0xFFE0..=0xFFE6
                    | 0x1F300..=0x1FAFF
                    | 0x20000..=0x3FFFD)
            });
            if wide { 2 } else { 1 }
        })
        .sum()
}

// --- which notes are expanded ---------------------------------------------

/// Enough for any session's reading; the oldest are forgotten first.
const CAP: usize = 4096;

#[derive(Default)]
struct State {
    open: HashSet<(EntityId, EventId)>,
    order: VecDeque<(EntityId, EventId)>,
    /// Notes collapsed since their view last drew, so it can bring the
    /// reader back to the note's start.
    closed: Vec<(EntityId, EventId)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn is_open(view: EntityId, note: EventId) -> bool {
    STATE.with(|s| s.borrow().open.contains(&(view, note)))
}

/// Expand or collapse a note in one view.
pub fn toggle(view: EntityId, note: EventId) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let key = (view, note);
        if s.open.remove(&key) {
            s.order.retain(|k| *k != key);
            s.closed.push(key);
        } else {
            if s.order.len() >= CAP
                && let Some(old) = s.order.pop_front()
            {
                s.open.remove(&old);
            }
            s.open.insert(key);
            s.order.push_back(key);
        }
    });
}

/// After a collapse, the note can end above the screen with the reader
/// left somewhere below it. When the note's row is the top row and its
/// start is off-screen, go back to that start. `row_of` finds a note's
/// row in the view's list.
pub fn back_to_start(view: EntityId, list: &ListState, row_of: impl Fn(EventId) -> Option<usize>) {
    let closed: Vec<EventId> = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let (mine, rest) = s.closed.drain(..).partition(|(v, _)| *v == view);
        s.closed = rest;
        mine.into_iter().map(|(_, id)| id).collect::<Vec<_>>()
    });
    let top = list.logical_scroll_top();
    if top.offset_in_item > px(0.) && closed.into_iter().any(|id| row_of(id) == Some(top.item_ix)) {
        list.scroll_to(ListOffset {
            item_ix: top.item_ix,
            offset_in_item: px(0.),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(n: usize, width: usize) -> String {
        vec!["x".repeat(width); n].join("\n")
    }

    fn none(_: &str) -> bool {
        false
    }

    #[test]
    fn short_and_borderline_notes_stay_whole() {
        assert_eq!(cut("hello", none), None);
        assert_eq!(cut(&lines(18, 10), none), None, "at the limit");
        // 9 lines that each wrap to two at the column's width.
        assert_eq!(cut(&lines(9, 100), none), None);
    }

    #[test]
    fn long_notes_are_cut_after_about_fifteen_lines() {
        let text = lines(30, 10);
        let at = cut(&text, none).expect("long");
        assert_eq!(text[..at].lines().count(), 15);
        // One paragraph of 2,000 characters.
        let words = "word ".repeat(400);
        let at = cut(&words, none).expect("long");
        assert!((1000..=1080).contains(&at), "{at}");
        assert!(words[..at].ends_with("word"), "cut between words");
    }

    #[test]
    fn blank_lines_count_as_gaps() {
        // 18 one-word lines, each followed by a blank line: 18 + 17 × 0.75.
        let text = ["a"; 18].join("\n\n");
        assert!(cut(&text, none).is_some());
        let text = ["a"; 10].join("\n\n");
        assert_eq!(cut(&text, none), None);
    }

    #[test]
    fn folded_lines_cost_nothing() {
        let mut text = lines(10, 10);
        for i in 0..20 {
            text.push_str(&format!("\nhttps://img.example/{i}.jpg"));
        }
        assert_eq!(cut(&text, |l| l.ends_with(".jpg")), None);
        assert!(cut(&text, none).is_some());
    }

    #[test]
    fn text_without_spaces_is_cut_between_characters() {
        let text = "日本語".repeat(400);
        let at = cut(&text, none).expect("long");
        assert!(text.is_char_boundary(at));
        // Wide characters take two cells: about half as many fit.
        let chars = text[..at].chars().count();
        assert!((500..=560).contains(&chars), "{chars}");
    }

    #[test]
    fn combined_emoji_are_never_split() {
        let family = "👨‍👩‍👧‍👦";
        let text = family.repeat(1000);
        let at = cut(&text, none).expect("long");
        assert_eq!(text[..at].len() % family.len(), 0);
    }

    #[test]
    fn links_mentions_and_custom_emoji_stay_whole() {
        for token in [
            "https://example.com/a/very/long/path",
            "nostr:npub1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
            ":custom_emoji:",
        ] {
            // Text without spaces, so the cut can't fall back to a space,
            // with the token straddling the cut point.
            for pad in 1050..1090 {
                let text = format!("{}{token}{}", "a".repeat(pad), "a".repeat(2000));
                // Make the token a word of its own.
                let text = text.replacen(token, &format!(" {token} "), 1);
                let at = cut(&text, none).expect("long");
                let kept = &text[..at];
                assert!(
                    !kept.contains(&token[..3]) || kept.contains(token),
                    "{token} cut at {pad}"
                );
            }
        }
    }

    #[test]
    fn expanded_notes_are_remembered_per_view() {
        let a = EntityId::from(1u64);
        let b = EntityId::from(2u64);
        let note = EventId::from_byte_array([7; 32]);
        assert!(!is_open(a, note));
        toggle(a, note);
        assert!(is_open(a, note));
        assert!(!is_open(b, note), "another column keeps its own state");
        toggle(a, note);
        assert!(!is_open(a, note));
    }
}
