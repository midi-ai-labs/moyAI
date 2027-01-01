# Prepare only the installation inventory required by the existing machine service.
# No Desktop installation, release package, external download or test-only broker.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Desktop,
    [Parameter(Mandatory)][string]$EvidenceRoot,
    [Parameter(Mandatory)][ValidateSet('smoke','regression','release')][string]$Suite,
    [switch]$CheckInventoryOnly
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$bin = Split-Path -Parent $Desktop
if (-not $CheckInventoryOnly) {
    if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
        $env:RUNNER_OS -cne 'Windows' -or $env:MOYAI_HOSTED_GUI -cne 'github-hosted' -or
        $PSVersionTable.PSEdition -ne 'Desktop' -or -not [Environment]::Is64BitProcess) {
        throw 'Provisioning is limited to disposable GitHub-hosted Windows jobs.'
    }
}
. (Join-Path $PSScriptRoot 'deployment\common.ps1')
$package = Join-Path $EvidenceRoot 'ci-sandbox-source'
[void](New-Item -ItemType Directory -Path $package)
[void](New-Item -ItemType Directory -Path "$package\scripts","$package\app\bin")
$files = foreach ($name in @('moyai-desktop.exe','moyai-runner.exe','moyai-sandbox.exe',
        'Setup-Sandbox.ps1','common.ps1','runtime-access.ps1','sandbox-service.ps1','Start-moyAI.ps1','Setup-moyAI.ps1')) {
    if ($name.EndsWith('.exe')) {
        $source = Join-Path $bin $name
        $relative = "app/bin/$name"
    } else {
        $source = Join-Path $PSScriptRoot "deployment\$name"
        $relative = "scripts/$name"
    }
    $digest = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.ToLowerInvariant()
    Copy-Item -LiteralPath $source -Destination (Join-Path $package $relative)
    @{path=$relative;sha256=$digest}
}
$version = (Select-String -LiteralPath (Join-Path $repo 'Cargo.toml') -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
$manifest = @{
    schema=1;product='moyai-windows-user';target='windows-x86_64';version=$version;files=$files;hub=$null
    runtime=@{webview2='system-installed';visual_cpp='system-installed'}
    machine_sandbox=@{service='MoyAISandbox';setup='scripts/Setup-Sandbox.ps1'}
}
$manifest | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath "$package\deployment.json" -Encoding UTF8
$verified = Read-MoyaiDeployment $package -VerifyHashes
[void](Get-MoyaiSandboxPayload $package $verified)
if ($CheckInventoryOnly) { return }

# The hosted runner is elevated. Only setup needs those rights. The broker requires
# an ordinary interactive user, so run the GUI suite in a separate standard account.
$location = Get-MoyaiSandboxLocation
if ((Test-Path -LiteralPath $location.parent) -or (Get-Service -Name $location.service -ErrorAction SilentlyContinue)) {
    throw 'The hosted VM must have no existing moyAI installation.'
}
$account = 'moyai' + [Guid]::NewGuid().ToString('N').Substring(0,10)
$password = ConvertTo-SecureString ('Aa1!' + [Guid]::NewGuid().ToString('N')) -AsPlainText -Force
$user = New-LocalUser -Name $account -Password $password
try {
    $credential = [PSCredential]::new("$env:COMPUTERNAME\$account", $password)
    $run = Join-Path $EvidenceRoot 'standard-user'
    [void](New-Item -ItemType Directory -Path $run)
    $acl = Get-Acl -LiteralPath $run
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($user.SID, 'Modify', 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
    Set-Acl -LiteralPath $run -AclObject $acl
    Invoke-MoyaiMachineSandboxSetup $package -ExpectedManifestSha256 $verified.validated_manifest_sha256
    try {
        $node = (Get-Command node.exe -CommandType Application).Source
        $arguments = @('tests/desktop_e2e/run_suite.mjs', '--suite', $Suite, '--automation-only',
            '--binary', ('"' + $Desktop + '"'), '--artifact-parent', ('"' + $run + '"'))
        $child = Start-Process -FilePath $node -ArgumentList $arguments -WorkingDirectory $repo -Credential $credential -LoadUserProfile -WindowStyle Hidden -Wait -PassThru
        if ($child.ExitCode -ne 0) { throw "Desktop GUI failed ($($child.ExitCode))." }
    } finally {
        Invoke-MoyaiMachineSandboxSetup $package -Uninstall
    }
} finally {
    Remove-LocalUser -SID $user.SID
    $password.Dispose()
}
