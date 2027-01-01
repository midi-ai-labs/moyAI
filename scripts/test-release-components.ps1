param([string]$EvidenceRoot = '')
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-components.ps1')
if (-not $EvidenceRoot) { $EvidenceRoot = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) ('project_sandbox/release-components-' + [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssfff')) }
$packageRoot = Join-Path ([IO.Path]::GetFullPath($EvidenceRoot)) 'package'
$checks = [Collections.Generic.List[string]]::new()
function Fixture([string]$Relative) {
  $path = Join-Path $packageRoot $Relative
  [void](New-Item -ItemType Directory -Force -Path (Split-Path -Parent $path))
  [IO.File]::WriteAllText($path, 'inert package fixture', [Text.UTF8Encoding]::new($false))
  return $path
}
function Check([bool]$Condition, [string]$Message) {
  if (-not $Condition) { throw "FAIL: $Message" }
  $checks.Add("PASS: $Message")
}
$desktop = Get-MoyaiReleaseComponentFile $packageRoot (Fixture 'app/bin/moyai-desktop.exe') $true
Check ($desktop.component -ceq 'Desktop' -and $desktop.path -ceq 'app/bin/moyai-desktop.exe') 'Desktop component retains its runtime layout'
# Exercise the public entry point with the inbox interpreter. An unsupported target
# must reach validation before any build or output changes are attempted.
$shellPath = Join-Path $env:SystemRoot 'System32/WindowsPowerShell/v1.0/powershell.exe'
$packager = Join-Path $PSScriptRoot 'package-release.ps1'
$stderr = Join-Path $EvidenceRoot 'packager-target.stderr.txt'
$probe = Start-Process -FilePath $shellPath -WindowStyle Hidden -PassThru -Wait -RedirectStandardError $stderr -ArgumentList @(
  '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', ('"' + $packager + '"'),
  '-Version', '0.0.0', '-Target', 'unsupported', '-OutputRoot', ('"' + $packageRoot + '"')
)
Check ($probe.ExitCode -ne 0 -and (Select-String -Quiet -LiteralPath $stderr -SimpleMatch 'support only windows-x86_64')) 'Windows PowerShell 5.1 loads the packager and reaches target validation'
$hub = Get-MoyaiReleaseComponentFile $packageRoot (Fixture 'hub/bin/moyai-hub.exe') $true
Check ($hub.component -ceq 'Hub' -and $hub.install_path -ceq 'moyai-hub.exe') 'Hub executable installs beside the standalone launchers'
$hubCleanup = Get-MoyaiReleaseComponentFile $packageRoot (Fixture 'hub/bin/moyai-cleanup-hub.exe') $true
Check ($hubCleanup.component -ceq 'Hub' -and $hubCleanup.install_path -ceq 'moyai-cleanup-hub.exe') 'Hub cleanup stays with the Hub component'
$guide = Get-MoyaiReleaseComponentFile $packageRoot (Fixture 'hub/docs/web-management.md') $true
Check ($guide.install_path -ceq 'docs/web-management.md') 'Hub operational guides remain within the Hub installation'
$script = Get-MoyaiReleaseComponentFile $packageRoot (Fixture 'scripts/component-install.ps1') $true
Check ((@($script.component) -join ',') -ceq 'Desktop,Hub') 'Both components receive the same protected installer implementation'
$scriptOnly = Get-MoyaiReleaseComponentFile $packageRoot (Join-Path $packageRoot 'scripts/component-install.ps1') $false
Check ($scriptOnly.component -ceq 'Desktop') 'Desktop-only package does not claim a Hub installation'
$notice = Get-MoyaiReleaseComponentFile $packageRoot (Fixture 'runtime/visual-cpp-notices/REDIST.txt') $true
Check ((@($notice.component) -join ',') -ceq 'Desktop,Hub') 'Hub-only installation keeps notices for its app-local runtime'
Check ($hub.sha256 -ceq (Get-FileHash -LiteralPath (Join-Path $packageRoot $hub.path) -Algorithm SHA256).Hash.ToLowerInvariant()) 'Installed inventory binds to the source file contents'
$failed = $false
try { Get-MoyaiReleaseComponentFile $packageRoot (Join-Path $packageRoot 'hub/bin/moyai-hub.exe') $false | Out-Null } catch { $failed = $true }
Check $failed 'Desktop-only package rejects accidental Hub payload'
$failed = $false
try { Get-MoyaiReleaseComponentFile $packageRoot (Join-Path $EvidenceRoot 'outside.txt') $true | Out-Null } catch { $failed = $true }
Check $failed 'Component inventory rejects files outside the package boundary'

$commands = @('Setup-Hub.cmd', 'Uninstall-Hub.cmd', 'Start-Hub.cmd', 'Stop-Hub.cmd')
foreach ($name in @($commands) + @('Setup-Hub.ps1')) { [void](Fixture "Hub source/scripts/$name") }
[void](Fixture 'Hub source/docs/index.md')
$sourceScripts = Join-Path $packageRoot 'Hub source/scripts'
$sourceResources = Resolve-MoyaiHubSetupResources $sourceScripts
Check ($sourceResources.command_root -ceq $sourceScripts -and $sourceResources.powershell_path -ceq (Join-Path $sourceScripts 'Setup-Hub.ps1')) 'Existing flat source scripts supply both launchers and PowerShell setup'
$sourceRoot = (Get-Item -LiteralPath (Join-Path $packageRoot 'Hub source/docs')).Parent.FullName
$inferredSource = Resolve-MoyaiHubSetupResources $sourceRoot
Check ($inferredSource.command_root -ceq $sourceScripts -and $inferredSource.powershell_path -ceq $sourceResources.powershell_path) 'The source docs parent resolves its scripts without an explicit override'
foreach ($name in $commands) { [void](Fixture "Formal Hub/$name") }
[void](Fixture 'Formal Hub/scripts/Setup-Hub.ps1')
[void](Fixture 'Formal Hub/docs/index.md')
$formalRoot = Join-Path $packageRoot 'Formal Hub'
$formalResources = Resolve-MoyaiHubSetupResources $formalRoot
Check ($formalResources.command_root -ceq $formalRoot -and $formalResources.powershell_path -ceq (Join-Path $formalRoot 'scripts/Setup-Hub.ps1')) 'A formal standalone package supplies root launchers and nested PowerShell setup'
$inferredFormal = Resolve-MoyaiHubSetupResources (Get-Item -LiteralPath (Join-Path $formalRoot 'docs')).Parent.FullName
Check ($inferredFormal.command_root -ceq $formalResources.command_root -and $inferredFormal.powershell_path -ceq $formalResources.powershell_path) 'The formal docs parent resolves the split standalone layout'
foreach ($relative in @('Incomplete Hub/Setup-Hub.cmd', 'Incomplete Hub/scripts/Setup-Hub.ps1', 'Incomplete Hub/scripts/Start-Hub.cmd')) { [void](Fixture $relative) }
$failed = $false
try { Resolve-MoyaiHubSetupResources (Join-Path $packageRoot 'Incomplete Hub') | Out-Null } catch { $failed = $true }
Check $failed 'Incomplete Hub resources are rejected instead of mixing partial layouts'
foreach ($name in $commands) { [void](Fixture "No PowerShell/$name") }
$failed = $false
try { Resolve-MoyaiHubSetupResources (Join-Path $packageRoot 'No PowerShell') | Out-Null } catch { $failed = $true }
Check $failed 'A Hub package without its PowerShell setup is rejected'

$releaseName = 'moyAI-v3.0.4-windows-x86_64'
$publicPaths = Get-MoyaiReleasePublicPaths $releaseName $true $true
$publicRoot = Join-Path $packageRoot 'public output'
foreach ($relative in @($publicPaths.zip, $publicPaths.zip_sha256_file, $publicPaths.manual_results, $publicPaths.gui_suite)) { [void](Fixture "public output/$relative") }
foreach ($relative in @($publicPaths.directory, $publicPaths.zip, $publicPaths.zip_sha256_file, $publicPaths.manual_results, $publicPaths.gui_suite)) {
  $resolved = [IO.Path]::GetFullPath((Join-Path $publicRoot $relative))
  Check (-not [IO.Path]::IsPathRooted($relative) -and $resolved.StartsWith($publicRoot + [IO.Path]::DirectorySeparatorChar) -and (Test-Path -LiteralPath $resolved)) "Public manifest reference resolves beside the manifest: $relative"
}
Check ((Join-Path (Join-Path $publicRoot $publicPaths.directory) $publicPaths.manual_package_copy) -ceq (Join-Path $publicRoot $publicPaths.manual_results)) 'External and package-relative gate references identify the same copied evidence'
Check ((Join-Path (Join-Path $publicRoot $publicPaths.directory) $publicPaths.gui_suite_package_copy) -ceq (Join-Path $publicRoot $publicPaths.gui_suite)) 'External and package-relative GUI suite references identify the same copied summary'
$publicJson = $publicPaths | ConvertTo-Json
Check (-not $publicJson.Contains($publicRoot) -and -not $publicJson.Contains($env:USERPROFILE)) 'Public path metadata does not contain a local absolute path or user profile'
$diagnosticPaths = Get-MoyaiReleasePublicPaths $releaseName $false
Check ($null -eq $diagnosticPaths.manual_results -and $null -eq $diagnosticPaths.manual_package_copy -and $null -eq $diagnosticPaths.gui_suite -and $null -eq $diagnosticPaths.gui_suite_package_copy) 'A package without attached evidence has null evidence references'
$failed = $false
try { Get-MoyaiReleasePublicPaths '../outside' $true | Out-Null } catch { $failed = $true }
Check $failed 'Public release references reject a name that escapes the output directory'
# Release gate evidence: only generated, passing records of the packaged commit and binary.
$commit = 'a' * 40
function Evidence([string]$Name, $Value) {
  $path = Join-Path $packageRoot "gate/$Name.json"
  [void](New-Item -ItemType Directory -Force -Path (Split-Path -Parent $path))
  [IO.File]::WriteAllText($path, ($Value | ConvertTo-Json -Depth 6), [Text.UTF8Encoding]::new($false))
  return $path
}
function Rejects([scriptblock]$Action) { try { & $Action | Out-Null; return $false } catch { return $true } }
# Child processes may report their own filtered run before the parent total.
$childResult = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 12 filtered out; finished in 0.01s'
$tests = [ordered]@{ git_commit = $commit; source_clean = $true; exit_code = 0; failures = @()
  results = @($childResult, 'test result: ok. 9 passed; 0 failed; 4 ignored; 0 measured; 0 filtered out; finished in 0.05s')
  runner_gate = [ordered]@{ exit_code = 0; executed = 6; failures = @()
    results = @('test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s') } }
$accepted = Read-MoyaiReleaseTestEvidence (Evidence 'tests' $tests) $commit
Check ($accepted.git_commit -ceq $commit -and @($accepted.runner_results).Count -eq 1) 'Passing library and Runner tests of the packaged commit are accepted'
foreach ($case in @(
  @{ name = 'other-commit'; change = { param($v) $v.git_commit = 'b' * 40 } },
  @{ name = 'dirty'; change = { param($v) $v.source_clean = $false } },
  @{ name = 'library-failed'; change = { param($v) $v.exit_code = 101; $v.failures = @('x::y') } },
  @{ name = 'library-filtered'; change = { param($v) $v.results = @($childResult) } },
  @{ name = 'library-empty'; change = { param($v) $v.results = @('test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;') } },
  @{ name = 'runner-filtered'; change = { param($v) $v.runner_gate.results = @($childResult); $v.runner_gate.executed = 1 } },
  @{ name = 'runner-miscount'; change = { param($v) $v.runner_gate.executed = 1 } },
  @{ name = 'no-runner'; change = { param($v) $v.runner_gate = $null } },
  @{ name = 'runner-empty'; change = { param($v) $v.runner_gate.executed = 0 } })) {
  $value = $tests | ConvertTo-Json -Depth 6 | ConvertFrom-Json
  & $case.change $value
  $path = Evidence "tests-$($case.name)" $value
  Check (Rejects { Read-MoyaiReleaseTestEvidence $path $commit }) "Test evidence is rejected: $($case.name)"
}
$sha = 'c' * 64
$listed = & node (Join-Path $PSScriptRoot '../tests/desktop_e2e/run_suite.mjs') --suite release --list
if ($LASTEXITCODE -ne 0) { throw 'Cannot list the current release suite.' }
$ids = @(($listed -join [Environment]::NewLine | ConvertFrom-Json).cases)
$suite = [ordered]@{ suite = 'release'; status = 'pass'; automation = 'pass'; pending_manual_cases = 0
  expected_cases = $ids.Count; executed_cases = $ids.Count; passed_automation_cases = $ids.Count
  cases = @($ids | ForEach-Object { [ordered]@{ scenario = $_; classification = 'pass'; automation = 'pass'; manual = 'not_required'; binary_sha256 = $sha } }) }
$gui = Read-MoyaiReleaseGuiSuite (Evidence 'suite' $suite) $sha
Check ($gui.suite -ceq 'release' -and ($gui.cases -join ',') -ceq ($ids -join ',')) 'The current release suite on the packaged binary is accepted'
foreach ($case in @(
  @{ name = 'other-binary'; change = { param($v) $v.cases[1].binary_sha256 = 'd' * 64 } },
  @{ name = 'review-required'; change = { param($v) $v.status = 'review_required' } },
  @{ name = 'incomplete'; change = { param($v) $v.cases = @($v.cases[0]) } },
  @{ name = 'short-self-consistent'; change = { param($v)
    $v.cases = @($v.cases[0]); $v.expected_cases = 1; $v.executed_cases = 1; $v.passed_automation_cases = 1 } },
  @{ name = 'duplicate'; change = { param($v) $v.cases[1].scenario = $v.cases[0].scenario } },
  @{ name = 'retired'; change = { param($v) $v.cases[0].scenario = 'retired.case' } },
  @{ name = 'case-pending'; change = { param($v) $v.cases[0].manual = 'pending'; $v.cases[0].classification = 'manual_pending' } },
  @{ name = 'wrong-total'; change = { param($v) $v.passed_automation_cases-- } },
  @{ name = 'smoke-suite'; change = { param($v) $v.suite = 'smoke' } },
  @{ name = 'case-failed'; change = { param($v) $v.cases[0].automation = 'fail' } })) {
  $value = $suite | ConvertTo-Json -Depth 6 | ConvertFrom-Json
  & $case.change $value
  $path = Evidence "suite-$($case.name)" $value
  Check (Rejects { Read-MoyaiReleaseGuiSuite $path $sha }) "Release suite summary is rejected: $($case.name)"
}
[IO.File]::WriteAllLines((Join-Path $EvidenceRoot 'results.txt'), $checks, [Text.UTF8Encoding]::new($false))
$checks
