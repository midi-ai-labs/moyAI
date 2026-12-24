param(
  [Parameter(Mandatory = $true)]
  [ValidateNotNullOrEmpty()]
  [string]$Version,
  [string]$Target = "windows-x86_64",
  [string]$OutputRoot = "",
  [string]$TestEvidencePath = "",
  [string]$ManualGuiStResultsPath = "",
  [ValidateSet('Bundled', 'Installed')]
  [string]$RuntimeMode = 'Bundled',
  [string]$WebView2FixedRuntimePath = '',
  [string]$VcRuntimePath = '',
  [string]$FreRoot = '',
  [switch]$SkipReleaseGate,
  [switch]$SkipBuild,
  [switch]$AllowDirtySource
)

$ErrorActionPreference = "Stop"

function Resolve-RepoRoot {
  $scriptDir = Split-Path -Parent $PSCommandPath
  return (Resolve-Path (Join-Path $scriptDir "..")).Path
}

function Write-Utf8File([string]$Path, [string]$Content) {
  $dir = Split-Path -Parent $Path
  if ($dir) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
  }
  [System.IO.File]::WriteAllText($Path, $Content, [System.Text.UTF8Encoding]::new($false))
}

function Copy-RequiredFile([string]$Source, [string]$Destination) {
  if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) {
    throw "required file not found: $Source"
  }
  $dir = Split-Path -Parent $Destination
  if ($dir) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
  }
  Copy-Item -LiteralPath $Source -Destination $Destination -Force
}

function Copy-RequiredCommandFile([string]$Source, [string]$Destination) {
  if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) {
    throw "required file not found: $Source"
  }
  $content = [IO.File]::ReadAllText($Source, [Text.UTF8Encoding]::new($false, $true))
  $content = $content.Replace("`r`n", "`n").Replace("`r", "`n").Replace("`n", "`r`n")
  Write-Utf8File $Destination $content
}

function Get-CargoPackageVersion {
  $insidePackage = $false
  foreach ($line in Get-Content -LiteralPath "Cargo.toml" -Encoding UTF8) {
    $trimmed = $line.Trim()
    if ($trimmed -eq "[package]") {
      $insidePackage = $true
      continue
    }
    if ($insidePackage -and $trimmed.StartsWith("[") -and $trimmed.EndsWith("]")) {
      break
    }
    if ($insidePackage -and $trimmed.StartsWith("version")) {
      $parts = $trimmed.Split("=", 2)
      if ($parts.Length -eq 2) {
        return $parts[1].Trim().Trim('"')
      }
    }
  }
  throw "Cargo.toml package version was not found"
}

function Assert-ReleaseNotesIdentity([string]$Content, [string]$Version, [string]$Path) {
  $lines = @($Content -split "`r?`n")
  $expectedHeading = "# moyAI v$Version"
  if ($lines.Count -eq 0 -or $lines[0] -cne $expectedHeading) {
    throw "release notes source must start with the exact release heading '$expectedHeading': $Path"
  }
  $topLevelHeadingCount = 0
  foreach ($line in $lines) {
    if ($line.StartsWith("# ", [System.StringComparison]::Ordinal)) {
      $topLevelHeadingCount++
    }
  }
  if ($topLevelHeadingCount -ne 1) {
    throw "release notes source must contain exactly one top-level heading: $Path"
  }
}

# Runs the release GUI suite against the Desktop binary this package ships. The
# suite runs the real window, so no other moyAI Desktop may be running.
function Invoke-ReleaseGuiSuite([string]$RepoRoot, [string]$DesktopExe, [string]$ArtifactParent) {
  New-Item -ItemType Directory -Force -Path $ArtifactParent | Out-Null
  # Desktop starts only when the helper beside it has the installed service's bytes. A
  # local build differs from the installed MSI build, so the suite runs the same Desktop
  # bytes from a copy beside the installed helper, as test-with-installed-sandbox.ps1 does
  # for the library tests. The installed service itself is not changed.
  $suiteExe = $DesktopExe
  $installedHelper = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles)) 'moyAI\SandboxService\moyai-sandbox.exe'
  $builtHelper = Join-Path (Split-Path -Parent $DesktopExe) 'moyai-sandbox.exe'
  if ((Test-Path -LiteralPath $installedHelper -PathType Leaf) -and
      (Get-FileHash -LiteralPath $installedHelper -Algorithm SHA256).Hash -ne (Get-FileHash -LiteralPath $builtHelper -Algorithm SHA256).Hash) {
    $layout = Join-Path $ArtifactParent 'installed-helper-layout'
    New-Item -ItemType Directory -Force -Path $layout | Out-Null
    foreach ($name in @('moyai-desktop.exe', 'moyai.exe', 'moyai-runner.exe', 'moyai-cleanup-desktop.exe')) {
      Copy-RequiredFile (Join-Path (Split-Path -Parent $DesktopExe) $name) (Join-Path $layout $name)
    }
    Copy-RequiredFile $installedHelper (Join-Path $layout 'moyai-sandbox.exe')
    $suiteExe = Join-Path $layout 'moyai-desktop.exe'
    Write-Warning "The built sandbox helper differs from the installed service. The release GUI suite runs the shipped Desktop beside a copy of the installed helper: $layout"
  }
  & node (Join-Path $RepoRoot "tests\desktop_e2e\run_suite.mjs") --suite release --binary $suiteExe --artifact-parent $ArtifactParent | Out-Host
  $suiteExit = $LASTEXITCODE
  $roots = @(Get-ChildItem -LiteralPath $ArtifactParent -Directory -Filter "suite-*")
  if ($roots.Count -ne 1) { throw "The release GUI suite left no single result folder: $ArtifactParent" }
  if ($suiteExit -ne 0) { throw "The release GUI suite did not pass (exit $suiteExit). Report: $(Join-Path $roots[0].FullName 'RESULTS.md')" }
  $binarySha = (Get-FileHash -LiteralPath $DesktopExe -Algorithm SHA256).Hash.ToLowerInvariant()
  Read-MoyaiReleaseGuiSuite (Join-Path $roots[0].FullName "public-summary.json") $binarySha
}

function Get-RelativePathForRelease([string]$BasePath, [string]$FullPath) {
  $base = [System.IO.Path]::GetFullPath($BasePath).TrimEnd("\", "/") + [System.IO.Path]::DirectorySeparatorChar
  $target = [System.IO.Path]::GetFullPath($FullPath)
  $baseUri = [Uri]$base
  $targetUri = [Uri]$target
  return [Uri]::UnescapeDataString($baseUri.MakeRelativeUri($targetUri).ToString()).Replace("/", "\")
}

function Assert-ReleaseOutputPath([string]$OutputRootPath, [string]$CandidatePath, [string]$Label) {
  $root = [System.IO.Path]::GetFullPath($OutputRootPath).TrimEnd("\", "/") + [System.IO.Path]::DirectorySeparatorChar
  $candidate = [System.IO.Path]::GetFullPath($CandidatePath)
  if (-not $candidate.StartsWith($root, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "$Label must stay under release output root: $candidate"
  }
  return $candidate
}

function Remove-ReleaseOutputFile([string]$OutputRootPath, [string]$Path, [string]$Label) {
  $boundedPath = Assert-ReleaseOutputPath $OutputRootPath $Path $Label
  if (Test-Path -LiteralPath $boundedPath -PathType Leaf) {
    Remove-Item -LiteralPath $boundedPath -Force
  }
}

function Remove-ReleaseOutputDirectory([string]$OutputRootPath, [string]$Path, [string]$Label) {
  $boundedPath = Assert-ReleaseOutputPath $OutputRootPath $Path $Label
  if (Test-Path -LiteralPath $boundedPath -PathType Container) {
    Remove-Item -LiteralPath $boundedPath -Recurse -Force
  }
}

$repoRoot = Resolve-RepoRoot
. (Join-Path $repoRoot 'scripts\deployment\common.ps1')
. (Join-Path $repoRoot 'scripts\release-guides.ps1')
. (Join-Path $repoRoot 'scripts\release-components.ps1')
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
  $OutputRoot = Join-Path (Split-Path -Parent $repoRoot) "project_sandbox\releases"
}
$OutputRoot = [System.IO.Path]::GetFullPath($OutputRoot)

$releaseName = "moyAI-v$Version-$Target"
$releaseRoot = Assert-ReleaseOutputPath $OutputRoot (Join-Path $OutputRoot $releaseName) "release directory"
$zipPath = Assert-ReleaseOutputPath $OutputRoot (Join-Path $OutputRoot "$releaseName.zip") "release zip"
$manifestPath = Assert-ReleaseOutputPath $OutputRoot (Join-Path $OutputRoot "$releaseName.manifest.json") "release manifest"
$zipShaPath = Assert-ReleaseOutputPath $OutputRoot "$zipPath.sha256" "release checksum"

Push-Location $repoRoot
try {
  if ($Target -ne 'windows-x86_64') { throw 'The current deployment scripts support only windows-x86_64.' }
  # The setup scripts shared with Hub change only through the sync script, which records them.
  & (Join-Path $repoRoot 'scripts\sync-shared-scripts.ps1') -Check -LocalOnly
  if ($LASTEXITCODE -ne 0) { throw 'Hubと共有するセットアップスクリプトが記録と一致しません。scripts\sync-shared-scripts.ps1 で同期してから配布物を作成してください。' }
  if ($RuntimeMode -eq 'Bundled') {
    if (-not $WebView2FixedRuntimePath -or -not $VcRuntimePath -or -not (Test-Path -LiteralPath $WebView2FixedRuntimePath -PathType Container) -or -not (Test-Path -LiteralPath $VcRuntimePath -PathType Container)) {
      throw 'The offline package requires -WebView2FixedRuntimePath (extracted x64 fixed runtime) and -VcRuntimePath (licensed x64 app-local VC++ DLLs). No download is performed. Use -RuntimeMode Installed only for machines with centrally installed prerequisites.'
    }
    foreach ($name in @('msedgewebview2.exe', 'icudtl.dat', 'resources.pak')) {
      if (-not (Test-Path -LiteralPath (Join-Path $WebView2FixedRuntimePath $name) -PathType Leaf)) { throw "Fixed WebView2 runtime is incomplete: $name" }
    }
    Assert-MoyaiX64Pe (Join-Path $WebView2FixedRuntimePath 'msedgewebview2.exe')
    $vcDlls = @(Get-ChildItem -LiteralPath $VcRuntimePath -Recurse -File -Force | Where-Object { $_.Extension -ieq '.dll' })
    if ($vcDlls.Count -ne 3) { throw 'App-local VC++ inputs must contain exactly vcruntime140.dll, vcruntime140_1.dll and msvcp140.dll. Extra DLLs are not copied or silently excluded.' }
    foreach ($name in @('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll')) {
      $path = Join-Path $VcRuntimePath $name
      if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "App-local VC++ runtime is incomplete: $name" }
      Assert-MoyaiX64Pe $path
    }
    foreach ($runtimeRoot in @($WebView2FixedRuntimePath, $VcRuntimePath)) {
      foreach ($item in Get-ChildItem -LiteralPath $runtimeRoot -Recurse -Force) {
        Assert-MoyaiRegularPath $runtimeRoot $item.FullName
      }
    }
  } elseif ($WebView2FixedRuntimePath -or $VcRuntimePath) {
    throw 'Runtime inputs cannot be combined with -RuntimeMode Installed.'
  }
  $commit = (git rev-parse HEAD).Trim()
  if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($commit)) {
    throw "failed to resolve the release source commit"
  }
  $sourceStatus = @(git status --porcelain --untracked-files=all)
  if ($LASTEXITCODE -ne 0) {
    throw "failed to inspect the release source worktree"
  }
  $sourceClean = $sourceStatus.Count -eq 0
  if (-not $sourceClean -and -not $AllowDirtySource) {
    throw "release source worktree is dirty. Commit the intended source first, or use -AllowDirtySource only for an unpublished diagnostic package."
  }
  if (-not $sourceClean) {
    Write-Warning "Packaging a dirty source tree. The manifest will record source_clean=false; do not publish this package."
  }

  $cargoVersion = Get-CargoPackageVersion
  if ($cargoVersion -ne $Version) {
    throw "Cargo.toml version is $cargoVersion, expected $Version"
  }

  $tauriConfig = Get-Content -Raw -Encoding UTF8 "tauri.conf.json" | ConvertFrom-Json
  if ($tauriConfig.version -ne $Version) {
    throw "tauri.conf.json version is $($tauriConfig.version), expected $Version"
  }

  $packageJson = Get-Content -Raw -Encoding UTF8 "package.json" | ConvertFrom-Json
  if ($packageJson.version -ne $Version) {
    throw "package.json version is $($packageJson.version), expected $Version"
  }

  $releaseNotesSource = Join-Path $repoRoot "docs\release\v$Version.md"
  if (-not (Test-Path -LiteralPath $releaseNotesSource -PathType Leaf)) {
    throw "release notes source not found: $releaseNotesSource"
  }
  $notes = Get-Content -Raw -Encoding UTF8 -LiteralPath $releaseNotesSource
  Assert-ReleaseNotesIdentity $notes $Version $releaseNotesSource

  $versionTagRef = "refs/tags/v$Version"
  $versionTagCommit = $null
  git show-ref --verify --quiet $versionTagRef
  $versionTagStatus = $LASTEXITCODE
  if ($versionTagStatus -eq 0) {
    $versionTagCommit = (git rev-list -n 1 $versionTagRef).Trim()
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($versionTagCommit)) {
      throw "failed to resolve existing version tag $versionTagRef"
    }
    if ($versionTagCommit -ne $commit) {
      $message = "version $Version is already tagged at $versionTagCommit and cannot identify source commit $commit"
      if ($SkipReleaseGate) {
        Write-Warning "$message. The diagnostic package must not be published."
      } else {
        throw "$message. Choose and synchronize a new release version, or rebuild from the tagged commit."
      }
    }
  } elseif ($versionTagStatus -ne 1) {
    throw "failed to inspect existing version tag $versionTagRef"
  }

  if ($SkipBuild -and -not $SkipReleaseGate) {
    throw "-SkipBuild is permitted only with -SkipReleaseGate for an unpublished diagnostic package. Published packages must rebuild every binary from the recorded source commit."
  }

  # The release gate is evidence the scripts produce, not a line written by hand:
  # the library and Runner tests of this commit, then the release GUI suite run
  # below against the Desktop binary this package ships.
  $testEvidence = $null
  if ($SkipReleaseGate) {
    Write-Warning "Skipping the release test gate. Do not use this for published releases."
  } else {
    if ([string]::IsNullOrWhiteSpace($TestEvidencePath)) {
      throw "The release gate requires -TestEvidencePath: the summary.json written by scripts\test-with-installed-sandbox.ps1 -RunnerGate for commit $commit."
    }
    $testEvidence = Read-MoyaiReleaseTestEvidence $TestEvidencePath $commit
  }
  # A manual ST record is optional. When given, it is attached to the package as it is.
  $manualGuiStResultsResolved = $null
  $manualGuiStResultsSha256 = $null
  if (-not [string]::IsNullOrWhiteSpace($ManualGuiStResultsPath)) {
    $manualGuiStResultsResolved = (Resolve-Path -LiteralPath $ManualGuiStResultsPath).Path
    if (-not (Test-Path -LiteralPath $manualGuiStResultsResolved -PathType Leaf)) {
      throw "GUI manual ST results file not found: $manualGuiStResultsResolved"
    }
    $manualGuiStResultsSha256 = (Get-FileHash -LiteralPath $manualGuiStResultsResolved -Algorithm SHA256).Hash.ToLowerInvariant()
  }

  $desktopDist = Join-Path $repoRoot "ui\desktop-web\dist"
  $buildIdentityPath = Join-Path $desktopDist "build-identity.json"
  if (-not $SkipBuild) {
    npm run build:desktop-web
    if ($LASTEXITCODE -ne 0) {
      throw "Desktop web release build failed with exit code $LASTEXITCODE"
    }
    # Rust embeds dependency and toolchain source paths in the executables. Map the builder's
    # home folder to "~" so the published binaries do not carry the Windows user name.
    # Cargo appends this array to the rustflags in .cargo/config.toml.
    $homePathRemap = "target.x86_64-pc-windows-msvc.rustflags=['--remap-path-prefix=$HOME=~']"
    cargo build --release --config $homePathRemap --bin moyai --bin moyai-desktop --bin moyai-runner --bin moyai-cleanup --bin moyai-cleanup-desktop --bin moyai-sandbox
    if ($LASTEXITCODE -ne 0) {
      throw "Rust release build failed with exit code $LASTEXITCODE"
    }
  }

  $postBuildCommit = (git rev-parse HEAD).Trim()
  if ($LASTEXITCODE -ne 0 -or $postBuildCommit -ne $commit) {
    throw "release source commit changed while building: started=$commit current=$postBuildCommit"
  }
  $postBuildStatus = @(git status --porcelain --untracked-files=all)
  if ($LASTEXITCODE -ne 0) {
    throw "failed to re-inspect the release source worktree after build"
  }
  $postBuildClean = $postBuildStatus.Count -eq 0
  $sourceClean = $sourceClean -and $postBuildClean
  if (-not $sourceClean -and -not $AllowDirtySource) {
    throw "release build changed the source worktree. Restore or commit the generated changes before packaging."
  }

  if (-not $SkipBuild) {
    $buildIdentity = [ordered]@{
      version = $Version
      git_commit = $commit
      source_clean = $sourceClean
      built_at_utc = [DateTime]::UtcNow.ToString("o")
    }
    Write-Utf8File $buildIdentityPath ($buildIdentity | ConvertTo-Json -Depth 4)
  } elseif (-not (Test-Path -LiteralPath $buildIdentityPath -PathType Leaf)) {
    throw "-SkipBuild requires an existing Desktop build identity: $buildIdentityPath"
  }

  $cliExe = Join-Path $repoRoot "target\release\moyai.exe"
  $desktopExe = Join-Path $repoRoot "target\release\moyai-desktop.exe"
  $runnerExe = Join-Path $repoRoot "target\release\moyai-runner.exe"
  $cleanupExe = Join-Path $repoRoot "target\release\moyai-cleanup.exe"
  $desktopCleanupExe = Join-Path $repoRoot "target\release\moyai-cleanup-desktop.exe"
  $sandboxExe = Join-Path $repoRoot "target\release\moyai-sandbox.exe"
  if (-not (Test-Path -LiteralPath $cliExe -PathType Leaf)) {
    throw "release CLI binary not found: $cliExe"
  }
  if (-not (Test-Path -LiteralPath $desktopExe -PathType Leaf)) {
    throw "release Desktop binary not found: $desktopExe"
  }
  if (-not (Test-Path -LiteralPath $runnerExe -PathType Leaf)) {
    throw "release Runner binary not found: $runnerExe"
  }
  if (-not (Test-Path -LiteralPath $cleanupExe -PathType Leaf)) {
    throw "release cleanup binary not found: $cleanupExe"
  }
  if (-not (Test-Path -LiteralPath $desktopCleanupExe -PathType Leaf)) { throw "release Desktop cleanup binary not found: $desktopCleanupExe" }
  if (-not (Test-Path -LiteralPath $sandboxExe -PathType Leaf)) {
    throw "release sandbox helper binary not found: $sandboxExe"
  }
  if (-not $FreRoot) { $FreRoot = Join-Path $repoRoot 'target\release\fre' }
  foreach ($file in @('z3.exe','Z3-LICENSE.txt','lean\version.txt','lean\bin\lean.exe','lean\LICENSE','lean\LICENSES',
                      'lean\lib\lean\LHL\LICENSE','lean\lib\lean\LHL\NOTICE',
                      'lean\lib\lean\LHL\Hoare\HoareSoundAndComplete.olean','lean\lib\lean\LHL\Interp\Sound.olean')) {
    if (-not (Test-Path -LiteralPath (Join-Path $FreRoot $file) -PathType Leaf)) {
      throw "Run scripts/stage-fre.ps1 before packaging. Missing: $file"
    }
  }
  if (-not (Test-Path -LiteralPath $desktopDist -PathType Container)) {
    throw "Desktop web asset directory not found: $desktopDist"
  }
  $buildIdentity = Get-Content -Raw -Encoding UTF8 -LiteralPath $buildIdentityPath | ConvertFrom-Json
  if ($buildIdentity.version -ne $Version -or $buildIdentity.git_commit -ne $commit) {
    throw "Desktop build identity does not match release source/version: $buildIdentityPath"
  }
  if (-not $AllowDirtySource -and $buildIdentity.source_clean -ne $true) {
    throw "Desktop build identity was produced from a dirty source tree: $buildIdentityPath"
  }
  $cliVersionOutput = (& $cliExe --version 2>&1 | Out-String).Trim()
  $expectedCliVersionOutput = "moyai $Version"
  if ($LASTEXITCODE -ne 0 -or $cliVersionOutput -ne $expectedCliVersionOutput) {
    throw "release CLI binary version does not match exact expected output '$expectedCliVersionOutput': $cliVersionOutput"
  }

  $guiSuite = $null
  if (-not $SkipReleaseGate) {
    $guiParent = Assert-ReleaseOutputPath $OutputRoot (Join-Path $OutputRoot "$releaseName.gui") "release GUI suite evidence"
    Remove-ReleaseOutputDirectory $OutputRoot $guiParent "release GUI suite evidence"
    $guiSuite = Invoke-ReleaseGuiSuite $repoRoot $desktopExe $guiParent
  }

  Remove-ReleaseOutputDirectory $OutputRoot $releaseRoot "release directory"
  Remove-ReleaseOutputFile $OutputRoot $zipPath "release zip"
  Remove-ReleaseOutputFile $OutputRoot $manifestPath "release manifest"
  Remove-ReleaseOutputFile $OutputRoot $zipShaPath "release checksum"
  New-Item -ItemType Directory -Force -Path $releaseRoot | Out-Null

  Copy-RequiredFile $cliExe (Join-Path $releaseRoot "app\bin\moyai.exe")
  Copy-RequiredFile $desktopExe (Join-Path $releaseRoot "app\bin\moyai-desktop.exe")
  Copy-RequiredFile $runnerExe (Join-Path $releaseRoot "app\bin\moyai-runner.exe")
  Copy-RequiredFile $sandboxExe (Join-Path $releaseRoot "app\bin\moyai-sandbox.exe")
  foreach ($file in @('z3.exe','Z3-LICENSE.txt')) {
    Copy-RequiredFile (Join-Path $FreRoot $file) (Join-Path $releaseRoot "app\fre\$file")
  }
  Copy-Item -LiteralPath (Join-Path $FreRoot 'lean') -Destination (Join-Path $releaseRoot 'app\fre\lean') -Recurse
  Copy-RequiredFile $cleanupExe (Join-Path $releaseRoot "app\maintenance\moyai-cleanup.exe")
  Copy-RequiredFile $desktopCleanupExe (Join-Path $releaseRoot "app\maintenance\moyai-cleanup-desktop.exe")
  foreach ($script in @('common.ps1', 'runtime-access.ps1', 'sandbox-service.ps1', 'Setup-Sandbox.ps1', 'Start-moyAI.ps1', 'Setup-moyAI.ps1', 'distribution-source.ps1', 'component-install.ps1', 'Setup-Component.ps1')) {
    Copy-RequiredFile (Join-Path $repoRoot "scripts\deployment\$script") (Join-Path $releaseRoot "scripts\$script")
  }
  foreach ($launcher in @('Start-moyAI.cmd', 'Setup-moyAI.cmd', 'Uninstall-moyAI.cmd')) {
    Copy-RequiredCommandFile (Join-Path $repoRoot "scripts\deployment\$launcher") (Join-Path $releaseRoot $launcher)
  }
  if ($RuntimeMode -eq 'Bundled') {
    New-Item -ItemType Directory -Path (Join-Path $releaseRoot 'runtime\webview2') -Force | Out-Null
    foreach ($item in Get-ChildItem -LiteralPath $WebView2FixedRuntimePath -Force) { Copy-Item -LiteralPath $item.FullName -Destination (Join-Path $releaseRoot 'runtime\webview2') -Recurse -Force }
    $vcFiles = @(Get-ChildItem -LiteralPath $VcRuntimePath -Filter '*.dll' -File)
    foreach ($item in $vcFiles) {
      Assert-MoyaiX64Pe $item.FullName
      foreach ($destination in @('app\bin', 'app\maintenance')) { Copy-RequiredFile $item.FullName (Join-Path $releaseRoot "$destination\$($item.Name)") }
    }
    foreach ($notice in Get-ChildItem -LiteralPath $VcRuntimePath -File | Where-Object { $_.Extension -ine '.dll' }) {
      Copy-RequiredFile $notice.FullName (Join-Path $releaseRoot "runtime\visual-cpp-notices\$($notice.Name)")
    }
  }

  Copy-RequiredFile (Join-Path $repoRoot "README.md") (Join-Path $releaseRoot "README.md")
  Copy-RequiredFile (Join-Path $repoRoot "README.en.md") (Join-Path $releaseRoot "README.en.md")
  Copy-RequiredFile (Join-Path $repoRoot "README.ja.md") (Join-Path $releaseRoot "README.ja.md")
  Copy-RequiredFile (Join-Path $repoRoot "LICENSE") (Join-Path $releaseRoot "LICENSE")
  Copy-RequiredFile (Join-Path $repoRoot "config.example.toml") (Join-Path $releaseRoot "config.example.toml")
  Copy-MoyaiReleaseGuides $repoRoot $releaseRoot '' '' $commit
  foreach ($runnerGuide in @('runner-local.md', 'runner-shared.md', 'shared-work-desktop.md', 'desktop-first-use.md', 'hub-device-network-guide.md', 'hub-integration.md', 'mcp-history-guide.md', 'managed-shell-guide.md')) {
    Copy-RequiredFile (Join-Path $repoRoot "docs\$runnerGuide") (Join-Path $releaseRoot "docs\$runnerGuide")
  }
  if ($manualGuiStResultsResolved) {
    Copy-RequiredFile $manualGuiStResultsResolved (Join-Path $releaseRoot "docs\release\manual-gui-st-results.md")
  }
  if ($guiSuite) {
    Copy-RequiredFile $guiSuite.summary_path (Join-Path $releaseRoot "docs\release\gui-release-suite.json")
  }
  $desktopDistDestination = Join-Path $releaseRoot "app\ui\desktop-web\dist"
  New-Item -ItemType Directory -Force -Path (Split-Path -Parent $desktopDistDestination) | Out-Null
  Copy-Item -LiteralPath $desktopDist -Destination $desktopDistDestination -Recurse -Force
  Copy-Item -LiteralPath (Join-Path $repoRoot "logo") -Destination (Join-Path $releaseRoot "app\logo") -Recurse -Force

  Write-Utf8File (Join-Path $releaseRoot "RELEASE_NOTES.md") $notes
  Update-MoyaiReleaseGuideLinks $releaseRoot $commit ''

  $deployment = [ordered]@{
    schema = 1
    product = 'moyai-windows-user'
    target = $Target
    version = $Version
    desktop = $buildIdentity
    hub = $null
    hub_compatibility_verified = $false
    components = [ordered]@{ Desktop = [ordered]@{ version = $Version } }
    machine_sandbox = [ordered]@{ service='MoyAISandbox'; setup='scripts/Setup-Sandbox.ps1' }
    runtime = [ordered]@{
      webview2 = if ($RuntimeMode -eq 'Bundled') { 'bundled-fixed' } else { 'system-installed' }
      visual_cpp = if ($RuntimeMode -eq 'Bundled') { 'app-local' } else { 'system-installed' }
    }
    files = @(Get-ChildItem -LiteralPath $releaseRoot -Recurse -File | Sort-Object FullName | ForEach-Object {
      Get-MoyaiReleaseComponentFile $releaseRoot $_.FullName $false
    })
  }
  Write-Utf8File (Join-Path $releaseRoot 'deployment.json') ($deployment | ConvertTo-Json -Depth 8)
  [void](Read-MoyaiDeployment $releaseRoot -VerifyHashes)

  $fileHashes = Get-ChildItem -LiteralPath $releaseRoot -Recurse -File |
    Sort-Object FullName |
    ForEach-Object {
      $relative = (Get-RelativePathForRelease $releaseRoot $_.FullName).Replace("\", "/")
      $hash = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
      "$hash  $relative"
    }
  Write-Utf8File (Join-Path $releaseRoot "SHA256SUMS.txt") ($fileHashes -join "`n")

  Compress-Archive -LiteralPath $releaseRoot -DestinationPath $zipPath -Force
  $zipHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
  Write-Utf8File $zipShaPath "$zipHash  $(Split-Path -Leaf $zipPath)"

  $publicPaths = Get-MoyaiReleasePublicPaths $releaseName ([bool]$manualGuiStResultsResolved) ([bool]$guiSuite)
  $manifest = [ordered]@{
    name = $releaseName
    version = $Version
    target = $Target
    git_commit = $commit
    source_clean = $sourceClean
    build_skipped = [bool]$SkipBuild
    version_tag = [ordered]@{
      ref = $versionTagRef
      commit = $versionTagCommit
      matches_source = $null -ne $versionTagCommit -and $versionTagCommit -eq $commit
    }
    cli_version_output = $cliVersionOutput
    desktop_build_identity = [ordered]@{
      path = "app/ui/desktop-web/dist/build-identity.json"
      version = $buildIdentity.version
      git_commit = $buildIdentity.git_commit
      source_clean = $buildIdentity.source_clean
      built_at_utc = $buildIdentity.built_at_utc
    }
    built_at_utc = [DateTime]::UtcNow.ToString("o")
    deployment = [ordered]@{
      manifest = 'deployment.json'
      runtime = $deployment.runtime
      hub = $null
      hub_compatibility_verified = $false
      fresh_pc_verified = $false
    }
    artifacts = [ordered]@{
      directory = $publicPaths.directory
      zip = $publicPaths.zip
      zip_sha256 = $zipHash
      zip_sha256_file = $publicPaths.zip_sha256_file
    }
    gates = [ordered]@{
      required = -not $SkipReleaseGate
      library_tests = if ($testEvidence) { [ordered]@{
        git_commit = $testEvidence.git_commit
        summary_sha256 = $testEvidence.sha256
        results = @($testEvidence.results)
        runner_results = @($testEvidence.runner_results)
      } } else { $null }
      gui_suite = if ($guiSuite) { [ordered]@{
        suite = $guiSuite.suite
        cases = @($guiSuite.cases)
        desktop_binary_sha256 = $guiSuite.binary_sha256
        summary_sha256 = $guiSuite.summary_sha256
        results_file = $publicPaths.gui_suite
        package_copy = $publicPaths.gui_suite_package_copy
      } } else { $null }
      manual_gui_st = [ordered]@{
        attached = [bool]$manualGuiStResultsResolved
        results_file = $publicPaths.manual_results
        results_sha256 = $manualGuiStResultsSha256
        package_copy = $publicPaths.manual_package_copy
      }
    }
  }
  Write-Utf8File $manifestPath ($manifest | ConvertTo-Json -Depth 8)

  Write-Output "release_directory=$releaseRoot"
  Write-Output "release_zip=$zipPath"
  Write-Output "release_sha256=$zipHash"
  Write-Output "release_manifest=$manifestPath"
}
finally {
  Pop-Location
}
