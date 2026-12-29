//! Share the token boundaries and precedence of numeric conditions. No Python is run.
use super::{Failure, smt::identifier};
type Result<T> = std::result::Result<T, Failure>;
fn err(text: &str) -> Failure {
    Failure::Invalid(text.into())
}

pub(super) fn arguments<'a>(tokens: &'a [&'a str], prefix: bool) -> Result<Vec<&'a [&'a str]>> {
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

pub(super) fn numeral(s: &str) -> bool {
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    digits(s)
        || s.split_once('.')
            .is_some_and(|(a, b)| digits(a) && digits(b))
}

pub(super) fn tokens(s: &str, limit: usize) -> Result<Vec<&str>> {
    let mut tokens = Vec::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        let l = if ["<=", ">=", "==", "!=", "//"]
            .iter()
            .any(|op| rest.starts_with(op))
        {
            2
        } else if rest.starts_with(['+', '-', '(', ')', '<', '>', '*', '/', '%', ',', '=']) {
            1
        } else {
            rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
                .unwrap_or(rest.len())
        };
        if l == 0 {
            return Err(err("Pythonの整数式または比較式を確認してください"));
        }
        if tokens.len() >= limit {
            return Err(err(&format!("式は{limit}トークンまでです")));
        }
        tokens.push(&rest[..l]);
        rest = rest[l..].trim_start();
    }
    if tokens.is_empty() {
        return Err(err("式が空です"));
    }

    Ok(tokens)
}

pub(super) fn root(t: &[&str]) -> Result<(u8, usize)> {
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
                        "+" | "-" | "*" | "/" | "//" | "%" | "<" | ">" | ">=" | "<=" | "==" | "!="
                    ) =>
            {
                5
            }
            "*" | "/" | "//" | "%" => 6,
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

    Ok((best, root))
}

// Only opt into infix syntax for a positive signal. In particular, leave
// complete SMT-LIB applications and their signed literals to Z3.
pub(super) fn translate(s: &str) -> Result<Option<String>> {
    let s = s.trim();
    // A quoted/annotated term or a command must still pass through the
    // single-term check, even when the alternate notation cannot read it.
    let Ok(t) = tokens(s, 2048) else {
        return Ok(None);
    };
    if !t
        .iter()
        .any(|a| matches!(*a, "True" | "False" | "==" | "!=" | "//" | "%"))
        && t.first() != Some(&"not")
        && !t.windows(2).any(|pair| {
            (pair[0] == ")" || identifier(pair[0]) || numeral(pair[0]))
                && matches!(
                    pair[1],
                    "<" | ">" | "<=" | ">=" | "and" | "or" | "+" | "-" | "*" | "/"
                )
        })
    {
        return Ok(None);
    }
    // A signed numeral in (not (< x -1)) can look like subtraction.
    // Preserve prefix terms with a nested operator as well as direct ones.
    if t.windows(2).any(|pair| {
        pair[0] == "("
            && matches!(
                pair[1],
                "=" | "<"
                    | ">"
                    | "<="
                    | ">="
                    | "and"
                    | "or"
                    | "+"
                    | "*"
                    | "/"
                    | "ite"
                    | "distinct"
                    | "div"
                    | "mod"
                    | "xor"
                    | "let"
            )
    }) {
        return Ok(None);
    }
    convert(&t, 0).map(Some)
}

fn convert(t: &[&str], depth: usize) -> Result<String> {
    if t.is_empty() || depth > 64 {
        return Err(err("式の長さと括弧を確認してください"));
    }
    let sub = |arg: &[&str]| convert(arg, depth + 1);
    if let [one] = t {
        return match *one {
            "True" => Ok("true".into()),
            "False" => Ok("false".into()),
            s if identifier(s) || numeral(s) => Ok(s.into()),
            _ => Err(err("変数名か数値が必要です")),
        };
    }
    let (order, i) = root(t)?;
    if order == 10 {
        if t[0] == "(" && t.last() == Some(&")") {
            return sub(&t[1..t.len() - 1]);
        }
        if matches!(t[0], "max" | "min") && t[1] == "(" && t.last() == Some(&")") {
            let args = arguments(&t[2..t.len() - 1], false)?;
            if args.len() < 2 {
                return Err(err("max と min には二つ以上の引数が必要です"));
            }
            let cmp = if t[0] == "max" { ">=" } else { "<=" };
            let mut a = sub(args[0])?;
            for arg in &args[1..] {
                let b = sub(arg)?;
                a = format!("(ite ({cmp} {a} {b}) {a} {b})");
                if a.len() > 8192 {
                    return Err(err("展開後の式は8192バイトまでです"));
                }
            }
            return Ok(a);
        }
        return Err(err("等しいかは == で比較してください"));
    }
    if order == 4 && root(&t[..i])?.0 == 4 {
        return Err(err("比較は and でつないでください"));
    }
    let op = t[i];
    let rhs = &t[i + 1..];
    if matches!(op, "//" | "%") && !(rhs.len() == 1 && rhs[0].parse::<u64>().is_ok_and(|v| v > 0)) {
        return Err(err("// と % の除数は正の整数定数に限ります"));
    }
    let b = sub(rhs)?;
    if i == 0 && matches!(op, "not" | "-") {
        return Ok(format!("({op} {b})"));
    }
    let a = sub(&t[..i])?;
    let symbol = match op {
        "==" => "=",
        "!=" => "distinct",
        "//" => "div",
        "%" => "mod",
        other => other,
    };
    Ok(format!("({symbol} {a} {b})"))
}
