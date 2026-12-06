[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('\A(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\z')]
    [string]$Version,
    [switch]$DryRun,
    [switch]$Commit,
    [switch]$Tag
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'verification-environment.ps1')

try {
    if ($Tag -and -not $Commit) {
        throw '-Tag には -Commit が必要です。'
    }

    $git = (Get-Command git.exe -CommandType Application | Select-Object -First 1).Source
    $checkoutRoot = Get-CheckoutRoot $git
    $manifestPath = Join-Path $checkoutRoot 'Cargo.toml'
    $lockPath = Join-Path $checkoutRoot 'Cargo.lock'
    $manifestBytes = [IO.File]::ReadAllBytes($manifestPath)
    $manifest = [Text.Encoding]::UTF8.GetString($manifestBytes)
    $package = [regex]::Match($manifest, '(?ms)^\[package\][ \t]*\r?$.*?(?=^\[|\z)')
    $versionPattern = '(?m)^[ \t]*version[ \t]*=[ \t]*"(?<version>[0-9]+\.[0-9]+\.[0-9]+)"[ \t]*\r?$'
    $versions = [regex]::Matches($package.Value, $versionPattern)
    if ($versions.Count -ne 1) {
        throw 'Cargo.toml の [package].version を一意に特定できません。'
    }
    $current = $versions[0].Groups['version']
    $tagName = "v$Version"
    $existingTag = Invoke-CommandChecked 'git tag --list' $git @('tag', '--list', $tagName)
    if ($DryRun) {
        Write-Output "現在のバージョン: $($current.Value) / 指定: $Version"
        if ($existingTag) {
            Write-Output "ローカルタグ $tagName は作成済みです。"
        } else {
            Write-Output "ローカルタグ $tagName は存在しません。"
        }
    }
    if ($existingTag) {
        throw "$tagName は作成済みです。"
    }
    if ($Version -ceq $current.Value) {
        throw "$Version は現在のバージョンと同じです。"
    }
    if ($Commit) {
        $changes = Invoke-CommandChecked 'git status' $git @('--no-optional-locks', 'status', '--porcelain=v1', '--untracked-files=all')
        if ($changes) {
            throw '-Commit を指定する場合は、作業ツリーをクリーンにしてください。'
        }
    }

    $message = "chore: バージョンを${Version}に更新"
    if ($DryRun) {
        Write-Output '予定: Cargo.toml を更新し、照合済みの Dev Container で Cargo.lock を更新します。'
        Write-Output '予定: scripts/verify.ps1 -Profile fast を実行します。'
        if ($Commit) {
            Write-Output "予定: $message"
        }
        if ($Tag) {
            Write-Output "予定: 注釈付きタグ $tagName を作成します。"
        }
        exit 0
    }

    $workspace = Get-DevContainerWorkspace $checkoutRoot
    $lockBytes = [IO.File]::ReadAllBytes($lockPath)
    $versionStart = $package.Index + $current.Index
    $updatedManifest = $manifest.Remove($versionStart, $current.Length).Insert($versionStart, $Version)

    try {
        [IO.File]::WriteAllBytes($manifestPath, [Text.Encoding]::UTF8.GetBytes($updatedManifest))
        $null = Invoke-CommandChecked 'cargo update -p lunapdf --offline' $workspace.Docker @(
            'exec', '--workdir', '/workspace', $workspace.Id, 'cargo', 'update', '-p', 'lunapdf', '--offline'
        )
        & (Join-Path $PSScriptRoot 'verify.ps1') -Profile fast
        if ($LASTEXITCODE -ne 0) {
            throw "verify.ps1 -Profile fast に失敗しました (exit $LASTEXITCODE)。"
        }
    } catch {
        [IO.File]::WriteAllBytes($manifestPath, $manifestBytes)
        [IO.File]::WriteAllBytes($lockPath, $lockBytes)
        throw
    }

    if ($Commit) {
        Invoke-CommandChecked 'git commit' $git @('commit', '--only', '-m', $message, '--', 'Cargo.toml', 'Cargo.lock')
    }
    if ($Tag) {
        Invoke-CommandChecked 'git tag' $git @('tag', '-a', $tagName, '-m', $tagName)
    }
    Write-Output "OK: $($current.Value) -> $Version"
} catch {
    [Console]::Error.WriteLine("FAIL: $($_.Exception.Message)")
    exit 1
}
