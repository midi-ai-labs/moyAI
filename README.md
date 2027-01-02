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
  <a href="https://github.com/midi-ai-labs/moyAI/releases">ダウンロード（Desktop 4.0.0）</a> ·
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

moyAIは、手元のプロジェクトを調べ、ファイルの編集やコマンドの実行まで頼めるコーディングエージェントです。たとえば「このエラーを再現し、原因を直してテストしてください」と頼むと、白黒を基調にした新しい画面で、進み具合、変更差分、テスト結果を確認できます。

**Desktop 4.0.0のコードネームは「FRE」** です。形式検証（Formal Reasoning Engine）から取りました。形式検証は初期設定でオフの実験機能で、仕事の質が上がるかは評価中です。普段の作業はオフのまま始められます。

## DesktopとHub

| 使い方 | Windows x64 の配布物 |
| --- | --- |
| このPCだけで使う | [Desktopの配布一覧](https://github.com/midi-ai-labs/moyAI/releases)で `moyAI-4.0.0-x64.msi`（約291 MB）を選びます。WebView2が必要です。 |
| チームでAIや仕事を共有する | 管理用PCには[Hubの配布一覧](https://github.com/midi-ai-labs/moyAI-Hub/releases)の `moyAI-Hub-1.3.0-x64.msi`、依頼や実行に使うPCにはDesktopを導入します。**更新はHubが先です。** |

別のPCでの新規導入はまだ確認していません。導入・更新・削除の手順とZIP版の使い方は[Windowsへの導入と更新](docs/user/windows-setup.md)にあります。

## Quick Start

自分のPCで使う場合は、次の4つの手順で始められます。

1. **AIを用意する。** LM Studioなどでモデルを起動し、接続先URLと接続方式を確認します。moyAIはモデルをダウンロードしたり起動したりしません。
2. **Desktopを開く。** MSIを開き、管理者の承認を受けて導入します。完了画面の「moyAIを開く」を選びます。次回からはスタートメニューの「moyAI」で開けます。
3. **接続する。** 「自分のPCで使う」を選び、URLと接続方式を入力します。「モデル一覧を読み込む」で選ぶかモデルIDを入力し、「操作の承認」を確認して「設定を保存してmoyAIを開く」を押します。
4. **仕事を頼む。** 左の「プロジェクト」の右にあるフォルダーの＋ボタンで作業場所を選び、依頼を送ります。右の「出力」でファイルや差分を開けます。

チームで使う場合は、管理者が[Hubを準備](https://github.com/midi-ai-labs/moyAI-Hub/blob/main/docs/team-preparation.md)し、各PCで `hub-config.moyai-join` を開いて[参加を申請](docs/user/getting-started.md#チームで使う)します。依頼だけをするPCにAIサーバーや実行用フォルダーは不要です。

## ほかにできること

- **サイドチャット**で、メインの作業を変えずに会話の内容について質問できます。
- 「**子エージェント**と分担して調べて」と頼めます。
- **プロジェクトの指示とSkills**を使い、`AGENTS.md` に作業のルールを、`SKILL.md` に繰り返し使う手順をまとめられます。
- HTTP経由で接続した**外部のMCPツール**をAIが使えます。
- **Docling**にPDFやWord文書を渡し、Markdownなどに変換できます。
- **[セキュリティの点検](docs/security-review.md)** は、対象と気になる点を指定して頼めます。

## 仕事の進め方と承認

- 大きな仕事は「原因の調査」「修正とテスト」など、結果を確かめられる単位で区切って頼むと、途中で方針を見直せます。AIが提出前に行う見直しは、正しさを保証しません。変更差分やテスト結果を確認してください。
- 承認方法は2つです。**「代理で承認」** は作業フォルダーの保護を維持し、必要な操作を別のAIが審査します。**「フルアクセス」** のときだけこの保護を外し、現在のWindows利用者の権限で実行します。[見送った操作と保護の範囲](docs/user/getting-started.md#操作の許可)をご確認ください。
- ×で画面を閉じても仕事は続きます。停止しても、すでに変更したファイルは元に戻りません。

## AIへの追加の問い合わせ

次の2つは初期設定でオンです。どちらもAIへの問い合わせが増え、接続先によっては追加の料金がかかります。

| 機能 | 使い方とオフにする場所 |
| --- | --- |
| プロジェクトのメモリ | 同じPC・プロジェクトで決定や訂正を次の会話に引き継ぎます。「設定」→「メモリ」→「メモリの設定」で「メモリを使う」をオフにします。 |
| 次の依頼の候補 | ローカルの仕事が終わると、空の入力欄に候補が出ることがあります。Tabで取り込み、送信するまで実行しません。「設定」→「画面設定」の「ウィンドウ」で「次の依頼の候補を出す」をオフにします。 |

[何がAIに送られるか](docs/user/getting-started.md#メモリと次の依頼の候補)と[形式検証の使い方と限界](docs/user/getting-started.md#形式検証モードを使う)は利用ガイドで説明しています。

## CLI・TUI

MSIで導入した実行ファイルは `%ProgramFiles%\moyAI\Desktop\app\bin` にあります。PowerShellで作業フォルダーを開き、次のいずれかを実行します。

```powershell
& "$env:ProgramFiles\moyAI\Desktop\app\bin\moyai.exe" run --dir . "主要なモジュールの役割を説明してください"
& "$env:ProgramFiles\moyAI\Desktop\app\bin\moyai.exe" tui --dir .
```

## 開発・検証

[設定例](config.example.toml) · [Windowsの保護を使う試験](docs/testing-windows-sandbox.md) · [GUI自動試験](tests/desktop_e2e/GUI_AUTOMATION.md) · [配布物の作成](docs/user/windows-setup.md#配布を作る担当者向け)

文章の作成と編集には、[yomiyasu](https://github.com/nanaism/yomiyasu)の編集原則を参考にした独自の指示を組み込んでいます。

## License

[MIT](LICENSE)。Copyright (c) 2026 Hideyoshi Takahashi。`midi-ai-labs` は本個人プロジェクトのGitHub namespaceです。
