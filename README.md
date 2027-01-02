<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="logo/moyai-logo-dark.svg">
    <img src="logo/moyai-logo-light.svg" alt="moyAI" width="300">
  </picture>
</p>

<h1 align="center">moyAI</h1>

<p align="center"><strong>ローカルLLMと閉域環境のためのコーディングエージェント。</strong></p>

<p align="center">
  <a href="README.en.md">English</a> ·
  <a href="https://github.com/midi-ai-labs/moyAI/releases/tag/v3.2.1">ダウンロード v3.2.1</a> ·
  <a href="https://github.com/midi-ai-labs/moyAI-Hub">moyAI Hub</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#license">ライセンス</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="logo/moyai-desktop-dark.png">
    <img src="logo/moyai-desktop-light.png" alt="moyAI Desktopの画面" width="920">
  </picture>
</p>

<p align="center">Desktop 4.0.0：作業の結果と、右ペインのファイルタブで開いた変更差分</p>

## moyAI（もやい）とは

moyAIは、Desktop・CLI・TUIから使えるRust製のコーディングエージェントです。外部のOpenAI互換LLMサーバーへ接続し、プロジェクトを調べ、ファイルを編集し、コマンドを実行します。会話と成果も保存します。LLMサーバーやモデルの起動・終了・ダウンロードは行いません。

**moyAI Desktop v3.2.1 LYNX** は、会話の状態やフォルダーの表示など、3.2.0の画面の表示を修正した版です。Windows Installer（MSI）で導入・更新・削除できます。右ペインのファイルタブと変更差分、Markdown内のMermaid図の表示、仕事の完了を待って終了する「更新の準備」は3.2.0で追加しました。MSIにはWebView2が必要です。[3.2.1の変更点](docs/release/v3.2.1.md)を参照してください。

## DesktopとHub

| 製品 | 役割 | ダウンロード |
| --- | --- | --- |
| moyAI Desktop（このリポジトリー） | 依頼の入力、会話・成果の確認、PC上での仕事の実行。個人利用はHubなしで始められます。 | [Desktopの最新版](https://github.com/midi-ai-labs/moyAI/releases/latest) |
| [moyAI Hub](https://github.com/midi-ai-labs/moyAI-Hub) | AI接続、参加PC、共有プロジェクト、共有の会話と成果を管理するサーバー。複数PCで仕事を分担するときに使います。 | [Hubの最新版](https://github.com/midi-ai-labs/moyAI-Hub/releases/latest) |

チームで使う場合は、管理者が[Hubを準備](https://github.com/midi-ai-labs/moyAI-Hub/blob/HEAD/docs/team-preparation.md)し、各PCで[Desktopの参加手順](docs/user/getting-started.md#チームで使う)を進めます。Hub管理画面はWebブラウザーで開きます。仕事を依頼するだけのPCにHub本体の導入は不要です。

## できること

- ローカルプロジェクトとチャット、ファイル添付、作業内容・成果・保存済み会話の確認。
- 右ペインのタブでのファイル表示と変更差分の確認。Markdown内のMermaid図も描画します。
- メインの会話や選択内容について質問する、ツールを使わない独立したサイドチャット。
- 承認方法は「代理で承認」と「フルアクセス」の2つです。[操作の許可と保護の範囲](docs/user/getting-started.md#操作の許可)を参照してください。
- 子エージェントとの分担、進捗計画、長い会話の圧縮、Markdownへの会話保存。
- プロジェクト内の指示・Skills、外部HTTP MCPツール、文書処理用Doclingとの接続。
- Hubで許可した複数PCを使うプロジェクト。左のプロジェクト一覧に `Hub` 印で表示し、いつもの入力欄から依頼します。AIはプロジェクト内で許可された実行PCを選択できます。
- Desktop画面と独立して仕事を実行するWindows Runner。共有の会話・入力・公開した成果はHubへ保存します。

文章の新規執筆・編集と説明用コメントには、[yomiyasu](https://github.com/nanaism/yomiyasu)の編集原則を参考にしたmoyAI独自の文章指示を組み込んでいます。指定された読者・目的・ジャンルに合わせ、意味や条件を保ち、事実を述べる文章は提供された資料と照合するようAIに指示します。創作では、意図した語り口や曖昧さも保ちます。設定やスキルのインストールは不要です。

作業の最後に、AIが成果物を依頼内容と照らし合わせます。安全性も点検したい場合は、対象を指定して「セキュリティを点検して」と頼めます。[点検の内容と限界](docs/security-review.md)をご覧ください。

## Quick Start

3.2.1のWindows配布物では、次の順に進みます。

1. `moyAI-3.2.1-x64.msi` を開き、画面の案内に従ってインストールします。途中で管理者承認を求められます。完了画面の「moyAIを開く」を選ぶと **moyAI** が起動します。次回からはスタートメニューで開きます。ZIP版を使う場合や詳しい手順は、[Windows導入手順](docs/user/windows-setup.md)を参照してください。
2. 初回画面で目的を選びます。

   | 目的 | 選ぶ項目 |
   | --- | --- |
   | 自分のPCで作業する | 自分のPCで使う |
   | チームへ仕事を依頼する | チームに参加する |
   | このPCでチームの仕事を実行する | チームの仕事をこのPCで実行する |
   | Hubを準備する | チーム環境を用意する |

3. 個人利用ではAIの接続先・モデル・承認方式を保存し、プロジェクトのフォルダーを追加するかチャットを始めます。
4. チーム利用では、管理者から受け取った `hub-config.moyai-join` を開きます。管理者がPCの参加とプロジェクトでの用途を許可します。実行PCでは実行許可とプロジェクトごとの作業フォルダーも設定します。依頼だけをするPCにローカルAIや実行フォルダーは不要です。
5. プロジェクトを開いて依頼し、必要な操作承認、回答、成果ファイルを確認します。

moyAIのID・パスワード入力は不要です。同じWindowsユーザー名でも各PCは別のIDと鍵を持ちます。Hubへ参加しただけで全プロジェクトが使えるわけではありません。

Desktopの×ボタンを押すとトレイに入り、仕事は続きます。もう一度起動すると同じ画面に戻ります。メニューまたはトレイの **終了** は、このPCのRunnerの仕事と起動中アプリを停止します。Runnerの終了を確認してからDesktopも終了します。Hubは別に管理します。

詳しい手順は[使い始める](docs/user/getting-started.md)、[Windowsへの導入と更新](docs/user/windows-setup.md)、[初回設定と再開](docs/desktop-first-use.md)、[Hubプロジェクトの操作](docs/shared-work-desktop.md)を参照してください。公開済みv2.1.1は `bin/moyai-desktop.exe` から起動します。

## 設定

Windowsの共通設定は `%LOCALAPPDATA%\midi-ai-labs\moyai-data\desktop\config\config.toml` です。会話履歴などは同じ `desktop` の `data`、Hubの保存データは兄弟の `hub` へ保存します。既定保存先の旧データは、停止状態を確認して移行します。保存済みの利用者設定を製品の初期値で上書きしません。

**設定 → AIの接続** でMain（メイン）、Sub（サイドチャット）、Approve（承認）の接続を設定します。Hub設定がない場合は、接続方式・URL・モデルを入力します。LM Studio Responses、oMLXなどのOpenAI互換Chat Completionsに対応し、モデル一覧の取得とモデルIDの直接入力ができます。API認証が必要な場合は、秘密情報そのものではなく、それを保持する環境変数名を指定します。

Hub設定がある場合は同じ欄にHubの接続情報を表示し、Main・Sub・Approveそれぞれで標準モデルまたは登録済みモデルを選びます。初回接続時は、未設定の用途に利用可能な「Hubの標準モデル」を設定します。既存の個別選択は再接続しても保持します。Hubのモデル設定やバージョンが変わっても、選んだモデルが引き続き使える用途は自動で確認し直し、「Hubの標準モデル」を使う用途は新しい標準モデルに切り替わります。選んだモデルが削除された用途だけは、選び直して **モデル選択を保存** を押すまで送信できません。Hub管理者は用途ごとの標準モデルを保存できます。共有Runnerは仕事を始めるときに、実行PCのMainとApproveの選択を読み取って使います。Hub停止中に手入力の接続先へ自動で切り替わりません。

**接続設定をリセット** はHubが応答しなくても使えます。手入力のAI設定・ローカル会話・成果を保持して、別Hubへ登録し直せます。

共通設定は今後の仕事に適用し、選択したローカル会話のMain用設定で上書きできます。Subは独立した共通の接続設定とAPIキーの環境変数名を使います。Mainと同じキーを使う場合も、Subへ同じ環境変数名を明示してください。既存のサイドチャットは、閉じるまで開始時の接続と環境変数名を保持します。Main・Sub・Approveの入力の整理上限（`context_window`）を空欄にすると、各モデルのホストが知らせる値を使います。Hub経由で割り当て先が複数ある場合は、上限が不明な候補を131,072トークンとして、候補の中で最も小さい値を使います。LM Studioでは読み込み済みの割り当てを使います。値を取得できないときは既定の131,072トークンを使い、設定画面に理由を表示します。数字を保存してある場合はその値を使います。ホストに合わせるには数字を消して保存してください。モデルの読み込み・生成量・サンプリングはAIホストで設定します。[設定例](config.example.toml)と[Hubモデル接続](docs/hub-integration.md)を参照してください。

Approveは「代理で承認」でツール操作を審査するGuardianの接続です。接続先・モデル・APIキーの環境変数名・待機時間をMainと独立して設定できます。Approveが未設定なら、実行時のMainの接続を使います。Approveを明示設定した後はMainの変更を反映せず、接続に失敗してもMainへ切り替えません。「承認を求める」と「フルアクセス」ではApproveを呼び出しません。

自動圧縮を始める入力トークン数は、共通設定の `model.compaction_budget_tokens`（環境変数 `MOYAI_COMPACTION_BUDGET_TOKENS`）で指定できます。未指定なら通常の作業用上限を使います。正の値で、`context_window` から求めた実効入力上限以下にしてください。指定値と通常の作業用上限の小さい方で自動圧縮を始めます。`context_window = 131072`、設定値 `98304` の場合、入力の推定値が98,304トークンに達すると自動圧縮します。Hub経由のメインや共有実行にも適用し、生成量はAIホストで設定します。

AIに直接接続しているとき、接続できなかった場合、送信後に通信が切れた場合、利用上限に達した場合は、同じ接続先に同じ依頼を再送します。通信が途中で切れた場合は、その回の回答と未完了の操作を破棄します。完了した操作の結果は残り、その操作はやり直しません。利用上限（HTTP 429、SSEのエラーコード `429` / `rate_limit_exceeded`）では、本文・推論・ツール呼び出し・使用量のいずれも届いていない場合だけ再送します。

`model.max_retries` は初回送信を除いた再試行の上限です。既定は10回で、保存済みの値は変わりません。0で再試行を無効にできます。待ち時間は5秒、10秒、20秒と倍になり、最大300秒です。HTTP 429に有効な `Retry-After` があれば指定の秒数または日時を優先し、0秒や過去の日時ならすぐに再送します。画面には次に送る時刻が表示され、停止ボタンで待機を中止できます。再送で依頼の期限は延びません。認証エラー、依頼内容の誤り、無応答の時間切れは再試行しません。Hub経由では、端末から同じ依頼を自動で再送しません。

会話が長くなると、moyAIは古い思考を次の入力から外します。さらに空きが必要なときは、直前の応答とそれに属する操作・結果を残し、前の履歴を要約します。結果が大きすぎるときは、元の記録をたどれるようにして結果の中ほどを省きます。

再開時には、記録に残ったファイル変更や失敗、直近のコマンドの結果も引き継ぎます。要約が空などの理由で作り直しても使えなければ、この記録と元の依頼をもとに作業を続けます。過去の操作は新しい許可にはなりません。以前に圧縮した会話も引き続き開けます。

`read_history` ツールは、圧縮で有効な入力から外れた記録も含め、現在の会話の公開履歴を取得します。件数を制限した一覧・検索の後、特定の記録を分割して読めます。検索は `next_after`、本文は `next` を使って続けます。取得した記録は過去の観測や操作状態であり、新しい許可や現在のファイル内容の証明にはなりません。他の会話・非公開の推論・要求診断は選択できません。分岐した会話ではコピー先のIDを使って検索し、コピーされていない元の記録は取得できません。

### 次の依頼の候補

ローカル会話の仕事が終わると、次の依頼の候補を空の入力欄にグレーで表示します。Tabを押すと入力欄に入り、送信するまで実行しません。候補が合わないときは、そのまま別の文を入力してください。ふさわしい候補がないときや、Hubが混み合っているときは表示しません。

候補を作るため、直近の依頼と回答をその会話のAIへもう一度送ります。接続先によっては利用料がかかります。新しい依頼を送ると候補作りを取りやめます。設定の「画面設定」でオフにできます。

### 形式検証モード（実験機能）

文書やコードにある条件や手順の食い違いを、検証ツール（Z3、Lean）で調べる機能です。仕事の質が上がるかは評価中です。初期設定はオフで、入力欄の「形式検証」のスイッチで会話ごとにオンにします。一度オンにした会話ではオフに戻せません。オフで作業するときは新しい会話を始めてください。

オンの会話では、作業AIが調べたい条件を式にして検証します。結果は回答と一緒に「形式検証の結果」で読めます。AIへの問い合わせと検証が増えるため、時間がかかり、接続先によっては利用料も増えます。検証できなくても仕事は続きます。

結果は、AIが式にした範囲だけのものです。式が元の文書の意味と合っているかは、結果に載る問いと引用で確かめてください。反例がないことは、文書やコード全体が正しいことを意味しません。

### プロジェクトのメモリ

同じPCで同じプロジェクトの新しい会話に、以前の決定や訂正などを引き継ぎます。初期設定はオンです。設定の「メモリ」で「メモリの設定」を開くと、オフにできます。一度オフにすると、更新や再起動の後もオフのままです。共有会話、サイドチャット、子エージェントは対象外です。

オンの間の仕事が終わり、moyAIを開いたまま10分間仕事がなければ、本人の発言と直前の回答、最後の回答、メモリの索引を、その会話のAIに送って整理します。接続先によっては利用料がかかります。整理中に新しい依頼を送ると、そちらを優先します。

整理の前に終了しても、次の起動後に整理を再開します。整理を待たずに新しい会話を始めても、AIは同じプロジェクトでメモリをオンにしていた間の未整理の発言と最後の回答を参照できます。

プロジェクト名の横にある本のボタンで、前回の整理日時と結果を確認できます。保存した件数、残す内容がなかったこと、失敗した場合はその理由を表示します。ここでメモを読んだり、直したり、消したりできます。AIは本人が直したメモを上書きしません。会話を削除すると、その会話だけを根拠とするメモも消えます。メモリは操作の許可には使いません。

オフにすると整理と次の依頼からの参照を止めます。保存したメモは残ります。オフにしたりメモを消したりしても、すでに会話で読んだ内容はその履歴に残ります。

## CLI・TUI

```bash
moyai run --dir /path/to/workspace "このプロジェクトの主要モジュールを調べて要約してください。"
moyai tui --dir /path/to/workspace
moyai desktop --dir /path/to/workspace
moyai model availability --base-url http://omlx-host:8119/v1 --provider-profile openai_compatible
```

3.2.1の実行ファイルは、導入先の `%ProgramFiles%\moyAI\Desktop\app\bin\`（ZIP版は展開先の `app/bin/`）にあります。CLI・TUI・DesktopはRustの共通実装と利用者設定を使います。引数の詳細は `moyai --help` と各コマンドのヘルプで確認してください。

WindowsのRunとTUIは、導入済みsandbox helperを使い、起動時のUACは不要です。help・versionや実行を始めないmetadata commandではsandbox helperを起動しません。

## プロジェクトごとの指示

`AGENTS.md`、`CLAUDE.md`、`.moyai/rules*`、`.moyai/commands/*.md`、ローカルの `SKILL.md` を利用できます。モデルに渡すSkill一覧は組み込みを含めて最大64件・16 KiBです。先に名前を収め、残りの枠に説明を載せます。ファイルとツールの利用範囲は、選択した作業フォルダーと操作権限に従います。Hubプロジェクトへ再参加するときも、AIが通常の作業として実ファイルから状態を把握し、専用の履歴復元処理は行いません。

外部HTTP MCPツールの実行を停止すると、moyAIは実行中の呼び出しのIDを指定して停止を通知します。処理を中断できるかどうかは接続先によります。moyAI同士の旧手動配信は新規導入の入口ではなく、現在はHubプロジェクトを使います。旧記録は[MCP履歴](docs/mcp-history-guide.md)から参照できます。

通常のシェル実行では、標準出力・標準エラーが上限を超えると、それぞれの先頭と末尾を残し、省いたバイト数を表示します。プレビューの保存先から、取り込んだ範囲を確認できます。

## 操作権限と利用上の制限

主な導入・検証対象はWindows x64です。WebView2とVisual C++ランタイムは配布物へ同梱するか、組織側で導入します。Setupによるダウンロードはなく、利用先にRust・Node・開発サーバーは不要です。

「代理で承認」では別のAIが操作を審査します。許可した後もコマンドにはWindowsの作業フォルダー保護が適用されます。「フルアクセス」は現在のWindows利用者の権限で実行します。これはOS全体の完全隔離を保証するものではありません。ネイティブなプロセス保護はWindowsのみで、他OSでは保護が必要なプロセス操作を拒否します。Unixの既存ファイル更新・削除は、バックアップを残した部分完了エラーになる場合があり、表示された保存先の確認が必要です。

管理者による導入で、WindowsのProgram Files配下に固定のsandbox helperと、必要時にLocalSystemで開始する `MoyAISandbox` サービスを配置します。実行物と登録設定は管理者とSYSTEMだけが変更でき、通常利用者は照会と開始だけができます。通常アプリとRunnerは一般ユーザー権限のまま動作し、この導入で個々のtool操作を許可したり、失敗した制限付きcommandをフルアクセスで自動再実行したりしません。sandboxはローカルWindows SAMアカウントとActive Directoryのドメインアカウントに対応します。ドメインアカウントでの制限付き実行には、PCのドメイン参加、ドメインコントローラーへの接続、利用者のグループ所属を読み取る権限が必要です。Microsoft Entra IDだけのアカウントは未対応です。非対応のアカウント種別やhelperの検証失敗では起動を中止し、ドメイン照会・認証の失敗では操作を中止します。許可済みworkspace / TEMP内での標準Python private directoryとpytest一時directoryの利用は、project fileの変更や制限外実行の依頼なしに動作することが要件です。workspace外や別effectへの制限は別に確認します。

通常の配置フォルダーから起動してください。helperや同梱runtimeまでのpathにjunction・symbolic linkなどのreparse pointがある場合は起動を拒否するため、配布物全体を通常のフォルダーへ移してください。

停止や発言の編集は、作成済みファイルや起動済みアプリを元に戻しません。編集・再送できるのは最新の発言だけです。本文を編集しても元の画像や添付は保持します。添付を変更する場合は、新しい依頼として送ってください。停止要求の受付と、実プロセスの停止確認は別です。

RunnerはWindows利用者のログオン中に動作します。Desktopと、ログオン時自動起動を含む独立Runnerは、UACなしで導入済みhelperを使い、それぞれlifetime leaseを保持します。利用がなくなるとhelperは停止しますが、Runner自体をWindows serviceとして動かすわけではありません。Desktop／Hub本体の導入・更新・削除と、共通helperの更新・削除には管理者承認が必要です。実行中のDesktop・CLI・Runnerがなければ、Setupが残った共通helperを通常停止して更新・削除します。共通helperは、アンインストール画面で明示的に選択した場合だけ削除します。HubのルートCAの自動入替、初期状態のPC・物理別PCでの正式配布受入は、ローカル自動試験の成功だけでは確認できません。モデルの回答品質とツール対応は接続先に依存します。[共有Runner](docs/runner-shared.md)、[ローカルRunner](docs/runner-local.md)、[継続コマンド](docs/managed-shell-guide.md)も参照してください。

## 開発・検証

```bash
npm ci
npm run build:desktop-web
cargo build
```

変更内容に応じて次の検証を選びます。

```bash
cargo fmt --all -- --check
cargo check --all-features
cargo test -- --test-threads=1
npm run test:desktop-web
npm run verify:gui -- --suite smoke
```

Windowsのnative sandbox試験には、明示的に起動承認したhelper testhostが必要です。対応するlibtestのビルドと実行は[Windows sandbox試験ガイド](docs/testing-windows-sandbox.md)に従ってください。

[GUI自動試験](tests/desktop_e2e/GUI_AUTOMATION.md)と[手動試験](tests/manual_ST/README.md)に入口があります。実画面・実際のLLMによる確認と、試験用データによる検証は区別します。実装の詳細は[src](src/)と[複数PCの設計](docs/design/multi-device-session.md)、対応するテストを参照してください。

以前の3.0.0候補では、Manual ST Case1〜7と復元試験、同じWindows PC上の仮想WinA/WinBによる実行・成果受渡しを試験しました。生成コードの評価NGとSide Chat回答の精度不足を含め、当時の結果は過去の証跡として保持しています。3.0.4の修正と検証の記録は、開発workspaceの `project_sandbox/local-submit-diagnosis-20261025/RESULTS.md` にあります。3.0.5の実動作確認は行っていません。Windows 10 2016 LTSBで報告された起動失敗の原因は未確定で、このOSでの実機確認も未実施です。AD環境からHubを使った動作報告はありますが、ADのtokenとグループに対するアクセス拒否を確かめる専用試験は未確認です。新規PCへの導入、物理別PC・LAN・Firewallの確認にも別の証跡が必要です。

公開配布はcleanな確定commitから `scripts/package-release.ps1` で作成します。Desktop・CLI・Runner・cleanup・sandbox helperを再ビルドし、版とcommitに対応する手動GUI証跡、Hubは別配布物の実バイナリとの組合せを確認します。資材と引数は[配布を作る担当者向け](docs/user/windows-setup.md#配布を作る担当者向け)を参照してください。配布物の実動作確認後に、ZIP・manifest・SHA256を公開します。

### MSIを作る

Windows Installerの導入用パッケージは、WiX v7（.NET SDK 8以降と `dotnet` が必要）で作ります。WiX v7はビルドのたびに利用条件（OSMF EULA）への同意を求めるため、`installer/moyAI.wixproj` で同意を指定しています。

```powershell
npm ci
npm run build:desktop-web
cargo build --locked --release --bin moyai --bin moyai-desktop --bin moyai-runner --bin moyai-cleanup-desktop --bin moyai-sandbox
dotnet build installer/moyAI.wixproj -c Release -t:Rebuild
```

版は `Cargo.toml`、実行ファイルは `target\release`、第三者通知は `installer\THIRD_PARTY_NOTICES.txt` から読みます。`-t:Rebuild` を付けないと、前回の中間ファイル（`installer\obj`）が再利用され、版やProductCodeが更新されないことがあります。`.cargo/config.toml` でC実行環境を静的にリンクするため、MSIにVisual C++のDLLは含めません。WebView2は導入済みのEvergreen版を使い、見つからない場合は導入を始めずに案内を表示します。

依存を変えた場合は `python scripts/third-party-notices.py installer/THIRD_PARTY_NOTICES.txt` で第三者通知を作り直してcommitします。リリース用のMSIは `.github/workflows/msi.yml` がタグの追加または手動実行で作り、artifactとして置きます。このworkflowは、commit済みの第三者通知が作り直した内容と一致しない場合に失敗します。artifactのMSIを実機で導入して確認してから、リリースへ添付します。

## License

[MIT](LICENSE)。Copyright (c) 2026 Hideyoshi Takahashi。`midi-ai-labs` は本個人プロジェクトのGitHub namespaceです。
