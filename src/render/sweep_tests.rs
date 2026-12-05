//! Size sweep: render a CJK-heavy screen at every width and a range of heights and check
//! that nothing panics, every wide character is a whole pair inside the row, and the emitted
//! ANSI replays in a terminal to exactly the frame that was drawn (nothing spills or drifts).
use super::*;
use crate::i18n::Lang;
use crate::server::{Message, Prompt, PromptKind, test_client, test_session, test_state};
use std::time::Instant;

/// The frame's rows as text, the second half of a wide pair skipped, as a terminal shows it.
fn frame_rows(f: &Frame) -> Vec<String> {
    let w = usize::from(f.w);
    f.cells
        .chunks(w)
        .map(|row| {
            row.iter()
                .filter(|c| !c.skip)
                .map(|c| c.s.as_str())
                .collect()
        })
        .collect()
}

/// Every wide lead is followed by its continuation in the same row, and every continuation
/// follows a wide lead.
fn check_pairs(f: &Frame, what: &str) {
    let w = usize::from(f.w);
    for (y, row) in f.cells.chunks(w).enumerate() {
        for (x, c) in row.iter().enumerate() {
            if c.wide {
                assert!(
                    x + 1 < w && row[x + 1].skip,
                    "{what}: wide {:?} at ({x},{y}) has no continuation",
                    c.s
                );
                assert_eq!(c.s.width(), 2, "{what}: wide cell {:?} at ({x},{y})", c.s);
            }
            if c.skip {
                assert!(
                    x > 0 && row[x - 1].wide,
                    "{what}: stray continuation at ({x},{y})"
                );
            } else if !c.wide {
                assert!(
                    c.s.width() <= 1,
                    "{what}: narrow cell {:?} at ({x},{y}) is {} columns",
                    c.s,
                    c.s.width()
                );
            }
        }
    }
}

/// Replay `ansi` in a `w`x`h` terminal and return its rows with trailing blanks trimmed.
fn replay(parser: &mut vt100::Parser, ansi: &str) -> Vec<String> {
    parser.process(ansi.as_bytes());
    let (_, w) = parser.screen().size();
    parser
        .screen()
        .rows(0, w)
        .map(|r| r.trim_end().to_string())
        .collect()
}

fn session_name() -> &'static str {
    "前端重構-第二階段"
}

fn sweep(lang: Lang, chrome: impl Fn(&mut crate::server::Client)) {
    for h in [1u16, 2, 3, 4, 6, 12, 30] {
        for w in 1u16..=160 {
            let what = format!("{lang:?} {w}x{h}");
            let mut st = test_state();
            st.cfg.toolbar = true;
            let mut s = test_session(session_name(), w, h, 7);
            s.sidebar = true;
            s.windows[0].name = "編譯與測試 cargo test".into();
            st.sessions.push(s);
            let mut c = test_client(session_name());
            c.env.lang = Some(lang);
            chrome(&mut c);
            let mut parser = vt100::Parser::new(h.max(1), w.max(1), 0);
            // two frames: the first is a full redraw, the second a diff against it
            for pass in 0..2 {
                if pass == 1 {
                    c.message = Some(Message {
                        text: "已複製 12 行到剪貼簿".into(),
                        at: Instant::now(),
                        error: false,
                        ok: true,
                    });
                }
                let ansi = render_client(&st, &mut c).unwrap_or_default();
                if c.frame.cells.is_empty() {
                    continue;
                }
                let what = format!("{what} pass {pass}");
                check_pairs(&c.frame, &what);
                let want: Vec<String> = frame_rows(&c.frame)
                    .into_iter()
                    .map(|r| r.trim_end().to_string())
                    .collect();
                assert_eq!(replay(&mut parser, &ansi), want, "{what}");
            }
        }
    }
}

#[test]
#[ignore = "prints frames for a manual look"]
fn dump_frames() {
    for (w, h) in [(80u16, 12u16), (28, 6)] {
        let mut st = test_state();
        st.cfg.toolbar = true;
        let mut s = test_session(session_name(), w, h, 7);
        s.sidebar = true;
        s.windows[0].name = "編譯與測試 cargo test".into();
        st.sessions.push(s);
        let mut c = test_client(session_name());
        c.env.lang = Some(Lang::ZhTw);
        render_client(&st, &mut c);
        for r in frame_rows(&c.frame) {
            println!("|{r}|");
        }
    }
}

#[test]
fn every_size_renders_whole_pairs_and_replays_exactly_zh_tw() {
    sweep(Lang::ZhTw, |_| {});
}

#[test]
fn every_size_renders_whole_pairs_and_replays_exactly_en() {
    sweep(Lang::En, |_| {});
}

#[test]
fn every_size_with_an_open_cjk_prompt() {
    sweep(Lang::ZhTw, |c| {
        c.prompt = Some(Prompt::new(
            PromptKind::RenameWindow,
            "新名稱：前端重構第二階段測試".into(),
        ));
    });
}

#[test]
fn every_size_with_a_cjk_confirm_question() {
    sweep(Lang::ZhTw, |c| {
        c.prompt = Some(Prompt::confirm(
            "確定要關閉視窗「編譯與測試」嗎？".into(),
            "kill-window".into(),
        ));
    });
}
