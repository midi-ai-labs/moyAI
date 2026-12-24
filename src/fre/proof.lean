import LHL.Hoare.HoareSoundAndComplete
import LHL.Interp.Sound
import LHL.Hoare.HoareHelpers
set_option maxRecDepth 20000
open LHL LHL.Hoare
set_option maxHeartbeats 1000000
set_option linter.unusedSimpArgs false
def f : ProcTable := fun _ => none
def sat (b : BExpr) (s : State) : Prop := evalBExpr b s = .ok true

inductive Step where
  | set (x : Var) (e : Expr)
  | skip
  | seq (a b : Step)
  | branch (b : BExpr) (yes no : Step)
  | loop (index : Nat) (b i : BExpr) (body : Step)
def compile : Step → Cmd
  | .skip => .skip
  | .set x e => .lassign x e
  | .seq a b => .seq (compile a) (compile b)
  | .branch b y n => .ite b (compile y) (compile n)
  | .loop _ b _ body => .whileDo b (compile body)
def wp : Step → (Exit → Prop) → Assn
  | .skip, q => fun s => q (.ok s)
  | .set x e, q => fun s => ∃ v, evalExpr e s = .ok v ∧ q (.ok (s.updLocal x v))
  | .seq a b, q => wp a (SeqPost (wp b q) q)
  | .branch b y n, q => fun s =>
      (∃ v, evalBExpr b s = .ok v) ∧
      (evalBExpr b s = .ok true → wp y q s) ∧
      (evalBExpr b s = .ok false → wp n q s)
  | .loop _ _ i _, _ => sat i
def obligations : Step → (Exit → Prop) → Prop
  | .skip, _ | .set .., _ => True
  | .seq a b, q => obligations a (SeqPost (wp b q) q) ∧ obligations b q
  | .branch _ y n, q => obligations y q ∧ obligations n q
  | .loop _ b i body, q =>
      (∀ s, sat i s → ∃ v, evalBExpr b s = .ok v) ∧
      (∀ s, sat i s → evalBExpr b s = .ok true → wp body (LoopPost (sat i) q) s) ∧
      (∀ s, sat i s → evalBExpr b s = .ok false → q (.ok s)) ∧
      obligations body (LoopPost (sat i) q)
theorem valid (c : Step) (p : Assn) (q : Exit → Prop)
    (h : ∀ s, p s → wp c q s) (hs : obligations c q) :
    HoareP f (ExactContracts f) p (compile c) q := by
  induction c generalizing p q with
  | skip => exact .skip h
  | set x e => exact .lassign h
  | seq a b ha hb =>
    exact .seq (R := wp b q) (ha _ _ h hs.1) (hb _ _ (fun _ x => x) hs.2)
  | branch b y n hy hn =>
    exact .ite (fun s x => (h s x).1)
      (hy _ _ (fun s x => (h s x.1).2.1 x.2) hs.1)
      (hn _ _ (fun s x => (h s x.1).2.2 x.2) hs.2)
  | loop _ b i body hb =>
    exact .whileDo (I := sat i) h hs.1
      (hb _ _ (fun s x => hs.2.1 s x.1 x.2) hs.2.2.2) hs.2.2.1
