//! Local client handshake, command dispatch, and attached input.
use super::{Client, PromptKind, Shared, State, plugin_paths};
use crate::commands::{self, Cmd};
use crate::layout::Dir;
use crate::proto::{ClientMsg, Command, ServerMsg, read_msg, write_msg};
use crate::render::Frame;
use anyhow::{Result, anyhow};
use crossterm::event::{KeyCode, KeyModifiers};
use interprocess::local_socket::{Stream, prelude::*};
use std::io::{Read, Write};
use std::sync::MutexGuard;
use std::time::Instant;

// The caller must keep this State lock through client registration. A daemon
// restart may reuse an ID even when the replacement also has the old name.
pub(super) fn workspace_attach_name(st: &State, id: usize, epoch: Option<&str>) -> Result<String> {
    if epoch.is_some_and(|expected| expected != st.events.epoch()) {
        return Err(anyhow!(
            "server changed since selection; refresh federation and select again"
        ));
    }
    st.sessions
        .iter()
        .find(|session| session.id == id)
        .map(|s| s.name.clone())
        .ok_or_else(|| anyhow!("can't find workspace: w{id}"))
}

pub(super) fn event_may_spawn(st: &State, cid: usize, event: &crossterm::event::Event) -> bool {
    use crossterm::event::{Event, KeyEventKind, MouseButton, MouseEventKind};

    let Some(client) = st.clients.get(&cid) else {
        return false;
    };
    let Some(si) = st.client_si(cid) else {
        return false;
    };
    if client.popup.is_some() || client.chooser.is_some() {
        return false;
    }
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            if let Some(prompt) = &client.prompt {
                return match prompt.kind {
                    PromptKind::Command => key.code == KeyCode::Enter,
                    PromptKind::Confirm => {
                        matches!(key.code, KeyCode::Char('y' | 'Y'))
                            && !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    }
                    _ => false,
                };
            }
            if client.prefix {
                if st.cfg.is_prefix(key) {
                    return false;
                }
                let line = commands::key_name(key)
                    .and_then(|name| st.bindings.get(&name).cloned())
                    .or_else(|| st.toolbar_fkey_line(si, key));
                return line.is_some_and(|line| {
                    let mut command = commands::parse(&line);
                    loop {
                        match command {
                            Ok(Cmd::SplitWindow { .. } | Cmd::NewWindow { .. }) => break true,
                            Ok(Cmd::ConfirmBefore { command: inner, .. })
                                if !st.cfg.confirm_close =>
                            {
                                command = commands::parse(&inner);
                            }
                            _ => break false,
                        }
                    }
                });
            }
            st.cfg.toolbar_fkeys && st.toolbar_fkey_line(si, key).is_some()
        }
        Event::Mouse(mouse)
            if st.cfg.mouse
                && client.prompt.is_none()
                && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) =>
        {
            let session = &st.sessions[si];
            crate::render::toolbar_hit_at(st, client, session, mouse.column, mouse.row).is_some()
        }
        _ => false,
    }
}

pub(super) fn handle_client_event(
    shared: &Shared,
    cid: usize,
    event: crossterm::event::Event,
) -> bool {
    let mut plugin_paths = None;
    loop {
        let mut st = crate::api::lock(shared);
        if !st.clients.contains_key(&cid) {
            return false;
        }
        if plugin_paths.is_none() && event_may_spawn(&st, cid, &event) {
            drop(st);
            plugin_paths = Some(plugin_paths::prepare());
            continue;
        }
        st.handle_event(shared, cid, event);
        return true;
    }
}

pub(super) fn handle_conn(shared: Shared, cid: usize, stream: Stream) {
    let (reader, writer) = stream.split();
    serve(&shared, cid, reader, writer);
}

/// If a command just closed the last session, let it acknowledge the close before
/// the render loop observes the empty server and exits.
fn write_command_reply(
    writer: &mut dyn Write,
    reply: &ServerMsg,
    st: MutexGuard<'_, State>,
    had_sessions: bool,
) {
    if !had_sessions || !st.sessions.is_empty() {
        drop(st);
    }
    let _ = write_msg(writer, reply);
}

fn serve(shared: &Shared, cid: usize, mut r: impl Read, mut w: impl Write + Send + 'static) {
    let Ok(ClientMsg::Hello(cmd)) = read_msg::<ClientMsg>(&mut r) else {
        return;
    };
    // Keep both the stable ID and the observed daemon epoch until the same lock
    // that registers the client. Separate preflight reads could race a restart.
    let (cmd, workspace_id, expected_epoch) = match cmd {
        Command::AttachWorkspaceEpoch {
            workspace_id,
            epoch,
            cols,
            rows,
            env,
        } => (
            Command::Attach {
                session: None,
                create: false,
                cols,
                rows,
                cwd: None,
                detached: false,
                env,
            },
            Some(workspace_id),
            Some(epoch),
        ),
        Command::AttachWorkspace {
            workspace_id,
            cols,
            rows,
            env,
        } => (
            Command::Attach {
                session: None,
                create: false,
                cols,
                rows,
                cwd: None,
                detached: false,
                env,
            },
            Some(workspace_id),
            None,
        ),
        other => (other, None, None),
    };
    match cmd {
        Command::List => {
            let st = crate::api::lock(shared);
            let mut out = String::new();
            for s in &st.sessions {
                let n = st.clients.values().filter(|c| c.session == s.name).count();
                out += &format!(
                    "{}: {} windows ({}x{}){}\n",
                    s.name,
                    s.windows.len(),
                    s.cols,
                    s.rows,
                    if n > 0 { " (attached)" } else { "" }
                );
            }
            drop(st);
            let _ = write_msg(&mut w, &ServerMsg::Text(out));
        }
        Command::Kill { session } => {
            let mut st = crate::api::lock(shared);
            let had_sessions = !st.sessions.is_empty();
            let reply = match st.sidx(&session) {
                Some(si) => {
                    st.kill_session(si);
                    ServerMsg::Text(String::new())
                }
                None => ServerMsg::Error(format!("can't find session: {session}")),
            };
            write_command_reply(&mut w, &reply, st, had_sessions);
        }
        Command::KillServer => {
            let mut st = crate::api::lock(shared);
            // under the lock so the render tick cannot autosave it back before exit
            crate::persist::clear();
            while !st.sessions.is_empty() {
                st.kill_session(0);
            }
            let _ = write_msg(&mut w, &ServerMsg::Text(String::new()));
            std::process::exit(0);
        }
        Command::Api(crate::api::Request::ServerStop) => {
            // Keep the saved layout consistent with the state being shut down.
            let mut st = crate::api::lock(shared);
            let reply = crate::api::prepare_server_stop(&st);
            if reply.is_err() {
                drop(st);
                let _ = write_msg(&mut w, &ServerMsg::Api(reply));
                return;
            }
            let _ = write_msg(&mut w, &ServerMsg::Api(reply));
            while !st.sessions.is_empty() {
                st.kill_session(0);
            }
            std::process::exit(0);
        }
        Command::Api(req) => {
            // handlers lock `shared` themselves so waits can release it between polls
            let reply = crate::api::handle(shared, req);
            let _ = write_msg(&mut w, &ServerMsg::Api(reply));
        }
        Command::Run { line } => {
            let parsed = commands::parse(&line);
            let _plugin_paths =
                matches!(&parsed, Ok(Cmd::SplitWindow { .. } | Cmd::NewWindow { .. }))
                    .then(plugin_paths::prepare);
            let mut st = crate::api::lock(shared);
            let had_sessions = !st.sessions.is_empty();
            let res = parsed.and_then(|c| match c {
                Cmd::CapturePane {
                    target,
                    print: true,
                } => st.capture(target.as_deref()),
                Cmd::DebugFrame { target, opts } => {
                    commands::debug_frame(&mut st, target.as_deref(), &opts)
                }
                // headless: the CLI gets the chosen pane on its own line
                Cmd::NextAttention { backward } => {
                    commands::headless_attention(&mut st, backward).map(|t| format!("{t}\n"))
                }
                Cmd::SplitWindow {
                    horizontal,
                    command,
                } => {
                    let si = st.target_session(None)?;
                    st.split(
                        shared,
                        si,
                        if horizontal { Dir::H } else { Dir::V },
                        command,
                    )
                    .map(|id| format!("{}\n", crate::api::pane_id_str(id)))
                    .map_err(|e| e.to_string())
                }
                Cmd::NewWindow { name, command } => {
                    let si = st.target_session(None)?;
                    st.new_window(shared, si, name, command)
                        .map(|id| format!("{}\n", crate::api::pane_id_str(id)))
                        .map_err(|e| e.to_string())
                }
                c => st.exec_global(c).map(|_| String::new()),
            });
            let msg = match res {
                Ok(t) => ServerMsg::Text(t),
                Err(e) => ServerMsg::Error(e),
            };
            write_command_reply(&mut w, &msg, st, had_sessions);
        }
        Command::Attach {
            session,
            create,
            cols,
            rows,
            cwd,
            detached,
            env,
        } => {
            let _plugin_paths = create.then(plugin_paths::prepare);
            let mut st = crate::api::lock(shared);
            let name = match workspace_id {
                Some(id) => workspace_attach_name(&st, id, expected_epoch.as_deref()),
                None => match session {
                    Some(n) if st.sidx(&n).is_some() && !create => Ok(n),
                    Some(n) if !create => Err(anyhow!("can't find session: {n}")),
                    None if !create => st
                        .sessions
                        .iter()
                        .max_by_key(|s| (s.last_used, s.id))
                        .map(|s| s.name.clone())
                        .ok_or_else(|| anyhow!("no sessions")),
                    n => st.new_session(shared, n, cols, rows, cwd),
                },
            };
            let name = match name {
                Ok(n) => n,
                Err(e) => {
                    drop(st);
                    let _ = write_msg(&mut w, &ServerMsg::Error(e.to_string()));
                    return;
                }
            };
            let si = st.sidx(&name).unwrap();
            if detached {
                drop(st);
                let _ = write_msg(&mut w, &ServerMsg::Text(String::new()));
                return;
            }
            {
                let s = &mut st.sessions[si];
                s.cols = cols.max(10);
                s.rows = rows.max(3);
                s.last_used = Instant::now();
            }
            st.relayout(si);
            st.clients.insert(
                cid,
                Client {
                    focus: Default::default(),
                    session: name,
                    sender: Box::new(w),
                    prefix: false,
                    frame: Frame::default(),
                    prompt: None,
                    chooser: None,
                    popup: None,
                    message: None,
                    drag: None,
                    env,
                },
            );
            let first = commands::first_attach();
            if first && st.cfg.hints && !st.aurora() {
                commands::attach_hint(&mut st, cid);
            }
            st.mark_dirty();
            drop(st);
            drop(_plugin_paths);
            while let Ok(msg) = read_msg::<ClientMsg>(&mut r) {
                match msg {
                    ClientMsg::Event(ev) => {
                        if !handle_client_event(shared, cid, ev) {
                            break;
                        }
                    }
                    ClientMsg::Hello(Command::Run { line }) => {
                        // Only local UI notices are accepted on the attached stream.
                        if let Ok(Cmd::DisplayMessage(text)) = commands::parse(&line) {
                            crate::api::lock(shared).message(cid, text);
                        }
                    }
                    ClientMsg::Hello(_) => {}
                }
            }
            crate::api::lock(shared).clients.remove(&cid);
        }
        Command::AttachWorkspace { .. } | Command::AttachWorkspaceEpoch { .. } => {
            unreachable!("workspace attachment was normalized above")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{test_session, test_state};
    use std::io;
    use std::sync::{Arc, Mutex, mpsc};

    struct DisconnectedWriter {
        shared: Shared,
        attempts: mpsc::Sender<()>,
        expect_shutdown_guard: bool,
    }

    impl Write for DisconnectedWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            assert_eq!(
                self.shared.try_lock().is_err(),
                self.expect_shutdown_guard,
                "unexpected server state lock during reply"
            );
            self.attempts.send(()).unwrap();
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn check_reply_lock(state: State, cmd: Command, expect_shutdown_guard: bool) {
        let shared = Arc::new(Mutex::new(state));
        let mut request = Vec::new();
        write_msg(&mut request, &ClientMsg::Hello(cmd)).unwrap();
        let (attempts, receiver) = mpsc::channel();
        serve(
            &shared,
            1,
            request.as_slice(),
            DisconnectedWriter {
                shared: shared.clone(),
                attempts,
                expect_shutdown_guard,
            },
        );
        receiver.try_recv().expect("expected a reply write attempt");
        assert!(shared.lock().unwrap().clients.is_empty());
    }

    #[test]
    fn one_shot_replies_do_not_hold_state_when_the_peer_disconnects() {
        let attach = |session: &str, detached| Command::Attach {
            session: Some(session.into()),
            create: false,
            cols: 80,
            rows: 24,
            cwd: None,
            detached,
            env: Default::default(),
        };
        for cmd in [
            Command::List,
            Command::Kill {
                session: "live".into(),
            },
            Command::Kill {
                session: "missing".into(),
            },
            Command::Run {
                line: "set status off".into(),
            },
            attach("missing", false),
            attach("live", true),
        ] {
            let mut state = test_state();
            state.sessions.push(test_session("live", 80, 24, 1));
            state.sessions.push(test_session("other", 80, 24, 2));
            check_reply_lock(state, cmd, false);
        }
    }

    #[test]
    fn final_session_close_keeps_the_daemon_alive_through_the_reply() {
        for cmd in [
            Command::Kill {
                session: "last".into(),
            },
            Command::Run {
                line: "kill-session -t last".into(),
            },
        ] {
            let mut state = test_state();
            state.sessions.push(test_session("last", 80, 24, 1));
            check_reply_lock(state, cmd, true);
        }
    }
}
