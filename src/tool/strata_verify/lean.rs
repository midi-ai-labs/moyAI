use std::path::Path;
use std::process::Stdio;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

pub(super) const PRELUDE: &str = include_str!("Replay.lean");
pub(super) const TRAILER: &str = "\ntheorem replayFinished : True := True.intro\n#eval Lean.versionString\n#eval Lean.githash\n#check replayFinished\n";
static LANE: Semaphore = Semaphore::const_new(1);

pub(super) fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub(super) async fn check(runtime: Option<&Path>, fragment: &str) -> Value {
    let input = [PRELUDE, fragment, TRAILER].concat();
    let hash = digest(&input);
    let Some(exe) = runtime else {
        return json!({"status":"not_run","reason":"offline_runtime_unavailable","certificate_sha256":hash});
    };
    let _lane = LANE.acquire().await.expect("open Lean replay lane");
    let mut command = Command::new(exe);
    command
        .current_dir(exe.parent().expect("absolute checker path"))
        .env_clear()
        .args([
            "-t",
            "0",
            "-j",
            "1",
            "-M",
            "768",
            "-T",
            "2000000",
            "-DwarningAsError=true",
            "--stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // In particular do not inherit a provider credential, LEAN_PATH, a project
    // toolchain override, or a search path containing the reviewed workspace.
    for name in ["SystemRoot", "WINDIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            return json!({"status":"not_run","reason":"offline_runtime_start_failed","error":e.to_string(),"certificate_sha256":hash});
        }
    };
    let mut stdin = child.stdin.take().expect("configured piped stdin");
    let (sent, done) = tokio::join!(
        async {
            let sent = stdin.write_all(input.as_bytes()).await;
            drop(stdin);
            sent
        },
        child.wait_with_output()
    );
    match done {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let mut identity = stdout
                .lines()
                .filter_map(|line| serde_json::from_str::<String>(line.trim()).ok());
            let version = identity.next();
            let revision = identity.next();
            if sent.is_ok()
                && out.status.success()
                && version.as_deref() == Some(crate::runtime::lean::VERSION)
                && revision.as_deref() == Some(crate::runtime::lean::REVISION)
                && stdout
                    .lines()
                    .any(|line| line.trim() == "replayFinished : True")
            {
                let declarations: Vec<_> = fragment
                    .lines()
                    .filter_map(|line| {
                        let declaration = line
                            .strip_prefix("theorem ")?
                            .strip_suffix(" := by decide")?;
                        let (name, statement) = declaration.split_once(" : ")?;
                        Some(json!({"name":name, "statement":statement}))
                    })
                    .collect();
                json!({"status":"checked","engine":"lean_kernel","version":version,"revision":revision,"certificate_sha256":hash,"declarations":declarations,
                       "subject":"For each checked clause in the lowered Boolean model, possible(..., value) = true means the clause can have that truth value, and = false rules it out. Witnesses replay clause outcomes. An equality alone does not establish which values its operands can take."})
            } else {
                let diagnostic = format!("{}{}", stdout, String::from_utf8_lossy(&out.stderr));
                json!({"status":"not_established","reason":"certificate_not_accepted","exit":out.status.code(),
                       "diagnostic":diagnostic.chars().take(600).collect::<String>(),"certificate_sha256":hash})
            }
        }
        Err(e) => {
            json!({"status":"not_established","reason":"checker_io","error":e.to_string(),"certificate_sha256":hash})
        }
    }
}
