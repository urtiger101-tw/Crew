//! Agent assist: commands that terminal agents (claude, codex, agy, sigma, ...) and their
//! users call directly. `clip` keeps pasted image paths and copied text, `attention` shows
//! which pane's agent waits for the user, `guide` explains the contract to an agent and
//! `doctor agents` checks the agent environment. All of them print `{"result": ...}` with
//! `--json` and use exit code 2 for usage errors.
pub(crate) mod attention;
pub(crate) mod clip;
pub(crate) mod doctor;
pub(crate) mod guide;

pub const HELP: &str = "AGENT ASSIST (claude, codex, agy, sigma and other terminal agents):
  crew guide [AGENT] [--json]          how an agent reports status, reads clips, asks for you
  crew doctor agents [--json]          check agent CLIs, crew on PATH, pane, daemon, clip store
  crew clip add|list|show|path|paste|rm  keep pasted image paths and copied text
  crew attention [--json|--watch|--check]  which pane's agent waits for your reply
  crew attention focus [pN|NAME]       jump to that pane (default: first one waiting)
Run `crew clip --help`, `crew attention --help` or `crew guide --help` for details.";

/// Removes every `--json` and reports whether one was present; a repeat is a usage error.
pub(crate) fn take_json(args: &[String]) -> Result<(bool, Vec<String>), String> {
    let count = args.iter().filter(|a| *a == "--json").count();
    if count > 1 {
        return Err("--json given more than once".into());
    }
    let rest = args.iter().filter(|a| *a != "--json").cloned().collect();
    Ok((count == 1, rest))
}

pub(crate) fn wants_help(args: &[String]) -> bool {
    args.iter()
        .any(|a| matches!(a.as_str(), "--help" | "-h" | "help"))
}

/// The pane this process runs in, from `CREW_PANE_ID`.
pub(crate) fn current_pane() -> Option<usize> {
    crate::brand::env_var("PANE_ID")
        .ok()
        .and_then(|v| crate::api::parse_pane_id(&v))
}

pub(crate) fn print_result(value: serde_json::Value) {
    println!("{}", serde_json::json!({ "result": value }));
}

/// API failures keep the JSON error contract on stderr (exit 1).
pub(crate) fn print_api_error(error: &crate::api::ApiError, json: bool, group: &str) -> i32 {
    if json {
        eprintln!("{}", serde_json::json!({ "error": error }));
    } else {
        eprintln!("crew {group}: {}", error.message);
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn take_json_strips_one_flag_and_rejects_repeats() {
        assert_eq!(
            take_json(&args(&["list", "--json"])).unwrap(),
            (true, args(&["list"]))
        );
        assert_eq!(
            take_json(&args(&["list"])).unwrap(),
            (false, args(&["list"]))
        );
        assert!(take_json(&args(&["--json", "--json"])).is_err());
    }
}
