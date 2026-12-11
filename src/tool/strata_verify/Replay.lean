import Init

namespace MoyaiReplay

inductive Term where
  | lit (b : Bool) | val (i : Nat) | bit (i : Nat)
  | neg | conj | disj | equiv | diff | implies

def applyTerm (memory : List Bool) (mask : Nat) (stack : List Bool) : Term → List Bool
  | .lit b => b :: stack
  | .val i => memory[i]?.getD false :: stack
  | .bit i => mask.testBit i :: stack
  | .neg => (!(stack.headD false)) :: stack.drop 1
  | op =>
    let b := stack.headD false
    let a := stack[1]?.getD false
    let v := match op with
      | .conj => a && b
      | .disj => a || b
      | .equiv => a == b
      | .diff => a != b
      | .implies => !a || b
      | _ => false
    v :: stack.drop 2

def value (memory : List Bool) (mask : Nat) (terms : List Term) : Bool :=
  (terms.foldl (applyTerm memory mask) []).headD false

inductive Instruction where
  | put (slot : Nat) (expr : List Term)
  | guardPath (expr : List Term)
  | observe (index : Nat) (expr : List Term)
  | branch (expr : List Term) (onFalse : Nat)
  | jump (target : Nat)

/-- Each generated jump is forward. One more step than the code length also
    covers the final fall-through. A stopped path has no observation. -/
def run (code : List Instruction) (mask target : Nat) : Nat → Nat → List Bool → Option Bool
  | 0, _, _ => none
  | fuel + 1, pc, memory =>
    let next := run code mask target fuel
    match code[pc]? with
    | none => none
    | some (.put i e) => next (pc+1) (memory.set i (value memory mask e))
    | some (.guardPath e) => if value memory mask e then next (pc+1) memory else none
    | some (.observe i e) =>
      if i == target then some (value memory mask e) else next (pc+1) memory
    | some (.branch e n) => next (if value memory mask e then pc+1 else n) memory
    | some (.jump n) => next n memory

def observed (code : List Instruction) (slots target mask : Nat) : Option Bool :=
  run code mask target (code.length+1) 0 (List.replicate slots false)

def possible (code : List Instruction) (slots choices target : Nat) (b : Bool) : Bool :=
  (List.range (2^choices)).any (fun mask => observed code slots target mask == some b)

end MoyaiReplay

open MoyaiReplay
