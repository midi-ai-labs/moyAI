import Dispatch

open LHL Dispatch

def dispatchMetrics (s : State) (cmd : Cmd) : IO String := do
  match Interp.run? 16 (program cmd).table cmd s with
  | some (.ok (.ok t)) => return s!"{t.loc trips},{t.loc outX},{t.loc outY}"
  | _ => throw (IO.userError "no successful execution")

def main : IO Unit := do
  for i in [:729] do
    let digit := fun j : Nat => Int.ofNat (i / 3^j % 3)
    let s := input (digit 0) (digit 1) (digit 2) (digit 3) (digit 4) (digit 5)
    if sites s ≤ 2 then
      let a ← dispatchMetrics s (dispatch perRow)
      let b ← dispatchMetrics s (dispatch grouped)
      let c ← dispatchMetrics s (dispatch grouped (plus byQty cy))
      IO.println s!"{i},{a},{b},{c}"
