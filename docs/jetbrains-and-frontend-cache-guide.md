# JetBrains 全家桶与前端包管理器缓存迁移指南

> 本文档为通用参考手册，所有路径均使用 PowerShell 环境变量（`$env:LOCALAPPDATA` / `$env:APPDATA`），可直接复制执行。
> 如需图形化交互批量迁移、自动校验与一键还原，推荐直接使用仓库根目录的 [`1_C盘大户智能迁移工具.bat`](../1_C盘大户智能迁移工具.bat) 与 [`2_C盘映射逆向还原工具.bat`](../2_C盘映射逆向还原工具.bat)。

---

## 1. 背景与原则

通过 **JetBrains Toolbox** 安装的 IDE（IntelliJ IDEA、PyCharm、WebStorm、DataGrip 等）以及前端包管理器（npm / pnpm），其缓存、索引、插件与配置文件默认存放在 C 盘用户目录下：

* **JetBrains 缓存与索引目录**：`$env:LOCALAPPDATA\JetBrains`
* **JetBrains 配置与插件目录**：`$env:APPDATA\JetBrains`
* **前端包管理器缓存目录**：`$env:LOCALAPPDATA\npm-cache`、`$env:LOCALAPPDATA\pnpm-cache`、`$env:LOCALAPPDATA\pnpm\store`

> [!IMPORTANT]
> 本手册采用 **先清理 -> 原子重命名隔离 -> 纯复制校验 -> 建立目录联接 -> 验收后再删备份** 策略，严禁直接使用资源管理器跨盘“剪切”数十 GB 目录，避免中途遇文件锁定导致数据撕裂。

---

## 2. 第一部分：JetBrains 全家桶目录迁移

### 阶段一：安全退出所有 JetBrains 进程

1. 保存并关闭所有 JetBrains IDE 窗口。
2. 右键任务栏右下角托盘中的 **JetBrains Toolbox** 图标，选择 **退出（Exit）**。
3. 打开 PowerShell 核查并结束残留进程：

```powershell
Get-Process jetbrains-toolbox, idea64, pycharm64, webstorm64, datagrip64, goland64, clion64, rider64, fsnotifier, jcef_helper -ErrorAction SilentlyContinue | Format-Table Id, ProcessName
```

如有输出残留进程，确认代码已保存后可执行：

```powershell
Get-Process jetbrains-toolbox, idea64, pycharm64, webstorm64, datagrip64, goland64, clion64, rider64, fsnotifier, jcef_helper -ErrorAction SilentlyContinue | Stop-Process -Force
```

### 阶段二：迁移前清理历史无用缓存（推荐）

1. **清理 Toolbox 历史安装包缓存**：清空 `$env:LOCALAPPDATA\JetBrains\Toolbox\download`。
2. **清理不再使用的旧大版本目录**：在 `$env:LOCALAPPDATA\JetBrains` 与 `$env:APPDATA\JetBrains` 中删除已废弃的旧版本目录，仅保留当前在用版本。
3. **清理 Toolbox 残留的 `AF_UNIX` 空套接字文件**：Windows 底层不支持复制 `AF_UNIX` 套接字（会导致 `robocopy` 报 `ERROR 0`），迁移前可先清理：

```powershell
Get-ChildItem "$env:LOCALAPPDATA\JetBrains\Toolbox\cache\s-*" -Force -ErrorAction SilentlyContinue |
  Where-Object { ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -and -not $_.LinkType -and $_.Length -eq 0 } |
  Remove-Item -Force
```

> 使用仓库中的 `1_C盘大户智能迁移工具.bat` 时，脚本会自动检测此类 `AF_UNIX` 套接字并提示一键清理。

### 阶段三：安全复制到目标盘并建立目录联接

> [!TIP]
> 以下示例目标盘以 `D:\JetBrainsData` 为例（如目标盘为 `E:` 且为 SSD，推荐替换为 `E:\JetBrainsData`）。`New-Item -ItemType Junction` 创建 NTFS 目录联接无需管理员权限；`robocopy` 使用 `/SJ /SL` 按原样复制内部联接与符号链接。

```powershell
# 1. 原子重命名隔离（若报拒绝访问说明仍有进程占用，原数据 100% 不受影响）
Rename-Item "$env:LOCALAPPDATA\JetBrains" "JetBrains.bak"
Rename-Item "$env:APPDATA\JetBrains" "JetBrains.bak"

# 2. robocopy 跨盘复制（核对摘要中 Failed 均为 0）
$targetRoot = "D:\JetBrainsData"
New-Item -ItemType Directory -Path $targetRoot -Force | Out-Null
robocopy "$env:LOCALAPPDATA\JetBrains.bak" "$targetRoot\Local" /E /COPY:DAT /DCOPY:DAT /SJ /SL /R:2 /W:2 /MT:8
robocopy "$env:APPDATA\JetBrains.bak" "$targetRoot\Roaming" /E /COPY:DAT /DCOPY:DAT /SJ /SL /R:2 /W:2 /MT:8

# 3. 创建目录联接（Junction）
New-Item -ItemType Junction -Path "$env:LOCALAPPDATA\JetBrains" -Target "$targetRoot\Local"
New-Item -ItemType Junction -Path "$env:APPDATA\JetBrains" -Target "$targetRoot\Roaming"
```

### 阶段四：验收与释放空间

1. 启动 **JetBrains Toolbox** 与常用 IDE，确认已装 IDE 列表、插件、快捷键、主题与最近项目均正常。
2. 在 Toolbox -> 设置 -> **工具安装位置（Tools install location）** 中，如仍在 C 盘（默认 `%LOCALAPPDATA%\Programs`），建议顺手改到目标盘（如 `D:\JetBrainsData\Apps`）。
3. 确认一切正常后，删除 `.bak` 备份彻底释放 C 盘空间：

```powershell
Remove-Item "$env:LOCALAPPDATA\JetBrains.bak" -Recurse -Force
Remove-Item "$env:APPDATA\JetBrains.bak" -Recurse -Force
```

> [!NOTE]
> * **秒级回滚**：如验收异常，先关闭所有 JetBrains 进程，仅删除两个 Junction（`[IO.Directory]::Delete("$env:LOCALAPPDATA\JetBrains", $false)` 与 `[IO.Directory]::Delete("$env:APPDATA\JetBrains", $false)`），再把 `JetBrains.bak` 改回 `JetBrains`。
> * **不依赖联接的替代方案**：单个 IDE 也可通过 `Help -> Edit Custom Properties`（`idea.properties`）配置 `idea.system.path` 和 `idea.config.path`，但需逐个 IDE 维护且不含 Toolbox 自身数据。

---

## 3. 第二部分：前端包管理器缓存迁移（npm / pnpm）

前端包管理器支持原生配置改路径，无需建目录联接：

### 关键概念

* **`npm-cache`**：由 `npm config set cache` 控制。建议**不加 `--global`**（写入用户级 `~/.npmrc`），即使用 `nvm` / `fnm` / `volta` 切换 Node 版本也持续生效。
* **`pnpm-cache` vs `pnpm-store`**：
  * `$env:LOCALAPPDATA\pnpm-cache` 是 pnpm 的**元数据与 dlx 缓存（`cache-dir`）**；
  * `$env:LOCALAPPDATA\pnpm\store` 才是依赖包硬链接仓库（`store-dir`）。
  * **同盘硬链接原则**：pnpm 依赖 NTFS 同盘硬链接。请将 `store-dir` 放到**与代码项目相同的盘符**（例如代码在 `E:` 盘就放 `E:\DevCache\pnpm-store`）；如果之前代码在 `E:` 盘、旧 store 在 `C:` 盘，跨盘本就无法硬链接，已有项目的 `node_modules` 实际为完整副本，因此删除旧 C 盘 store 不会破坏已有项目。
  * **`pnpm config set --global`**：不加 `--global` 写入 `~/.npmrc`，加 `--global` 写入 pnpm 专属全局配置文件（`%LOCALAPPDATA%\pnpm\rc`），与 npm 解耦且全局统一生效。

### 执行步骤

```powershell
# 1. 清理并迁移 npm 缓存（写入用户级 ~/.npmrc）
npm cache clean --force
npm config set cache "D:\DevCache\npm-cache"

# 2. 清理并迁移 pnpm 缓存与仓库（store-dir 建议放在代码项目所在盘符）
pnpm store prune
pnpm config set cache-dir "D:\DevCache\pnpm-cache" --global
pnpm config set store-dir "E:\DevCache\pnpm-store" --global

# 3. 清理 C 盘残留旧缓存目录
Remove-Item "$env:LOCALAPPDATA\npm-cache" -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item "$env:LOCALAPPDATA\pnpm-cache" -Recurse -Force -ErrorAction SilentlyContinue
# 如需一并清理旧 pnpm store（确认项目可正常重装依赖）：
# Remove-Item "$env:LOCALAPPDATA\pnpm\store" -Recurse -Force -ErrorAction SilentlyContinue

# 4. 验证配置生效
npm config get cache
pnpm config get cache-dir --global
pnpm store path
```

> [!IMPORTANT]
> 变更 `pnpm store-dir` 后，已有项目首次执行 `pnpm install` 时会提示 `ERR_PNPM_UNEXPECTED_STORE`。在该项目下删除 `node_modules` 重新 `pnpm install`（或运行 `pnpm install --force`）即可与新 store 建立同盘硬链接。
