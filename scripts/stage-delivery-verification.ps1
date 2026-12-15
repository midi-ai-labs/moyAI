<#
.SYNOPSIS
Links existing, trusted verification tools to a disposable local development build.
.DESCRIPTION
Does not install a toolchain, run Lake or copy a library into the product.
The fre directory contains links to local files. Do not package it for distribution.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$BinDirectory,
    [Parameter(Mandatory)][string]$Z3,
    [Parameter(Mandatory)][string]$LeanRoot,
    [Parameter(Mandatory)][string]$LhlRoot
)
$ErrorActionPreference = 'Stop'
$bin = (Get-Item -LiteralPath $BinDirectory).FullName
$z3File = (Get-Item -LiteralPath $Z3).FullName
$leanHome = (Get-Item -LiteralPath $LeanRoot).FullName
$lhl = (Get-Item -LiteralPath $LhlRoot).FullName
$lean = Join-Path $leanHome 'bin/lean.exe'
$model = Join-Path $PSScriptRoot '../tests/fre_eval'
$root = Join-Path $bin 'fre'
if (Test-Path -LiteralPath $root) { throw "Use a fresh development build directory. $root already exists." }
foreach ($item in @($z3File, $lean, "$leanHome/lib/lean/Init.olean",
                    "$lhl/LHL/Opsem.olean", "$lhl/LICENSE", "$lhl/NOTICE", "$model/Dispatch.lean")) {
    if (-not (Test-Path -LiteralPath $item -PathType Leaf)) { throw "Missing local resource $item" }
}
if ([IO.Path]::GetPathRoot($z3File) -ne [IO.Path]::GetPathRoot($bin)) {
    throw 'The local Z3 hard link requires a development directory on the same volume.'
}

# Only the project-owned module is built. No search for dependencies on PATH.
$lib = New-Item -Path "$root/lib" -ItemType Directory
$original = $env:LEAN_PATH
Push-Location -LiteralPath $model
try {
    $env:LEAN_PATH = $lhl
    & $lean -j1 -o "$($lib.FullName)/Dispatch.olean" Dispatch.lean
    if ($LASTEXITCODE -ne 0) { throw 'Could not build Dispatch.lean.' }
}
finally {
    $env:LEAN_PATH = $original
    Pop-Location
}
New-Item -ItemType Junction -Path "$root/lean" -Target $leanHome | Out-Null
New-Item -ItemType Junction -Path "$root/lib/LHL" -Target "$lhl/LHL" | Out-Null
New-Item -ItemType HardLink -Path "$root/z3.exe" -Target $z3File | Out-Null
Get-FileHash -LiteralPath "$root/z3.exe", "$root/lean/bin/lean.exe", "$root/lib/LHL/Opsem.olean", "$root/lib/Dispatch.olean"
