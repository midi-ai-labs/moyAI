//! Only fixed programs and numeric parameters can cross the verifier boundary.
//! The optional runtime is supplied beside the application, never by the project.
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Procedure {
    PerRow,
    BySite,
}

fn run(lean: bool, input: &str) -> Result<String, String> {
    let app = std::env::current_exe().map_err(|e| e.to_string())?;
    let root = app
        .parent()
        .ok_or("アプリの場所を確認できません。")?
        .join("fre");
    let relative = if lean { "lean/bin/lean.exe" } else { "z3.exe" };
    let binary = root.join(relative);
    let label = if lean { "Lean/LHL" } else { "Z3" };
    let missing = || format!("{label} のオフライン検証用資材が見つかりません。取得は行いません。");
    if !binary.is_file() || (lean && !root.join("lib/Dispatch.olean").is_file()) {
        return Err(missing());
    }
    let mut command = Command::new(&binary);
    command.current_dir(&root).env_clear();
    for k in ["SystemRoot", "WINDIR"] {
        if let Some(v) = std::env::var_os(k) {
            command.env(k, v);
        }
    }
    if lean {
        command
            .env("LEAN_PATH", root.join("lib"))
            .args(["--stdin", "-j1", "-T", "1000000", "-M", "1536"]);
    } else {
        command.args(["-in", "-smt2", "-T:6"]);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{label} 起動失敗: {e}"))?;
    let write = child
        .stdin
        .take()
        .ok_or("検証器の標準入力を開けません。")?
        .write_all(input.as_bytes());
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if write.is_err() || !output.status.success() || !output.stderr.is_empty() {
        return Err(format!(
            "{label} の実行失敗（{}）。業務上の反例とは判定できません。",
            output.status
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| format!("{label}の出力が不正です。"))
}

pub(super) fn solve(input: &str) -> Result<String, String> {
    run(false, input)
}

fn audit(output: &str, names: &[&str]) -> Result<(), String> {
    if output.contains("sorryAx")
        || output.contains("warning:")
        || output.contains("error:")
        || names
            .iter()
            .any(|name| !output.contains(&format!("'{name}' depends on axioms:")))
    {
        return Err("検証対象の定理または公理を確認できません。".into());
    }
    Ok(())
}

pub(super) fn refinement([req, design, code]: [u8; 3]) -> Result<Value, String> {
    let mut script = String::from(include_str!("../../../assets/fre/Delivery.lean"));
    script.push_str("\nopen Delivery\n");
    let mut reports = Vec::new();
    for (name, source) in [("design", design), ("implementation", code)] {
        let (negation, proof, status) = if source <= req {
            ("", "transfer (by decide)", "証明済み")
        } else {
            (
                "¬ ",
                "fails (by decide) (by decide) (by decide)",
                "反例あり",
            )
        };
        let proposition =
            format!("{negation}Holds (contract {source} {req}) (program (dispatch grouped))");
        script.push_str(&format!(
            "theorem {name}Check : {proposition} := {proof}\n#print axioms {name}Check\n"
        ));
        reports.push(json!({"source":name,"proposition":proposition,"status":status}));
    }
    script.push_str("#print axioms Dispatch.execution\n");
    let result = run(true, &script)?;
    audit(
        &result,
        &["designCheck", "implementationCheck", "Dispatch.execution"],
    )?;
    Ok(json!({
        "status":"検査完了","checks":reports,"termination":"証明済み",
        "scope":"抽出した配送元上限の下、非負整数の出荷を拠点ごとに1指示にまとめたとき、要件の上限と商品別数量保存が成立するか。1顧客・3拠点・2商品・1指示1便。実装全体の証明ではない。"
    }))
}

pub(super) fn instructions(procedure: Procedure) -> Result<Value, String> {
    let (name, verdict, example) = match procedure {
        Procedure::PerRow => (
            "Dispatch.perRowRejected",
            "反例あり",
            json!({"A":{"X":2,"Y":1},"B":{"X":3},"trips":3}),
        ),
        Procedure::BySite => ("Dispatch.groupedCorrect", "証明済み", Value::Null),
    };
    let script =
        format!("import Dispatch\n#print axioms {name}\n#print axioms Dispatch.execution\n");
    let output = run(true, &script)?;
    audit(&output, &[name, "Dispatch.execution"])?;
    Ok(json!({"status":verdict,"theorem":name,"example":example,
        "scope":"指示生成モデルに限定。顧客1件・3拠点中2拠点まで・各拠点2商品各1行・数量は非負整数。1指示1便とした2便上限と商品別数量の保存。実装との対応は要確認。"}))
}
