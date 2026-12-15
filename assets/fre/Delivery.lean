import Dispatch

open LHL Dispatch
namespace Delivery

-- One dispatched instruction for each nonempty site. Source and target
-- bound different sides of the contract; neither is a fixed business rule.
def contract (source target : Int) : Spec where
  pre s := (∀ v ∈ [ax, ay, bx, byQty, cx, cy], 0 ≤ s.glob.vars v) ∧ sites s ≤ source
  post s e := e.state.loc trips ≤ target ∧
    e.state.loc outX = s.glob.vars ax + s.glob.vars bx + s.glob.vars cx ∧
    e.state.loc outY = s.glob.vars ay + s.glob.vars byQty + s.glob.vars cy

theorem transfer {source target : Int} (h : source ≤ target) :
    Holds (contract source target) (program (dispatch grouped)) := by
  refine ⟨mainProc _, rfl, ?_⟩
  intro s _ pre o step
  refine ⟨.ok (result s), (execution _ s).2 o step, ?_⟩
  have bound : sites s ≤ target := Int.le_trans pre.2 h
  simp [contract, Exit.state, result, finish, afterGroups, State.updLocal, upd,
    show trips ≠ outX by decide, show trips ≠ outY by decide, show outX ≠ outY by decide, sites] at bound ⊢
  exact bound

def exampleFor (source : Int) := input 1 0 1 0 (if source ≥ 3 then 1 else 0) 0

theorem fails {source target : Int} (lo : 2 ≤ source) (hi : source ≤ 3) (h : target < source) :
    ¬ Holds (contract source target) (program (dispatch grouped)) := by
  intro proof
  obtain ⟨proc, member, valid⟩ := proof
  have eq : proc = mainProc (dispatch grouped) := by
    change some (mainProc (dispatch grouped)) = some proc at member
    exact (Option.some.inj member).symm
  subst proc
  let s := exampleFor source
  have count : sites s = source := by
    have cases : source = 2 ∨ source = 3 := by omega
    rcases cases with e | e <;> simp [s, exampleFor, e, sites, input, flag, ax, ay, bx, byQty, cx, cy]
  have pre : (contract source target).pre s := by
    refine ⟨?_, by omega⟩
    have cases : source = 2 ∨ source = 3 := by omega
    rcases cases with e | e <;> simp [s, exampleFor, e, input, ax, ay, bx, byQty, cx, cy]
  obtain ⟨e, he, post⟩ := valid s ⟨s.glob.vars, s.glob.arrs, rfl, fun _ => rfl⟩ pre _ (execution _ s).1
  cases he
  have upper := post.1
  change (result s).loc trips ≤ target at upper
  have bad : sites s ≤ target := by
    simpa [sites, result, finish, afterGroups, State.updLocal, upd,
      show trips ≠ outX by decide, show trips ≠ outY by decide] using upper
  omega

end Delivery
