use serde::Serialize;

pub(super) const MAX_BYTES: usize = 16_384;
const MAX_TOKENS: usize = 2_048;
const MAX_DEPTH: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub(super) struct Pos {
    pub line: usize,
    pub column: usize,
}

#[derive(Debug)]
pub(super) struct Issue {
    pub phase: &'static str,
    pub kind: &'static str,
    pub at: Pos,
    pub message: String,
}

impl Pos {
    pub fn issue(
        self,
        phase: &'static str,
        kind: &'static str,
        message: impl Into<String>,
    ) -> Issue {
        Issue {
            phase,
            kind,
            at: self,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Name {
    pub text: String,
    pub at: Pos,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Op {
    And,
    Or,
    Eq,
    Ne,
    Implies,
    Iff,
}

#[derive(Debug)]
pub(super) enum Atom {
    Name(Name),
    Old(Name),
    Bool(bool),
    Not,
    Binary(Op),
}
pub(super) type Expr = Vec<Atom>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Direction {
    In,
    InOut,
    Out,
}

pub(super) struct Parameter {
    pub name: Name,
    pub direction: Direction,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Requires,
    Ensures,
    Assert,
    Assume,
    Cover,
}

pub(super) struct Condition {
    pub kind: Kind,
    pub label: Option<String>,
    pub at: Pos,
    pub expr: Expr,
    pub text: String,
}

pub(super) enum Stmt {
    Condition(Condition),
    Assign(Name, Expr),
    Declare(Name, Option<Expr>),
    Havoc(Name),
    If(Pos, Option<Expr>, Vec<Stmt>, Vec<Stmt>),
}

pub(super) struct Procedure {
    pub name: Name,
    pub params: Vec<Parameter>,
    pub contract: Vec<Condition>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Copy)]
struct Token<'a> {
    text: &'a str,
    at: Pos,
    offset: usize,
}

fn lex(source: &str) -> Result<Vec<Token<'_>>, Issue> {
    let mut pos = Pos { line: 1, column: 1 };
    if source.len() > MAX_BYTES {
        return Err(pos.issue("parse", "limit", "source exceeds 16384 UTF-8 bytes"));
    }
    let mut tokens = Vec::new();
    let mut offset = 0;
    let bytes = source.as_bytes();
    while offset < bytes.len() {
        let start = offset;
        let b = bytes[start];
        if b == b'\n' || b == b'\r' {
            offset += if source[start..].starts_with("\r\n") {
                2
            } else {
                1
            };
            pos.line += 1;
            pos.column = 1;
            continue;
        }
        if b == b' ' || b == b'\t' {
            offset += 1;
            pos.column += 1;
            continue;
        }
        if source[start..].starts_with("//") {
            let text = &source[start..];
            let len = text.find(['\n', '\r']).unwrap_or(text.len());
            pos.column += text[..len].chars().count();
            offset += len;
            continue;
        }
        if tokens.len() >= MAX_TOKENS {
            return Err(pos.issue("parse", "limit", "program exceeds 2048 tokens"));
        }
        if b.is_ascii_alphanumeric() || b == b'_' {
            while offset < bytes.len()
                && (bytes[offset].is_ascii_alphanumeric() || bytes[offset] == b'_')
            {
                offset += 1;
            }
        } else if let Some(op) = ["<==>", "==>", ":=", "==", "!=", "&&", "||"]
            .into_iter()
            .find(|op| source[start..].starts_with(op))
        {
            offset += op.len();
        } else if b"(){}[],:;!*".contains(&b) {
            offset += 1;
        } else {
            let ch = source[start..].chars().next().expect("non-empty suffix");
            return Err(pos.issue(
                "parse",
                "unsupported",
                format!("character {ch:?} outside the Boolean Core fragment"),
            ));
        }
        tokens.push(Token {
            text: &source[start..offset],
            at: pos,
            offset: start,
        });
        pos.column += offset - start;
    }
    tokens.push(Token {
        text: "",
        at: pos,
        offset,
    });
    Ok(tokens)
}

struct Parser<'a> {
    source: &'a str,
    tokens: Vec<Token<'a>>,
    index: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Token<'a> {
        self.tokens[self.index]
    }
    fn eat(&mut self, wanted: &str) -> bool {
        if self.peek().text == wanted {
            self.index += 1;
            true
        } else {
            false
        }
    }
    fn require(&mut self, wanted: &str) -> Result<(), Issue> {
        if self.eat(wanted) {
            return Ok(());
        }
        let t = self.peek();
        Err(t.at.issue(
            "parse",
            "syntax_error",
            format!("expected '{wanted}', found {:?}", t.text),
        ))
    }
    fn name(&mut self) -> Result<Name, Issue> {
        let t = self.peek();
        let legal_first = t
            .text
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_');
        if !legal_first {
            return Err(t
                .at
                .issue("parse", "syntax_error", "expected an identifier"));
        }
        if matches!(
            t.text,
            "true"
                | "false"
                | "procedure"
                | "spec"
                | "requires"
                | "ensures"
                | "assert"
                | "assume"
                | "cover"
                | "if"
                | "else"
                | "var"
                | "havoc"
                | "old"
                | "out"
                | "inout"
                | "bool"
                | "program"
        ) {
            return Err(t.at.issue(
                "parse",
                "syntax_error",
                format!("reserved word '{}' cannot be used as an identifier", t.text),
            ));
        }
        self.index += 1;
        Ok(Name {
            text: t.text.into(),
            at: t.at,
        })
    }
    fn typed_name(&mut self) -> Result<Name, Issue> {
        let name = self.name()?;
        self.require(":")?;
        if !self.eat("bool") {
            let t = self.peek();
            if t.text
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
            {
                return Err(t.at.issue(
                    "parse",
                    "unsupported",
                    "only bool declarations are implemented",
                ));
            }
            return Err(t.at.issue("parse", "syntax_error", "expected a type"));
        }
        Ok(name)
    }
    fn check_depth(&self, depth: usize) -> Result<(), Issue> {
        if depth > MAX_DEPTH {
            return Err(self.peek().at.issue("parse", "limit", "nesting exceeds 48"));
        }
        Ok(())
    }
    fn expr(&mut self) -> Result<Expr, Issue> {
        let mut expr = Vec::new();
        self.expr_into(0, 0, &mut expr)?;
        Ok(expr)
    }
    fn expr_into(&mut self, min: u8, depth: usize, out: &mut Expr) -> Result<(), Issue> {
        self.check_depth(depth)?;
        if self.eat("!") {
            self.expr_into(20, depth + 1, out)?;
            out.push(Atom::Not);
        } else if self.eat("(") {
            self.expr_into(0, depth + 1, out)?;
            self.require(")")?;
        } else if self.eat("true") {
            out.push(Atom::Bool(true));
        } else if self.eat("false") {
            out.push(Atom::Bool(false));
        } else if self.eat("old") {
            out.push(Atom::Old(self.name()?));
        } else {
            let t = self.peek();
            if t.text.as_bytes().first().is_some_and(u8::is_ascii_digit)
                || matches!(t.text, "forall" | "exists" | "if")
            {
                return Err(t.at.issue(
                    "parse",
                    "unsupported",
                    "expression outside Boolean fragment",
                ));
            }
            out.push(Atom::Name(self.name()?));
            if self.peek().text == "(" {
                return Err(self.peek().at.issue(
                    "parse",
                    "unsupported",
                    "function applications are not implemented",
                ));
            }
        }
        let mut previous = None;
        loop {
            let (prec, op) = match self.peek().text {
                "<==>" => (4, Op::Iff),
                "==>" => (5, Op::Implies),
                "||" => (8, Op::Or),
                "&&" => (10, Op::And),
                "==" => (15, Op::Eq),
                "!=" => (15, Op::Ne),
                _ => break,
            };
            if prec < min {
                break;
            }
            if previous == Some(prec) && matches!(op, Op::Eq | Op::Ne | Op::Iff) {
                return Err(self.peek().at.issue(
                    "parse",
                    "unsupported",
                    "parenthesize chained comparisons",
                ));
            }
            self.index += 1;
            self.expr_into(
                if op == Op::Implies { prec } else { prec + 1 },
                depth + 1,
                out,
            )?;
            out.push(Atom::Binary(op));
            previous = Some(prec);
        }
        Ok(())
    }
    fn condition(&mut self, kind: Kind) -> Result<Condition, Issue> {
        let start = self.peek();
        self.index += 1;
        let label = if self.eat("[") {
            let name = self.name()?;
            self.require("]")?;
            self.require(":")?;
            Some(name.text)
        } else {
            None
        };
        let expr = self.expr()?;
        let end = self.peek().offset;
        self.require(";")?;
        Ok(Condition {
            kind,
            at: start.at,
            label,
            expr,
            text: self.source[start.offset..=end].to_string(),
        })
    }
    fn block(&mut self, depth: usize) -> Result<Vec<Stmt>, Issue> {
        self.check_depth(depth)?;
        self.require("{")?;
        let mut body = Vec::new();
        while !self.eat("}") {
            let t = self.peek();
            let stmt = match t.text {
                "assert" => Stmt::Condition(self.condition(Kind::Assert)?),
                "assume" => Stmt::Condition(self.condition(Kind::Assume)?),
                "cover" => Stmt::Condition(self.condition(Kind::Cover)?),
                "var" => {
                    self.index += 1;
                    let name = self.typed_name()?;
                    let expr = if self.eat(":=") {
                        Some(self.expr()?)
                    } else {
                        None
                    };
                    if self.peek().text == "," {
                        return Err(t.at.issue(
                            "parse",
                            "unsupported",
                            "grouped local declarations are not implemented",
                        ));
                    }
                    self.require(";")?;
                    Stmt::Declare(name, expr)
                }
                "havoc" => {
                    self.index += 1;
                    let name = self.name()?;
                    self.require(";")?;
                    Stmt::Havoc(name)
                }
                "if" => {
                    self.index += 1;
                    let condition = if self.eat("*") {
                        None
                    } else {
                        self.require("(")?;
                        let e = self.expr()?;
                        self.require(")")?;
                        Some(e)
                    };
                    let yes = self.block(depth + 1)?;
                    let no = if self.eat("else") {
                        self.block(depth + 1)?
                    } else {
                        Vec::new()
                    };
                    Stmt::If(t.at, condition, yes, no)
                }
                "while" | "call" | "return" | "exit" | "block" | "goto" => {
                    return Err(t.at.issue(
                        "parse",
                        "unsupported",
                        "statement outside loop-free Boolean fragment",
                    ));
                }
                _ => {
                    let name = self.name()?;
                    self.require(":=")?;
                    let e = self.expr()?;
                    self.require(";")?;
                    Stmt::Assign(name, e)
                }
            };
            body.push(stmt);
        }
        Ok(body)
    }
    fn procedure(&mut self) -> Result<Procedure, Issue> {
        self.require("procedure")?;
        let name = self.name()?;
        self.require("(")?;
        let mut params = Vec::new();
        if !self.eat(")") {
            loop {
                let direction = if self.eat("out") {
                    Direction::Out
                } else if self.eat("inout") {
                    Direction::InOut
                } else {
                    Direction::In
                };
                params.push(Parameter {
                    name: self.typed_name()?,
                    direction,
                });
                if self.eat(")") {
                    break;
                }
                self.require(",")?;
            }
        }
        let mut contract = Vec::new();
        if self.eat("spec") {
            self.require("{")?;
            while !self.eat("}") {
                let t = self.peek();
                let kind = match t.text {
                    "requires" => Kind::Requires,
                    "ensures" => Kind::Ensures,
                    "modifies" | "free" => {
                        return Err(t.at.issue(
                            "parse",
                            "unsupported",
                            "unsupported contract clause",
                        ));
                    }
                    _ => {
                        return Err(t.at.issue(
                            "parse",
                            "syntax_error",
                            "expected requires, ensures or '}'",
                        ));
                    }
                };
                contract.push(self.condition(kind)?);
            }
        }
        if matches!(self.peek().text, ";" | "cfg") {
            return Err(self.peek().at.issue(
                "parse",
                "unsupported",
                "only structured procedures with bodies are implemented",
            ));
        }
        let body = self.block(0)?;
        if !self.eat(";") {
            return Err(self.peek().at.issue(
                "parse",
                "syntax_error",
                "expected ';' immediately after the procedure's closing '}' (end each procedure with '};')",
            ));
        }
        Ok(Procedure {
            name,
            params,
            contract,
            body,
        })
    }
}

pub(super) fn parse(source: &str) -> Result<Vec<Procedure>, Issue> {
    let mut p = Parser {
        source,
        tokens: lex(source)?,
        index: 0,
    };
    p.require("program")?;
    if p.peek().text != "Core" && !p.peek().text.is_empty() {
        return Err(p
            .peek()
            .at
            .issue("parse", "unsupported", "only program Core is supported"));
    }
    p.require("Core")?;
    p.require(";")?;
    let mut procs = Vec::new();
    while p.peek().text != "" {
        if matches!(
            p.peek().text,
            "function" | "type" | "datatype" | "axiom" | "var" | "lemma" | "const" | "inline"
        ) {
            return Err(p.peek().at.issue(
                "parse",
                "unsupported",
                "only procedure declarations are implemented",
            ));
        }
        procs.push(p.procedure()?);
    }
    Ok(procs)
}
