-- Instrument only the selected hypothesis after the unmodified run completed.
def marked (index : Nat) : Step → Cmd
  | .seq a b => .seq (marked index a) (marked index b)
  | .branch b a c => .ite b (marked index a) (marked index c)
  | .loop n b i a =>
    let body := marked index a
    if n == index then .seq (.assert i) (.whileDo b (.seq body (.assert i)))
    else .whileDo b body
  | x => compile x

def initial (vs : List Int) : State :=
  ⟨⟨fun _ => 0, fun _ => []⟩, assignParams inputs vs⟩
def showVals (vs : List Int) := String.intercalate "," (vs.map toString)
def examine (values : List Int) : String := Id.run do
  let s := initial values
  if let .ok true := evalBExpr pre s then
    match Interp.run? 2048 f (compile plan) s with
    | none => return "limit"
    | some (.error _) => return "error"
    | some (.ok (.ok e)) =>
      let vals := showVals (outputs.map e.loc)
      if let .ok true := evalBExpr post e then
        for index in [:invCount] do
          if let some (.error .assertionFailed) := Interp.run? 4096 f (marked index plan) s then
            return "invariant " ++ toString index ++ " " ++ vals
        return "ok " ++ vals
      return "counter " ++ vals
    | _ => return "limit"
  return "outside"
def evidence : IO Unit := do
  let mut found := false
  for vs in candidates do
    if let .ok true := evalBExpr pre (initial vs) then
      found := true
      let result := examine vs
      IO.println ("trial " ++ showVals vs ++ " " ++ result)
      if result.startsWith "counter" || result == "error" then return
  if !found then IO.println "no-input"
#eval evidence
