use super::{Mode, analyze};
use serde_json::{Value, json};

fn check(source: &str) -> Value {
    analyze(source, Mode::Deductive)
}
fn body(commands: &str) -> String {
    format!("program Core; procedure Probe(x : bool) {{ {commands} }};")
}

#[test]
fn model_verdict_and_checker_status_survive_independently() {
    for (source, status, title, verdict) in [
        (
            body("assert true;"),
            "not_run",
            "Lean 未実行",
            "holds_in_submitted_model",
        ),
        (
            body("assert x;"),
            "checked",
            "Lean 検査完了",
            "obligation_failed",
        ),
        (
            body("assert true;"),
            "not_established",
            "Lean 証明未確定",
            "inconclusive",
        ),
        (
            body("assume false; assert x;"),
            "checked",
            "Lean 検査完了",
            "vacuous",
        ),
    ] {
        let mut report = check(&source);
        let label = super::attach_evidence(&mut report, json!({"status":status}), &source, &[]);
        assert!(label.contains(title), "{label}");
        assert_eq!(report["checker_summary"], label);
        assert_eq!(report["model_outcome"], verdict);
        assert!(report.get("verification").is_none());
        assert_eq!(report["evidence"]["lean"]["status"], status);
        let evidence = super::core_evidence(&report, Default::default()).unwrap();
        assert_eq!(
            serde_json::to_value(&evidence).unwrap()["rust_exhaustive"],
            report["evidence"]["rust_exhaustive"]
        );
        if status == "not_established" {
            assert_eq!(
                evidence.rust_exhaustive,
                Some(crate::tool::verification::RustOutcome::Verified)
            );
        }
        assert_eq!(
            report["evidence"]["implementation_execution"],
            "not_checked"
        );
    }
}

#[test]
fn replay_cost_belongs_to_each_independent_procedure() {
    let inputs = (0..6)
        .map(|i| format!("x{i}:bool"))
        .collect::<Vec<_>>()
        .join(",");
    let procedures = (0..8)
        .map(|i| format!("procedure P{i}({inputs}) {{ assert x0; }};"))
        .collect::<Vec<_>>()
        .join("\n");
    let (report, fragment) = super::prepare(
        &format!("program Core;\n{procedures}"),
        Mode::Deductive,
        &[],
    );
    assert_eq!(report["verification"], "obligation_failed");
    assert!(fragment.unwrap().contains("theorem p7_ob0_false_witness"));
    let expensive = format!(
        "program Core; procedure P({inputs}) {{ {} }};",
        "assert x0; ".repeat(20)
    );
    let (report, fragment) = super::prepare(&expensive, Mode::Deductive, &[]);
    assert_eq!(report["verification"], "obligation_failed");
    assert!(fragment.is_none());
}

#[tokio::test]
async fn strata_verify_partial_records_keep_both_completions_and_replay_them() {
    let source = "program Core; procedure P(present:bool, signed:bool, out result:bool) {
        assume present; assert [valid]: signed; };";
    let records = serde_json::from_value::<Vec<super::Observation>>(json!([
        {"reference":"A","procedure":"P","inputs":{"present":true,"signed":false}},
        {"reference":"B","procedure":"P","inputs":{"present":true,"signed":null}},
        {"reference":"C","procedure":"P","inputs":{"present":false}},
        {"reference":"D","procedure":"P","inputs":{"present":true,"signed":true}}
    ]))
    .unwrap();
    let (report, fragment) = super::prepare(source, Mode::Deductive, &records);
    assert_eq!(report["verification"], "obligation_failed");
    let cases = report["record_checks"].as_array().unwrap();
    let statuses: Vec<_> = cases
        .iter()
        .map(|r| r["obligations"][0]["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        statuses,
        [
            "false_for_all_reaching_cases",
            "undetermined_from_record",
            "no_compatible_reaching_case",
            "holds_for_all_reaching_cases"
        ]
    );
    let uncertain = &cases[1]["obligations"][0];
    assert_eq!(uncertain["true_witness"]["entry signed"], true);
    assert_eq!(uncertain["false_witness"]["entry signed"], false);
    let fragment = fragment.unwrap();
    if let Some(exe) = crate::runtime::lean::bundled_runtime().as_deref() {
        assert_eq!(
            super::lean::check(Some(exe), &fragment).await["status"],
            "checked"
        );
        let claim = "possible p2 3 3 0 false = true";
        assert!(fragment.contains(claim));
        let incorrect = fragment.replace(claim, "possible p2 3 3 0 false = false");
        assert_eq!(
            super::lean::check(Some(exe), &incorrect).await["status"],
            "not_established"
        );
    }
    for row in [
        json!({"reference":"A","procedure":"P","inputs":{"reslt":true}}),
        json!({"reference":"A","procedure":"P","inputs":{"result":false}}),
        json!({"reference":"A","procedure":"Other","inputs":{}}),
    ] {
        let invalid = serde_json::from_value::<Vec<super::Observation>>(json!([row])).unwrap();
        let (failed, replay) = super::prepare(source, Mode::Deductive, &invalid);
        assert_eq!(failed["verification"], "not_checked");
        assert!(replay.is_none());
    }
}

#[tokio::test]
async fn strata_verify_grounding_and_kernel_replay_are_separate() {
    let source = "program Core; procedure T(inout x:bool, b:bool)
      spec { requires [given]: b; ensures [end]: x == old x; } {
        if * { havoc x; assume [hypothesis]: x; }
        assert [test]: x;
      };";
    let (report, replay) = super::prepare(source, Mode::Deductive, &[]);
    assert_eq!(report["verification"], "obligation_failed");
    let p = &report["procedures"][0];
    assert_eq!(p["premises"][0]["clause"], "requires [given]: b;");
    assert_eq!(p["premises"][1]["clause"], "assume [hypothesis]: x;");
    let fragment = replay.unwrap();
    assert!(!fragment.contains("hypothesis"));
    assert_eq!(
        super::lean::check(None, &fragment).await["status"],
        "not_run"
    );
    if let Some(exe) = crate::runtime::lean::bundled_runtime().as_deref() {
        let original = super::lean::check(Some(exe), &fragment).await;
        assert_eq!(original["status"], "checked", "{original}");
        let claim = "possible p0 2 4 0 false = true";
        assert!(fragment.contains(claim));
        let wrong = fragment.replace(claim, "possible p0 2 4 0 false = false");
        let rejected = super::lean::check(Some(exe), &wrong).await;
        assert_eq!(rejected["status"], "not_established", "{rejected}");
    }
}

#[test]
fn reserved_identifiers_are_reported_at_the_offending_token() {
    for (fragment, word) in [
        ("assert [spec]: x;", "spec"),
        ("var requires: bool;", "requires"),
        ("cover [else]: !x;", "else"),
    ] {
        let source = body(fragment);
        let report = check(&source);
        assert_eq!(report["verification"], "not_checked");
        let issue = &report["diagnostic"];
        assert_eq!(issue["kind"], "syntax_error");
        assert_eq!(issue["at"]["column"], source.find(word).unwrap() + 1);
        let message = issue["message"].as_str().unwrap();
        assert!(message.contains("reserved") && message.contains(word));
    }
    assert_eq!(
        check(&body("assert [spec_ok]: x == x;"))["verification"],
        "verified"
    );
}

#[test]
fn strata_verify_parse_feedback_contains_a_working_example() {
    for suffix in ["", "\nprocedure Q() {};"] {
        let r = check(&format!(
            "program Core; procedure P() {{ assert true; }}{suffix}"
        ));
        assert_eq!(r["verification"], "not_checked");
        assert!(r["diagnostic"]["message"].as_str().unwrap().contains("};"));
        let example = r["diagnostic"]["syntax_example"].as_str().unwrap();
        assert_eq!(check(example)["verification"], "obligation_failed");
    }
}

#[test]
fn strata_verify_examples_in_the_user_guide() {
    let mut lines = include_str!("../../../docs/strata-core.md").lines();
    let mut checked = 0;
    while let Some(line) = lines.next() {
        if line.trim() != "```strata" {
            continue;
        }
        let mut source = String::new();
        loop {
            let line = lines.next().expect("unclosed Strata example in the guide");
            if line.trim() == "```" {
                break;
            }
            source.push_str(line);
            source.push('\n');
        }
        let result = check(&source);
        assert_eq!(result["verification"], "verified", "{source}\n{result}");
        checked += 1;
    }
    assert!(
        checked > 0,
        "the guide must contain a checked Strata example"
    );
}

#[test]
fn strata_verify_paths_modes_and_witnesses() {
    let source = body(
        "assert [varies]: x; assert [wrong]: !true; assert [sure]: true; assume false; assert [dead]: false;",
    );
    for (mode, mixed, dead) in [
        (Mode::Deductive, "error", "warning"),
        (Mode::BugFinding, "note", "error"),
        (Mode::BugFindingAssumingCompleteSpec, "error", "error"),
    ] {
        let result = analyze(&source, mode);
        assert_eq!(result["verification"], "obligation_failed");
        let p = &result["procedures"][0];
        assert_eq!(p["choice_order"], json!(["entry x"]));
        let obs = p["obligations"].as_array().unwrap();
        for (i, (sat, neg, severity)) in [
            ("sat", "sat", mixed),
            ("unsat", "sat", "error"),
            ("sat", "unsat", "none"),
            ("unsat", "unsat", dead),
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(
                (
                    &obs[i]["path_and_goal"],
                    &obs[i]["path_and_not_goal"],
                    &obs[i]["severity"]
                ),
                (&json!(sat), &json!(neg), &json!(severity))
            );
        }
        assert_eq!(obs[0]["satisfying_choice_values"], json!([true]));
        assert_eq!(obs[0]["falsifying_choice_values"], json!([false]));
        assert!(obs[3]["falsifying_choice_values"].is_null());
    }
}

#[test]
fn strata_verify_branches_old_and_contracts() {
    let s = "program Core; procedure Flip(inout flag : bool, other : bool, out r : bool)
    spec { requires other; ensures [old_ok]: flag == !old flag; ensures [r_ok]: r == flag; }
    { if (flag) { flag := false; } else { flag := true; } r := flag && other; };";
    let result = check(s);
    assert_eq!(result["verification"], "verified", "{result}");
    assert_eq!(result["procedures"][0]["valuations_checked"], 8);
    assert_eq!(
        result["procedures"][0]["obligations"][1]["outcome"],
        "always_true"
    );
}

#[test]
fn strata_verify_nondeterminism_is_fresh_at_each_site() {
    let result = check(&body(
        "var state : bool := x; if * { havoc state; } else { state := x; } assert [same]: state == x;",
    ));
    let p = &result["procedures"][0];
    assert_eq!(p["valuations_checked"], 8);
    let w = p["obligations"][0]["falsifying_choice_values"]
        .as_array()
        .unwrap();
    assert_eq!(w[1], true);
    assert_ne!(w[0], w[2]);
    let result = check(&body("var y : bool; assume y; havoc y; assert y;"));
    assert_eq!(
        result["procedures"][0]["obligations"][0]["outcome"],
        "mixed"
    );
}

#[test]
fn strata_verify_cover_has_existential_meaning() {
    let result = check(&body("cover [there]: x;"));
    assert_eq!(result["verification"], "verified");
    assert_eq!(
        result["procedures"][0]["obligations"][0]["outcome"],
        "mixed"
    );
    let result = check(&body("assume false; cover [gone]: true;"));
    assert_eq!(result["verification"], "obligation_failed");
    assert_eq!(result["max_severity"], "error");
    assert_eq!(
        check(&body("assume false; assert x;"))["verification"],
        "vacuous"
    );
}

#[test]
fn strata_verify_errors_precede_any_partial_verdict() {
    for (source, parse, kind) in [
        (body("assert x"), "rejected", "syntax_error"),
        (
            body("if (false) { assert missing; }"),
            "accepted",
            "type_error",
        ),
        (body("x := true;"), "accepted", "type_error"),
        (
            body("if (x) { var local : bool; } assert local;"),
            "accepted",
            "type_error",
        ),
        (
            "program Core; procedure P(out answer : bool) spec { requires answer; } {};".into(),
            "accepted",
            "type_error",
        ),
        (
            body("assert x; while (x) { }"),
            "not_established",
            "unsupported",
        ),
        (
            "program Core; procedure P(n : int) { assert true; };".into(),
            "not_established",
            "unsupported",
        ),
    ] {
        let result = check(&source);
        assert_eq!(
            (
                &result["parse"],
                &result["diagnostic"]["kind"],
                &result["verification"]
            ),
            (&json!(parse), &json!(kind), &json!("not_checked")),
            "{result}"
        );
        assert!(result.get("procedures").is_none());
    }
    let result = check("program Core;\r\nprocedure P() {\r\n  assert typo;\r\n};");
    assert_eq!(result["diagnostic"]["at"], json!({"line":3,"column":10}));
}

#[test]
fn strata_verify_limits_are_not_proofs() {
    let args = (0..13)
        .map(|i| format!("v{i}:bool"))
        .collect::<Vec<_>>()
        .join(",");
    let result = check(&format!(
        "program Core; procedure P({args}) {{ assert true; }};"
    ));
    assert_eq!(result["verification"], "not_checked");
    assert_eq!(result["diagnostic"]["kind"], "limit");
    let nested = format!("assert {}x{};", "(".repeat(65), ")".repeat(65));
    assert_eq!(check(&body(&nested))["diagnostic"]["kind"], "limit");
    assert_eq!(
        check(&body(&"assert true;".repeat(33)))["verification"],
        "not_checked"
    );
    assert_eq!(check("program Core;")["verification"], "no_obligations");
}

#[test]
fn strata_verify_labels_positions_and_independent_procedures() {
    let r = check(
        "program Core; procedure A() { assert [mark]: true; assert [mark]: false; }; procedure B() { assume false; assert true; };",
    );
    let a = &r["procedures"][0]["obligations"];
    assert_eq!(a[0]["label"], a[1]["label"]);
    assert_ne!(a[0]["at"], a[1]["at"]);
    assert_eq!(a[1]["outcome"], "always_false");
    assert_eq!(
        r["procedures"][1]["obligations"][0]["outcome"],
        "unreachable"
    );
}

#[test]
fn strata_verify_truth_functions_and_precedence() {
    for (op, expected) in [
        ("&&", [false, false, false, true]),
        ("||", [false, true, true, true]),
        ("==>", [true, false, true, true]),
        ("==", [true, false, false, true]),
        ("!=", [false, true, true, false]),
        ("<==>", [true, false, false, true]),
    ] {
        for (mask, yes) in expected.into_iter().enumerate() {
            let a = mask & 1 != 0;
            let b = mask & 2 != 0;
            let r = check(&format!(
                "program Core; procedure P(a: bool, b: bool) spec {{ requires a == {a}; requires b == {b}; }} {{ assert a {op} b; }};"
            ));
            assert_eq!(
                r["procedures"][0]["obligations"][0]["outcome"],
                if yes { "always_true" } else { "always_false" }
            );
        }
    }
    assert_eq!(
        check(&body(
            "assert (!x || x && !false) && (false ==> true ==> false);"
        ))["verification"],
        "verified"
    );
}
