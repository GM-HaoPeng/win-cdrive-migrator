param(
    [ValidateSet('Build', 'Test', 'Check', 'Fmt', 'Clippy', 'Run', 'Package')]
    [string]$Action = 'Build'
)
$ErrorActionPreference = 'Stop'
& (Join-Path $PSScriptRoot 'build-m0.ps1') -Action $Action -Stage M1
