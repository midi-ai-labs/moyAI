def goal := ∀ s, sat pre s → Safe f (compile plan) s (fun e => sat post e.state)
def cert : Option (PLift goal) := by
  first
  | refine some ⟨?_⟩
    unfold goal
    apply sound (exact_valid f)
    apply valid
    all_goals simp only [plan,wp,obligations,sat,pre,post]
    all_goals try hoare_simp
    all_goals repeat' first | apply And.intro | (intro x)
    all_goals try simp only [sat] at *
    all_goals try hoare_simp at *
    all_goals repeat' first | apply And.intro | (intro x)
    all_goals try hoare_simp at *
    all_goals (first | omega | grind)
  | exact none
#eval IO.println (if cert.isSome then "proved" else "unproved")
