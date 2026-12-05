[CmdletBinding()]
param(
    [ValidateSet('fast', 'full', 'deps')]
    [string]$Profile = 'fast',
    [string]$Filter = ''
)

$ErrorActionPreference = 'Stop'

function Invoke-CommandChecked {
    param([string]$Step, [string]$Program, [string[]]$ArgumentList)

    # Windows PowerShell ではネイティブの stderr が ErrorRecord になる。
    $ErrorActionPreference = 'Continue'
    $PSNativeCommandUseErrorActionPreference = $false
    $global:LASTEXITCODE = $null
    $output = & $Program @ArgumentList 2>&1
    $exitCode = $global:LASTEXITCODE
    if ($null -eq $exitCode -or $exitCode -ne 0) {
        $details = foreach ($line in $output) {
            if ($line -is [System.Management.Automation.ErrorRecord]) {
                $line.Exception.Message
            } else {
                $line
            }
        }
        $status = "exit $exitCode"
        if ($null -eq $exitCode) {
            $status = '起動失敗'
        }
        throw "$Step ($status)`n$($details -join [Environment]::NewLine)"
    }
    $output | Where-Object { $_ -isnot [System.Management.Automation.ErrorRecord] }
}

function Invoke-VerificationStep {
    param([string]$Step, [string]$Program, [string[]]$ArgumentList)

    $null = Invoke-CommandChecked $Step $Program $ArgumentList
    Write-Output "OK: $Step"
}

function Convert-MountSource {
    param([string]$Source)

    if ($Source -match '^/run/desktop/mnt/host/([a-z])(/.*)?$') {
        $Source = $Matches[1] + ':' + $Matches[2]
    }
    $Source.Replace('\', '/').TrimEnd('/')
}

try {
    $git = (Get-Command git.exe -CommandType Application | Select-Object -First 1).Source
    $checkoutRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).ProviderPath
    $gitRoot = Invoke-CommandChecked 'git rev-parse' $git @('rev-parse', '--show-toplevel')
    $currentRoot = (Resolve-Path -LiteralPath '.').ProviderPath
    if ($currentRoot -ne $checkoutRoot -or (Convert-MountSource $gitRoot) -ne (Convert-MountSource $checkoutRoot)) {
        throw "対象 checkout の root から実行してください。対象: $checkoutRoot / 現在: $currentRoot / Git: $gitRoot"
    }
    Write-Output 'OK: checkout root'

    $docker = (Get-Command docker.exe -CommandType Application | Select-Object -First 1).Source
    $composeJson = Invoke-CommandChecked 'docker compose ls' $docker @('compose', 'ls', '--format', 'json')
    $projects = ($composeJson -join "`n") | ConvertFrom-Json
    $workspaceIds = Invoke-CommandChecked 'docker ps' $docker @(
        'ps', '--quiet', '--no-trunc', '--filter', 'label=com.docker.compose.service=workspace'
    )
    $matchingIds = @()
    $mountSources = @()
    foreach ($id in $workspaceIds) {
        # 照合に必要な情報だけ取り出し、コンテナの環境変数などは取得しない。
        $template = '{"project":{{json (index .Config.Labels "com.docker.compose.project")}},"running":{{json .State.Running}},"mounts":{{json .Mounts}}}'
        # PowerShell 5.1 のネイティブ引数渡しでは、埋め込む二重引用符にエスケープが必要。
        if ($PSVersionTable.PSVersion.Major -lt 7 -or $PSNativeCommandArgumentPassing -eq 'Legacy') {
            $template = $template.Replace('"', '\"')
        }
        $inspection = Invoke-CommandChecked 'docker inspect' $docker @('inspect', '--format', $template, $id)
        $workspace = $inspection | ConvertFrom-Json
        if (-not $workspace.running -or $workspace.project -notin $projects.Name) {
            continue
        }
        foreach ($mount in $workspace.mounts) {
            if ($mount.Type -ne 'bind' -or $mount.Destination -cne '/workspace') {
                continue
            }
            $mountSources += "$($workspace.project): $($mount.Source)"
            if ((Convert-MountSource $mount.Source) -eq (Convert-MountSource $checkoutRoot)) {
                $matchingIds += $id
            }
        }
    }

    if ($matchingIds.Count -eq 0) {
        if ($mountSources.Count -eq 0) {
            throw '稼働中の Compose workspace に /workspace の bind mount がありません。対象 checkout の Dev Container を起動してください。'
        }
        throw "/workspace の bind mount が対象 checkout ($checkoutRoot) と一致しません。確認した mount: $($mountSources -join ', ')"
    }
    if ($matchingIds.Count -ne 1) {
        throw "対象 checkout に一致する稼働中の workspace が複数あります: $($matchingIds -join ', ')"
    }
    Write-Output 'OK: Dev Container workspace mount'

    # 照合した ID を指定し、Compose project 内の別コンテナを実行先にしない。
    $workspaceArgs = @('exec', '--workdir', '/workspace', $matchingIds[0])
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
    Invoke-VerificationStep 'git diff --check' $git @('-c', 'core.safecrlf=false', 'diff', '--check')

    if ($Profile -eq 'full') {
        Invoke-VerificationStep 'cargo clippy --locked --all-targets' $docker ($workspaceArgs + @('cargo', 'clippy', '--locked', '--all-targets'))
        Invoke-VerificationStep 'cargo check --target x86_64-pc-windows-gnu' $docker ($workspaceArgs + @('cargo', 'check', '--locked', '--target', 'x86_64-pc-windows-gnu'))
        $powershell = Join-Path $PSHOME 'powershell.exe'
        if ($PSVersionTable.PSVersion.Major -ge 6) {
            $powershell = Join-Path $PSHOME 'pwsh.exe'
        }
        foreach ($script in @('check-docs.ps1', 'check-layers.ps1')) {
            Invoke-VerificationStep $script $powershell @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot $script))
        }
    }
} catch {
    [Console]::Error.WriteLine("FAIL: $($_.Exception.Message)")
    exit 1
}
