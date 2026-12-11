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
# C盘用户目录大户智能扫描与动态映射工具 v8 (校验加固版)
# v8 相对 v7 的改进：
#   1. 迁移账本兼容 PowerShell 5.1 的 ConvertFrom-Json 数组行为，并采用"临时文件 + 替换"原子写入
#   2. 复制完成后按 目录数 / 文件数 / 字节数 / 链接数 四项校验，不一致自动回滚
#   3. 内部联接/符号链接按原样复制 (robocopy /SJ /SL)，不再被 /XJ 静默丢弃
#   4. 默认保留 C 盘备份 (.__migrating_bak)，验收后通过主菜单 [C] 先校验映射再清理
#   5. 回滚每一步都校验结果，失败时明确提示备份位置，不再误报"已恢复"
#   6. 不再在迁移前 takeown / icacls / attrib 改写原目录权限；
#      目标根目录仅授权 本人 / SYSTEM / Administrators，复制时保留文件所有者 (/COPY:DATO)
#   7. 启动时确认目标用户，识别"用其他管理员账户提权"导致的用户目录错位
#   8. 排除列表支持通配 (OneDrive - xxx / Dropbox 等同步盘)，补充 Docker / WSL
#   9. 每次复制写入详细 robocopy 日志，便于事后排查
# ============================================================================

[Console]::InputEncoding  = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'

# ============================================================================
# 【自定义配置区】
# ============================================================================
$MinSizeMB      = 500                 # 扫描阈值 (MB)
$KeepBackup     = $true               # 迁移成功后是否保留 C 盘备份，验收后再用菜单 [C] 清理 (强烈建议保持 $true)
$TargetRootName = 'CDriveMigrated'    # 目标盘根目录名
$ManifestPath   = Join-Path $env:USERPROFILE '.cdrive_migration_manifest.json'
$LogDir         = Join-Path $env:USERPROFILE '.cdrive_migration_logs'
$BakSuffix      = '.__migrating_bak'
$StageSuffix    = '.__restoring_tmp'

# 以下环境变量仅供自检测试使用，正常运行时不会设置
if ($env:CDM_MANIFEST) { $ManifestPath = $env:CDM_MANIFEST }
if ($env:CDM_LOG_DIR)  { $LogDir = $env:CDM_LOG_DIR }

$ExcludeFolders = @(
    # 1. AI 编程工具与本地模型目录
    '.codex', 'Codex', '.gemini', '.claude', '.cc-switch', '.cursor', '.windsurf',
    'OpenAI', 'Anthropic', 'Claude', 'Cursor', 'Windsurf', 'ollama', '.ollama',

    # 2. 敏感凭证与核心配置目录
    '.ssh', '.gnupg', '.aws', '.kube', '.azure', '.docker', '.config', '.vscode',

    # 3. Windows 系统内置与用户个人库目录 (严禁直接联接)
    'AppData', 'Desktop', 'Documents', 'Downloads', 'Favorites', 'Links',
    'Music', 'Pictures', 'Videos', 'Saved Games', 'Searches', 'Contacts',
    '3D Objects', 'Tracing', 'Intel', 'AMD', 'NVIDIA',
    'Microsoft', 'Packages', 'Temp', 'Programs', 'ConnectedDevicesPlatform',
    'D3DSCache', 'PeerDistRepub', 'PlaceholderTileLogoFolder', 'Publishers',
    'VirtualStore', 'CrashDumps', 'ElevatedDiagnostics', 'Diagnostics',
    'Comms', 'ToastNotificationManager', 'Windows', 'SystemApps',

    # 4. 虚拟磁盘 / 子系统目录 (VHDX 置于联接后风险较高)
    'Docker', 'wsl', 'lxss'
)

# 通配排除 (云同步盘目录名常带后缀，如 "OneDrive - 公司名"；updater/SquirrelTemp 走 [U] 直接清理，不建议建联接)
$ExcludePatterns = @('OneDrive*', 'Dropbox*', 'Google Drive*', 'iCloud*', 'Box Sync*', '*-updater', 'SquirrelTemp', "*$BakSuffix", "*$StageSuffix")

# 常见程序与进程映射表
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

function ConvertTo-LongPath ([string]$p) {
    $n = ConvertTo-NormalPath $p
    if (-not $n) { return '' }
    if ($n.StartsWith('\\')) { return '\\?\UNC\' + $n.Substring(2) }
    if ($n -match '^[A-Za-z]:') { return '\\?\' + $n }
    return $n
}

# 判断路径条目本身是否存在 (失效联接也视为存在)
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

# 只删除联接本身，直接调用 Win32 RemoveDirectoryW，不经 cmd /c，绝不触碰联接指向的数据
function Remove-JunctionOnly ([string]$p) {
    if (-not (Test-PathEntry $p)) { return $true }
    if (-not (Test-IsReparsePoint $p)) { return $false }
    try { [System.IO.Directory]::Delete((ConvertTo-LongPath $p), $false) } catch {}
    return (-not (Test-PathEntry $p))
}

# 清空目录内的所有文件与子目录，但保留该目录本身 (同样不穿透内部联接、支持 \\?\ 长路径)
function Clear-DirectoryContents ([string]$p) {
    if (-not (Test-PathEntry $p)) { return $true }
    $ok = $true
    $di = [System.IO.DirectoryInfo]::new((ConvertTo-LongPath $p))
    foreach ($f in $di.EnumerateFiles()) {
        try {
            if (-not ($f.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
                if ($f.Attributes -band ([System.IO.FileAttributes]::ReadOnly -bor [System.IO.FileAttributes]::System -bor [System.IO.FileAttributes]::Hidden)) {
                    [System.IO.File]::SetAttributes($f.FullName, [System.IO.FileAttributes]::Normal)
                }
            }
            [System.IO.File]::Delete($f.FullName)
        } catch { $ok = $false }
    }
    foreach ($sub in $di.EnumerateDirectories()) {
        if ($sub.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
            try { [System.IO.Directory]::Delete($sub.FullName, $false) } catch { $ok = $false }
        } else {
            if (-not (Remove-DirectoryForce (ConvertTo-NormalPath $sub.FullName))) { $ok = $false }
        }
    }
    return $ok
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

# 清空目录内的所有文件与子目录，但保留该目录本身 (同样不穿透内部联接、支持 \\?\ 长路径)
function Clear-DirectoryContents ([string]$p) {
    if (-not (Test-PathEntry $p)) { return $true }
    $ok = $true
    $di = [System.IO.DirectoryInfo]::new((ConvertTo-LongPath $p))
    foreach ($f in $di.EnumerateFiles()) {
        try {
            if (-not ($f.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
                if ($f.Attributes -band ([System.IO.FileAttributes]::ReadOnly -bor [System.IO.FileAttributes]::System -bor [System.IO.FileAttributes]::Hidden)) {
                    [System.IO.File]::SetAttributes($f.FullName, [System.IO.FileAttributes]::Normal)
                }
            }
            [System.IO.File]::Delete($f.FullName)
        } catch { $ok = $false }
    }
    foreach ($sub in $di.EnumerateDirectories()) {
        if ($sub.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
            try { [System.IO.Directory]::Delete($sub.FullName, $false) } catch { $ok = $false }
        } else {
            if (-not (Remove-DirectoryForce (ConvertTo-NormalPath $sub.FullName))) { $ok = $false }
        }
    }
    return $ok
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

# 返回 full (完全一致) / partial (存在无法读取的目录，无法完整校验) / mismatch (不一致)
function Compare-DirStats ($a, $b, [bool]$ignoreLinks) {
    $same = ($a.Dirs -eq $b.Dirs) -and ($a.Files -eq $b.Files) -and ($a.Bytes -eq $b.Bytes)
    if (-not $ignoreLinks) { $same = $same -and ($a.Links -eq $b.Links) }
    if ($a.Errors -gt 0 -or $b.Errors -gt 0) { return 'partial' }
    if ($same) { return 'full' }
    return 'mismatch'
}

# ============================================================================
# 用户身份确认
# ============================================================================
function Get-ProfileSid {
    try {
        $profilePath = ConvertTo-NormalPath $env:USERPROFILE
        $p = Get-CimInstance Win32_UserProfile -ErrorAction Stop |
            Where-Object { $_.LocalPath -and ((ConvertTo-NormalPath $_.LocalPath) -ieq $profilePath) } |
            Select-Object -First 1
        if ($p -and $p.SID) { return [string]$p.SID }
    } catch {}
    return [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
}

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
        Write-Host "        这通常是因为使用了其他管理员账户的密码提权，脚本处理的将是 [$env:USERNAME] 的目录，而不是 [$interactive] 的目录。" -ForegroundColor Red
        Write-Host "        如需处理 [$interactive] 的目录，请先给该账户管理员权限，再用该账户登录运行本脚本。" -ForegroundColor Red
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
# 迁移账本读写 (兼容 PS 5.1：ConvertFrom-Json 会把整个数组当作单个对象输出)
# ============================================================================
function Get-MigrationManifest {
    $script:ManifestCorrupt = $false
    if (-not (Test-Path -LiteralPath $ManifestPath)) { return @() }
    try {
        $raw = [System.IO.File]::ReadAllText($ManifestPath, [System.Text.Encoding]::UTF8)
        if ([string]::IsNullOrWhiteSpace($raw)) { return @() }
        $parsed = $raw | ConvertFrom-Json   # 先赋值，再展开，避免 PS 5.1 的嵌套数组问题
        return @($parsed | ForEach-Object { $_ })
    } catch {
        # 账本损坏时先另存一份，并置位标记拒绝后续覆盖写入
        $script:ManifestCorrupt = $true
        if (-not $script:ManifestCorruptSaved) {
            $corrupt = "$ManifestPath.corrupt-$(Get-Date -Format 'yyyyMMddHHmmss')"
            Copy-Item -LiteralPath $ManifestPath -Destination $corrupt -Force -ErrorAction SilentlyContinue
            $script:ManifestCorruptSaved = $true
            Write-Host "[错误] 迁移账本解析失败，已另存为：$corrupt ($($_.Exception.Message))" -ForegroundColor Red
        }
        return @()
    }
}

function Save-MigrationManifest ($records) {
    if ($script:ManifestCorrupt) {
        Write-Host "[错误] 迁移账本已损坏，为防止覆盖原有记录，已拒绝写入。请先修复或移除：$ManifestPath" -ForegroundColor Red
        return $false
    }
    $arr = @($records | Where-Object { $_ })
    if ($arr.Count -eq 0) {
        Remove-Item -LiteralPath $ManifestPath -Force -ErrorAction SilentlyContinue
        return $true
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
    return $true
}

function Set-MigrationRecord ($record) {
    $existingList = @(Get-MigrationManifest)
    if ($script:ManifestCorrupt) {
        Write-Host "    [警告] 迁移账本已损坏，本次迁移记录未写入账本，请先修复原账本：$ManifestPath" -ForegroundColor Red
        return $false
    }
    $list = New-Object 'System.Collections.Generic.List[object]'
    foreach ($existing in $existingList) {
        if (-not (Test-SamePath $existing.SrcPath $record.SrcPath)) { $list.Add($existing) }
    }
    $list.Add($record)
    return (Save-MigrationManifest $list)
}

function Set-RecordField ($record, [string]$field, $value) {
    $record | Add-Member -NotePropertyName $field -NotePropertyValue $value -Force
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
# robocopy 复制 (/SJ /SL 按原样复制内部链接；不支持时回退 /XJ)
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
# 目标盘根目录初始化：仅授权 本人 / SYSTEM / Administrators
# ============================================================================
function Initialize-TargetRoot ([string]$root) {
    if (Test-PathEntry $root) { return $true }
    try {
        New-Item -ItemType Directory -Path $root -Force -ErrorAction Stop | Out-Null
    } catch {
        Write-Host "    [错误] 无法创建目标根目录 ${root}：$($_.Exception.Message)" -ForegroundColor Red
        return $false
    }
    if ($script:TargetUserSid) {
        & icacls.exe $root /grant:r "*S-1-5-18:(OI)(CI)F" "*S-1-5-32-544:(OI)(CI)F" "*$($script:TargetUserSid):(OI)(CI)F" /Q 2>&1 | Out-Null
        $c1 = $LASTEXITCODE
        & icacls.exe $root /inheritance:r /Q 2>&1 | Out-Null
        $c2 = $LASTEXITCODE
        if ($c1 -eq 0 -and $c2 -eq 0) {
            Write-Host "    已创建目标根目录 $root (仅授权 本人 / SYSTEM / Administrators)" -ForegroundColor DarkCyan
        } else {
            Write-Host "    [提示] 目标根目录权限收紧失败 (退出码 $c1 / $c2)，将沿用磁盘默认权限。" -ForegroundColor Yellow
        }
    }
    return $true
}

function Get-TargetRoot ([string]$letter) {
    if ($env:CDM_TARGET_ROOT) { return $env:CDM_TARGET_ROOT }
    return "$letter`:\$TargetRootName"
}

# ============================================================================
# 扫描可用 NTFS 目标盘符 (识别 SSD / HDD)
# ============================================================================
function Get-TargetDrives {
    $vols = Get-Volume | Where-Object {
        $_.DriveLetter -and
        $_.DriveType -eq 'Fixed' -and
        $_.FileSystemType -eq 'NTFS' -and
        $_.DriveLetter -ne 'C'
    } | Sort-Object DriveLetter

    $result = @()
    foreach ($v in $vols) {
        $dl = [string]$v.DriveLetter
        $freeGB = [math]::Round($v.SizeRemaining / 1GB, 2)
        $totalGB = [math]::Round($v.Size / 1GB, 2)
        $media = '未知类型'
        $isSsd = $false
        $part = Get-Partition -DriveLetter $dl -ErrorAction SilentlyContinue
        if ($part) {
            $disk = Get-PhysicalDisk -ErrorAction SilentlyContinue | Where-Object { $_.DeviceId -eq [string]$part.DiskNumber }
            if ($disk -and $disk.MediaType) {
                if ($disk.MediaType -eq 'SSD') { $media = 'SSD 固态硬盘'; $isSsd = $true }
                elseif ($disk.MediaType -eq 'HDD') { $media = 'HDD 机械硬盘' }
                else { $media = [string]$disk.MediaType }
            }
        }
        $result += [PSCustomObject]@{
            Letter    = $dl
            Media     = $media
            IsSsd     = $isSsd
            FreeBytes = [int64]$v.SizeRemaining
            FreeGB    = $freeGB
            TotalGB   = $totalGB
            Display   = "[$dl`:] NTFS | $media | 剩余 $freeGB GB / 总计 $totalGB GB"
        }
    }
    return ,$result
}

# ============================================================================
# 扫描当前用户目录下的大型文件夹
# ============================================================================
function Test-Excluded ([string]$name, $excludeSet) {
    if ($excludeSet.Contains($name)) { return $true }
    foreach ($pat in $ExcludePatterns) {
        if ($name -like $pat) { return $true }
    }
    return $false
}

function Scan-UserLargeFolders {
    $scanRoots = @(
        @{ Path = $env:USERPROFILE;  Tag = '用户根目录' },
        @{ Path = $env:LOCALAPPDATA; Tag = 'AppData\Local' },
        @{ Path = $env:APPDATA;      Tag = 'AppData\Roaming' }
    )
    $excludeSet = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    foreach ($ex in $ExcludeFolders) { [void]$excludeSet.Add($ex) }

    $candidates = @()
    foreach ($root in $scanRoots) {
        if (-not (Test-Path -LiteralPath $root.Path)) { continue }
        Write-Host "正在扫描: $($root.Path) ..." -ForegroundColor Cyan
        $dirs = Get-ChildItem -LiteralPath $root.Path -Directory -Force -ErrorAction SilentlyContinue
        foreach ($d in $dirs) {
            if (Test-Excluded $d.Name $excludeSet) { continue }
            if ($d.Attributes -band [System.IO.FileAttributes]::ReparsePoint) { continue }
            $stats = Get-DirStats $d.FullName
            $sizeMB = [math]::Round($stats.Bytes / 1MB, 1)
            if ($sizeMB -ge $MinSizeMB) {
                $candidates += [PSCustomObject]@{
                    Index   = 0
                    Name    = $d.Name
                    Tag     = $root.Tag
                    SrcPath = $d.FullName
                    Bytes   = $stats.Bytes
                    Links   = $stats.Links
                    SizeMB  = $sizeMB
                    SizeGB  = [math]::Round($stats.Bytes / 1GB, 2)
                }
            }
        }
    }
    $sorted = @($candidates | Sort-Object Bytes -Descending)
    $idx = 1
    foreach ($item in $sorted) { $item.Index = $idx; $idx++ }
    return ,$sorted
}

# ============================================================================
# 回滚：删除目标盘半成品 -> 备份改回原名；每一步都校验，失败时如实告知
# ============================================================================
function Undo-Migration ([string]$src, [string]$bakPath, [string]$dst, [string]$name) {
    if ($dst -and (Test-PathEntry $dst)) {
        if (-not (Remove-DirectoryForce $dst)) {
            Write-Host "    [提示] 目标盘半成品目录未删净，请稍后手动删除：$dst" -ForegroundColor Yellow
        }
    }
    if (Test-PathEntry $src) {
        Write-Host "    [回滚未完成] 原位置已被程序重新创建：$src" -ForegroundColor Red
        Write-Host "      原始数据完整保存在：$bakPath" -ForegroundColor Yellow
        Write-Host "      请关闭相关程序后：1) 确认 $src 中没有需要保留的新数据并删除它；2) 把备份目录改回原名 $name。" -ForegroundColor Yellow
        return $false
    }
    try {
        Rename-Item -LiteralPath $bakPath -NewName $name -ErrorAction Stop
    } catch {
        Write-Host "    [回滚未完成] 备份目录改回原名失败：$($_.Exception.Message)" -ForegroundColor Red
        Write-Host "      原始数据完整保存在：$bakPath ，请关闭相关程序后手动改回 $name。" -ForegroundColor Yellow
        return $false
    }
    Write-Host "    [已回滚] 原目录已恢复到原位置，未删除任何原始数据。" -ForegroundColor Yellow
    return $true
}

# ============================================================================
# 核心：零撕裂跨盘迁移
#   改名隔离 -> 统计 -> 复制 -> 四项校验 -> 建联接并校验指向 -> 写账本 -> (保留/删除) 备份
# ============================================================================
function Invoke-MigrateItem ($item, [string]$targetLetter) {
    $src = $item.SrcPath
    $name = $item.Name
    $subBucket = switch ($item.Tag) {
        '用户根目录'      { 'UserRoot' }
        'AppData\Local'   { 'Local' }
        'AppData\Roaming' { 'Roaming' }
        default           { 'Other' }
    }
    $root = Get-TargetRoot $targetLetter
    $dstBase = Join-Path $root $subBucket
    $dst = Join-Path $dstBase $name
    $bakName = "$name$BakSuffix"
    $bakPath = Join-Path (Split-Path -Path $src -Parent) $bakName

    Write-Host "`n----------------------------------------------------------------------------" -ForegroundColor DarkGray
    Write-Host "[*] 正在处理迁移: [$($item.Tag)] $name ($($item.SizeGB) GB)" -ForegroundColor Yellow
    Write-Host "    源路径  : $src"
    Write-Host "    目标路径: $dst"

    if ($name -in @('npm-cache', 'pnpm-cache')) {
        Write-Host "    [提示] npm/pnpm 缓存更推荐通过 npm/pnpm config 原生改路径，详见配套执行计划文档。" -ForegroundColor DarkCyan
    }

    if (-not (Test-PathEntry $src)) { Write-Host "    [跳过] 源目录不存在。" -ForegroundColor Yellow; return }
    [void](Get-MigrationManifest)
    if ($script:ManifestCorrupt) {
        Write-Host "    [中止] 迁移账本已损坏，请先修复或移走 $ManifestPath 后再执行迁移。" -ForegroundColor Red
        return
    }
    if (Test-IsReparsePoint $src) { Write-Host "    [跳过] 该目录已经是联接，无需重复处理。" -ForegroundColor Green; return }
    if (Test-PathEntry $dst) {
        Write-Host "    [跳过] 目标路径已存在 ($dst)，为防止覆盖数据已跳过，请手动检查。" -ForegroundColor Red
        return
    }
    if (Test-PathEntry $bakPath) {
        Write-Host "    [跳过] 发现已存在的备份目录 ($bakPath)，请先确认其来源并处理后再试。" -ForegroundColor Red
        return
    }

    # 目标盘文件系统与剩余空间 (预留 1GB)
    $dstVol = Get-Volume -DriveLetter $targetLetter -ErrorAction SilentlyContinue
    if (-not $dstVol -or $dstVol.FileSystemType -ne 'NTFS') {
        Write-Host "    [错误] 目标盘 $targetLetter`: 不是 NTFS 分区，无法安全迁移！" -ForegroundColor Red
        return
    }
    if (($item.Bytes + 1GB) -gt $dstVol.SizeRemaining) {
        $freeGB = [math]::Round($dstVol.SizeRemaining / 1GB, 2)
        Write-Host "    [错误] 目标盘 $targetLetter`: 剩余空间仅 $freeGB GB，不足以容纳 $($item.SizeGB) GB（需预留 1GB）！" -ForegroundColor Red
        return
    }

    if (-not (Confirm-And-StopProcesses $name @($src))) { return }

    # [1/5] 原子改名：零成本验证无文件锁，并防止复制期间被写入
    Write-Host "    [步骤 1/5] 正在验证文件独占并隔离原目录..." -ForegroundColor Cyan
    try {
        Rename-Item -LiteralPath $src -NewName $bakName -ErrorAction Stop
    } catch {
        Write-Host "    [跳过] 原目录无法重命名（通常是仍有程序占用其中的文件）：$($_.Exception.Message)" -ForegroundColor Red
        Write-Host "      原目录未做任何改动。请关闭相关软件、或重启电脑后优先运行本脚本。" -ForegroundColor Yellow
        return
    }

    # [2/5] 检测 AF_UNIX 残留套接字并统计源目录
    Write-Host "    [步骤 2/5] 正在检测异常套接字并统计源目录..." -ForegroundColor Cyan
    if (-not (Confirm-And-CleanAfUnixSockets $bakPath)) { Undo-Migration $src $bakPath $null $name | Out-Null; return }
    $srcStats = Get-DirStats $bakPath
    Write-Host "      源目录: $(Format-Stats $srcStats)"
    $ignoreLinks = $false
    if ($srcStats.Links -gt 0 -and -not $script:RoboSupportsSJ) {
        Write-Host "      [警告] 目录内含 $($srcStats.Links) 个联接/符号链接，而当前系统 robocopy 不支持 /SJ，迁移后这些链接将丢失！" -ForegroundColor Red
        $ans = Read-Host "      仍要继续吗？(Y 继续并放弃这些链接 / N 取消并恢复原状)"
        if ($ans -notmatch '^[Yy]$') { Undo-Migration $src $bakPath $null $name | Out-Null; return }
        $ignoreLinks = $true
    }

    # [3/5] 复制
    Write-Host "    [步骤 3/5] 正在跨盘复制到目标盘，请勿关闭窗口..." -ForegroundColor Cyan
    if (-not (Initialize-TargetRoot $root)) { Undo-Migration $src $bakPath $null $name | Out-Null; return }
    try {
        New-Item -ItemType Directory -Path $dstBase -Force -ErrorAction Stop | Out-Null
    } catch {
        Write-Host "    [错误] 无法创建目录 ${dstBase}：$($_.Exception.Message)" -ForegroundColor Red
        Undo-Migration $src $bakPath $null $name | Out-Null
        return
    }
    $logFile = New-LogFile 'migrate' $name
    Write-Host "      详细日志: $logFile" -ForegroundColor DarkGray
    $code = Invoke-RoboCopy $bakPath $dst $logFile
    if ($code -ge 8) {
        Write-Host "      [提示] 复制出现失败项 (退出码 $code)，正在重试一次..." -ForegroundColor Yellow
        Start-Sleep -Seconds 2
        $code = Invoke-RoboCopy $bakPath $dst $logFile
    }
    if ($code -ge 8) {
        Write-Host "    [错误] 复制失败 (退出码 $code)，详情见日志：$logFile" -ForegroundColor Red
        Undo-Migration $src $bakPath $dst $name | Out-Null
        return
    }

    # 复制结果校验
    $dstStats = Get-DirStats $dst
    Write-Host "      目标盘: $(Format-Stats $dstStats)"
    $verify = Compare-DirStats $srcStats $dstStats $ignoreLinks
    if ($verify -eq 'mismatch') {
        Write-Host "    [错误] 复制结果校验不一致，为保证数据安全正在回滚。详情见日志：$logFile" -ForegroundColor Red
        Undo-Migration $src $bakPath $dst $name | Out-Null
        return
    }
    if ($verify -eq 'partial') {
        Write-Host "      [警告] 存在无法读取的子目录，无法完成完整校验 (robocopy 已以备份模式复制)。" -ForegroundColor Yellow
        $ans = Read-Host "      是否仍然继续？C 盘备份会保留，可验收后再清理 (Y 继续 / N 回滚)"
        if ($ans -notmatch '^[Yy]$') { Undo-Migration $src $bakPath $dst $name | Out-Null; return }
    }

    # [4/5] 建立联接并校验指向
    Write-Host "    [步骤 4/5] 正在创建目录联接..." -ForegroundColor Cyan
    if (Test-PathEntry $src) {
        Write-Host "    [错误] 复制期间原位置被程序重新创建：$src" -ForegroundColor Red
        Undo-Migration $src $bakPath $dst $name | Out-Null
        return
    }
    try {
        New-Item -ItemType Junction -Path $src -Target $dst -ErrorAction Stop | Out-Null
    } catch {
        Write-Host "    [错误] 目录联接创建失败：$($_.Exception.Message)" -ForegroundColor Red
        Undo-Migration $src $bakPath $dst $name | Out-Null
        return
    }
    $actual = Get-JunctionTarget $src
    if (-not (Test-SamePath $actual $dst)) {
        Write-Host "    [错误] 联接指向校验失败 (实际: $actual)，正在回滚..." -ForegroundColor Red
        if (Remove-JunctionOnly $src) {
            Undo-Migration $src $bakPath $dst $name | Out-Null
        } else {
            Write-Host "      无法删除异常联接 $src ，原始数据完整保存在：$bakPath ，请手动处理。" -ForegroundColor Yellow
        }
        return
    }

    $record = [PSCustomObject]@{
        Name          = $name
        Tag           = $item.Tag
        SrcPath       = $src
        DstPath       = $dst
        BakPath       = $bakPath
        BackupState   = 'kept'
        VerifyState   = $verify
        SizeGB        = $item.SizeGB
        Files         = $srcStats.Files
        Bytes         = $srcStats.Bytes
        Links         = $srcStats.Links
        MigratedAt    = (Get-Date -Format 'yyyy-MM-dd HH:mm:ss')
        ExtraAction   = 'none'
        PrevConfigVal = ''
        ToolVersion   = 'v8'
    }
    Set-MigrationRecord $record | Out-Null

    # [5/5] 备份处理
    if ($KeepBackup) {
        Write-Host "    [步骤 5/5] 已按配置保留 C 盘备份。" -ForegroundColor Cyan
        Write-Host "    [成功] 已迁移并建立联接 (校验结果: $verify)。" -ForegroundColor Green
        Write-Host "      注意：C 盘原数据仍保留在 $bakPath ，空间尚未释放。" -ForegroundColor Yellow
        Write-Host "      请先打开相关软件确认运行正常，再回到主菜单输入 C 清理备份。" -ForegroundColor Yellow
    } else {
        Write-Host "    [步骤 5/5] 正在删除 C 盘备份以释放空间..." -ForegroundColor Cyan
        if (Remove-DirectoryForce $bakPath) {
            Set-RecordField $record 'BakPath' ''
            Set-RecordField $record 'BackupState' 'deleted'
            Set-MigrationRecord $record | Out-Null
            Write-Host "    [成功] 已迁移、建立联接并释放约 $($item.SizeGB) GB (校验结果: $verify)。" -ForegroundColor Green
        } else {
            Write-Host "    [基本成功] 迁移与联接已生效，但备份未删净，可稍后在主菜单输入 C 重试清理：$bakPath" -ForegroundColor Yellow
        }
    }
}

# ============================================================================
# 清理已验收的 C 盘备份 (删除前再次校验联接指向与目标数据)
# ============================================================================
function Get-PendingBackups {
    return @(Get-MigrationManifest | Where-Object { $_.BakPath -and (Test-PathEntry ([string]$_.BakPath)) })
}

function Invoke-CleanBackups {
    $pending = @(Get-PendingBackups)
    if ($pending.Count -eq 0) {
        Write-Host "`n[提示] 没有待清理的迁移备份。" -ForegroundColor Green
        Read-Host "按回车键返回主菜单" | Out-Null
        return
    }
    Write-Host "`n[待清理的 C 盘迁移备份]" -ForegroundColor Yellow
    $rows = @()
    $idx = 1
    foreach ($r in $pending) {
        $target = Get-JunctionTarget $r.SrcPath
        $ok = (Test-SamePath $target $r.DstPath) -and (Test-PathEntry $r.DstPath)
        $state = if ($ok) { '映射正常' } else { '映射异常(禁止清理)' }
        Write-Host (" [{0,-2}] {1,-8} {2,-18} {3}  (迁移于 {4})" -f $idx, "$($r.SizeGB) GB", $state, $r.BakPath, $r.MigratedAt)
        $rows += [PSCustomObject]@{ Index = $idx; Record = $r; Ok = $ok }
        $idx++
    }
    $sel = (Read-Host "`n输入编号 (逗号分隔) / ALL 清理全部映射正常的备份 / 直接回车返回").Trim()
    if (-not $sel) { return }
    $chosen = @()
    if ($sel -match '^(ALL|all)$') {
        $chosen = @($rows | Where-Object { $_.Ok })
    } else {
        foreach ($t in @($sel -split '[,\s]+' | Where-Object { $_ -match '^\d+$' } | Select-Object -Unique)) {
            $row = $rows | Where-Object { $_.Index -eq [int]$t } | Select-Object -First 1
            if ($row) { $chosen += $row } else { Write-Host "[警告] 未找到编号 [$t]，已跳过。" -ForegroundColor Yellow }
        }
    }
    if ($chosen.Count -eq 0) { Read-Host "没有可清理的项，按回车键返回" | Out-Null; return }
    $confirm = Read-Host "删除后不可恢复。确认已验证相关软件运行正常，删除选中的 $($chosen.Count) 个备份吗？(Y/N)"
    if ($confirm -notmatch '^[Yy]$') { return }

    foreach ($row in $chosen) {
        $r = $row.Record
        if (-not $row.Ok) {
            Write-Host "[跳过] $($r.Name)：联接未指向账本记录的目标目录或目标数据不存在，禁止删除备份。" -ForegroundColor Red
            continue
        }
        Write-Host "正在删除备份: $($r.BakPath) ..." -ForegroundColor Cyan
        if (Remove-DirectoryForce $r.BakPath) {
            Set-RecordField $r 'BakPath' ''
            Set-RecordField $r 'BackupState' 'deleted'
            Set-RecordField $r 'BackupDeletedAt' (Get-Date -Format 'yyyy-MM-dd HH:mm:ss')
            Set-MigrationRecord $r | Out-Null
            Write-Host "[成功] 已释放约 $($r.SizeGB) GB。" -ForegroundColor Green
        } else {
            Write-Host "[未删净] 请关闭相关程序后重试，或手动删除：$($r.BakPath)" -ForegroundColor Yellow
        }
    }
    Read-Host "`n备份清理完成，按回车键返回主菜单" | Out-Null
}

# ============================================================================
# 安全垃圾文件扫描与清理 (含更新包缓存 / Temp / 崩溃日志 / 浏览器缓存 / 着色器等)
# 原则：只清空明确安全的缓存内容，保留目录本身，绝不触碰文档/下载/登录态/密码/书签
# ============================================================================
function Scan-JunkCategories {
    $categories = New-Object 'System.Collections.Generic.List[object]'
    $winDir = $env:SystemRoot

    $addDirCategory = {
        param([string]$name, [string]$note, [string[]]$paths)
        $valid = New-Object 'System.Collections.Generic.List[string]'
        $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
        $bytes = 0L; $files = 0L
        foreach ($p in $paths) {
            if (-not $p -or -not (Test-PathEntry $p)) { continue }
            if (Test-IsReparsePoint $p) { continue }
            $norm = ConvertTo-NormalPath $p
            if (-not $seen.Add($norm)) { continue }
            $st = Get-DirStats $norm
            if ($st.Bytes -gt 0 -or $st.Files -gt 0) {
                $valid.Add($norm)
                $bytes += $st.Bytes
                $files += $st.Files
            }
        }
        if ($valid.Count -gt 0) {
            $categories.Add([PSCustomObject]@{
                Index  = 0
                Name   = $name
                Mode   = 'dir'
                Paths  = $valid.ToArray()
                Files  = $files
                Bytes  = $bytes
                SizeMB = [math]::Round($bytes / 1MB, 1)
                SizeGB = [math]::Round($bytes / 1GB, 2)
                Note   = $note
            })
        }
    }

    # 1. 软件更新包与安装缓存 (xxx-updater / SquirrelTemp / Toolbox\download)
    $updaterPaths = New-Object 'System.Collections.Generic.List[string]'
    foreach ($root in @($env:LOCALAPPDATA, $env:APPDATA)) {
        if (-not $root -or -not (Test-Path -LiteralPath $root)) { continue }
        foreach ($d in @(Get-ChildItem -LiteralPath $root -Directory -Force -ErrorAction SilentlyContinue)) {
            if (($d.Name -like '*-updater') -or ($d.Name -ieq 'SquirrelTemp')) { $updaterPaths.Add($d.FullName) }
        }
    }
    if ($env:LOCALAPPDATA) { $updaterPaths.Add((Join-Path $env:LOCALAPPDATA 'JetBrains\Toolbox\download')) }
    & $addDirCategory '软件更新包/安装缓存' '*-updater / SquirrelTemp / Toolbox\download 等历史安装包' $updaterPaths.ToArray()

    # 2. 用户临时文件 (%TEMP%)
    $userTempPaths = @($env:TEMP, (Join-Path $env:LOCALAPPDATA 'Temp'))
    & $addDirCategory '用户临时文件 (%TEMP%)' '当前用户临时文件，被占用文件将自动跳过' $userTempPaths

    # 3. Windows 系统临时文件
    if ($winDir) {
        & $addDirCategory 'Windows 系统临时文件' 'C:\Windows\Temp 下的系统临时文件' @((Join-Path $winDir 'Temp'))
    }

    # 4. 程序崩溃转储日志
    $dumpPaths = @((Join-Path $env:LOCALAPPDATA 'CrashDumps'))
    if ($winDir) { $dumpPaths += (Join-Path $winDir 'Minidump') }
    & $addDirCategory '崩溃转储日志' 'CrashDumps / Minidump，闪退或蓝屏诊断文件' $dumpPaths

    # 5. 主流浏览器静态缓存 (仅 Cache / Code Cache / GPUCache，不动 Cookie / 密码 / 书签 / 历史)
    $browserCachePaths = New-Object 'System.Collections.Generic.List[string]'
    $browserRoots = @(
        (Join-Path $env:LOCALAPPDATA 'Google\Chrome\User Data'),
        (Join-Path $env:LOCALAPPDATA 'Microsoft\Edge\User Data'),
        (Join-Path $env:LOCALAPPDATA 'BraveSoftware\Brave-Browser\User Data')
    )
    foreach ($br in $browserRoots) {
        if (-not (Test-Path -LiteralPath $br)) { continue }
        foreach ($prof in @(Get-ChildItem -LiteralPath $br -Directory -Force -ErrorAction SilentlyContinue)) {
            if ($prof.Name -eq 'Default' -or $prof.Name -like 'Profile *') {
                foreach ($sub in @('Cache\Cache_Data', 'Code Cache', 'GPUCache')) {
                    $cp = Join-Path $prof.FullName $sub
                    if (Test-Path -LiteralPath $cp) { $browserCachePaths.Add($cp) }
                }
            }
        }
    }
    & $addDirCategory '浏览器静态缓存' 'Chrome/Edge/Brave 网页缓存(保留登录态/密码/书签，建议先关浏览器)' $browserCachePaths.ToArray()

    # 6. Windows 更新下载缓存 (仅 Download 目录，不动 DataStore)
    if ($winDir) {
        & $addDirCategory 'Windows 更新下载缓存' 'SoftwareDistribution\Download 历史更新包(不动更新记录)' @((Join-Path $winDir 'SoftwareDistribution\Download'))
    }

    # 7. 显卡与 DirectX 着色器缓存
    $shaderPaths = @(
        (Join-Path $env:LOCALAPPDATA 'D3DSCache'),
        (Join-Path $env:LOCALAPPDATA 'NVIDIA\DXCache'),
        (Join-Path $env:LOCALAPPDATA 'NVIDIA\GLCache'),
        (Join-Path $env:LOCALAPPDATA 'AMD\DxCache')
    )
    & $addDirCategory '显卡/DirectX 着色器缓存' '图形驱动自动重建(首次启动游戏可能短时重新编译)' $shaderPaths

    # 8. Windows 缩略图缓存 (仅 thumbcache_*.db)
    $expDir = Join-Path $env:LOCALAPPDATA 'Microsoft\Windows\Explorer'
    if (Test-Path -LiteralPath $expDir) {
        $thumbs = @(Get-ChildItem -LiteralPath $expDir -Filter 'thumbcache_*.db' -File -Force -ErrorAction SilentlyContinue)
        if ($thumbs.Count -gt 0) {
            $tBytes = ($thumbs | Measure-Object -Property Length -Sum).Sum
            if ($tBytes -gt 0) {
                $categories.Add([PSCustomObject]@{
                    Index  = 0
                    Name   = 'Windows 缩略图缓存'
                    Mode   = 'files'
                    Paths  = @($thumbs | ForEach-Object { $_.FullName })
                    Files  = $thumbs.Count
                    Bytes  = [int64]$tBytes
                    SizeMB = [math]::Round($tBytes / 1MB, 1)
                    SizeGB = [math]::Round($tBytes / 1GB, 2)
                    Note   = 'Explorer\thumbcache_*.db，系统按需自动重建'
                })
            }
        }
    }

    $sorted = @($categories | Sort-Object Bytes -Descending)
    $idx = 1
    foreach ($c in $sorted) { $c.Index = $idx; $idx++ }
    return $sorted
}

function Invoke-CleanJunk {
    Write-Host "`n正在高速扫描可安全清理的垃圾与缓存..." -ForegroundColor Cyan
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $items = @(Scan-JunkCategories)
    $sw.Stop()

    if ($items.Count -eq 0) {
        Write-Host "[太棒了] 未发现可清理的垃圾或缓存文件（耗时 $($sw.ElapsedMilliseconds) ms）！" -ForegroundColor Green
        Read-Host "`n按回车键返回主菜单" | Out-Null
        return
    }

    $totalBytes = ($items | Measure-Object -Property Bytes -Sum).Sum
    $totalStr = if ($totalBytes -ge 1GB) { "$([math]::Round($totalBytes / 1GB, 2)) GB" } else { "$([math]::Round($totalBytes / 1MB, 1)) MB" }
    Write-Host "`n[安全垃圾文件扫描结果] 共 $($items.Count) 类，合计约 $totalStr（扫描耗时 $($sw.ElapsedMilliseconds) ms）：" -ForegroundColor Yellow
    Write-Host (" {0,-4} {1,-10} {2,-8} {3,-24} {4}" -f "编号", "可释放", "文件数", "分类", "说明") -ForegroundColor Yellow
    Write-Host " ---------------------------------------------------------------------------"
    foreach ($c in $items) {
        $sizeStr = if ($c.SizeGB -ge 1) { "$($c.SizeGB) GB" } else { "$($c.SizeMB) MB" }
        Write-Host (" [{0,-2}] {1,-10} {2,-8} {3,-24} {4}" -f $c.Index, $sizeStr, $c.Files, $c.Name, $c.Note)
    }
    Write-Host "`n 说明：所有清理均只删除缓存内容、保留目录结构、不穿透内部联接；被占用文件会自动跳过。" -ForegroundColor Gray

    $sel = (Read-Host "输入编号 (逗号分隔，如 1,2,3) / 输入 ALL 清理全部 / 输入 D 查看具体路径 / 直接回车返回").Trim()
    if (-not $sel) { return }
    if ($sel -match '^(D|d)$') {
        foreach ($c in $items) {
            Write-Host "`n [$($c.Index)] $($c.Name) ($($c.SizeMB) MB):" -ForegroundColor Yellow
            if ($c.Mode -eq 'files') {
                Write-Host "   - $($c.Paths.Count) 个文件位于 $(Split-Path $c.Paths[0] -Parent)" -ForegroundColor Gray
            } else {
                foreach ($p in ($c.Paths | Select-Object -First 8)) { Write-Host "   - $p" -ForegroundColor Gray }
                if ($c.Paths.Count -gt 8) { Write-Host "   ... 等共 $($c.Paths.Count) 个目录" -ForegroundColor DarkGray }
            }
        }
        $sel = (Read-Host "`n输入编号 (逗号分隔) / 输入 ALL 清理全部 / 直接回车返回").Trim()
        if (-not $sel) { return }
    }

    $chosen = @()
    if ($sel -match '^(ALL|all)$') {
        $chosen = $items
    } else {
        foreach ($t in @($sel -split '[,\s]+' | Where-Object { $_ -match '^\d+$' } | Select-Object -Unique)) {
            $row = $items | Where-Object { $_.Index -eq [int]$t } | Select-Object -First 1
            if ($row) { $chosen += $row } else { Write-Host "[警告] 未找到编号 [$t]，已跳过。" -ForegroundColor Yellow }
        }
    }
    if ($chosen.Count -eq 0) { Read-Host "未选中有效项，按回车键返回" | Out-Null; return }

    $selBytes = ($chosen | Measure-Object -Property Bytes -Sum).Sum
    $selStr = if ($selBytes -ge 1GB) { "$([math]::Round($selBytes / 1GB, 2)) GB" } else { "$([math]::Round($selBytes / 1MB, 1)) MB" }
    $confirm = Read-Host "确认清理选中的 $($chosen.Count) 类垃圾文件（预计释放约 $selStr）吗？(Y/N)"
    if ($confirm -notmatch '^[Yy]$') { return }

    $freedBytes = 0L
    foreach ($c in $chosen) {
        Write-Host "正在清理: $($c.Name) ..." -ForegroundColor Cyan
        $catFreed = 0L; $allOk = $true
        if ($c.Mode -eq 'files') {
            foreach ($fp in $c.Paths) {
                $len = 0L
                try { $len = (Get-Item -LiteralPath $fp -Force -ErrorAction Stop).Length } catch {}
                try {
                    [System.IO.File]::Delete((ConvertTo-LongPath $fp))
                    $catFreed += $len
                } catch { $allOk = $false }
            }
        } else {
            foreach ($dp in $c.Paths) {
                $before = (Get-DirStats $dp).Bytes
                $ok = Clear-DirectoryContents $dp
                if (-not $ok) { $allOk = $false }
                $after = (Get-DirStats $dp).Bytes
                $catFreed += [math]::Max(0L, ($before - $after))
            }
        }
        $freedBytes += $catFreed
        $catStr = if ($catFreed -ge 1GB) { "$([math]::Round($catFreed / 1GB, 2)) GB" } else { "$([math]::Round($catFreed / 1MB, 1)) MB" }
        if ($allOk) {
            Write-Host "  [成功] 已清空，释放 $catStr。" -ForegroundColor Green
        } else {
            Write-Host "  [已跳过占用项] 已释放 $catStr，少量正在使用的文件已安全跳过。" -ForegroundColor Yellow
        }
    }
    $freedStr = if ($freedBytes -ge 1GB) { "$([math]::Round($freedBytes / 1GB, 2)) GB" } else { "$([math]::Round($freedBytes / 1MB, 1)) MB" }
    Write-Host "`n[完成] 垃圾清理完成，本次共释放约 $freedStr。" -ForegroundColor Green
    Read-Host "按回车键返回主菜单" | Out-Null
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
Write-Host "============================================================================" -ForegroundColor Cyan
Write-Host "             C盘用户目录大户智能扫描与动态映射工具 v8 (校验加固版)" -ForegroundColor Cyan
Write-Host "============================================================================" -ForegroundColor Cyan
if (-not (Confirm-TargetUser)) {
    Write-Host "已取消。" -ForegroundColor Yellow
    exit 0
}
$script:IsElevated = Test-IsElevated
$script:TargetUserSid = Get-ProfileSid
$script:RoboSupportsSJ = Test-RoboSupportsSJ
if (-not $script:RoboSupportsSJ) {
    Write-Host "[提示] 当前系统 robocopy 不支持 /SJ，含内部链接的目录迁移前会单独确认。" -ForegroundColor Yellow
    Start-Sleep -Seconds 2
}

$drives = Get-TargetDrives
if ($drives.Count -eq 0) {
    Write-Host "[错误] 未检测到除 C 盘以外的可用本地 NTFS 磁盘！" -ForegroundColor Red
    exit 1
}

$selectedDrive = ($drives | Where-Object { $_.IsSsd } | Sort-Object FreeGB -Descending | Select-Object -First 1)
if (-not $selectedDrive) {
    $selectedDrive = ($drives | Sort-Object FreeGB -Descending | Select-Object -First 1)
}

$items = Scan-UserLargeFolders

while ($true) {
    Clear-Host
    $drives = Get-TargetDrives
    $refreshedSelected = $drives | Where-Object { $_.Letter -eq $selectedDrive.Letter } | Select-Object -First 1
    if ($refreshedSelected) { $selectedDrive = $refreshedSelected }

    $manifestCount = @(Get-MigrationManifest).Count
    $pendingCount = @(Get-PendingBackups).Count
    $logFiles = @(Get-LogFiles)
    $logMB = if ($logFiles.Count -gt 0) { [math]::Round((($logFiles | Measure-Object -Property Length -Sum).Sum) / 1MB, 1) } else { 0 }
    Write-Host "============================================================================" -ForegroundColor Cyan
    Write-Host "             C盘用户目录大户智能扫描与动态映射工具 v8 (校验加固版)" -ForegroundColor Cyan
    Write-Host "============================================================================" -ForegroundColor Cyan
    Write-Host " 当前目标用户: $env:USERNAME ($env:USERPROFILE)"
    Write-Host " [可用目标磁盘 (仅 NTFS)]" -ForegroundColor Yellow
    foreach ($d in $drives) {
        if ($d.Letter -eq $selectedDrive.Letter) {
            Write-Host "   * $($d.Display)  <-- [当前默认目标]" -ForegroundColor Green
        } else {
            Write-Host "     $($d.Display)"
        }
    }
    Write-Host "----------------------------------------------------------------------------"
    Write-Host " 迁移账本: 已记录 $manifestCount 项 | 待清理备份: $pendingCount 项 | 日志: $($logFiles.Count) 份 ($logMB MB)" -ForegroundColor DarkCyan
    Write-Host "----------------------------------------------------------------------------"
    if ($items.Count -eq 0) {
        Write-Host "`n [太棒了] 未发现大于 $MinSizeMB MB 的可迁移目录（或均已完成映射）！" -ForegroundColor Green
    } else {
        Write-Host (" {0,-4} {1,-10} {2,-16} {3}" -f "编号", "占用大小", "所属位置", "目录名称") -ForegroundColor Yellow
        Write-Host " ---------------------------------------------------------------------------"
        foreach ($it in $items) {
            $sizeStr = if ($it.SizeGB -ge 1) { "$($it.SizeGB) GB" } else { "$($it.SizeMB) MB" }
            $linkTip = if ($it.Links -gt 0) { "  (含 $($it.Links) 个内部链接)" } else { '' }
            Write-Host (" [{0,-2}] {1,-10} {2,-16} {3}{4}" -f $it.Index, $sizeStr, $it.Tag, $it.Name, $linkTip)
        }
    }
    Write-Host "============================================================================" -ForegroundColor Cyan
    Write-Host " 操作指令说明：" -ForegroundColor Yellow
    Write-Host "   - 输入编号选择迁移 (支持多选，逗号分隔，如: 1,2,4 )"
    Write-Host "   - 输入 ALL  : 一键迁移上方列出的全部目录至 $(Get-TargetRoot $selectedDrive.Letter)\"
    Write-Host "   - 输入 C    : 验收后清理 C 盘迁移备份 (释放空间)"
    Write-Host "   - 输入 G    : 安全垃圾文件扫描与清理 (更新包 / Temp / 浏览器缓存 / 崩溃日志等)"
    Write-Host "   - 输入 L    : 清理迁移/还原日志文件"
    Write-Host "   - 输入 T    : 切换目标驱动器盘符"
    Write-Host "   - 输入 E    : 查看当前排除列表"
    Write-Host "   - 输入 R    : 重新扫描 C 盘目录"
    Write-Host "   - 输入 Q    : 退出脚本"
    Write-Host "============================================================================" -ForegroundColor Cyan
    $cmdInput = (Read-Host "请输入操作指令或编号").Trim()

    if ($cmdInput -match '^(Q|q|0)$') { break }
    elseif ($cmdInput -match '^(R|r)$') {
        $items = Scan-UserLargeFolders
        continue
    }
    elseif ($cmdInput -match '^(C|c)$') {
        Invoke-CleanBackups
        continue
    }
    elseif ($cmdInput -match '^(G|g|U|u)$') {
        Invoke-CleanJunk
        continue
    }
    elseif ($cmdInput -match '^(L|l)$') {
        Invoke-CleanLogs
        continue
    }
    elseif ($cmdInput -match '^(E|e)$') {
        Write-Host "`n[精确排除] (如需调整，可用记事本打开本 .bat 修改 `$ExcludeFolders):" -ForegroundColor Yellow
        Write-Host ($ExcludeFolders -join ', ') -ForegroundColor Gray
        Write-Host "`n[通配排除] (`$ExcludePatterns):" -ForegroundColor Yellow
        Write-Host ($ExcludePatterns -join ', ') -ForegroundColor Gray
        Read-Host "`n按回车键返回主菜单" | Out-Null
        continue
    }
    elseif ($cmdInput -match '^(T|t)$') {
        $newLetter = (Read-Host "请输入新的目标盘符字母 (例如 D 或 E)").Trim().TrimEnd(':').ToUpper()
        $found = $drives | Where-Object { $_.Letter -eq $newLetter } | Select-Object -First 1
        if ($found) {
            $selectedDrive = $found
            Write-Host "[成功] 已切换目标盘符为: $($selectedDrive.Display)" -ForegroundColor Green
        } else {
            Write-Host "[错误] 无效或非 NTFS 的目标盘符: $newLetter" -ForegroundColor Red
        }
        Start-Sleep -Seconds 1
        continue
    }
    elseif ($cmdInput -match '^(ALL|all)$') {
        if ($items.Count -eq 0) { continue }
        $confirm = Read-Host "确认将以上全部 $($items.Count) 个目录迁移至 $(Get-TargetRoot $selectedDrive.Letter)\ ? (Y/N)"
        if ($confirm -match '^[Yy]$') {
            foreach ($it in $items) { Invoke-MigrateItem $it $selectedDrive.Letter }
            Read-Host "`n批量迁移执行完毕，按回车键刷新列表" | Out-Null
            $items = Scan-UserLargeFolders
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
            $targetItem = $items | Where-Object { $_.Index -eq $num } | Select-Object -First 1
            if ($targetItem) {
                Invoke-MigrateItem $targetItem $selectedDrive.Letter
            } else {
                Write-Host "[警告] 未找到编号 [$num]，已跳过。" -ForegroundColor Yellow
            }
        }
        Read-Host "`n选定任务处理完成，按回车键刷新列表" | Out-Null
        $items = Scan-UserLargeFolders
    }
}
