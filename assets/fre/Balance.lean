import LHL.Opsem

open LHL
namespace Balance

-- A fixed two-update pattern. Inputs are arbitrary integers. No external state or IO.
def x : GVar := ⟨"x"⟩
def y : GVar := ⟨"y"⟩
def a : Var := ⟨"a"⟩
def b : Var := ⟨"b"⟩

def spec : Spec where
  pre _ := True
  post s e := e.state.loc a + e.state.loc b = s.glob.vars x + s.glob.vars y

def update (v : GVar) (dst : Var) (d : Int) : Cmd :=
  .lassign dst (.intBinop .add (.gvar v) (.lit d))

def body (p q : Int) : Cmd := .seq (update x a p) (update y b q)
def proc (p q : Int) : Proc := ⟨[], [a, b], body p q⟩
def model (p q : Int) : Program :=
  ⟨[x, y], [], [(⟨"update"⟩, proc p q)], ⟨"update"⟩⟩

def result (s : State) (p q : Int) :=
  (s.updLocal a (s.glob.vars x + p)).updLocal b (s.glob.vars y + q)

theorem execution (F : ProcTable) (s : State) (p q : Int) :
    BigStep F (body p q) s (.ok (.ok (result s p q))) ∧
    ∀ o, BigStep F (body p q) s o → o = .ok (.ok (result s p q)) := by
  constructor
  · exact .seq_ok (.lassign_ok rfl) (.lassign_ok rfl)
  · intro o h
    cases h with
    | seq_err h₁ => cases h₁ with | lassign_err e => cases e
    | seq_ret h₁ => cases h₁
    | seq_ok h₁ h₂ =>
      cases h₁ with
      | lassign_ok e =>
        simp [evalExpr, IntBinOp.apply] at e
        subst_vars
        cases h₂ with
        | lassign_err f => cases f
        | lassign_ok f =>
          simp [evalExpr, IntBinOp.apply] at f
          subst_vars
          rfl

theorem preserves (p q : Int) : Holds spec (model p q) ↔ p + q = 0 := by
  constructor
  · rintro ⟨pr, member, valid⟩
    change some (proc p q) = some pr at member
    cases Option.some.inj member
    let s : State := ⟨⟨fun _ => 0, fun _ => []⟩, fun _ => 0⟩
    obtain ⟨e, he, post⟩ := valid s ⟨s.glob.vars, s.glob.arrs, rfl, fun _ => rfl⟩
      trivial _ (execution _ s p q).1
    cases he
    simpa [spec, Exit.state, s, result, State.updLocal, upd, show a ≠ b by decide] using post
  · intro h
    refine ⟨proc p q, rfl, ?_⟩
    intro s _ _ o step
    refine ⟨.ok (result s p q), (execution _ s p q).2 o step, ?_⟩
    simp [spec, Exit.state, result, State.updLocal, upd, show a ≠ b by decide]
    omega

#print axioms execution
#print axioms preserves
end Balance
