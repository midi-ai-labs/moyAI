import LHL.Opsem

open LHL
namespace Dispatch

-- A single customer, three possible loading sites, two products. Zero means no row.
def ax : GVar := ⟨"AX"⟩
def ay : GVar := ⟨"AY"⟩
def bx : GVar := ⟨"BX"⟩
def byQty : GVar := ⟨"BY"⟩
def cx : GVar := ⟨"CX"⟩
def cy : GVar := ⟨"CY"⟩
def trips : Var := ⟨"trips"⟩
def outX : Var := ⟨"X"⟩
def outY : Var := ⟨"Y"⟩

def flag (a : Int) : Int := if a > 0 then 1 else 0
def sites (s : State) : Int :=
  flag (s.glob.vars ax + s.glob.vars ay) + flag (s.glob.vars bx + s.glob.vars byQty)
    + flag (s.glob.vars cx + s.glob.vars cy)
def spec : Spec where
  pre s := (∀ v ∈ [ax, ay, bx, byQty, cx, cy], 0 ≤ s.glob.vars v) ∧ sites s ≤ 2
  post s e := e.state.loc trips ≤ 2 ∧
    e.state.loc outX = s.glob.vars ax + s.glob.vars bx + s.glob.vars cx ∧
    e.state.loc outY = s.glob.vars ay + s.glob.vars byQty + s.glob.vars cy

def plus (v w : GVar) : Expr := .intBinop .add (.gvar v) (.gvar w)
def total (v w z : GVar) : Expr := .intBinop .add (plus v w) (.gvar z)
def issue (qty : Expr) : Cmd :=
  .ite (.intCmp .gt qty (.lit 0))
    (.lassign trips (.intBinop .add (.lvar trips) (.lit 1))) .skip

def grouped : Cmd :=
  .seq (issue (plus ax ay)) (.seq (issue (plus bx byQty)) (issue (plus cx cy)))
def perRow : Cmd :=
  .seq (.seq (issue (.gvar ax)) (issue (.gvar ay)))
       (.seq (.seq (issue (.gvar bx)) (issue (.gvar byQty)))
             (.seq (issue (.gvar cx)) (issue (.gvar cy))))
def dispatch (emit : Cmd) (y : Expr := total ay byQty cy) : Cmd :=
  .seq (.lassign trips (.lit 0))
    (.seq emit (.seq (.lassign outX (total ax bx cx)) (.lassign outY y)))

def mainProc (c : Cmd) : Proc := ⟨[], [trips, outX, outY], c⟩
def program (c : Cmd) : Program :=
  ⟨[ax, ay, bx, byQty, cx, cy], [], [(⟨"dispatch"⟩, mainProc c)], ⟨"dispatch"⟩⟩

def input (x y z w u v' : Int) : State :=
  ⟨⟨fun v => if v = ax then x else if v = ay then y else if v = bx then z
      else if v = byQty then w else if v = cx then u else if v = cy then v' else 0,
    fun _ => []⟩, fun _ => 0⟩

-- Existence of a terminating run is separate from LHL's partial correctness.
def Exact (F : ProcTable) (c : Cmd) (s t : State) : Prop :=
  BigStep F c s (.ok (.ok t)) ∧ ∀ o, BigStep F c s o → o = .ok (.ok t)

variable {F : ProcTable} {s t u : State} {c d : Cmd}

theorem seqExact (h : Exact F c s t) (k : Exact F d t u) : Exact F (.seq c d) s u := by
  refine ⟨.seq_ok h.1 k.1, ?_⟩
  intro o step
  cases step with
  | seq_err e => cases h.2 _ e
  | seq_ret e => cases h.2 _ e
  | seq_ok e f => cases h.2 _ e; exact k.2 _ f

theorem putExact (x : Var) {e : Expr} {n : Int} (v : evalExpr e s = .ok n) :
    Exact F (.lassign x e) s (s.updLocal x n) := by
  refine ⟨.lassign_ok v, ?_⟩
  intro o step
  cases step with
  | lassign_ok a => rw [v] at a; cases a; rfl
  | lassign_err a => rw [v] at a; cases a

def bump (s : State) (n : Int) : State :=
  if n > 0 then s.updLocal trips (s.loc trips + 1) else s

theorem issueExact {e : Expr} {n : Int} (v : evalExpr e s = .ok n) :
    Exact F (issue e) s (bump s n) := by
  have test : evalBExpr (.intCmp .gt e (.lit 0)) s = .ok (decide (n > 0)) := by
    simp [evalBExpr, v, evalExpr, IntCmpOp.apply]
  unfold bump issue
  split <;> rename_i h <;> simp [h] at test
  · have a : Exact F (.lassign trips (.intBinop .add (.lvar trips) (.lit 1))) s
        (s.updLocal trips (s.loc trips + 1)) := putExact trips rfl
    refine ⟨.ite_true test a.1, ?_⟩
    intro o st
    cases st with
    | ite_true _ run => exact a.2 _ run
    | ite_err r | ite_false r _ => rw [test] at r; cases r
  · refine ⟨.ite_false test .skip, ?_⟩
    intro o st
    cases st with
    | ite_false _ run => cases run; rfl
    | ite_err r | ite_true r _ => rw [test] at r; cases r

@[simp] theorem bumpGlob (s : State) (n : Int) : (bump s n).glob = s.glob := by
  unfold bump; split <;> rfl

@[simp] theorem bumpCount (s : State) (n : Int) :
    (bump s n).loc trips = s.loc trips + flag n := by
  unfold bump flag; split <;> simp [State.updLocal, upd]

def afterGroups (s : State) :=
  bump (bump (bump s (s.glob.vars ax + s.glob.vars ay)) (s.glob.vars bx + s.glob.vars byQty))
    (s.glob.vars cx + s.glob.vars cy)
def finish (s : State) :=
  (s.updLocal outX (s.glob.vars ax + s.glob.vars bx + s.glob.vars cx)).updLocal outY
    (s.glob.vars ay + s.glob.vars byQty + s.glob.vars cy)
def result (s : State) := finish (afterGroups (s.updLocal trips 0))

theorem execution (F : ProcTable) (s : State) :
    Exact F (dispatch grouped) s (result s) := by
  have groups (t : State) : Exact F grouped t (afterGroups t) := by
    unfold grouped afterGroups
    apply seqExact (t := bump t (t.glob.vars ax + t.glob.vars ay))
    · exact issueExact rfl
    · apply seqExact (t := bump (bump t (t.glob.vars ax + t.glob.vars ay))
        (t.glob.vars bx + t.glob.vars byQty))
      all_goals apply issueExact; simp [plus, evalExpr, IntBinOp.apply]
  have sums (t : State) :
      Exact F (.seq (.lassign outX (total ax bx cx)) (.lassign outY (total ay byQty cy))) t (finish t) :=
    seqExact (putExact outX (n := t.glob.vars ax + t.glob.vars bx + t.glob.vars cx) rfl)
      (putExact outY rfl)
  exact seqExact (putExact trips (n := 0) rfl) (seqExact (groups _) (sums _))

theorem groupedCorrect : Holds spec (program (dispatch grouped)) := by
  refine ⟨mainProc _, rfl, ?_⟩
  intro s _ pre o step
  refine ⟨.ok (result s), (execution _ s).2 o step, ?_⟩
  have bound := pre.2
  change sites s ≤ 2 at bound
  simp [spec, Exit.state, result, finish, afterGroups, State.updLocal, upd,
    show trips ≠ outX by decide, show trips ≠ outY by decide, show outX ≠ outY by decide, sites] at bound ⊢
  exact bound

def sample := input 2 1 3 0 0 0

theorem counterexample (c : Cmd) (bad : Interp.runRefutes
    (Interp.run 16 (program c).table c sample []) (fun e => decide (
    e.state.loc trips > 2 ∨ e.state.loc outX ≠ 5 ∨ e.state.loc outY ≠ 1)) = true) :
    ¬ Holds spec (program c) := by
  apply Interp.not_holds_of_runRefutes (proc := mainProc c) (σ₀ := sample)
    (n := 16) (hs := []) (bad := fun e => decide (
      e.state.loc trips > 2 ∨ e.state.loc outX ≠ 5 ∨ e.state.loc outY ≠ 1))
  · rfl
  · exact ⟨sample.glob.vars, sample.glob.arrs, rfl, fun _ => rfl⟩
  · simp [spec, sites, sample, input, flag, ax, ay, bx, byQty, cx, cy]
  · intro e h
    simp [spec, sample, input, ax, ay, bx, byQty, cx, cy] at h ⊢
    omega
  · exact bad

theorem perRowRejected : ¬ Holds spec (program (dispatch perRow)) := by
  apply counterexample
  decide

theorem lostQuantityRejected : ¬ Holds spec (program (dispatch grouped (plus byQty cy))) := by
  apply counterexample
  decide

#print axioms groupedCorrect
#print axioms execution
#print axioms perRowRejected
#print axioms lostQuantityRejected
end Dispatch
