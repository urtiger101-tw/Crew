//! Frame reuse and idle-frame tests. A counting allocator (per thread, so parallel tests do
//! not disturb each other) measures how many heap allocations one redraw makes.
use super::*;
use std::alloc::{GlobalAlloc, Layout, System};

struct Counting;

// already `const`; the lint misfires on this expansion
#[allow(clippy::missing_const_for_thread_local)]
mod counter {
    thread_local! {
        pub(super) static ALLOCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
}
use counter::ALLOCS;

// SAFETY: forwards every call to the system allocator unchanged; only counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCS.try_with(|n| n.set(n.get() + 1));
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        let _ = ALLOCS.try_with(|n| n.set(n.get() + 1));
        // SAFETY: same contract as the caller's.
        unsafe { System.realloc(ptr, layout, new) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Heap allocations made by `f` on this thread.
fn allocations(f: impl FnOnce()) -> usize {
    let before = ALLOCS.with(|n| n.get());
    f();
    ALLOCS.with(|n| n.get()) - before
}

fn text_grid(frame: &mut Frame, w: u16, h: u16, line: &str) -> Grid {
    let mut g = Grid {
        w,
        h,
        cells: frame.take_blank(w, h),
    };
    for y in 0..h {
        g.text(0, y, w, line, Color::Green, Color::Reset, BOLD);
    }
    g
}

#[test]
fn an_unchanged_frame_sends_nothing() {
    let mut f = Frame::default();
    let g = text_grid(&mut f, 20, 3, "abc 中文");
    assert!(
        !emit(&mut f, g, Some((1, 1))).is_empty(),
        "first frame is full"
    );
    let g = text_grid(&mut f, 20, 3, "abc 中文");
    assert_eq!(
        emit(&mut f, g, Some((1, 1))),
        "",
        "idle tick sends no bytes"
    );
    // only the cursor moved: just the move and show, no cell output
    let g = text_grid(&mut f, 20, 3, "abc 中文");
    let out = emit(&mut f, g, Some((4, 2)));
    assert!(out.contains("\x1b[3;5H"), "{out:?}");
    assert!(!out.contains("abc"), "{out:?}");
    // hiding the cursor is a change too
    let g = text_grid(&mut f, 20, 3, "abc 中文");
    assert!(!emit(&mut f, g, None).is_empty());
    let g = text_grid(&mut f, 20, 3, "abc 中文");
    assert_eq!(emit(&mut f, g, None), "");
    // one changed cell is sent
    let g = text_grid(&mut f, 20, 3, "abd 中文");
    let out = emit(&mut f, g, None);
    assert!(out.contains('d') && !out.contains("abd"), "{out:?}");
    // an invalidated frame is redrawn whole even when the cells are the same
    f.invalidate();
    let g = text_grid(&mut f, 20, 3, "abd 中文");
    assert!(emit(&mut f, g, None).contains("abd"));
}

#[test]
fn recycled_grid_matches_a_fresh_one() {
    let mut f = Frame::default();
    let g = text_grid(&mut f, 12, 2, "寬字元wide");
    emit(&mut f, g, None);
    let g = text_grid(&mut f, 12, 2, "x");
    emit(&mut f, g, None);
    // the recycled buffer held "寬字元wide": every cell must come back blank
    let fresh = vec![Cell::default(); 12 * 2];
    assert_eq!(f.take_blank(12, 2), fresh);
    // and the size may change between frames
    assert_eq!(f.take_blank(3, 1), vec![Cell::default(); 3]);
}

#[test]
fn redrawing_a_recycled_grid_does_not_allocate_per_cell() {
    let (w, h) = (120u16, 40u16);
    let line = "cargo test 編譯中 ok ".repeat(10);
    let mut f = Frame::default();
    for _ in 0..2 {
        let g = text_grid(&mut f, w, h, &line);
        emit(&mut f, g, None);
    }
    let n = allocations(|| {
        let g = text_grid(&mut f, w, h, &line);
        emit(&mut f, g, None);
    });
    // 4800 cells; before frames were recycled each redraw allocated a string per cell twice
    // (blank grid, then the drawn text)
    assert!(n < 200, "{n} allocations for a {w}x{h} redraw");
}

#[test]
fn render_client_reuses_its_frame_buffers() {
    let mut st = crate::server::test_state();
    st.cfg.toolbar = true;
    st.sessions
        .push(crate::server::test_session("t", 160, 50, 7));
    let mut c = crate::server::test_client("t");
    for _ in 0..2 {
        render_client(&st, &mut c);
    }
    let mut out = None;
    let n = allocations(|| out = render_client(&st, &mut c));
    assert_eq!(out.as_deref(), Some(""), "nothing changed, nothing sent");
    // 8000 cells: a fresh grid alone used to cost one allocation per cell
    assert!(n < 1000, "{n} allocations for an idle 160x50 frame");
}
