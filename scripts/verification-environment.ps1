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
    foreach ($line in $output) {
        if ($line -is [System.Management.Automation.ErrorRecord]) {
            if ($line.Exception.Message -match '^warning(?:\[[^\]]+\])?:') {
                Write-Warning $line.Exception.Message
            }
        } else {
            $line
        }
    }
}

function Convert-MountSource {
    param([string]$Source)

    if ($Source -match '^/run/desktop/mnt/host/([a-z])(/.*)?$') {
        $Source = $Matches[1] + ':' + $Matches[2]
    }
    $Source.Replace('\', '/').TrimEnd('/')
}

function Get-CheckoutRoot {
    param([string]$Git)

    $checkoutRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).ProviderPath
    $gitRoot = Invoke-CommandChecked 'git rev-parse' $git @('rev-parse', '--show-toplevel')
    $currentRoot = (Resolve-Path -LiteralPath '.').ProviderPath
    if ($currentRoot -ne $checkoutRoot -or (Convert-MountSource $gitRoot) -ne (Convert-MountSource $checkoutRoot)) {
        throw "対象 checkout の root から実行してください。対象: $checkoutRoot / 現在: $currentRoot / Git: $gitRoot"
    }
    $checkoutRoot
}

function Get-DevContainerWorkspace {
    param([string]$CheckoutRoot)

    $docker = (Get-Command docker.exe -CommandType Application | Select-Object -First 1).Source
    $composeJson = Invoke-CommandChecked 'docker compose ls' $docker @('compose', 'ls', '--format', 'json')
    $projects = ($composeJson -join "`n") | ConvertFrom-Json
    $projectNames = @($projects | ForEach-Object { $_.Name })
    $workspaceIds = Invoke-CommandChecked 'docker ps' $docker @(
        'ps', '--quiet', '--no-trunc', '--filter', 'label=com.docker.compose.service=workspace'
    )
    $matchingIds = @()
    $mountSources = @()
    $normalizedRoot = Convert-MountSource $checkoutRoot
    foreach ($id in $workspaceIds) {
        # 照合に必要な情報だけ取り出し、コンテナの環境変数などは取得しない。
        $template = '{"project":{{json (index .Config.Labels "com.docker.compose.project")}},"running":{{json .State.Running}},"mounts":{{json .Mounts}}}'
        # PowerShell 5.1 のネイティブ引数渡しでは、埋め込む二重引用符にエスケープが必要。
        if ($PSVersionTable.PSVersion.Major -lt 7 -or $PSNativeCommandArgumentPassing -eq 'Legacy') {
            $template = $template.Replace('"', '\"')
        }
        $inspection = Invoke-CommandChecked 'docker inspect' $docker @('inspect', '--format', $template, $id)
        $workspace = $inspection | ConvertFrom-Json
        if (-not $workspace.running -or $workspace.project -notin $projectNames) {
            continue
        }
        foreach ($mount in $workspace.mounts) {
            if ($mount.Type -ne 'bind' -or $mount.Destination -cne '/workspace') {
                continue
            }
            $mountSources += "$($workspace.project): $($mount.Source)"
            if ((Convert-MountSource $mount.Source) -eq $normalizedRoot) {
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

    [pscustomobject]@{ Docker = $docker; Id = $matchingIds[0] }
}
