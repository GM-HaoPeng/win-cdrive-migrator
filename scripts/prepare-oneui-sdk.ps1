param()
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$archivePath = Join-Path $projectRoot 'oneui-0.1.0-preview.7-windows-modern-x86_64-shared.zip'
$destination = [IO.Path]::GetFullPath((Join-Path $projectRoot '.tools\oneui-sdk-input'))
$expectedManifest = '2ebab370606a3eed582e23024eaf44f739065d093d277e5dd078eba2da2448b0'
function Get-BytesHash([byte[]]$Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($sha.ComputeHash($Bytes)).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
}
function Read-ZipBytes($Entry) {
    if (-not $Entry) { throw 'Required SDK archive entry missing.' }
    $stream = $Entry.Open()
    $memory = New-Object IO.MemoryStream
    try { $stream.CopyTo($memory); return ,$memory.ToArray() }
    finally { $stream.Dispose(); $memory.Dispose() }
}
function Write-VerifiedInput([string]$RelativePath, [byte[]]$Bytes, [string]$Hash) {
    if ((Get-BytesHash $Bytes) -ne $Hash) { throw "SDK archive hash mismatch: $RelativePath" }
    $target = [IO.Path]::GetFullPath((Join-Path $destination $RelativePath))
    if (-not $target.StartsWith($destination + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'SDK archive path escapes destination.' }
    $parent = Split-Path -Parent $target
    $ancestor = $parent
    while ($ancestor -and $ancestor.Length -ge $projectRoot.Length) {
        if ((Test-Path -LiteralPath $ancestor) -and ((Get-Item -LiteralPath $ancestor -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "SDK input parent is a reparse point: $ancestor" }
        $ancestor = Split-Path -Parent $ancestor
    }
    if (Test-Path -LiteralPath $target) {
        $item = Get-Item -LiteralPath $target -Force
        if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or (Get-BytesHash ([IO.File]::ReadAllBytes($target))) -ne $Hash) { throw "Existing SDK input differs; preserved for inspection: $target" }
        return
    }
    [IO.Directory]::CreateDirectory($parent) | Out-Null
    $temporary = $target + '.' + [guid]::NewGuid().ToString('N') + '.tmp'
    [IO.File]::WriteAllBytes($temporary, $Bytes)
    [IO.File]::Move($temporary, $target)
}
$existingManifest = Join-Path $destination 'sdk-manifest.json'
if (Test-Path -LiteralPath $existingManifest) {
    $existingBytes = [IO.File]::ReadAllBytes($existingManifest)
    if ((Get-BytesHash $existingBytes) -ne $expectedManifest) { throw 'Existing SDK input manifest differs; preserved for inspection.' }
    $existing = [Text.Encoding]::UTF8.GetString($existingBytes) | ConvertFrom-Json
    foreach ($entry in $existing.files) {
        $target = [IO.Path]::GetFullPath((Join-Path $destination $entry.path))
        if (-not $target.StartsWith($destination + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'SDK manifest path escapes destination.' }
        $item = Get-Item -LiteralPath $target -Force
        if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $item.Length -ne $entry.size -or (Get-BytesHash ([IO.File]::ReadAllBytes($target))) -ne $entry.sha256) { throw "SDK input differs; preserved for inspection: $target" }
    }
    Write-Output "Verified SDK input: $destination ($($existing.files.Count) files)"
    return
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [IO.Compression.ZipFile]::OpenRead($archivePath)
try {
    $manifestBytes = Read-ZipBytes ($archive.GetEntry('sdk-manifest.json'))
    if ((Get-BytesHash $manifestBytes) -ne $expectedManifest) { throw 'SDK archive manifest differs from locked input.' }
    $manifest = [Text.Encoding]::UTF8.GetString($manifestBytes) | ConvertFrom-Json
    foreach ($entry in $manifest.files) {
        $bytes = Read-ZipBytes ($archive.GetEntry($entry.path))
        if ($bytes.Length -ne $entry.size) { throw "SDK archive size mismatch: $($entry.path)" }
        Write-VerifiedInput $entry.path $bytes $entry.sha256
    }
    Write-VerifiedInput 'sdk-manifest.json' $manifestBytes $expectedManifest
    Write-Output "Prepared SDK input: $destination ($($manifest.files.Count) verified files)"
}
finally { $archive.Dispose() }
