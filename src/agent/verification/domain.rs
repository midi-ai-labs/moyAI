//! A model supplies data, never commands. Each proposition has its own
//! references so a relationship cannot be established by two unrelated runs.
use super::*;
use crate::fre::{Comparison, Decision, Failure, Witness};
use crate::fre::{
    procedure::{self, Procedure},
    smt::{self, Kind, Types},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Citation {
    pub source: String,
    pub quote: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Side {
    #[serde(default)]
    pub sources: Vec<Citation>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "present_expression"
    )]
    pub expr: String,
}
// Only an omitted procedure precondition is unconditional. An explicitly
// blank expression must not silently weaken a supplied condition.
fn present_expression<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let value = String::deserialize(de)?;
    if value.trim().is_empty() {
        return Err(serde::de::Error::custom("式が空です"));
    }
    Ok(value)
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Assumption {
    pub reason: String,
    pub expr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Method {
    Implies,
    Equivalent,
    Consistent,
    Procedure,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check {
    pub target: Option<usize>,
    pub question: String,
    #[serde(default)]
    pub variables: Types,
    #[serde(default)]
    pub assumptions: Vec<Assumption>,
    pub procedure: Option<Procedure>,
    #[serde(default)]
    pub interpretation: String,
    pub method: Method,
    #[serde(default)]
    pub left: Side,
    pub right: Side,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status", content = "example")]
pub(super) enum Outcome {
    Proved,
    Conditional { holds: Witness, fails: Witness },
    Impossible(Witness),
    Procedure(procedure::Finding),
    Counterexample(Witness),
    Compatible(Witness),
    Incompatible,
    EmptyPremise,
    Trivial,
    Undecided,
}

impl Outcome {
    /// Carry the verdict without the working notes, examples or follow-up questions.
    pub(super) fn conclusion(&self, method: Method, inputs: &Inputs) -> &'static str {
        match self {
            Self::Procedure(f) if f.proved => {
                "手順は安全で、終了すれば終了条件が成立。終了自体は未確認"
            }
            Self::Procedure(f) if f.refuted() => "手順に反例あり",
            Self::Procedure(f) if f.confirmed_input() => "試した入力のみで確認",
            Self::Procedure(_) | Self::Undecided => "判定なし",
            Self::Proved if method == Method::Implies => "前提から結論を証明",
            Self::Proved => "同値を証明",
            Self::Conditional { .. } | Self::Impossible(_) | Self::Counterexample(_)
                if inputs.independent() =>
            {
                "左右を独立にした式に反例あり。実際の不一致は未確認"
            }
            Self::Conditional { .. } => "成立する例と反例の両方あり",
            Self::Impossible(_) => "この前提で成立する場合なし",
            Self::Counterexample(_) => "反例あり",
            Self::Compatible(_) => "両立する例あり",
            Self::Incompatible => "両立しない",
            Self::EmptyPremise => "前提を満たす場合なし。結論は未確認",
            Self::Trivial => "結論が前提に依存せず、対応は未確認",
        }
    }

    /// Even when the proposition holds, there is no verified link to the work.
    pub(super) fn hypothesis(&self, method: Method, inputs: &Inputs) -> String {
        match self {
            Self::Proved => {
                let text = if method == Method::Implies {
                    "この式では前提から結論が導けます"
                } else {
                    "この二つの条件式は同値です"
                };
                format!("{text}。{}", inputs.description())
            }
            Self::Procedure(f) if f.proved => {
                let mut text = String::from(
                    "この開始条件で、記述した手順が安全に実行でき、終了すれば終了条件が成り立ちます。必ず終了するとは限りません。",
                );
                if let Some(note) = f.unused_note() {
                    text.push_str(&note);
                }
                text
            }
            _ => self.describe(method, inputs),
        }
    }

    pub fn describe(&self, method: Method, inputs: &Inputs) -> String {
        let example = |w: &Witness| {
            w.iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("、")
        };
        let verdict = match self {
            Self::Procedure(f) => return f.describe(),
            Self::Conditional { holds, fails } => format!(
                "条件次第です。成立する例 {} ／ 成り立たない例 {}。前提だけでは結論は導けません。どちらの場面があり得るか、原文と照らしてください",
                example(holds),
                example(fails)
            ),
            Self::Impossible(w) => format!(
                "この前提では主張が成り立つ場合がありません。反例 {}。制約や別案を見直してください",
                example(w)
            ),
            Self::Proved if method == Method::Implies => {
                "この解釈の範囲で、前提から結論が導けることを証明しました".into()
            }
            Self::Proved => "この解釈の範囲で、両条件の同値性を証明しました".into(),
            Self::Counterexample(w) if method == Method::Implies => format!(
                "前提が成り立っても結論が成り立たない反例があります。仮説の結論は導けません。逆の結論も保証できません。反例 {}",
                example(w)
            ),
            Self::Counterexample(w) => format!(
                "一方だけを満たす反例があり、両条件は同値ではありません。どちらを採用すべきかは未確認です。反例 {}",
                example(w)
            ),
            Self::Compatible(w) => format!("両立する例があります {}", example(w)),
            Self::Incompatible => "同時には満たせません".into(),
            Self::EmptyPremise => "前提を満たす場合がなく、結論は未確認です".into(),
            Self::Trivial => "結論が前提に依存しないため、対応は未確認です".into(),
            Self::Undecided => "判定が決まらなかったため、未確認です".into(),
        };
        let verdict = format!("{verdict}。{}", inputs.description());
        if matches!(
            self,
            Self::Counterexample(_) | Self::Conditional { .. } | Self::Impossible(_)
        ) && inputs.independent()
        {
            format!(
                "{verdict}。左右の式には共通の変数がなく、両者を独立に扱いました。この反例だけでは実際の資料や動作の不一致は確認できません"
            )
        } else {
            verdict
        }
    }
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub(super) struct Inputs {
    types: Types,
    left: BTreeSet<String>,
    right: BTreeSet<String>,
}

impl Inputs {
    fn independent(&self) -> bool {
        !self.left.is_empty() && !self.right.is_empty() && self.left.is_disjoint(&self.right)
    }
    fn description(&self) -> &'static str {
        let boolean = self.types.values().any(|k| *k == Kind::Bool);
        let integer = self.types.values().any(|k| *k == Kind::Int);
        match (boolean, integer) {
            (true, false) => "式の変数は真偽（1と0）のみです",
            (false, true) => "式の整数変数に一律の範囲制限はありません",
            (true, true) => "真偽は1と0で示し、整数変数に一律の範囲制限はありません",
            _ => "式に変数はありません",
        }
    }
}

impl Check {
    pub(super) fn left_expr(&self) -> &str {
        if self.method == Method::Procedure && self.left.expr.is_empty() {
            "True"
        } else {
            &self.left.expr
        }
    }
    pub fn citations(&self) -> impl Iterator<Item = &Citation> {
        self.left.sources.iter().chain(&self.right.sources)
    }

    pub async fn evaluate(&self, v: &Verifiers) -> Result<(Outcome, Inputs), Failure> {
        let mut inputs = Inputs::default();
        if self
            .assumptions
            .iter()
            .any(|a| a.expr.trim().is_empty() || a.reason.trim().is_empty())
        {
            return Err(Failure::Invalid("仮定には条件と理由が必要です".into()));
        }
        if self.method == Method::Procedure {
            let p = self
                .procedure
                .as_ref()
                .ok_or(Failure::Unsupported("手順がありません"))?;
            if self.variables.values().any(|k| *k == Kind::Bool) {
                return Err(Failure::Unsupported("手順は整数変数に限ります"));
            }
            let terms = self
                .assumptions
                .iter()
                .map(|a| a.expr.as_str())
                .collect::<Vec<_>>();
            let finding = p
                .verify(v, self.left_expr(), &self.right.expr, &terms)
                .await?;
            return Ok((Outcome::Procedure(finding), inputs));
        }
        if self.procedure.is_some() {
            return Err(Failure::Invalid(
                "手順は procedure で指定してください".into(),
            ));
        }
        let types = &mut inputs.types;
        types.clone_from(&self.variables);
        let left = smt::term(&self.left.expr, types, "left.expr")?;
        let right = smt::term(&self.right.expr, types, "right.expr")?;
        inputs.left.clone_from(&left.names);
        inputs.right.clone_from(&right.names);
        let bounds: Vec<_> = self
            .assumptions
            .iter()
            .enumerate()
            .map(|(i, a)| smt::term(&a.expr, types, &format!("assumptions[{i}].expr")))
            .collect::<Result<_, _>>()?;
        if left == right
            || self.method == Method::Implies
                && (left.assumes(&right) || bounds.iter().any(|a| a.assumes(&right)))
        {
            return Err(Failure::Invalid("同じ主張を前提にしています".into()));
        }
        match v.compare(types, bounds, left, right).await {
            Ok(regions) => Ok((self.method.interpret(regions), inputs)),
            Err(Failure::Undecided) => Ok((Outcome::Undecided, inputs)),
            Err(other) => Err(other),
        }
    }
}

impl Method {
    fn interpret(self, regions: Comparison) -> Outcome {
        use Outcome::*;
        match self {
            Method::Procedure => unreachable!("procedure has its own evaluator"),
            Method::Consistent => regions.both.map_or(Incompatible, Compatible),
            Method::Implies => match (regions.both, regions.left_only, regions.neither) {
                (Some(holds), Some(fails), _) => Conditional { holds, fails },
                (None, Some(w), _) => Impossible(w),
                (None, None, _) => EmptyPremise,
                (_, None, None) => Trivial,
                _ => Proved,
            },
            Method::Equivalent => {
                if let Some(w) = regions.left_only.as_ref().or(regions.right_only.as_ref()) {
                    return Counterexample(w.clone());
                }
                match regions.decide() {
                    Decision::Holds => Proved,
                    Decision::TrivialClaim => Trivial,
                    _ => EmptyPremise,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn form(method: Method, left: &str, right: &str) -> Check {
        Check {
            target: None,
            variables: Default::default(),
            procedure: None,
            assumptions: vec![],
            question: "".into(),
            interpretation: "".into(),
            method,
            left: Side {
                sources: vec![],
                expr: left.into(),
            },
            right: Side {
                sources: vec![],
                expr: right.into(),
            },
        }
    }

    #[tokio::test]
    async fn commands_and_assumed_conclusions_do_not_execute() {
        let v = Verifiers::installed(Default::default()).unwrap();
        for (left, right) in [
            ("(and a b)", "b"),
            ("(and a (and b (> n 2)))", "(> n 2)"),
            ("(exit x)", "p"),
            ("n > 0 and p", "(> n 0)"),
            ("x == 3) (exit", "p"),
            ("x = 3", "p"),
            ("0 < n < 3", "p"),
            ("x // 0 == 0", "p"),
            ("(not a)", "(not a)"),
            ("(< n 7) (exit)", "p"),
            ("(! x :named a)", "p"),
        ] {
            assert!(
                form(Method::Implies, left, right)
                    .evaluate(&v)
                    .await
                    .is_err()
            );
        }
        assert_eq!(v.launches(), 0);
    }

    #[tokio::test]
    #[ignore = "requires a locally staged Z3 executable"]
    async fn implication_uses_joint_premises_and_does_not_prove_vacuous_conclusions() {
        let v = Verifiers::installed(Default::default()).unwrap();
        let question = form(Method::Implies, "(and a b)", "(not c)");
        let (unsupported, variables) = question.evaluate(&v).await.unwrap();
        let Outcome::Conditional {
            fails: ref example, ..
        } = unsupported
        else {
            panic!("independent conclusion must be refuted")
        };
        assert_eq!(example["c"], 1);
        let report = unsupported.describe(question.method, &variables);
        assert!(report.contains("真偽"));
        assert!(!report.contains("100万"));
        let bounds = form(Method::Implies, "(< size 10)", "(< size 20)");
        let (verified, numeric) = bounds.evaluate(&v).await.unwrap();
        let numeric_report = verified.describe(bounds.method, &numeric);
        assert!(numeric_report.contains("範囲制限はありません"));
        assert!(!numeric_report.contains("真偽"));
        assert!(report.contains("独立に扱いました"));
        for (right, independent) in [("(not c)", true), ("(not a)", false)] {
            let comparison = form(Method::Equivalent, "(and a (not b))", right);
            let (outcome, vars) = comparison.evaluate(&v).await.unwrap();
            assert!(matches!(outcome, Outcome::Counterexample(_)));
            assert_eq!(
                outcome
                    .describe(comparison.method, &vars)
                    .contains("独立に扱いました"),
                independent
            );
        }
        assert!(report.contains("結論は導けません"));
        assert!(!report.contains("証明しました"));
        let entail = async |left: &str, right: &str| {
            form(Method::Implies, left, right)
                .evaluate(&v)
                .await
                .unwrap()
                .0
        };
        assert!(matches!(
            entail("(and r (=> r s) (=> s t))", "t").await,
            Outcome::Proved
        ));
        assert!(matches!(
            entail("(and r (not r))", "s").await,
            Outcome::EmptyPremise
        ));
        assert!(matches!(
            entail("r", "(or s (not s))").await,
            Outcome::Trivial
        ));
        assert!(matches!(
            entail("(and (< x y) (< y z))", "(< x z)").await,
            Outcome::Proved
        ));
        assert!(matches!(
            entail("(> (+ (ite a 1 0) (ite b 1 0)) 1)", "b").await,
            Outcome::Proved
        ));
        assert!(matches!(
            form(Method::Consistent, "r", "(not r)")
                .evaluate(&v)
                .await
                .unwrap()
                .0,
            Outcome::Incompatible
        ));
    }

    #[tokio::test]
    #[ignore = "requires a locally staged Z3 executable"]
    async fn z3_reads_nonlinear_and_large_terms_and_reports_the_offending_field() {
        let v = Verifiers::installed(Default::default()).unwrap();
        let (result, _) = form(Method::Implies, "(= n 2457300)", "(= (* n n) 0)")
            .evaluate(&v)
            .await
            .unwrap();
        assert!(
            matches!(result,Outcome::Impossible(ref w) if w["n"]==2457300),
            "{result:?}"
        );
        let (result, _) = form(Method::Implies, "(= (* n n) 9)", "(distinct n 0)")
            .evaluate(&v)
            .await
            .unwrap();
        assert!(matches!(result, Outcome::Proved), "{result:?}");
        let (negative, _) = form(Method::Implies, "(= n -2457300)", "(> n 0)")
            .evaluate(&v)
            .await
            .unwrap();
        assert!(
            matches!(negative,Outcome::Impossible(ref w) if w["n"]== -2457300),
            "{negative:?}"
        );
        for bad in ["(< n false)", "(not p q)", "(misspelled n)"] {
            let err = form(Method::Implies, "(= n 1)", bad)
                .evaluate(&v)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("right.expr") && err.contains("Z3"), "{err}");
        }
    }

    #[tokio::test]
    #[ignore = "requires a locally staged Z3 executable"]
    async fn python_integer_conditions_and_prefix_terms_agree() {
        let v = Verifiers::installed(Default::default()).unwrap();
        for (left, right) in [
            (
                "(x + 2 * y <= 1) and not p",
                "(and (not p) (>= 1 (+ x (* 2 y))))",
            ),
            (
                "x // 2 == -1 or x % 2 != 0",
                "(or (= (div x 2) (- 1)) (= (mod x 2) 1))",
            ),
            ("max(x, y) < 2", "(and (< x 2) (< y 2))"),
            ("(not (< x -1))", "x >= -1"),
        ] {
            let (out, _) = form(Method::Equivalent, left, right)
                .evaluate(&v)
                .await
                .unwrap();
            assert!(matches!(out, Outcome::Proved), "{left} {out:?}");
        }
    }
}
