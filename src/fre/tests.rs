use super::*;
use serde_json::{Value, json};
use std::path::PathBuf;

fn missing() -> Verifiers {
    Verifiers {
        cancel: Default::default(),
        launches: Default::default(),
        z3: PathBuf::new(),
        lean: PathBuf::new(),
        lhl: PathBuf::new(),
    }
}

fn devices(a: i64, b: i64) -> Value {
    json!({"check":"compare","variables":["n"],"assumptions":[{"op":"ge","args":["n",0]}],
        "left":{"op":"le","args":["n",a]}, "right":{"op":"le","args":["n",b]}})
}

async fn compare(model: Value) -> Comparison {
    let evidence = verify(&model.to_string()).await.unwrap();
    println!("{}", serde_json::to_string(&evidence).unwrap());
    let Evidence::Compare(c) = evidence else {
        panic!()
    };
    c
}

#[tokio::test]
async fn malformed_data_never_reaches_the_backend() {
    let invalid = [
        json!({"op":"count","args":["n"]}),
        json!({"op":"le","args":["n"]}),
        json!({"op":"le","args":["m",3]}),
        json!({"op":"le","args":["n",3],"extra":0}),
        json!({"op":"le","args":["n",3.5]}),
        json!({"op":"and","args":[]}),
        json!({"op":"le","args":[{"op":"and","args":["n"]},5]}),
    ];
    for left in invalid {
        let mut input = devices(5, 3);
        input["left"] = left;
        assert!(matches!(
            missing().check(&input.to_string()).await,
            Err(Failure::Invalid(_))
        ));
    }
    for names in [json!(["n", "n"]), json!([]), json!(["n)(exit)"])] {
        let mut input = devices(5, 3);
        input["variables"] = names;
        assert!(matches!(
            missing().check(&input.to_string()).await,
            Err(Failure::Invalid(_))
        ));
    }
    let mut model = devices(5, 3);
    model["left"]["op"] = json!("mul");
    assert!(matches!(
        missing().check(&model.to_string()).await,
        Err(Failure::Unsupported(_))
    ));
    model["script"] = json!("(exit)");
    assert!(matches!(
        missing().check(&model.to_string()).await,
        Err(Failure::Invalid(_))
    ));
    assert!(matches!(
        missing().check(&"[".repeat(200)).await,
        Err(Failure::Unsupported(_))
    ));
    assert!(matches!(
        missing().check(&" ".repeat(32769)).await,
        Err(Failure::Unsupported(_))
    ));
}

#[tokio::test]
async fn missing_assets_are_not_a_counterexample_or_a_pass() {
    for input in [
        devices(5, 3),
        json!({"check":"balance","left_delta":-1,"right_delta":1}),
    ] {
        assert!(matches!(
            missing().check(&input.to_string()).await,
            Err(Failure::Unsupported(_))
        ));
    }
}

#[test]
fn reject_incomplete_evidence() {
    let names = ["n".to_string()];
    for text in [
        "sat",
        "unsat",
        "sat\n((v2 3))",
        "sat\n((v0 3))\nextra",
        "sat\n((v0 hi))",
    ] {
        assert!(matches!(
            constraints::parse_models(text, &names, 1),
            Err(Failure::Backend(_))
        ));
    }
    assert!(matches!(
        constraints::parse_models("unknown", &names, 1),
        Err(Failure::Unknown(_))
    ));
    assert_eq!(
        constraints::parse_models("sat\n((v0 (- 7)))", &names, 1).unwrap()[0]["n"],
        -7
    );
    let clean = ["Balance.execution", "Balance.preserves", "checked"]
        .map(|s| format!("'{s}' depends on axioms: [propext, Quot.sound]"))
        .join("\n");
    balance::audit(&clean).unwrap();
    for bad in [
        clean.replace("propext", "sorryAx"),
        clean.replace("propext", "unexpected"),
        clean.replace("checked", "other"),
        format!("{clean}\nwarning: extra"),
    ] {
        assert!(balance::audit(&bad).is_err());
    }
}

#[tokio::test]
#[ignore = "local offline verification assets"]
async fn cancelled_check_does_not_launch_an_installed_verifier() {
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let (result, launches) = observed(&devices(7, 4).to_string(), cancel).await;
    assert_eq!(launches, 0);
    assert_eq!(result, Err(Failure::Unknown("cancelled")));
}

#[tokio::test]
#[ignore = "local offline verification assets"]
async fn compare_limits_and_empty_premises() {
    use Implication::*;
    let c = compare(devices(5, 3)).await;
    assert!(c.consistent);
    assert_eq!(
        (c.left_implies_right, c.right_implies_left, c.equivalent),
        (Refuted, Holds, Refuted)
    );
    assert!((4..=5).contains(&c.left_only.unwrap()["n"]));
    assert_eq!(compare(devices(5, 5)).await.equivalent, Holds);
    let c = compare(devices(-1, 3)).await;
    assert!(!c.consistent);
    assert_eq!(c.left_implies_right, EmptyPremise);
    assert_eq!(c.right_implies_left, Refuted);
    let c = compare(devices(-1, -2)).await;
    assert_eq!(c.equivalent, EmptyPremise);
}

#[tokio::test]
#[ignore = "local offline verification assets"]
async fn case_8_2_known_formalization_finds_three_positive_allocations() {
    let fulfilled = json!({"op":"eq","args":[{"op":"sum","args":["a","b","c"]},"demand"]});
    let c = compare(json!({
        "check":"compare","variables":["a","b","c","demand"],
        "assumptions":[
            {"op":"ge","args":["demand",1]},{"op":"le","args":["demand",4]},
            {"op":"ge","args":["a",0]},{"op":"le","args":["a",1]},
            {"op":"ge","args":["b",0]},{"op":"le","args":["b",1]},
            {"op":"ge","args":["c",0]},{"op":"le","args":["c",1]}
        ],
        "left":fulfilled,
        "right":{"op":"and","args":[fulfilled,{"op":"le","args":[{"op":"count","args":[
            {"op":"gt","args":["a",0]}, {"op":"gt","args":["b",0]}, {"op":"gt","args":["c",0]}
        ]},2]}]}
    }))
    .await;
    assert!(c.consistent);
    assert_eq!(c.left_implies_right, Implication::Refuted);
    assert_eq!(c.right_implies_left, Implication::Holds);
    assert_eq!(
        c.left_only.unwrap().into_values().collect::<Vec<_>>(),
        [1, 1, 1, 3]
    );
}

#[tokio::test]
#[ignore = "local offline verification assets"]
async fn omitting_a_condition_changes_the_conclusion_for_the_supplied_model() {
    // If the extractor loses the receipt condition, the supplied rules coincide.
    // The solver cannot recover a missing requirement from the two formulas.
    let cap = json!({"op":"le","args":["amount",100]});
    let mut model = json!({
        "check":"compare", "variables":["amount","receipt"],
        "assumptions":[{"op":"ge","args":["amount",0]},
            {"op":"or","args":[{"op":"eq","args":["receipt",0]},{"op":"eq","args":["receipt",1]}]}],
        "left":cap, "right":cap
    });
    assert_eq!(compare(model.clone()).await.equivalent, Implication::Holds);
    model["left"] = json!({"op":"and","args":[cap,{"op":"implies","args":[
        {"op":"gt","args":["amount",50]},{"op":"eq","args":["receipt",1]}
    ]}]});
    let c = compare(model).await;
    assert_eq!(c.left_implies_right, Implication::Holds);
    assert_eq!(c.right_implies_left, Implication::Refuted);
    let counterexample = c.right_only.unwrap();
    assert!((51..=100).contains(&counterexample["amount"]));
    assert_eq!(counterexample["receipt"], 0);
}

#[tokio::test]
#[ignore = "local offline verification assets"]
async fn lean_checks_a_transfer_and_a_lost_unit() {
    for (p, q, expected) in [(-5, 5, true), (-5, 4, false)] {
        let input = json!({"check":"balance","left_delta":p,"right_delta":q});
        let result = verify(&input.to_string()).await.unwrap();
        println!("{}", serde_json::to_string(&result).unwrap());
        for (x, y) in [(0_i128, 0_i128), (6, -3), (30, 20)] {
            assert_eq!(x + y == (x + i128::from(p)) + (y + i128::from(q)), expected);
        }
        assert_eq!(
            result,
            Evidence::Balance {
                left_delta: p,
                right_delta: q,
                preserves_sum: expected
            }
        );
    }
}
