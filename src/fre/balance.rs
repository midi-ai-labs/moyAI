use super::{Evidence, Failure, Verifiers};

const MODEL: &str = include_str!("../../assets/fre/Balance.lean");

/// Only integers are interpolated. Lean checks the concrete claim (or its
/// negation), as well as the reusable theorem and existence of a terminating run.
pub(super) async fn check(v: &Verifiers, p: i64, q: i64) -> Result<Evidence, Failure> {
    let preserves_sum = i128::from(p) + i128::from(q) == 0;
    let (neg, proof) = if preserves_sum {
        ("", "(Balance.preserves _ _).2 (by decide)")
    } else {
        ("¬ ", "mt (Balance.preserves _ _).1 (by decide)")
    };
    let input = format!(
        "{MODEL}\ntheorem checked : {neg}LHL.Holds Balance.spec (Balance.model ({p}) ({q})) := {proof}\n#print axioms checked\n"
    );
    audit(&v.lean(&input).await?)?;
    Ok(Evidence::Balance {
        left_delta: p,
        right_delta: q,
        preserves_sum,
    })
}

pub(super) fn audit(output: &str) -> Result<(), Failure> {
    let expected = ["Balance.execution", "Balance.preserves", "checked"];
    let mut lines = output.lines();
    for name in expected {
        let line = lines.next().unwrap_or_default();
        let valid = line == format!("'{name}' does not depend on any axioms")
            || line
                .strip_prefix(&format!("'{name}' depends on axioms: ["))
                .and_then(|s| s.strip_suffix(']'))
                .is_some_and(|list| {
                    list.split(", ")
                        .all(|a| matches!(a, "propext" | "Quot.sound"))
                });
        if !valid {
            return Err(Failure::Backend(format!(
                "missing theorem or unexpected axioms: {name}"
            )));
        }
    }
    if lines.next().is_some() {
        return Err(Failure::Backend("unexpected Lean output".into()));
    }
    Ok(())
}
