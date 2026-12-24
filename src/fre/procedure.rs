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
    #[serde(default)]
    pub fixed: bool,
    #[serde(default)]
    pub unused_invariants: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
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
        let mut lines = Vec::new();
        if self.unused_invariants > 0 {
            lines.push(format!(
                "procedure.invariants の末尾{}件は対応する while がなく未確認です。",
                self.unused_invariants
            ));
        }
        if self.proved {
            lines.push("この開始条件で手順が安全に実行でき、終了すれば終了条件が成り立つことを証明しました。必ず終了するか、実物との対応は別に確かめてください。".into());
            return lines.join("\n");
        }
        if let Some(note) = &self.note {
            lines.push(note.clone());
        }
        if self.trials.is_empty() {
            lines.push("開始条件を満たす入力が候補になく、結果は未確認です。procedure.examples に条件に合う入力例を指定できます。".into());
            return lines.join("\n");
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
        if self.fixed && n > 0 {
            lines.push(format!(
                "開始条件と仮定で入力が決まっています。この入力では成り立ちます。{}",
                start(&self.trials[0])
            ));
        } else if n > 0 {
            lines.push(format!(
                "終了条件を満たした入力は{n}件です。{}",
                examples.join(" ／ ")
            ))
        }
        if m > 0 {
            lines.push(format!("{m}件は評価の上限に達し、終了結果は未確認です。"))
        }
        if !self.refuted() && !(self.fixed && n > 0) {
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
    pending: Vec<String>,
    temp: usize,
    // Only direct constraints from the precondition and its conjunctions.
    bounds: std::collections::BTreeMap<String, (Option<i64>, Option<i64>)>,
}
type VarsN = BTreeSet<i64>;
fn arguments<'a>(tokens: &'a [&'a str], prefix: bool) -> Result<Vec<&'a [&'a str]>> {
    let mut args = vec![];
    let (mut depth, mut start) = (0i32, 0);
    for (i, &token) in tokens.iter().enumerate() {
        if token == "(" {
            depth += 1;
        }
        if token == ")" {
            depth -= 1;
        }
        if depth < 0 {
            return Err(err("引数の閉じ括弧が多すぎます"));
        }
        if depth == 0 && (prefix || token == ",") {
            args.push(&tokens[start..i + usize::from(prefix)]);
            start = i + 1;
        }
    }
    if depth != 0 {
        return Err(err("引数の括弧が閉じていません"));
    }
    if !prefix {
        args.push(&tokens[start..]);
    }
    Ok(args)
}

impl Parser<'_> {
    fn record_bound(&mut self, l: &[&str], op: &str, r: &[&str]) {
        let (name, r, op) = match (l, r) {
            ([n], v) if identifier(n) => (*n, v, op),
            (v, [n]) if identifier(n) => (
                *n,
                v,
                match op {
                    "<" => ">",
                    "<=" => ">=",
                    ">" => "<",
                    ">=" => "<=",
                    x => x,
                },
            ),
            _ => return,
        };
        let Some(n) = (match r {
            [n] => n.parse::<i64>().ok(),
            ["-", n] => n.parse::<i64>().ok().and_then(i64::checked_neg),
            _ => None,
        }) else {
            return;
        };
        let (lo, hi) = self.bounds.entry(name.into()).or_default();
        if matches!(op, "==" | ">=" | ">") {
            let x = n.saturating_add(i64::from(op == ">"));
            *lo = Some(lo.map_or(x, |a| a.max(x)));
        }
        if matches!(op, "==" | "<=" | "<") {
            let x = n.saturating_sub(i64::from(op == "<"));
            *hi = Some(hi.map_or(x, |a| a.min(x)));
        }
    }

    fn expression(&mut self, s: &str, vars: &Vars, boolean: bool, initial: bool) -> Result<String> {
        let mut tokens = Vec::new();
        let mut rest = s.trim();
        while !rest.is_empty() {
            let l = if ["<=", ">=", "==", "!=", "//"]
                .iter()
                .any(|op| rest.starts_with(op))
            {
                2
            } else if rest.starts_with(['+', '-', '(', ')', '<', '>', '*', '%', ',', '=']) {
                1
            } else {
                rest.find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len())
            };
            if rest.starts_with('/') && l != 2 {
                return Err(err("整数の割り算は // と正の整数定数を使ってください"));
            }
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
        if tokens.is_empty() {
            return Err(err("式が空です"));
        }
        let value = self.build(&tokens, vars, boolean, 0, initial)?;
        if boolean && !self.pending.is_empty() {
            return Err(err(
                "max と min は代入の右辺に書き、条件では代入した変数を使ってください",
            ));
        }
        Ok(value)
    }
    fn build(
        &mut self,
        t: &[&str],
        vars: &Vars,
        boolean: bool,
        depth: u8,
        initial: bool,
    ) -> Result<String> {
        if depth > 32 || t.is_empty() {
            return Err(err("手順の式または括弧を確認してください"));
        }
        let sub = |this: &mut Self, t: &[&str], b| this.build(t, vars, b, depth + 1, false);
        // Saved procedures sometimes use prefix comparisons for conditions.
        // Translate only unambiguous forms into the same LHL constructors.
        if boolean && t.first() == Some(&"(") && t.last() == Some(&")") {
            if let ["(", op @ ("=" | "<" | ">" | "<=" | ">="), a, b, ")"] = t {
                return self.build(
                    &[a, if *op == "=" { "==" } else { op }, b],
                    vars,
                    true,
                    depth + 1,
                    initial,
                );
            }
            if matches!(t.get(1), Some(&"and" | &"or")) {
                let terms = arguments(&t[2..t.len() - 1], true)?;
                let mut parts = terms
                    .into_iter()
                    .map(|part| self.build(part, vars, true, depth + 1, initial && t[1] == "and"))
                    .collect::<Result<Vec<_>>>()?;
                let first = parts.pop().ok_or_else(|| err("比較式がありません"))?;
                return Ok(parts
                    .into_iter()
                    .fold(first, |a, b| format!("(.{} {b} {a})", t[1])));
            }
        }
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
                            "+" | "-" | "*" | "//" | "%" | "<" | ">" | ">=" | "<=" | "==" | "!="
                        ) =>
                {
                    5
                }
                "*" | "//" | "%" => 6,
                "-" if i == 0 => 7,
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
            return self.build(&t[1..t.len() - 1], vars, boolean, depth + 1, initial);
        }
        if !boolean
            && best == 10
            && matches!(t[0], "min" | "max")
            && t.get(1) == Some(&"(")
            && t.last() == Some(&")")
        {
            let args = arguments(&t[2..t.len() - 1], false)?;
            if args.len() < 2 {
                return Err(err("min と max には二つ以上の引数が必要です"));
            }
            let mut a = sub(self, args[0], false)?;
            for arg in &args[1..] {
                let b = sub(self, arg, false)?;
                self.temp += 1;
                let target = var(&format!("@{}", self.temp));
                let cmp = if t[0] == "max" { "ge" } else { "le" };
                self.pending.push(format!(
                    "(.branch (.intCmp .{cmp} {a} {b}) (.set {target} {a}) (.set {target} {b}))"
                ));
                a = format!("(.lvar {target})");
            }
            return Ok(a);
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
        if initial && best == 4 {
            self.record_bound(&t[..root], t[root], &t[root + 1..]);
        }
        if matches!(t[root], "//" | "%")
            && !(root + 2 == t.len() && t[root + 1].parse::<i64>().is_ok_and(|n| n > 0))
        {
            return Err(err(
                "// と % の除数は正の整数定数に限ります。負の除数ではPythonと結果が異なります",
            ));
        }
        let conjunction = initial && t[root] == "and";
        let b = self.build(&t[root + 1..], vars, best <= 3, depth + 1, conjunction)?;
        if best == 3 {
            return Ok(format!("(.not {b})"));
        }
        if best == 7 {
            return Ok(format!("(.intBinop .sub (.lit 0) {b})"));
        }
        let a = self.build(&t[..root], vars, best <= 2, depth + 1, conjunction)?;
        let op = match t[root] {
            "or" => ".or",
            "and" => ".and",
            "*" => ".intBinop .mul",
            "//" => ".intBinop .div",
            "%" => ".intBinop .mod",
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
    fn branch(&mut self, c: &str, indent: usize, vars: &mut Vars, depth: u8) -> Result<String> {
        let b = self.expression(
            c.strip_suffix(':')
                .ok_or_else(|| err("条件の末尾に : が必要です"))?,
            vars,
            true,
            false,
        )?;
        let mut yes = vars.clone();
        let y = self.child(indent, &mut yes, depth)?;
        let z = match self.lines.get(self.pos).copied() {
            Some((n, "else:")) if n == indent => {
                self.pos += 1;
                self.child(indent, vars, depth)?
            }
            Some((n, line)) if n == indent && line.starts_with("elif ") => {
                self.pos += 1;
                self.branch(&line[5..], indent, vars, depth + 1)?
            }
            _ => ".skip".into(),
        };
        vars.retain(|v| yes.contains(v));
        Ok(format!("(.branch {b} {y} {z})"))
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
            if let Some(c) = line.strip_prefix("if ") {
                parts.push(self.branch(c, indent, vars, depth)?);
            } else if let Some(c) = line.strip_prefix("while ") {
                let b = self.expression(
                    c.strip_suffix(':')
                        .ok_or_else(|| err("条件の末尾に : が必要です"))?,
                    vars,
                    true,
                    false,
                )?;
                let mut yes = vars.clone();

                let invariant = self
                    .inv
                    .get(self.next_inv)
                    .map(String::as_str)
                    .unwrap_or("True");
                self.next_inv += 1;
                let index = self.next_inv - 1;
                let inv = self
                    .expression(invariant, vars, true, false)
                    .map_err(|e| err(&format!("invariants[{index}]　{e}")))?;
                let body = self.child(indent, &mut yes, depth)?;
                parts.push(format!("(.loop {index} {b} {inv} {body})"));
            } else {
                let (left, right) = line
                    .split_once('=')
                    .ok_or_else(|| err("代入、if、while 以外の操作は表せません"))?;
                let key = left.trim();
                if !identifier(key) {
                    return Err(err("代入先を確認してください"));
                }
                let e = self.expression(right, vars, false, false)?;
                parts.append(&mut self.pending);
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

#[derive(Debug)]
struct Program {
    source: String,
    outputs: Vec<String>,
    fixed: bool,
    unused_invariants: usize,
}
impl Procedure {
    fn script(&self, pre: &str, post: &str, extra: &[&str]) -> Result<Program> {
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
        if lines.len() > 128 {
            return Err(err("手順本体は空行を除いて128行までです"));
        }
        let mut parser = Parser {
            lines,
            pos: 0,
            inv: &self.invariants,
            next_inv: 0,
            numbers: Default::default(),
            pending: Vec::new(),
            temp: 0,
            bounds: Default::default(),
        };
        let at = |part: &'static str| {
            move |failure| match failure {
                Failure::Invalid(reason) => Failure::Invalid(format!("{part}　{reason}")),
                other => other,
            }
        };
        let mut before = parser
            .expression(pre, &vars, true, true)
            .map_err(at("開始条件 left.expr"))?;
        for (i, assumption) in extra.iter().enumerate() {
            before = format!(
                "(.and {before} {})",
                parser
                    .expression(assumption, &vars, true, true)
                    .map_err(|e| err(&format!("追加の仮定 assumptions[{i}].expr　{e}")))?
            )
        }
        let plan = parser.block(0, &mut vars, 0).map_err(|e| {
            let line = self
                .body
                .lines()
                .enumerate()
                .filter(|(_, s)| !s.trim().is_empty())
                .nth(parser.pos.saturating_sub(1))
                .map_or(1, |(i, _)| i + 1);
            err(&format!("手順本体 procedure.body の{line}行目　{e}"))
        })?;
        // Hints about loops are not assumptions of the end-to-end claim.
        let inv = self.invariants.len().min(parser.next_inv);
        let after = parser
            .expression(post, &vars, true, false)
            .map_err(at("終了条件 right.expr"))?;
        if after == ".tt" {
            return Err(err(
                "終了条件 right.expr が True だけです。確かめる条件を書いてください",
            ));
        }
        let mut cases = Vec::new();
        for (index, example) in self.examples.iter().enumerate() {
            // Only inputs initialize the state. Recompute intermediate and
            // output values even if an example includes the model's guesses.
            if let Some(name) = example.keys().find(|k| !vars.contains(*k)) {
                return Err(err(&format!(
                    "procedure.examples[{index}] の {name} は入力にも手順にもありません"
                )));
            }
            cases.push(
                self.inputs
                    .iter()
                    .map(|name| {
                        example.get(name).copied().ok_or_else(|| {
                            err(&format!(
                                "procedure.examples[{index}] に入力 {name} がありません"
                            ))
                        })
                    })
                    .collect::<Result<Vec<_>>>()?,
            );
        }
        // Try supplied inputs first. Small domains span the near-boundary values,
        // larger products use a deterministic sample and never imply exhaustiveness.
        let n = self.inputs.len();
        let bounds: Vec<_> = self
            .inputs
            .iter()
            .map(|name| parser.bounds.get(name).copied().unwrap_or_default())
            .collect();
        let fixed = bounds.iter().all(|(lo, hi)| lo.is_some() && lo == hi);
        let candidate = |i: usize, value: i64| {
            let (lo, hi) = bounds[i];
            value
                .max(lo.unwrap_or(i64::MIN))
                .min(hi.unwrap_or(i64::MAX))
        };
        let mut values = vec![0, 1, -1];
        for &v in &parser.numbers {
            for j in [v, -v] {
                for x in [j, j.saturating_sub(1), j.saturating_add(1)] {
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
                let row = (0..n).map(|i| candidate(i, x)).collect();
                if !cases.contains(&row) {
                    cases.push(row);
                }
            }
        }
        for mut i in 0..count {
            let trial = (0..n)
                .map(|index| {
                    let v = values[i % values.len()];
                    i /= values.len();
                    candidate(index, v)
                })
                .collect();
            if !cases.contains(&trial) {
                cases.push(trial)
            }
        }
        let header = include_str!("proof.lean");
        let inputs = list(self.inputs.iter().map(|v| var(v)));
        let outputs = list(vars.iter().map(|v| var(v)));
        let candidates = list(cases.iter().map(|v| list(v.iter().map(|i| i.to_string()))));
        let program = format!(
            "{header}\ndef pre : BExpr := {before}\ndef post : BExpr := {after}\ndef plan : Step := {plan}\ndef inputs : List Var := {inputs}\ndef outputs : List Var := {outputs}\ndef candidates : List (List Int) := {candidates}\ndef invCount : Nat := {inv}\n"
        );
        Ok(Program {
            source: program,
            outputs: vars.into_iter().collect(),
            fixed,
            unused_invariants: self.invariants.len() - inv,
        })
    }

    pub(crate) async fn verify(
        &self,
        v: &Verifiers,
        pre: &str,
        post: &str,
        assumptions: &[&str],
    ) -> Result<Finding> {
        let Program {
            source: program,
            outputs,
            fixed,
            unused_invariants,
        } = self.script(pre, post, assumptions)?;
        let started = std::time::Instant::now();
        let out = v
            .lean(&format!("{program}{}", include_str!("evaluate.lean")))
            .await?;
        let mut f = Finding {
            initial: self.inputs.clone(),
            outputs,
            proved: false,
            fixed,
            unused_invariants,
            note: None,
            trials: Vec::new(),
            elapsed_ms: 0,
        };
        let bad = || Failure::Backend("invalid Lean response".into());
        for line in out.lines().filter(|&line| line != "no-input") {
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
            if kind != "trial" {
                return Err(bad());
            }
            let status = a.next().ok_or_else(bad)?;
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
        if f.trials.is_empty() && out.trim() != "no-input" {
            return Err(bad());
        }
        // No universal claim follows from a single fixed input. Keep the
        // concrete evidence even if proof search exhausts its budget.
        if !f.refuted() && !f.fixed {
            let proof = v
                .lean(&format!("{program}{}", include_str!("prove.lean")))
                .await;
            f.finish_proof(proof)?;
        }
        f.elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(f)
    }
}
impl Finding {
    fn finish_proof(&mut self, proof: Result<String>) -> Result<()> {
        match proof.as_deref() {
            Ok(text) if text.trim() == "proved" => self.proved = !self.trials.is_empty(),
            Ok(text) if text.trim() == "unproved" => {}
            Err(Failure::Unknown("cancelled")) => return Err(Failure::Unknown("cancelled")),
            Err(Failure::Unknown("verifier deadline exceeded")) => {
                self.note = Some("証明の時間切れです。具体例の結果を示します。".into())
            }
            _ => self.note = Some("証明が途中で終了しました。具体例の結果を示します。".into()),
        }
        Ok(())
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
            step.script("x = 0", finish, &[]),
            step.script(start, "x = 1", &[]),
            step.script(start, finish, &["x = 0"]),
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
                .repeat(129)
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
            "x = x // -2",
            "x = x % 0",
            "x = x / 2",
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
        assert_eq!(v.launches(), 9);
        println!(
            "proof={} ms, hypothesis={} ms, replay={} ms, branch={} ms, total={:?}",
            proof.elapsed_ms,
            hint.elapsed_ms,
            replay.elapsed_ms,
            b.elapsed_ms,
            start.elapsed()
        );
    }

    #[test]
    fn failure_points_to_the_statement_and_an_empty_post_is_not_a_proof() {
        let reason = task("x = 1\nx = x // -3")
            .script("True", "x == 0", &[])
            .unwrap_err()
            .to_string();
        assert!(
            reason.contains("2行目") && reason.contains("正の整数"),
            "{reason}"
        );
        for end in ["", "True", "(True)"] {
            assert!(task("x = 1").script("True", end, &[]).is_err());
        }
    }

    #[tokio::test]
    #[ignore = "requires staged Lean and LHL"]
    async fn compound_allocation_proves_and_double_allocation_returns_the_first_counterexample() {
        let v = Verifiers::installed(Default::default()).unwrap();
        let mut p = task(
            "take = want\nif take > stock:\n    take = stock\nstock = stock - take\nback = want - take",
        );
        p.inputs = vec!["stock".into(), "want".into()];
        let pre = "stock >= 0 and want >= 0";
        let post = "stock >= 0 and back >= 0";
        let result = p.verify(&v, pre, post, &[]).await.unwrap();
        assert!(result.proved, "{result:?}");
        assert_eq!(v.launches(), 2);
        p.body.push_str("\nstock = stock - take");
        let counter = p.verify(&v, pre, post, &[]).await.unwrap();
        assert!(counter.refuted() && !counter.proved);
        assert_eq!(v.launches(), 3);
        let disjunction = task("x = x * 2")
            .verify(&v, "x < 0 or x > 0", "x != 0", &[])
            .await
            .unwrap();
        assert!(disjunction.proved, "{disjunction:?}");
    }

    #[tokio::test]
    #[ignore = "requires staged Lean and LHL"]
    async fn fixed_inputs_and_examples_survive_without_a_general_proof() {
        let v = Verifiers::installed(Default::default()).unwrap();
        let p = task(
            "if x > 0:\n    y = 0\nelif x == -7:\n    y = max(-9, x, min(x, -8))\nelse:\n    y = 1\nq = y // 3\nr = y % 3",
        );
        let result = p
            .verify(&v, "x == -7", "q == -3 and r == 2 and q * 3 + r == y", &[])
            .await
            .unwrap();
        assert!(
            result.fixed
                && !result.proved
                && !result.refuted()
                && result.describe().contains("この入力では成り立ちます"),
            "{result:?}"
        );
        let mut guessed = task("y = x + 1");
        guessed
            .examples
            .push(Witness::from([("x".into(), 1), ("y".into(), 100)]));
        guessed.invariants.push("x > 0".into());
        let wrong = guessed.verify(&v, "x == 1", "y == 100", &[]).await.unwrap();
        assert!(
            wrong.refuted()
                && wrong.describe().contains("未確認")
                && wrong.describe().contains("y=2"),
            "{wrong:?}"
        );
        let mut p = task("while x > 0:\n    x = x - 1");
        p.invariants.push("x >= 0 and x <= 700".into());
        let mut f = p
            .verify(&v, "x >= 0 and x <= 700", "x == 0", &[])
            .await
            .unwrap();
        assert!(
            f.proved
                && f.trials
                    .iter()
                    .any(|t| t.start == [700] && t.status == "ok"),
            "{f:?}"
        );
        let count = f.trials.len();
        for failure in [
            Failure::Unknown("verifier deadline exceeded"),
            Failure::Backend("failed".into()),
        ] {
            f.proved = false;
            f.finish_proof(Err(failure)).unwrap();
            assert_eq!(f.trials.len(), count);
            assert!(
                !f.proved
                    && f.describe().contains("具体例の結果")
                    && f.describe().contains("終了条件を満たした入力")
            );
        }
        let fixed = p
            .verify(&v, "(and (<= x 780) (>= x 0))", "(= x 0)", &["(= x 620)"])
            .await
            .unwrap();
        assert!(
            fixed.fixed
                && !fixed.proved
                && fixed.trials.len() == 1
                && fixed.trials[0].status == "ok",
            "{fixed:?}"
        );
    }
}
