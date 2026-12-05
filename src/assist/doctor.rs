//! `crew doctor agents`: can a terminal agent use Crew from here? Checks `crew` on PATH, the
//! pane identity, the daemon (without starting one), the clip store and agent CLIs on PATH.
//! It runs no agent and does not prove that hooks are installed.
use super::{print_result, take_json, wants_help};
use anyhow::Result;
use serde_json::{Value, json};
use std::path::Path;

pub const HELP: &str = "crew doctor agents [--json]
  Check what terminal agents (claude, codex, agy, sigma, ...) need to call Crew: `crew` on
  PATH, CREW_PANE_ID, a reachable daemon (never started by this check), a writable clip
  store and which agent CLIs are on PATH. Exit 0 when Crew is usable, 1 otherwise.";

/// The agents named in the request get a line even when absent; others only when found.
const HIGHLIGHTED: &[&str] = &["claude", "codex", "agy", "sigma"];

struct Check {
    name: &'static str,
    ok: bool,
    detail: String,
    hint: Option<&'static str>,
}

fn crew_on_path() -> Check {
    let found = crate::integrations::which("crew");
    Check {
        name: "crew on PATH",
        ok: found.is_some(),
        detail: found.map_or_else(
            || "not found; agents in other shells cannot call crew".into(),
            |p| p.to_string_lossy().into_owned(),
        ),
        hint: Some("add the folder that holds crew to PATH, then restart the agent"),
    }
}

fn pane() -> Check {
    let pane = super::current_pane();
    Check {
        name: "Crew pane",
        ok: pane.is_some(),
        detail: pane.map_or_else(
            || "CREW_PANE_ID unset; reports need --pane pN".into(),
            crate::api::pane_id_str,
        ),
        hint: Some("start the agent inside a `crew` pane so it reports to its own pane"),
    }
}

fn daemon() -> Check {
    match crate::client::request(crate::api::Request::ServerDoctor) {
        Ok(crate::api::Reply::Json(value)) => {
            let version = value["version"].as_str().unwrap_or("?").to_string();
            let same = version == env!("CARGO_PKG_VERSION");
            Check {
                name: "daemon",
                ok: same,
                detail: format!("running, version {version}"),
                hint: (!same).then_some("restart Crew so the daemon matches this crew binary"),
            }
        }
        Ok(_) => Check {
            name: "daemon",
            ok: false,
            detail: "unexpected reply".into(),
            hint: Some("restart Crew so the daemon matches this crew binary"),
        },
        Err(error) => Check {
            name: "daemon",
            ok: false,
            detail: error.message,
            hint: Some("start Crew with `crew`; attention and paste need it"),
        },
    }
}

fn writable(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let probe = dir.join(format!(".probe-{}", std::process::id()));
    std::fs::write(&probe, b"ok")?;
    std::fs::remove_file(probe)
}

fn clip_store() -> Check {
    let result = super::clip::store_summary().and_then(|(home, count)| {
        writable(&home)?;
        Ok(format!("{} ({count} entries)", home.display()))
    });
    Check {
        name: "clip store",
        ok: result.is_ok(),
        detail: result.unwrap_or_else(|e| format!("{e:#}")),
        hint: Some("set CREW_CLIP_HOME to a writable folder"),
    }
}

fn agents() -> Vec<Value> {
    crate::integrations::agents_on_path()
        .into_iter()
        .map(|(agent, path)| {
            json!({"agent": agent, "found": path.is_some(),
                "path": path.map(|p| p.to_string_lossy().into_owned())})
        })
        .collect()
}

/// CLI entry point; `args` follow `doctor agents`.
pub fn run(args: &[String]) -> Result<i32> {
    if wants_help(args) {
        println!("{HELP}");
        return Ok(0);
    }
    let json = match take_json(args) {
        Ok((json, rest)) if rest.is_empty() => json,
        _ => {
            eprintln!("crew doctor agents: usage: crew doctor agents [--json]");
            return Ok(2);
        }
    };
    let checks = [crew_on_path(), pane(), daemon(), clip_store()];
    let agents = agents();
    // A missing pane is advice, not a failure: Crew still works with --pane.
    let usable = checks.iter().all(|c| c.ok || c.name == "Crew pane");
    if json {
        print_result(json!({
            "usable": usable,
            "crew_version": env!("CARGO_PKG_VERSION"),
            "checks": checks.iter().map(|c| json!({"check": c.name, "ok": c.ok,
                "detail": c.detail, "hint": (!c.ok).then_some(c.hint).flatten()})).collect::<Vec<_>>(),
            "agents": agents,
            "note": "Agent CLIs are a PATH file check only; nothing was executed and hooks are not verified.",
        }));
        return Ok(if usable { 0 } else { 1 });
    }
    println!("crew {} agent environment", env!("CARGO_PKG_VERSION"));
    for check in &checks {
        let mark = match (check.ok, check.name) {
            (true, _) => "ok",
            (false, "Crew pane") => "--",
            (false, _) => "!!",
        };
        println!("[{mark}] {:<13} {}", check.name, check.detail);
        if let (false, Some(hint)) = (check.ok, check.hint) {
            println!("     -> {hint}");
        }
    }
    println!("\nAgent CLIs on PATH (file check only):");
    for agent in &agents {
        let id = agent["agent"].as_str().unwrap_or_default();
        match agent["path"].as_str() {
            Some(path) => println!("[ok] {id:<13} {path}"),
            None if HIGHLIGHTED.contains(&id) => println!("[--] {id:<13} not found"),
            None => {}
        }
    }
    println!("\nNext: `crew guide <agent>` prints the commands an agent should run.");
    Ok(if usable { 0 } else { 1 })
}
