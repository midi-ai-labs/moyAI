; ずれ2　特定の日だけ
; 日 d = 0..13（d = 0 が2027-02-01 月曜日）。
; 要件書 ルール3と定式化 (3) は、火曜日と金曜日の早番に揚げ物認定者2人以上。
; shift_plan.py は YOUBI = ["日","月","火","水","木","金","土"] を day.weekday() で引く。
;   day.weekday() は月曜日 = 0 なので、表の0番目「日」が月曜日に当たり、1日ずれる。
; 曜日を 0=日, 1=月, ..., 6=土 の番号で表す。

(declare-const d Int)
(assert (and (>= d 0) (<= d 13)))

; 本当の曜日：2/1は月曜日（1）
(define-fun true_youbi ((k Int)) Int (mod (+ k 1) 7))
; shift_plan.py の youbi()：weekday() = (k mod 7)、その位置の表の文字
(define-fun code_youbi ((k Int)) Int (mod k 7))

(define-fun required_fry ((k Int)) Bool (or (= (true_youbi k) 2) (= (true_youbi k) 5)))
(define-fun code_fry ((k Int)) Bool (or (= (code_youbi k) 2) (= (code_youbi k) 5)))

; (a) 要件では揚げ物の日なのに、コードでは制約がかからない日
(push)
(assert (and (required_fry d) (not (code_fry d))))
(check-sat)   ; 期待: sat（火・金が抜ける。d=1 が2/2火）
(get-value (d (true_youbi d) (code_youbi d)))
(pop)

; (b) 要件にない日に、コードが揚げ物の制約をかける日
(push)
(assert (and (not (required_fry d)) (code_fry d)))
(check-sat)   ; 期待: sat（水・土にかかる。d=2 が2/3水）
(get-value (d (true_youbi d) (code_youbi d)))
(pop)

; (c) 定式化 (3) の D_F = {2,5,9,12}（1始まり）が要件と一致するか
(push)
(define-fun formula_fry ((k Int)) Bool (or (= k 1) (= k 4) (= k 8) (= k 11)))  ; 0始まりに直した D_F
(assert (not (= (required_fry d) (formula_fry d))))
(check-sat)   ; 期待: unsat（定式化は正しい）
(pop)
