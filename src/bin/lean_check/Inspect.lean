import Lean
import FreSubject

open Lean Elab Command

run_cmd do
  let contents ← IO.FS.readFile "requests.json"
  let requests ← IO.ofExcept (Json.parse contents >>= fromJson? (α := Array String))
  let env ← getEnv
  let owner := env.getModuleIdx? `FreSubject
  let mut rows : Array Json := #[]
  for requested in requests do
    let name := requested.toName
    let base := [("name", toJson requested)]
    let row ← match env.find? name with
      | none => pure <| Json.mkObj (base ++ [("status", toJson "missing")])
      | some info => do
        if owner.isNone || env.getModuleIdxFor? name != owner then
          pure <| Json.mkObj (base ++ [("status", toJson "imported_declaration")])
        else if !info.isTheorem then
          pure <| Json.mkObj (base ++ [("status", toJson "not_a_theorem")])
        else
          let statement ← liftTermElabM <| Meta.ppExpr info.type
          -- Report the declared conditions even when the proof never uses them.
          let premises ← liftTermElabM <| Meta.forallTelescope info.type fun xs _ => do
            let mut result : Array String := #[]
            for x in xs do
              let t ← Meta.inferType x
              if ← Meta.isProp t then
                result := result.push (← Meta.ppExpr t).pretty
            return result
          let axioms ← collectAxioms name
          let status := if axioms.contains ``sorryAx then "placeholder"
            else if axioms.any (fun ax => ![``propext, ``Classical.choice, ``Quot.sound].contains ax) then "additional_axioms"
            else "checked"
          pure <| Json.mkObj (base ++ [("status", toJson status),
            ("statement", toJson statement.pretty), ("premises", toJson premises),
            ("axioms", toJson (axioms.map toString))])
    rows := rows.push row
  IO.FS.writeFile "claims.json" (Json.arr rows).compress
