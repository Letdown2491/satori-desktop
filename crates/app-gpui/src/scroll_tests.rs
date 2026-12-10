//! Scrolling tests (#103): a real GPUI list in a headless window, with
//! rows that stand in for posts. Each row has an id and a height, and the
//! tests check that the reader keeps the same post at the same offset,
//! not just the same row number.
//!
//! The trial's findings: a `TestAppContext` window lays out and paints a
//! `list()` with no display, GPU or fonts, in the dev container and in
//! CI. Rows here are plain fixed-height boxes, so text measurement never
//! enters it. What fonts and drivers do to real posts stays a hand test.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AppContext, Context, IntoElement, ListAlignment, ListOffset, ListState, Pixels, Render, Styled,
    TestAppContext, VisualTestContext, Window, div, list, point, px, size,
};

/// A post stand-in: an id that never changes, and its height.
#[derive(Clone, Copy, Debug)]
pub struct Row {
    pub id: u64,
    pub height: f32,
}

type Rows = Rc<RefCell<Vec<Row>>>;

struct ListView {
    state: ListState,
    rows: Rows,
}

impl Render for ListView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        list(self.state.clone(), move |ix, _, _| {
            let h = rows.borrow().get(ix).map_or(0., |r| r.height);
            div().h(px(h)).w_full().into_any_element()
        })
        .w_full()
        .h_full()
    }
}

/// A list in a window, and the rows behind it.
pub struct Harness<'a> {
    cx: &'a mut VisualTestContext,
    pub state: ListState,
    rows: Rows,
    height: Pixels,
}

impl<'a> Harness<'a> {
    pub fn new(cx: &'a mut TestAppContext, rows: Vec<Row>, height: f32) -> Self {
        let cx = cx.add_empty_window();
        let state = ListState::new(rows.len(), ListAlignment::Top, px(200.));
        let mut h = Self {
            cx,
            state,
            rows: Rc::new(RefCell::new(rows)),
            height: px(height),
        };
        h.draw();
        h
    }

    pub fn draw(&mut self) {
        let (state, rows) = (self.state.clone(), self.rows.clone());
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(300.), self.height),
            move |_, cx| cx.new(|_| ListView { state, rows }).into_any_element(),
        );
    }

    pub fn scroll_by(&mut self, dy: f32) {
        self.state.scroll_by(px(dy));
        self.draw();
    }

    /// The post at the top of the window, and how far into it the window
    /// starts.
    pub fn top(&self) -> (u64, f32) {
        let ListOffset {
            item_ix,
            offset_in_item,
        } = self.state.logical_scroll_top();
        (self.rows.borrow()[item_ix].id, f32::from(offset_in_item))
    }

    /// Insert rows at `at`, telling the list the way the feed does
    /// (`splice`, never `reset`).
    pub fn insert(&mut self, at: usize, new: Vec<Row>) {
        let n = new.len();
        self.rows.borrow_mut().splice(at..at, new);
        self.state.splice(at..at, n);
        self.draw();
    }

    /// Change one row's height, telling the list to measure it again.
    pub fn resize(&mut self, ix: usize, height: f32) {
        self.rows.borrow_mut()[ix].height = height;
        self.state.splice(ix..ix + 1, 1);
        self.draw();
    }

    /// Put a new version of a post in row `ix` the way the feed does for
    /// an edit (#104): same row, new id and height, `remeasure_items`.
    pub fn replace(&mut self, ix: usize, id: u64, height: f32) {
        self.rows.borrow_mut()[ix] = Row { id, height };
        self.state.remeasure_items(ix..ix + 1);
        self.draw();
    }

    pub fn scroll_to(&mut self, item_ix: usize, offset: f32) {
        self.state.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(offset),
        });
        self.draw();
    }

    /// Replace every row the way the thread and article views do when
    /// their rows change: `reset`, then back to the same row, found by id
    /// from `first` on (`views::same_row`).
    pub fn relist(&mut self, new: Vec<Row>, first: usize) {
        let top = self.state.logical_scroll_top();
        let before = self.ids();
        let now: Vec<u64> = new.iter().map(|r| r.id).collect();
        let ix = crate::views::same_row(top.item_ix, first, &before, &now, now.len());
        *self.rows.borrow_mut() = new;
        self.state.reset(now.len());
        self.state.scroll_to(ListOffset {
            item_ix: ix,
            offset_in_item: top.offset_in_item,
        });
        self.draw();
    }

    pub fn ids(&self) -> Vec<u64> {
        self.rows.borrow().iter().map(|r| r.id).collect()
    }
}

pub fn rows(ids: std::ops::Range<u64>, height: f32) -> Vec<Row> {
    ids.map(|id| Row { id, height }).collect()
}

#[gpui::test]
fn the_trial_draws_scrolls_and_reads_the_position(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, rows(0..50, 20.), 100.);
    assert_eq!(h.top(), (0, 0.));
    h.scroll_by(205.);
    assert_eq!(h.top(), (10, 5.));
}

#[gpui::test]
fn rows_added_above_the_window_keep_the_reader_on_the_same_post(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, rows(0..50, 20.), 100.);
    h.scroll_by(205.);
    h.insert(0, rows(100..103, 20.));
    assert_eq!(h.top(), (10, 5.));
    h.insert(5, rows(200..202, 35.));
    assert_eq!(h.top(), (10, 5.));
}

#[gpui::test]
fn rows_added_inside_or_below_the_window_leave_the_top_alone(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, rows(0..50, 20.), 100.);
    h.scroll_by(205.);
    h.insert(12, rows(100..102, 20.));
    assert_eq!(h.top(), (10, 5.));
    h.insert(40, rows(200..210, 20.));
    assert_eq!(h.top(), (10, 5.));
    let ids = h.ids();
    assert_eq!(ids.len(), 62, "nothing lost or doubled");
}

#[gpui::test]
fn a_row_above_the_window_that_grows_doesnt_move_the_reader(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, rows(0..50, 20.), 100.);
    h.scroll_by(205.);
    h.resize(3, 300.);
    assert_eq!(h.top(), (10, 5.));
}

/// GPUI's rule, recorded: a reader at the very top (row 0, offset 0) is
/// anchored to the row NUMBER, so rows spliced in at 0 appear on screen
/// and the post they were reading moves down. Anywhere else the anchor
/// is the post. #94 decides whether new posts should wait above instead.
#[gpui::test]
fn at_the_very_top_new_rows_appear_on_screen(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, rows(0..50, 20.), 100.);
    h.insert(0, rows(100..103, 20.));
    assert_eq!(h.top(), (100, 0.));
}

// --- threads (#100): row 0 earlier posts, row 1 the opened note, then
// replies. Ids: 0 earlier posts, 1 the opened note, 100+ replies.

fn thread(earlier: f32, opened: f32, replies: std::ops::Range<u64>) -> Vec<Row> {
    let mut v = vec![
        Row {
            id: 0,
            height: earlier,
        },
        Row {
            id: 1,
            height: opened,
        },
    ];
    v.extend(rows(replies, 40.));
    v
}

#[gpui::test]
fn a_very_long_opened_note_can_be_read_to_the_end_and_past_it(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, thread(0., 3000., 100..110), 400.);
    h.scroll_to(1, 0.);
    h.scroll_by(2900.);
    assert_eq!(h.top(), (1, 2900.), "the note's last screen");
    h.scroll_by(200.);
    assert_eq!(h.top(), (100, 0.), "then its replies");
    h.scroll_by(10_000.);
    let (id, _) = h.top();
    assert!(id >= 100, "the end of the replies is reachable");
}

#[gpui::test]
fn earlier_posts_landing_late_dont_move_the_opened_note(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, thread(0., 300., 100..110), 400.);
    h.scroll_to(1, 0.);
    h.resize(0, 600.);
    assert_eq!(h.top(), (1, 0.));
    // And scrolling up shows them.
    h.scroll_by(-600.);
    assert_eq!(h.top(), (0, 0.));
}

#[gpui::test]
fn replies_landing_above_the_reader_dont_move_them(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, thread(0., 300., 100..120), 400.);
    h.scroll_to(1, 0.);
    h.scroll_by(300. + 5. * 40. + 10.);
    assert_eq!(h.top(), (105, 10.));
    // Three replies land above, and one at the end.
    let mut new = thread(0., 300., 100..103);
    new.extend(rows(200..203, 40.));
    new.extend(rows(103..120, 40.));
    new.extend(rows(300..301, 40.));
    h.relist(new, 2);
    assert_eq!(h.top(), (105, 10.));
}

#[gpui::test]
fn a_reply_with_few_replies_still_opens_at_the_top(cx: &mut TestAppContext) {
    // The thread view ends its list with a window's height of space
    // when the opened note is a reply.
    let mut rows = thread(300., 100., 100..101);
    rows.push(Row {
        id: 999,
        height: 400.,
    });
    let mut h = Harness::new(cx, rows, 400.);
    h.scroll_to(1, 0.);
    assert_eq!(h.top(), (1, 0.));
}

// --- edited posts (#104): a newer version takes the old row's place.

#[gpui::test]
fn an_edit_above_the_window_doesnt_move_the_reader(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, rows(0..50, 20.), 100.);
    h.scroll_by(205.);
    h.replace(3, 103, 300.);
    assert_eq!(h.top(), (10, 5.));
    h.replace(4, 104, 5.);
    assert_eq!(h.top(), (10, 5.));
}

#[gpui::test]
fn an_edit_inside_or_below_the_window_doesnt_move_the_reader(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, rows(0..50, 20.), 100.);
    h.scroll_by(205.);
    h.replace(12, 112, 80.);
    assert_eq!(h.top(), (10, 5.));
    h.replace(40, 140, 80.);
    assert_eq!(h.top(), (10, 5.));
    assert_eq!(h.ids().len(), 50, "replaced, not added");
}

#[gpui::test]
fn the_post_being_read_can_be_edited_under_the_reader(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, rows(0..50, 20.), 100.);
    h.scroll_by(205.);
    h.replace(10, 110, 60.);
    assert_eq!(h.top(), (110, 5.), "same row, same offset, new version");
}

// --- back to top (#101): the pill follows the reader's own scrolling.

#[gpui::test]
fn the_back_to_top_pill_follows_the_readers_scrolling(cx: &mut TestAppContext) {
    use crate::views::top_pill::TopPill;
    let mut h = Harness::new(cx, thread(0., 400., 100..120), 300.);
    let mut pill = TopPill::default();
    // A thread opens at the reply, with earlier posts above it: no pill.
    h.scroll_to(1, 0.);
    assert!(!pill.observe(&h.state));
    // Earlier posts land above the reader: still none.
    h.resize(0, 500.);
    assert!(!pill.observe(&h.state));
    // The reader scrolls down, then up.
    h.scroll_by(300.);
    pill.wheel();
    assert!(!pill.observe(&h.state));
    h.scroll_by(-100.);
    pill.wheel();
    assert!(pill.observe(&h.state));
    // A row growing under the reader leaves it as it was.
    h.resize(5, 90.);
    assert!(pill.observe(&h.state));
    // Scrolling down hides it, and so does the top.
    h.scroll_by(50.);
    pill.wheel();
    assert!(!pill.observe(&h.state));
    h.scroll_by(-50.);
    pill.wheel();
    assert!(pill.observe(&h.state));
    pill.jump_to_top(&h.state);
    h.draw();
    assert!(!pill.observe(&h.state));
    assert_eq!(h.top(), (0, 0.));
}

// --- new posts (#94): loads land above the reader without moving them.

#[gpui::test]
fn two_loads_of_one_refresh_dont_move_the_reader(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, rows(0..50, 20.), 100.);
    h.scroll_by(205.);
    // The store's page, then the relays': new posts above, and one that
    // lands between posts already shown.
    h.insert(0, rows(100..104, 30.));
    h.insert(0, rows(200..202, 25.));
    h.insert(9, rows(300..301, 20.));
    assert_eq!(h.top(), (10, 5.));
}

/// GPUI anchors row 0 to its post once the reader has scrolled, so a
/// reader back at the top would have new posts hidden above them. The
/// feed puts them back at the top explicitly (`Feed::insert_rows`).
#[gpui::test]
fn a_reader_back_at_the_top_is_put_back_on_the_newest(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, rows(0..50, 20.), 100.);
    h.scroll_by(205.);
    h.scroll_to(0, 0.);
    h.insert(0, rows(100..103, 20.));
    assert_eq!(
        h.top(),
        (0, 0.),
        "GPUI kept the reader on the old first post"
    );
    h.scroll_to(0, 0.);
    assert_eq!(h.top(), (100, 0.));
}
