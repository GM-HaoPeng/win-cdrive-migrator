# Invoke with Windows PowerShell 5.1. Only extracted ledger functions run, against new fixtures.
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -ne 5 -or $PSVersionTable.PSVersion.Minor -ne 1) { throw 'Use Windows PowerShell 5.1 for BAT compatibility.' }
$projectRoot = Split-Path -Parent $PSScriptRoot
$fixture = Join-Path $projectRoot ('artifacts\compat-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $fixture | Out-Null
$cli = Join-Path $projectRoot 'target\release\cdrive-cli.exe'
$sources = @(
    @{ File = '1_C盘大户智能迁移工具.bat'; Hash = 'ca893dfc67df7b371821d50dfae327b43d69ce1bce4502d50d8d1a987e63ad92' },
    @{ File = '2_C盘映射逆向还原工具.bat'; Hash = '8fd04fe8c51b54ace49d4d943d82db32e198e8f56362e204bc0cd791ed207f1e' }
)
$passed = 0
foreach ($source in $sources) {
    $bat = Join-Path $projectRoot $source.File
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $actual = [BitConverter]::ToString($sha.ComputeHash([IO.File]::ReadAllBytes($bat))).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
    if ($actual -ne $source.Hash) { throw 'BAT baseline changed.' }
    $text = [IO.File]::ReadAllText($bat, [Text.Encoding]::UTF8)
    $marker = '###__PS_BEGIN__###'
    $ps = $text.Substring($text.IndexOf($marker) + $marker.Length)
    $parseErrors = $null
    $tokens = $null
    $ast = [Management.Automation.Language.Parser]::ParseInput($ps, [ref]$tokens, [ref]$parseErrors)
    if ($parseErrors.Count) { throw 'BAT PowerShell section did not parse.' }
    foreach ($name in @('Get-MigrationManifest', 'Save-MigrationManifest')) {
        $definition = $ast.FindAll({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name }, $true)
        if (@($definition).Count -ne 1) { throw ('Missing ledger function: ' + $name) }
        . ([scriptblock]::Create($definition[0].Extent.Text))
    }
    $script:ManifestCorrupt = $false
    $script:ManifestCorruptSaved = $false
    $ManifestPath = Join-Path $fixture ('ledger-' + $passed + '.json')
    & $cli fixture-empty $ManifestPath
    if ($LASTEXITCODE -ne 0) { throw 'Rust empty fixture failed.' }
    if (@(Get-MigrationManifest).Count -ne 0) { throw 'Empty array became nested or null placeholder.' }
    $record = [pscustomobject]@{ Name = 'App'; Tag = 'AppData\Local'; SrcPath = 'C:\Users\Test\AppData\Local\App'; DstPath = 'D:\CDriveMigrated\Local\App'; BackupState = 'kept'; VerifyState = 'full'; SizeGB = 0; Files = 1; Bytes = 7; Links = 0; Future = 'retained' }
    $records = New-Object 'System.Collections.Generic.List[object]'
    foreach ($existing in @(Get-MigrationManifest)) { $records.Add($existing) }
    $records.Add($record)
    $saved = Save-MigrationManifest $records
    if (-not $saved -and $source.File.StartsWith('1_')) { throw 'BAT save failed.' }
    $rust = & $cli manifest-check $ManifestPath
    if ($LASTEXITCODE -ne 0) { throw 'Rust could not read PS 5.1 saved ledger.' }
    if (-not (($rust -join "`n").TrimStart().StartsWith('['))) { throw 'Rust output is not a flat top-level array.' }
    $parsed = ($rust -join "`n") | ConvertFrom-Json
    if (@($parsed).Count -ne 1 -or $parsed.Name -ne 'App' -or $parsed.Future -ne 'retained') { throw 'PS/Rust round trip mismatch.' }
    Save-MigrationManifest @() | Out-Null
    if (Test-Path -LiteralPath $ManifestPath) { throw 'Legacy empty ledger was not deleted.' }
    $empty = & $cli manifest-check $ManifestPath
    if ($LASTEXITCODE -ne 0 -or ($empty -join '').Trim() -ne '[]') { throw 'Rust did not accept a missing ledger.' }
    $passed++
}
[pscustomobject]@{ ps = $PSVersionTable.PSVersion.ToString(); baselines = $passed; empty_array_roundtrip = 'passed'; deleted_manifest = 'passed'; original_bats_executed = $false; fixture = $fixture } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $projectRoot 'artifacts\m1-compat.json') -Encoding UTF8
Get-Content -LiteralPath (Join-Path $projectRoot 'artifacts\m1-compat.json')
