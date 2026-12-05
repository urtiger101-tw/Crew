//! Mouse input: click to focus and select, drag to copy, wheel to scroll.
//!
//! Click targets match what is drawn: sidebar lines come from `sidebar_rows`, window labels
//! from `status_hit_at`, the session chip and counters from `status_regions` (same layout), and
//! toolbar buttons from `toolbar_hit_at`.
//! Overlays (chooser, key popup) take the wheel; any click closes them, as before.
use crate::copy::{self, CopyState};
use crate::layout::Rect;
use crate::render::{
    SidebarKind, pack_chooser, sidebar_rows_lang, sidebar_text_width, status_hit_at,
    status_regions, tab_hit_at, toolbar_hit_at, unpack_chooser, visible_entries,
};
use crate::server::{Drag, State};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

/// Lines one wheel tick moves a key popup or a pane.
const WHEEL_LINES: usize = 3;

impl State {
    /// Handle one mouse event from client `cid` on session index `si`.
    /// Returns a command line for the caller to run with `run_line` (session chip, counters
    /// and toolbar buttons); every other click or wheel step is applied here.
    pub(crate) fn handle_mouse(&mut self, cid: usize, si: usize, m: MouseEvent) -> Option<String> {
        if matches!(m.kind, MouseEventKind::Down(_)) {
            self.cancel_prefix(cid);
        }
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => self.click_left(cid, si, m),
            MouseEventKind::Drag(MouseButton::Left) => {
                self.drag_mouse(cid, si, m);
                None
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.finish_drag(cid, si, m);
                None
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => self.wheel(cid, si, m),
            _ => None,
        }
    }

    /// Any click cancels a pending prefix key.
    fn cancel_prefix(&mut self, cid: usize) {
        let was = self
            .clients
            .get_mut(&cid)
            .is_some_and(|c| std::mem::replace(&mut c.prefix, false));
        if was {
            self.mark_dirty();
        }
    }

    fn click_left(&mut self, cid: usize, si: usize, m: MouseEvent) -> Option<String> {
        if let Some(c) = self.clients.get_mut(&cid) {
            c.drag = None;
            if c.chooser.is_some() || c.popup.is_some() {
                c.chooser = None;
                c.popup = None;
                self.mark_dirty();
                return None;
            }
        }
        if self.aurora() && self.sessions[si].rows >= 4 {
            let c = self.clients.get(&cid)?;
            let s = &self.sessions[si];
            let hit = crate::render::aurora::hit_at(self, c, s, m.column, m.row);
            let tab_strip = m.row == self.tab_row(s) && tab_hit_at(self, c, s, m.column).is_some();
            let chrome = tab_strip
                || m.row == s.rows - 1
                || m.column < self.tree_width(s)
                || (self.files_width(s) > 0
                    && m.column >= s.cols - self.sidebar_width(s) - self.files_width(s)
                    && m.column < s.cols - self.sidebar_width(s));
            match hit {
                Some(crate::render::aurora::Hit::Chooser) => return Some("choose-tree".into()),
                Some(crate::render::aurora::Hit::Attention) => {
                    return Some("next-attention".into());
                }
                Some(crate::render::aurora::Hit::Doctor) => {
                    let lines = crate::render::aurora::doctor_lines(self, c);
                    self.clients.get_mut(&cid).unwrap().popup = Some((lines, 0));
                    self.mark_dirty();
                    return None;
                }
                Some(crate::render::aurora::Hit::Workspace(target)) => {
                    self.switch_session(cid, target);
                    return None;
                }
                Some(crate::render::aurora::Hit::Pane(pid)) => {
                    self.focus_across_sessions(cid, pid);
                    return None;
                }
                Some(crate::render::aurora::Hit::Tab(target, wi)) => {
                    if target != si {
                        self.switch_session(cid, target);
                    }
                    self.sessions[target].active = wi;
                    self.relayout(target);
                    if tab_strip {
                        self.start_tab_drag(cid, target, m.column);
                    }
                    return None;
                }
                None if chrome => return None,
                None => {}
            }
        }
        // The status row spans the sidebar columns too, so it is checked before the sidebar.
        if self.sessions[si].rows.checked_sub(1) == Some(m.row) {
            return self.click_status(cid, si, m.column);
        }
        // the toolbar spans only the pane columns, so a sidebar click on row 0 falls through
        if let Some(line) = self.click_toolbar(cid, si, m.column, m.row) {
            return Some(line);
        }
        if self.click_sidebar(cid, si, m.column, m.row) {
            return None;
        }
        if let Some((pid, r)) = self.pane_at(si, m.column, m.row) {
            self.start_pane_drag(cid, si, pid, r, m);
            return None;
        }
        if let Some(pid) = self.title_at(si, m.column, m.row) {
            self.focus_pane(pid);
            let s = &self.sessions[si];
            if let Some(c) = self.clients.get_mut(&cid).filter(|c| c.prompt.is_none()) {
                c.drag = Some(Drag::Pane {
                    workspace: s.id,
                    tab: s.windows[s.active].id,
                    pane: pid,
                    start: (m.column, m.row),
                    size: (s.cols, s.rows),
                    moved: false,
                });
            }
        }
        None
    }

    fn pane_at(&self, si: usize, col: u16, row: u16) -> Option<(usize, Rect)> {
        let s = &self.sessions[si];
        let w = &s.windows[s.active];
        self.visible_rects(s, w)
            .into_iter()
            .find(|(_, r)| r.contains(col, row))
    }

    /// Sidebar column: focus a pane or detail line, or switch to a collapsed session.
    /// Returns `true` when the click landed in the sidebar, even on a blank or footer line.
    fn click_sidebar(&mut self, cid: usize, si: usize, col: u16, row: u16) -> bool {
        let s = &self.sessions[si];
        let sw = self.sidebar_width(s);
        if sw == 0 || col <= s.cols - sw {
            return false;
        }
        let tw = sidebar_text_width(self, s);
        let target = sidebar_rows_lang(self, s, tw, s.rows, self.client_lang(cid))
            .into_iter()
            .find(|r| r.y == row);
        match target {
            Some(r) if matches!(r.kind, SidebarKind::Pane | SidebarKind::Detail) => {
                if let Some(pid) = r.pane {
                    self.focus_across_sessions(cid, pid);
                }
            }
            Some(r) if r.kind == SidebarKind::SessionClosed => {
                if let Some(nsi) = r.session {
                    self.switch_session(cid, nsi);
                    self.mark_dirty();
                }
            }
            _ => {}
        }
        true
    }

    /// Switch the client to the pane's session when needed, then focus the pane.
    fn focus_across_sessions(&mut self, cid: usize, pid: usize) {
        let Some((psi, _)) = self.locate(pid) else {
            return;
        };
        if self.client_si(cid) != Some(psi) {
            self.switch_session(cid, psi);
        }
        self.focus_pane(pid);
        self.mark_dirty();
    }

    /// Status row: the session chip opens the chooser, window labels switch windows, and the
    /// counters run `next-attention`.
    fn click_status(&mut self, cid: usize, si: usize, col: u16) -> Option<String> {
        let (regions, hit) = self.clients.get(&cid).map(|c| {
            let s = &self.sessions[si];
            (status_regions(self, c, s), status_hit_at(self, c, s, col))
        })?;
        let inside = |span: Option<(u16, u16)>| span.is_some_and(|(a, b)| col >= a && col < b);
        if inside(regions.session) {
            return Some("choose-tree".into());
        }
        if inside(regions.counts) {
            return Some("next-attention".into());
        }
        if let Some(wi) = hit {
            self.sessions[si].active = wi;
            self.relayout(si);
            self.start_tab_drag(cid, si, col);
        }
        None
    }

    fn start_tab_drag(&mut self, cid: usize, si: usize, col: u16) {
        let s = &self.sessions[si];
        let row = self.tab_row(s);
        if let Some(c) = self.clients.get_mut(&cid) {
            c.drag = Some(Drag::Tab {
                workspace: s.id,
                tab: s.windows[s.active].id,
                start: (col, row),
                size: (s.cols, s.rows),
                moved: false,
            });
        }
    }

    /// Toolbar row: the command line of the button under the pointer (kill commands come back
    /// wrapped in `confirm-before`, so they ask like the key bindings do). Nothing while a prompt
    /// is open, so a click cannot run a command under a half-typed rename or command line.
    fn click_toolbar(&self, cid: usize, si: usize, col: u16, row: u16) -> Option<String> {
        let c = self.clients.get(&cid).filter(|c| c.prompt.is_none())?;
        toolbar_hit_at(self, c, &self.sessions[si], col, row)
    }

    /// Pane whose title row (reserved above its rect, see `visible_rects`) is at `row`.
    fn title_at(&self, si: usize, col: u16, row: u16) -> Option<usize> {
        let s = &self.sessions[si];
        self.title_rows(s, &s.windows[s.active])
            .into_iter()
            .find(|(_, r)| r.y == row && col >= r.x && col < r.x + r.w)
            .map(|(pid, _)| pid)
    }

    fn start_pane_drag(&mut self, cid: usize, si: usize, pid: usize, r: Rect, m: MouseEvent) {
        let s = &mut self.sessions[si];
        s.windows[s.active].active = pid;
        if let Some(p) = self.panes.get_mut(&pid) {
            if let Some(cs) = &mut p.copy {
                cs.anchor = None;
            }
            let off = p.view().screen().scrollback();
            let row = copy::abs_row(m.row - r.y, off);
            if let Some(c) = self.clients.get_mut(&cid) {
                c.drag = Some(Drag::Copy {
                    pane: pid,
                    row,
                    col: m.column - r.x,
                    moved: false,
                });
            }
        }
        self.mark_dirty();
    }

    fn drag_mouse(&mut self, cid: usize, si: usize, m: MouseEvent) {
        let Some(drag) = self.clients.get(&cid).and_then(|c| c.drag) else {
            return;
        };
        let (pid, row, col) = match drag {
            Drag::Copy { pane, row, col, .. } => (pane, row, col),
            Drag::Pane {
                workspace,
                tab,
                pane,
                start,
                size,
                moved,
            } => {
                if !self.drag_surface_valid(cid, si, workspace, tab, size) {
                    self.clients.get_mut(&cid).unwrap().drag = None;
                } else {
                    let moved = moved
                        || start
                            .0
                            .abs_diff(m.column)
                            .saturating_add(start.1.abs_diff(m.row))
                            >= 2;
                    self.clients.get_mut(&cid).unwrap().drag = Some(Drag::Pane {
                        workspace,
                        tab,
                        pane,
                        start,
                        size,
                        moved,
                    });
                }
                return;
            }
            Drag::Tab {
                workspace,
                tab,
                start,
                size,
                moved,
            } => {
                if !self.drag_surface_valid(cid, si, workspace, tab, size) {
                    self.clients.get_mut(&cid).unwrap().drag = None;
                } else {
                    let moved = moved
                        || start
                            .0
                            .abs_diff(m.column)
                            .saturating_add(start.1.abs_diff(m.row))
                            >= 2;
                    self.clients.get_mut(&cid).unwrap().drag = Some(Drag::Tab {
                        workspace,
                        tab,
                        start,
                        size,
                        moved,
                    });
                }
                return;
            }
        };
        let s = &self.sessions[si];
        let w = &s.windows[s.active];
        let Some(r) = self
            .visible_rects(s, w)
            .iter()
            .find(|(i, _)| *i == pid)
            .map(|x| x.1)
        else {
            return;
        };
        // a zero-sized pane has no cell to clamp to (and clamp panics when min > max)
        if r.w == 0 || r.h == 0 {
            return;
        }
        let Some(p) = self.panes.get_mut(&pid) else {
            return;
        };
        let mut cy = m.row.clamp(r.y, r.y + r.h - 1) - r.y;
        let cx = m.column.clamp(r.x, r.x + r.w - 1) - r.x;
        // auto-scroll when dragging past the edges
        let off = p.view().screen().scrollback();
        if m.row < r.y {
            p.view_mut().screen_mut().set_scrollback(off + 1);
            cy = 0;
        } else if m.row >= r.y + r.h && off > 0 {
            p.view_mut().screen_mut().set_scrollback(off - 1);
        }
        let cs = p.copy.get_or_insert_with(CopyState::default);
        cs.anchor = Some((row, col));
        cs.line = false;
        cs.cx = cx;
        cs.cy = cy;
        if let Some(c) = self.clients.get_mut(&cid) {
            c.drag = Some(Drag::Copy {
                pane: pid,
                row,
                col,
                moved: true,
            });
        }
        self.mark_dirty();
    }

    fn drag_surface_valid(
        &self,
        cid: usize,
        si: usize,
        workspace: usize,
        tab: usize,
        size: (u16, u16),
    ) -> bool {
        let Some(s) = self.sessions.get(si) else {
            return false;
        };
        let Some(c) = self.clients.get(&cid) else {
            return false;
        };
        c.session == s.name
            && c.prompt.is_none()
            && c.chooser.is_none()
            && c.popup.is_none()
            && s.id == workspace
            && (s.cols, s.rows) == size
            && s.windows.get(s.active).is_some_and(|w| w.id == tab)
    }

    fn finish_drag(&mut self, cid: usize, si: usize, m: MouseEvent) {
        let Some(drag) = self.clients.get_mut(&cid).and_then(|c| c.drag.take()) else {
            return;
        };
        match drag {
            Drag::Copy {
                pane, moved: true, ..
            } => {
                self.copy_selection(cid, pane, false);
            }
            Drag::Pane {
                workspace,
                tab,
                pane,
                size,
                moved: true,
                ..
            } if self.drag_surface_valid(cid, si, workspace, tab, size) => {
                let target = self
                    .title_at(si, m.column, m.row)
                    .or_else(|| self.pane_at(si, m.column, m.row).map(|(pid, _)| pid));
                if let Some(target) = target.filter(|target| *target != pane) {
                    let _ = self.swap_panes(pane, target);
                }
            }
            Drag::Tab {
                workspace,
                tab,
                size,
                moved: true,
                ..
            } if self.drag_surface_valid(cid, si, workspace, tab, size)
                && m.row == self.tab_row(&self.sessions[si]) =>
            {
                let s = &self.sessions[si];
                let c = &self.clients[&cid];
                if let Some(target) = tab_hit_at(self, c, s, m.column) {
                    let start = (0..=m.column)
                        .rev()
                        .take_while(|col| tab_hit_at(self, c, s, *col) == Some(target))
                        .last()
                        .unwrap_or(m.column);
                    let end = (m.column..s.cols)
                        .take_while(|col| tab_hit_at(self, c, s, *col) == Some(target))
                        .last()
                        .unwrap_or(m.column)
                        + 1;
                    let slot = target + usize::from(m.column - start >= (end - start).div_ceil(2));
                    let from = s.windows.iter().position(|w| w.id == tab).unwrap();
                    let _ = crate::workspace::order::tab(self, si, from, slot);
                }
            }
            _ => {}
        }
    }

    /// Wheel: overlays first (chooser moves its selection, popup scrolls), then the pane
    /// under the pointer (requested app mouse events, otherwise Crew scrollback).
    fn wheel(&mut self, cid: usize, si: usize, m: MouseEvent) -> Option<String> {
        let up = m.kind == MouseEventKind::ScrollUp;
        if self.wheel_overlay(cid, up) {
            return None;
        }
        if let Some((pid, r)) = self.pane_at(si, m.column, m.row) {
            self.wheel_pane(pid, r, m);
            // Once Crew owns a history view, its Esc/q hint must target that
            // pane, even when the wheel started over an unfocused split.
            if self.panes.get(&pid).is_some_and(|p| p.copy.is_some()) {
                self.focus_pane(pid);
            }
        }
        None
    }

    /// Move the chooser selection by one entry (within the rows its filter shows) or scroll
    /// the key popup. `true` if an overlay was open.
    fn wheel_overlay(&mut self, cid: usize, up: bool) -> bool {
        let Some(c) = self.clients.get(&cid) else {
            return false;
        };
        if let Some(raw) = c.chooser {
            let (_, filter) = unpack_chooser(raw);
            let last = visible_entries(self, filter).len().saturating_sub(1);
            let next = wheel_chooser(raw, last, up);
            self.set_chooser_value(cid, next);
            return true;
        }
        if c.popup.is_none() {
            return false;
        }
        if let Some((lines, off)) = self.clients.get_mut(&cid).and_then(|c| c.popup.as_mut()) {
            let max = lines.len().saturating_sub(1);
            *off = if up {
                off.saturating_sub(WHEEL_LINES)
            } else {
                (*off + WHEEL_LINES).min(max)
            };
        }
        self.mark_dirty();
        true
    }

    fn set_chooser_value(&mut self, cid: usize, raw: usize) {
        if let Some(c) = self.clients.get_mut(&cid) {
            c.chooser = Some(raw);
        }
        self.mark_dirty();
    }

    fn wheel_pane(&mut self, pid: usize, r: Rect, m: MouseEvent) {
        let Some(p) = self.panes.get_mut(&pid) else {
            return;
        };
        if p.copy.is_none()
            && p.parser.screen().mouse_protocol_mode() != vt100::MouseProtocolMode::None
        {
            let seq = wheel_bytes(p.parser.screen().mouse_protocol_encoding(), r, m);
            let _ = p.writer.write_all(&seq);
            let _ = p.writer.flush();
            return;
        }
        let up = m.kind == MouseEventKind::ScrollUp;
        let delta = if up {
            WHEEL_LINES as isize
        } else {
            -(WHEEL_LINES as isize)
        };
        self.scroll_pane(pid, delta);
    }

    /// Scroll pane `pid` back (`delta > 0`) or forward through its scrollback. A pane scrolled
    /// off the live screen enters scroll mode (copy mode without a selection); returning to the
    /// bottom leaves it again. From an alternate-screen app, browse a frozen copy of the
    /// retained normal-screen history; never change the live app's grid or input modes.
    pub(crate) fn scroll_pane(&mut self, pid: usize, delta: isize) -> bool {
        let Some(p) = self.panes.get_mut(&pid) else {
            return false;
        };
        let had_copy = p.copy.is_some();
        // Only scrolling back can enter history; never clone the screen on wheel-down.
        if delta > 0 {
            p.prepare_history_view();
        }
        let parser = p.history_view.as_mut().unwrap_or(&mut p.parser);
        let scrolled = scroll_view(parser, &mut p.copy, p.rect.h, delta);
        if p.copy.is_none() {
            p.history_view = None;
        }
        if scrolled || had_copy != p.copy.is_some() {
            self.mark_dirty();
        }
        scrolled
    }
}

/// Encode one wheel event requested by the application, in pane-local coordinates.
/// Legacy encodings cannot represent arbitrary coordinates: drop those events rather
/// than wrapping them onto a different cell. SGR supports the full pane size.
fn wheel_bytes(encoding: vt100::MouseProtocolEncoding, r: Rect, m: MouseEvent) -> Vec<u8> {
    let mut button = if m.kind == MouseEventKind::ScrollUp {
        64
    } else {
        65
    };
    for (modifier, bit) in [
        (KeyModifiers::SHIFT, 4),
        (KeyModifiers::ALT, 8),
        (KeyModifiers::CONTROL, 16),
    ] {
        if m.modifiers.contains(modifier) {
            button |= bit;
        }
    }
    let x = u32::from(m.column - r.x) + 1;
    let y = u32::from(m.row - r.y) + 1;
    match encoding {
        vt100::MouseProtocolEncoding::Sgr => format!("\x1b[<{button};{x};{y}M").into_bytes(),
        vt100::MouseProtocolEncoding::Default if x <= 223 && y <= 223 => {
            vec![
                0x1b,
                b'[',
                b'M',
                button + 32,
                (x + 32) as u8,
                (y + 32) as u8,
            ]
        }
        vt100::MouseProtocolEncoding::Utf8 if x <= 2015 && y <= 2015 => format!(
            "\x1b[M{}{}{}",
            char::from(button + 32),
            char::from_u32(x + 32).unwrap(),
            char::from_u32(y + 32).unwrap()
        )
        .into_bytes(),
        _ => Vec::new(),
    }
}

/// Scrollback step behind [`State::scroll_pane`], kept free of the PTY so it can be tested.
/// On the alternate screen nothing scrolls and `false` is returned; a leftover scroll mode
/// (copy state without a selection, e.g. the app switched screens while the user was scrolled
/// back) is dropped there too, so the caller's key reaches the app instead of copy mode.
pub(crate) fn scroll_view<CB: vt100::Callbacks>(
    parser: &mut vt100::Parser<CB>,
    copy: &mut Option<CopyState>,
    rows: u16,
    delta: isize,
) -> bool {
    let unanchored = |c: &Option<CopyState>| c.as_ref().is_some_and(|c| c.anchor.is_none());
    if parser.screen().alternate_screen() {
        if unanchored(copy) {
            *copy = None;
            parser.screen_mut().set_scrollback(0);
        }
        return false;
    }
    let cur = parser.screen().scrollback();
    parser
        .screen_mut()
        .set_scrollback(cur.saturating_add_signed(delta));
    if parser.screen().scrollback() > 0 {
        copy.get_or_insert(CopyState {
            cx: 0,
            cy: rows.saturating_sub(1),
            anchor: None,
            line: false,
        });
    } else if unanchored(copy) {
        *copy = None;
    }
    true
}

/// Selection after one wheel tick over rows `0..=last`: up stops at the first row, down at
/// the last. A stale selection past `last` is pulled back first.
fn wheel_step(sel: usize, last: usize, up: bool) -> usize {
    let sel = sel.min(last);
    if up {
        sel.saturating_sub(1)
    } else {
        (sel + 1).min(last)
    }
}

/// Chooser value (`pack_chooser` form) after one wheel tick: the filter is kept, the selection
/// steps within the `last + 1` rows that filter shows.
fn wheel_chooser(raw: usize, last: usize, up: bool) -> usize {
    let (sel, filter) = unpack_chooser(raw);
    pack_chooser(wheel_step(sel, last, up), filter)
}

#[cfg(test)]
#[path = "mouse_scrollback_tests.rs"]
mod scrollback_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Status;
    use crate::render::Filter;

    use crossterm::event::KeyModifiers;

    /// 5-row parser holding 30 numbered lines, so 25+ lines sit in scrollback.
    fn populated() -> vt100::Parser {
        let mut p = vt100::Parser::new(5, 20, 100);
        for i in 0..30 {
            p.process(format!("line {i}\r\n").as_bytes());
        }
        p
    }

    #[test]
    fn scroll_view_enters_scroll_mode_and_leaves_at_bottom() {
        let (mut p, mut copy) = (populated(), None);
        assert!(scroll_view(&mut p, &mut copy, 5, 1));
        assert_eq!(p.screen().scrollback(), 1);
        let cs = copy.as_ref().expect("scrolled back -> scroll mode");
        assert!(cs.anchor.is_none() && cs.cy == 4);
        assert!(scroll_view(&mut p, &mut copy, 5, 5));
        assert_eq!(p.screen().scrollback(), 6);
        assert!(p.screen().contents().contains("line 20"));
        assert!(
            scroll_view(&mut p, &mut copy, 5, -100),
            "clamps at the bottom"
        );
        assert_eq!(p.screen().scrollback(), 0);
        assert!(copy.is_none(), "back at the bottom leaves scroll mode");
    }

    #[test]
    fn scroll_view_keeps_a_selection_at_the_bottom() {
        let (mut p, mut copy) = (populated(), None);
        scroll_view(&mut p, &mut copy, 5, 3);
        copy.as_mut().unwrap().anchor = Some((-2, 0));
        scroll_view(&mut p, &mut copy, 5, -3);
        assert!(copy.is_some_and(|c| c.anchor.is_some()));
    }

    #[test]
    fn alternate_screen_drops_leftover_scroll_mode_so_keys_reach_the_app() {
        let (mut p, mut copy) = (populated(), None);
        scroll_view(&mut p, &mut copy, 5, 4);
        assert!(copy.is_some());
        // the program switches to the alternate screen while the user is scrolled back
        p.process(b"\x1b[?1049h");
        assert!(!scroll_view(&mut p, &mut copy, 5, 1), "nothing to scroll");
        assert!(
            copy.is_none(),
            "handle_key then encodes the key for the app"
        );
        // with a live selection the user keeps copy mode
        let mut copy = Some(CopyState {
            cx: 0,
            cy: 0,
            anchor: Some((0, 0)),
            line: false,
        });
        assert!(!scroll_view(&mut p, &mut copy, 5, 1));
        assert!(copy.is_some());
    }

    /// 120x30 session `t` with pane 7, client 1 attached, toolbar `on`.
    fn toolbar_state(on: bool) -> State {
        let mut st = crate::server::test_state();
        st.cfg.toolbar = on;
        st.sessions
            .push(crate::server::test_session("t", 120, 30, 7));
        st.clients.insert(1, crate::server::test_client("t"));
        st
    }

    fn click(st: &mut State, column: u16, row: u16) -> Option<String> {
        let m = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        st.handle_mouse(1, 0, m)
    }

    fn mouse(st: &mut State, kind: MouseEventKind, column: u16, row: u16) {
        st.handle_mouse(
            1,
            0,
            MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
        );
    }

    fn pane_drag_state() -> State {
        let mut st = toolbar_state(false);
        st.sessions[0].windows[0].layout = crate::layout::Node::Split {
            dir: crate::layout::Dir::H,
            ratio: 0.5,
            a: Box::new(crate::layout::Node::Leaf(7)),
            b: Box::new(crate::layout::Node::Leaf(8)),
        };
        st
    }

    fn tab_columns(st: &State, tab: usize) -> Vec<u16> {
        let s = &st.sessions[0];
        let c = &st.clients[&1];
        (0..s.cols)
            .filter(|col| status_hit_at(st, c, s, *col) == Some(tab))
            .collect()
    }

    #[test]
    fn title_click_and_short_motion_keep_pane_order() {
        let mut st = pane_drag_state();
        let rect = st.title_rows(&st.sessions[0], &st.sessions[0].windows[0])[0].1;
        mouse(
            &mut st,
            MouseEventKind::Down(MouseButton::Left),
            rect.x,
            rect.y,
        );
        mouse(
            &mut st,
            MouseEventKind::Drag(MouseButton::Left),
            rect.x + 1,
            rect.y,
        );
        mouse(
            &mut st,
            MouseEventKind::Up(MouseButton::Left),
            rect.x + 1,
            rect.y,
        );
        assert_eq!(st.sessions[0].windows[0].panes(), vec![7, 8]);
    }

    #[test]
    fn title_drag_swaps_with_target_body_only_on_release() {
        let mut st = pane_drag_state();
        let s = &st.sessions[0];
        let title = st.title_rows(s, &s.windows[0])[0].1;
        let body = st.visible_rects(s, &s.windows[0])[1].1;
        mouse(
            &mut st,
            MouseEventKind::Down(MouseButton::Left),
            title.x,
            title.y,
        );
        mouse(
            &mut st,
            MouseEventKind::Drag(MouseButton::Left),
            body.x,
            body.y,
        );
        assert_eq!(st.sessions[0].windows[0].panes(), vec![7, 8]);
        mouse(
            &mut st,
            MouseEventKind::Up(MouseButton::Left),
            body.x,
            body.y,
        );
        assert_eq!(st.sessions[0].windows[0].panes(), vec![8, 7]);
        assert_eq!(st.sessions[0].windows[0].active, 7);
    }

    #[test]
    fn title_drag_outside_or_surface_change_cancels() {
        let mut st = pane_drag_state();
        let rect = st.title_rows(&st.sessions[0], &st.sessions[0].windows[0])[0].1;
        mouse(
            &mut st,
            MouseEventKind::Down(MouseButton::Left),
            rect.x,
            rect.y,
        );
        mouse(&mut st, MouseEventKind::Drag(MouseButton::Left), 119, 29);
        mouse(&mut st, MouseEventKind::Up(MouseButton::Left), 119, 29);
        assert_eq!(st.sessions[0].windows[0].panes(), vec![7, 8]);
        mouse(
            &mut st,
            MouseEventKind::Down(MouseButton::Left),
            rect.x,
            rect.y,
        );
        st.sessions[0].cols -= 1;
        mouse(
            &mut st,
            MouseEventKind::Drag(MouseButton::Left),
            rect.x + 4,
            rect.y,
        );
        assert!(st.clients[&1].drag.is_none());
    }

    #[test]
    fn status_drag_reorders_on_release_and_keeps_clicked_tab_active() {
        let mut st = toolbar_state(false);
        let second = crate::server::test_session("other", 120, 30, 8)
            .windows
            .remove(0);
        let mut second = second;
        second.id = 2;
        second.name = "second".into();
        st.sessions[0].windows.push(second);
        let first = tab_columns(&st, 0)[0];
        mouse(&mut st, MouseEventKind::Down(MouseButton::Left), first, 29);
        let target = *tab_columns(&st, 1).last().unwrap();
        mouse(&mut st, MouseEventKind::Drag(MouseButton::Left), target, 29);
        assert_eq!(
            st.sessions[0]
                .windows
                .iter()
                .map(|w| w.id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        mouse(&mut st, MouseEventKind::Up(MouseButton::Left), target, 29);
        assert_eq!(
            st.sessions[0]
                .windows
                .iter()
                .map(|w| w.id)
                .collect::<Vec<_>>(),
            vec![2, 1]
        );
        assert_eq!(st.sessions[0].windows[st.sessions[0].active].id, 1);
    }

    #[test]
    fn status_click_and_drop_outside_do_not_reorder() {
        let mut st = toolbar_state(false);
        let mut second = crate::server::test_session("other", 120, 30, 8)
            .windows
            .remove(0);
        second.id = 2;
        st.sessions[0].windows.push(second);
        let first = tab_columns(&st, 0)[0];
        mouse(&mut st, MouseEventKind::Down(MouseButton::Left), first, 29);
        mouse(&mut st, MouseEventKind::Up(MouseButton::Left), first, 29);
        mouse(&mut st, MouseEventKind::Down(MouseButton::Left), first, 29);
        mouse(&mut st, MouseEventKind::Drag(MouseButton::Left), 119, 20);
        mouse(&mut st, MouseEventKind::Up(MouseButton::Left), 119, 20);
        assert_eq!(
            st.sessions[0]
                .windows
                .iter()
                .map(|w| w.id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[test]
    fn toolbar_click_returns_the_button_command() {
        let mut st = toolbar_state(true);
        // 120 columns fit all twelve default buttons:
        // Buttons use a single gap; hit ranges include the key and label.
        assert_eq!(click(&mut st, 0, 0).as_deref(), Some("set toolbar off"));
        assert_eq!(click(&mut st, 6, 0).as_deref(), Some("set toolbar off"));
        assert_eq!(click(&mut st, 7, 0), None, "gap between buttons");
        assert_eq!(click(&mut st, 8, 0).as_deref(), Some("new-window"));
        assert_eq!(click(&mut st, 15, 0).as_deref(), Some("split-window -h"));
        assert_eq!(click(&mut st, 35, 0).as_deref(), Some("resize-pane -Z"));
        assert_eq!(click(&mut st, 86, 0).as_deref(), Some("toggle-sidebar"));
        assert_eq!(click(&mut st, 100, 0).as_deref(), Some("detach-client"));
        assert_eq!(
            click(&mut st, 0, 1),
            None,
            "row 1 is the separator, not the toolbar"
        );
    }

    #[test]
    fn toolbar_close_asks_like_the_key_binding() {
        let mut st = toolbar_state(true);
        assert_eq!(
            click(&mut st, 76, 0).as_deref(),
            Some("confirm-before kill-pane")
        );
        assert_eq!(
            st.bindings.get("x").map(String::as_str),
            Some("confirm-before kill-pane"),
            "same command line as prefix x"
        );
    }

    #[test]
    fn toolbar_spans_only_pane_columns_and_hides_when_off() {
        let mut st = toolbar_state(true);
        st.sessions[0].sidebar = true;
        // Pane area is 92 columns: spaced labels fit F1..F10, the compact `F1hide` layout
        // fits F1..F11, so it is used and F12 is dropped.
        assert_eq!(click(&mut st, 62, 0).as_deref(), Some("choose-tree"));
        assert_eq!(
            click(&mut st, 68, 0).as_deref(),
            Some("confirm-before kill-pane")
        );
        assert_eq!(click(&mut st, 76, 0).as_deref(), Some("toggle-sidebar"));
        assert_eq!(click(&mut st, 86, 0), None, "gap after F11");
        assert_eq!(click(&mut st, 87, 0), None, "overflow marker");
        assert_eq!(click(&mut st, 100, 0), None, "sidebar column");
        let mut off = toolbar_state(false);
        assert_eq!(click(&mut off, 0, 0), None);
        assert_eq!(click(&mut off, 119, 0), None);
    }

    /// Row 0 of the frame a client sees, one string per column (`""` for the second half of a
    /// wide character).
    fn drawn_toolbar_row(st: &mut State) -> Vec<String> {
        let (w, h) = (st.sessions[0].cols, st.sessions[0].rows);
        let mut c = st.clients.remove(&1).expect("client");
        let ansi = crate::render::render_client(st, &mut c).unwrap_or_default();
        st.clients.insert(1, c);
        let mut p = vt100::Parser::new(h, w, 0);
        p.process(ansi.as_bytes());
        (0..w)
            .map(|x| {
                p.screen()
                    .cell(0, x)
                    .map(|c| c.contents().to_string())
                    .unwrap_or_default()
            })
            .collect()
    }

    #[test]
    fn every_toolbar_click_lands_on_the_button_drawn_there() {
        use crate::i18n::Lang;
        use unicode_width::UnicodeWidthStr;
        for lang in [Lang::En, Lang::ZhTw] {
            for sidebar in [false, true] {
                for w in 10u16..=200 {
                    let what = format!("{lang:?} sidebar={sidebar} w={w}");
                    let mut st = toolbar_state(true);
                    st.sessions[0].cols = w;
                    st.sessions[0].rows = 8;
                    st.sessions[0].sidebar = sidebar;
                    if let Some(c) = st.clients.get_mut(&1) {
                        c.env.lang = Some(lang);
                    }
                    let row = drawn_toolbar_row(&mut st);
                    let hits: Vec<Option<String>> = (0..w).map(|x| click(&mut st, x, 0)).collect();
                    let mut x = 0usize;
                    let mut buttons = 0;
                    while x < hits.len() {
                        let Some(cmd) = &hits[x] else {
                            x += 1;
                            continue;
                        };
                        let end = (x..hits.len())
                            .find(|&e| hits[e].as_ref() != Some(cmd))
                            .unwrap_or(hits.len());
                        let text: String = row[x..end].concat();
                        assert_eq!(text.width(), end - x, "{what}: span {x}..{end} {text:?}");
                        assert!(!text.ends_with(' '), "{what}: blank after {text:?}");
                        let n: usize = text[1..]
                            .chars()
                            .take_while(char::is_ascii_digit)
                            .collect::<String>()
                            .parse()
                            .unwrap_or_else(|_| panic!("{what}: {text:?} at {x} is not a chip"));
                        assert!(text.starts_with('F'), "{what}: {text:?}");
                        assert_eq!(
                            crate::render::toolbar_command(&st.cfg, n - 1).as_ref(),
                            Some(cmd),
                            "{what}: {text:?} at {x}"
                        );
                        // the chips around a button are not part of it
                        assert!(x == 0 || row[x - 1].trim().is_empty(), "{what}: {text:?}");
                        buttons += 1;
                        x = end;
                    }
                    // every chip drawn on row 0 is clickable
                    for (x, cell) in row.iter().enumerate() {
                        let chip = cell == "F"
                            && row.get(x + 1).is_some_and(|d| {
                                d.chars().all(|c| c.is_ascii_digit()) && !d.is_empty()
                            })
                            && (x == 0 || row[x - 1].trim().is_empty());
                        if chip && hits[x].is_none() {
                            // the sidebar draws its own text on row 0; only pane columns count
                            let area = st.pane_area(&st.sessions[0]);
                            assert!(
                                !(area.x..area.x + area.w).contains(&(x as u16)),
                                "{what}: chip at {x} is not clickable: {:?}",
                                row.concat()
                            );
                        }
                    }
                    if w >= 40 {
                        assert!(buttons > 0, "{what}: no button at all: {:?}", row.concat());
                    }
                }
            }
        }
    }

    #[test]
    fn toolbar_click_closes_an_open_overlay_first() {
        let mut st = toolbar_state(true);
        if let Some(c) = st.clients.get_mut(&1) {
            c.popup = Some((vec!["x".into()], 0));
        }
        assert_eq!(click(&mut st, 0, 0), None);
        assert!(st.clients[&1].popup.is_none());
        assert_eq!(click(&mut st, 0, 0).as_deref(), Some("set toolbar off"));
    }

    #[test]
    fn toolbar_click_does_nothing_while_a_prompt_is_open() {
        use crossterm::event::{KeyCode, KeyEvent};
        let mut st = toolbar_state(true);
        let shared = std::sync::Arc::new(std::sync::Mutex::new(crate::server::test_state()));
        st.handle_key(
            &shared,
            1,
            0,
            KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
        );
        st.handle_key(
            &shared,
            1,
            0,
            KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE),
        );
        assert!(
            st.clients[&1].prompt.is_some(),
            "prefix : opens the command prompt"
        );
        assert_eq!(
            click(&mut st, 9, 0),
            None,
            "F2 new is not run under the prompt"
        );
        assert!(st.clients[&1].prompt.is_some(), "the prompt stays open");
    }

    #[test]
    fn wheel_step_moves_one_row_and_clamps_at_both_ends() {
        assert_eq!(wheel_step(0, 4, true), 0, "wheel up at the top stays at 0");
        assert_eq!(wheel_step(2, 4, true), 1);
        assert_eq!(wheel_step(2, 4, false), 3);
        assert_eq!(wheel_step(4, 4, false), 4, "wheel down at the end stays");
    }

    #[test]
    fn wheel_step_on_empty_or_stale_selection_stays_in_range() {
        assert_eq!(wheel_step(0, 0, false), 0);
        assert_eq!(
            wheel_step(9, 2, true),
            1,
            "stale selection is clamped first"
        );
        assert_eq!(wheel_step(9, 2, false), 2);
    }

    #[test]
    fn wheel_chooser_keeps_the_filter_while_stepping() {
        let blocked = Filter::Only(Status::Blocked);
        let raw = pack_chooser(1, blocked);
        let down = wheel_chooser(raw, 3, false);
        assert_eq!(unpack_chooser(down), (2, blocked));
        let up = wheel_chooser(down, 3, true);
        assert_eq!(unpack_chooser(up), (1, blocked));
    }

    #[test]
    fn wheel_chooser_at_top_with_all_filter_stays_at_zero() {
        let raw = pack_chooser(0, Filter::All);
        assert_eq!(
            unpack_chooser(wheel_chooser(raw, 5, true)),
            (0, Filter::All)
        );
    }
}
