# Assemble offline verifiers from previously reviewed local distributions.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$LeanRoot,
    [Parameter(Mandatory)][string]$LhlRoot,
    [Parameter(Mandatory)][string]$Z3Root,
    [Parameter(Mandatory)][string]$Destination
)
$ErrorActionPreference='Stop'
$LeanRoot=(Resolve-Path -LiteralPath $LeanRoot).Path
$LhlRoot=(Resolve-Path -LiteralPath $LhlRoot).Path
$Z3Root=(Resolve-Path -LiteralPath $Z3Root).Path
$lean=Join-Path $LeanRoot 'bin/lean.exe'
$z3=Join-Path $Z3Root 'bin/z3.exe'
$version=& $lean --version
if ($LASTEXITCODE -ne 0 -or $version -notmatch 'version 4\.36\.0,') {throw "Unexpected Lean version: $version"}
$zversion=& $z3 --version
if ($LASTEXITCODE -ne 0 -or $zversion -notmatch 'version 5\.5\.0 ') {throw "Unexpected Z3 version: $zversion"}
$info=Get-Content -Raw -LiteralPath (Join-Path (Split-Path -Parent $LhlRoot) 'lhl-source.json') | ConvertFrom-Json
if ($info.revision -ne '1cd8c69c00f9295cbe2bd82861cafbd2684ea480'){throw 'Unexpected LHL revision'}
if(Test-Path -LiteralPath $Destination){ throw 'Choose a fresh staging directory' }
$out=(New-Item -Path $Destination -ItemType Directory).FullName
$libs=Join-Path $out 'lean/lib/lean'
$bin=(New-Item -ItemType Directory -Path "$out/lean/bin").FullName
$src=(New-Item -ItemType Directory -Path "$out/build").FullName
[void](New-Item -ItemType Directory -Path $libs)
$previous=$env:LEAN_PATH
Push-Location -LiteralPath $src
try {
    $env:LEAN_PATH=$libs
    foreach($module in @('Core','Notation','Interp.Sound','Lib.Data','Lib.Eval','Logic.Tables','Logic.Contracts','Hoare.Hoare','Hoare.HoareHelpers','Hoare.HoareSoundAndComplete')){
        $stem='LHL/'+$module.Replace('.','/')
        $file=Join-Path $LhlRoot "$stem.lean"
        $bytes=[IO.File]::ReadAllBytes($file)
        $prefix=[Text.Encoding]::ASCII.GetBytes("blob $($bytes.Length)$([char]0)")
        $id=[BitConverter]::ToString([Security.Cryptography.SHA1]::Create().ComputeHash([byte[]]($prefix+$bytes))).Replace('-','')
        if ($id -ne $info.modules."LHL.$module"){throw "Source mismatch: $module"}
        foreach($root in @($src,$libs)){[void][IO.Directory]::CreateDirectory((Split-Path -Parent "$root/$stem.lean"))}
        Copy-Item -LiteralPath $file -Destination "$src/$stem.lean"
        & $lean -o "$libs/$stem.olean" "$stem.lean"
        if ($LASTEXITCODE -ne 0){throw "Compilation failed: $module"}
    }
    $query=@'
import Lean
open Lean
def main : IO Unit := do
  initSearchPath (← findSysroot)
  let e ← importModules #[{module := `LHL.Hoare.HoareSoundAndComplete}, {module := `LHL.Interp.Sound}] {}
  for n in e.header.moduleNames do IO.println (← findOLean n)
'@
    [IO.File]::WriteAllText("$src/modules.lean",$query,[Text.UTF8Encoding]::new($false))
    $names=& $lean --run modules.lean
    if($LASTEXITCODE -ne 0){throw "Import discovery failed: $names"}
    $base=(Resolve-Path "$LeanRoot/lib/lean").Path+'\'
    foreach($name in $names){
        $path=[IO.Path]::GetFullPath($name)
        if ($path.StartsWith($libs+'\',[StringComparison]::OrdinalIgnoreCase)){continue}
        if (!$path.StartsWith($base,[StringComparison]::OrdinalIgnoreCase)){throw "Unexpected import $name"}
        $dst=Join-Path $libs $path.Substring($base.Length)
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $dst))
        foreach($ext in @('','.private','.server')){
            if([IO.File]::Exists($path+$ext)){[IO.File]::Copy($path+$ext,$dst+$ext)}
        }
        $ir=[IO.Path]::ChangeExtension($path,'ir')
        if([IO.File]::Exists($ir)){
            $irDst=[IO.Path]::ChangeExtension($dst,'ir')
            [IO.File]::Copy($ir,$irDst)
            if([IO.File]::Exists($ir+'.sig')){[IO.File]::Copy($ir+'.sig',$irDst+'.sig')}
        }
    }
    foreach($file in @('lean.exe','libc++.dll','libInit_shared.dll','libleanshared_1.dll','libleanshared_2.dll','libleanshared.dll','zlib1.dll')){
        Copy-Item -LiteralPath "$LeanRoot/bin/$file" -Destination $bin
    }
    Copy-Item -LiteralPath "$LeanRoot/LICENSE","$LeanRoot/LICENSES" -Destination "$out/lean"
    Copy-Item -LiteralPath "$LhlRoot/LICENSE","$LhlRoot/NOTICE" -Destination "$libs/LHL"
    Copy-Item -LiteralPath $z3 -Destination "$out/z3.exe"
    Copy-Item -LiteralPath "$Z3Root/LICENSE.txt" -Destination "$out/Z3-LICENSE.txt"
    [IO.File]::WriteAllText("$out/lean/version.txt","$version | LHL $($info.revision)")
    [IO.File]::WriteAllText("$src/probe.lean","import LHL.Hoare.HoareSoundAndComplete`nimport LHL.Interp.Sound`nexample (i : Int) : i + 1 > i := by omega`n#eval IO.println (toString (1+1))")
    & "$bin/lean.exe" probe.lean
    if ($LASTEXITCODE -ne 0){throw 'Staged runtime failed its self-test'}
    Write-Output "$version / $zversion. Copy lean/, z3.exe and Z3-LICENSE.txt beside each other under fre/. Exclude build/."
} finally {
    Pop-Location
    $env:LEAN_PATH=$previous
}
