use std::fmt::Write;

use super::{Compiled, Formula, Instruction, Op, ProcedureReport, Term};

fn formula(expr: &Formula) -> String {
    let terms: Vec<String> = expr
        .iter()
        .map(|term| match term {
            Term::Slot(i) => format!(".val {i}"),
            Term::Choice(i) => format!(".bit {i}"),
            Term::Bool(b) => format!(".lit {b}"),
            Term::Not => ".neg".into(),
            Term::Binary(op) => match op {
                Op::And => ".conj",
                Op::Or => ".disj",
                Op::Eq | Op::Iff => ".equiv",
                Op::Ne => ".diff",
                Op::Implies => ".implies",
            }
            .into(),
        })
        .collect();
    format!("[{}]", terms.join(", "))
}

pub(super) fn program(text: &mut String, index: usize, c: &Compiled) {
    // No user-supplied names, labels, comments or Lean commands enter the file.
    let instructions: Vec<String> = c
        .code
        .iter()
        .map(|op| match op {
            Instruction::Set(i, e) => format!(".put {i} {}", formula(e)),
            Instruction::Assume(e) => format!(".guardPath {}", formula(e)),
            Instruction::Check(i, e) => format!(".observe {i} {}", formula(e)),
            Instruction::Branch(e, n) => format!(".branch {} {n}", formula(e)),
            Instruction::Jump(n) => format!(".jump {n}"),
        })
        .collect();
    writeln!(
        text,
        "\ndef p{index} : List Instruction := [\n  {}\n]",
        instructions.join(",\n  ")
    )
    .unwrap();
}

pub(super) fn claims(text: &mut String, index: usize, slots: usize, report: &ProcedureReport) {
    let choices = report.choice_order.len();
    for (i, check) in report.obligations.iter().enumerate() {
        for (wanted, sat, witness) in [
            (true, check.path_and_goal, &check.satisfying_choice_values),
            (
                false,
                check.path_and_not_goal,
                &check.falsifying_choice_values,
            ),
        ] {
            let exists = sat == "sat";
            writeln!(text,"theorem p{index}_ob{i}_{wanted} : possible p{index} {slots} {choices} {i} {wanted} = {exists} := by decide").unwrap();
            if let Some(values) = witness {
                let mask = values
                    .iter()
                    .enumerate()
                    .fold(0usize, |m, (bit, v)| m | (usize::from(*v) << bit));
                writeln!(text,"theorem p{index}_ob{i}_{wanted}_witness : observed p{index} {slots} {i} {mask} = some {wanted} := by decide").unwrap();
            }
        }
    }
}
