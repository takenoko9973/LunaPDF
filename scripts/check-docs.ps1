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
$rustNonCodePattern = @'
(?msx)
    //[^\r\n]*
  | /\*(?:[^*/]+|/(?!\*)|\*(?!/)|/\*(?<block>)|\*/(?<-block>))*(?(block)(?!))\*/
  | \b(?:br|cr|r)(?<hash>\#*)".*?"\k<hash>
  | "(?:\\.|[^"\\])*"
  | '(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\r\n])'
'@

$rustCodeByFile = @{}
function Get-RustCode {
    param([string]$SourcePath)

    if (-not $rustCodeByFile.ContainsKey($SourcePath)) {
        $rust = [IO.File]::ReadAllText($SourcePath)
        $rustCodeByFile[$SourcePath] = [regex]::Replace($rust, $rustNonCodePattern, {
            param($match)
            $match.Value -replace '[^\r\n]', ' '
        })
    }
    $rustCodeByFile[$SourcePath]
}

$testPattern = @'
(?msx)
    ^[ \t]*\#\[\s*test\s*\]\s*(?:\#\[[^\r\n]*\]\s*)*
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
                $rust = Get-RustCode $sourcePath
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

# 確認箇所には実装の説明も含まれるため、識別子だけの項目を検査する。
$identifier = '[A-Za-z_][A-Za-z0-9_]*'
$symbolPattern = "^(?<name>$identifier)(?:::(?<method>$identifier))?$"
$locationPattern = '^\[(?<file>src/[^\]]+\.rs)\]\((?<target>[^)]+)\)(?:\s+の\s*(?<names>.*))?$'
$braceBody = '(?:[^{}]|\{(?<brace>)|\}(?<-brace>))*(?(brace)(?!))'
$bodyItemPattern = "\bfn\s+(?<method>$identifier)\b|\{$braceBody\}"

function Test-RustSymbol {
    param([string]$Code, [string]$Name, [string]$Method)

    if (-not $Method) {
        return $Code -cmatch "\b(?:fn|struct|enum|union|type|trait|const|static(?:\s+mut)?|mod)\s+(?:r#)?$Name\b"
    }

    # 型自身の impl の直下にあるメソッドを確認し、別の impl やメソッド本体を除外する。
    $implPattern = "\bimpl\s+$Name\s*\{(?<body>$braceBody)\}"
    foreach ($impl in [regex]::Matches($Code, $implPattern)) {
        foreach ($item in [regex]::Matches($impl.Groups['body'].Value, $bodyItemPattern)) {
            if ($item.Groups['method'].Value -ceq $Method) {
                return $true
            }
        }
    }
    return $false
}

$symbolCount = 0
$locationDocuments = @($applicationPath, (Join-Path $docsRoot 'specifications/keyboard-navigation.md'))
foreach ($documentPath in $locationDocuments) {
    $documentName = Split-Path -Leaf $documentPath
    $countBefore = $symbolCount
    $lineNumber = 0
    foreach ($line in Get-Content -LiteralPath $documentPath -Encoding UTF8) {
        $lineNumber++
        if ($line -cnotmatch '^(?:現行実装の)?確認箇所[：:]\s*(?<locations>[^。]+)') {
            continue
        }
        $locations = $Matches.locations
        foreach ($location in ($locations -split '、(?=\[)')) {
            if ($location -cnotmatch $locationPattern) {
                continue
            }
            $source = $Matches.file
            $entries = $Matches.names
            $sourcePath = [IO.Path]::GetFullPath((Join-Path (Split-Path -Parent $documentPath) $Matches.target))
            $labeledPath = [IO.Path]::GetFullPath((Join-Path $checkoutRoot $source))
            if (-not $sourcePath.StartsWith($srcRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -or
                $sourcePath -ne $labeledPath -or -not (Test-Path -LiteralPath $sourcePath -PathType Leaf)) {
                $issues.Add("$($documentName):$($lineNumber): $location")
                continue
            }
            foreach ($entry in ($entries -split '、')) {
                $symbol = $entry.Trim().Trim('`')
                if ($symbol -cnotmatch $symbolPattern) {
                    continue
                }
                $symbolCount++
                if (-not (Test-RustSymbol (Get-RustCode $sourcePath) $Matches.name $Matches.method)) {
                    $issues.Add("$($documentName):$($lineNumber): $source に $symbol の定義がありません。")
                }
            }
        }
    }
    if ($symbolCount -eq $countBefore) {
        $issues.Add("$($documentName): 確認箇所のシンボルが見つかりません。")
    }
}

if ($issues.Count) {
    $issues | ForEach-Object { [Console]::Error.WriteLine($_) }
    exit 1
}
Write-Output "OK: links=$linkCount tests=$testCount symbols=$symbolCount"
