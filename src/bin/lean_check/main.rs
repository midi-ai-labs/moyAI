use clap::Parser;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

#[derive(Parser)]
#[command(
    about = "Check named theorems in an offline Lean source file and report their types and axioms"
)]
struct Args {
    file: PathBuf,
    #[arg(required = true, num_args = 1.., value_name = "THEOREM")]
    names: Vec<String>,
}

fn invoke(
    exe: &Path,
    dir: &Path,
    search: &std::ffi::OsStr,
    args: &[&str],
) -> io::Result<(bool, String)> {
    let mut log = tempfile::tempfile_in(dir)?;
    let mut command = Command::new(exe);
    command
        .current_dir(dir)
        .env_clear()
        .env("LEAN_PATH", search);
    for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let status = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log.try_clone()?))
        .status()?;
    let size = log.metadata()?.len();
    log.rewind()?;
    let mut bytes = Vec::new();
    let count = Read::by_ref(&mut log).take(12288).read_to_end(&mut bytes)?;
    let mut diagnostic = String::from_utf8_lossy(&bytes).into_owned();
    if size > count as u64 {
        diagnostic.push_str("\n[diagnostic truncated]");
    }
    Ok((status.success(), diagnostic))
}

fn check(args: &Args) -> Result<(bool, Value), Box<dyn std::error::Error>> {
    let source = fs::canonicalize(&args.file)?;
    if source.extension().and_then(|e| e.to_str()) != Some("lean") {
        return Err("expected a .lean source file".into());
    }
    let text = fs::read(&source)?;
    let mut report = json!({"source": args.file, "sha256": format!("{:x}", Sha256::digest(&text)),
        "requested": args.names, "status": "not_checked", "claims": [], "implementation": "not_checked"});
    let runtime = moyai::runtime::lean::bundled_runtime();
    let Some(exe) = runtime.as_deref() else {
        report["reason"] = json!("offline_runtime_unavailable");
        return Ok((false, report));
    };
    let scratch = tempfile::tempdir()?;
    let dir = scratch.path();
    let search = std::env::join_paths([dir, source.parent().ok_or("source has no parent")?])?;
    let (ok, version) = invoke(exe, dir, &search, &["--version"])?;
    if !ok
        || !version.contains(&format!("version {},", moyai::runtime::lean::VERSION))
        || !version.contains(moyai::runtime::lean::REVISION)
    {
        report["reason"] = json!("runtime_identity_mismatch");
        report["diagnostic"] = json!(version);
        return Ok((false, report));
    }
    report["compiler"] = json!(version.trim());
    fs::write(dir.join("FreSubject.lean"), &text)?;
    report["compiler_input"] =
        json!({"file":"FreSubject.lean","content":"verbatim_source_snapshot"});
    let (ok, diagnostic) = invoke(
        exe,
        dir,
        &search,
        &[
            "-t",
            "0",
            "-j",
            "1",
            "-M",
            "2048",
            "-o",
            "FreSubject.olean",
            "FreSubject.lean",
        ],
    )?;
    if !diagnostic.is_empty() {
        report["diagnostic"] = json!(diagnostic);
    }
    if !ok {
        report["reason"] = json!("source_not_accepted");
        return Ok((false, report));
    }
    fs::write(dir.join("requests.json"), serde_json::to_vec(&args.names)?)?;
    fs::write(dir.join("Inspect.lean"), include_bytes!("Inspect.lean"))?;
    let (ok, diagnostic) = invoke(
        exe,
        dir,
        &search,
        &["-t", "0", "-j", "1", "-M", "2048", "Inspect.lean"],
    )?;
    if !ok {
        report["reason"] = json!("declaration_query_failed");
        report["query_diagnostic"] = json!(diagnostic);
        return Ok((false, report));
    }
    let claims: Vec<Value> = serde_json::from_slice(&fs::read(dir.join("claims.json"))?)?;
    if claims.len() != args.names.len()
        || !claims
            .iter()
            .zip(&args.names)
            .all(|(r, n)| r["name"].as_str() == Some(n))
    {
        return Err("incomplete declaration query".into());
    }
    let accepted = claims.iter().all(|c| c["status"] == "checked");
    report["status"] = json!(if accepted { "checked" } else { "see_claims" });
    report["claims"] = json!(claims);
    Ok((accepted, report))
}

fn main() -> ExitCode {
    let args = Args::parse();
    match check(&args) {
        Ok((ok, report)) => {
            println!("{report}");
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(error) => {
            println!(
                "{}",
                json!({"status":"not_checked","reason":error.to_string()})
            );
            ExitCode::from(2)
        }
    }
}
