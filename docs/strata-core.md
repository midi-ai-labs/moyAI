# Strata Core のブール検証

仕様の精査や設計を普段どおり依頼できる。moyAI は、規則の組み合わせに関する判断が変わりそうなとき、小さなモデルを自分で作って `strata_verify` を使うことがある。Core ソースを指定して直接検証することもできる。

Windows用検査器には `Init`、`Std`、`Lean` を収録する。LakeやMathlibに依存するプロジェクトのビルドは対象外となる。

既設のHiGHSコマンドと、ロックファイルに一致するPuLPが見つかった作業フォルダーでは、通常の環境情報にPuLPの公開APIの使い方も載る。実際に使えるアダプターは `pulp.listSolvers(onlyAvailable=True)` で確認できる。求解の実行は従来のシェル権限で行う。

```strata
program Core;
procedure Copy(input : bool, out result : bool)
spec { ensures [copied]: result == input; }
{
  result := input;
};
```

この例では、`input` が真でも偽でも代入後の `result` と一致するため、事後条件 `copied` は成立する。代入を `result := !input;` に変えると、検証器は `obligation_failed` と、その条件が偽になる入力を返す。

構文の診断には入力例 `diagnostic.syntax_example` が付く。手続きの末尾は最後の一つも含めて `};` と書く。診断を受けた入力の検証結果は `not_checked` で、例の内容は利用者のモデルの検査結果に含まれない。

ソースはツール引数 `source` で渡す。結果には構文、型検査、検証の各判定がある。`model_outcome = holds_in_submitted_model` は、対象部分の全ブール値で到達可能な表明と事後条件が成立し、各 `cover` に実現例があることを示す。`vacuous` は到達不能な表明を含む。`obligation_failed` は成立しない義務がある場合、`no_obligations` は義務がない場合、`not_checked` は検証に至らなかった場合に返る。

`checker_summary` には、実際にどの検査器を使ったかと提出したモデルの判定が表示される。ツールのメタデータにある `success` は検査処理が最後まで進んだことを示す。反例が見つかったときも `true` になる。プログラムの性質を判断するには `model_outcome` と各義務の結果を読む。

`evidence.rust_exhaustive` は Rust が全列挙して得た判定。`premises` はモデルに書かれた `requires` と `assume` の本文と位置を示す。分岐内の仮定は、その分岐を通ったときだけ効く。モデルの変数と業務の対応、実コードで起きることには別の証拠が必要になる。

義務ごとの `path_and_goal` と `path_and_not_goal` は、その地点で式を真または偽にできるかを示す。`satisfying_choice_values` と `falsifying_choice_values` は `choice_order` と同じ順で、手続き入口と非決定的な選択に与える値を表す。通らない分岐の選択値も含む。任意指定の `mode` は `deductive`、`bugFinding`、`bugFindingAssumingCompleteSpec` に対応し、重大度を切り替える。

比較元は [Strata の固定版](https://github.com/strata-org/Strata/tree/181fd7d745d952f883bb4714388f2ca99ec15f57)。Rust 実装の判定は、この部分言語に対する結果である。

ブール手続きでは `requires`、`ensures`、代入、`if`、`havoc`、`assume`、`assert`、`cover` を扱う。ソースは16 KiB・2,048トークン、入れ子は48段、独立な選択は手続きごとに12個、検証義務はプログラム全体で32件まで。整数やループを含むソース、および計算量の上限を超えるソースでは、該当する検査を未確定として返す。

## 通常の見直しでLeanを使う場合

moyAIが扱う問いを選び、構文・型・証明手順の修正中は元の命題と前提を保つ。反例や不足条件が見つかれば同じ例を仕様、実コード、出力に照合する。業務上の意味を決める情報がない場合は、条件と具体例を示して保留できる。モデル内の結果は対象の実行と区別して報告する。

個別の記録を評価する場合、`strata_verify` の `observations` に資料と行の参照、手続き名、その行で観測した入力を渡せる。省略した入力と `null` は未確定のまま調べる。各検査点に到達する場合について、すべて真、すべて偽、真偽の両方が可能、到達例がない、のいずれかを返す。両方が可能なら両方の例を返す。最大8件で、元のモデルと観測行の合計が既存の計算・証明上限に従う。RustとLeanの検査結果は同じ応答の `evidence` で確認する。資料から入力への対応は呼び出し元が与えたもので、検査器はその転記の正しさを保証しない。

Windows配布版にはLean 4.36.0と名前付き定理の検査器が入る。ブール手続きでは、Rustによる全列挙の結果が `evidence.rust_exhaustive` に入る。Leanの `checked` は同じモデルに対する到達可能性と証人を検査したことを示す。受理された定理名と型は `evidence.lean.declarations` に残り、各手続き・観測行の `certificate_program` と検証条件の順番で照合できる。証明の入力にはSHA-256が付く。計算量の上限やランタイム不足でLeanを実行しなかった場合は `not_run`、実行して証明を確立できなかった場合は `not_established` になる。

数量などを扱う場合は、通常のシェル権限で、環境情報の `named_lean_checker` が示す実行ファイルにLeanファイルと定理名を渡す。たとえば配布物の `app/bin` で `./moyai-lean-check.exe Review.lean Shipping.cost` を実行できる。ソースのSHA-256、Leanの版、指定した定理の型と依存公理をJSONで返す。検査器は対象ファイルを一時領域でコンパイルし、新しいLeanプロセスで宣言を照会する。同じディレクトリーにあるコンパイル済みインポートは入力として信頼する。検査対象のLeanソースはメタプログラムを実行できるため、一般のプログラムと同じ実行権限を使う。

`checked` はファイルで定義した指定の定理がカーネルに受理され、依存公理が `propext`、`Classical.choice`、`Quot.sound` の範囲にあることを表す。追加公理、プレースホルダー、インポートしただけの宣言、定理以外の宣言、未定義の名前は個別に記す。コンパイル失敗は反例を意味しない。反例を証明した場合、その反例を述べた定理が `checked` になる。
