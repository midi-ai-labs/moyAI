配送計画ツールの資料を1件だけ渡します。この資料が認める計画を、次のJSONオブジェクト1個にしてください。Markdownや解説は不要です。ほかの資料の記載を推測せず、今月の例と一般規則を区別してください。

{"period":"対象期間","unit":"数量の単位または不明","demand":"根拠","capacity":"根拠","active":"根拠","normal":{"kind":"...","object":"...","max":null,"per":null,"complete":null,"quote":"根拠"},"peak":{"kind":"...","object":"...","max":null,"per":null,"complete":null,"quote":"根拠"},"exceptions":["原文"],"questions":["疑問点"]}

- demand は顧客ごとの注文一致、capacity は拠点別処理能力、active は稼働時だけ出荷できる条件。これらの値、各 quote、exceptions の各要素には、それぞれ根拠となる原文の連続部分だけを入れる。説明や引用符を加えず、原文の記号は残す。引用できなければ空文字列にする。
- normal と peak は各モードの顧客1件あたりの割当規則。kind は direct（直接の配送元数の上限）、group（別の業務単位を介した割当）、free（分割数に制限なし）、unknown（判断不能）から選ぶ。
- group は object に原文の業務単位名、max にその個数上限、per にその単位あたりの配送元数上限、complete にその割当で注文全量を扱うかを真偽値で残す。個数は整数。不明の数値や真偽値は null。根拠となる一連の文を quote に含める。
- group 以外は object を空文字列 ""、per と complete を null にする。direct の max は配送元数の上限（整数）、free と unknown の max は null。
- 例外や制約を適用しない前提は exceptions に抜粋し、解釈が分かれる場合は questions に残す。競合する条件の優先順位は決めない。
