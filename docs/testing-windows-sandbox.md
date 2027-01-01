# Windows native sandbox testhost

moyAI repositoryのルートから、既存の依存とruntimeを使って確認する。依存やruntimeを追加・downloadしない。対応するlocal SAM accountまたはActive Directory domain accountでログオンし、試験はmediumのPowerShellから実行する。ADの実機試験にはdomainに参加したPCと到達可能なdomain controllerが必要になる。固定serviceの初回導入・更新・削除だけは、管理者承認を受けた公式セットアップで行う。

## 導入済みサービスを使うライブラリ試験

通常ユーザーのPowerShellで次を実行すると、ライブラリ試験のビルド、testhostの起動、endpointの引継ぎ、testhostの終了までを行う。UACは求めず、サービスの登録・設定・ファイルは変更しない。

```powershell
& .\scripts\test-with-installed-sandbox.ps1 -EvidenceRoot '<project_sandbox\<task>\の新しいフォルダー>'
```

- 既定の引数は `--test-threads=1`。対象を絞る場合は `-TestArguments 'tool::sandbox_process::,--test-threads=1'` のようにコンマで区切る。`-Release`、`-Features` はビルドと試験の両方に使う。
- 開発ビルドの `moyai-sandbox.exe` が導入済みのものと同じ場合は、ビルドした場所で試験する。異なる場合は、試験バイナリを証拠フォルダーへコピーし、導入済みhelperの複製を隣に置いて試験する。この場合はサービス側の変更を確認できないと警告する。サービス側を変更したときは、下の手順で導入し直してから実行する。
- `-RunnerGate` を付けると、同じtesthostとlibtestで[Runnerの実プロセス試験](runner-local.md#実プロセス検証)の6件も実行する。配布にはライブラリとRunnerの両方を絞り込みなしで実行した記録が必要。途中で起動した子の結果と区別するため、各試験の最後の集計で成功と `0 filtered out` を確認する。
- 結果は証拠フォルダーの `summary.json`（source commitと作業ツリーに変更がなかったか、方式、両helperのSHA-256、試験の集計、失敗した試験名、Runnerの試験の集計）と各ログに残る。条件に一致する試験が0件の場合は失敗として終了する。
- testhostの終了を30秒以内に確認できない場合は、強制終了せず証拠フォルダーを保持してエラーで終了する。

## 開発ビルドのhelperを導入する試験

Windowsのworkspace-write試験は、実製品と同じ固定sandbox serviceを使う。通常ユーザーのPowerShellで、先にhelperとlibtestを同じsource・build profile・featuresからビルドし、compiler-artifactの`profile.test=true`、`target.kind=["lib"]`に対応する`executable`を明示して選ぶ。次はdebugの例であり、releaseで確認する場合は両コマンドに`--release`を付ける。必要なfeaturesも両コマンドに揃える。最新時刻のglobで実行ファイルを選ばない。

```powershell
cargo build --offline --bin moyai-sandbox
cargo test --offline --lib --no-run --message-format=json
```

試験の前に、ビルドした同一helperを含む検証済み配布directoryを用意し、同梱の`Setup-Sandbox.ps1 -SourceRoot <配布directoryの絶対パス>`でPC共通helperを導入・更新する。この操作だけは管理者権限の64bit Windows PowerShell 5.1で実行し、UACは本人が操作する。`SourceRoot`には`deployment.json`と同梱ファイルを検証できる配布directoryを指定し、`target/debug`や`target/release`をそのまま渡さない。配布物の作成・照合は[Windowsセットアップ](user/windows-setup.md)と現行のpackage手順に従い、配布物のhelperとlibtestに隣接するhelperのSHA-256、source・profile・featuresの対応を記録する。未取得の依存やruntimeはこの準備のためにdownloadしない。

PC共通helperはProgram Files配下へ固定配置され、`MoyAISandbox`というdemand-start serviceとして登録される。更新・削除前には、そのPCのすべてのmoyAI Desktop・CLI/TUI・Runner・testhostを正常終了する。セットアップは稼働中の処理を強制停止しない。

既存の [`sandbox_broker::client::tests::launch_host`](../src/sandbox_broker/client.rs) は、通常ユーザーのまま導入済みserviceを必要時に開始し、試験family、endpointの保存、終了までの所有を担う。この起動でUACは求めない。endpointファイルは内容の書込みと同期を終えてから公開し、既存ファイルは上書きしない。次はPowerShell 7.4以降の例であり、`$libtest`と`$taskRoot`を実際の絶対パスへ置き換える。task directoryは`project_sandbox/<task>/`に用意する。helperはlibtestの`deps/`の一つ上、`moyai-sandbox.exe`として必要になる。

```powershell
$libtest = '<compiler-artifact executable absolute path>'
$taskRoot = '<absolute project_sandbox task directory>'
$testRoot = Join-Path $taskRoot ('native-testhost-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $testRoot | Out-Null
$endpointPath = Join-Path $testRoot 'endpoint.json'
$testHost = Start-Process -FilePath $libtest -PassThru -WindowStyle Hidden `
  -ArgumentList @('sandbox_broker::client::tests::launch_host', '--exact', '--ignored', '--nocapture') `
  -Environment @{ MOYAI_SANDBOX_TEST_DIRECTORY = $testRoot; MOYAI_SANDBOX_ENDPOINT = $null } `
  -RedirectStandardOutput (Join-Path $testRoot 'host.stdout.log') `
  -RedirectStandardError (Join-Path $testRoot 'host.stderr.log')
try {
  # 導入済みserviceへの接続を待つ。ここではUACを表示しない。
  $readyBy = [DateTime]::UtcNow.AddSeconds(90)
  while (-not (Test-Path -LiteralPath $endpointPath)) {
    if ($testHost.HasExited) { throw 'testhost exited before endpoint readiness; inspect host logs' }
    if ([DateTime]::UtcNow -ge $readyBy) { throw 'testhost endpoint not ready; inspect installed service identity and host logs' }
    Start-Sleep -Milliseconds 100
  }
  $testInfo = [System.Diagnostics.ProcessStartInfo]::new($libtest)
  $testInfo.UseShellExecute = $false
  $testInfo.CreateNoWindow = $true
  $testInfo.ArgumentList.Add('--test-threads=1')
  $testInfo.Environment['MOYAI_SANDBOX_ENDPOINT'] = [System.IO.File]::ReadAllText($endpointPath)
  $testProcess = [System.Diagnostics.Process]::Start($testInfo)
  $testProcess.WaitForExit()
  if ($testProcess.ExitCode -ne 0) { throw "libtest failed: exit $($testProcess.ExitCode)" }
} finally {
  [System.IO.File]::WriteAllText((Join-Path $testRoot 'stop'), 'stop', [System.Text.UTF8Encoding]::new($false))
  if (-not $testHost.WaitForExit(30000)) { throw 'exact testhost exit is unconfirmed; preserve the fixture and inspect its owner' }
}
```

endpointはtest子processだけへ渡し、親PowerShellやmachine/user環境へ設定しない。追加のignored gateを動かす場合も、同じ生存testhostと明示した入力を使い、全test子processの終了を確認してから`stop`を書く。プロセス名で一括終了したり、SCMの設定を直接変更したりしない。testhost終了が未確認ならfixtureを保持する。起動中はhelperとruntimeがpinされるため、helper/libtestの再ビルド・置換はtesthostとその子の終了後に行う。

serviceは最後のfamilyとJobの清算後に停止するが、登録と固定helperは残る。別のmoyAIやRunnerが使っているserviceを、試験の終了処理で停止・削除しない。PC共通helperの削除が必要な場合は、すべての利用を正常終了してから、管理者承認を受けた`Setup-Sandbox.ps1 -Uninstall`を明示実行する。testhostやlibtestの子processも固定helperを開いたままにするため、生存中は削除・更新が使用中としてprocess名とPIDを表示して中止する。導入・更新・削除、実callerの拒否、複数familyとRunnerの寿命は、上記の手順記載やビルド成功だけで検証済みとせず、実結果を別に記録する。

## AD domain accountの確認

通常の全体試験に加え、上記testhostが生存している間に次のignored testを、同じendpointを渡したlibtestの子processで実行する。

```text
tool::sandbox_process::windows::brokered::tests::identity::broker_preserves_domain_group_deny_and_standard_child_identity --exact --ignored --nocapture
```

このtestは実際のAD domain userと、そのtokenに有効な同一domainのgroupを要求する。対象groupに対するDENY ACEが制限付きchildにも適用され、control fileへの書き込み、caller User SID、fresh owner、medium integrity、restricted token、privilegeの検査を通ることを確認する。local accountでの実行はAD未確認として失敗させ、skipやPASSに置き換えない。

ADのUPN解決またはKerberos S4Uが失敗した場合は、表示されたWindowsのエラーと、domain controllerへ到達できるかを確認する。名前解決・group membershipの読み取り・ADポリシーによる拒否を、通常tokenでの再実行やアプリの管理者起動で回避しない。ローカルfixtureの分類・payload試験とlocal SAMの実行成功は、実AD/DCでの合格とは分けて記録する。
