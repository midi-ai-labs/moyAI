param(
    [string]$ToolchainRoot = (Join-Path $env:USERPROFILE '.elan\toolchains\leanprover--lean4---v4.36.0'),
    [Parameter(Mandatory)][string]$Destination,
    [switch]$VerifyOnly
)
$ErrorActionPreference = 'Stop'
$dest = [IO.Path]::GetFullPath($Destination).TrimEnd('\')
$root = if ($VerifyOnly) { $dest } else { (Get-Item -LiteralPath $ToolchainRoot -ErrorAction Stop).FullName.TrimEnd('\') }
if (-not $VerifyOnly -and ($dest -eq $root -or $dest.StartsWith("$root\", [StringComparison]::OrdinalIgnoreCase))) {
    throw 'Stage the Lean runtime in a separate directory.'
}
# Hash sorted UTF-8 lines of the form '<file SHA-256>  <relative path>\n'.
# This covers the official Windows x64 binaries AND the compiled libraries needed
# for import, elaboration and run_cmd. The builder never executes a supplied exe.
$expected = 'f35bf4bc9fd1925e97a4f77126992eb26164853994b278e8c965c9aa57127c44'
$paths = [Collections.Generic.List[string]]::new()
$paths.AddRange([string[]]@('LICENSE','LICENSES','bin/lean.exe','bin/libInit_shared.dll',
    'bin/libleanshared.dll','bin/libleanshared_1.dll','bin/libleanshared_2.dll'))
$extensions = @('.olean','.olean.server','.olean.private','.ir','.ir.sig')
foreach ($module in @('Init','Lean','Std')) {
    foreach ($suffix in $extensions) { $paths.Add("lib/lean/$module$suffix") }
    foreach ($entry in Get-ChildItem -LiteralPath (Join-Path $root "lib/lean/$module") -Recurse -File) {
        if ($entry.Name -cmatch '\.(olean(\.private|\.server)?|ir(\.sig)?)$') {
            $paths.Add($entry.FullName.Substring($root.Length + 1).Replace('\','/'))
        }
    }
}
$paths.Sort([StringComparer]::Ordinal)
$sha = [Security.Cryptography.SHA256]::Create()
$inventory = [Text.StringBuilder]::new()
$utf8 = [Text.UTF8Encoding]::new($false)
try {
    foreach ($relative in $paths) {
        $sourceFile = Join-Path $root $relative
        $targetFile = Join-Path $dest $relative
        if (-not $VerifyOnly) {
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($targetFile))
            [IO.File]::Copy($sourceFile,$targetFile,$true)
        }
        $stream = [IO.File]::OpenRead($targetFile)
        try { $hash = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-','').ToLowerInvariant() }
        finally { $stream.Dispose() }
        [void]$inventory.Append("$hash  $relative`n")
    }
    $actual = [BitConverter]::ToString($sha.ComputeHash($utf8.GetBytes($inventory.ToString()))).Replace('-','').ToLowerInvariant()
    if ($actual -cne $expected -or [IO.Directory]::GetFiles($dest,'*',[IO.SearchOption]::AllDirectories).Count -ne $paths.Count) {
        throw "The staged files differ from the pinned Lean 4.36.0 Windows distribution: $actual"
    }
    Write-Host "Lean 4.36.0: $($paths.Count) pinned files ($actual)"
} finally { $sha.Dispose() }
