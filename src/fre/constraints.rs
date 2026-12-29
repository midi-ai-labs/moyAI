use std::{collections::BTreeMap, fmt::Write as _};

use super::smt::{self, Expr, Kind, Types};
use super::{Failure, Verifiers};
use serde::{Deserialize, Serialize};

pub type Witness = BTreeMap<String, Value>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Integer(i64),
    // A validated exact Z3 numeral, never converted through floating point.
    Real(String),
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Integer(n) => n.fmt(f),
            Self::Real(s) => {
                let v = magnitude(s);
                if v != s {
                    f.write_str("-")?;
                }
                if let Some((a, b)) = fraction(v) {
                    write!(
                        f,
                        "{}/{}",
                        a.trim_end_matches(".0"),
                        b.trim_end_matches(".0")
                    )
                } else {
                    f.write_str(v)
                }
            }
        }
    }
}

fn magnitude(s: &str) -> &str {
    s.strip_prefix("(- ")
        .and_then(|v| v.strip_suffix(')'))
        .unwrap_or(s)
}

fn fraction(s: &str) -> Option<(&str, &str)> {
    s.strip_prefix("(/ ")?.strip_suffix(')')?.split_once(' ')
}

fn exact_real(s: &str) -> Result<Value, Failure> {
    let v = magnitude(s);
    let exact = if let Some((a, b)) = fraction(v) {
        super::infix::numeral(a)
            && super::infix::numeral(b)
            && b.bytes().any(|c| matches!(c, b'1'..=b'9'))
    } else {
        super::infix::numeral(v)
    };
    if !exact {
        return Err(Failure::Undecided);
    }
    Ok(Value::Real(s.to_owned()))
}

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

fn literal(n: i64) -> String {
    if n < 0 {
        format!("(- {})", n.unsigned_abs())
    } else {
        n.to_string()
    }
}

const REGIONS: [(bool, bool); 4] = [(true, true), (true, false), (false, true), (false, false)];

pub(super) async fn compare(
    v: &Verifiers,
    types: &Types,
    assumptions: Vec<Expr>,
    left: Expr,
    right: Expr,
) -> Result<Comparison, Failure> {
    if types.len() > 64 || types.keys().any(|n| !smt::identifier(n)) {
        return Err(Failure::Invalid(
            "variables に使えるのは英字などの文字か _ で始まる変数名で、64個までです".into(),
        ));
    }
    let names = types.keys().cloned().collect::<Vec<_>>();
    let logic = if types.values().any(|k| *k == Kind::Real) {
        "QF_NIRA"
    } else {
        "QF_NIA"
    };
    let mut base = format!(
        "(set-option :timeout 1500)\n(set-option :pp.single_line true)\n(set-logic {logic})\n"
    );
    base.push_str("(define-fun max ((a Int)(b Int)) Int (ite (> a b) a b))\n(define-fun min ((a Int)(b Int)) Int (ite (< a b) a b))\n");
    for (i, (name, sort)) in types.iter().enumerate() {
        writeln!(
            base,
            "(declare-const |{name}| {sort:?})\n(define-fun @v{i} () {sort:?} |{name}|)"
        )
        .unwrap();
    }
    // One line per field. No user-supplied symbol can name an internal definition.
    let mut fields = vec!["left.expr".to_string(), "right.expr".to_string()];
    let first = base.lines().count() + 1;
    let mut script = base.clone();
    writeln!(
        script,
        "(define-fun @left () Bool {})\n(define-fun @right () Bool {})",
        left.text, right.text
    )
    .unwrap();
    for (i, term) in assumptions.iter().enumerate() {
        fields.push(format!("assumptions[{i}].expr"));
        writeln!(script, "(assert {})", term.text).unwrap();
    }
    // Request values only for satisfiable regions.
    let queries = REGIONS.map(|(a, b)| {
        format!("(push 1)\n(assert (and (= @left {a}) (= @right {b})))\n(check-sat)\n")
    });
    let mut scan = script.clone();
    for query in &queries {
        scan.push_str(query);
        scan.push_str("(pop 1)\n");
    }
    let scan_output = v.z3(&scan).await.map_err(|e| {
        if let Failure::Invalid(detail) = &e {
            let line = detail
                .strip_prefix("line ")
                .and_then(|s| s.split_whitespace().next())
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|n| n.checked_sub(first));
            let field = line
                .and_then(|i| fields.get(i))
                .map_or("variables", String::as_str);
            return Failure::Invalid(format!("{field}　Z3　{detail}"));
        }
        e
    })?;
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
            "timeout" => return Err(Failure::Undecided),
            "sat" => {}
            _ => return Err(Failure::Backend("invalid Z3 status".into())),
        }
        requested.push(index);
        script.push_str(&query);
        for i in 0..names.len() {
            writeln!(script, "(get-value (@v{i}))").unwrap();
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
    let witnesses = parse_models(&output, types, requested.len())?;
    // Fresh solver, no premises asserted. With all inputs fixed the negation
    // must be impossible, including for partial operations such as div by zero.
    let mut replay = base;
    let n = requested.len();
    for (index, witness) in requested.into_iter().zip(witnesses) {
        let (a, b) = REGIONS[index];
        replay.push_str("(push 1)\n");
        for (name, value) in &witness {
            let value = match value {
                Value::Integer(n) if types[name] == Kind::Bool => (*n == 1).to_string(),
                Value::Integer(n) => literal(*n),
                Value::Real(s) => s.clone(),
            };
            writeln!(replay, "(assert (= |{name}| {value}))").unwrap();
        }
        write!(
            replay,
            "(assert (not (and (= {} {a}) (= {} {b})",
            left.text, right.text
        )
        .unwrap();
        for term in &assumptions {
            write!(replay, " {}", term.text).unwrap();
        }
        replay.push_str(")))\n(check-sat)\n(pop 1)\n");
        models[index] = Some(witness);
    }
    let checked = v.z3(&replay).await?;
    if checked.lines().count() != n || !checked.lines().all(|s| s == "unsat") {
        return Err(Failure::Undecided);
    }
    Ok(Comparison::from_regions(models))
}

pub(super) fn parse_models(
    output: &str,
    types: &Types,
    count: usize,
) -> Result<Vec<Witness>, Failure> {
    let mut lines = output.lines();
    let mut witnesses = Vec::new();
    for _ in 0..count {
        witnesses.push(parse_model(&mut lines, types)?);
    }
    if lines.next().is_some() {
        return Err(Failure::Backend("unexpected trailing Z3 output".into()));
    }
    Ok(witnesses)
}

fn parse_model(lines: &mut std::str::Lines<'_>, types: &Types) -> Result<Witness, Failure> {
    let bad = || Failure::Backend("invalid or incomplete Z3 model".into());
    match lines.next() {
        Some("sat") => {}
        Some("unknown" | "timeout") => return Err(Failure::Undecided),
        _ => return Err(bad()),
    }
    let mut witness = Witness::new();
    for (i, (name, kind)) in types.iter().enumerate() {
        let s = lines
            .next()
            .and_then(|line| line.strip_prefix(&format!("((@v{i} ")))
            .and_then(|s| s.strip_suffix("))"))
            .ok_or_else(|| {
                if *kind == Kind::Real {
                    Failure::Undecided
                } else {
                    bad()
                }
            })?;
        if *kind == Kind::Real {
            witness.insert(name.clone(), exact_real(s)?);
            continue;
        }
        if *kind == Kind::Bool {
            if !matches!(s, "true" | "false") {
                return Err(bad());
            }
            witness.insert(name.clone(), Value::Integer(i64::from(s == "true")));
            continue;
        }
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
        if literal(n) != s {
            return Err(bad());
        }
        witness.insert(name.clone(), Value::Integer(n));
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
            parse_models(&response, &Types::new(), 1),
            Err(Failure::Undecided | Failure::Unknown(_))
        ));
    }

    #[test]
    fn deadlines_incomplete_or_out_of_domain_witnesses_cannot_establish_a_verdict() {
        let names = Types::from([("n".into(), Kind::Int)]);
        for s in [
            "timeout",
            "unknown",
            "sat\n((@v0 9223372036854775809))",
            "sat\n((@v0 (- 9223372036854775809)))",
        ] {
            assert!(matches!(
                parse_models(s, &names, 1),
                Err(Failure::Undecided | Failure::Unknown(_))
            ));
        }
        for s in ["", "sat", "sat\n((@v9 0))", "sat\n((@v0 0))\nsat"] {
            assert!(parse_models(s, &names, 1).is_err());
        }
    }
}
