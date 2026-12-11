@echo off
chcp 65001 >nul
setlocal
net session >nul 2>&1
if %errorlevel% neq 0 (
    echo [错误] 请右键点击此脚本，选择【以管理员身份运行】！
    echo.
    pause
    exit /b 1
)
set "SCRIPT_SELF=%~f0"
powershell -NoProfile -ExecutionPolicy Bypass -Command "$s = [System.IO.File]::ReadAllText($env:SCRIPT_SELF, [System.Text.Encoding]::UTF8); $m = '###__' + 'PS_BEGIN__###'; $i = $s.IndexOf($m); & ([scriptblock]::Create($s.Substring($i + $m.Length)))"
set "EXIT_CODE=%errorlevel%"
if %EXIT_CODE% neq 0 pause
exit /b %EXIT_CODE%
###__PS_BEGIN__###
# ============================================================================
# C盘用户目录映射逆向还原工具 v8 (校验加固版)
# v8 相对 v7 的改进：
#   1. 修复 PS 5.1 下账本 >= 2 条记录时列表合并、记录无法移除的严重问题
#   2. 还原前校验 C 盘联接的实际指向与账本一致，不一致直接中止，杜绝误删
#   3. 复制回 C 盘后按 目录数 / 文件数 / 字节数 / 链接数 校验，一致才切换
#   4. 原子切换失败时校验"重新挂回联接"结果，失败则保留临时目录并给出人工处理指引
#   5. 目标盘数据丢失时，若 C 盘仍有 v8 迁移备份，可直接用备份恢复
#   6. npm/pnpm 旧版配置兼容：只重置真正指向被删除目录的配置项 (cache / store-dir / cache-dir)
#   7. 启动时确认目标用户；每次复制写入详细 robocopy 日志
# ============================================================================

[Console]::InputEncoding  = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'

$TargetRootName   = 'CDriveMigrated'
$ManifestPath     = Join-Path $env:USERPROFILE '.cdrive_migration_manifest.json'
$LogDir           = Join-Path $env:USERPROFILE '.cdrive_migration_logs'
$StageSuffix      = '.__restoring_tmp'
$RestoreSrcSuffix = '.__restoring_src'

# 以下环境变量仅供自检测试使用，正常运行时不会设置
if ($env:CDM_MANIFEST) { $ManifestPath = $env:CDM_MANIFEST }
if ($env:CDM_LOG_DIR)  { $LogDir = $env:CDM_LOG_DIR }

$ProcessMap = @{
    'JetBrains'  = @('jetbrains-toolbox', 'idea64', 'pycharm64', 'webstorm64', 'datagrip64', 'goland64', 'clion64', 'rider64', 'fsnotifier', 'jcef_helper')
    'Tencent'    = @('WeChat', 'Weixin', 'WXWork', 'QQ')
    'QQEX'       = @('QQ')
    'QQ'         = @('QQ')
    'Google'     = @('chrome', 'GoogleUpdate', 'GoogleCrashHandler', 'GoogleCrashHandler64')
    'apifox'     = @('Apifox')
    'Reqable'    = @('reqable')
    'HBuilder X' = @('HBuilderX')
    'eM Client'  = @('MailClient')
    'Code'       = @('Code')
    'npm-cache'  = @('node')
    'pnpm-cache' = @('node')
    'pnpm'       = @('node')
}

# ============================================================================
# 路径与联接辅助函数
# ============================================================================
function ConvertTo-NormalPath ([string]$p) {
    if ([string]::IsNullOrWhiteSpace($p)) { return '' }
    $p = $p.Trim()
    if ($p.StartsWith('\\?\') -or $p.StartsWith('\??\')) { $p = $p.Substring(4) }
    return $p.TrimEnd('\')
}

function Test-SamePath ([string]$a, [string]$b) {
    $na = ConvertTo-NormalPath $a
    $nb = ConvertTo-NormalPath $b
    if (-not $na -or -not $nb) { return $false }
    return [string]::Equals($na, $nb, [StringComparison]::OrdinalIgnoreCase)
}

function Test-PathUnder ([string]$child, [string]$parent) {
    $c = ConvertTo-NormalPath $child
    $p = ConvertTo-NormalPath $parent
    if (-not $c -or -not $p) { return $false }
    if ([string]::Equals($c, $p, [StringComparison]::OrdinalIgnoreCase)) { return $true }
    return $c.StartsWith($p + '\', [StringComparison]::OrdinalIgnoreCase)
}

function ConvertTo-LongPath ([string]$p) {
    $n = ConvertTo-NormalPath $p
    if (-not $n) { return '' }
    if ($n.StartsWith('\\')) { return '\\?\UNC\' + $n.Substring(2) }
    if ($n -match '^[A-Za-z]:') { return '\\?\' + $n }
    return $n
}

function Test-PathEntry ([string]$p) {
    $lp = ConvertTo-LongPath $p
    if (-not $lp) { return $false }
    try { [void][System.IO.File]::GetAttributes($lp); return $true } catch { return $false }
}

function Test-IsReparsePoint ([string]$p) {
    $lp = ConvertTo-LongPath $p
    if (-not $lp) { return $false }
    try { return [bool]([System.IO.File]::GetAttributes($lp) -band [System.IO.FileAttributes]::ReparsePoint) } catch { return $false }
}

function Get-JunctionTarget ([string]$p) {
    if (-not (Test-IsReparsePoint $p)) { return $null }
    $it = Get-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue
    if (-not $it) { return '' }
    $t = @($it.Target) | Where-Object { $_ } | Select-Object -First 1
    return (ConvertTo-NormalPath ([string]$t))
}

function Remove-JunctionOnly ([string]$p) {
    if (-not (Test-PathEntry $p)) { return $true }
    if (-not (Test-IsReparsePoint $p)) { return $false }
    try { [System.IO.Directory]::Delete((ConvertTo-LongPath $p), $false) } catch {}
    return (-not (Test-PathEntry $p))
}

# 安全递归删除实体目录：纯 .NET 后序遍历 + \\?\ 长路径，不走 Remove-Item -Recurse 也不经 cmd /c
# 遇到内部联接/符号链接只删链接本身，绝不穿透删除链接指向的目标数据
function Remove-DirectoryForce ([string]$p) {
    if (-not (Test-PathEntry $p)) { return $true }
    if (Test-IsReparsePoint $p) { return (Remove-JunctionOnly $p) }
    $lpRoot = ConvertTo-LongPath $p
    $walk = New-Object 'System.Collections.Generic.Stack[string]'
    $dirsToDel = New-Object 'System.Collections.Generic.Stack[string]'
    $walk.Push($lpRoot)
    $dirsToDel.Push($lpRoot)
    while ($walk.Count -gt 0) {
        $cur = $walk.Pop()
        try {
            $di = [System.IO.DirectoryInfo]::new($cur)
            foreach ($f in $di.EnumerateFiles()) {
                try {
                    if (-not ($f.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
                        if ($f.Attributes -band ([System.IO.FileAttributes]::ReadOnly -bor [System.IO.FileAttributes]::System -bor [System.IO.FileAttributes]::Hidden)) {
                            [System.IO.File]::SetAttributes($f.FullName, [System.IO.FileAttributes]::Normal)
                        }
                    }
                    [System.IO.File]::Delete($f.FullName)
                } catch {}
            }
            foreach ($sub in $di.EnumerateDirectories()) {
                try {
                    if ($sub.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
                        [System.IO.Directory]::Delete($sub.FullName, $false)
                    } else {
                        $walk.Push($sub.FullName)
                        $dirsToDel.Push($sub.FullName)
                    }
                } catch {}
            }
        } catch {}
    }
    while ($dirsToDel.Count -gt 0) {
        $d = $dirsToDel.Pop()
        try {
            $attr = [System.IO.File]::GetAttributes($d)
            if ($attr -band [System.IO.FileAttributes]::ReadOnly) {
                [System.IO.File]::SetAttributes($d, ($attr -band (-bnot [System.IO.FileAttributes]::ReadOnly)))
            }
            [System.IO.Directory]::Delete($d, $false)
        } catch {}
    }
    return (-not (Test-PathEntry $p))
}

function Remove-EmptyDirectory ([string]$p) {
    if ((Test-PathEntry $p) -and -not (Test-IsReparsePoint $p) -and (@(Get-ChildItem -LiteralPath $p -Force -ErrorAction SilentlyContinue).Count -eq 0)) {
        try { [System.IO.Directory]::Delete((ConvertTo-LongPath $p), $false) } catch {}
    }
}

# ============================================================================
# 内嵌 C# 高速扫描引擎 (Win32 FindFirstFileExW + LARGE_FETCH + \\?\ 长路径)
# 一次编译，同时提供目录四项统计与 AF_UNIX 套接字 (0x80000023) 探测，比纯 PS 快 10~20 倍
# ============================================================================
if (-not ('CdmFastScanner' -as [type])) {
    Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

public class CdmScanResult {
    public long Dirs;
    public long Files;
    public long Bytes;
    public long Links;
    public long Errors;
}

public static class CdmFastScanner {
    private const uint FILE_ATTRIBUTE_DIRECTORY     = 0x10u;
    private const uint FILE_ATTRIBUTE_REPARSE_POINT = 0x400u;
    private const uint IO_REPARSE_TAG_AF_UNIX       = 0x80000023u;
    private const int  FIND_FIRST_EX_LARGE_FETCH    = 2;

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct WIN32_FIND_DATAW {
        public uint dwFileAttributes;
        public uint ftCreationTimeLow, ftCreationTimeHigh;
        public uint ftLastAccessTimeLow, ftLastAccessTimeHigh;
        public uint ftLastWriteTimeLow, ftLastWriteTimeHigh;
        public uint nFileSizeHigh, nFileSizeLow;
        public uint dwReserved0, dwReserved1;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string cFileName;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 14)]  public string cAlternateFileName;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr FindFirstFileExW(
        string lpFileName, int fInfoLevelId, out WIN32_FIND_DATAW lpFindFileData,
        int fSearchOp, IntPtr lpSearchFilter, int dwAdditionalFlags);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool FindNextFileW(IntPtr hFindFile, out WIN32_FIND_DATAW lpFindFileData);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool FindClose(IntPtr hFindFile);

    public static CdmScanResult GetStats(string lpRoot) {
        var r = new CdmScanResult();
        var stack = new Stack<string>();
        stack.Push(lpRoot);
        var invalid = new IntPtr(-1);
        WIN32_FIND_DATAW data;
        while (stack.Count > 0) {
            string cur = stack.Pop();
            IntPtr h = FindFirstFileExW(cur + "\\*", 1, out data, 0, IntPtr.Zero, FIND_FIRST_EX_LARGE_FETCH);
            if (h == invalid) {
                int err = Marshal.GetLastWin32Error();
                if (err != 2 && err != 18) r.Errors++;
                continue;
            }
            try {
                do {
                    string name = data.cFileName;
                    if (name == "." || name == "..") continue;
                    bool isDir = (data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
                    bool isReparse = (data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
                    if (isDir) {
                        if (isReparse) r.Links++;
                        else { r.Dirs++; stack.Push(cur + "\\" + name); }
                    } else {
                        if (isReparse) r.Links++;
                        else {
                            r.Files++;
                            r.Bytes += (((long)data.nFileSizeHigh) << 32) | data.nFileSizeLow;
                        }
                    }
                } while (FindNextFileW(h, out data));
            } finally {
                FindClose(h);
            }
        }
        return r;
    }

    public static string[] FindAfUnixSockets(string lpRoot) {
        var found = new List<string>();
        var stack = new Stack<string>();
        stack.Push(lpRoot);
        var invalid = new IntPtr(-1);
        WIN32_FIND_DATAW data;
        while (stack.Count > 0) {
            string cur = stack.Pop();
            IntPtr h = FindFirstFileExW(cur + "\\*", 1, out data, 0, IntPtr.Zero, FIND_FIRST_EX_LARGE_FETCH);
            if (h == invalid) continue;
            try {
                do {
                    string name = data.cFileName;
                    if (name == "." || name == "..") continue;
                    bool isDir = (data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
                    bool isReparse = (data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
                    if (isDir) {
                        if (!isReparse) stack.Push(cur + "\\" + name);
                    } else if (isReparse && data.nFileSizeHigh == 0 && data.nFileSizeLow == 0 && data.dwReserved0 == IO_REPARSE_TAG_AF_UNIX) {
                        found.Add(cur + "\\" + name);
                    }
                } while (FindNextFileW(h, out data));
            } finally {
                FindClose(h);
            }
        }
        return found.ToArray();
    }
}
"@
}

function Find-AfUnixSockets ([string]$dirPath) {
    $lp = ConvertTo-LongPath $dirPath
    if (-not $lp) { return @() }
    return [CdmFastScanner]::FindAfUnixSockets($lp)
}

function Confirm-And-CleanAfUnixSockets ([string]$dirPath) {
    $sockets = @(Find-AfUnixSockets $dirPath)
    if ($sockets.Count -eq 0) { return $true }

    Write-Host "`n    [检测到不可复制的套接字文件] 共发现 $($sockets.Count) 个 Windows AF_UNIX 残留套接字（0 字节，无业务数据）：" -ForegroundColor Yellow
    $preview = $sockets | Select-Object -First 5
    foreach ($s in $preview) { Write-Host "      - $(ConvertTo-NormalPath $s)" -ForegroundColor DarkYellow }
    if ($sockets.Count -gt 5) { Write-Host "      ... 等共 $($sockets.Count) 个文件" -ForegroundColor DarkYellow }
    Write-Host "      说明：此类文件是软件运行时创建的进程通信套接字，Windows 不支持复制，会导致 robocopy 失败。" -ForegroundColor Gray

    $ans = Read-Host "    是否自动清理这 $($sockets.Count) 个残留套接字文件后继续？(Y 清理并继续 / N 取消并回滚)"
    if ($ans -notmatch '^[Yy]$') {
        Write-Host "    [已取消] 用户未授权清理套接字文件，正在回滚..." -ForegroundColor DarkYellow
        return $false
    }
    $failed = 0
    foreach ($s in $sockets) {
        try { [System.IO.File]::Delete($s) } catch { $failed++ }
    }
    if ($failed -gt 0) {
        Write-Host "    [错误] 有 $failed 个套接字文件未能删除（可能仍有进程占用），正在回滚..." -ForegroundColor Red
        return $false
    }
    Write-Host "    [已清理] 已删除 $($sockets.Count) 个残留套接字文件，继续执行..." -ForegroundColor Green
    return $true
}

# ============================================================================
# 目录统计与校验 (调用 CdmFastScanner，自动支持 \\?\ 长路径，不穿透内部联接)
# ============================================================================
function Get-DirStats ([string]$dirPath) {
    $lp = ConvertTo-LongPath $dirPath
    if (-not $lp) { return [PSCustomObject]@{ Dirs = 0L; Files = 0L; Bytes = 0L; Links = 0L; Errors = 0L } }
    return [CdmFastScanner]::GetStats($lp)
}

function Format-Stats ($s) {
    $gb = [math]::Round($s.Bytes / 1GB, 2)
    $text = "目录 $($s.Dirs) / 文件 $($s.Files) / $gb GB / 链接 $($s.Links)"
    if ($s.Errors -gt 0) { $text += " / 无法读取 $($s.Errors) 处" }
    return $text
}

function Compare-DirStats ($a, $b, [bool]$ignoreLinks) {
    $same = ($a.Dirs -eq $b.Dirs) -and ($a.Files -eq $b.Files) -and ($a.Bytes -eq $b.Bytes)
    if (-not $ignoreLinks) { $same = $same -and ($a.Links -eq $b.Links) }
    if ($a.Errors -gt 0 -or $b.Errors -gt 0) { return 'partial' }
    if ($same) { return 'full' }
    return 'mismatch'
}

# ============================================================================
# 用户身份确认与环境探测
# ============================================================================
function Get-InteractiveUserName {
    try {
        $ex = Get-CimInstance Win32_Process -Filter "Name='explorer.exe'" -ErrorAction Stop | Select-Object -First 1
        if ($ex) {
            $o = Invoke-CimMethod -InputObject $ex -MethodName GetOwner -ErrorAction Stop
            if ($o -and $o.User) { return [string]$o.User }
        }
    } catch {}
    return $null
}

function Confirm-TargetUser {
    $interactive = Get-InteractiveUserName
    Write-Host " 脚本运行身份   : $env:USERDOMAIN\$env:USERNAME"
    Write-Host " 将要处理的目录 : $env:USERPROFILE"
    if ($interactive -and ($interactive -ine $env:USERNAME)) {
        Write-Host "`n [警告] 当前桌面登录用户是 [$interactive]，但脚本以 [$env:USERNAME] 身份运行！" -ForegroundColor Red
        Write-Host "        脚本读取的将是 [$env:USERNAME] 的迁移账本，而不是 [$interactive] 的。" -ForegroundColor Red
    }
    $ans = Read-Host "`n 确认处理上述用户目录吗？(Y/N)"
    return ($ans -match '^[Yy]$')
}

function Test-IsElevated {
    $principal = [System.Security.Principal.WindowsPrincipal][System.Security.Principal.WindowsIdentity]::GetCurrent()
    return $principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Test-RoboSupportsSJ {
    try {
        $h = (& robocopy.exe /? 2>$null) | Out-String
        return ($h -match '/SJ\b')
    } catch { return $false }
}

# ============================================================================
# 迁移账本读写 (兼容 PS 5.1)
# ============================================================================
function Get-MigrationManifest {
    if (-not (Test-Path -LiteralPath $ManifestPath)) { return @() }
    try {
        $raw = [System.IO.File]::ReadAllText($ManifestPath, [System.Text.Encoding]::UTF8)
        if ([string]::IsNullOrWhiteSpace($raw)) { return @() }
        $parsed = $raw | ConvertFrom-Json   # 先赋值，再展开，避免 PS 5.1 的嵌套数组问题
        return @($parsed | ForEach-Object { $_ })
    } catch {
        if (-not $script:ManifestCorruptSaved) {
            $corrupt = "$ManifestPath.corrupt-$(Get-Date -Format 'yyyyMMddHHmmss')"
            Copy-Item -LiteralPath $ManifestPath -Destination $corrupt -Force -ErrorAction SilentlyContinue
            $script:ManifestCorruptSaved = $true
            Write-Host "[错误] 迁移账本解析失败，已另存为：$corrupt ($($_.Exception.Message))" -ForegroundColor Red
        }
        $script:ManifestCorrupt = $true
        return @()
    }
}

function Save-MigrationManifest ($records) {
    $arr = @($records | Where-Object { $_ })
    if ($arr.Count -eq 0) {
        Remove-Item -LiteralPath $ManifestPath -Force -ErrorAction SilentlyContinue
        return
    }
    $json = ConvertTo-Json -InputObject $arr -Depth 5
    $tmp = "$ManifestPath.tmp"
    [System.IO.File]::WriteAllText($tmp, $json, [System.Text.UTF8Encoding]::new($false))
    if (Test-Path -LiteralPath $ManifestPath) {
        $bak = "$ManifestPath.bak"
        [System.IO.File]::Replace($tmp, $ManifestPath, $bak)
        Remove-Item -LiteralPath $bak -Force -ErrorAction SilentlyContinue
    } else {
        [System.IO.File]::Move($tmp, $ManifestPath)
    }
}

function Remove-ManifestRecord ([string]$srcPathToRemove) {
    $script:ManifestCorrupt = $false
    $records = @(Get-MigrationManifest)
    if ($script:ManifestCorrupt) {
        Write-Host "    [提示] 账本损坏，未改动账本文件。" -ForegroundColor Yellow
        return
    }
    $kept = @($records | Where-Object { -not (Test-SamePath $_.SrcPath $srcPathToRemove) })
    Save-MigrationManifest $kept
}

function Load-ManifestItems {
    $records = @(Get-MigrationManifest)
    [array]::Reverse($records)
    $list = @()
    $idx = 1
    foreach ($r in $records) {
        $srcPath = [string]$r.SrcPath
        $dstPath = [string]$r.DstPath
        $bakPath = [string]$r.BakPath
        $srcExists = Test-PathEntry $srcPath
        $isJunction = Test-IsReparsePoint $srcPath
        $junctionTarget = if ($isJunction) { Get-JunctionTarget $srcPath } else { '' }
        $targetOk = $isJunction -and (Test-SamePath $junctionTarget $dstPath)
        $dstExists = Test-PathEntry $dstPath
        $bakExists = [bool]$bakPath -and (Test-PathEntry $bakPath)
        $curBytes = 0L
        if ($dstExists) { $curBytes = (Get-DirStats $dstPath).Bytes }

        $statusText = if ($isJunction -and -not $targetOk) { '联接指向不一致' }
                      elseif ($isJunction -and $dstExists) { '正常映射中' }
                      elseif ($srcExists -and -not $isJunction) { 'C盘已是实体目录' }
                      elseif (-not $srcExists -and $dstExists) { 'C盘联接缺失' }
                      else { '目标数据丢失' }
        if ($bakExists) { $statusText += '+有备份' }

        $list += [PSCustomObject]@{
            Index          = $idx
            Name           = [string]$r.Name
            Tag            = [string]$r.Tag
            SrcPath        = $srcPath
            DstPath        = $dstPath
            BakPath        = $bakPath
            MigratedAt     = $r.MigratedAt
            ExtraAction    = [string]$r.ExtraAction
            PrevConfigVal  = [string]$r.PrevConfigVal
            IsJunction     = $isJunction
            JunctionTarget = $junctionTarget
            TargetOk       = $targetOk
            SrcExists      = $srcExists
            DstExists      = $dstExists
            BakExists      = $bakExists
            CurBytes       = $curBytes
            CurSizeGB      = [math]::Round($curBytes / 1GB, 2)
            CurSizeMB      = [math]::Round($curBytes / 1MB, 1)
            Status         = $statusText
        }
        $idx++
    }
    return ,$list
}

# ============================================================================
# 进程占用检测
# ============================================================================
function Confirm-And-StopProcesses ([string]$folderName, [string[]]$paths) {
    $detected = @{}
    if ($ProcessMap.ContainsKey($folderName)) {
        foreach ($pName in $ProcessMap[$folderName]) {
            foreach ($p in @(Get-Process -Name $pName -ErrorAction SilentlyContinue)) { $detected[$p.Id] = $p }
        }
    }
    $prefixes = @($paths | Where-Object { $_ } | ForEach-Object { (ConvertTo-NormalPath $_) + '\' })
    foreach ($p in @(Get-Process -ErrorAction SilentlyContinue)) {
        try {
            $exe = $p.Path
            if ($exe) {
                foreach ($pre in $prefixes) {
                    if ($exe.StartsWith($pre, [StringComparison]::OrdinalIgnoreCase)) { $detected[$p.Id] = $p; break }
                }
            }
        } catch {}
    }

    if ($detected.Count -eq 0) { return $true }

    Write-Host "`n    [占用警告] 检测到以下关联进程正在运行，可能锁定文件：" -ForegroundColor Yellow
    foreach ($kv in $detected.GetEnumerator()) {
        Write-Host ("      - PID: {0,-6} | 进程名: {1}.exe" -f $kv.Key, $kv.Value.ProcessName) -ForegroundColor Yellow
    }
    $ans = Read-Host "    是否强制终止上述进程以继续？请先保存相关软件中的工作 (Y 终止并继续 / N 跳过此目录)"
    if ($ans -notmatch '^[Yy]$') {
        Write-Host "    [已跳过] 用户取消终止进程，已跳过 [$folderName]。" -ForegroundColor DarkYellow
        return $false
    }
    foreach ($kv in $detected.GetEnumerator()) {
        Stop-Process -Id $kv.Key -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Seconds 2
    $alive = @($detected.Keys | Where-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue })
    if ($alive.Count -gt 0) {
        Write-Host "    [已跳过] 仍有 $($alive.Count) 个进程未能结束 (PID: $($alive -join ', '))，为安全起见跳过 [$folderName]。" -ForegroundColor Red
        return $false
    }
    Write-Host "    [已终止] 相关进程已结束，继续执行..." -ForegroundColor Green
    return $true
}

# ============================================================================
# robocopy 复制
# ============================================================================
function New-LogFile ([string]$kind, [string]$name) {
    if (-not (Test-Path -LiteralPath $LogDir)) { New-Item -ItemType Directory -Path $LogDir -Force | Out-Null }
    $safe = $name -replace '[^\w\.\-]', '_'
    return (Join-Path $LogDir ("{0}-{1}-{2}.log" -f $kind, (Get-Date -Format 'yyyyMMdd-HHmmss'), $safe))
}

function Invoke-RoboCopy ([string]$from, [string]$to, [string]$logFile) {
    $roboArgs = @($from, $to, '/E', '/COPY:DATO', '/DCOPY:DAT', '/R:2', '/W:2', '/MT:8', '/NP', '/NDL', "/UNILOG+:$logFile")
    if ($script:IsElevated) { $roboArgs += '/B' }
    if ($script:RoboSupportsSJ) { $roboArgs += @('/SJ', '/SL') } else { $roboArgs += '/XJ' }
    & robocopy.exe @roboArgs | Out-Null
    return [int]$LASTEXITCODE
}

# ============================================================================
# npm / pnpm 旧版配置兼容：只重置真正指向被删除目录的配置项
# ============================================================================
function Repair-PackageManagerConfig ($item) {
    $needCheck = ($item.ExtraAction -and $item.ExtraAction -ne 'none') -or ($item.Name -in @('npm-cache', 'pnpm-cache', 'pnpm', 'npm'))
    if (-not $needCheck) { return }
    $prev = [string]$item.PrevConfigVal
    $prevValid = (-not [string]::IsNullOrWhiteSpace($prev)) -and ($prev -ne 'undefined') -and -not (Test-PathUnder $prev $item.DstPath)

    $checks = @()
    if (Get-Command npm -ErrorAction SilentlyContinue)  { $checks += ,@('npm', 'cache') }
    if (Get-Command pnpm -ErrorAction SilentlyContinue) { $checks += ,@('pnpm', 'store-dir'); $checks += ,@('pnpm', 'cache-dir') }

    foreach ($c in $checks) {
        $tool = $c[0]; $key = $c[1]
        $val = [string](& $tool config get $key 2>$null | Select-Object -First 1)
        if (-not (Test-PathUnder $val $item.DstPath)) { continue }

        Write-Host "    [配置修复] $tool $key 仍指向已删除的目录：$val" -ForegroundColor Yellow
        if ($prevValid) { & $tool config set $key $prev --global 2>$null | Out-Null }
        else { & $tool config delete $key --global 2>$null | Out-Null }

        $after = [string](& $tool config get $key 2>$null | Select-Object -First 1)
        if (Test-PathUnder $after $item.DstPath) {
            & $tool config delete $key 2>$null | Out-Null
            $after = [string](& $tool config get $key 2>$null | Select-Object -First 1)
        }
        if (Test-PathUnder $after $item.DstPath) {
            Write-Host "      [提示] 自动修复未生效，请手动执行：$tool config delete $key" -ForegroundColor Red
        } else {
            Write-Host "      已修复，当前值：$after" -ForegroundColor Green
        }
    }
}

# ============================================================================
# 用 C 盘迁移备份直接恢复 (目标盘数据丢失时的兜底)
# ============================================================================
function Restore-FromBackup ($item) {
    if ($item.IsJunction -and -not (Remove-JunctionOnly $item.SrcPath)) {
        Write-Host "    [错误] 无法删除 C 盘失效联接，已中止。" -ForegroundColor Red
        return
    }
    if (Test-PathEntry $item.SrcPath) {
        Write-Host "    [错误] C 盘原位置存在其他内容，已中止：$($item.SrcPath)" -ForegroundColor Red
        return
    }
    try {
        Rename-Item -LiteralPath $item.BakPath -NewName $item.Name -ErrorAction Stop
    } catch {
        Write-Host "    [错误] 备份改回原名失败：$($_.Exception.Message)，备份仍在：$($item.BakPath)" -ForegroundColor Red
        return
    }
    Remove-ManifestRecord $item.SrcPath
    Write-Host "    [成功] 已用迁移备份恢复 [$($item.Name)]（数据为迁移时刻的快照）。" -ForegroundColor Green
}

# ============================================================================
# 还原回滚辅助：将目标盘隔离目录改回原名并清理 C 盘临时目录
# ============================================================================
function Undo-RestoreIsolation ([string]$srcBakPath, [string]$realPath, [string]$name, [string]$stagePath) {
    if ($stagePath -and (Test-PathEntry $stagePath)) {
        if (-not (Remove-DirectoryForce $stagePath)) {
            Write-Host "    [提示] C 盘临时目录未删净，请稍后手动删除：$stagePath" -ForegroundColor Yellow
        }
    }
    if (Test-PathEntry $realPath) {
        Write-Host "    [回滚未完成] 目标盘原路径已被重新创建：$realPath" -ForegroundColor Red
        Write-Host "      原始数据完整保存在：$srcBakPath ，请关闭相关程序后人工核对并改回 $name。" -ForegroundColor Yellow
        return $false
    }
    try {
        Rename-Item -LiteralPath $srcBakPath -NewName $name -ErrorAction Stop
        return $true
    } catch {
        Write-Host "    [回滚未完成] 目标盘隔离目录改回原名失败：$($_.Exception.Message)" -ForegroundColor Red
        Write-Host "      原始数据完整保存在：$srcBakPath ，请关闭相关程序后手动改回 $name。" -ForegroundColor Yellow
        return $false
    }
}

# ============================================================================
# 核心：零撕裂逆向还原
#   校验联接指向 -> 目标盘原子改名隔离(防并发写入) -> 复制到 C 盘临时目录 -> 四项校验 -> 拆联接 -> 原子改名 -> 删目标盘
# ============================================================================
function Invoke-RestoreRecord ($item) {
    $cPath = $item.SrcPath
    $realPath = $item.DstPath
    $name = $item.Name
    $stagePath = Join-Path (Split-Path -Path $cPath -Parent) "$name$StageSuffix"
    $srcBakName = "$name$RestoreSrcSuffix"
    $srcBakPath = Join-Path (Split-Path -Path $realPath -Parent) $srcBakName

    Write-Host "`n----------------------------------------------------------------------------" -ForegroundColor DarkGray
    Write-Host "[*] 正在逆向还原: [$($item.Tag)] $name (当前大小: $($item.CurSizeGB) GB)" -ForegroundColor Yellow
    Write-Host "    迁出时间  : $($item.MigratedAt)"
    Write-Host "    目标盘路径: $realPath"
    Write-Host "    还原回C盘 : $cPath"

    # 情况 0：联接指向与账本不一致，禁止任何操作
    if ($item.IsJunction -and -not $item.TargetOk) {
        Write-Host "    [中止] C 盘联接实际指向 [$($item.JunctionTarget)]，与账本记录 [$realPath] 不一致。" -ForegroundColor Red
        Write-Host "      为防误删数据已中止，请人工核对后再处理。" -ForegroundColor Yellow
        return
    }

    # 情况 A：C 盘已经是实体目录
    if ($item.SrcExists -and -not $item.IsJunction) {
        Write-Host "    [提示] C 盘原位置已经是实体目录，无需搬运。" -ForegroundColor Cyan
        $cleanRec = Read-Host "    是否从迁移账本中移除此条过时记录？(Y/N)"
        if ($cleanRec -match '^[Yy]$') { Remove-ManifestRecord $cPath; Write-Host "    [已移除] 账本记录已移除。" -ForegroundColor Green }
        return
    }

    # 情况 B：目标盘数据已不存在
    if (-not $item.DstExists) {
        Write-Host "    [警告] 目标盘上的数据目录已不存在 ($realPath)！" -ForegroundColor Red
        if (Test-PathEntry $srcBakPath) {
            Write-Host "      发现上次未完成还原遗留的隔离目录：$srcBakPath ，请先核对并将其改回 $name 后再重试。" -ForegroundColor Yellow
            return
        }
        if ($item.BakExists) {
            Write-Host "      但 C 盘仍保留迁移时的备份：$($item.BakPath)" -ForegroundColor Yellow
            $useBak = Read-Host "    是否用该备份恢复原目录？(Y/N)"
            if ($useBak -match '^[Yy]$') { Restore-FromBackup $item }
            return
        }
        $delBroken = Read-Host "    是否清理 C 盘失效联接并移除此条账本记录？(Y/N)"
        if ($delBroken -match '^[Yy]$') {
            if ($item.IsJunction -and -not (Remove-JunctionOnly $cPath)) {
                Write-Host "    [错误] 失效联接删除失败，请关闭占用程序后手动删除联接：$cPath" -ForegroundColor Red
                return
            }
            Remove-ManifestRecord $cPath
            Write-Host "    [已清理] 已移除失效联接与账本记录。" -ForegroundColor Green
        }
        return
    }

    if (Test-PathEntry $stagePath) {
        Write-Host "    [跳过] 发现上次未清理的临时还原目录 ($stagePath)，请手动确认后重试。" -ForegroundColor Red
        return
    }
    if (Test-PathEntry $srcBakPath) {
        Write-Host "    [跳过] 发现上次未清理的目标盘隔离目录 ($srcBakPath)，请手动确认后重试。" -ForegroundColor Red
        return
    }

    # C 盘剩余空间 (预留 1GB)
    $cVol = Get-Volume -DriveLetter C
    $cFreeBytes = [int64]$cVol.SizeRemaining
    if (($item.CurBytes + 1GB) -gt $cFreeBytes) {
        $cFreeGB = [math]::Round($cFreeBytes / 1GB, 2)
        Write-Host "    [错误] C 盘剩余空间仅 $cFreeGB GB，不足以容纳 $($item.CurSizeGB) GB（需预留 1GB）！已中止此项。" -ForegroundColor Red
        return
    }

    if (-not (Confirm-And-StopProcesses $name @($cPath, $realPath))) { return }

    # [1/6] 同盘原子改名隔离目标盘数据：零成本验证无隐藏进程占用，防止复制与切换期间并发写入
    Write-Host "    [步骤 1/6] 正在验证文件独占并隔离目标盘目录..." -ForegroundColor Cyan
    try {
        Rename-Item -LiteralPath $realPath -NewName $srcBakName -ErrorAction Stop
    } catch {
        Write-Host "    [跳过] 目标盘目录无法重命名（仍有程序占用其中的文件）：$($_.Exception.Message)" -ForegroundColor Red
        Write-Host "      原映射与数据未做任何改动。请关闭相关软件、或重启电脑后优先运行本脚本。" -ForegroundColor Yellow
        return
    }

    # [2/6] 检测 AF_UNIX 残留套接字并复制到 C 盘临时目录
    Write-Host "    [步骤 2/6] 正在检测异常套接字并将数据复制回 C 盘临时目录，请勿关闭窗口..." -ForegroundColor Cyan
    if (-not (Confirm-And-CleanAfUnixSockets $srcBakPath)) {
        if (Undo-RestoreIsolation $srcBakPath $realPath $name $null) {
            Write-Host "    [已回滚] 原联接与目标盘数据均已恢复原状。" -ForegroundColor Yellow
        }
        return
    }
    $srcStats = Get-DirStats $srcBakPath
    Write-Host "      目标盘: $(Format-Stats $srcStats)"
    $logFile = New-LogFile 'restore' $name
    Write-Host "      详细日志: $logFile" -ForegroundColor DarkGray
    $code = Invoke-RoboCopy $srcBakPath $stagePath $logFile
    if ($code -ge 8) {
        Write-Host "      [提示] 复制出现失败项 (退出码 $code)，正在重试一次..." -ForegroundColor Yellow
        Start-Sleep -Seconds 2
        $code = Invoke-RoboCopy $srcBakPath $stagePath $logFile
    }
    if ($code -ge 8) {
        Write-Host "    [错误] 复制失败 (退出码 $code)，详情见日志：$logFile" -ForegroundColor Red
        if (Undo-RestoreIsolation $srcBakPath $realPath $name $stagePath) {
            Write-Host "    [已回滚] 原联接与目标盘数据均已恢复原状。" -ForegroundColor Yellow
        }
        return
    }

    # [3/6] 校验
    Write-Host "    [步骤 3/6] 正在校验复制结果..." -ForegroundColor Cyan
    $stageStats = Get-DirStats $stagePath
    Write-Host "      C盘临时: $(Format-Stats $stageStats)"
    $verify = Compare-DirStats $srcStats $stageStats (-not $script:RoboSupportsSJ)
    if ($verify -eq 'mismatch') {
        Write-Host "    [错误] 复制结果校验不一致，已中止。详情见日志：$logFile" -ForegroundColor Red
        if (Undo-RestoreIsolation $srcBakPath $realPath $name $stagePath) {
            Write-Host "    [已回滚] 原联接与目标盘数据均已恢复原状。" -ForegroundColor Yellow
        }
        return
    }
    if ($verify -eq 'partial') {
        Write-Host "      [警告] 存在无法读取的子目录，无法完成完整校验。" -ForegroundColor Yellow
        $ans = Read-Host "      是否仍然继续？(Y 继续 / N 中止)"
        if ($ans -notmatch '^[Yy]$') {
            if (Undo-RestoreIsolation $srcBakPath $realPath $name $stagePath) {
                Write-Host "    [已回滚] 原联接与目标盘数据均已恢复原状。" -ForegroundColor Yellow
            }
            return
        }
    }

    # [4/6] 解除 C 盘联接
    Write-Host "    [步骤 4/6] 正在解除 C 盘目录联接..." -ForegroundColor Cyan
    if ($item.IsJunction -and -not (Remove-JunctionOnly $cPath)) {
        Write-Host "    [错误] 无法解除 C 盘目录联接（可能仍有程序占用），正在回滚..." -ForegroundColor Red
        if (Undo-RestoreIsolation $srcBakPath $realPath $name $stagePath) {
            Write-Host "    [已回滚] 原联接与目标盘数据均已恢复原状。" -ForegroundColor Yellow
        }
        return
    }
    if (Test-PathEntry $cPath) {
        Write-Host "    [错误] C 盘原位置被程序重新创建：$cPath ，正在回滚目标盘..." -ForegroundColor Red
        Undo-RestoreIsolation $srcBakPath $realPath $name $stagePath | Out-Null
        if (-not (Test-IsReparsePoint $cPath)) {
            Write-Host "      请关闭相关程序，确认该目录无重要数据后删除，再重新还原。数据仍完整保存在：$realPath" -ForegroundColor Yellow
        }
        return
    }

    # [5/6] 原子切换
    Write-Host "    [步骤 5/6] 正在原子切换还原目录到位..." -ForegroundColor Cyan
    try {
        Rename-Item -LiteralPath $stagePath -NewName $name -ErrorAction Stop
    } catch {
        Write-Host "    [错误] 原子切换失败：$($_.Exception.Message)" -ForegroundColor Red
        $srcRestored = Undo-RestoreIsolation $srcBakPath $realPath $name $null
        $relinked = $false
        if ($srcRestored -and -not (Test-PathEntry $cPath)) {
            try {
                New-Item -ItemType Junction -Path $cPath -Target $realPath -ErrorAction Stop | Out-Null
                $relinked = Test-SamePath (Get-JunctionTarget $cPath) $realPath
            } catch {}
        }
        if ($srcRestored -and $relinked) {
            Remove-DirectoryForce $stagePath | Out-Null
            Write-Host "    [已回滚] 已恢复目标盘目录并重新挂回原联接，无数据损失。" -ForegroundColor Yellow
        } else {
            Write-Host "    [需人工处理] 未能自动回滚。数据完整保存在两处：" -ForegroundColor Red
            Write-Host "      目标盘: $(if ($srcRestored) { $realPath } else { $srcBakPath })" -ForegroundColor Yellow
            Write-Host "      C盘临时目录: $stagePath" -ForegroundColor Yellow
            Write-Host "      请关闭相关程序后，手动将 C 盘临时目录改名为 $name 。" -ForegroundColor Yellow
        }
        return
    }

    # [6/6] 清理目标盘隔离目录与账本
    Write-Host "    [步骤 6/6] 正在清理目标盘旧数据与账本记录..." -ForegroundColor Cyan
    $cleanedDst = Remove-DirectoryForce $srcBakPath
    $bucket = Split-Path -Path $realPath -Parent
    Remove-EmptyDirectory $bucket
    $rootDir = Split-Path -Path $bucket -Parent
    if ((Split-Path -Path $rootDir -Leaf) -ieq $TargetRootName) { Remove-EmptyDirectory $rootDir }

    Repair-PackageManagerConfig $item
    Remove-ManifestRecord $cPath

    if ($cleanedDst) {
        Write-Host "    [成功] 已完整还原 [$name] 回 C 盘 (校验结果: $verify)。" -ForegroundColor Green
    } else {
        Write-Host "    [基本成功] C 盘数据已还原，但目标盘残留目录未删净，请稍后手动删除：$srcBakPath" -ForegroundColor Yellow
    }

    if ($item.BakExists -and (Test-PathEntry $item.BakPath)) {
        Write-Host "    [提示] C 盘仍有迁移时的旧备份：$($item.BakPath)（比刚还原的数据旧）" -ForegroundColor Yellow
        $delBak = Read-Host "    是否删除该旧备份以释放空间？(Y/N)"
        if ($delBak -match '^[Yy]$') {
            if (Remove-DirectoryForce $item.BakPath) { Write-Host "    [已删除] 旧备份已删除。" -ForegroundColor Green }
            else { Write-Host "    [未删净] 请稍后手动删除：$($item.BakPath)" -ForegroundColor Yellow }
        }
    }
}

# ============================================================================
# 日志统计与清理
# ============================================================================
function Get-LogFiles {
    if (-not (Test-Path -LiteralPath $LogDir)) { return @() }
    return @(Get-ChildItem -LiteralPath $LogDir -Filter '*.log' -File -Force -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending)
}

function Invoke-CleanLogs {
    $logs = @(Get-LogFiles)
    if ($logs.Count -eq 0) {
        Write-Host "`n[提示] 当前没有待清理的日志文件 ($LogDir)。" -ForegroundColor Green
        Read-Host "按回车键返回主菜单" | Out-Null
        return
    }
    $totalBytes = ($logs | Measure-Object -Property Length -Sum).Sum
    $totalMB = [math]::Round($totalBytes / 1MB, 2)
    Write-Host "`n[迁移/还原日志文件] 路径: $LogDir" -ForegroundColor Yellow
    Write-Host " 共 $($logs.Count) 个文件，合计 $totalMB MB（按时间倒序，仅展示最新 10 份）：" -ForegroundColor DarkCyan
    $preview = $logs | Select-Object -First 10
    foreach ($f in $preview) {
        $mb = [math]::Round($f.Length / 1MB, 2)
        Write-Host ("   - {0}  ({1,6} MB | {2})" -f $f.Name, $mb, $f.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss')) -ForegroundColor Gray
    }
    if ($logs.Count -gt 10) { Write-Host "   ... 还有 $($logs.Count - 10) 份更早的日志" -ForegroundColor DarkGray }

    $sel = (Read-Host "`n输入 ALL 清空全部日志 / 输入 K 仅保留最新 5 份 / 直接回车返回").Trim()
    if (-not $sel) { return }
    $toDelete = @()
    if ($sel -match '^(ALL|all)$') {
        $toDelete = $logs
    } elseif ($sel -match '^(K|k)$') {
        if ($logs.Count -le 5) {
            Write-Host "[提示] 当前日志不超过 5 份，无需清理。" -ForegroundColor Green
            Read-Host "按回车键返回主菜单" | Out-Null
            return
        }
        $toDelete = @($logs | Select-Object -Skip 5)
    } else {
        Write-Host "[提示] 无效输入，未删除任何日志。" -ForegroundColor Yellow
        Start-Sleep -Seconds 1
        return
    }

    $delMB = [math]::Round((($toDelete | Measure-Object -Property Length -Sum).Sum) / 1MB, 2)
    $confirm = Read-Host "确认删除选中的 $($toDelete.Count) 份日志（释放约 $delMB MB）吗？(Y/N)"
    if ($confirm -notmatch '^[Yy]$') { return }

    $removed = 0; $failed = 0
    foreach ($f in $toDelete) {
        try { [System.IO.File]::Delete((ConvertTo-LongPath $f.FullName)); $removed++ } catch { $failed++ }
    }
    if ((Test-Path -LiteralPath $LogDir) -and (@(Get-ChildItem -LiteralPath $LogDir -Force -ErrorAction SilentlyContinue).Count -eq 0)) {
        try { [System.IO.Directory]::Delete((ConvertTo-LongPath $LogDir), $false) } catch {}
    }
    if ($failed -eq 0) {
        Write-Host "[成功] 已删除 $removed 份日志，释放约 $delMB MB。" -ForegroundColor Green
    } else {
        Write-Host "[部分完成] 已删除 $removed 份日志，另有 $failed 份未能删除。" -ForegroundColor Yellow
    }
    Read-Host "`n按回车键返回主菜单" | Out-Null
}

# 自检测试入口：仅加载函数，不进入交互流程
if ($env:CDM_SELFTEST -eq '1') { return }

# ============================================================================
# 主程序流程
# ============================================================================
Clear-Host
Write-Host "============================================================================" -ForegroundColor Magenta
Write-Host "             C盘用户目录映射逆向还原工具 v8 (校验加固版)" -ForegroundColor Magenta
Write-Host "============================================================================" -ForegroundColor Magenta
if (-not (Confirm-TargetUser)) {
    Write-Host "已取消。" -ForegroundColor Yellow
    exit 0
}
$script:IsElevated = Test-IsElevated
$script:RoboSupportsSJ = Test-RoboSupportsSJ

Write-Host "正在读取迁移账本记录，请稍候..." -ForegroundColor Cyan
$recordsList = Load-ManifestItems

while ($true) {
    Clear-Host
    $cVol = Get-Volume -DriveLetter C
    $cFreeGB = [math]::Round($cVol.SizeRemaining / 1GB, 2)
    $logFiles = @(Get-LogFiles)
    $logMB = if ($logFiles.Count -gt 0) { [math]::Round((($logFiles | Measure-Object -Property Length -Sum).Sum) / 1MB, 1) } else { 0 }
    Write-Host "============================================================================" -ForegroundColor Magenta
    Write-Host "             C盘用户目录映射逆向还原工具 v8 (校验加固版)" -ForegroundColor Magenta
    Write-Host "============================================================================" -ForegroundColor Magenta
    Write-Host "当前目标用户: $env:USERNAME ($env:USERPROFILE) | C盘当前剩余空间: $cFreeGB GB"
    Write-Host "读取账本文件: $ManifestPath | 日志: $($logFiles.Count) 份 ($logMB MB)`n"

    if ($recordsList.Count -eq 0) {
        Write-Host " [提示] 迁移账本为空（尚未通过迁移脚本迁出任何目录，或已全部还原完毕）！" -ForegroundColor Green
    } else {
        Write-Host (" {0,-4} {1,-9} {2,-16} {3,-16} {4}" -f "编号", "当前大小", "状态", "目录名称", "迁移路径 (C盘原位 <- 目标盘)") -ForegroundColor Yellow
        Write-Host " ---------------------------------------------------------------------------"
        foreach ($r in $recordsList) {
            $sizeStr = if ($r.CurSizeGB -ge 1) { "$($r.CurSizeGB) GB" } else { "$($r.CurSizeMB) MB" }
            $color = if ($r.Status -like '正常映射中*') { 'Gray' } else { 'Yellow' }
            Write-Host (" [{0,-2}] {1,-9} {2,-16} {3,-16} {4} <- {5}" -f $r.Index, $sizeStr, $r.Status, $r.Name, $r.SrcPath, $r.DstPath) -ForegroundColor $color
        }
    }
    Write-Host "============================================================================" -ForegroundColor Magenta
    Write-Host " 操作指令说明 (列表按迁移时间逆序排列，后迁出的排在最前)：" -ForegroundColor Yellow
    Write-Host "   - 输入编号选择还原 (支持多选，逗号分隔，如: 1,2 )"
    Write-Host "   - 输入 ALL  : 按逆序将账本中全部记录还原回 C 盘"
    Write-Host "   - 输入 L    : 清理迁移/还原日志文件"
    Write-Host "   - 输入 R    : 重新读取账本并刷新状态"
    Write-Host "   - 输入 Q    : 退出还原工具"
    Write-Host "============================================================================" -ForegroundColor Magenta
    $cmdInput = (Read-Host "请输入操作指令或编号").Trim()

    if ($cmdInput -match '^(Q|q|0)$') { break }
    elseif ($cmdInput -match '^(L|l)$') {
        Invoke-CleanLogs
        continue
    }
    elseif ($cmdInput -match '^(R|r)$') {
        $recordsList = Load-ManifestItems
        continue
    }
    elseif ($cmdInput -match '^(ALL|all)$') {
        if ($recordsList.Count -eq 0) { continue }
        $confirm = Read-Host "确认按逆序将以上全部 $($recordsList.Count) 条迁移记录还原回 C 盘吗？(Y/N)"
        if ($confirm -match '^[Yy]$') {
            foreach ($r in $recordsList) { Invoke-RestoreRecord $r }
            Read-Host "`n全部逆向还原执行完毕，按回车键刷新列表" | Out-Null
            $recordsList = Load-ManifestItems
        }
        continue
    }
    else {
        $tokens = @($cmdInput -split '[,\s]+' | Where-Object { $_ -match '^\d+$' } | Select-Object -Unique)
        if ($tokens.Count -eq 0) {
            Write-Host "[提示] 无效输入，请输入列表中的数字编号或功能指令。" -ForegroundColor Red
            Start-Sleep -Seconds 1
            continue
        }
        foreach ($t in $tokens) {
            $num = [int]$t
            $targetItem = $recordsList | Where-Object { $_.Index -eq $num } | Select-Object -First 1
            if ($targetItem) {
                Invoke-RestoreRecord $targetItem
            } else {
                Write-Host "[警告] 未找到编号 [$num]，已跳过。" -ForegroundColor Yellow
            }
        }
        Read-Host "`n选定逆向还原处理完成，按回车键刷新列表" | Out-Null
        $recordsList = Load-ManifestItems
    }
}
