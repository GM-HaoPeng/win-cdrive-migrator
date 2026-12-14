# win-cdrive-migrator

> 零撕裂、可逆、可恢复的 Windows C 盘用户目录大户迁移、一键还原与安全垃圾清理工具（基于原生 NTFS 目录联接 Junction + 完整元数据核验）。

很多 Windows 桌面软件与开发工具（JetBrains 全家桶、Rustup、NuGet、微信、QQ、Chrome、Apifox 等）默认把数 GB 甚至几十 GB 的缓存、索引、插件与数据堆在 `C:\Users\<用户名>\` 与 `AppData` 下。手动跨盘“剪切”极易因文件锁定导致数据撕裂；普通脚本又容易在长路径、权限或异常中断时留下残局。

本项目以**数据安全与可逆性**为第一原则，提供两种形态：
- **v2.0.0 Rust + OneUI 原生桌面版（推荐）**：便携免安装，面向普通用户的简洁界面，内置写前日志事务引擎、自动安全回滚、磁盘介质识别、旧备份清理与安全垃圾清理。
- **经典单文件 `.bat` 脚本版**：保留原有 `1_C盘大户智能迁移工具.bat` 与 `2_C盘映射逆向还原工具.bat`，零依赖、开箱即用。

---

## v2.0.0 桌面版快速上手

### 下载与运行

1. 前往 [Releases](https://github.com/GM-HaoPeng/win-cdrive-migrator/releases) 下载 `win-cdrive-migrator-2.0.0-windows-x64.zip`。
2. **完整解压**压缩包到任意目录（请确保 `win-cdrive-migrator.exe` 与同目录的 `oneui.dll` 在一起，不要只拷贝 `.exe`）。
3. 双击 `win-cdrive-migrator.exe` 启动。

> **关于运行权限**：桌面版默认以**普通用户权限**（`asInvoker`）运行即可完成日常 C 盘目录搬移、还原、旧备份清理和用户级缓存清理，也更符合最小权限原则。仅当你希望在“垃圾清理”中清理 `C:\Windows\Temp`、`C:\Windows\Minidump`、`SoftwareDistribution\Download` 等系统级缓存时，再以**同一桌面账户**右键“以管理员身份运行”。

### 运行要求

- Windows 10 / Windows 11（x64）
- 除 C 盘外至少有一个本地固定 **NTFS** 磁盘（如 D / E 盘）

---

## v2.0.0 核心特性

- **简洁引导式桌面界面**：
  - 侧栏包含 **搬移文件夹 / 搬移记录 / 垃圾清理 / 中断处理 / 设置**，自动跟随 Windows 浅色/深色主题。
  - 按 **扫描 → 勾选 → 下一步确认** 完成搬移；技术详情、高级容量设置与测试实验室按需展开。
- **可恢复事务引擎与自动安全回滚**：
  - 搬移与还原均采用 **同盘原子改名隔离 → `robocopy` 纯复制 → 全量元数据/ADS/硬链接/Owner/Group/DACL 核验 → 切换 NTFS Junction → 原子更新账本**。
  - 全程基于目录身份（卷序列号 + FileID）与祖先目录句柄固定，防止重解析点穿透与并发改名。
  - 在尚未进入发布阶段的普通失败或取消时自动安全回滚；若已进入发布阶段或遇到冲突/异常，保留全部副本并由“中断处理”页核对恢复，绝不用旧备份覆盖新数据。
- **多路并发扫描与磁盘介质识别**：
  - 复用 Windows 枚举元数据并默认多路并发扫描用户根目录、`AppData\Local`、`AppData\Roaming` 下的大目录（默认阈值 500 MiB）。
  - 自动识别本机固定 NTFS 目标盘并标注 **SSD / HDD / 混合介质** 与可用空间；可在“设置”中保存默认目标位置与基线容量上限（默认 64 MiB 基线 / 50 万条目）。
- **旧备份安全清理与历史 BAT 兼容还原**：
  - 搬移后默认保留 `*.__migrating_bak` 原始备份；打开软件确认运行正常后，在“搬移记录”中可分步、可中断续跑地清理旧备份释放 C 盘空间，或移除过时账本记录。
  - 支持直接接管历史 `.bat` 版迁移记录并从目标盘当前最新数据安全还原回 C 盘。
- **安全垃圾与缓存清理**：
  - 白名单扫描 8 类常见缓存（更新包/安装缓存、用户与系统 Temp、崩溃转储日志、Chrome/Edge/Brave 静态缓存、Windows 更新下载缓存、显卡着色器缓存、缩略图缓存）及迁移日志（默认保留最新 5 份）。
  - 支持超过 260 字符的长路径，按文件句柄核对身份与修改时间后仅删除未变化的普通文件，保留目录结构、硬链接与重解析点。

---

## 从源码构建

本地构建依赖 Rust（MSVC 工具链）与仓库内锁定的 OneUI SDK（首次运行脚本自动校验准备），完整说明见 [构建说明](docs/building.md)。

```powershell
# 运行正式桌面应用
powershell -NoProfile -File scripts/build.ps1 -Action Run

# 代码格式、Clippy 与全量测试
powershell -NoProfile -File scripts/build-m1.ps1 -Action Fmt
powershell -NoProfile -File scripts/build-m1.ps1 -Action Clippy
powershell -NoProfile -File scripts/build-m1.ps1 -Action Test

# 打包便携 Release（输出 artifacts/win-cdrive-migrator-2.0.0-windows-x64.zip）
powershell -NoProfile -File scripts/build-m1.ps1 -Action Package
```

更多设计与验收记录：
- [真实目录安全契约与验收](docs/m1-production-validation.md) · [自动安全回滚](docs/automatic-rollback.md) · [清理安全契约与验收](docs/cleanup-validation.md)
- [历史还原与垃圾清理验收](docs/junk-legacy-validation.md) · [设置与大目录容量验收](docs/settings-capacity.md) · [磁盘介质识别](docs/disk-media.md)
- [扫描性能验收](docs/scan-performance.md) · [预览性能与安全边界](docs/preview-performance.md) · [易用性优化](docs/simple-ui-validation.md)

---

## 迁移与还原原理

```text
迁移流程：
  C:\...\App  ──[1. 同盘原子改名隔离]──>  C:\...\App.__migrating_bak
                                                │
                                       [2. 建立完整元数据/权限基线]
                                                │
                                       [3. robocopy 纯复制 + 双向核验]
                                                ▼
  C:\...\App  <──[4. 创建 NTFS Junction]──  D:\CDriveMigrated\...\App
                                                │
                         [5. 验收软件正常后，再显式清理 .__migrating_bak]
```

> 还原流程完全对称：从目标盘**当前最新数据**复制到 C 盘暂存目录并完整核验，再原子切换回原位置，原有备份与还原隔离副本默认保留。

---

## 经典 BAT 脚本版使用说明

仓库根目录仍保留两份零依赖 `.bat` 工具（内置 UTF-8 PowerShell + 内存编译 C# Win32 高速扫描引擎）：

1. **迁移 C 盘大目录**：右键 [`1_C盘大户智能迁移工具.bat`](./1_C盘大户智能迁移工具.bat) → **以管理员身份运行**。
   - 输入编号（支持多选，如 `1,2,4`）或 `ALL`：迁移选中目录；
   - `T` 切换目标盘 · `C` 验收后清理旧备份 · `G` 扫描清理垃圾缓存 · `L` 清理日志 · `E` 查看排除列表。
2. **逆向还原回 C 盘**：右键 [`2_C盘映射逆向还原工具.bat`](./2_C盘映射逆向还原工具.bat) → **以管理员身份运行**，读取 `%USERPROFILE%\.cdrive_migration_manifest.json` 账本一键还原。

---

## 默认排除目录说明

为保障系统稳定与隐私安全，以下目录默认**不会**出现在迁移列表中：

- **系统与用户库目录**：`AppData`、`Desktop`、`Documents`、`Downloads`、`Microsoft`、`Packages`（UWP/Store AppContainer 目录）、`Temp`、`Programs` 等；
- **云同步盘**：`OneDrive*`、`Dropbox*`、`Google Drive*`、`iCloud*`、`Box Sync*`；
- **敏感凭证与虚拟磁盘**：`.ssh`、`.gnupg`、`.aws`、`.kube`、`.azure`、`.docker`、`Docker`、`wsl`、`lxss`；
- **AI 工具配置**：`.codex`、`.gemini`、`.claude`、`.cursor`、`.windsurf`、`ollama` 等；
- **更新包缓存**：`*-updater`、`SquirrelTemp`（请直接使用“垃圾清理”功能，无需建联接）。

---

## 常见问题（FAQ）

**Q1：迁移完成后，为什么在 C 盘右键看该文件夹“属性”依然显示占用十几个 GB？**  
这是正常现象。迁移后文件夹图标左下角会多出一个**小箭头**，代表它已是 NTFS 目录联接（Junction），本身在 C 盘仅占 **0 字节**；Windows 资源管理器统计“属性”时会穿透联接去计算目标盘的真实文件大小。  
真正仍占用 C 盘空间的是同级 `*.__migrating_bak` 旧备份——打开软件验收正常后，在桌面版“搬移记录”中点击清理旧备份（或 BAT 主菜单按 `C`）即可释放空间。**请勿手动删除带小箭头的原目录。**

**Q2：桌面版需要以管理员身份运行吗？**  
日常搬移、还原、旧备份清理和用户缓存清理**不需要**，直接双击即可。仅当你需要清理 `C:\Windows\Temp`、`C:\Windows\Minidump`、`SoftwareDistribution\Download` 等系统级缓存时，才需用同一登录账户右键“以管理员身份运行”。

**Q3：为什么双击 `win-cdrive-migrator.exe` 提示缺少 `oneui.dll`？**  
请解压完整的 `win-cdrive-migrator-2.0.0-windows-x64.zip`，保持 `win-cdrive-migrator.exe` 与 `oneui.dll` 在同一目录下。

**Q4：迁移后软件自动更新会有影响吗？**  
绝大多数情况下完全透明。极少数安装器若采用“删除整个目录再重建”的方式覆盖升级，会把 C 盘联接替换成实体目录（目标盘旧数据不会丢），在“搬移记录”核对或还原时会明确提示，不会误覆盖。

**Q5：为什么默认排除 `AppData\Local\Packages`（UWP / Store 应用）？**  
UWP 应用依赖 `ALL APPLICATION PACKAGES` 等 AppContainer 特殊权限与系统注册状态，直接跨盘联接容易导致闪退，因此默认强制排除。

---

## 免责声明

本工具按“现状（AS IS）”提供，尽管已内置原子改名隔离、完整元数据核验、自动安全回滚与默认保留备份机制，操作前仍请保存并关闭相关软件，对极其重要的数据建议额外做好独立备份。使用本工具产生的任何风险由使用者自行承担。

## License

[MIT](./LICENSE)
