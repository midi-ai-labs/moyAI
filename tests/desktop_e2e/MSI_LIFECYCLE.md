# Desktop MSIの導入・更新・削除の確認手順

この文書は、`moyAI-<版>-x64.msi` の導入・更新・アンインストールを実機で確かめる手順である。利用者向けの手順は[Windowsへの導入と更新](../../docs/user/windows-setup.md)を正とし、ここでは確認する観点と証拠だけを定める。

MSIは管理者承認（UAC）を必要とする。承認の操作だけを人に依頼し、MSIの起動、画面の操作、結果の確認とスクリーンショットはエージェントが行う。UACは、必要なビルドと起動前の確認を済ませてから最初に依頼する。

## 準備

1. 試験するMSIと、比較に使う一つ前の版のMSIを`project_sandbox/<task>/msi/`に置き、SHA-256を`RESULTS.md`に記録する。CIで作ったMSIは、CIの記録にあるSHA-256と一致することを確かめる。
2. 現在の状態を記録する。`HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*`で`DisplayName`が`moyAI`の`DisplayVersion`、`%ProgramFiles%\moyAI`の内容、サービス`MoyAISandbox`の状態、`%LOCALAPPDATA%\midi-ai-labs\moyai-data`の会話DBのSHA-256を残す。
3. Windows Installerのログを残すため、MSIは`msiexec /i <msi> /l*v <project_sandbox/<task>/msi/install.log>`で開く。`/qn`による無人導入は製品として確認していないため、通常の画面で操作する。
4. `./scripts/test-msi-uninstall.ps1 -PackageFile <msi>`で、完成したMSIのサービス停止、復元の順序と実行条件を調べる。この試験はMSIを適用しない。実際に印が戻るかどうかはM06で確認する。

## 確認するケース

| ID | 状態と操作 | 期待する観測 |
|---|---|---|
| M01 新規導入 | moyAIのないPC（またはアンインストール後）でMSIを開き、画面に従って導入する | `%ProgramFiles%\moyAI\Desktop\app\bin\moyai-desktop.exe`と`%ProgramFiles%\moyAI\SandboxService\moyai-sandbox.exe`がある。`MoyAISandbox`が実行中。アンインストール情報の版がMSIの版と一致する。スタートメニューに「moyAI」がある。`.moyai-join`がmoyAIに関連付く。完了画面の「moyAIを開く」で起動し、「ヘルプ」→「moyAIについて」の版が一致する |
| M02 起動中の更新・仕事なし | 旧版を起動し、仕事のない状態で新しい版のMSIを開く | Windows Installerの終了依頼にmoyAIが同意して終了し、更新が完了する。ログに1611（アプリを閉じられない）がない。保存データのDBが残り、更新後の起動で以前の会話が表示される |
| M03 起動中の更新・仕事あり | 実行中の依頼がある状態で新しい版のMSIを開く | moyAIは終了を断り、仕事は止まらない。Windows Installerはファイルを置き換えずに案内を表示する。「ファイル」→「更新の準備（仕事の完了を待って終了）」で仕事が終わった後にMSIを開き直すと更新できる |
| M04 同じ版の再導入 | 導入済みと同じ版のMSIを開く | 完了し、版・サービス・保存データが変わらない。起動中だった場合はM02・M03と同じ終了依頼の扱いになる |
| M05 旧版への戻し | 新しい版が入ったPCで旧版のMSIを開く | 何も変更せずに終了し、ダウングレードできない旨を表示する。導入済みの版とファイルが変わらない |
| M06 アンインストール | 下記の手順で保護付き作業を行い、「設定」→「アプリ」→「インストールされているアプリ」で「moyAI」をアンインストールする | 作業フォルダーの整合性の印が元に戻り、全件を戻せた場合だけ台帳が消える。`%ProgramFiles%\moyAI\Desktop`と`SandboxService`、`MoyAISandbox`、スタートメニュー、`.moyai-join`の関連付けがなくなる。`%LOCALAPPDATA%\midi-ai-labs\moyai-data`の保存データは残る。アンインストールした利用者のサインイン時のRunner自動起動が解除される。Hubのフォルダーは残る |
| M07 ZIP版からの移行 | `Setup-moyAI.cmd`で導入したPCでMSIを開く | 旧方式の配置が削除され、サービスが登録し直される。保存データとHubのフォルダーが残る。移行後の初回起動で、旧方式のショートカット・関連付け・セットアップ記録が削除される |

Windows Installerの終了依頼に答える処理は、`src/installer_close.rs`の単体試験が、終了の可否と、サインアウト・シャットダウンを既定の処理に任せることを確認する。M02とM03は、その処理が実際のWindows Installerから呼ばれることを確かめる。

## M06で作業フォルダーの印を確かめる

1. 試験専用の新しい作業フォルダーと、その中のファイルを用意する。両方の `icacls <パス>` の出力とファイルのSHA-256を記録する。フォルダーを登録し、保護付きの読み取りを実行する。削除前に「低い整合性」の印が付いたことを確かめる。印が付かなければ復元を合格としない。
2. M02・M04と続けて試す場合は、更新前後で印と台帳が残ることを確認する。詳しいログを残す場合は、設定画面からの削除に代えて `msiexec /x <導入したMSI> /l*v <ログのパス>` を使う。更新で復元が実行されず、削除ではサービス停止後、ファイル削除前に `RestoreSandboxLabels` が実行されたことをログで確認する。命令を設定しただけの行は実行の証拠にしない。
3. 削除後、同じ対象の印が作業前の状態に戻り、ファイルのSHA-256が変わらないことを確認する。全件を戻せた場合は `%ProgramFiles%\moyAI\MoyAISandbox.labels` が消える。戻せない場所があった場合は、削除が完了し、台帳の `roots.sqlite` が残り、MSIログに該当のパスが出ることを確認する。復元できなかった場所は記録し、印や台帳を手で変更しない。

## 記録

`project_sandbox/<task>/RESULTS.md`に、ケースごとの版、MSIのSHA-256、操作、期待と観測、Windows Installerのログの終了コード、スクリーンショットのパスを残す。人に依頼したUACの承認は、その事実だけを記録する。実施しなかったケースは「未確認」として残し、合格に数えない。
