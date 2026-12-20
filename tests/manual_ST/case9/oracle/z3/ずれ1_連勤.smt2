; ずれ1　境目
; 要件書 ルール5「6日以上の連続勤務は禁止」= 6日続けて働く並びがあってはならない。
; 定式化 (5) と shift_plan.py は「どの連続した7日間でも勤務日は6日以下」。
; 7日間の勤務（w1〜w7、働いた日がtrue）で、定式化は満たすが要件は破る並びがあるかを調べる。
; sat なら、6連勤を許してしまう具体例がモデルとして出る。

(declare-const w1 Bool) (declare-const w2 Bool) (declare-const w3 Bool) (declare-const w4 Bool)
(declare-const w5 Bool) (declare-const w6 Bool) (declare-const w7 Bool)
(define-fun n ((b Bool)) Int (ite b 1 0))

; 定式化 (5)：7日間の勤務日は6日以下
(define-fun formula () Bool
  (<= (+ (n w1) (n w2) (n w3) (n w4) (n w5) (n w6) (n w7)) 6))
; 要件 ルール5：この7日間の中に6日続けて働く並びがない
(define-fun requirement () Bool
  (and (not (and w1 w2 w3 w4 w5 w6))
       (not (and w2 w3 w4 w5 w6 w7))))

(assert formula)
(assert (not requirement))
(check-sat)   ; 期待: sat（ずれあり）
(get-value (w1 w2 w3 w4 w5 w6 w7))
