param(
    [ValidateSet('Build', 'Test', 'Check', 'Fmt', 'Clippy', 'Run', 'Smoke', 'Package')]
    [string]$Action = 'Build',
    [ValidateSet('M0', 'M1')]
    [string]$Stage = 'M0'
)
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$sdkDir = Join-Path $projectRoot '.tools\oneui-sdk-input'
& (Join-Path $PSScriptRoot 'prepare-oneui-sdk.ps1')
$manifestHash = '2ebab370606a3eed582e23024eaf44f739065d093d277e5dd078eba2da2448b0'
$hasher = [Security.Cryptography.SHA256]::Create()
try {
    $manifestBytes = [IO.File]::ReadAllBytes((Join-Path $sdkDir 'sdk-manifest.json'))
    $actualHash = [BitConverter]::ToString($hasher.ComputeHash($manifestBytes)).Replace('-', '').ToLowerInvariant()
}
finally { $hasher.Dispose() }
if ($actualHash -ne $manifestHash) {
    throw 'OneUI SDK manifest differs from the M0 locked input.'
}
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    $candidate = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path -LiteralPath $candidate) { $cargo = Get-Item -LiteralPath $candidate }
}
if (-not $cargo) { throw 'Rust cargo not found. Install Rust MSVC and reopen the terminal.' }
$cargoExe = $cargo.Source
if (-not $cargoExe) { $cargoExe = $cargo.FullName }
$savedEnv = @{}
$envNames = @('ONEUI_SDK_DIR', 'ONEUI_SDK_MANIFEST_SHA256', 'PATH', 'LIB', 'CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER')
foreach ($envName in $envNames) { $savedEnv[$envName] = [Environment]::GetEnvironmentVariable($envName, 'Process') }
Push-Location $projectRoot
try {
    $env:ONEUI_SDK_DIR = $sdkDir
    $env:ONEUI_SDK_MANIFEST_SHA256 = $manifestHash
    $env:PATH = (Split-Path -Parent $cargoExe) + ';' + $env:PATH
    # rustc usually discovers MSVC. Fallback for this machine's D: BuildTools installation.
    $msvcRoot = 'D:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC'
    if (-not (Get-Command link.exe -ErrorAction SilentlyContinue) -and (Test-Path -LiteralPath $msvcRoot)) {
        $msvcVersion = Get-ChildItem -LiteralPath $msvcRoot -Directory | Sort-Object Name -Descending | Select-Object -First 1
        $kitRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Lib'
        $kitVersion = Get-ChildItem -LiteralPath $kitRoot -Directory | Sort-Object Name -Descending | Select-Object -First 1
        if (-not $msvcVersion -or -not $kitVersion) { throw 'MSVC/Windows SDK libraries not found.' }
        $linkBin = Join-Path $msvcVersion.FullName 'bin\Hostx64\x64'
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = Join-Path $linkBin 'link.exe'
        $env:PATH = $linkBin + ';' + $env:PATH
        $env:LIB = ((Join-Path $msvcVersion.FullName 'lib\x64'), (Join-Path $kitVersion.FullName 'um\x64'), (Join-Path $kitVersion.FullName 'ucrt\x64')) -join ';'
    }
    $cargoArgs = switch ($Action) {
        'Test' { @('test', '--package', 'win-cdrive-migrator') }
        'Check' { @('check', '--package', 'win-cdrive-migrator') }
        'Fmt' { @('fmt', '--package', 'win-cdrive-migrator', '--', '--check') }
        'Clippy' { @('clippy', '--package', 'win-cdrive-migrator', '--all-targets', '--no-deps', '--', '-D', 'warnings') }
        default { @('build', '--package', 'win-cdrive-migrator', '--release') }
    }
    if ($Stage -eq 'M1') {
        $selectedPackages = @('--package', 'cdrive-core', '--package', 'cdrive-cli', '--package', 'win-cdrive-migrator')
        $cargoArgs = switch ($Action) {
            'Test' { @('test') + $selectedPackages }
            'Check' { @('check') + $selectedPackages }
            'Fmt' { @('fmt') + $selectedPackages + @('--', '--check') }
            'Clippy' { @('clippy') + $selectedPackages + @('--all-targets', '--no-deps', '--', '-D', 'warnings') }
            default { @('build') + $selectedPackages + @('--release') }
        }
    }
    if ((Test-Path -LiteralPath 'Cargo.lock') -and $Action -notin @('Fmt', 'Clippy')) { $cargoArgs += '--locked' }
    & $cargoExe @cargoArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo failed: $LASTEXITCODE" }
    if ($Action -in @('Run', 'Smoke', 'Package')) {
        $exe = Join-Path $projectRoot 'target\release\cdrive-ui-lab.exe'
        if ($Stage -eq 'M1') { $exe = Join-Path $projectRoot 'target\release\win-cdrive-migrator.exe' }
        if ($Action -eq 'Run') { & $exe }
        elseif ($Action -eq 'Smoke') {
            if ($Stage -eq 'M1') { throw 'Use -Action Test for M1 contract checks; GUI is checked separately.' }
            New-Item -ItemType Directory -Path 'artifacts' -Force | Out-Null
            $process = Start-Process -FilePath $exe -ArgumentList @('--self-test', '--report', 'artifacts/m0-smoke.json') -RedirectStandardError 'artifacts/m0-smoke.stderr.log' -RedirectStandardOutput 'artifacts/m0-smoke.stdout.log' -PassThru -Wait
            if ($process.ExitCode -ne 0) {
                Get-Content -LiteralPath 'artifacts/m0-smoke.stderr.log'
                throw "M0 smoke failed: $($process.ExitCode)"
            }
            Get-Content -LiteralPath 'artifacts/m0-smoke.json'
        }
        else {
            $package = Join-Path $projectRoot 'artifacts\cdrive-ui-lab'
            if ($Stage -eq 'M1') {
                $metadata = (& $cargoExe metadata --no-deps --format-version 1 --locked | ConvertFrom-Json)
                if ($LASTEXITCODE -ne 0) { throw 'Cannot read package version.' }
                $version = ($metadata.packages | Where-Object { $_.name -eq 'win-cdrive-migrator' }).version
                if (-not $version -or $version -notmatch '^[0-9A-Za-z.+-]+$') { throw 'Invalid package version.' }
                $package = Join-Path $projectRoot ("artifacts\win-cdrive-migrator-$version-windows-x64")
            }
            if (Test-Path -LiteralPath $package) { Remove-Item -LiteralPath $package -Recurse -Force }
            New-Item -ItemType Directory -Path $package -Force | Out-Null
            Copy-Item -LiteralPath $exe -Destination $package
            if ($Stage -eq 'M1') { Copy-Item -LiteralPath (Join-Path $projectRoot 'target\release\cdrive-cli.exe') -Destination $package }
            Copy-Item -LiteralPath (Join-Path $sdkDir 'bin\oneui.dll') -Destination $package
            Copy-Item -LiteralPath (Join-Path $sdkDir 'licenses') -Destination $package -Recurse -Force
            $fonts = Join-Path $sdkDir 'bindings\rust\oneui\assets\fonts'
            Copy-Item -LiteralPath (Join-Path $fonts 'OFL.txt') -Destination (Join-Path $package 'licenses\NotoSansSC-OFL.txt')
            Copy-Item -LiteralPath (Join-Path $projectRoot 'LICENSE') -Destination (Join-Path $package 'LICENSE.txt')
            if ($Stage -eq 'M1') {
                $archive = $package + '.zip'
                if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }
                Compress-Archive -LiteralPath $package -DestinationPath $archive -Force
                Write-Output "Portable archive: $archive"
            }
            Write-Output "$Stage package: $package"
        }
    }
}
finally {
    foreach ($envName in $envNames) { [Environment]::SetEnvironmentVariable($envName, $savedEnv[$envName], 'Process') }
    Pop-Location
}
