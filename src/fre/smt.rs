//! Frame one SMT-LIB term. Z3 owns operator semantics, arities and type checking.
use super::Failure;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Kind {
    Int,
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
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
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
    Ok(Expr {
        text: words.join(" "),
        names,
    })
}
