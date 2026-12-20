//! Read a single, typed SMT-LIB term. Only the internal AST reaches the solver.
use super::{Expr, Failure, LIMIT};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
        )
}
fn invalid() -> Failure {
    Failure::Invalid("SMT-LIB の式、変数の型、引数または範囲を確認してください".into())
}
pub(crate) fn term(s: &str, types: &mut Types) -> Result<Expr, Failure> {
    if s.len() > 8192 {
        return Err(invalid());
    }
    let body = s.replace('(', " ( ").replace(')', " ) ");
    let tokens = body.split_whitespace().collect::<Vec<_>>();
    if tokens.len() > 1024 {
        return Err(invalid());
    }
    let mut rest = tokens.as_slice();
    let e = parse(&mut rest, Kind::Bool, types, 0)?;
    if !rest.is_empty() {
        return Err(invalid());
    }
    Ok(e)
}

fn parse(
    tokens: &mut &[&str],
    expected: Kind,
    types: &mut Types,
    depth: u8,
) -> Result<Expr, Failure> {
    use Kind::*;
    if depth > 24 {
        return Err(invalid());
    }
    let (&first, after) = tokens.split_first().ok_or_else(invalid)?;
    *tokens = after;
    if first != "(" {
        if matches!(first, "true" | "false") && expected == Bool {
            return Ok(Expr::apply(
                "eq",
                vec![Expr::Integer(1), Expr::Integer((first == "true") as i64)],
            ));
        }
        if let Ok(n) = first.parse::<i64>() {
            if expected != Int || n.unsigned_abs() > LIMIT as u64 {
                return Err(invalid());
            }
            return Ok(Expr::Integer(n));
        }
        if !identifier(first) || *types.entry(first.to_owned()).or_insert(expected) != expected {
            return Err(invalid());
        }
        let v = Expr::Name(first.into());
        return Ok(if expected == Bool {
            Expr::apply("eq", vec![v, Expr::Integer(1)])
        } else {
            v
        });
    }
    let (&head, after) = tokens.split_first().ok_or_else(invalid)?;
    *tokens = after;
    let (op, kind, output, n) = match head {
        "and" | "or" => (head, Bool, Bool, 0),
        "not" => ("not", Bool, Bool, 1),
        "=>" => ("implies", Bool, Bool, 2),
        "=" => {
            let first = tokens.first().ok_or_else(invalid)?;
            let is_bool = types.get(*first) == Some(&Bool)
                || matches!(*first, "true" | "false")
                || (*first == "("
                    && tokens.get(1).is_some_and(|t| {
                        matches!(
                            *t,
                            "and" | "or" | "not" | "=>" | "=" | "<" | "<=" | ">" | ">="
                        )
                    }));
            ("eq", if is_bool { Bool } else { Int }, Bool, 2)
        }
        "<" => ("lt", Int, Bool, 2),
        "<=" => ("le", Int, Bool, 2),
        ">" => ("gt", Int, Bool, 2),
        ">=" => ("ge", Int, Bool, 2),
        "+" => ("sum", Int, Int, 0),
        "-" => ("sub", Int, Int, 2),
        "ite" => ("ite", expected, expected, 3),
        _ => return Err(invalid()),
    };
    if expected != output {
        return Err(invalid());
    }
    let mut args = vec![];
    while tokens.first() != Some(&")") {
        let sort = if op == "ite" && args.is_empty() {
            Bool
        } else {
            kind
        };
        let arg = parse(tokens, sort, types, depth + 1)?;
        args.push(if op == "eq" && sort == Bool {
            Expr::apply("ite", vec![arg, Expr::Integer(1), Expr::Integer(0)])
        } else {
            arg
        });
    }
    *tokens = &tokens[1..];
    if op == "sub" && args.len() == 1 {
        args.insert(0, Expr::Integer(0))
    }
    if (n == 0 && args.len() < 2) || (n > 0 && args.len() != n) {
        return Err(invalid());
    }
    Ok(Expr::apply(op, args))
}
