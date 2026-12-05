//! Agent assist commands through the real binary: clip store, guide, doctor agents and
//! attention, offline and against an isolated daemon. Every run uses its own socket,
//! clip store and config, and the daemon is stopped on drop.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

struct Case {
    root: PathBuf,
    socket: String,
    path: Option<std::ffi::OsString>,
}

impl Case {
    fn new(label: &str) -> Self {
        let suffix = format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(format!("crew-assist-{label}-{suffix}"));
        fs::create_dir_all(&root).unwrap();
        let shell = if cfg!(windows) {
            format!(
                "'{}' -NoLogo -NoProfile",
                PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                    .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
                    .display()
            )
        } else {
            "'/bin/sh'".into()
        };
        fs::write(
            root.join("config.toml"),
            format!("persist = false\nshell = {}\n", json!(shell)),
        )
        .unwrap();
        Self {
            root,
            socket: format!("crew-assist-{label}-{suffix}.sock"),
            path: None,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_crew"));
        for (key, _) in std::env::vars_os() {
            let upper = key.to_string_lossy().to_ascii_uppercase();
            if upper.starts_with("CREW_")
                || upper.starts_with("TMUXLIKE")
                || matches!(upper.as_str(), "CREW" | "LC_ALL" | "LC_MESSAGES" | "LANG")
            {
                command.env_remove(key);
            }
        }
        command
            .args(args)
            .current_dir(&self.root)
            .env("CREW_SOCKET", &self.socket)
            .env("CREW_CONFIG", self.root.join("config.toml"))
            .env("CREW_STATE", self.root.join("state.json"))
            .env("CREW_PLUGIN_HOME", self.root.join("plugins"))
            .env("CREW_LOG", self.root.join("server.log"))
            .env("CREW_CLIP_HOME", self.root.join("clips"))
            .env("CREW_LANG", "en");
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        command
    }

    fn output(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.output(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let text = self.ok(args);
        serde_json::from_str::<Value>(&text).unwrap_or_else(|e| panic!("{e}: {text}"))["result"]
            .clone()
    }

    fn code(&self, args: &[&str]) -> i32 {
        self.output(args).status.code().unwrap()
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        // Cannot start a daemon; it always names this case's unique socket.
        let _ = self.output(&["server", "stop"]);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write(path: &Path, bytes: &[u8]) -> String {
    fs::write(path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn clip_store_round_trip_without_a_daemon() {
    let case = Case::new("clip");
    let image = write(&case.root.join("shot one.png"), b"png");
    let notes = write(&case.root.join("notes.txt"), b"notes");

    // A pasted "Copy as path" line keeps its quotes; two paths arrive on separate lines.
    let pasted = format!("\"{image}\"\n{notes}");
    let added = case.json(&["clip", "add", &pasted, "--json"]);
    let added = added["added"].as_array().unwrap();
    assert_eq!(added.len(), 2);
    assert_eq!(added[0]["kind"], "image");
    assert_eq!(added[1]["kind"], "file");
    assert_eq!(added[0]["exists"], true);

    case.ok(&["clip", "add", "--text", "please review", "--label", "ask"]);
    let list = case.json(&["clip", "list", "--json"]);
    assert_eq!(list["entries"].as_array().unwrap().len(), 3);
    let images = case.json(&["clip", "list", "--kind", "image", "--json"]);
    assert_eq!(images["entries"].as_array().unwrap().len(), 1);

    assert_eq!(case.ok(&["clip", "path", "c1"]).trim(), image);
    assert_eq!(case.ok(&["clip", "show", "last"]), "please review");
    assert_eq!(
        case.ok(&["clip", "path", "last"]).trim(),
        notes,
        "last skips text entries"
    );
    assert_eq!(case.code(&["clip", "path", "c3"]), 2, "text has no path");
    assert_eq!(
        case.code(&["clip", "show", "c99"]),
        1,
        "a missing clip is not a usage error"
    );
    assert_eq!(case.code(&["clip", "add", "missing.png"]), 1);
    assert_eq!(case.code(&["clip", "frobnicate"]), 2);

    // --copy survives deletion of the original and is removed with its entry.
    let copied = case.json(&["clip", "add", &image, "--copy", "--json"]);
    let copy_path = PathBuf::from(copied["added"][0]["path"].as_str().unwrap());
    assert!(copy_path.starts_with(case.root.join("clips")));
    let removed = case.json(&["clip", "rm", "c4", "--json"]);
    assert_eq!(removed["removed"], json!(["c4"]));
    assert!(!copy_path.exists());
    assert!(Path::new(&image).exists(), "originals are never deleted");

    assert_eq!(
        case.code(&["clip", "rm", "c1", "c42"]),
        1,
        "unknown id removes nothing"
    );
    assert_eq!(
        case.json(&["clip", "list", "--json"])["entries"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    case.ok(&["clip", "rm", "--all"]);
    assert!(case.ok(&["clip", "list"]).contains("no clips yet"));
}

#[test]
fn guide_doctor_and_help_work_for_agents() {
    let mut case = Case::new("doctor");
    let bin = case.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let fake = bin.join(if cfg!(windows) { "sigma.exe" } else { "sigma" });
    write(&fake, b"");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    }
    case.path = Some(bin.into_os_string());

    let out = case.output(&["doctor", "agents", "--json"]);
    assert_eq!(out.status.code(), Some(1), "no daemon and no crew on PATH");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let agents = report["result"]["agents"].as_array().unwrap();
    let sigma = agents.iter().find(|a| a["agent"] == "sigma").unwrap();
    assert_eq!(sigma["found"], true);
    assert!(agents.iter().any(|a| a["agent"] == "agy"));
    let checks = report["result"]["checks"].as_array().unwrap();
    let daemon = checks.iter().find(|c| c["check"] == "daemon").unwrap();
    assert_eq!(daemon["ok"], false);
    assert!(daemon["hint"].is_string());
    assert_eq!(
        case.code(&["pane", "list"]),
        1,
        "doctor agents must not start a daemon"
    );

    let guide = case.json(&["guide", "Sigma", "--json"]);
    assert_eq!(guide["agent"], "sigma");
    let steps = guide["steps"].as_array().unwrap();
    assert!(steps.iter().any(|s| {
        s["command"]
            .as_str()
            .unwrap()
            .starts_with("crew integration report sigma blocked")
    }));
    assert_eq!(case.code(&["guide", "a", "b"]), 2);

    let help = case.ok(&["--help"]);
    for word in [
        "crew clip",
        "crew attention",
        "crew guide",
        "crew doctor agents",
    ] {
        assert!(help.contains(word), "help lacks {word}");
    }
    assert!(case.ok(&["attention", "--help"]).contains("--watch"));
}

#[test]
fn attention_lists_blocked_agents_and_paste_reaches_the_pane() {
    let case = Case::new("attention");
    let out = case.output(&["attention", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(error["error"]["code"], "server_not_running");

    case.json(&["workspace", "create", "assist"]);
    let panes = case.json(&["pane", "list"]);
    let pane = panes["panes"][0]["pane_id"].as_str().unwrap().to_string();
    assert!(case.ok(&["attention"]).contains("no agent is waiting"));
    assert_eq!(case.code(&["attention", "focus"]), 1);

    case.json(&[
        "pane",
        "report-agent",
        &pane,
        "--source",
        "fixture.assist",
        "--agent",
        "sigma",
        "--state",
        "blocked",
        "--message",
        "Approve the plan?",
    ]);
    let listed = case.json(&["attention", "--json"]);
    assert_eq!(listed["blocked"], 1);
    assert_eq!(listed["agents"][0]["pane_id"], pane.as_str());
    assert_eq!(listed["agents"][0]["agent"], "sigma");
    assert_eq!(listed["agents"][0]["message"], "Approve the plan?");
    assert_eq!(case.code(&["attention", "--check"]), 3);
    let human = case.ok(&["attention"]);
    let first = human.lines().next().unwrap();
    assert!(first.contains("needs your reply"), "{human}");
    assert!(first.ends_with(": Approve the plan?"), "{human}");

    let watched = case.ok(&["attention", "--watch", "--max-events", "1", "--json"]);
    let event: Value = serde_json::from_str(watched.lines().next().unwrap()).unwrap();
    assert_eq!(event["event"], "waiting");
    assert_eq!(event["agent"]["pane_id"], pane.as_str());

    let focused = case.json(&["attention", "focus", "--json"]);
    assert_eq!(focused["agent"]["pane_id"], pane.as_str());

    case.ok(&["clip", "add", "--text", "crewclipmarker"]);
    let pasted = case.json(&["clip", "paste", "last", "--pane", &pane, "--json"]);
    assert_eq!(pasted["pasted"], "c1");
    case.json(&[
        "pane",
        "wait-output",
        &pane,
        "--match",
        "crewclipmarker",
        "--timeout",
        "15000",
    ]);
    assert_eq!(
        case.code(&["clip", "paste", "last"]),
        2,
        "no pane outside Crew"
    );

    // A plain shell never enables bracketed paste: multi-line text must not run as Enter.
    // (The bracketed path is covered by `pane_paste_brackets_multiline_text_without_enter`.)
    case.ok(&[
        "clip",
        "add",
        "--text",
        "echo crewlineone\necho crewlinetwo",
    ]);
    let refused = case.output(&["clip", "paste", "last", "--pane", &pane, "--json"]);
    assert_eq!(refused.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(error["error"]["code"], "invalid_argument");
    std::thread::sleep(std::time::Duration::from_millis(300));
    let screen = case.ok(&["pane", "read", &pane]);
    assert!(
        !screen.contains("crewlinetwo"),
        "refused text reached the pane"
    );
    assert_eq!(case.code(&["attention", "--watch", "--bell", "--json"]), 2);
}
