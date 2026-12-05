//! Verify graceful stop against a daemon owned by the test and its private state path.
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct TestDaemon {
    root: PathBuf,
    socket: String,
    child: Option<Child>,
}

impl TestDaemon {
    fn start() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let suffix = format!("{}-{stamp}", std::process::id());
        let root = std::env::temp_dir().join(format!("crew-stop-{suffix}"));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("layout"), "obstructed state directory").unwrap();
        let shell = if cfg!(windows) {
            "cmd.exe /d /q"
        } else {
            "/bin/sh"
        };
        fs::write(
            root.join("config.toml"),
            format!(
                "persist = true\npane_utf8 = false\nagent_detection = false\nshell = '{shell}'\n"
            ),
        )
        .unwrap();
        let mut daemon = Self {
            root,
            socket: format!("crew-stop-{suffix}.sock"),
            child: None,
        };
        daemon.child = Some(daemon.command().arg("__server").spawn().unwrap());

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let probe = daemon
                .command()
                .args(["doctor", "--json"])
                .output()
                .unwrap();
            if probe.status.success() {
                let reply: Value = serde_json::from_slice(&probe.stdout).unwrap();
                assert_eq!(reply["result"]["pid"], daemon.child.as_ref().unwrap().id());
                return daemon;
            }
            assert!(Instant::now() < deadline, "private daemon did not start");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_crew"));
        command
            .current_dir(&self.root)
            .env("CREW_SOCKET", &self.socket)
            .env("CREW_STATE", self.root.join("layout/state.json"))
            .env("CREW_CONFIG", self.root.join("config.toml"))
            .env("CREW_INBOX_STORE", self.root.join("inbox.json"))
            .env("CREW_PLUGIN_HOME", self.root.join("plugins"))
            .env("CREW_LOG", self.root.join("daemon.log"))
            .env("CREW_LANG", "en")
            .env_remove("CREW")
            .env_remove("CREW_PANE_ID")
            .env_remove("CREW_SERVER_PID")
            .stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        command
    }

    fn run(&self, args: &[&str]) -> Value {
        let output = self.command().args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if child.try_wait().ok().flatten().is_none() {
                let _ = self.command().arg("kill-server").output();
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        if std::thread::panicking() {
            eprintln!("preserved persistence test logs at {}", self.root.display());
        } else {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

#[test]
fn server_stop_keeps_the_same_pane_when_the_snapshot_cannot_be_saved() {
    let mut daemon = TestDaemon::start();
    daemon.run(&[
        "workspace",
        "create",
        "retained",
        "--cwd",
        daemon.root.to_str().unwrap(),
    ]);
    let before = daemon.run(&["pane", "list"]);
    let pane = &before["panes"][0];
    assert!(pane["root_process_id"].as_u64().unwrap() > 0);
    let stop = daemon.command().args(["server", "stop"]).output().unwrap();
    assert!(
        !stop.status.success(),
        "server stop succeeded with an unwritable snapshot path"
    );
    let failure: Value = serde_json::from_slice(&stop.stderr).unwrap();
    assert_eq!(failure["error"]["code"], "internal");
    assert!(
        failure["error"]["message"]
            .as_str()
            .unwrap()
            .contains("state.json")
    );
    let after = daemon.run(&["pane", "list"]);
    assert_eq!(after["panes"][0]["pane_id"], pane["pane_id"]);
    assert_eq!(
        after["panes"][0]["root_process_id"],
        pane["root_process_id"]
    );

    let layout = daemon.root.join("layout");
    assert_eq!(
        fs::read_to_string(&layout).unwrap(),
        "obstructed state directory"
    );
    fs::remove_file(&layout).unwrap();
    assert_eq!(daemon.run(&["server", "stop"])["stopped"], true);
    let child = daemon.child.as_mut().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "private daemon did not stop");
        std::thread::sleep(Duration::from_millis(25));
    }
    let snap: Value =
        serde_json::from_slice(&fs::read(layout.join("state.json")).unwrap()).unwrap();
    assert_eq!(snap["sessions"][0]["name"], "retained");
}
