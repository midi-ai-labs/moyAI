use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use super::syntax::{
    Atom, Condition, Direction, Expr, Issue, Kind, Name, Op, Pos, Procedure, Stmt,
};
#[path = "replay.rs"]
mod replay;

const MAX_CHOICES: usize = 12;
const MAX_CHECKS: usize = 32;
const MAX_WORK: usize = 2_000_000;
pub(super) const MAX_RECORDS: usize = 8;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    pub reference: String,
    pub procedure: String,
    pub inputs: BTreeMap<String, Option<bool>>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Mode {
    #[default]
    Deductive,
    BugFinding,
    BugFindingAssumingCompleteSpec,
}

#[derive(Clone, Copy)]
struct Binding {
    slot: usize,
    writable: bool,
    initial: Option<usize>,
}
type Scope = BTreeMap<String, Binding>;

enum Term {
    Slot(usize),
    Choice(usize),
    Bool(bool),
    Not,
    Binary(Op),
}
type Formula = Vec<Term>;

struct Check {
    kind: Kind,
    label: String,
    at: Pos,
    clause: String,
}
#[derive(Serialize)]
struct Premise {
    kind: Kind,
    at: Pos,
    clause: String,
}
enum Instruction {
    Set(usize, Formula),
    Assume(Formula),
    Check(usize, Formula),
    Branch(Formula, usize),
    Jump(usize),
}

struct Compiled {
    name: String,
    at: Pos,
    slots: usize,
    choices: Vec<String>,
    checks: Vec<Check>,
    premises: Vec<Premise>,
    code: Vec<Instruction>,
}

fn lookup<'a>(name: &Name, scope: &'a Scope) -> Result<&'a Binding, Issue> {
    scope.get(&name.text).ok_or_else(|| {
        name.at.issue(
            "typing",
            "type_error",
            format!("unknown variable '{}'", name.text),
        )
    })
}

fn formula(expr: &Expr, scope: &Scope) -> Result<Formula, Issue> {
    expr.iter()
        .map(|atom| {
            Ok(match atom {
                Atom::Bool(b) => Term::Bool(*b),
                Atom::Not => Term::Not,
                Atom::Binary(op) => Term::Binary(*op),
                Atom::Name(name) => Term::Slot(lookup(name, scope)?.slot),
                Atom::Old(name) => {
                    let choice = lookup(name, scope)?.initial.ok_or_else(|| {
                        name.at.issue(
                            "typing",
                            "type_error",
                            "old requires an inout parameter in a body or postcondition",
                        )
                    })?;
                    Term::Choice(choice)
                }
            })
        })
        .collect()
}

impl Compiled {
    fn slot(&mut self) -> usize {
        let next = self.slots;
        self.slots += 1;
        next
    }

    fn choice(&mut self, label: String, at: Pos) -> Result<usize, Issue> {
        let index = self.choices.len();
        if index == MAX_CHOICES {
            return Err(at.issue(
                "verification",
                "limit",
                "more than 12 independent Boolean choices in one procedure",
            ));
        }
        self.choices.push(label);
        Ok(index)
    }

    fn check(&mut self, c: &Condition, expr: Formula, label: String) {
        let index = self.checks.len();
        self.checks.push(Check {
            kind: c.kind,
            label,
            at: c.at,
            clause: c.text.clone(),
        });
        self.code.push(Instruction::Check(index, expr));
    }

    fn assume(&mut self, clause: &Condition, e: Formula) {
        self.premises.push(Premise {
            kind: clause.kind,
            at: clause.at,
            clause: clause.text.clone(),
        });
        self.code.push(Instruction::Assume(e));
    }

    fn compile_block(
        &mut self,
        stmts: &[Stmt],
        scope: &mut Scope,
        counters: &mut [usize; 2],
    ) -> Result<(), Issue> {
        for stmt in stmts {
            match stmt {
                Stmt::Condition(c) => {
                    let e = formula(&c.expr, scope)?;
                    if c.kind == Kind::Assume {
                        self.assume(c, e);
                    } else {
                        let idx = usize::from(c.kind == Kind::Cover);
                        let prefix = if idx == 1 { "cover" } else { "assert" };
                        let label = c
                            .label
                            .clone()
                            .unwrap_or_else(|| format!("{prefix}_{}", counters[idx]));
                        counters[idx] += 1;
                        self.check(c, e, label);
                    }
                }
                Stmt::Declare(name, init) => {
                    if scope.contains_key(&name.text) {
                        return Err(name.at.issue(
                            "typing",
                            "unsupported",
                            "shadowing or repeated declarations are outside this fragment",
                        ));
                    }
                    let e = if let Some(init) = init {
                        formula(init, scope)?
                    } else {
                        vec![Term::Choice(self.choice(
                            format!("local {}@{}:{}", name.text, name.at.line, name.at.column),
                            name.at,
                        )?)]
                    };
                    let slot = self.slot();
                    scope.insert(
                        name.text.clone(),
                        Binding {
                            slot,
                            writable: true,
                            initial: None,
                        },
                    );
                    self.code.push(Instruction::Set(slot, e));
                }
                Stmt::Assign(name, _) | Stmt::Havoc(name) => {
                    let var = lookup(name, scope)?;
                    if !var.writable {
                        return Err(name.at.issue(
                            "typing",
                            "type_error",
                            format!("input '{}' is read-only", name.text),
                        ));
                    }
                    let e = if let Stmt::Assign(_, expr) = stmt {
                        formula(expr, scope)?
                    } else {
                        vec![Term::Choice(self.choice(
                            format!("havoc {}@{}:{}", name.text, name.at.line, name.at.column),
                            name.at,
                        )?)]
                    };
                    self.code.push(Instruction::Set(var.slot, e));
                }
                Stmt::If(at, condition, yes, no) => {
                    let e = if let Some(expr) = condition {
                        formula(expr, scope)?
                    } else {
                        vec![Term::Choice(
                            self.choice(format!("branch@{}:{}", at.line, at.column), *at)?,
                        )]
                    };
                    let branch = self.code.len();
                    self.code.push(Instruction::Branch(e, 0));
                    self.compile_block(yes, &mut scope.clone(), counters)?;
                    let jump = self.code.len();
                    self.code.push(Instruction::Jump(0));
                    if let Instruction::Branch(_, target) = &mut self.code[branch] {
                        *target = jump + 1;
                    }
                    self.compile_block(no, &mut scope.clone(), counters)?;
                    self.code[jump] = Instruction::Jump(self.code.len());
                }
            }
        }
        Ok(())
    }

    fn build(
        p: &Procedure,
        counters: &mut [usize; 2],
        observed: Option<&Observation>,
    ) -> Result<Self, Issue> {
        let mut c = Self {
            name: p.name.text.clone(),
            at: p.name.at,
            slots: 0,
            choices: vec![],
            checks: vec![],
            premises: vec![],
            code: vec![],
        };
        let mut header = Scope::new();
        let mut inputs = Scope::new();
        for param in &p.params {
            let n = &param.name;
            if header.contains_key(&n.text) {
                return Err(n.at.issue("typing","unsupported","duplicate parameter names are outside this fragment; use inout for a shared parameter"));
            }
            let slot = c.slot();
            let bit = c.choice(format!("entry {}", n.text), n.at)?;
            c.code.push(Instruction::Set(slot, vec![Term::Choice(bit)]));
            let binding = Binding {
                slot,
                writable: param.direction != Direction::In,
                initial: (param.direction == Direction::InOut).then_some(bit),
            };
            header.insert(n.text.clone(), binding);
            if param.direction != Direction::Out {
                inputs.insert(
                    n.text.clone(),
                    Binding {
                        initial: None,
                        ..binding
                    },
                );
            }
        }
        if let Some(record) = observed {
            for (name, fixed) in &record.inputs {
                let binding = inputs.get(name).ok_or_else(|| {
                    p.name.at.issue(
                        "observation",
                        "invalid_input",
                        format!("'{name}' is not an entry input of '{}'", p.name.text),
                    )
                })?;
                if let Some(value) = fixed {
                    let mut guard = vec![Term::Slot(binding.slot)];
                    if !value {
                        guard.push(Term::Not);
                    }
                    c.code.push(Instruction::Assume(guard));
                }
            }
        }
        for clause in &p.contract {
            if clause.kind == Kind::Requires {
                c.assume(clause, formula(&clause.expr, &inputs)?);
            }
        }
        c.compile_block(&p.body, &mut header.clone(), counters)?;
        for (i, clause) in p.contract.iter().enumerate() {
            if clause.kind == Kind::Ensures {
                let e = formula(&clause.expr, &header)?;
                c.check(
                    clause,
                    e,
                    clause
                        .label
                        .clone()
                        .unwrap_or_else(|| format!("{}_ensures_{i}", p.name.text)),
                );
            }
        }
        Ok(c)
    }

    fn work(&self) -> usize {
        let static_cost: usize = self
            .code
            .iter()
            .map(|op| {
                1 + match op {
                    Instruction::Set(_, e)
                    | Instruction::Assume(e)
                    | Instruction::Check(_, e)
                    | Instruction::Branch(e, _) => e.len(),
                    Instruction::Jump(_) => 0,
                }
            })
            .sum();
        (1 + static_cost + self.slots) * (1 << self.choices.len())
    }
}

fn eval(e: &Formula, slots: &[bool], mask: usize, stack: &mut Vec<bool>) -> bool {
    stack.clear();
    for term in e {
        match term {
            Term::Slot(v) => stack.push(slots[*v]),
            Term::Choice(b) => stack.push(mask & (1 << b) != 0),
            Term::Bool(v) => stack.push(*v),
            Term::Not => {
                let v = stack.last_mut().expect("well-formed unary expression");
                *v = !*v;
            }
            Term::Binary(op) => {
                let b = stack.pop().expect("well-formed right operand");
                let a = stack.last_mut().expect("well-formed left operand");
                *a = match op {
                    Op::And => *a && b,
                    Op::Or => *a || b,
                    Op::Eq | Op::Iff => *a == b,
                    Op::Ne => *a != b,
                    Op::Implies => !*a || b,
                };
            }
        }
    }
    stack[0]
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, PartialOrd, Eq, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Severity {
    None,
    Note,
    Warning,
    Error,
}

#[derive(Debug, Serialize)]
pub(super) struct Obligation {
    pub kind: Kind,
    pub clause: String,
    pub label: String,
    pub at: Pos,
    pub path_and_goal: &'static str,
    pub path_and_not_goal: &'static str,
    pub outcome: &'static str,
    pub severity: Severity,
    pub satisfying_choice_values: Option<Vec<bool>>,
    pub falsifying_choice_values: Option<Vec<bool>>,
}

#[derive(Serialize)]
pub(super) struct ProcedureReport {
    pub name: String,
    pub choice_order: Vec<String>,
    pub valuations_checked: usize,
    pub obligations: Vec<Obligation>,
    premises: Vec<Premise>,
}

#[derive(Default, Clone, Copy)]
struct WitnessPair {
    yes: Option<usize>,
    no: Option<usize>,
}

fn severity(kind: Kind, yes: bool, no: bool, mode: Mode) -> Severity {
    if kind == Kind::Cover {
        return if yes { Severity::None } else { Severity::Error };
    }
    match (yes, no) {
        (true, false) => Severity::None,
        (false, true) => Severity::Error,
        (true, true) if matches!(mode, Mode::BugFinding) => Severity::Note,
        (false, false) if matches!(mode, Mode::Deductive) => Severity::Warning,
        _ => Severity::Error,
    }
}

fn examine(c: Compiled, mode: Mode) -> ProcedureReport {
    let count = 1usize << c.choices.len();
    let mut witnesses = vec![WitnessPair::default(); c.checks.len()];
    let mut slots = vec![false; c.slots];
    let mut stack = Vec::new();
    // Each new input, havoc or nondeterministic branch owns an independent bit.
    // Checking an assertion records an obligation; it does not constrain later assertions.
    for mask in 0..count {
        let mut pc = 0;
        while pc < c.code.len() {
            match &c.code[pc] {
                Instruction::Set(v, e) => slots[*v] = eval(e, &slots, mask, &mut stack),
                Instruction::Assume(e) => {
                    if !eval(e, &slots, mask, &mut stack) {
                        break;
                    }
                }
                Instruction::Check(index, e) => {
                    let pair = &mut witnesses[*index];
                    let dst = if eval(e, &slots, mask, &mut stack) {
                        &mut pair.yes
                    } else {
                        &mut pair.no
                    };
                    dst.get_or_insert(mask);
                }
                Instruction::Branch(e, to) => {
                    if !eval(e, &slots, mask, &mut stack) {
                        pc = *to;
                        continue;
                    }
                }
                Instruction::Jump(to) => {
                    pc = *to;
                    continue;
                }
            }
            pc += 1;
        }
    }
    let bits = |mask: usize| (0..c.choices.len()).map(|i| mask & (1 << i) != 0).collect();
    let obligations = c
        .checks
        .into_iter()
        .zip(witnesses)
        .map(|(check, pair)| {
            let (yes, no) = (pair.yes.is_some(), pair.no.is_some());
            Obligation {
                kind: check.kind,
                clause: check.clause,
                label: check.label,
                at: check.at,
                path_and_goal: if yes { "sat" } else { "unsat" },
                path_and_not_goal: if no { "sat" } else { "unsat" },
                outcome: match (yes, no) {
                    (true, false) => "always_true",
                    (false, true) => "always_false",
                    (true, true) => "mixed",
                    (false, false) => "unreachable",
                },
                severity: severity(check.kind, yes, no, mode),
                satisfying_choice_values: pair.yes.map(bits),
                falsifying_choice_values: pair.no.map(bits),
            }
        })
        .collect();
    ProcedureReport {
        name: c.name,
        choice_order: c.choices,
        valuations_checked: count,
        obligations,
        premises: c.premises,
    }
}

pub(super) struct Analysis {
    pub procedures: Vec<ProcedureReport>,
    pub records: Vec<ProcedureReport>,
    pub replay: Option<String>,
}

pub(super) fn verify(
    procedures: &[Procedure],
    mode: Mode,
    records: &[Observation],
) -> Result<Analysis, Issue> {
    let start = Pos { line: 1, column: 1 };
    if records.len() > MAX_RECORDS {
        return Err(start.issue("observation", "limit", "at most 8 records per check"));
    }
    let mut plans = BTreeMap::new();
    let mut counters = [0; 2];
    let mut compiled = Vec::new();
    for p in procedures {
        if plans.insert(p.name.text.as_str(), (p, counters)).is_some() {
            return Err(p
                .name
                .at
                .issue("typing", "type_error", "duplicate procedure name"));
        }
        compiled.push(Compiled::build(p, &mut counters, None)?);
    }
    let mut refs = HashSet::new();
    for record in records {
        if record.reference.trim().is_empty()
            || !refs.insert((&record.procedure, &record.reference))
        {
            return Err(start.issue(
                "observation",
                "invalid_reference",
                "use a distinct nonempty record reference per procedure",
            ));
        }
        let &(p, mut original_counters) =
            plans.get(record.procedure.as_str()).ok_or_else(|| {
                start.issue(
                    "observation",
                    "unknown_procedure",
                    format!("unknown procedure '{}'", record.procedure),
                )
            })?;
        compiled.push(Compiled::build(p, &mut original_counters, Some(record))?);
    }
    let (mut work, mut checks, mut replay_work) = (0, 0, 0);
    for c in &compiled {
        let procedure_work = c.work();
        work += procedure_work;
        checks += c.checks.len();
        if work > MAX_WORK || checks > MAX_CHECKS {
            return Err(c.at.issue(
                "verification",
                "limit",
                "program exceeds the total work or 32-obligation budget",
            ));
        }
        // Each theorem evaluates only its own procedure's instruction list.
        replay_work += procedure_work * c.checks.len();
    }
    let mut replay = (checks > 0 && replay_work <= 60_000).then(String::new);
    let mut reports = Vec::with_capacity(compiled.len());
    for (i, c) in compiled.into_iter().enumerate() {
        if let Some(text) = &mut replay {
            replay::program(text, i, &c);
        }
        let slots = c.slots;
        let report = examine(c, mode);
        if let Some(text) = &mut replay {
            replay::claims(text, i, slots, &report);
        }
        reports.push(report);
    }
    let records = reports.split_off(procedures.len());
    Ok(Analysis {
        procedures: reports,
        records,
        replay,
    })
}
