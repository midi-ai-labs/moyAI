# Desktop MSIの導入・更新・削除の確認手順

この文書は、`moyAI-<版>-x64.msi` の導入・更新・アンインストールを実機で確かめる手順である。利用者向けの手順は[Windowsへの導入と更新](../../docs/user/windows-setup.md)を正とし、ここでは確認する観点と証拠だけを定める。

MSIは管理者承認（UAC）を必要とする。承認の操作だけを人に依頼し、MSIの起動、画面の操作、結果の確認とスクリーンショットはエージェントが行う。UACは、必要なビルドと起動前の確認を済ませてから最初に依頼する。

## 準備

1. 試験するMSIと、比較に使う一つ前の版のMSIを`project_sandbox/<task>/msi/`に置き、SHA-256を`RESULTS.md`に記録する。CIで作ったMSIは、CIの記録にあるSHA-256と一致することを確かめる。
2. 現在の状態を記録する。`HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*`で`DisplayName`が`moyAI`の`DisplayVersion`、`%ProgramFiles%\moyAI`の内容、サービス`MoyAISandbox`の状態、`%LOCALAPPDATA%\midi-ai-labs\moyai-data`の会話DBのSHA-256を残す。
3. Windows Installerのログを残すため、MSIは`msiexec /i <msi> /l*v <project_sandbox/<task>/msi/install.log>`で開く。`/qn`による無人導入は製品として確認していないため、通常の画面で操作する。

## 確認するケース

| ID | 状態と操作 | 期待する観測 |
|---|---|---|
| M01 新規導入 | moyAIのないPC（またはアンインストール後）でMSIを開き、画面に従って導入する | `%ProgramFiles%\moyAI\Desktop\app\bin\moyai-desktop.exe`と`%ProgramFiles%\moyAI\SandboxService\moyai-sandbox.exe`がある。`MoyAISandbox`が実行中。アンインストール情報の版がMSIの版と一致する。スタートメニューに「moyAI」がある。`.moyai-join`がmoyAIに関連付く。完了画面の「moyAIを開く」で起動し、「ヘルプ」→「moyAIについて」の版が一致する |
| M02 起動中の更新・仕事なし | 旧版を起動し、仕事のない状態で新しい版のMSIを開く | Windows Installerの終了依頼にmoyAIが同意して終了し、更新が完了する。ログに1611（アプリを閉じられない）がない。保存データのDBが残り、更新後の起動で以前の会話が表示される |
| M03 起動中の更新・仕事あり | 実行中の依頼がある状態で新しい版のMSIを開く | moyAIは終了を断り、仕事は止まらない。Windows Installerはファイルを置き換えずに案内を表示する。「ファイル」→「更新の準備（仕事の完了を待って終了）」で仕事が終わった後にMSIを開き直すと更新できる |
| M04 同じ版の再導入 | 導入済みと同じ版のMSIを開く | 完了し、版・サービス・保存データが変わらない。起動中だった場合はM02・M03と同じ終了依頼の扱いになる |
| M05 旧版への戻し | 新しい版が入ったPCで旧版のMSIを開く | 何も変更せずに終了し、ダウングレードできない旨を表示する。導入済みの版とファイルが変わらない |
| M06 アンインストール | 「設定」→「アプリ」→「インストールされているアプリ」で「moyAI」をアンインストールする | `%ProgramFiles%\moyAI\Desktop`と`SandboxService`、`MoyAISandbox`、スタートメニュー、`.moyai-join`の関連付けがなくなる。`%LOCALAPPDATA%\midi-ai-labs\moyai-data`の保存データは残る。アンインストールした利用者のサインイン時のRunner自動起動が解除される。Hubのフォルダーは残る |
| M07 ZIP版からの移行 | `Setup-moyAI.cmd`で導入したPCでMSIを開く | 旧方式の配置が削除され、サービスが登録し直される。保存データとHubのフォルダーが残る。移行後の初回起動で、旧方式のショートカット・関連付け・セットアップ記録が削除される |

Windows Installerの終了依頼に答える処理は、`src/installer_close.rs`の単体試験が、終了の可否と、サインアウト・シャットダウンを既定の処理に任せることを確認する。M02とM03は、その処理が実際のWindows Installerから呼ばれることを確かめる。

## 記録

`project_sandbox/<task>/RESULTS.md`に、ケースごとの版、MSIのSHA-256、操作、期待と観測、Windows Installerのログの終了コード、スクリーンショットのパスを残す。人に依頼したUACの承認は、その事実だけを記録する。実施しなかったケースは「未確認」として残し、合格に数えない。
