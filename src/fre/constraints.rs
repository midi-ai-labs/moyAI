use std::{collections::BTreeMap, fmt::Write as _};

use super::{Failure, Verifiers};
use serde::{Deserialize, Serialize};

pub type Witness = BTreeMap<String, i64>;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Implication {
    Holds,
    Refuted,
    EmptyPremise,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Comparison {
    pub consistent: bool,
    pub left_implies_right: Implication,
    pub right_implies_left: Implication,
    pub equivalent: Implication,
    pub both: Option<Witness>,
    pub left_only: Option<Witness>,
    pub right_only: Option<Witness>,
    pub neither: Option<Witness>,
}

impl Comparison {
    fn from_regions([both, left_only, right_only, neither]: [Option<Witness>; 4]) -> Self {
        // A false premise gives no evidence about the other document.
        let consistent = both.is_some();
        let implication = |counterexample: bool| {
            if counterexample {
                Implication::Refuted
            } else if consistent {
                Implication::Holds
            } else {
                Implication::EmptyPremise
            }
        };
        Self {
            consistent,
            left_implies_right: implication(left_only.is_some()),
            right_implies_left: implication(right_only.is_some()),
            equivalent: implication(left_only.is_some() || right_only.is_some()),
            both,
            left_only,
            right_only,
            neither,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Expr {
    Integer(i64),
    Name(String),
    Apply { op: String, args: Vec<Expr> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Int,
    Bool,
}

fn literal(n: i64) -> String {
    if n < 0 {
        format!("(- {})", n.unsigned_abs())
    } else {
        n.to_string()
    }
}

impl Expr {
    fn emit(&self, names: &[String], expected: Sort) -> Result<String, Failure> {
        use Sort::{Bool, Int};
        let (sort, term) = match self {
            Self::Integer(n) => (Int, literal(*n)),
            Self::Name(s) => {
                let i = names
                    .iter()
                    .position(|n| n == s)
                    .ok_or_else(|| Failure::Invalid(format!("undeclared variable: {s}")))?;
                // Source names never become solver commands or identifiers.
                (Int, format!("v{i}"))
            }
            Self::Apply { op, args } if op == "ite" && args.len() == 3 => (
                expected,
                format!(
                    "(ite {} {} {})",
                    args[0].emit(names, Bool)?,
                    args[1].emit(names, expected)?,
                    args[2].emit(names, expected)?
                ),
            ),
            Self::Apply { op, args } => {
                let (symbol, input, output, arity) = match op.as_str() {
                    "lt" => ("<", Int, Bool, 2),
                    "le" => ("<=", Int, Bool, 2),
                    "gt" => (">", Int, Bool, 2),
                    "ge" => (">=", Int, Bool, 2),
                    "eq" => ("=", Int, Bool, 2),
                    "sub" => ("-", Int, Int, 2),
                    "sum" => ("+", Int, Int, 0),
                    "count" => ("+", Bool, Int, 0),
                    "and" => ("and", Bool, Bool, 0),
                    "or" => ("or", Bool, Bool, 0),
                    "not" => ("not", Bool, Bool, 1),
                    "implies" => ("=>", Bool, Bool, 2),
                    _ => {
                        return Err(Failure::Unsupported(
                            "operator outside the supported fragment",
                        ));
                    }
                };
                if args.is_empty() || (arity != 0 && args.len() != arity) {
                    return Err(Failure::Invalid(format!("incorrect arity: {op}")));
                }
                let mut terms = Vec::new();
                for arg in args {
                    let term = arg.emit(names, input)?;
                    terms.push(if op == "count" {
                        format!("(ite {term} 1 0)")
                    } else {
                        term
                    });
                }
                let value = if arity == 0 && terms.len() == 1 {
                    terms.remove(0)
                } else {
                    format!("({symbol} {})", terms.join(" "))
                };
                (output, value)
            }
        };
        if sort != expected {
            return Err(Failure::Invalid(
                "expected a different expression type".into(),
            ));
        }
        Ok(term)
    }

    // Independently replay witnesses with integer arithmetic. With at most 32 KiB
    // of input and only addition/subtraction, i128 covers sums of i64 leaves.
    fn eval(&self, model: &Witness) -> i128 {
        match self {
            Self::Integer(n) => i128::from(*n),
            Self::Name(name) => i128::from(model[name]),
            Self::Apply { op, args } => {
                let mut values = args.iter().map(|a| a.eval(model));
                let mut next = || values.next().expect("arity checked before solving");
                match op.as_str() {
                    "ite" => {
                        if next() == 1 {
                            args[1].eval(model)
                        } else {
                            args[2].eval(model)
                        }
                    }
                    "sum" | "count" => values.sum(),
                    "sub" => next() - next(),
                    "lt" => (next() < next()).into(),
                    "le" => (next() <= next()).into(),
                    "gt" => (next() > next()).into(),
                    "ge" => (next() >= next()).into(),
                    "eq" => (next() == next()).into(),
                    "and" => values.all(|x| x == 1).into(),
                    "or" => values.any(|x| x == 1).into(),
                    "not" => (next() == 0).into(),
                    "implies" => (next() == 0 || next() == 1).into(),
                    _ => unreachable!("operator checked before solving"),
                }
            }
        }
    }
}

const REGIONS: [(bool, bool); 4] = [(true, true), (true, false), (false, true), (false, false)];

pub(super) async fn compare(
    v: &Verifiers,
    names: Vec<String>,
    assumptions: Vec<Expr>,
    left: Expr,
    right: Expr,
) -> Result<Comparison, Failure> {
    if names.is_empty() || names.len() > 64 {
        return Err(Failure::Invalid("expected 1..64 variables".into()));
    }
    let mut script = String::from("(set-option :timeout 1500)\n(set-logic QF_LIA)\n");
    for (i, name) in names.iter().enumerate() {
        if name.is_empty()
            || name.len() > 128
            || names[..i].contains(name)
            || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
        {
            return Err(Failure::Invalid("invalid or duplicate variable".into()));
        }
        writeln!(script, "(declare-const v{i} Int)").unwrap();
    }
    // Bound every integer even if neither proposal mentions its domain.
    for i in 0..names.len() {
        writeln!(script, "(assert (<= (- {0}) v{1} {0}))", super::LIMIT, i).unwrap();
    }
    for term in &assumptions {
        writeln!(script, "(assert {})", term.emit(&names, Sort::Bool)?).unwrap();
    }
    writeln!(
        script,
        "(define-fun a () Bool {})",
        left.emit(&names, Sort::Bool)?
    )
    .unwrap();
    writeln!(
        script,
        "(define-fun b () Bool {})",
        right.emit(&names, Sort::Bool)?
    )
    .unwrap();
    // Batch the four decisions. Only request values for satisfiable regions:
    // get-value after unsat is a protocol error. At most two local processes.
    let queries = REGIONS
        .map(|(a, b)| format!("(push 1)\n(assert (and (= a {a}) (= b {b})))\n(check-sat)\n"));
    let mut scan = script.clone();
    for query in &queries {
        scan.push_str(query);
        scan.push_str("(pop 1)\n");
    }
    let scan_output = v.z3(&scan).await?;
    let mut statuses = scan_output.lines();
    let mut requested = Vec::new();
    let mut unknown = false;
    for (index, query) in queries.into_iter().enumerate() {
        match statuses.next().unwrap_or_default() {
            "unsat" => continue,
            "unknown" => {
                unknown = true;
                continue;
            }
            "timeout" => return Err(Failure::Unknown("Z3 timed out")),
            "sat" => {}
            _ => return Err(Failure::Backend("invalid Z3 status".into())),
        }
        requested.push(index);
        script.push_str(&query);
        for i in 0..names.len() {
            writeln!(script, "(get-value (v{i}))").unwrap();
        }
        script.push_str("(pop 1)\n");
    }
    if statuses.next().is_some() {
        return Err(Failure::Backend("unexpected Z3 output".into()));
    }
    if unknown {
        return Err(Failure::Undecided);
    }
    let mut models = [None, None, None, None];
    if requested.is_empty() {
        return Ok(Comparison::from_regions(models));
    }
    let output = v.z3(&script).await?;
    let witnesses = parse_models(&output, &names, requested.len())?;
    for (index, witness) in requested.into_iter().zip(witnesses) {
        let (a, b) = REGIONS[index];
        if assumptions.iter().any(|e| e.eval(&witness) != 1)
            || (left.eval(&witness) == 1, right.eval(&witness) == 1) != (a, b)
        {
            return Err(Failure::Backend(
                "witness does not satisfy the input expressions".into(),
            ));
        }
        models[index] = Some(witness);
    }
    Ok(Comparison::from_regions(models))
}

pub(super) fn parse_models(
    output: &str,
    names: &[String],
    count: usize,
) -> Result<Vec<Witness>, Failure> {
    let mut lines = output.lines();
    let mut witnesses = Vec::new();
    for _ in 0..count {
        witnesses.push(parse_model(&mut lines, names)?);
    }
    if lines.next().is_some() {
        return Err(Failure::Backend("unexpected trailing Z3 output".into()));
    }
    Ok(witnesses)
}

fn parse_model(lines: &mut std::str::Lines<'_>, names: &[String]) -> Result<Witness, Failure> {
    let bad = || Failure::Backend("invalid or incomplete Z3 model".into());
    match lines.next() {
        Some("sat") => {}
        Some("unknown" | "timeout") => return Err(Failure::Unknown("no Z3 model")),
        _ => return Err(bad()),
    }
    let mut witness = Witness::new();
    for (i, name) in names.iter().enumerate() {
        let s = lines
            .next()
            .and_then(|line| line.strip_prefix(&format!("((v{i} ")))
            .and_then(|s| s.strip_suffix("))"))
            .ok_or_else(bad)?;
        let value = if let Some(n) = s.strip_prefix("(- ").and_then(|n| n.strip_suffix(')')) {
            format!("-{n}")
        } else {
            s.to_string()
        };
        let n = value.parse::<i64>().map_err(|e| match e.kind() {
            std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow => {
                Failure::Unknown("Z3 witness exceeds the supported integer range")
            }
            _ => bad(),
        })?;
        if n.unsigned_abs() > super::LIMIT as u64 {
            return Err(Failure::Unknown("Z3 witness outside the declared domain"));
        }
        if literal(n) != s {
            return Err(bad());
        }
        witness.insert(name.clone(), n);
    }
    Ok(witness)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires a locally staged Z3 executable"]
    async fn z3_time_limit_on_oversubscribed_distinct_integers_is_inconclusive() {
        let v = Verifiers::installed(Default::default()).unwrap();
        // More distinct integers than available slots. Exercise Z3's own
        // deadline without timing out or terminating its host process.
        let mut script = String::from("(set-logic QF_LIA)\n(set-option :timeout 1)\n");
        let mut names = vec![];
        for i in 0..150 {
            writeln!(
                script,
                "(declare-const p{i} Int)(assert (and (<= 1 p{i})(<= p{i} 149)))"
            )
            .unwrap();
            names.push(format!("p{i}"));
        }
        writeln!(
            script,
            "(assert (distinct {}))\n(check-sat)\n(get-info :reason-unknown)",
            names.join(" ")
        )
        .unwrap();
        let response = v.z3(&script).await.unwrap();
        assert!(response.contains("timeout"), "{response}");
        assert!(matches!(
            parse_models(&response, &names, 1),
            Err(Failure::Unknown(_))
        ));
    }

    #[test]
    fn deadlines_incomplete_or_out_of_domain_witnesses_cannot_establish_a_verdict() {
        let names = vec!["n".to_owned()];
        for s in [
            "timeout",
            "unknown",
            "sat\n((v0 1000001))",
            "sat\n((v0 (- 1000001)))",
        ] {
            assert!(matches!(
                parse_models(s, &names, 1),
                Err(Failure::Unknown(_))
            ));
        }
        for s in ["", "sat", "sat\n((v9 0))", "sat\n((v0 0))\nsat"] {
            assert!(parse_models(s, &names, 1).is_err());
        }
    }
}
