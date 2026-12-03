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

# summary.json of scripts\test-with-installed-sandbox.ps1 -RunnerGate. A release accepts
# only passing library and Runner tests from a clean worktree at the packaged commit.
function Read-MoyaiReleaseTestEvidence([string]$Path, [string]$Commit) {
  $resolved = (Resolve-Path -LiteralPath $Path).Path
  $evidence = Get-Content -Raw -Encoding UTF8 -LiteralPath $resolved | ConvertFrom-Json
  if ($evidence.git_commit -cne $Commit -or $evidence.source_clean -ne $true) {
    throw "Test evidence must come from a clean worktree at commit ${Commit}: $resolved (commit $($evidence.git_commit), clean $($evidence.source_clean))"
  }
  if ($evidence.exit_code -ne 0 -or @($evidence.failures).Count -ne 0 -or @($evidence.results).Count -eq 0) {
    throw "The library tests in the test evidence did not all pass: $resolved"
  }
  if ($null -eq $evidence.runner_gate -or $evidence.runner_gate.exit_code -ne 0 -or $evidence.runner_gate.executed -lt 1 -or @($evidence.runner_gate.failures).Count -ne 0) {
    throw "The test evidence has no passing Runner tests. Run scripts\test-with-installed-sandbox.ps1 with -RunnerGate: $resolved"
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
  if ($summary.suite -cne "release" -or $summary.status -cne "pass" -or $cases.Count -eq 0 -or $cases.Count -ne $summary.expected_cases) {
    throw "The release GUI suite did not pass (status $($summary.status), $($summary.passed_automation_cases)/$($summary.expected_cases)): $SummaryPath"
  }
  foreach ($case in $cases) {
    if ($case.automation -cne "pass" -or $case.binary_sha256 -cne $BinarySha256) {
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
