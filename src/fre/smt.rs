//! Frame one SMT-LIB term. Z3 owns operator semantics, arities and type checking.
use super::Failure;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Kind {
    Int,
    Real,
    Bool,
}

pub(crate) type Types = BTreeMap<String, Kind>;
pub(crate) fn identifier(s: &str) -> bool {
    s.len() <= 128
        && s.chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !matches!(
            s,
            "true"
                | "false"
                | "and"
                | "or"
                | "not"
                | "ite"
                | "True"
                | "False"
                | "while"
                | "if"
                | "else"
                | "elif"
        )
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Expr {
    pub(super) text: String,
    pub(crate) names: BTreeSet<String>,
}

impl Expr {
    // Only a top-level conjunction makes its children premises.
    pub(crate) fn assumes(&self, other: &Self) -> bool {
        let mut conjunct = true;
        let mut stack = Vec::new();
        let mut start = 0;
        for token in self.text.split_whitespace() {
            let end = start + token.len();
            if token == "(" {
                stack.push((start, conjunct));
                conjunct &= self.text[end..].starts_with(" and ");
            } else if token == ")" {
                let (from, parent) = stack.pop().expect("balanced term");
                if parent && self.text[from..end] == other.text {
                    return true;
                }
                conjunct = parent;
            } else if conjunct && token != "and" && token == other.text {
                return true;
            }
            start = end + 1;
        }
        false
    }
}

fn command(s: &str) -> bool {
    matches!(
        s,
        "assert"
            | "exit"
            | "push"
            | "pop"
            | "reset"
            | "reset-assertions"
            | "echo"
            | "include"
            | "eval"
            | "apply"
            | "simplify"
            | "help"
            | "display"
            | "load"
            | "maximize"
            | "minimize"
            | "query"
            | "rule"
    ) || ["set-", "get-", "check-", "declare-", "define-", "assert-"]
        .iter()
        .any(|prefix| s.starts_with(prefix))
}

pub(crate) fn term(s: &str, types: &mut Types, field: &str) -> Result<Expr, Failure> {
    let invalid = |message: &str| Failure::Invalid(format!("{field}　{message}"));
    if s.len() > 8192 {
        return Err(invalid("式は8192バイトまでです"));
    }
    // Reject commands before tokenizing '-' as subtraction (check-sat).
    for part in s.split('(').skip(1) {
        let head = part
            .trim_start()
            .split(|c: char| c.is_whitespace() || c == ')')
            .next()
            .unwrap_or_default();
        if command(head) {
            return Err(invalid(&format!("命令 {head} は書けません")));
        }
    }
    let converted = super::infix::translate(s).map_err(|e| match e {
        Failure::Invalid(why) => invalid(&why),
        other => other,
    })?;
    let s = converted.as_deref().unwrap_or(s);
    // No comments, annotations, quoted symbols, strings or private @ names:
    // parentheses and whitespace are always unambiguous token boundaries.
    if let Some(c) = s
        .chars()
        .find(|c| !c.is_whitespace() && !c.is_alphanumeric() && !"_()+-*/%<>=.?!^~&$".contains(*c))
    {
        return Err(invalid(&format!("式に使えない文字「{c}」があります")));
    }
    let body = s.replace('(', " ( ").replace(')', " ) ");
    let mut words = Vec::new();
    let mut names = BTreeSet::new();
    let mut frames: Vec<(&str, usize)> = vec![];
    for token in body.split_whitespace() {
        if frames.is_empty() && !words.is_empty() {
            return Err(invalid("式を一つだけ書いてください"));
        }
        let mut word = token.to_owned();
        if token == ")" {
            match frames.pop() {
                None => return Err(invalid("閉じ括弧が多すぎます")),
                Some(("", _)) => return Err(invalid("空の括弧があります")),
                _ => {}
            }
        } else if token == "(" {
            if let Some((_, n)) = frames.last_mut() {
                *n += 1;
            }
            frames.push(("", 0));
        } else if let Some((head, _)) = frames
            .last_mut()
            .filter(|(head, n)| head.is_empty() && *n == 0)
        {
            if command(token) {
                return Err(invalid(&format!("命令 {token} は書けません")));
            }
            *head = token;
        } else {
            // Hints for omitted variable declarations only. Never reject an
            // operator or a declared sort based on these defaults.
            let boolean = frames.last_mut().is_none_or(|(head, n)| {
                *n += 1;
                matches!(*head, "and" | "or" | "not" | "=>" | "xor") || (*head == "ite" && *n == 1)
            });
            // Strict SMT-LIB avoids implicit Bool-to-Int coercions. Spell
            // negative integer literals as standard unary negation.
            if let Some(digits) = token
                .strip_prefix('-')
                .filter(|s| !s.is_empty() && super::infix::numeral(s))
            {
                word = format!("( - {digits} )");
            } else if identifier(token) {
                names.insert(token.to_owned());
                types.entry(token.to_owned()).or_insert(if boolean {
                    Kind::Bool
                } else {
                    Kind::Int
                });
                if !token.is_ascii() {
                    word = format!("|{token}|");
                }
            }
        }
        words.push(word);
    }
    if !frames.is_empty() {
        return Err(invalid("閉じ括弧が足りません"));
    }
    if words.is_empty() {
        return Err(invalid("式が空です"));
    }
    let has_real = types.values().any(|kind| *kind == Kind::Real);
    if !has_real && words.iter().any(|w| w == "/") {
        return Err(invalid(
            "/ を使うときは、量の変数を実数（Real）にしてください。整数の商には // または div を使います。",
        ));
    }
    Ok(Expr {
        text: if has_real || words.iter().any(|w| matches!(w.as_str(), "max" | "min")) {
            promote_reals(&words, types)?
        } else {
            words.join(" ")
        },
        names,
    })
}

// Strict SMT-LIB keeps truth values out of arithmetic. Convert only numeric
// operands of a mixed operation, leaving indices, div and mod as integers.
fn promote_reals(words: &[String], types: &Types) -> Result<String, Failure> {
    let invalid = || Failure::Invalid("実数式を確認してください".into());
    let mut stack = Vec::<(&str, Vec<(String, bool)>)>::new();
    let mut iter = words.iter().map(String::as_str);
    while let Some(token) = iter.next() {
        let value = match token {
            "(" => {
                stack.push((iter.next().ok_or_else(invalid)?, Vec::new()));
                continue;
            }
            ")" => {
                let (op, mut args) = stack.pop().ok_or_else(invalid)?;
                let numeric = matches!(op, "+" | "-" | "*" | "/" | "ite" | "max" | "min");
                let mixed = op == "/" || args.iter().any(|(_, real)| *real);
                if mixed && (numeric || matches!(op, "=" | "distinct" | "<" | "<=" | ">" | ">=")) {
                    for (s, real) in args.iter_mut().skip(usize::from(op == "ite")) {
                        if !*real {
                            *s = format!("( to_real {s} )");
                        }
                    }
                }
                let expr = if matches!(op, "max" | "min") {
                    let [(a, _), (b, _)] = args.as_slice() else {
                        return Err(Failure::Invalid(
                            "max と min には二つの式を指定してください".into(),
                        ));
                    };
                    // Infer the result sort from the operands. Fixed Int
                    // parameters silently truncate reals. Private bindings
                    // keep nested extrema linear in the size of the input.
                    let cmp = if op == "max" { ">=" } else { "<=" };
                    format!("( let ( ( @a {a} ) ( @b {b} ) ) ( ite ( {cmp} @a @b ) @a @b ) )")
                } else {
                    let args = args
                        .into_iter()
                        .map(|(s, _)| s)
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("( {op} {args} )")
                };
                if expr.len() > 32768 {
                    return Err(Failure::Invalid("型変換後の式が長すぎます".into()));
                }
                (expr, (numeric && mixed) || op == "to_real")
            }
            name => (
                name.to_owned(),
                name.contains('.') || types.get(name.trim_matches('|')) == Some(&Kind::Real),
            ),
        };
        if let Some((_, args)) = stack.last_mut() {
            args.push(value);
        } else {
            return Ok(value.0);
        }
    }
    Err(Failure::Invalid("実数式を確認してください".into()))
}
