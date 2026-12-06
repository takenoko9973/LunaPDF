[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$checkoutRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).ProviderPath
$layerNames = @('domain', 'render', 'pdf', 'persistence', 'platform', 'ui', 'app')

# コメント・リテラルを空白に置き換え、検査結果を元の行番号に対応させる。
$nonCodePattern = @'
(?sx)
    //[^\r\n]*
  | /\*(?:[^*/]+|/(?!\*)|\*(?!/)|/\*(?<block>)|\*/(?<-block>))*(?(block)(?!))\*/
  | \b(?:br|cr|r)(?<hash>\#*)".*?"\k<hash>
  | "(?:\\.|[^"\\])*"
  | '(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\r\n])'
'@
$testPattern = '(?m)^[ \t]*#\[\s*test\s*\]'
$uiCrates = 'eframe|egui'
$domainCrates = "$uiCrates|serde_json|tempfile"
$forbiddenUiModules = 'app|pdf|persistence|platform'
$forbiddenPaths = @{
    domain = @{ std = 'fs'; crate = "ui|$forbiddenUiModules" }
    ui = @{ crate = $forbiddenUiModules }
}
$forbiddenCrates = @{ domain = $domainCrates; render = $uiCrates }
$groupItems = '(?:[^{}]|\{(?<depth>)|\}(?<-depth>))*(?(depth)(?!))'
$issues = [System.Collections.Generic.List[string]]::new()
$summary = foreach ($layer in $layerNames) {
    $files = @(Get-ChildItem -LiteralPath (Join-Path $checkoutRoot "src/$layer") -Filter '*.rs' -File -Recurse)
    if ($layer -eq 'app') {
        $files += Get-Item -LiteralPath (Join-Path $checkoutRoot 'src/app.rs')
    }

    $lines = 0
    $tests = 0
    foreach ($file in $files) {
        $rust = [IO.File]::ReadAllText($file.FullName)
        $lines += [regex]::Matches($rust, '[^\r\n]*(?:\r\n|\n|\r)|[^\r\n]+$').Count
        $code = [regex]::Replace($rust, $nonCodePattern, { param($match) $match.Value -replace '[^\r\n]', ' ' })
        $tests += [regex]::Matches($code, $testPattern).Count

        $violations = @()
        $importGroups = @{}
        if ($forbiddenCrates.ContainsKey($layer)) {
            $crateNames = $forbiddenCrates[$layer]
            $cratePattern = "\b(?:$crateNames)\b(?=\s*::)|\b(?:use|extern\s+crate)\s+(?:::)?\s*(?:r#)?(?:$crateNames)\b"
            $violations += [regex]::Matches($code, $cratePattern)
            $importGroups['\buse\s+'] = $crateNames
        }
        if ($forbiddenPaths.ContainsKey($layer)) {
            foreach ($path in $forbiddenPaths[$layer].GetEnumerator()) {
                $prefix = "\b$($path.Key)\s*::\s*"
                $modules = $path.Value
                $violations += [regex]::Matches($code, "$prefix(?:r#)?(?:$modules)\b")
                $importGroups[$prefix] = $modules
            }
        }
        # グループ import は入れ子を飛ばし、対象のルート直下の項目を調べる。
        foreach ($import in $importGroups.GetEnumerator()) {
            $groups = [regex]::Matches($code, "$($import.Key)\{(?<items>$groupItems)\}")
            foreach ($group in $groups) {
                $items = $group.Groups['items']
                $itemPattern = "\G\s*(?:(?:::)?\s*(?:r#)?(?<module>$($import.Value))\b)?(?:[^,{}]|\{$groupItems\})*(?:,|$)"
                foreach ($item in [regex]::Matches($items.Value, $itemPattern)) {
                    if ($item.Groups['module'].Success) {
                        $violations += [pscustomobject]@{ Index = $items.Index + $item.Groups['module'].Index }
                    }
                }
            }
        }

        if (-not $violations.Count) {
            continue
        }
        $relativeFile = $file.FullName.Substring($checkoutRoot.Length + 1)
        $sourceLines = $rust -split '\r\n|\n|\r'
        $lineNumbers = foreach ($violation in $violations) {
            1 + [regex]::Matches($code.Substring(0, $violation.Index), '\r\n|\n|\r').Count
        }
        foreach ($lineNumber in ($lineNumbers | Sort-Object -Unique)) {
            $issues.Add("$($relativeFile):$($lineNumber): $($sourceLines[$lineNumber - 1].Trim())")
        }
    }
    '{0,-11} files={1,2} lines={2,5} tests={3,3}' -f $layer, $files.Count, $lines, $tests
}
$summary | Write-Output
if ($issues.Count) {
    $issues | ForEach-Object { [Console]::Error.WriteLine($_) }
    exit 1
}
