use serde_json::Value;
use std::{fs, path::Path, process::Command};

fn run(file: &Path, names: &[&str]) -> (bool, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_moyai-lean-check"))
        .arg(file)
        .args(names)
        .output()
        .unwrap();
    (
        out.status.success(),
        serde_json::from_slice(&out.stdout).unwrap(),
    )
}

#[test]
fn only_named_local_theorems_and_their_actual_assumptions_are_reported() {
    let case = tempfile::tempdir().unwrap();
    let file = case.path().join("My review.lean");
    fs::write(&file, "namespace Study\naxiom premise : False\ntheorem needsIt : False := premise\ntheorem ok (a : Nat) (_h : a > 0) : a = a := rfl\ntheorem pending : True := by sorry\ndef value := 1\nend Study\n").unwrap();
    let names = [
        "Study.ok",
        "Study.needsIt",
        "Study.pending",
        "Study.value",
        "True.intro",
        "Study.absent",
    ];
    let (ok, result) = run(&file, &names);
    assert!(!ok);
    let available = Path::new(env!("CARGO_BIN_EXE_moyai-lean-check"))
        .parent()
        .unwrap()
        .join("lean/bin")
        .join(format!("lean{}", std::env::consts::EXE_SUFFIX))
        .is_file();
    if !available {
        assert_eq!(result["reason"], "offline_runtime_unavailable");
        return;
    }
    let rows = result["claims"].as_array().unwrap();
    let states: Vec<_> = rows.iter().map(|r| r["status"].as_str().unwrap()).collect();
    assert_eq!(
        states,
        [
            "checked",
            "additional_axioms",
            "placeholder",
            "not_a_theorem",
            "imported_declaration",
            "missing"
        ]
    );
    assert!(rows[0]["statement"].as_str().unwrap().contains("∀"));
    assert_eq!(rows[0]["premises"], serde_json::json!(["a > 0"]));
    assert_eq!(rows[0]["axioms"], serde_json::json!([]));
    assert_eq!(rows[1]["axioms"][0], "Study.premise");
    assert_eq!(result["implementation"], "not_checked");
    let (ok, only_valid) = run(&file, &["Study.ok"]);
    assert!(ok, "{only_valid}");
    assert_eq!(only_valid["sha256"], result["sha256"]);
    fs::write(&file, "theorem wrong : 1 = 2 := rfl\n").unwrap();
    let (ok, broken) = run(&file, &["wrong"]);
    assert!(!ok);
    assert_eq!(broken["reason"], "source_not_accepted");
    assert_ne!(broken["sha256"], result["sha256"]);
    assert_eq!(broken["claims"].as_array().unwrap().len(), 0);
}
