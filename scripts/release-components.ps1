function Resolve-MoyaiHubSetupResources([string]$InputRoot) {
  $root = [IO.Path]::GetFullPath($InputRoot)
  $scripts = Join-Path $root 'scripts'
  # Source scripts are flat; a standalone package keeps only its PS files in scripts/.
  $layouts = @(
    @{ command_root = $root; powershell_path = (Join-Path $root 'Setup-Hub.ps1') },
    @{ command_root = $root; powershell_path = (Join-Path $scripts 'Setup-Hub.ps1') },
    @{ command_root = $scripts; powershell_path = (Join-Path $scripts 'Setup-Hub.ps1') }
  )
  foreach ($layout in $layouts) {
    $missing = @(@('Setup-Hub.cmd', 'Uninstall-Hub.cmd', 'Start-Hub.cmd', 'Stop-Hub.cmd') | Where-Object {
      -not (Test-Path -LiteralPath (Join-Path $layout.command_root $_) -PathType Leaf)
    })
    if (-not $missing.Count -and (Test-Path -LiteralPath $layout.powershell_path -PathType Leaf)) { return [pscustomobject]$layout }
  }
  throw "Hub setup resources are incomplete: $root. Supply -HubSetupScriptsPath with the matching source scripts folder or extracted standalone package root."
}

function Get-MoyaiReleasePublicPaths([string]$ReleaseName, [bool]$IncludeManualResults, [bool]$IncludeGuiSuite = $false) {
  if ([string]::IsNullOrWhiteSpace($ReleaseName) -or $ReleaseName -in @('.', '..') -or $ReleaseName.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0) { throw 'Release name must be a single valid filename.' }
  $manualCopy = if ($IncludeManualResults) { 'docs/release/manual-gui-st-results.md' } else { $null }
  $guiCopy = if ($IncludeGuiSuite) { 'docs/release/gui-release-suite.json' } else { $null }
  [pscustomobject]@{
    directory = $ReleaseName
    zip = "$ReleaseName.zip"
    zip_sha256_file = "$ReleaseName.zip.sha256"
    manual_results = if ($IncludeManualResults) { "$ReleaseName/$manualCopy" } else { $null }
    manual_package_copy = $manualCopy
    gui_suite = if ($IncludeGuiSuite) { "$ReleaseName/$guiCopy" } else { $null }
    gui_suite_package_copy = $guiCopy
  }
}

# A test can launch its own filtered child. Only the parent's final libtest
# result describes the suite. The normal library run may have ignored tests.
function Get-MoyaiFullSuitePassed($Results) {
  $last = @($Results)[-1]
  if ($last -cmatch '^test result: ok\. ([1-9][0-9]*) passed; 0 failed; [0-9]+ ignored; 0 measured; 0 filtered out;') {
    return [int]$Matches[1]
  }
  return 0
}

# summary.json of scripts\test-with-installed-sandbox.ps1 -RunnerGate. A release accepts
# only passing library and Runner tests from a clean worktree at the packaged commit.
function Read-MoyaiReleaseTestEvidence([string]$Path, [string]$Commit) {
  $resolved = (Resolve-Path -LiteralPath $Path).Path
  $evidence = Get-Content -Raw -Encoding UTF8 -LiteralPath $resolved | ConvertFrom-Json
  if ($evidence.git_commit -cne $Commit -or $evidence.source_clean -ne $true) {
    throw "Test evidence must come from a clean worktree at commit ${Commit}: $resolved (commit $($evidence.git_commit), clean $($evidence.source_clean))"
  }
  if ($evidence.exit_code -ne 0 -or @($evidence.failures).Count -ne 0 -or (Get-MoyaiFullSuitePassed $evidence.results) -lt 1) {
    throw "The release requires a complete passing library test run without filters: $resolved"
  }
  $runner = $evidence.runner_gate
  if ($null -eq $runner -or $runner.exit_code -ne 0 -or $runner.executed -lt 1 -or @($runner.failures).Count -ne 0 -or
      $runner.executed -ne (Get-MoyaiFullSuitePassed $runner.results)) {
    throw "The release requires all Runner tests. Run scripts\test-with-installed-sandbox.ps1 with -RunnerGate: $resolved"
  }
  [pscustomobject]@{
    git_commit = $evidence.git_commit
    sha256 = (Get-FileHash -LiteralPath $resolved -Algorithm SHA256).Hash.ToLowerInvariant()
    results = @($evidence.results)
    runner_results = @($evidence.runner_gate.results)
  }
}

# public-summary.json of the release GUI suite. Every case must pass on the Desktop
# binary the package ships.
function Read-MoyaiReleaseGuiSuite([string]$SummaryPath, [string]$BinarySha256) {
  if (-not (Test-Path -LiteralPath $SummaryPath -PathType Leaf)) { throw "The release GUI suite wrote no summary: $SummaryPath" }
  $summary = Get-Content -Raw -Encoding UTF8 -LiteralPath $SummaryPath | ConvertFrom-Json
  $cases = @($summary.cases)
  # Compare with the same plan the GUI runner executes, independent of the
  # totals in this report. A smaller, earlier suite can also report success.
  $listed = & node (Join-Path $PSScriptRoot '../tests/desktop_e2e/run_suite.mjs') --suite release --list
  if ($LASTEXITCODE -ne 0) { throw 'Cannot list the current release GUI suite.' }
  $plan = $listed -join [Environment]::NewLine | ConvertFrom-Json -ErrorAction Stop
  $expected = @($plan.cases)
  if ($plan.suite -cne 'release' -or $expected.Count -eq 0 -or $summary.suite -cne 'release' -or
      $summary.status -cne 'pass' -or $summary.automation -cne 'pass' -or $summary.pending_manual_cases -ne 0 -or
      $cases.Count -ne $expected.Count -or $summary.expected_cases -ne $expected.Count -or
      $summary.executed_cases -ne $expected.Count -or $summary.passed_automation_cases -ne $expected.Count) {
    throw "The current release GUI suite did not pass (status $($summary.status), $($summary.passed_automation_cases)/$($expected.Count)): $SummaryPath"
  }
  for ($index = 0; $index -lt $expected.Count; $index++) {
    $case = $cases[$index]
    if ($case.scenario -cne $expected[$index] -or $case.classification -cne 'pass' -or $case.manual -cne 'not_required' -or
        $case.automation -cne 'pass' -or $case.binary_sha256 -cne $BinarySha256) {
      throw "Release GUI suite case $($case.scenario) did not pass on the packaged Desktop binary: $SummaryPath"
    }
  }
  [pscustomobject]@{
    suite = $summary.suite
    cases = @($cases | ForEach-Object { $_.scenario })
    binary_sha256 = $BinarySha256
    summary_path = $SummaryPath
    summary_sha256 = (Get-FileHash -LiteralPath $SummaryPath -Algorithm SHA256).Hash.ToLowerInvariant()
  }
}

# The package inventory is also the source of each protected component's files.
function Get-MoyaiReleaseComponentFile([string]$PackageRoot, [string]$Path, [bool]$IncludeHub) {
  $boundary = [IO.Path]::GetFullPath($PackageRoot).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
  $fullPath = [IO.Path]::GetFullPath($Path)
  if (-not $fullPath.StartsWith($boundary, [StringComparison]::OrdinalIgnoreCase)) { throw 'Release component file is outside the package.' }
  $relative = $fullPath.Substring($boundary.Length).Replace('\', '/')
  $entry = [ordered]@{
    path = $relative
    sha256 = (Get-FileHash -LiteralPath $fullPath -Algorithm SHA256).Hash.ToLowerInvariant()
    component = 'Desktop'
  }
  if ($relative.StartsWith('hub/')) {
    if (-not $IncludeHub) { throw 'A Desktop-only package cannot contain Hub component files.' }
    $entry.component = 'Hub'
    $entry.install_path = if ($relative.StartsWith('hub/bin/')) { $relative.Substring(8) } else { $relative.Substring(4) }
  } elseif ($IncludeHub -and ($relative -in @('scripts/component-install.ps1', 'scripts/Setup-Component.ps1', 'scripts/sandbox-service.ps1') -or $relative.StartsWith('runtime/visual-cpp-notices/'))) {
    $entry.component = @('Desktop', 'Hub')
  }
  return $entry
}
