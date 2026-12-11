# win-cdrive-migrator

> 零依赖、零撕裂的 Windows C 盘用户目录大户智能迁移与一键逆向还原工具（基于原生 NTFS 目录联接 Junction + `robocopy` 四项校验）。

很多 Windows 桌面软件与开发工具（JetBrains 全家桶、微信、QQ、Chrome、Apifox 等）默认把数 GB 甚至几十 GB 的缓存、索引、插件与数据堆在 `C:\Users\<用户名>\AppData\` 下。手动跨盘“剪切”极易因文件锁定导致 C/D 盘数据各留一半；普通的迁移脚本又往往缺少校验、容易在 PowerShell 5.1 下踩坑。

本工具以**数据安全与可逆性**为第一原则，提供单文件 `.bat`（内置 UTF-8 PowerShell 脚本），开箱即用、无需安装任何运行环境。

---

## 核心特性

- **零数据撕裂迁移**：先同盘原子改名隔离（零成本验证无进程占用）→ `robocopy` 纯复制 → **目录数 / 文件数 / 字节数 / 链接数**四项一致性校验 → 创建原生 NTFS Junction → 默认保留 C 盘备份，等你打开软件验收正常后再按 **`C`** 释放空间。
- **对称一键逆向还原**：配套还原工具读取统一迁移账本，还原前先校验 C 盘联接真实指向、同盘原子改名隔离目标盘防并发写入，同样经过四项校验后再原子切换回 C 盘。
- **自动识别目标盘介质**：自动筛选本机 NTFS 非 C 盘，标注 **SSD 固态 / HDD 机械**与剩余空间，默认优先推荐剩余空间最大的 SSD，也支持按 **`T`** 随时切换目标盘。
- **深度修复 Windows / PowerShell 5.1 常见坑**：
  - 支持 `\\?\` 长路径，突破 260 字符 `MAX_PATH` 限制；
  - 纯 .NET 后序安全删除，**绝不使用** PS 5.1 存在穿透风险的 `Remove-Item -Recurse`，也不经 `cmd /c` 解析含 `& ^ %` 特殊字符的路径；
  - 使用 `robocopy /SJ /SL` 按原样保留目录内的联接与符号链接；
  - 通过 Win32 API 精确识别 `AF_UNIX`（`0x80000023`）进程通信残留空套接字并提示清理（解决 JetBrains Toolbox 等目录复制报 `ERROR 0` 问题）；
  - 启动时核对桌面登录用户与提权运行身份，防止误操作其他管理员账户目录；
  - 目标根目录 `CDriveMigrated` 自动收紧权限（仅授权 `本人 / SYSTEM / Administrators`）。
- **内置 C# 高速扫描引擎**：零外部依赖，通过 PowerShell `Add-Type` 内存编译 Win32 `FindFirstFileExW`（`LARGE_FETCH`），扫描数万个小文件比纯 PowerShell 循环快 **10~20 倍**。
- **内置安全瘦身清理**：
  - **`G` 安全垃圾文件扫描与清理**：分类扫描更新包/安装缓存（`*-updater` / `SquirrelTemp` / `Toolbox\download`）、用户与系统 Temp、崩溃转储日志、主流浏览器静态缓存（不动登录态/密码/书签）、Windows 更新下载缓存、显卡着色器缓存、缩略图缓存；只清缓存内容、保留目录结构、自动跳过占用文件；
  - **`L` 日志管理**：查看每次 `robocopy` 详细日志占用，支持清空全部或仅保留最近 5 份。

---

## 迁移与还原原理

```text
迁移流程（1_C盘大户智能迁移工具.bat）：
  C:\...\App  ──[1. 原子改名隔离]──>  C:\...\App.__migrating_bak
                                            │
                                   [2. 检测 AF_UNIX 套接字 & 统计]
                                            │
                                   [3. robocopy 纯复制 + 四项校验]
                                            ▼
  C:\...\App  <──[4. 创建 Junction]──  E:\CDriveMigrated\...\App
                                            │
                       [5. 验收软件正常后，菜单按 C 清理 .__migrating_bak]
```

> 任一步骤失败均会自动回滚并校验回滚结果，绝不遗留半搬运残局。

---

## 快速上手

### 运行要求

- Windows 10 / Windows 11（自带 PowerShell 5.1 与 `robocopy`）
- 除 C 盘外至少有一个 **NTFS** 格式的本地固定磁盘（D / E 等）
- 请**右键 → 以管理员身份运行**

### 1. 迁移 C 盘大目录

1. 克隆本仓库（或从 Releases 下载，仓库内 `.gitattributes` 已自动锁定 `.bat` 为 UTF-8 无 BOM + CRLF）：

```bash
git clone git@github.com:GM-HaoPeng/win-cdrive-migrator.git
# 或 HTTPS：
git clone https://github.com/GM-HaoPeng/win-cdrive-migrator.git
```

2. 右键 [`1_C盘大户智能迁移工具.bat`](./1_C盘大户智能迁移工具.bat) → **以管理员身份运行**。
3. 确认当前目标用户目录无误后，工具会自动扫描 `用户根目录`、`AppData\Local`、`AppData\Roaming` 下大于 500 MB 的文件夹（阈值可在脚本顶部 `$MinSizeMB` 调整）。
4. 主菜单常用指令：
   - 输入编号（支持多选，如 `1,2,4`）或 `ALL`：开始迁移到当前选中的目标盘；
   - 输入 **`T`**：切换目标盘（建议 IDE/浏览器缓存放 SSD，聊天记录/冷数据放 HDD）；
   - 输入 **`C`**：打开对应软件验收正常后，清理 C 盘 `.__migrating_bak` 备份释放空间；
   - 输入 **`G`**：高速扫描并清理安全垃圾与缓存文件（更新包 / Temp / 浏览器静态缓存 / 崩溃日志等）；
   - 输入 **`L`**：清理迁移/还原日志文件；
   - 输入 **`E`**：查看默认排除列表。

### 2. 一键逆向还原回 C 盘

1. 右键 [`2_C盘映射逆向还原工具.bat`](./2_C盘映射逆向还原工具.bat) → **以管理员身份运行**。
2. 工具会读取 `%USERPROFILE%\.cdrive_migration_manifest.json` 迁移账本，实时校验每条联接的指向与目标盘状态。
3. 输入编号（或 `ALL`）即可将数据无损搬回 C 盘并清理目标盘旧数据与账本记录。

---

## 默认排除目录说明

为保障系统稳定与隐私安全，以下目录默认**不会**出现在迁移列表中（可在脚本内 `$ExcludeFolders` / `$ExcludePatterns` 按需调整）：

- **系统与用户库目录**：`AppData`、`Desktop`、`Documents`、`Downloads`、`Microsoft`、`Packages`（UWP/Store AppContainer 目录）、`Temp`、`Programs` 等；
- **云同步盘**：`OneDrive*`、`Dropbox*`、`Google Drive*`、`iCloud*`、`Box Sync*`；
- **敏感凭证与虚拟磁盘**：`.ssh`、`.gnupg`、`.aws`、`.kube`、`.azure`、`.docker`、`Docker`、`wsl`、`lxss`；
- **AI 工具配置**：`.codex`、`.gemini`、`.claude`、`.cursor`、`.windsurf`、`ollama` 等；
- **更新包缓存**：`*-updater`、`SquirrelTemp`（请直接用菜单 **`G`** 清理，无需建联接）。

---

## 常见问题（FAQ）

**Q1：迁移完成后，为什么在 C 盘右键看该文件夹“属性”依然显示占用十几个 GB？**  
这是正常现象。迁移后文件夹图标左下角会多出一个**小箭头**，代表它已是 NTFS 目录联接（Junction），本身在 C 盘仅占 **0 字节**；Windows 资源管理器统计“属性”时会穿透联接去计算目标盘的真实文件大小。  
真正还占着 C 盘空间的是旁边同名的 `*.__migrating_bak` 备份目录——确认软件正常后，在迁移脚本主菜单按 **`C`** 清理备份即可立即释放 C 盘空间。**请勿手动删除带小箭头的原目录。**

**Q2：迁移后软件自动更新会有影响吗？**  
绝大多数情况下完全透明、正常更新。极少数安装器若采用“删整个目录再重建”的方式覆盖升级，会把 C 盘联接替换成实体目录（目标盘旧数据不会丢）；运行还原工具时该项会提示 `C盘已是实体目录`，方便及时发现。

**Q3：为什么不建议把 Microsoft Store / UWP 应用（`AppData\Local\Packages`）移出排除列表？**  
脚本默认使用 `/COPY:DATO`（目标目录继承 `CDriveMigrated` 权限，不复制自定义 ACL），对桌面软件完全适用；但 UWP 应用依赖 `ALL APPLICATION PACKAGES` 等 AppContainer 权限，迁移后容易闪退，因此默认强制排除。

**Q4：下载后双击运行提示乱码或语法报错？**  
请确保 `.bat` 文件保存为 **UTF-8（无 BOM）+ CRLF** 换行。通过 Git 克隆时仓库内的 `.gitattributes` 会自动处理；如手动复制代码，请用支持切换编码与换行符的编辑器（如 VS Code）保存为 `UTF-8` + `CRLF`。

---

## 免责声明

本工具按“现状（AS IS）”提供，尽管已内置原子改名隔离、四项统计校验、自动回滚与默认保留备份机制，操作前仍请保存并关闭相关软件，对极其重要的数据建议额外做好独立备份。使用本工具产生的任何风险由使用者自行承担。

## License

[MIT](./LICENSE)
