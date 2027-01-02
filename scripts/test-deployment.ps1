param([string]$EvidenceRoot = '')
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'deployment/common.ps1')
. (Join-Path $PSScriptRoot 'release-guides.ps1')
if (-not $EvidenceRoot) { $EvidenceRoot = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) ('project_sandbox/onboarding-deployment-' + [DateTime]::UtcNow.ToString('yyyyMMddTHHmmss')) }
$EvidenceRoot = [IO.Path]::GetFullPath($EvidenceRoot)
New-Item -ItemType Directory -Path $EvidenceRoot -Force | Out-Null
$package = Join-Path $EvidenceRoot 'package'
$destination = Join-Path $EvidenceRoot 'installed'
$shortcutFolder = Join-Path $EvidenceRoot 'isolated Start menu'
New-Item -ItemType Directory -Path (Join-Path $package 'scripts'), (Join-Path $package 'app/bin'), (Join-Path $package 'hub/bin') -Force | Out-Null
foreach ($name in @('common.ps1', 'runtime-access.ps1', 'sandbox-service.ps1', 'Setup-Sandbox.ps1', 'Setup-moyAI.ps1', 'Start-moyAI.ps1', 'distribution-source.ps1', 'component-install.ps1')) { Copy-Item -LiteralPath (Join-Path $PSScriptRoot "deployment/$name") -Destination (Join-Path $package "scripts/$name") }
# Subprocess fixtures never open actual logon/association registry keys, even read-only.
$fixtureCommon = Join-Path $package 'scripts/common.ps1'
[IO.File]::WriteAllText($fixtureCommon, ((Get-Content -LiteralPath $fixtureCommon -Raw -Encoding UTF8) + "`nfunction Open-MoyaiRunKey([bool]`$Writable) { return `$null }`nfunction Open-MoyaiClassesKey([bool]`$Writable) { return `$null }`nfunction Get-MoyaiJoinFileDefaultOverrides { throw 'Fixture attempted to read actual registry defaults.' }`n"), [Text.UTF8Encoding]::new($true))
[IO.File]::AppendAllText($fixtureCommon, ("function Get-MoyaiShortcutFolder { return '" + $shortcutFolder.Replace("'", "''") + "' }`n"), [Text.UTF8Encoding]::new($false))
# The machine installation transaction has its own isolated SCM fixture tests.
[IO.File]::AppendAllText($fixtureCommon, "function Ensure-MoyaiSandboxInstallation([string]`$SourceRoot, `$Manifest, [switch]`$CheckOnly) { }`n", [Text.UTF8Encoding]::new($false))
[IO.File]::AppendAllText($fixtureCommon, "function Assert-MoyaiUserSetup { }`n", [Text.UTF8Encoding]::new($false))
[IO.File]::AppendAllText($fixtureCommon, "function Read-MoyaiInstalledComponent([string]`$Component) { return `$null }`n", [Text.UTF8Encoding]::new($false))
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'deployment/Start-moyAI.cmd') -Destination (Join-Path $package 'Start-moyAI.cmd')
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'deployment/Setup-moyAI.cmd') -Destination (Join-Path $package 'Setup-moyAI.cmd')
Write-MoyaiUtf8 (Join-Path $package 'app/bin/moyai-runner.exe') 'inert deployment fixture; never execute'
Write-MoyaiUtf8 (Join-Path $package 'app/bin/moyai-sandbox.exe') 'inert sandbox deployment fixture; never execute'
Write-MoyaiUtf8 (Join-Path $package 'hub/bin/moyai-hub.exe') 'inert Hub deployment fixture; never execute'
$compileFixture = Join-Path $EvidenceRoot 'compile-fixture.ps1'
Write-MoyaiUtf8 $compileFixture @'
param([string]$Output)
$ErrorActionPreference = 'Stop'
Add-Type -OutputAssembly $Output -OutputType WindowsApplication -TypeDefinition @"
using System;
using System.IO;
using System.Diagnostics;
using System.Threading;
using System.Text;
public static class ActivationFixture {
  private static string Quote(string value) { return "\"" + value.Replace("\\", "\\\\").Replace("\"", "\\\"").Replace("\r", "\\r").Replace("\n", "\\n") + "\""; }
  public static void Main(string[] arguments) {
    if (arguments.Length == 2 && arguments[0] == "--startup-report") {
      Console.SetOut(new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false)) { AutoFlush = true });
      Console.SetError(new StreamWriter(Console.OpenStandardError(), new UTF8Encoding(false)) { AutoFlush = true });
      string folder = AppDomain.CurrentDomain.BaseDirectory;
      string modePath = Path.Combine(folder, "startup-mode.txt");
      string mode = File.Exists(modePath) ? File.ReadAllText(modePath).Trim() : "ready";
      int processId = Process.GetCurrentProcess().Id;
      string logFolder = Path.GetDirectoryName(arguments[1]);
      File.WriteAllLines(Path.Combine(logFolder, "startup-activation.txt"), new string[] { processId.ToString(), Directory.GetCurrentDirectory(), Environment.GetEnvironmentVariable("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER") });
      Console.WriteLine("fixture stdout \u65e5\u672c\u8a9e");
      if (mode == "exit-zero") return;
      if (mode == "exit-seven") { Environment.Exit(7); return; }
      if (mode == "partial") { File.WriteAllText(arguments[1], "{\"schema\":1,"); Thread.Sleep(200); }
      if (mode != "timeout") {
        bool failed = mode == "error" || mode == "live-error";
        string message = failed ? "fixture startup failed\r\n\u539f\u56e0: runtime & path" : "fixture ready";
        string json = "{\"schema\":" + (mode == "bad-schema" ? "2" : "1") + ",\"status\":\"" + (failed ? "error" : "ready") + "\",\"process_id\":" + (mode == "bad-pid" ? processId + 1 : processId) + ",\"exit_code\":" + (failed ? "7" : "0") + ",\"message\":" + Quote(message) + "}";
        if (failed) Console.Error.WriteLine(message);
        File.WriteAllText(arguments[1], json, new UTF8Encoding(false));
        if (failed && mode != "live-error") { Environment.Exit(7); return; }
      }
      string stop = Path.Combine(logFolder, "startup-stop-" + processId + ".txt");
      DateTime deadline = DateTime.UtcNow.AddSeconds(20);
      while (!File.Exists(stop) && DateTime.UtcNow < deadline) Thread.Sleep(20);
      return;
    }
    if (arguments.Length == 1 && arguments[0] == "--worker") {
      File.WriteAllText(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "worker-started.txt"), "started");
      Thread.Sleep(10000);
      File.WriteAllText(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "worker-finished.txt"), "finished");
      return;
    }
    if (arguments.Length == 1 && arguments[0] == "--launch") {
      Process.Start(new ProcessStartInfo(Process.GetCurrentProcess().MainModule.FileName, "--worker") { UseShellExecute = false, CreateNoWindow = true });
      for (int i = 0; i < 100 && !File.Exists(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "worker-started.txt")); i++) Thread.Sleep(50);
      return;
    }
    File.WriteAllLines(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "activation.txt"), arguments);
  }
}
"@
'@
& (Join-Path $env:SystemRoot 'System32/WindowsPowerShell/v1.0/powershell.exe') -NoProfile -ExecutionPolicy Bypass -File $compileFixture -Output (Join-Path $package 'app/bin/moyai-desktop.exe')
if ($LASTEXITCODE -ne 0) { throw 'Failed to build the argument-recording fixture.' }
Copy-Item -LiteralPath (Join-Path $package 'app/bin/moyai-desktop.exe') -Destination (Join-Path $package 'hub/bin/moyai-hub.exe') -Force
Write-MoyaiUtf8 (Join-Path $package 'release.txt') 'first version'
$profile = Join-Path $EvidenceRoot 'saved-profile.txt'
Write-MoyaiUtf8 $profile 'existing credential and history fixture'
$checks = [Collections.Generic.List[string]]::new()
function Assert-That([bool]$Condition, [string]$Message) {
  if (-not $Condition) { throw "FAIL: $Message" }
  $checks.Add("PASS: $Message")
}
function Assert-Fails([scriptblock]$Action, [string]$Message) {
  $failed = $false
  try { & $Action | Out-Null } catch { $failed = $true }
  Assert-That $failed $Message
}
$guideSource = Join-Path $EvidenceRoot 'guide-source'
$hubGuideSource = Join-Path $guideSource 'Hub docs'
New-Item -ItemType Directory -Path (Join-Path $guideSource 'docs/user'), $hubGuideSource -Force | Out-Null
Write-MoyaiUtf8 (Join-Path $guideSource 'docs/user/windows-setup.md') '# Setup
[Prepare](../../../moyAI-Hub/docs/team-preparation.md)
[Firewall](../../../moyAI-Hub/docs/firewall.md)'
Write-MoyaiUtf8 (Join-Path $guideSource 'docs/user/getting-started.md') '# Start
[Prepare](../../../moyAI-Hub/docs/team-preparation.md)
[Security review](../security-review.md)'
Write-MoyaiUtf8 (Join-Path $guideSource 'docs/security-review.md') '# Security review
A review record is not a safety guarantee.'
Write-MoyaiUtf8 (Join-Path $hubGuideSource 'team-preparation.md') '# Team
[Setup](windows-setup.md)
[Firewall](firewall.md)
[Management](web-management.md)
[Update](../../moyAI/docs/user/windows-setup.md#update)'
Write-MoyaiUtf8 (Join-Path $hubGuideSource 'firewall.md') '# Firewall'
Write-MoyaiUtf8 (Join-Path $hubGuideSource 'web-management.md') '# Management
[Preparation](team-preparation.md)
[Implementation](../src/host_process/launch.rs)
[Source directory](../src/web_admin/)
[Tests](../tests/browser/README.md)'
Write-MoyaiUtf8 (Join-Path $hubGuideSource 'windows-setup.md') '# Hub setup
[Preparation](team-preparation.md)
[Desktop update](../../moyAI/docs/user/windows-setup.md#update)
[Implementation](../src/host_process/launch.rs)'
$guideHashes = @(Get-ChildItem -LiteralPath $guideSource -Recurse -File | Get-FileHash | ForEach-Object { $_.Hash })
$hubSourceCommit = '1234567890123456789012345678901234567890'
Copy-MoyaiReleaseGuides $guideSource $package $hubGuideSource $hubSourceCommit $hubSourceCommit
$packagedGuides = @(Get-ChildItem -LiteralPath (Join-Path $package 'docs'), (Join-Path $package 'hub/docs') -Recurse -File -Filter '*.md')
Assert-That ($packagedGuides.Count -eq 7) 'Hub bundle contains Desktop entry and security guides and all four Hub operation guides'
foreach ($guide in $packagedGuides) {
  foreach ($link in [regex]::Matches((Get-Content -LiteralPath $guide.FullName -Raw -Encoding UTF8), '\]\(([^)]+)\)')) {
    $target = $link.Groups[1].Value.Split('#')[0]
    if ($target.StartsWith('https://')) { continue }
    $resolved = [IO.Path]::GetFullPath((Join-Path $guide.DirectoryName $target))
    Assert-That ($resolved.StartsWith($package + [IO.Path]::DirectorySeparatorChar) -and (Test-Path -LiteralPath $resolved -PathType Leaf)) "packaged guide link resolves within the package: $($guide.Name) -> $target"
  }
}
$managementGuide = Get-Content -LiteralPath (Join-Path $package 'hub/docs/web-management.md') -Raw -Encoding UTF8
Assert-That ($managementGuide.Contains("/blob/$hubSourceCommit/src/host_process/launch.rs") -and $managementGuide.Contains("/tree/$hubSourceCommit/src/web_admin/") -and $managementGuide.Contains("/blob/$hubSourceCommit/tests/browser/README.md")) 'Hub implementation references point to the bundled Hub source identity online'
$hubSetupGuide = Get-Content -LiteralPath (Join-Path $package 'hub/docs/windows-setup.md') -Raw -Encoding UTF8
Assert-That ($hubSetupGuide.Contains("/blob/$hubSourceCommit/docs/user/windows-setup.md#update") -and $hubSetupGuide.Contains("/blob/$hubSourceCommit/src/host_process/launch.rs")) 'Hub setup guide receives the same cross-component and source link rewriting'
$hubPreparation = Get-Content -LiteralPath (Join-Path $package 'hub/docs/team-preparation.md') -Raw -Encoding UTF8
$desktopPreparation = Get-Content -LiteralPath (Join-Path $package 'docs/user/windows-setup.md') -Raw -Encoding UTF8
Assert-That ($hubPreparation.Contains("https://github.com/midi-ai-labs/moyAI/blob/$hubSourceCommit/docs/user/windows-setup.md#update") -and $desktopPreparation.Contains("https://github.com/midi-ai-labs/moyAI-Hub/blob/$hubSourceCommit/docs/team-preparation.md")) 'cross-component guide links stay valid after independent machine installation'
$standaloneGuides = Join-Path $EvidenceRoot 'desktop-only-guides'
Copy-MoyaiReleaseGuides $guideSource $standaloneGuides (Join-Path $EvidenceRoot 'no-Hub-checkout') ''
$standaloneSetup = Get-Content -LiteralPath (Join-Path $standaloneGuides 'docs/user/windows-setup.md') -Raw -Encoding UTF8
Assert-That ($standaloneSetup.Contains('](https://github.com/midi-ai-labs/moyAI-Hub)') -and -not $standaloneSetup.Contains('../../../moyAI-Hub/') -and -not (Test-Path -LiteralPath (Join-Path $standaloneGuides 'hub'))) 'Desktop-only packaging needs no Hub checkout and links to the official Hub repository'
Assert-That ((Get-Content -LiteralPath (Join-Path $standaloneGuides 'docs/security-review.md') -Raw -Encoding UTF8) -ceq (Get-Content -LiteralPath (Join-Path $guideSource 'docs/security-review.md') -Raw -Encoding UTF8)) 'Desktop-only packaging retains the security review guide'
Assert-Fails { Copy-MoyaiReleaseGuides $guideSource (Join-Path $EvidenceRoot 'missing-Hub-guides') (Join-Path $EvidenceRoot 'no-Hub-checkout') $hubSourceCommit $hubSourceCommit } 'Hub bundle rejects missing operation guides'
Assert-That (-not (Test-Path -LiteralPath (Join-Path $EvidenceRoot 'missing-Hub-guides'))) 'missing Hub guides fail before any guide output is written'
$missingSetupGuides = Join-Path $EvidenceRoot 'Hub guides without setup'
New-Item -ItemType Directory -Path $missingSetupGuides | Out-Null
foreach ($name in @('team-preparation.md', 'firewall.md', 'web-management.md')) { Copy-Item -LiteralPath (Join-Path $hubGuideSource $name) -Destination (Join-Path $missingSetupGuides $name) }
$missingSetupOutput = Join-Path $EvidenceRoot 'missing-Hub-setup-output'
Assert-Fails { Copy-MoyaiReleaseGuides $guideSource $missingSetupOutput $missingSetupGuides $hubSourceCommit $hubSourceCommit } 'Hub bundle rejects a missing Windows setup guide'
Assert-That (-not (Test-Path -LiteralPath $missingSetupOutput)) 'missing Hub setup guide fails before output is created'
$guideHashesAfter = @(Get-ChildItem -LiteralPath $guideSource -Recurse -File | Get-FileHash | ForEach-Object { $_.Hash })
Assert-That (($guideHashes -join ',') -ceq ($guideHashesAfter -join ',')) 'packaging preserves source guide contents and repository-relative links'
Write-MoyaiUtf8 (Join-Path $package 'README.md') '<source srcset="logo/preview.png"> <img src="logo/preview.png">
[Notes](docs/release/v1.0.md)
[Security review](docs/security-review.md)
[Source](src/)
[Test](tests/manual_ST/README.md)
[Native sandbox](docs/testing-windows-sandbox.md)
[Design](docs/design/multi-device-session.md)'
Write-MoyaiUtf8 (Join-Path $package 'README.en.md') '<img src="logo/preview.png">
[日本語](README.md)
[Notes](docs/release/v1.0.md)
[Source](src/)'
Write-MoyaiUtf8 (Join-Path $package 'README.ja.md') '[日本語README](README.md)'
Write-MoyaiUtf8 (Join-Path $package 'docs/runner-local.md') '[Native sandbox](testing-windows-sandbox.md)'
New-Item -ItemType Directory -Path (Join-Path $package 'app/logo') -Force | Out-Null
Write-MoyaiUtf8 (Join-Path $package 'app/logo/preview.png') 'inert image fixture'
Write-MoyaiUtf8 (Join-Path $package 'RELEASE_NOTES.md') '# Release
[Start](../user/getting-started.md)
[Security review](../security-review.md)'
Write-MoyaiUtf8 (Join-Path $package 'docs/hub-integration.md') '# Hub
[Firewall](../../moyAI-Hub/docs/firewall.md)
[Gateway contract](../../moyAI-Hub/docs/gateway.md)
[Design](design/multi-device-session.md)
[Workspace design](../../docs/design/onboarding.md)
[Prior evidence](../../project_sandbox/prior/RESULTS.md)
[Tracking](../../TODO_RECOMMENDATION.md)'
New-Item -ItemType Directory -Path (Join-Path $package 'docs/release') -Force | Out-Null
$importedEvidence = Join-Path $package 'docs/release/manual-gui-st-results.md'
[IO.File]::WriteAllText($importedEvidence, '# Evidence with original bytes and [source](src/)', [Text.UTF8Encoding]::new($true))
$importedEvidenceHash = (Get-FileHash -LiteralPath $importedEvidence).Hash
Update-MoyaiReleaseGuideLinks $package $hubSourceCommit $hubSourceCommit
Assert-That ((Get-FileHash -LiteralPath $importedEvidence).Hash -ceq $importedEvidenceHash) 'imported acceptance evidence retains its exact original bytes and checksum'
$readme = Get-Content -LiteralPath (Join-Path $package 'README.md') -Raw -Encoding UTF8
$englishReadme = Get-Content -LiteralPath (Join-Path $package 'README.en.md') -Raw -Encoding UTF8
$notes = Get-Content -LiteralPath (Join-Path $package 'RELEASE_NOTES.md') -Raw -Encoding UTF8
$integration = Get-Content -LiteralPath (Join-Path $package 'docs/hub-integration.md') -Raw -Encoding UTF8
$runnerGuide = Get-Content -LiteralPath (Join-Path $package 'docs/runner-local.md') -Raw -Encoding UTF8
Assert-That ($readme.Contains("/blob/$hubSourceCommit/docs/testing-windows-sandbox.md)") -and $runnerGuide.Contains("/blob/$hubSourceCommit/docs/testing-windows-sandbox.md)")) 'native sandbox test instructions link to the packaged Desktop source identity from README and Runner guides'
Assert-That ($readme.Contains('srcset="app/logo/preview.png"') -and $readme.Contains(' src="app/logo/preview.png"') -and $readme.Contains('](RELEASE_NOTES.md)') -and $notes.Contains('](docs/user/getting-started.md)')) 'README images, release-note entry and release-note links follow the package layout'
Assert-That ($englishReadme.Contains('src="app/logo/preview.png"') -and $englishReadme.Contains('](RELEASE_NOTES.md)') -and $englishReadme.Contains("/moyAI/tree/$hubSourceCommit/src/") -and $englishReadme.Contains('](README.md)')) 'English README uses the package image and release-note layout while retaining its Japanese README link'
Assert-That ($readme.Contains('](docs/security-review.md)') -and $notes.Contains('](docs/security-review.md)') -and (Test-Path -LiteralPath (Join-Path $package 'docs/security-review.md') -PathType Leaf)) 'README and release notes link to the bundled security review guide'
Assert-That ($readme.Contains("/moyAI/tree/$hubSourceCommit/src/") -and $readme.Contains("/moyAI/blob/$hubSourceCommit/tests/manual_ST/README.md") -and $integration.Contains("/moyAI/blob/$hubSourceCommit/docs/design/multi-device-session.md")) 'Desktop source, tests and design references use the packaged source commit'
Assert-That ($integration.Contains("/moyAI-Hub/blob/$hubSourceCommit/docs/firewall.md") -and $integration.Contains("/moyAI-Hub/blob/$hubSourceCommit/docs/gateway.md") -and -not $integration.Contains('](../../')) 'cross-component Hub links use the matching source and development-only references do not escape the package'
Write-MoyaiUtf8 (Join-Path $standaloneGuides 'docs/hub-integration.md') '[Gateway](../../moyAI-Hub/docs/gateway.md)'
Update-MoyaiReleaseGuideLinks $standaloneGuides $hubSourceCommit ''
Assert-That ((Get-Content -LiteralPath (Join-Path $standaloneGuides 'docs/hub-integration.md') -Raw -Encoding UTF8).Contains('](https://github.com/midi-ai-labs/moyAI-Hub)')) 'Desktop-only secondary Hub guide links also need no sibling checkout'
function Write-FixtureManifest([string]$Version, [switch]$DesktopOnly) {
  $files = @(Get-ChildItem -LiteralPath $package -Recurse -File | Where-Object { $_.Name -ne 'deployment.json' } | ForEach-Object {
    [ordered]@{path=$_.FullName.Substring($package.Length + 1).Replace('\', '/'); sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()}
  })
  $manifest = [ordered]@{schema=1; product='moyai-windows-user'; target='windows-x86_64'; version=$Version;
    hub=$(if ($DesktopOnly) { $null } else { @{sha256=(Get-FileHash -LiteralPath (Join-Path $package 'hub/bin/moyai-hub.exe') -Algorithm SHA256).Hash.ToLowerInvariant()} });
    runtime=@{webview2='system-installed'; visual_cpp='system-installed'}; files=$files}
  Write-MoyaiUtf8 (Join-Path $package 'deployment.json') ($manifest | ConvertTo-Json -Depth 8)
}
function Invoke-FixtureSetup([string[]]$Extra = @(), [switch]$Shortcuts, [switch]$VerifyStartup, [int]$ExpectedExitCode = 0) {
  [string[]]$shortcutOptions = @()
  if (-not $Shortcuts) { $shortcutOptions = @('-NoShortcuts') }
  if (-not $VerifyStartup) { $shortcutOptions += '-SkipStartupCheck' }
  $outputRoot = Join-Path $EvidenceRoot ('setup-output-' + [Guid]::NewGuid().ToString('N'))
  $arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"' + (Join-Path $package 'scripts/Setup-moyAI.ps1') + '"'), '-InstallRoot', ('"' + $destination + '"')) + $shortcutOptions + $Extra
  # Native pipelines wait for inherited output handles in the live Desktop child.
  # Files and the exact setup parent handle let this test observe Setup returning.
  $setupProcess = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32/WindowsPowerShell/v1.0/powershell.exe') -ArgumentList $arguments -WindowStyle Hidden -RedirectStandardOutput ($outputRoot + '.stdout.txt') -RedirectStandardError ($outputRoot + '.stderr.txt') -PassThru
  try {
    $null = $setupProcess.Handle
    if (-not $setupProcess.WaitForExit(90000)) { throw 'Fixture setup parent did not finish within its deadline.' }
    $setupExitCode = $setupProcess.ExitCode
  } finally { $setupProcess.Dispose() }
  $output = (Get-Content -LiteralPath ($outputRoot + '.stdout.txt') -Raw) + (Get-Content -LiteralPath ($outputRoot + '.stderr.txt') -Raw)
  if ($setupExitCode -ne $ExpectedExitCode) { throw "Unexpected setup exit $setupExitCode (expected $ExpectedExitCode): $output" }
  $script:lastSetupOutput = $output
}
Write-FixtureManifest '1.0-fixture'
[void](Read-MoyaiDeployment $package -VerifyHashes)
Assert-That $true 'valid inventory and hashes accepted'
Assert-Fails { Resolve-MoyaiChild $package '../saved-profile.txt' } 'traversal outside the package rejected'
Assert-Fails { Resolve-MoyaiChild $package 'C:\other\file' } 'absolute inventory paths rejected'
Assert-Fails { Resolve-MoyaiChild $package 'file:stream' } 'alternate data streams rejected'
Assert-Fails { Resolve-MoyaiChild $package './installation.json' } 'aliased reserved paths cannot bypass package validation'
Write-MoyaiUtf8 (Join-Path $package 'release.txt') 'tampered'
Assert-Fails { Read-MoyaiDeployment $package -VerifyHashes } 'tampered file rejected before installation'
Write-MoyaiUtf8 (Join-Path $package 'release.txt') 'first version'
$originalManifest = Get-Content -LiteralPath (Join-Path $package 'deployment.json') -Raw -Encoding UTF8
$duplicate = $originalManifest | ConvertFrom-Json
$duplicate.files += $duplicate.files[0]
Write-MoyaiUtf8 (Join-Path $package 'deployment.json') ($duplicate | ConvertTo-Json -Depth 8)
Assert-Fails { Read-MoyaiDeployment $package -VerifyHashes } 'duplicate normalized paths rejected'
Write-MoyaiUtf8 (Join-Path $package 'deployment.json') $originalManifest
$badRuntime = [pscustomobject]@{runtime=[pscustomobject]@{webview2='bundled-fixed'}}
try { Get-MoyaiWebViewPath $package $badRuntime; throw 'Expected missing runtime failure.' }
catch { Assert-That ($_.Exception.Message.Contains('WebView2') -and $_.Exception.Message.Contains('配布担当') -and $_.Exception.Message.Contains('runtime/webview2/msedgewebview2.exe')) 'missing runtime reports its cause, Japanese next action and exact file in Windows PowerShell 5.1' }
$missingPackage = Join-Path $EvidenceRoot 'missing-package'
New-Item -ItemType Directory -Path $missingPackage | Out-Null
try { Read-MoyaiDeployment $missingPackage; throw 'Expected missing manifest failure.' }
catch { Assert-That ($_.Exception.Message.Contains('展開し直してください') -and $_.Exception.Message.Contains((Join-Path $missingPackage 'deployment.json'))) 'missing package inventory gives Japanese recovery advice and exact location' }
New-Item -ItemType Directory -Path (Join-Path $missingPackage 'scripts') | Out-Null
foreach ($name in @('common.ps1', 'runtime-access.ps1', 'sandbox-service.ps1', 'Start-moyAI.ps1', 'distribution-source.ps1', 'component-install.ps1')) { Copy-Item -LiteralPath (Join-Path $package "scripts/$name") -Destination (Join-Path $missingPackage "scripts/$name") }
# CheckOnly suppresses the native error dialog, but exercises the real error presentation.
$previousErrorPreference = $ErrorActionPreference
try {
  $ErrorActionPreference = 'Continue'
  $startFailure = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $missingPackage 'scripts/Start-moyAI.ps1') -CheckOnly 2>&1 | ForEach-Object { $_.ToString() } | Out-String
  $startFailureCode = $LASTEXITCODE
  $setupFailure = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $package 'scripts/Setup-moyAI.ps1') -InstallRoot $missingPackage -NoShortcuts -CheckOnly 2>&1 | ForEach-Object { $_.ToString() } | Out-String
  $setupFailureCode = $LASTEXITCODE
} finally { $ErrorActionPreference = $previousErrorPreference }
Assert-That ($startFailureCode -eq 1 -and $startFailure.Contains('moyAIを起動できませんでした') -and $startFailure.Contains('展開し直してください') -and $startFailure.Contains($missingPackage)) 'standard Windows PowerShell startup failure retains Japanese cause, next action, package path and failure status'
Assert-That ($setupFailureCode -eq 1 -and $setupFailure.Contains('導入した記録がありません') -and $setupFailure.Contains('配布担当へ確認') -and $setupFailure.Contains($missingPackage)) 'standard Windows PowerShell setup failure identifies an unowned destination and next action in Japanese'
Write-MoyaiUtf8 (Join-Path $EvidenceRoot 'startup-failure.txt') $startFailure
Write-MoyaiUtf8 (Join-Path $EvidenceRoot 'setup-failure.txt') $setupFailure
$processFixtures = @(
  [pscustomobject]@{Id=101; Path=(Join-Path $destination 'app/bin/moyai-desktop.exe')},
  [pscustomobject]@{Id=102; Path=(Join-Path $destination 'app/bin/moyai-runner.exe')},
  [pscustomobject]@{Id=103; Path=(Join-Path $destination 'hub/bin/moyai-hub.exe')},
  [pscustomobject]@{Id=999; Path=($destination + '-other\moyai-desktop.exe')},
  [pscustomobject]@{Id=998; Path=$null}
)
$notice = Get-MoyaiRunningAppNotice $destination $processFixtures
Assert-That ($notice.Contains('moyAIの画面 / PID 101') -and $notice.Contains('仕事の実行機能（Runner） / PID 102') -and $notice.Contains('チーム管理（Hub） / PID 103') -and $notice.Contains($processFixtures[1].Path) -and -not $notice.Contains('999')) 'update notice identifies only this installation, including each role, PID and executable'
Assert-That ($notice.Contains('受付を一時停止') -and $notice.Contains('タスクトレイ') -and $notice.Contains('--stop') -and $notice.Contains('強制停止しません')) 'update notice explains waiting for work and distinct Desktop, Runner and Hub exit steps without stopping processes'
Assert-That ($null -eq (Get-MoyaiRunningAppNotice $destination @($processFixtures[3], $processFixtures[4]))) 'another installation and inaccessible process paths never block this installation'
# Uses this test PC's installed prerequisites; it is not fresh-PC runtime evidence.
Invoke-FixtureSetup @('-CheckOnly')
Assert-That (-not (Test-Path -LiteralPath $destination)) 'check-only does not install or create a profile'
Assert-That ($lastSetupOutput.Contains('確認のみ完了') -and $lastSetupOutput.Contains('まだ導入・起動していません')) 'noninteractive validation reports its limited result in Japanese'
$unicodeName = -join ([char[]]@(0x65e5, 0x672c, 0x8a9e))
$joinFile = Join-Path $EvidenceRoot ('team & ' + $unicodeName + ' $value.moyai-join')
Write-MoyaiUtf8 $joinFile 'public configuration fixture; only its path is forwarded'
$launcher = Join-Path $package 'Start-moyAI.cmd'
& $launcher --join-config $joinFile
Assert-That ($LASTEXITCODE -eq 0) 'portable launcher accepts explicit connection-file activation'
$activation = Join-Path $package 'app/bin/activation.txt'
$deadline = [DateTime]::UtcNow.AddSeconds(5)
while (-not (Test-Path -LiteralPath $activation) -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 50 }
$received = @(Get-Content -LiteralPath $activation -Encoding UTF8)
Assert-That ($received.Count -eq 2 -and $received[0] -eq '--join-config' -and $received[1] -eq $joinFile) 'connection-file path with spaces and ampersand arrives as one argument'
Invoke-FixtureSetup
Assert-That (Test-Path -LiteralPath (Join-Path $destination 'installation.json')) 'first installation writes an installation receipt'
Assert-That ($lastSetupOutput.Contains('導入が完了しました') -and $lastSetupOutput.Contains((Join-Path $destination 'Start-moyAI.cmd')) -and $lastSetupOutput.Contains('チームの仕事をこのPCで実行する') -and $lastSetupOutput.Contains('参加承認や最初の仕事の準備完了とは別')) 'successful setup shows the next launcher, role-based actions and remaining team preparation in Japanese'
Write-MoyaiUtf8 (Join-Path $EvidenceRoot 'setup-success.txt') $lastSetupOutput
Assert-That (-not (Test-Path -LiteralPath (Join-Path $destination 'app/bin/startup-activation.txt'))) 'explicit SkipStartupCheck installs without launching the application'
Assert-That ($lastSetupOutput.Contains('起動確認は省略しました')) 'central deployment explicitly reports that Desktop startup was not verified'
# Real generated child processes exercise startup reports without opening product state.
function Stop-FixtureStartup([string]$Root, $Result) {
  if ($null -eq $Result.process_id) { return }
  $child = Get-Process -Id $Result.process_id -ErrorAction SilentlyContinue
  if ($null -eq $child) { return }
  try {
    Assert-That ($child.Path -ieq (Resolve-MoyaiChild $Root 'app/bin/moyai-desktop.exe')) 'startup fixture cleanup owns the exact launched executable'
    $logRoot = if ($Result.PSObject.Properties.Name -contains 'log_root') { $Result.log_root } else { Split-Path -Parent $Result.startup_report }
    Write-MoyaiUtf8 (Join-Path $logRoot ("startup-stop-$($Result.process_id).txt")) 'stop fixture'
    Assert-That ($child.WaitForExit(5000)) 'startup fixture exits cooperatively after its exact stop marker'
  } finally { $child.Dispose() }
}
$startupRoot = Join-Path $EvidenceRoot 'startup & 日本語'
New-Item -ItemType Directory -Path (Join-Path $startupRoot 'app/bin') -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $package 'app/bin/moyai-desktop.exe') -Destination (Join-Path $startupRoot 'app/bin/moyai-desktop.exe')
$startupManifest = [pscustomobject]@{version='startup-fixture'; runtime=[pscustomobject]@{webview2='system-installed'; visual_cpp='system-installed'}}
$previousStartupWebview = [Environment]::GetEnvironmentVariable('WEBVIEW2_BROWSER_EXECUTABLE_FOLDER', 'Process')
try {
  $env:WEBVIEW2_BROWSER_EXECUTABLE_FOLDER = 'fixture inherited value'
  foreach ($mode in @('ready', 'partial', 'error', 'live-error', 'exit-zero', 'exit-seven', 'bad-pid', 'bad-schema', 'timeout')) {
    Write-MoyaiUtf8 (Join-Path $startupRoot 'app/bin/startup-mode.txt') $mode
    $result = $null
    try {
      $result = Test-MoyaiDesktopStartup $startupRoot $startupManifest -TimeoutMilliseconds $(if ($mode -eq 'timeout') { 250 } else { 5000 })
      $diagnostic = Get-Content -LiteralPath (Join-Path $result.log_root 'diagnostic.json') -Raw -Encoding UTF8 | ConvertFrom-Json
      Assert-That ($diagnostic.windows_build -gt 0 -and $diagnostic.webview2_path -and $diagnostic.webview2_version -and $diagnostic.process_id -eq $result.process_id) "startup $mode records OS build, selected runtime version and exact process"
      Assert-That ($env:WEBVIEW2_BROWSER_EXECUTABLE_FOLDER -ceq 'fixture inherited value') "startup $mode restores the launcher's inherited runtime environment"
      if ($mode -in @('ready', 'partial')) {
        Assert-That ($result.status -ceq 'ready' -and $null -eq $result.exit_code -and $null -ne (Get-Process -Id $result.process_id -ErrorAction SilentlyContinue)) "startup $mode accepts a complete exact-process report while leaving Desktop running"
        $launchContext = @(Get-Content -LiteralPath (Join-Path $result.log_root 'startup-activation.txt') -Encoding UTF8)
        Assert-That ($launchContext[1].TrimEnd('\') -ieq (Join-Path $startupRoot 'app/bin') -and $launchContext[2] -ceq $diagnostic.webview2_path) "startup $mode launches with the normal Desktop directory and selected WebView2"
      } elseif ($mode -eq 'error') {
        Assert-That ($result.status -ceq 'error' -and $diagnostic.reported_exit_code -eq 7 -and ($null -eq $result.exit_code -or $result.exit_code -eq 7) -and $result.message.Contains('原因: runtime & path')) 'startup error preserves the reported failure code and multiline Unicode cause'
        Assert-That ((Get-Content -LiteralPath (Join-Path $result.log_root 'stderr.txt') -Raw -Encoding UTF8).Contains('原因: runtime & path') -and (Test-Path -LiteralPath (Join-Path $result.log_root 'startup-report.json'))) 'startup error saves stderr and the child report as UTF-8 evidence'
      } elseif ($mode -eq 'live-error') {
        Assert-That ($result.status -ceq 'error' -and $null -eq $result.exit_code -and $diagnostic.reported_exit_code -eq 7 -and $result.message.Contains('通知された終了コード: 7') -and $result.message.Contains('稼働中') -and $null -ne (Get-Process -Id $result.process_id -ErrorAction SilentlyContinue)) 'an error report from a live child separates its reported code from the actual exit status and identifies the running process'
      } elseif ($mode -eq 'timeout') {
        Assert-That ($result.status -ceq 'timeout' -and $null -ne (Get-Process -Id $result.process_id -ErrorAction SilentlyContinue) -and $result.message.Contains('強制終了していません')) 'startup timeout is not success and does not stop the exact launched process'
      } else {
        Assert-That ($result.status -ceq 'error') "startup $mode never counts process presence or an unmatched report as successful startup"
        if ($mode -eq 'exit-zero') { Assert-That ($result.exit_code -eq 0) 'zero exit without a ready report remains a startup failure with its actual code' }
        if ($mode -eq 'exit-seven') { Assert-That ($result.exit_code -eq 7) 'early nonzero exit without a ready report retains its actual Windows process exit code' }
      }
    } finally { if ($null -ne $result) { Stop-FixtureStartup $startupRoot $result } }
  }
  $brokenRuntime = [pscustomobject]@{version='missing-runtime-fixture'; runtime=[pscustomobject]@{webview2='bundled-fixed'; visual_cpp='system-installed'}}
  $result = Test-MoyaiDesktopStartup $startupRoot $brokenRuntime
  Assert-That ($result.status -ceq 'error' -and $null -eq $result.process_id -and $result.message.Contains('WebView2') -and (Test-Path -LiteralPath (Join-Path $result.log_root 'diagnostic.json'))) 'runtime recheck failure before process creation still returns the actual cause and saved diagnostic location'
  $missingExecutableRoot = Join-Path $EvidenceRoot 'missing startup executable'
  New-Item -ItemType Directory -Path (Join-Path $missingExecutableRoot 'app/bin') -Force | Out-Null
  $result = Test-MoyaiDesktopStartup $missingExecutableRoot $startupManifest
  Assert-That ($result.status -ceq 'error' -and $null -eq $result.process_id -and $result.message -and (Test-Path -LiteralPath (Join-Path $result.log_root 'diagnostic.json'))) 'process creation failure still returns its full cause and saved diagnostic location'
} finally { [Environment]::SetEnvironmentVariable('WEBVIEW2_BROWSER_EXECUTABLE_FOLDER', $previousStartupWebview, 'Process') }
$mainDestination = $destination
try {
  $destination = Join-Path $EvidenceRoot 'verified install'
  Invoke-FixtureSetup -VerifyStartup
  $verifiedLog = Get-ChildItem -LiteralPath ($destination + '-setup-logs') -Directory | Select-Object -First 1
  $verifiedResult = Get-Content -LiteralPath (Join-Path $verifiedLog.FullName 'diagnostic.json') -Raw -Encoding UTF8 | ConvertFrom-Json
  try {
    Assert-That ($lastSetupOutput.Contains('導入が完了しました') -and $lastSetupOutput.Contains('初期画面の描画完了') -and $verifiedResult.status -ceq 'ready') 'default Setup confirms the real child report before declaring installation complete'
    Assert-That ($null -ne (Get-Process -Id $verifiedResult.process_id -ErrorAction SilentlyContinue)) 'Setup returns while the verified Desktop remains open'
  } finally { Stop-FixtureStartup $destination $verifiedResult }
  Invoke-FixtureSetup -Extra @('-Uninstall')
  Assert-That (Test-Path -LiteralPath (Join-Path $verifiedLog.FullName 'diagnostic.json')) 'uninstall preserves startup diagnostics outside the package inventory'
  Invoke-FixtureSetup
  Assert-That (Test-Path -LiteralPath (Join-Path $destination 'installation.json')) 'retained startup diagnostics do not prevent reinstalling into the same destination after uninstall'
  Write-MoyaiUtf8 (Join-Path $package 'app/bin/startup-mode.txt') 'error'
  Write-FixtureManifest '1.0-fixture'
  $destination = Join-Path $EvidenceRoot 'failed startup install'
  Invoke-FixtureSetup -VerifyStartup -ExpectedExitCode 1
  Assert-That ((Test-Path -LiteralPath (Join-Path $destination 'installation.json')) -and $lastSetupOutput.Contains('配置は完了しましたが、起動確認') -and $lastSetupOutput.Contains('原因: runtime & path') -and $lastSetupOutput.Contains('診断ログ:') -and -not $lastSetupOutput.Contains('導入が完了しました')) 'failed startup returns failure with the full cause and log location while retaining the installed application'
} finally {
  Remove-Item -LiteralPath (Join-Path $package 'app/bin/startup-mode.txt') -ErrorAction SilentlyContinue
  Write-FixtureManifest '1.0-fixture'
  $destination = $mainDestination
}
function New-FakeClassesKey($Store = $null, [string]$Path = '') {
  if ($null -eq $Store) { $Store = @{Nodes=@{''=@{Values=@{}; Kinds=@{}}}; Writes=[Collections.Generic.List[string]]::new(); Deleted=[Collections.Generic.List[string]]::new(); Reads=@{}; RacePath=$null} }
  $key = [pscustomobject]@{Store=$Store; Path=$Path}
  $key | Add-Member ScriptMethod OpenSubKey {
    param($child, $writable)
    $path = if ($this.Path) { $this.Path + '\' + $child } else { $child }
    if (-not $this.Store.Nodes.ContainsKey($path)) { return $null }
    return New-FakeClassesKey $this.Store $path
  }
  $key | Add-Member ScriptMethod CreateSubKey {
    param($child)
    $path = if ($this.Path) { $this.Path + '\' + $child } else { $child }
    $prefix = ''
    foreach ($part in ($path -split '\\')) {
      $prefix = if ($prefix) { $prefix + '\' + $part } else { $part }
      if (-not $this.Store.Nodes.ContainsKey($prefix)) { $this.Store.Nodes[$prefix]=@{Values=@{}; Kinds=@{}} }
    }
    return New-FakeClassesKey $this.Store $path
  }
  $key | Add-Member ScriptMethod GetValueNames { return @($this.Store.Nodes[$this.Path].Values.Keys) }
  $key | Add-Member ScriptMethod GetSubKeyNames {
    $prefix = if ($this.Path) { $this.Path + '\' } else { '' }
    return @($this.Store.Nodes.Keys | Where-Object { $_.StartsWith($prefix, [StringComparison]::Ordinal) -and $_.Length -gt $prefix.Length } | ForEach-Object { $_.Substring($prefix.Length).Split('\')[0] } | Sort-Object -Unique)
  }
  $key | Add-Member ScriptMethod GetValueKind { param($name) return $this.Store.Nodes[$this.Path].Kinds[$name] }
  $key | Add-Member ScriptMethod GetValue {
    param($name, $fallback, $options)
    if (-not $this.Store.Reads.ContainsKey($this.Path)) { $this.Store.Reads[$this.Path]=0 }; $this.Store.Reads[$this.Path]++
    if ($this.Store.RacePath -ceq $this.Path -and $this.Store.Reads[$this.Path] -gt 1) { $this.Store.Nodes[$this.Path].Values[$name]='foreign edit during uninstall' }
    if (-not $this.Store.Nodes[$this.Path].Values.ContainsKey($name)) { return $fallback }
    return $this.Store.Nodes[$this.Path].Values[$name]
  }
  $key | Add-Member ScriptMethod SetValue {
    param($name, $value, $kind)
    $this.Store.Nodes[$this.Path].Values[$name]=$value; $this.Store.Nodes[$this.Path].Kinds[$name]=$kind; $this.Store.Writes.Add($this.Path)
  }
  $key | Add-Member ScriptMethod DeleteValue {
    param($name, $throw)
    $this.Store.Nodes[$this.Path].Values.Remove($name); $this.Store.Nodes[$this.Path].Kinds.Remove($name); $this.Store.Deleted.Add($this.Path)
  }
  $key | Add-Member ScriptMethod Dispose { }
  return $key
}
$classes = New-FakeClassesKey
$receiptPath = Join-Path $destination 'installation.json'
$legacyReceipt = Get-Content -LiteralPath $receiptPath -Raw -Encoding UTF8
[void](Set-MoyaiJoinFileAssociation $destination -RegistryKey $classes -DefaultOverrides @())
$associationReceipt = Get-Content -LiteralPath $receiptPath -Raw -Encoding UTF8 | ConvertFrom-Json
$registration = Get-MoyaiJoinFileRegistration $destination
Assert-That ($classes.Store.Writes.Count -eq 5 -and $associationReceipt.join_file_association.command -ceq $registration.command) 'fresh registration writes the dedicated extension and exact launch ownership into its receipt'
Assert-That (-not $classes.Store.Nodes.ContainsKey('.toml') -and -not $classes.Store.Nodes.ContainsKey('UserChoice')) 'association never creates .toml or protected UserChoice entries'
$commandPath = 'moyAI.JoinConfig\shell\open\command'
$openCommand = (Get-MoyaiAssociationValue $classes $commandPath).value
$fixedPowerShell = Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell/v1.0/powershell.exe'
Assert-That ($openCommand.StartsWith('"' + $fixedPowerShell + '" -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "', [StringComparison]::Ordinal) -and $openCommand.EndsWith('" -JoinConfig "%1"', [StringComparison]::Ordinal)) 'shell open uses fixed Windows PowerShell, the runtime launcher, and a quoted single file argument'
# Exercise the registered command structure with an inert executable, without ShellExecute/registry mutation.
$launchScript = Join-Path $destination 'scripts/Start-moyAI.ps1'
$joinedArguments = '-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "' + $launchScript + '" -JoinConfig "' + $joinFile + '"'
$record = Join-Path $destination 'app/bin/activation.txt'
if (Test-Path -LiteralPath $record) { Remove-Item -LiteralPath $record }
$launched = Start-Process -FilePath $fixedPowerShell -ArgumentList $joinedArguments -WindowStyle Hidden -Wait -PassThru
$deadline = [DateTime]::UtcNow.AddSeconds(5)
while (-not (Test-Path -LiteralPath $record) -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 50 }
$received = @(Get-Content -LiteralPath $record -Encoding UTF8)
Assert-That ($launched.ExitCode -eq 0 -and $received.Count -eq 2 -and $received[0] -ceq '--join-config' -and $received[1] -ceq $joinFile) 'association launch forwarding preserves spaces, Unicode, ampersand and literal dollar characters as one file argument'
Remove-Item -LiteralPath $record
$forwarded=@('--dir',($destination+'\'),'--session','01ARZ3NDEKTSV4RRFFQ69G5FAV')
$encoded=[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -InputObject $forwarded -Compress)))
$launched=Start-Process -FilePath $fixedPowerShell -ArgumentList ('-NoProfile -ExecutionPolicy Bypass -File "'+$launchScript+'" -DesktopArguments '+$encoded+' -WorkingDirectory "'+$destination+'"') -WindowStyle Hidden -PassThru
if(-not $launched.WaitForExit(20000)) { $launched.Kill(); throw 'Fixture Desktop handoff did not finish within its deadline.' }
$deadline=[DateTime]::UtcNow.AddSeconds(5)
while(-not(Test-Path -LiteralPath $record) -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 50 }
$received=@(Get-Content -LiteralPath $record -Encoding UTF8)
Assert-That ($launched.ExitCode -eq 0 -and ($received -join "`n") -ceq ($forwarded -join "`n")) 'Desktop executable handoff preserves structured arguments including a trailing directory separator'
Remove-Item -LiteralPath $record
# The launcher must wait only for --launch, not the long-running Hub child.
$hubBin = Join-Path $destination 'hub/bin'
$hubStart = Start-Process -FilePath $fixedPowerShell -ArgumentList ('-NoProfile -ExecutionPolicy Bypass -File "' + $launchScript + '" -TeamManagement') -WindowStyle Hidden -PassThru
if(-not $hubStart.WaitForExit(20000)) { $hubStart.Kill(); throw 'Fixture Hub launcher did not finish within its deadline.' }
Assert-That ($hubStart.ExitCode -eq 0 -and (Test-Path -LiteralPath (Join-Path $hubBin 'worker-started.txt')) -and -not (Test-Path -LiteralPath (Join-Path $hubBin 'worker-finished.txt'))) 'Hub launcher returns after management opens while its server child continues running'
$deadline = [DateTime]::UtcNow.AddSeconds(15)
while (-not (Test-Path -LiteralPath (Join-Path $hubBin 'worker-finished.txt')) -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 100 }
Assert-That (Test-Path -LiteralPath (Join-Path $hubBin 'worker-finished.txt')) 'finite Hub child fixture exits without stopping unrelated processes'
Remove-Item -LiteralPath (Join-Path $hubBin 'worker-started.txt'),(Join-Path $hubBin 'worker-finished.txt')
Write-MoyaiUtf8 (Join-Path $destination 'user-added.txt') 'preserve this extra file'
Write-MoyaiUtf8 (Join-Path $package 'release.txt') 'second version'
Write-FixtureManifest '2.0-fixture'
Invoke-FixtureSetup
Assert-That ((Get-Content -LiteralPath (Join-Path $destination 'release.txt') -Raw) -eq 'second version') 'update replaces the application at the same path'
$previous = @(Get-ChildItem -LiteralPath $EvidenceRoot -Directory -Filter 'moyAI.previous-*')
Assert-That ($previous.Count -eq 1 -and (Get-Content -LiteralPath (Join-Path $previous[0].FullName 'user-added.txt') -Raw) -eq 'preserve this extra file') 'update retains previous and unlisted files'
$installedManifest = Read-MoyaiDeployment $destination -VerifyHashes
$receipt = Get-Content -LiteralPath (Join-Path $destination 'installation.json') -Raw -Encoding UTF8 | ConvertFrom-Json
Assert-That ($receipt.join_file_association.command -ceq $registration.command) 'update retains association ownership while replacing the receipt version'
$writesBefore = $classes.Store.Writes.Count
[void](Set-MoyaiJoinFileAssociation $destination -RegistryKey $classes -DefaultOverrides @())
Assert-That ($classes.Store.Writes.Count -eq $writesBefore + 5) 'an owned unchanged association can be maintained during update'
$savedReceipt = Get-Content -LiteralPath $receiptPath -Raw -Encoding UTF8
foreach ($conflict in @('extension', 'command', 'non-string', 'user-choice', 'machine-default', 'unowned-progid')) {
  $foreign = New-FakeClassesKey
  $defaults = @()
  Write-MoyaiUtf8 $receiptPath $savedReceipt
  switch ($conflict) {
    'extension' { $target=$foreign.CreateSubKey('.moyai-join'); $target.SetValue('', 'Other.Application', [Microsoft.Win32.RegistryValueKind]::String) }
    'command' { $target=$foreign.CreateSubKey($commandPath); $target.SetValue('', '"C:\Other\start.exe" "%1"', [Microsoft.Win32.RegistryValueKind]::String) }
    'non-string' { $target=$foreign.CreateSubKey('.moyai-join'); $target.SetValue('', $registration.prog_id, [Microsoft.Win32.RegistryValueKind]::ExpandString) }
    'user-choice' { $defaults=@('Other.ChosenApplication') }
    'machine-default' { $defaults=@('Other.MachineApplication') }
    'unowned-progid' { $target=$foreign.CreateSubKey('moyAI.JoinConfig'); $target.SetValue('foreign-metadata', 'retained', [Microsoft.Win32.RegistryValueKind]::String); $old=$savedReceipt | ConvertFrom-Json; $old.PSObject.Properties.Remove('join_file_association'); Write-MoyaiUtf8 $receiptPath ($old | ConvertTo-Json -Depth 8) }
  }
  $before = $foreign.Store.Writes.Count
  $status = Set-MoyaiJoinFileAssociation $destination -RegistryKey $foreign -DefaultOverrides $defaults
  Assert-That ($status.StartsWith('接続ファイルを開くアプリは既存の設定を保持しました。') -and $foreign.Store.Writes.Count -eq $before) "association preserves $conflict without writing any registry value"
}
Write-MoyaiUtf8 $receiptPath $savedReceipt
$preview = @(Remove-MoyaiJoinFileAssociation $destination $receipt $installedManifest -Preview -RegistryKey $classes)
Assert-That ($preview.Count -eq 5 -and $classes.Store.Deleted.Count -eq 0) 'association uninstall preview selects exact owned values without removing them'
$otherReceipt = $savedReceipt | ConvertFrom-Json; $otherReceipt.install_root = Join-Path $EvidenceRoot 'another-installation'
Assert-Fails { Remove-MoyaiJoinFileAssociation $destination $otherReceipt $installedManifest -RegistryKey $classes } 'association uninstall rejects another installation receipt'
$target = $classes.OpenSubKey($commandPath, $true)
$target.SetValue('', $registration.command + ' -CustomArgument', [Microsoft.Win32.RegistryValueKind]::String)
Assert-That (@(Remove-MoyaiJoinFileAssociation $destination $receipt $installedManifest -RegistryKey $classes).Count -eq 0 -and $classes.Store.Deleted.Count -eq 0) 'a changed open command preserves the whole association on uninstall'
$target.SetValue('', $registration.command, [Microsoft.Win32.RegistryValueKind]::String)
$target = $classes.OpenSubKey('moyAI.JoinConfig\DefaultIcon', $true); $target.SetValue('', 'foreign icon', [Microsoft.Win32.RegistryValueKind]::String)
$target = $classes.OpenSubKey('moyAI.JoinConfig', $true); $target.SetValue('foreign-note', 'keep this', [Microsoft.Win32.RegistryValueKind]::String)
[void](Remove-MoyaiJoinFileAssociation $destination $receipt $installedManifest -RegistryKey $classes)
Assert-That ($classes.Store.Deleted.Count -eq 4 -and (Get-MoyaiAssociationValue $classes 'moyAI.JoinConfig\DefaultIcon').value -ceq 'foreign icon' -and $classes.Store.Nodes['moyAI.JoinConfig'].Values['foreign-note'] -ceq 'keep this') 'uninstall preserves changed values and foreign named values while removing only exact owned defaults'
$race = New-FakeClassesKey
[void](Set-MoyaiJoinFileAssociation $destination -RegistryKey $race -DefaultOverrides @())
$race.Store.Reads.Clear(); $race.Store.RacePath='.moyai-join'
Assert-Fails { Remove-MoyaiJoinFileAssociation $destination $receipt $installedManifest -RegistryKey $race } 'association value is re-read immediately before deletion'
Assert-That ($race.Store.Deleted.Count -eq 0) 'a concurrent association change is never deleted'
$legacy = $savedReceipt | ConvertFrom-Json; $legacy.PSObject.Properties.Remove('join_file_association')
Assert-That (@(Remove-MoyaiJoinFileAssociation $destination $legacy $installedManifest -RegistryKey $race).Count -eq 0) 'legacy receipts do not claim any existing file association'
$clean = New-FakeClassesKey
[void](Set-MoyaiJoinFileAssociation $destination -RegistryKey $clean -DefaultOverrides @())
[void](Remove-MoyaiJoinFileAssociation $destination $receipt $installedManifest -RegistryKey $clean)
Write-MoyaiUtf8 $receiptPath ($legacy | ConvertTo-Json -Depth 8)
$status = Set-MoyaiJoinFileAssociation $destination -RegistryKey $clean -DefaultOverrides @()
Assert-That ($status.StartsWith('接続ファイル（.moyai-join）') -and (Get-MoyaiAssociationValue $clean $commandPath).value -ceq $registration.command) 'reinstallation reuses only the empty known hierarchy left by a complete uninstall'
$launcherBytes = [IO.File]::ReadAllBytes($launchScript)
$launcherContent = Get-Content -LiteralPath $launchScript -Raw -Encoding UTF8
Write-MoyaiUtf8 $launchScript ($launcherContent + "`n# user-modified launcher`n")
Assert-That (@(Remove-MoyaiJoinFileAssociation $destination $receipt $installedManifest -RegistryKey $clean).Count -eq 0) 'association to a user-modified launcher is retained with that launcher'
[IO.File]::WriteAllBytes($launchScript, $launcherBytes)
$runnerCommand = '"' + (Resolve-MoyaiChild $destination 'app/bin/moyai-runner.exe') + '" serve --background'
$hubPrefix = '"' + (Resolve-MoyaiChild $destination 'hub/bin/moyai-hub.exe') + '" --launch --no-browser --data-dir '
$registrations = @(
  [pscustomobject]@{name='moyAI Runner'; kind='String'; command=$runnerCommand},
  [pscustomobject]@{name='moyAI Hub d080a372cf777bc3'; kind='String'; command=$hubPrefix + '"\\?\C:\Hub Data"'},
  [pscustomobject]@{name='moyAI Hub 0cbb629de32bb86b'; kind='String'; command=$hubPrefix + '"C:\Other Profile"'},
  [pscustomobject]@{name='moyAI Hub 1234567890abcdef'; kind='String'; command=$hubPrefix + '"C:\日本語 İ Σ profile"'}
)
Assert-That (@(Get-MoyaiAutostartCandidates $destination $receipt $installedManifest $registrations).Count -eq 4) 'exact Runner and all Hub profiles, including Unicode, on the installed exe are selected without owning profile identity'
foreach ($invalid in @(
  [pscustomobject]@{name='moyAI Runner'; kind='String'; command='"C:\Other\moyai-runner.exe" serve --background'},
  [pscustomobject]@{name='moyAI Runner'; kind='ExpandString'; command=$runnerCommand},
  [pscustomobject]@{name='moyAI Runner'; kind='String'; command=$runnerCommand + ' --custom'},
  [pscustomobject]@{name='moyAI Hub d080a372cf777bc3'; kind='String'; command='"C:\Other\moyai-hub.exe" --launch --no-browser --data-dir "C:\Hub Data"'},
  [pscustomobject]@{name='Other Hub 0000000000000000'; kind='String'; command=$hubPrefix + '"C:\Hub Data"'},
  [pscustomobject]@{name='moyAI Hub d080a372cf777bc3'; kind='String'; command=$hubPrefix + '"C:\Hub Data" --extra'}
)) { Assert-That (@(Get-MoyaiAutostartCandidates $destination $receipt $installedManifest @($invalid)).Count -eq 0) 'foreign, custom, unknown-namespace or non-string startup registration retained' }
$wrongReceipt = [pscustomobject]@{product=$receipt.product; version=$receipt.version; install_root=(Join-Path $EvidenceRoot 'other')}
Assert-Fails { Get-MoyaiAutostartCandidates $destination $wrongReceipt $installedManifest $registrations } 'autostart cleanup rejects another installation receipt'
function New-FakeRunKey([switch]$ChangeOnReread,[string]$RestoreRootOnReread='') {
  $values = @{ unrelated='unrelated command' }; foreach ($row in $registrations) { $values[$row.name]=$row.command }
  $key = [pscustomobject]@{Values=$values; Reads=@{}; Deleted=[Collections.Generic.List[string]]::new(); Change=[bool]$ChangeOnReread; RestoreRoot=$RestoreRootOnReread}
  $key | Add-Member ScriptMethod GetValueNames { return @($this.Values.Keys) }
  $key | Add-Member ScriptMethod GetValueKind { param($name) return [Microsoft.Win32.RegistryValueKind]::String }
  $key | Add-Member ScriptMethod GetValue {
    param($name, $fallback, $options)
    if (-not $this.Reads.ContainsKey($name)) { $this.Reads[$name]=0 }; $this.Reads[$name]++
    if ($this.RestoreRoot -and $this.Reads[$name] -gt 1) { [void][IO.Directory]::CreateDirectory($this.RestoreRoot) }
    if ($this.Change -and $this.Reads[$name] -gt 1) { return 'changed after preview' }
    return $this.Values[$name]
  }
  $key | Add-Member ScriptMethod DeleteValue { param($name, $throw) $this.Deleted.Add($name); $this.Values.Remove($name) }
  return $key
}
$fake = New-FakeRunKey
Assert-That (@(Remove-MoyaiAutostart $destination $receipt $installedManifest -Preview -RegistryKey $fake).Count -eq 4 -and $fake.Deleted.Count -eq 0) 'uninstall preview leaves fake startup registrations untouched'
& {
  $missingRoot=Join-Path $EvidenceRoot 'removed-fixed-desktop'
  function Get-MoyaiComponentLocation([string]$Name) { [pscustomobject]@{root=$missingRoot} }
  $runKey=New-FakeRunKey
  $runKey.Values['moyAI Runner']='"'+(Join-Path $missingRoot 'app\bin\moyai-runner.exe')+'" serve --background'
  [void](Remove-MoyaiAutostart $missingRoot $null $null -RemovedFixedDesktop -RegistryKey $runKey)
  Assert-That ($runKey.Deleted.Count -eq 1 -and $runKey.Deleted[0] -ceq 'moyAI Runner') 'retry after payload removal clears only the exact fixed Runner entry'
  $runKey.Values['moyAI Runner']='"C:\Other\moyai-runner.exe" serve --background'
  [void](Remove-MoyaiAutostart $missingRoot $null $null -RemovedFixedDesktop -RegistryKey $runKey)
  Assert-That ($runKey.Deleted.Count -eq 1) 'a foreign Runner entry survives the retry'
  $associationKey=New-FakeClassesKey
  foreach($entry in @(Get-MoyaiAssociationValues $missingRoot)) { $key=$associationKey.CreateSubKey($entry.path); $key.SetValue('', $entry.value, [Microsoft.Win32.RegistryValueKind]::String) }
  $removed=@(Remove-MoyaiJoinFileAssociation $missingRoot $null $null -RemovedFixedDesktop -RegistryKey $associationKey)
  Assert-That ($removed.Count -eq 5) 'retry after payload removal clears the exact file association with its command last'
  Assert-Fails { Remove-MoyaiAutostart $destination $null $null -RemovedFixedDesktop -RegistryKey $runKey } 'fixed retry rejects another installation'
  $associationKey=New-FakeClassesKey
  foreach($entry in @(Get-MoyaiAssociationValues $missingRoot)) { $key=$associationKey.CreateSubKey($entry.path); $key.SetValue('', $entry.value, [Microsoft.Win32.RegistryValueKind]::String) }
  $associationKey.Store.RacePath=(Get-MoyaiJoinFileRegistration $missingRoot).prog_id+'\shell\open\command'
  Assert-Fails { Remove-MoyaiJoinFileAssociation $missingRoot $null $null -RemovedFixedDesktop -RegistryKey $associationKey } 'retry detects a replacement handler before removing its associated values'
  Assert-That ($associationKey.Store.Deleted.Count -eq 0) 'a replacement handler keeps every associated value during retry'
  $racedRunKey=New-FakeRunKey -RestoreRootOnReread $missingRoot
  $racedRunKey.Values['moyAI Runner']='"'+(Join-Path $missingRoot 'app\bin\moyai-runner.exe')+'" serve --background'
  Assert-Fails { Remove-MoyaiAutostart $missingRoot $null $null -RemovedFixedDesktop -RegistryKey $racedRunKey } 'a concurrent reinstall stops removal of its exact Runner registration'
  Assert-That ($racedRunKey.Deleted.Count -eq 0) 'the concurrently reinstalled Runner retains its startup entry'
  Assert-Fails { Remove-MoyaiJoinFileAssociation $missingRoot $null $null -RemovedFixedDesktop -RegistryKey $associationKey } 'a reappearing Desktop directory stops registration cleanup'
}
$fake = New-FakeRunKey
[void](Remove-MoyaiAutostart $destination $receipt $installedManifest -RegistryKey $fake)
Assert-That ($fake.Deleted.Count -eq 4 -and $fake.Values.Count -eq 1 -and $fake.Values.ContainsKey('unrelated')) 'uninstall removes only exact owned values from an isolated fake Run key'
$fake = New-FakeRunKey -ChangeOnReread
Assert-Fails { Remove-MoyaiAutostart $destination $receipt $installedManifest -RegistryKey $fake } 'changed startup command is rejected immediately before deletion'
Assert-That ($fake.Deleted.Count -eq 0) 'changed registration is never deleted'
$hubExe = Resolve-MoyaiChild $destination 'hub/bin/moyai-hub.exe'
Write-MoyaiUtf8 $hubExe 'user replacement Hub'
Assert-That (@(Get-MoyaiAutostartCandidates $destination $receipt $installedManifest $registrations).Count -eq 1) 'startup for a user-modified Hub binary is retained with that binary'
Write-MoyaiUtf8 $hubExe 'inert Hub deployment fixture; never execute'
Write-MoyaiUtf8 (Join-Path $destination 'release.txt') 'user modified'
Remove-Item -LiteralPath (Join-Path $destination 'app/bin/moyai-runner.exe')
Invoke-FixtureSetup @('-Uninstall')
Assert-That ((Get-Content -LiteralPath (Join-Path $destination 'release.txt') -Raw) -eq 'user modified') 'uninstall retains files modified after installation'
Assert-That (-not (Test-Path -LiteralPath (Join-Path $destination 'app/bin/moyai-desktop.exe'))) 'uninstall removes only unchanged application payload'
Assert-That (-not (Test-Path -LiteralPath (Join-Path $destination 'installation.json'))) 'uninstall resumes when a previous attempt already removed a file'
Assert-That ((Get-Content -LiteralPath $profile -Raw) -eq 'existing credential and history fixture') 'install, update, and uninstall retain data outside the installation'
# Actual WScript shortcuts and setup/uninstall paths stay inside the isolated Start-menu fixture.
$hubInstallation = Join-Path $EvidenceRoot 'Hub installation'
$desktopInstallation = Join-Path $EvidenceRoot 'Desktop installation'
$destination = $hubInstallation
Write-FixtureManifest '3.0-fixture'
Invoke-FixtureSetup -Shortcuts
$mainLink = Join-Path $shortcutFolder 'moyAI.lnk'
$teamLink = Join-Path $shortcutFolder 'moyAI Team Management.lnk'
$shell = New-Object -ComObject WScript.Shell
$teamBytes = [IO.File]::ReadAllBytes($teamLink)
$destination = $desktopInstallation
Write-FixtureManifest '3.0-desktop-fixture' -DesktopOnly
Invoke-FixtureSetup -Shortcuts
Assert-That (($shell.CreateShortcut($mainLink).WorkingDirectory -ieq $desktopInstallation) -and [Convert]::ToBase64String([IO.File]::ReadAllBytes($teamLink)) -ceq [Convert]::ToBase64String($teamBytes)) 'Desktop-only installation preserves the other installation Team Management shortcut'
$destination = $hubInstallation
Invoke-FixtureSetup -Extra @('-Uninstall', '-CheckOnly') -Shortcuts
Assert-That ((Test-Path -LiteralPath $mainLink) -and (Test-Path -LiteralPath $teamLink) -and $lastSetupOutput.Contains($teamLink) -and -not $lastSetupOutput.Contains($mainLink)) 'uninstall preview selects only shortcuts pointing at the selected installation and deletes none'
Invoke-FixtureSetup -Extra @('-Uninstall') -Shortcuts
Assert-That ((Test-Path -LiteralPath $mainLink) -and -not (Test-Path -LiteralPath $teamLink) -and $shell.CreateShortcut($mainLink).WorkingDirectory -ieq $desktopInstallation) 'uninstall removes its own Team Management shortcut and preserves another installation main shortcut'
Assert-That (-not (Test-Path -LiteralPath $hubInstallation)) 'an unmodified installation is removed completely'
Invoke-FixtureSetup -Extra @('-Uninstall') -Shortcuts
Assert-That ($lastSetupOutput.Contains('既に削除済み') -and $lastSetupOutput.Contains($hubInstallation) -and (Test-Path -LiteralPath $mainLink) -and -not (Test-Path -LiteralPath $hubInstallation)) 'repeated uninstall of an absent installation succeeds, names the folder and changes nothing'
$editedLink = $shell.CreateShortcut($mainLink)
$editedLink.Arguments += ' -CustomArgument'
$editedLink.Save()
$editedBytes = [IO.File]::ReadAllBytes($mainLink)
$destination = $desktopInstallation
Invoke-FixtureSetup -Extra @('-Uninstall') -Shortcuts
Assert-That ((Test-Path -LiteralPath $mainLink) -and [Convert]::ToBase64String([IO.File]::ReadAllBytes($mainLink)) -ceq [Convert]::ToBase64String($editedBytes)) 'uninstall preserves a user-modified shortcut to the same installation'
$editedLink = $shell.CreateShortcut($mainLink)
$editedLink.Arguments = (Get-MoyaiShortcutRegistration $desktopInstallation 'moyAI').Arguments
$editedLink.Save()
[void](Remove-MoyaiShortcuts $desktopInstallation $shortcutFolder)
Assert-That (-not (Test-Path -LiteralPath $mainLink)) 'exact owned main shortcut can be removed after an interrupted payload uninstall'
# Exercise the actual cmd pause and exit status with an inert script, never an installer.
$wrapperRoot = Join-Path $EvidenceRoot 'interactive wrapper'
New-Item -ItemType Directory -Path (Join-Path $wrapperRoot 'scripts') | Out-Null
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'deployment/Setup-moyAI.cmd') -Destination (Join-Path $wrapperRoot 'Setup-moyAI.cmd')
Write-MoyaiUtf8 (Join-Path $wrapperRoot 'scripts/Setup-moyAI.ps1') @'
param([int]$FixtureExitCode)
[IO.File]::WriteAllText((Join-Path (Split-Path -Parent $PSScriptRoot) 'returned.txt'), [string]$FixtureExitCode)
Write-Output "fixture setup returned $FixtureExitCode"
exit $FixtureExitCode
'@
foreach ($expectedExit in @(0, 7)) {
  $returned = Join-Path $wrapperRoot 'returned.txt'
  if (Test-Path -LiteralPath $returned) { Remove-Item -LiteralPath $returned }
  $startInfo = [Diagnostics.ProcessStartInfo]::new()
  $startInfo.FileName = $env:ComSpec
  $startInfo.Arguments = '/d /c ""' + (Join-Path $wrapperRoot 'Setup-moyAI.cmd') + '" -FixtureExitCode ' + $expectedExit + '"'
  $startInfo.UseShellExecute = $false; $startInfo.CreateNoWindow = $true
  $startInfo.RedirectStandardInput = $true; $startInfo.RedirectStandardOutput = $true; $startInfo.RedirectStandardError = $true
  $wrapperProcess = [Diagnostics.Process]::Start($startInfo)
  $stdout = $wrapperProcess.StandardOutput.ReadToEndAsync(); $stderr = $wrapperProcess.StandardError.ReadToEndAsync()
  try {
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    while (-not (Test-Path -LiteralPath $returned) -and -not $wrapperProcess.HasExited -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 50 }
    Assert-That ((Test-Path -LiteralPath $returned) -and -not $wrapperProcess.WaitForExit(300)) "interactive wrapper keeps result visible until input after exit $expectedExit"
    $wrapperProcess.StandardInput.WriteLine(' '); $wrapperProcess.StandardInput.Close()
    Assert-That ($wrapperProcess.WaitForExit(5000) -and $wrapperProcess.ExitCode -eq $expectedExit) "interactive wrapper preserves exit $expectedExit after pause"
    Write-MoyaiUtf8 (Join-Path $EvidenceRoot "wrapper-$expectedExit.txt") ($stdout.Result + $stderr.Result)
  } finally {
    if (-not $wrapperProcess.HasExited) { $wrapperProcess.Kill(); [void]$wrapperProcess.WaitForExit(5000) }
    $wrapperProcess.Dispose()
  }
}
Write-MoyaiUtf8 (Join-Path $EvidenceRoot 'RESULTS.md') ("# Deployment focused tests`n`n" + ($checks -join "`n") + "`n`nOnly generated activation/startup-report fixtures and an inert cmd wrapper were launched; no product executable was launched. Startup fixtures covered ready, partial JSON, error, zero exit without a report, wrong PID/schema and timeout, including actual Setup success/failure and retained diagnostics. Autostart and dedicated connection-file association tests used isolated fake registry owners; subprocess packages override registry openers and never open the real user's Run, Classes, or UserChoice keys. Setup created and removed actual WScript shortcuts only in an isolated fixture folder. Existing system runtimes were used for prerequisite checking. Fresh-PC, bundled-runtime execution, Explorer/ShellExecute association resolution, and Start-menu GUI launch remain separate validation.`n")
$checks | Write-Output
Write-Output "evidence=$EvidenceRoot"
