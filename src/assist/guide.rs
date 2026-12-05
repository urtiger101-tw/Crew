//! `crew guide`: a short, copyable contract for a terminal agent running inside Crew.
//! The status hooks shown are Crew's generic `integration report` contract; they are
//! examples for each product's own hook or notify mechanism, not installed automatically.
use super::{print_result, take_json, wants_help};
use anyhow::Result;
use serde_json::json;

pub const HELP: &str = "crew guide [AGENT] [--json]
  Print how a terminal agent should use Crew: report when it waits for the user, read
  pasted images and text, and find other agents. AGENT is claude, codex, agy, sigma,
  gemini, opencode or any other name (generic advice). Default: generic advice.";

/// (purpose, command) pairs every agent can run.
const STEPS: &[(&str, &str)] = &[
    (
        "Before you ask the user a question or for approval",
        "crew integration report {agent} blocked --source {agent} --message \"<short question>\"",
    ),
    (
        "When you resume work after the answer",
        "crew integration report {agent} working --source {agent}",
    ),
    (
        "When the task is finished",
        "crew integration report {agent} done --source {agent}",
    ),
    (
        "Newest image or file the user pasted for you (open this path)",
        "crew clip path last",
    ),
    (
        "Everything the user pasted, as JSON",
        "crew clip list --json",
    ),
    ("Read one pasted text or path", "crew clip show c3"),
    (
        "Which agents wait for the user right now",
        "crew attention --json",
    ),
    ("Other agents and their panes", "crew agent list"),
    ("Check this environment", "crew doctor agents"),
];

/// Hook wiring per product: (agent, explanation). Unknown agents get the generic advice.
fn hook_note(agent: &str) -> &'static str {
    match agent {
        "claude" => {
            "Claude Code hooks (settings.json \"hooks\"): run the blocked report from a \
             Notification hook, working from UserPromptSubmit and done from Stop. Each hook is \
             {\"type\": \"command\", \"command\": \"crew integration report claude ...\"}."
        }
        "codex" => {
            "Codex `notify` appends a JSON argument, so point it at a small script that ignores \
             that argument and runs the done report. For live progress text in the pane title \
             see `crew integration codex-progress --help`. Report blocked yourself before asking."
        }
        "agy" | "sigma" => {
            "No hook format is assumed for this agent. Put the three report commands in its \
             instructions (AGENTS.md or system prompt) so the agent runs them itself."
        }
        _ => {
            "Use the agent's own hook or notify feature if it has one; otherwise put the report \
             commands in its instructions so it runs them itself."
        }
    }
}

/// CLI entry point; `args` follow the `guide` word.
pub fn run(args: &[String]) -> Result<i32> {
    if wants_help(args) {
        println!("{HELP}");
        return Ok(0);
    }
    let (json, rest) = match take_json(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("crew guide: {e}");
            return Ok(2);
        }
    };
    let lowered = rest.first().map(|n| n.to_ascii_lowercase());
    let agent = match (rest.len(), lowered) {
        (0, _) => "agent".to_string(),
        (1, Some(name)) if crate::api::is_agent_name(&name) => name,
        _ => {
            eprintln!(
                "crew guide: usage: {}",
                HELP.lines().next().unwrap_or_default()
            );
            return Ok(2);
        }
    };
    let pane = super::current_pane().map(crate::api::pane_id_str);
    let steps: Vec<(&str, String)> = STEPS
        .iter()
        .map(|(purpose, command)| (*purpose, command.replace("{agent}", &agent)))
        .collect();
    if json {
        print_result(json!({
            "agent": agent,
            "pane_id": pane,
            "inside_crew_pane": pane.is_some(),
            "steps": steps.iter().map(|(p, c)| json!({"purpose": p, "command": c})).collect::<Vec<_>>(),
            "hooks": hook_note(&agent),
            "blocked_means": "the user sees the pane in `crew attention`, the status bar and prefix + Tab",
        }));
        return Ok(0);
    }
    println!("Crew guide for `{agent}`");
    match &pane {
        Some(p) => println!("You run inside Crew pane {p}; reports target it automatically."),
        None => println!(
            "Not inside a Crew pane (CREW_PANE_ID unset): add --pane pN to reports, \
             or start the agent inside `crew`."
        ),
    }
    for (purpose, command) in &steps {
        println!("\n  # {purpose}\n  {command}");
    }
    println!("\nHooks: {}", hook_note(&agent));
    println!(
        "Blocked agents show up in `crew attention`, the status bar and prefix + Tab, so the \
         user knows which window needs a reply."
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_step_names_a_routable_command() {
        for (_, command) in STEPS {
            let word = command.split_whitespace().nth(1).unwrap();
            assert!(
                crate::suggest::COMMANDS.contains(&word),
                "{word} is not a crew command"
            );
        }
    }

    #[test]
    fn known_agents_get_specific_hook_notes() {
        assert!(hook_note("claude").contains("Notification"));
        assert!(hook_note("codex").contains("notify"));
        assert!(hook_note("sigma").contains("instructions"));
        assert_eq!(hook_note("other"), hook_note("anything"));
    }
}
