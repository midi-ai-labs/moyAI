//! The model supplies a small indented integer procedure, never Lean source.
//! Only constructors, checked identifiers and integer literals cross that boundary.
use super::{Failure, Verifiers, Witness, smt::identifier};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
type Vars = BTreeSet<String>;
type Result<T> = std::result::Result<T, Failure>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Procedure {
    pub inputs: Vec<String>,
    pub body: String,
    #[serde(default)]
    pub invariants: Vec<String>,
    #[serde(default)]
    pub examples: Vec<Witness>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Finding {
    pub proved: bool,
    pub initial: Vec<String>,
    pub outputs: Vec<String>,
    pub trials: Vec<Trial>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Trial {
    start: Vec<i64>,
    status: String,
    end: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    invariant: Option<String>,
}
impl Finding {
    pub fn refuted(&self) -> bool {
        self.trials
            .iter()
            .any(|t| matches!(t.status.as_str(), "counter" | "error"))
    }
    pub fn describe(&self) -> String {
        let start = |t: &Trial| {
            self.initial
                .iter()
                .zip(&t.start)
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("、")
        };
        if self.proved {
            return "この開始条件で手順が安全に実行でき、終了すれば終了条件が成り立つことを証明しました。必ず終了するか、実物との対応は別に確かめてください。".into();
        }
        let mut lines = Vec::new();
        if self.trials.is_empty() {
            return "開始条件を満たす入力を候補から得られませんでした。手順の結果は未確認です。開始条件を資料と照合してください。".into();
        }
        if let Some(t) = self
            .trials
            .iter()
            .find(|t| matches!(t.status.as_str(), "counter" | "error"))
        {
            let end = self
                .outputs
                .iter()
                .zip(&t.end)
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("、");
            let detail = if t.status == "error" {
                "手順内で実行エラーが発生しました".into()
            } else {
                format!("終了時に {end} となり、終了条件が成り立ちません")
            };
            lines.push(format!("開始時に {} のとき、{detail}。この場面は元の仕事でも起こり得ますか。手順と期待のどちらを見直す必要がありますか。",start(t)));
        }
        if let Some(t) = self.trials.iter().find(|t| t.status == "invariant") {
            lines.push(format!("{} では途中の仮説「{}」が保たれませんでしたが、終了条件は満たしました。手順の誤りとは限りません。",start(t),t.invariant.as_deref().unwrap_or("不明")));
        }
        let n = self
            .trials
            .iter()
            .filter(|t| t.status == "ok" || t.status == "invariant")
            .count();
        let m = self.trials.iter().filter(|t| t.status == "limit").count();
        let examples = self
            .trials
            .iter()
            .filter(|t| t.status == "ok")
            .take(3)
            .map(start)
            .collect::<Vec<_>>();
        if n > 0 {
            lines.push(format!(
                "終了条件を満たした入力は{n}件です。{}",
                examples.join(" ／ ")
            ))
        }
        if m > 0 {
            lines.push(format!("{m}件は評価の上限に達し、終了結果は未確認です。"))
        }
        if !self.refuted() {
            lines.push("一般に成り立つかは確かめきれませんでした。仮説を見直すと次の判断が変わりますか。変わらなければ未確認の範囲を残して仕事に戻ってください。".into())
        }
        lines.join("\n")
    }
}
fn err(s: &str) -> Failure {
    Failure::Invalid(s.into())
}
fn var(name: &str) -> String {
    format!("⟨\"{name}\"⟩")
}
fn list(v: impl Iterator<Item = String>) -> String {
    format!("[{}]", v.collect::<Vec<_>>().join(","))
}

// Tokenize the permitted Python notation without evaluating Python.
struct Parser<'a> {
    lines: Vec<(usize, &'a str)>,
    pos: usize,
    inv: &'a [String],
    next_inv: usize,
    numbers: VarsN,
}
type VarsN = BTreeSet<i64>;
impl Parser<'_> {
    fn expression(&mut self, s: &str, vars: &Vars, boolean: bool) -> Result<String> {
        let mut tokens = Vec::new();
        let mut rest = s.trim();
        while !rest.is_empty() {
            let l = if ["<=", ">=", "==", "!="]
                .iter()
                .any(|op| rest.starts_with(op))
            {
                2
            } else if rest.starts_with(['+', '-', '(', ')', '<', '>']) {
                1
            } else {
                rest.find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len())
            };
            if l == 0 {
                return Err(err(
                    "手順の条件にはPythonの比較式を使います。等しいかは x == y と書きます",
                ));
            }
            if tokens.len() >= 128 {
                return Err(err("手順内の式は1式につき128トークンまでです"));
            }
            tokens.push(&rest[..l]);
            rest = rest[l..].trim_start();
        }
        self.build(&tokens, vars, boolean, 0)
    }
    fn build(&mut self, t: &[&str], vars: &Vars, boolean: bool, depth: u8) -> Result<String> {
        if depth > 32 || t.is_empty() {
            return Err(err("手順の式または括弧を確認してください"));
        }
        let sub = |this: &mut Self, t: &[&str], b| this.build(t, vars, b, depth + 1);
        let mut nesting = 0i32;
        let mut best = 10;
        let mut root = 0;
        for (i, &a) in t.iter().enumerate() {
            if a == "(" {
                nesting += 1
            }
            if a == ")" {
                nesting -= 1
            }
            if nesting < 0 {
                return Err(err("閉じ括弧が多すぎます"));
            }
            if nesting != 0 {
                continue;
            }
            let order = match a {
                "or" => 1,
                "and" => 2,
                "not" if i == 0 => 3,
                "<" | "<=" | "==" | "!=" | ">" | ">=" => 4,
                "+" | "-"
                    if i > 0
                        && !matches!(
                            t[i - 1],
                            "+" | "-" | "<" | ">" | ">=" | "<=" | "==" | "!="
                        ) =>
                {
                    5
                }
                "-" if i == 0 => 6,
                _ => continue,
            };
            if order <= best {
                best = order;
                root = i
            }
        }
        if nesting != 0 {
            return Err(err("括弧が閉じていません"));
        }
        if best == 10 && t[0] == "(" && t.last() == Some(&")") {
            return sub(self, &t[1..t.len() - 1], boolean);
        }
        if t.len() == 1 {
            if boolean {
                return match t[0] {
                    "True" => Ok(".tt".into()),
                    "False" => Ok(".ff".into()),
                    _ => Err(err("手順の条件には比較式を書いてください")),
                };
            }
            if let Ok(n) = t[0].parse::<i64>() {
                if n.unsigned_abs() > super::LIMIT as u64 {
                    return Err(err("手順の定数が範囲外です"));
                }
                self.numbers.insert(n);
                return Ok(format!("(.lit {n})"));
            }
            if vars.contains(t[0]) {
                return Ok(format!("(.lvar {})", var(t[0])));
            }
            return Err(err(&format!("手順で未定義の値です {}", t[0])));
        }
        if best == 10 || boolean != (best <= 4) {
            return Err(err("手順の整数式と条件式を確認してください"));
        }
        let b = sub(self, &t[root + 1..], best <= 3)?;
        if best == 3 {
            return Ok(format!("(.not {b})"));
        }
        if best == 6 {
            return Ok(format!("(.intBinop .sub (.lit 0) {b})"));
        }
        let a = sub(self, &t[..root], best <= 2)?;
        let op = match t[root] {
            "or" => ".or",
            "and" => ".and",
            "+" => ".intBinop .add",
            "-" => ".intBinop .sub",
            "==" => ".intCmp .eq",
            "!=" => ".intCmp .ne",
            "<" => ".intCmp .lt",
            ">" => ".intCmp .gt",
            "<=" => ".intCmp .le",
            ">=" => ".intCmp .ge",
            _ => return Err(err("扱えない演算です")),
        };
        Ok(format!("({op} {a} {b})"))
    }
    fn child(&mut self, indent: usize, vars: &mut Vars, depth: u8) -> Result<String> {
        let n = self
            .lines
            .get(self.pos)
            .ok_or_else(|| err("手順の本体がありません"))?
            .0;
        if n <= indent {
            return Err(err("字下げを確認してください"));
        }
        self.block(n, vars, depth + 1)
    }
    fn block(&mut self, indent: usize, vars: &mut Vars, depth: u8) -> Result<String> {
        if depth > 12 {
            return Err(err("手順の入れ子が深すぎます"));
        }
        let mut parts = Vec::new();
        while let Some(&(n, line)) = self.lines.get(self.pos) {
            if n < indent {
                break;
            }
            if n != indent {
                return Err(err("手順の字下げが揃っていません"));
            }
            self.pos += 1;
            let (is_loop, condition) = if let Some(c) = line.strip_prefix("if ") {
                (false, Some(c))
            } else {
                (true, line.strip_prefix("while "))
            };
            if let Some(c) = condition {
                let b = self.expression(
                    c.strip_suffix(':')
                        .ok_or_else(|| err("条件の末尾に : が必要です"))?,
                    vars,
                    true,
                )?;
                let mut yes = vars.clone();
                if is_loop {
                    let invariant = self
                        .inv
                        .get(self.next_inv)
                        .map(String::as_str)
                        .unwrap_or("True");
                    self.next_inv += 1;
                    let index = self.next_inv - 1;
                    let inv = self.expression(invariant, vars, true)?;
                    let body = self.child(indent, &mut yes, depth)?;
                    parts.push(format!("(.loop {index} {b} {inv} {body})"));
                } else {
                    let y = self.child(indent, &mut yes, depth)?;
                    let z = if self.lines.get(self.pos) == Some(&(indent, "else:")) {
                        self.pos += 1;
                        let z = self.child(indent, vars, depth)?;
                        vars.retain(|v| yes.contains(v));
                        z
                    } else {
                        ".skip".into()
                    };
                    parts.push(format!("(.branch {b} {y} {z})"));
                }
            } else {
                let (left, right) = line
                    .split_once('=')
                    .ok_or_else(|| err("代入、if、while 以外の操作は表せません"))?;
                let key = left.trim();
                if !identifier(key) {
                    return Err(err("代入先を確認してください"));
                }
                let e = self.expression(right, vars, false)?;
                parts.push(format!("(.set {} {e})", var(key)));
                vars.insert(key.to_string());
            }
        }
        parts
            .into_iter()
            .rev()
            .reduce(|rest, x| format!("(.seq {x} {rest})"))
            .ok_or_else(|| err("手順が空です"))
    }
}

impl Procedure {
    fn script(&self, pre: &str, post: &str, extra: &[&str]) -> Result<(String, Vec<String>)> {
        let mut vars: Vars = self.inputs.iter().cloned().collect();
        if vars.len() != self.inputs.len()
            || vars.len() > 32
            || vars.iter().any(|n| !identifier(n))
            || self.body.contains('\t')
            || self.body.len() > 8192
            || self.examples.len() > 32
        {
            return Err(err("手順の入力名、字下げ、長さを確認してください"));
        }
        let lines: Vec<_> = self
            .body
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| (l.len() - l.trim_start().len(), l.trim()))
            .collect();
        if lines.len() > 64 {
            return Err(err("手順本体は空行を除いて64行までです"));
        }
        let mut parser = Parser {
            lines,
            pos: 0,
            inv: &self.invariants,
            next_inv: 0,
            numbers: Default::default(),
        };
        let at = |part: &'static str| {
            move |failure| match failure {
                Failure::Invalid(reason) => Failure::Invalid(format!("{part}　{reason}")),
                other => other,
            }
        };
        let mut before = parser
            .expression(pre, &vars, true)
            .map_err(at("開始条件 left.expr"))?;
        for assumption in extra {
            before = format!(
                "(.and {before} {})",
                parser
                    .expression(assumption, &vars, true)
                    .map_err(at("追加の仮定"))?
            )
        }
        let plan = parser.block(0, &mut vars, 0).map_err(at("手順本体"))?;
        if parser.next_inv < self.invariants.len() {
            return Err(err("繰り返しと途中の条件の数を確認してください"));
        }
        let after = parser
            .expression(post, &vars, true)
            .map_err(at("終了条件 right.expr"))?;
        let mut cases = Vec::new();
        for example in &self.examples {
            if example.len() != self.inputs.len() {
                return Err(err("入力例の変数が一致しません"));
            }
            cases.push(
                self.inputs
                    .iter()
                    .map(|name| {
                        example
                            .get(name)
                            .copied()
                            .ok_or_else(|| err("入力例に値がありません"))
                    })
                    .collect::<Result<Vec<_>>>()?,
            );
        }
        // Try supplied inputs first. Small domains span the near-boundary values,
        // larger products use a deterministic sample and never imply exhaustiveness.
        let n = self.inputs.len();
        let mut values = vec![0, 1, -1];
        for &v in &parser.numbers {
            for j in [v, -v] {
                for x in [j, j - 1, j + 1] {
                    if !values.contains(&x) {
                        values.push(x)
                    }
                }
            }
        }
        if let (Some(&a), Some(&b)) = (parser.numbers.first(), parser.numbers.last()) {
            if b - a <= 32 {
                for x in a..=b {
                    if !values.contains(&x) {
                        values.push(x)
                    }
                }
            }
        }
        let count = values.len().saturating_pow(n as u32).min(128);
        if count == 128 {
            for &x in values.iter().take(12) {
                cases.push(vec![x; n])
            }
        }
        for mut i in 0..count {
            let trial = (0..n)
                .map(|_| {
                    let v = values[i % values.len()];
                    i /= values.len();
                    v
                })
                .collect();
            if !cases.contains(&trial) {
                cases.push(trial)
            }
        }
        let header = include_str!("proof.lean");
        let tail = include_str!("evaluate.lean");
        let inputs = list(self.inputs.iter().map(|v| var(v)));
        let outputs = list(vars.iter().map(|v| var(v)));
        let candidates = list(cases.iter().map(|v| list(v.iter().map(|i| i.to_string()))));
        let inv = self.invariants.len();
        let program = format!(
            "{header}\ndef pre : BExpr := {before}\ndef post : BExpr := {after}\ndef plan : Step := {plan}\ndef inputs : List Var := {inputs}\ndef outputs : List Var := {outputs}\ndef candidates : List (List Int) := {candidates}\ndef invCount : Nat := {inv}\n{tail}"
        );
        Ok((program, vars.into_iter().collect()))
    }

    pub(crate) async fn verify(
        &self,
        v: &Verifiers,
        pre: &str,
        post: &str,
        assumptions: &[&str],
    ) -> Result<Finding> {
        let (program, outputs) = self.script(pre, post, assumptions)?;
        let started = std::time::Instant::now();
        let out = v.lean(&program).await?;
        let mut f = Finding {
            initial: self.inputs.clone(),
            outputs,
            proved: false,
            trials: Vec::new(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
        if out.trim() == "no-input" {
            return Ok(f);
        }
        let bad = || Failure::Backend("invalid Lean response".into());
        for line in out.lines() {
            let mut a = line.split(' ');
            let kind = a.next().ok_or_else(bad)?;
            let input = a.next().ok_or_else(bad)?;
            let start = if input.is_empty() {
                vec![]
            } else {
                input
                    .split(',')
                    .map(str::parse)
                    .collect::<std::result::Result<_, _>>()
                    .map_err(|_| bad())?
            };
            if start.len() != self.inputs.len() {
                return Err(bad());
            }
            let status = match kind {
                "proved" if f.trials.is_empty() => {
                    f.proved = true;
                    "proved"
                }
                "trial" if !f.proved => a.next().ok_or_else(bad)?,
                _ => return Err(bad()),
            };
            let invariant = if status == "invariant" {
                let index: usize = a.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
                Some(self.invariants.get(index).ok_or_else(bad)?.clone())
            } else {
                None
            };
            let end = match status {
                "ok" | "counter" | "invariant" => {
                    let vals = a
                        .next()
                        .ok_or_else(bad)?
                        .split(',')
                        // Lean integers need not fit a JSON number.
                        .map(|s| {
                            let digits = s.strip_prefix('-').unwrap_or(s);
                            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                                return Err(bad());
                            }
                            Ok(s.to_string())
                        })
                        .collect::<Result<Vec<_>>>()?;
                    if vals.len() != f.outputs.len() {
                        return Err(bad());
                    }
                    vals
                }
                "proved" if f.proved => vec![],
                "error" | "limit" => vec![],
                _ => return Err(bad()),
            };
            if a.next().is_some() {
                return Err(bad());
            }
            f.trials.push(Trial {
                start,
                status: status.to_owned(),
                invariant,
                end,
            });
        }
        if f.trials.is_empty() {
            return Err(bad());
        }
        Ok(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn task(body: &str) -> Procedure {
        Procedure {
            inputs: vec!["x".into()],
            body: body.into(),
            invariants: vec![],
            examples: vec![],
        }
    }
    #[test]
    fn procedure_uses_one_notation_for_preconditions_assumptions_and_results() {
        let step = task("x = x + 1");
        let (start, finish) = ("x == 0", "x == 1");
        let failures = [
            step.script("(= x 0)", finish, &[]),
            step.script(start, "(= x 1)", &[]),
            step.script(start, finish, &["(= x 0)"]),
        ]
        .map(|result| match result {
            Err(Failure::Invalid(reason)) => reason,
            _ => panic!("an unreadable condition must not produce a proof"),
        });
        assert_ne!(failures[0], failures[1]);
        assert_ne!(failures[0], failures[2]);
        assert_ne!(failures[1], failures[2]);
        assert!(step.script(start, finish, &["x >= 0"]).is_ok());
        assert!(
            task(
                &"x = x + 1
"
                .repeat(65)
            )
            .script(start, finish, &[])
            .is_err()
        );
    }

    #[test]
    fn rejects_unbound_values_untrusted_code_and_ambiguous_indentation() {
        for body in [
            "x = input()",
            "x = z",
            "x = x; import os",
            "if x < 2:\n  y = 2\nx = y",
            "x = x * 2",
            " x = 3",
            "x = x\n#eval IO.println 0",
        ] {
            assert!(task(body).script("True", "x == 0", &[]).is_err(), "{body}");
        }
    }
    #[tokio::test]
    #[ignore = "requires staged Lean and LHL"]
    async fn check_actual_proofs_and_distinguish_an_invariant_from_an_end_to_end_counterexample() {
        let v = Verifiers::installed(Default::default()).unwrap();
        let start = std::time::Instant::now();
        let mut p = task("while x > 0:\n    x = x - 1");
        p.invariants.push("x >= 0".into());
        let proof = p.verify(&v, "x >= 0", "x == 0", &[]).await.unwrap();
        assert!(proof.proved, "{proof:?}");
        p.invariants[0] = "x > 0".into();
        let hint = p.verify(&v, "x >= 0", "x == 0", &[]).await.unwrap();
        assert!(
            !hint.proved && !hint.refuted() && hint.trials.iter().any(|t| t.status == "invariant"),
            "{hint:?}"
        );
        assert!(hint.describe().contains("x > 0"));
        let replay = p.verify(&v, "x > 0", "x > 0", &[]).await.unwrap();
        assert!(
            replay.refuted() && replay.trials.last().unwrap().start[0] > 0,
            "{replay:?}"
        );
        let empty = p
            .verify(&v, "x < 0 and x >= 0", "x == 0", &[])
            .await
            .unwrap();
        assert!(empty.trials.is_empty() && !empty.proved);
        let b = task("if x < 0:\n    y = 0 - x\nelse:\n    y = x\nx = y + 1")
            .verify(&v, "True", "x > 0", &[])
            .await
            .unwrap();
        assert!(b.proved, "{b:?}");
        assert_eq!(v.launches(), 5);
        println!(
            "proof={} ms, hypothesis={} ms, replay={} ms, branch={} ms, total={:?}",
            proof.elapsed_ms,
            hint.elapsed_ms,
            replay.elapsed_ms,
            b.elapsed_ms,
            start.elapsed()
        );
    }
}
