; ずれ3　打ち消し合い
; 連続する2日（前日・翌日）の勤務を考える。e1/l1 = 前日の早番/遅番、e2/l2 = 翌日の早番/遅番。
; 要件書 ルール4：遅番に入った人を翌日の早番に入れない → not (l1 and e2)
; 定式化 (4) の説明文は要件と同じだが、式は x[d,早] + x[d+1,遅] <= 1 → not (e1 and l2)（早番の翌日の遅番を禁止）
; shift_plan.py は x[days[i],早] + x[days[i-1],遅] <= 1。i = 翌日とすると not (e2 and l1)
;   定式化の式から見ると +1 を付ける側が逆。結果として要件と一致する。

(declare-const e1 Bool) (declare-const l1 Bool) (declare-const e2 Bool) (declare-const l2 Bool)
(define-fun n ((b Bool)) Int (ite b 1 0))
(define-fun requirement () Bool (not (and l1 e2)))
(define-fun formula () Bool (<= (+ (n e1) (n l2)) 1))
(define-fun code () Bool (<= (+ (n e2) (n l1)) 1))

; (a) 定式化と要件が食い違う並び
(push)
(assert (not (= formula requirement)))
(check-sat)   ; 期待: sat
(get-value (e1 l1 e2 l2 formula requirement))
(pop)

; (b) コードと要件が食い違う並び
(push)
(assert (not (= code requirement)))
(check-sat)   ; 期待: unsat（コードは要件どおり）
(pop)

; (c) 定式化とコードが食い違う並び
(push)
(assert (not (= formula code)))
(check-sat)   ; 期待: sat（定式化だけを直すと、コードとの対応が崩れる）
(get-value (e1 l1 e2 l2 formula code))
(pop)
