# Changelog

## v1.0.0 (2026-12-11)

首个公开发布版本（对应内部迭代 v8 校验加固版）：

- **零撕裂跨盘迁移**：采用“原子改名隔离 → 四项校验（目录数 / 文件数 / 字节数 / 链接数）→ 创建 NTFS Junction → 验收后清理备份”流程，任一步失败自动完整回滚。
- **对称逆向还原**：还原前同样对目标盘目录做同盘原子改名隔离、校验联接真实指向，并支持目标盘丢失时从 C 盘备份兜底恢复。
- **Windows 边界与兼容性加固**：
  - 修复 Windows PowerShell 5.1 下 `ConvertFrom-Json` 多条记录数组嵌套缺陷，账本采用临时文件原子替换并在损坏时拒绝覆盖。
  - 纯 .NET 后序遍历删除 + `\\?\` 长路径前缀，彻底规避 PS 5.1 `Remove-Item -Recurse` 穿透删除内部联接与 260 字符 `MAX_PATH` 限制，避免 `cmd /c` 特殊字符注入。
  - 通过 Win32 `FindFirstFileW` 精准识别 `IO_REPARSE_TAG_AF_UNIX`（`0x80000023`）空套接字残留并提示清理（解决 JetBrains Toolbox 等目录 `robocopy ERROR 0` 问题）。
  - 使用 `robocopy /SJ /SL` 原样保留目录内的联接与符号链接。
- **配套清理工具**：新增 `U`（更新包/安装缓存扫描清理，如 `*-updater`、`SquirrelTemp`、`Toolbox\download`）与 `L`（迁移/还原日志清理）指令。
