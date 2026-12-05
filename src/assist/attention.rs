//! `crew attention`: which pane's agent is waiting for the user. Built on `agent list`, so it
//! reports the same `blocked` (needs your reply) and `done` (finished, unseen) states as the
//! status bar, and never starts a server.
use super::{print_api_error, print_result, take_json, wants_help};
use crate::api::{Request, Target};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write;
use std::time::Duration;

pub const HELP: &str = "crew attention - which pane's agent is waiting for you
  crew attention [--json]            list agents that are blocked (need your reply) or done
  crew attention --check [--json]    same, but exit 3 when any agent is blocked
  crew attention --watch [--bell] [--interval-ms N] [--max-events N] [--json]
        print one line whenever an agent starts or stops waiting for you
        --bell rings the terminal bell on each new wait (not with --json, which prints
        one object per line); --interval-ms is at least 100 (default 1000); the watch
        exits 1 when the server stops
  crew attention focus [pN|NAME] [--json]
        jump to that pane; default: the first blocked agent, then the first done one
Agents become `blocked` when their hook or the agent itself runs
`crew integration report AGENT blocked --source ID` (see `crew guide`).";

const DEFAULT_INTERVAL_MS: u64 = 1000;
const MIN_INTERVAL_MS: u64 = 100;
const EXIT_BLOCKED: i32 = 3;

#[derive(Debug, PartialEq)]
enum Mode {
    List {
        check: bool,
    },
    Watch {
        bell: bool,
        interval_ms: u64,
        max_events: Option<u64>,
    },
    Focus(Option<Target>),
}

fn number(value: Option<&String>, flag: &str) -> Result<u64, String> {
    value
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("{flag} needs a whole number"))
}

fn parse(args: &[String]) -> Result<Mode, String> {
    if args.first().is_some_and(|a| a == "focus") {
        return match &args[1..] {
            [] => Ok(Mode::Focus(None)),
            [target] => {
                if let Some(pane) = crate::api::parse_pane_id(target) {
                    Ok(Mode::Focus(Some(Target::Pane(pane))))
                } else if crate::api::is_agent_name(target) {
                    Ok(Mode::Focus(Some(Target::Name(target.clone()))))
                } else {
                    Err(format!("not a pane id or agent name: {target}"))
                }
            }
            _ => Err("usage: crew attention focus [pN|NAME]".into()),
        };
    }
    let (mut check, mut watch, mut bell) = (false, false, false);
    let (mut interval_ms, mut max_events) = (DEFAULT_INTERVAL_MS, None);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--check" => check = true,
            "--watch" => watch = true,
            "--bell" => bell = true,
            "--interval-ms" => {
                interval_ms = number(it.next(), "--interval-ms")?.max(MIN_INTERVAL_MS)
            }
            "--max-events" => max_events = Some(number(it.next(), "--max-events")?),
            other => return Err(format!("unknown attention argument: {other}")),
        }
    }
    if watch && check {
        return Err("--check and --watch cannot be combined".into());
    }
    if !watch && (bell || max_events.is_some() || interval_ms != DEFAULT_INTERVAL_MS) {
        return Err("--bell, --interval-ms and --max-events need --watch".into());
    }
    Ok(if watch {
        Mode::Watch {
            bell,
            interval_ms,
            max_events,
        }
    } else {
        Mode::List { check }
    })
}

/// One waiting agent, reduced to what a person needs to find the window.
#[derive(Debug, Clone, PartialEq)]
struct Waiting {
    pane_id: String,
    status: String,
    agent: String,
    place: String,
    message: Option<String>,
    focused: bool,
}

impl Waiting {
    fn from_pane(pane: &Value) -> Option<Self> {
        let status = pane["status"].as_str()?;
        if !matches!(status, "blocked" | "done") {
            return None;
        }
        let reported = &pane["agent"];
        let agent = reported["name"]
            .as_str()
            .or_else(|| reported["agent"].as_str())
            .or_else(|| pane["detected_agent"]["agent"].as_str())
            .unwrap_or("agent");
        let mut place = format!(
            "{} / {}",
            pane["session"].as_str().unwrap_or("?"),
            pane["window_name"].as_str().unwrap_or("?")
        );
        if let Some(label) = pane["label"].as_str().filter(|l| !l.is_empty()) {
            place.push_str(&format!(" / {label}"));
        }
        Some(Self {
            pane_id: pane["pane_id"].as_str()?.to_string(),
            status: status.to_string(),
            agent: agent.to_string(),
            place,
            message: reported["message"].as_str().map(str::to_string),
            focused: pane["focused"].as_bool().unwrap_or(false),
        })
    }

    fn json(&self) -> Value {
        json!({"pane_id": self.pane_id, "status": self.status, "agent": self.agent,
            "where": self.place, "message": self.message, "focused": self.focused})
    }

    fn text(&self) -> String {
        let what = if self.status == "blocked" {
            "needs your reply"
        } else {
            "finished"
        };
        let message = self
            .message
            .as_ref()
            .map(|m| format!(": {m}"))
            .unwrap_or_default();
        format!(
            "{:<4} {:<10} {what:<16} {}{message}",
            self.pane_id, self.agent, self.place
        )
    }
}

/// Blocked agents first (they stop work until answered), then done ones; stable by pane.
fn collect(list: &Value) -> Vec<Waiting> {
    let mut found: Vec<Waiting> = list["agents"]
        .as_array()
        .map(|a| a.iter().filter_map(Waiting::from_pane).collect())
        .unwrap_or_default();
    found.sort_by_key(|w| (w.status != "blocked", pane_number(&w.pane_id)));
    found
}

fn pane_number(id: &str) -> usize {
    crate::api::parse_pane_id(id).unwrap_or(usize::MAX)
}

fn fetch() -> Result<Vec<Waiting>, crate::api::ApiError> {
    match crate::client::request(Request::AgentList)? {
        crate::api::Reply::Json(value) => Ok(collect(&value)),
        crate::api::Reply::Text(_) => Err(crate::api::ApiError::new(
            "protocol_error",
            "expected a JSON agent list",
        )),
    }
}

/// CLI entry point; `args` follow the `attention` word.
pub fn run(args: &[String]) -> Result<i32> {
    if wants_help(args) {
        println!("{HELP}");
        return Ok(0);
    }
    let parsed = take_json(args).and_then(|(json, rest)| parse(&rest).map(|m| (json, m)));
    let (json, mode) = match parsed {
        Ok(v) => v,
        Err(message) => {
            eprintln!("crew attention: {message}\nrun `crew attention --help` for usage");
            return Ok(2);
        }
    };
    if json && matches!(mode, Mode::Watch { bell: true, .. }) {
        eprintln!("crew attention: --bell cannot be combined with --json");
        return Ok(2);
    }
    match mode {
        Mode::List { check } => list(json, check),
        Mode::Watch {
            bell,
            interval_ms,
            max_events,
        } => watch(json, bell, interval_ms, max_events),
        Mode::Focus(target) => focus(json, target),
    }
}

fn list(json: bool, check: bool) -> Result<i32> {
    let waiting = match fetch() {
        Ok(w) => w,
        Err(error) => return Ok(print_api_error(&error, json, "attention")),
    };
    let blocked = waiting.iter().filter(|w| w.status == "blocked").count();
    if json {
        print_result(json!({
            "blocked": blocked,
            "done": waiting.len() - blocked,
            "agents": waiting.iter().map(Waiting::json).collect::<Vec<_>>(),
        }));
    } else if waiting.is_empty() {
        println!("no agent is waiting for you");
    } else {
        for w in &waiting {
            println!("{}", w.text());
        }
        if blocked > 0 {
            println!("jump there: crew attention focus   (or prefix + Tab inside Crew)");
        }
    }
    Ok(if check && blocked > 0 {
        EXIT_BLOCKED
    } else {
        0
    })
}

fn watch(json: bool, bell: bool, interval_ms: u64, max_events: Option<u64>) -> Result<i32> {
    let mut previous: BTreeSet<(String, String)> = BTreeSet::new();
    let mut events = 0u64;
    loop {
        let waiting = match fetch() {
            Ok(w) => w,
            Err(error) => return Ok(print_api_error(&error, json, "attention")),
        };
        let current: BTreeSet<(String, String)> = waiting
            .iter()
            .map(|w| (w.pane_id.clone(), w.status.clone()))
            .collect();
        let mut out = std::io::stdout().lock();
        for w in waiting
            .iter()
            .filter(|w| !previous.contains(&(w.pane_id.clone(), w.status.clone())))
        {
            events += 1;
            if json {
                writeln!(out, "{}", json!({"event": "waiting", "agent": w.json()}))?;
            } else {
                let mark = if bell && w.status == "blocked" {
                    "\x07"
                } else {
                    ""
                };
                writeln!(out, "{mark}! {}", w.text())?;
            }
        }
        for (pane, status) in previous.difference(&current) {
            if current.iter().any(|(p, _)| p == pane) {
                continue; // a status change on the same pane was reported above
            }
            events += 1;
            if json {
                writeln!(
                    out,
                    "{}",
                    json!({"event": "cleared", "pane_id": pane, "was": status})
                )?;
            } else {
                writeln!(out, "  {pane} is no longer waiting (was {status})")?;
            }
        }
        out.flush()?;
        drop(out);
        if max_events.is_some_and(|max| events >= max) {
            return Ok(0);
        }
        previous = current;
        std::thread::sleep(Duration::from_millis(interval_ms));
    }
}

fn focus(json: bool, target: Option<Target>) -> Result<i32> {
    let target = match target {
        Some(t) => t,
        None => match fetch() {
            Ok(waiting) => match waiting.first() {
                Some(w) => Target::Pane(pane_number(&w.pane_id)),
                None => {
                    eprintln!("crew attention: no agent is waiting for you");
                    return Ok(1);
                }
            },
            Err(error) => return Ok(print_api_error(&error, json, "attention")),
        },
    };
    match crate::client::request(Request::AgentFocus { target }) {
        Ok(crate::api::Reply::Json(value)) => {
            if json {
                print_result(value);
            } else {
                println!(
                    "focused {}",
                    value["agent"]["pane_id"].as_str().unwrap_or("the pane")
                );
            }
            Ok(0)
        }
        Ok(crate::api::Reply::Text(text)) => {
            print!("{text}");
            Ok(0)
        }
        Err(error) => Ok(print_api_error(&error, json, "attention")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_modes_and_rejects_conflicts() {
        assert_eq!(parse(&[]).unwrap(), Mode::List { check: false });
        assert_eq!(
            parse(&args(&["--check"])).unwrap(),
            Mode::List { check: true }
        );
        assert_eq!(
            parse(&args(&[
                "--watch",
                "--bell",
                "--interval-ms",
                "5",
                "--max-events",
                "2"
            ]))
            .unwrap(),
            Mode::Watch {
                bell: true,
                interval_ms: MIN_INTERVAL_MS,
                max_events: Some(2)
            }
        );
        assert_eq!(
            parse(&args(&["focus", "p3"])).unwrap(),
            Mode::Focus(Some(Target::Pane(3)))
        );
        assert_eq!(parse(&args(&["focus"])).unwrap(), Mode::Focus(None));
        assert!(parse(&args(&["--bell"])).is_err());
        assert!(parse(&args(&["--watch", "--check"])).is_err());
        assert!(parse(&args(&["--interval-ms", "x", "--watch"])).is_err());
        assert!(parse(&args(&["focus", "p1", "p2"])).is_err());
        assert!(parse(&args(&["nope"])).is_err());
    }

    #[test]
    fn collects_blocked_before_done_and_skips_busy_agents() {
        let list = json!({"agents": [
            {"pane_id": "p7", "status": "done", "session": "main", "window_name": "w",
             "agent": {"agent": "codex", "name": null, "message": null}, "focused": false},
            {"pane_id": "p2", "status": "working", "session": "main", "window_name": "w",
             "agent": {"agent": "claude"}},
            {"pane_id": "p9", "status": "blocked", "session": "api", "window_name": "tests",
             "label": "review", "agent": null, "detected_agent": {"agent": "agy"}},
            {"pane_id": "p4", "status": "blocked", "session": "main", "window_name": "w",
             "agent": {"agent": "claude", "name": "lead", "message": "Allow edit?"}}
        ]});
        let found = collect(&list);
        let order: Vec<_> = found.iter().map(|w| w.pane_id.as_str()).collect();
        assert_eq!(order, ["p4", "p9", "p7"]);
        assert_eq!(found[0].agent, "lead");
        assert!(found[0].text().contains("needs your reply"));
        assert!(found[0].text().ends_with(": Allow edit?"));
        assert_eq!(found[1].agent, "agy");
        assert_eq!(found[1].place, "api / tests / review");
        assert!(found[2].text().contains("finished"));
    }
}
