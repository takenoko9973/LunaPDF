[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$checkoutRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).ProviderPath
$docsRoot = Join-Path $checkoutRoot 'docs'
$applicationPath = Join-Path $docsRoot 'specifications/application.md'
$documents = @(Get-Item -LiteralPath (Join-Path $checkoutRoot 'AGENTS.md'))
$documents += Get-ChildItem -LiteralPath $docsRoot -Filter '*.md' -File -Recurse

# フェンス内やコードスパン内の例は、Markdown のリンクとして扱わない。
$codePattern = '(?ms)^[ ]{0,3}(?<fence>`{3,}|~{3,})[^\r\n]*\r?\n.*?(?:^[ ]{0,3}\k<fence>[`~]*[ \t]*\r?$|\z)|(?<!`)(?<ticks>`+)(?!`).*?(?<!`)\k<ticks>(?!`)|<!--.*?-->'
$destinationPattern = '<(?<path>[^<>\r\n]*)>|(?<path>(?:\\[^\r\n]|[^\s()\\<>]|\((?<depth>)|\)(?<-depth>))*)(?(depth)(?!))'
$labelPattern = '\[(?:\\.|[^\[\]\\]|\[[^\[\]\r\n]*\])*\]'
$titlePattern = '(?:"(?:\\.|[^"\\])*"|''(?:\\.|[^''\\])*''|\((?:\\.|[^()\\])*\))'
$inlinePattern = '(?<!\\)' + $labelPattern + '\(\s*(?:' + $destinationPattern + ')(?:\s+' + $titlePattern + ')?\s*\)'
$referencePattern = '(?m)^[ ]{0,3}' + $labelPattern + ':[ \t]*(?:\r?\n[ \t]*)?(?:' + $destinationPattern + ')'
$linkPattern = $inlinePattern + '|' + $referencePattern

$issues = [System.Collections.Generic.List[string]]::new()
$linkCount = 0
foreach ($document in $documents) {
    $markdown = Get-Content -LiteralPath $document.FullName -Raw -Encoding UTF8
    $markdown = [regex]::Replace($markdown, $codePattern, { param($match) $match.Value -replace '[^\r\n]', ' ' })
    foreach ($link in [regex]::Matches($markdown, $linkPattern)) {
        $target = ($link.Groups['path'].Value -split '(?<!\\)#', 2)[0]
        if (-not $target -or $target -match '^(?:[a-z][a-z0-9+.-]*:|[/\\])') {
            continue
        }
        $linkCount++
        $target = $target -replace '\\([!-\/:-@\[-`{-~])', '$1'
        $target = [Uri]::UnescapeDataString($target)
        $targetPath = Join-Path $document.DirectoryName $target
        if (-not (Test-Path -LiteralPath $targetPath)) {
            $relativeDocument = $document.FullName.Substring($checkoutRoot.Length + 1)
            $issues.Add("$($relativeDocument): $($link.Groups['path'].Value)")
        }
    }
}

$testCount = 0
$testNamesByFile = @{}
$srcRoot = Join-Path $checkoutRoot 'src'
# コメントや文字列に書かれたコード例を宣言に含めない。
$testPattern = @'
(?msx)
    //[^\r\n]*
  | /\*(?:[^*/]+|/(?!\*)|\*(?!/)|/\*(?<block>)|\*/(?<-block>))*(?(block)(?!))\*/
  | \b(?:br|cr|r)(?<hash>\#*)".*?"\k<hash>
  | "(?:\\.|[^"\\])*"
  | '(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\r\n])'
  | ^[ \t]*\#\[\s*test\s*\]\s*(?:\#\[[^\r\n]*\]\s*|//[^\r\n]*\s*)*
    (?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(?<name>\w+)\s*\(
'@
$declarationPattern = '\[(?<file>src/[^\]]+\.rs)\]\((?<target>[^)]+)\)\s*の\s*(?<names>.+?)(?=、\[|$)'
$declarationCount = 0
foreach ($line in Get-Content -LiteralPath $applicationPath -Encoding UTF8) {
    if ($line -cnotmatch '^既存テスト宣言[：:]\s*(?<declarations>[^。]+)') {
        continue
    }
    $declarationCount++
    $declarations = $Matches.declarations
    $groups = [regex]::Matches($declarations, $declarationPattern)
    if (($groups.Value -join '、') -cne $declarations) {
        $issues.Add("application.md: $declarations")
        continue
    }
    foreach ($group in $groups) {
        $source = $group.Groups['file'].Value
        $sourcePath = [IO.Path]::GetFullPath((Join-Path $checkoutRoot $source))
        $linkedPath = [IO.Path]::GetFullPath((Join-Path (Split-Path -Parent $applicationPath) $group.Groups['target'].Value))
        if (-not $sourcePath.StartsWith($srcRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or $linkedPath -ne $sourcePath) {
            $issues.Add("application.md: $($group.Value)")
            continue
        }
        if (-not $testNamesByFile.ContainsKey($sourcePath)) {
            $testNamesByFile[$sourcePath] = @()
            if (Test-Path -LiteralPath $sourcePath -PathType Leaf) {
                $rust = Get-Content -LiteralPath $sourcePath -Raw -Encoding UTF8
                $testNamesByFile[$sourcePath] = @(
                    foreach ($test in [regex]::Matches($rust, $testPattern)) {
                        if ($test.Groups['name'].Success) {
                            $test.Groups['name'].Value
                        }
                    }
                )
            }
        }
        foreach ($entry in ($group.Groups['names'].Value -split '、')) {
            $name = $entry.Trim().Trim('`')
            $testCount++
            if ($name -cnotin $testNamesByFile[$sourcePath]) {
                $issues.Add("$($source): $name")
            }
        }
    }
}
if ($declarationCount -eq 0) {
    $issues.Add('application.md: 既存テスト宣言が見つかりません。')
}

if ($issues.Count) {
    $issues | ForEach-Object { [Console]::Error.WriteLine($_) }
    exit 1
}
Write-Output "OK: links=$linkCount tests=$testCount"
