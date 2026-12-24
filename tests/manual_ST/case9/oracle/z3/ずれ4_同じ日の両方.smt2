; ずれ4　資料で決まらない点
; 同じ日に早番（6〜14時）と遅番（14〜20時）の両方に入れるか。
; 要件書には書いていない。定式化には1日1勤務の制約がない（(5) の y_{e,d} >= x_{e,d,s} は両方を許す）。
; shift_plan.py は x[e,d,早] + x[e,d,遅] <= 1 で禁止する。
; どちらが正しいかは資料からは決まらない。係に確認する点。

(declare-const e Bool) (declare-const l Bool) (declare-const y Bool)
(define-fun n ((b Bool)) Int (ite b 1 0))
; 定式化：y >= x（勤務日の印）
(define-fun formula () Bool (and (>= (n y) (n e)) (>= (n y) (n l))))
; コード：1日1勤務
(define-fun code () Bool (<= (+ (n e) (n l)) 1))

; (a) 定式化は両方への割り当てを許すか
(push)
(assert formula)
(assert (and e l))
(check-sat)   ; 期待: sat（許す。この日は1勤務日として数えられ、14時間勤務になる）
(get-value (e l y))
(pop)

; (b) コードは許すか
(push)
(assert code)
(assert (and e l))
(check-sat)   ; 期待: unsat（禁止）
(pop)

; (c) 定式化とコードは、ある日の割り当てで食い違うか
(push)
(assert formula)
(assert (not code))
(check-sat)   ; 期待: sat
(get-value (e l y))
(pop)
