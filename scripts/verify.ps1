[CmdletBinding()]
param(
    [ValidateSet('fast', 'full', 'deps')]
    [string]$Profile = 'fast',
    [string]$Filter = ''
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'verification-environment.ps1')

function Invoke-VerificationStep {
    param([string]$Step, [string]$Program, [string[]]$ArgumentList)

    $null = Invoke-CommandChecked $Step $Program $ArgumentList
    Write-Output "OK: $Step"
}

try {
    $git = (Get-Command git.exe -CommandType Application | Select-Object -First 1).Source
    $checkoutRoot = Get-CheckoutRoot $git
    Write-Output 'OK: checkout root'

    $workspace = Get-DevContainerWorkspace $checkoutRoot
    $docker = $workspace.Docker
    Write-Output 'OK: Dev Container workspace mount'

    # 照合した ID を指定し、Compose project 内の別コンテナを実行先にしない。
    $workspaceArgs = @('exec', '--workdir', '/workspace', $workspace.Id)
    $tool = 'cargo-nextest'
    if ($Profile -eq 'deps') {
        $tool = 'cargo-deny'
    }
    $toolStatus = Invoke-CommandChecked "$tool probe" $docker ($workspaceArgs + @(
        'sh', '-c', 'if command -v $1 >/dev/null 2>&1; then echo installed; else echo missing; fi', 'sh', $tool
    ))

    if ($Profile -eq 'deps') {
        if ($toolStatus -ne 'installed') {
            throw 'cargo-deny が見つかりません。Dev Container を再ビルドしてください。'
        }
        Invoke-VerificationStep 'cargo deny check' $docker ($workspaceArgs + @('cargo', 'deny', 'check'))
        exit 0
    }

    if ($toolStatus -eq 'installed') {
        $testStep = 'cargo nextest run'
        $testArgs = @('cargo', 'nextest', 'run', '--locked', '--status-level', 'fail')
    } else {
        $testStep = 'cargo test'
        $testArgs = @('cargo', 'test', '--locked', '--quiet')
    }
    if ($Filter) {
        $testArgs += @('--', $Filter)
    }
    Invoke-VerificationStep $testStep $docker ($workspaceArgs + $testArgs)
    Invoke-VerificationStep 'cargo check --locked --tests' $docker ($workspaceArgs + @('cargo', 'check', '--locked', '--tests'))
    Invoke-VerificationStep 'cargo fmt --all --check' $docker ($workspaceArgs + @('cargo', 'fmt', '--all', '--check'))
    Invoke-VerificationStep 'git diff --check' $git @('--no-optional-locks', '-c', 'core.safecrlf=false', 'diff', '--check')

    if ($Profile -eq 'full') {
        Invoke-VerificationStep 'cargo clippy --locked --all-targets' $docker ($workspaceArgs + @('cargo', 'clippy', '--locked', '--all-targets'))
        Invoke-VerificationStep 'cargo check --locked --tests --target x86_64-pc-windows-gnu' $docker ($workspaceArgs + @('cargo', 'check', '--locked', '--tests', '--target', 'x86_64-pc-windows-gnu'))
        $powershell = Join-Path $PSHOME 'powershell.exe'
        if ($PSVersionTable.PSVersion.Major -ge 6) {
            $powershell = Join-Path $PSHOME 'pwsh.exe'
        }
        foreach ($script in @('check-docs.ps1', 'check-layers.ps1')) {
            Invoke-VerificationStep $script $powershell @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot $script))
        }
    }
    exit 0
} catch {
    [Console]::Error.WriteLine("FAIL: $($_.Exception.Message)")
    exit 1
}
