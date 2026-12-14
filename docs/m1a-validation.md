# M1a 第一轮验收：账本、只读扫描与迁移预检

后续已增加复选候选列表、测试实验室复制核验及恢复，见 [M1b 测试目录验收](m1b-lab-validation.md)。本文保留第一轮交付时的范围与结果。

2026-12-11，`dev` 分支。当前是 M1a 的第一轮可运行交付，**不是完整 M1a/M1b 验收通过**。两个 BAT 未修改、未执行其主程序。

## 交付范围

- `cdrive-core`：无 OneUI 依赖。账本兼容、全局命名互斥量、指纹冲突检测、原子提交与保留备份、路径/目录/卷身份检查、排除规则、可取消扫描、迁移预检。
- `cdrive-cli`：扫描、账本读取、磁盘查询、迁移预检；运行不依赖 OneUI DLL。完整 workspace 构建仍使用本地 SDK，未宣称完成无 SDK 的全新检出构建。
- `cdrive-m1.exe`：大户扫描、目标盘选择、只读迁移记录及详情、预检方案/阻断原因。保留 `cdrive-m0.exe` 作为原交互原型。

默认读取当前令牌对应的 Profile、LocalAppData、RoamingAppData，显示直接子目录中 500 MiB 以上的候选。Known Folders 由系统查询；账户与交互会话不一致时拒绝预检。扫描单线程，后台约 120 ms 合并阶段反馈，按稳定路径键保留行对象并排序；不把未知扫描总量伪装成百分比。

排除策略固定于本地 BAT SHA-256 `ca893dfc67df7b371821d50dfae327b43d69ce1bce4502d50d8d1a987e63ad92`，包含凭证、个人库、系统/AI/云同步目录、`*-updater`、`SquirrelTemp`、残留后缀。附加规则只能增加排除；顶层和内部重解析点均不递归进入。

## 安全契约与边界

GUI 和业务 CLI 只读，**没有迁移、还原、删除、垃圾清理或进程终止入口**。垃圾清理仍在规划内。CLI 的 `fixture-empty` 仅供兼容测试，排他创建一个新空账本，不能覆盖已有文件。

账本写库不向生产页面开放：持跨进程互斥量完成读改写，保存原始字节 SHA-256；排他创建唯一临时文件、写入并 `sync_all`，复核指纹后首次不覆盖移动、更新使用 `ReplaceFileW` 保留唯一 `.bak`，提交后回读。失败保留临时文件/备份。BAT 不遵守该锁，未来写入仍须禁止与 BAT 同时操作。

读取兼容缺失、空白、BOM、数组和历史单对象；保留未知字段和值；拒绝 null、混合/嵌套记录数组、重复字段、字段大小写或类型错误、负数和重复源路径。未知状态只读。损坏账本保留原件、不覆盖；本轮未实现自动另存 corrupt 副本。账本限制 16 MiB，超限提示人工核对。

预检核对源的直接子目录范围、强制排除、祖先重解析点、扫描时目录身份、源与目标卷 GUID、序列号、固定 NTFS 目标类型、路径不重叠、目标/备份明确不存在、账本无冲突、四项统计、链接/特殊对象和可用空间（预留 256 MiB）。目标绑定用户选盘时的快照；统计结束后再次复核目录身份、目标卷、空间和账本指纹。

统计相同不证明内容相同或无人写入。出现读取错误、链接或特殊对象即拒绝生成可继续的预览。本轮不提供句柄相对防竞争操作，不承诺抵御恶意并发替换；未接入复制、完整逐项元数据核验、状态 JSON、真实迁移/还原和异常恢复，因此原计划第 7.1 节 A～D 尚未全部验收。

## 验收结果

环境：Windows 10 专业版 10.0.19045，Rust/Cargo 1.100.1，OneUI preview.7 / ABI 47，Windows PowerShell 5.1.19041.6456。

| 检查 | 结果 |
| :--- | :--- |
| Rust 测试 | 11 项通过：8 项核心/集成测试（含跨进程子探针）及 3 项原 M0 worker 测试 |
| 账本 | 历史对象/BOM/空数组/未知字段往返；错误输入拒绝；原子写保留备份；外部改写拒绝覆盖 |
| 互斥 | 持锁期间启动第二个测试进程，后者不能取得锁 |
| 排除 | BAT 整文件哈希固定基准，逐项对照 ExcludeFolders，覆盖云同步/updater/凭证/残留目录 |
| 扫描 | 真实文件统计；Junction 外部哨兵不穿透；顶层 Junction 拒绝；开始前及扫描中取消 |
| 预检 | 夹具成功返回方案而不创建目标；改变卷/目录身份、内容统计和空名称均被拒绝 |
| PS 5.1 专项 | 两份 BAT 各自提取 Get/Save-MigrationManifest，仅在唯一测试目录调用：Rust `[]`→PS 零条→新增一条并写回→Rust 恰好一条；PS 删除空账本→Rust 零条。报告 `artifacts/m1-compat.json` |
| 工程检查 | Release 构建、限定本项目包的格式检查、全部目标 Clippy `-D warnings` 通过 |
| 回归与打包 | 原 M0 实际窗口自检再次通过；M1a 运行包中的 GUI 已启动并查看默认页面，包内 CLI 可独立查询卷信息 |
| 实际页面 | 浅色常规窗口、深色 640×600：夹具扫描两个候选、排除两个保护目录；选盘/选目录/预检拒绝/返回流程通过 |
| 记录与键盘 | 中文记录字段、长路径折行、长详情滚动；Tab 焦点环和 Enter 返回扫描页；“已选择”文字反馈通过 |

UI 验证只扫描工作区夹具，未写真实用户账本，未移动或删除用户数据。实际输入不是完整自动 UI 回归。新页面全部 DPI 档位、长时间扫描、完整读屏及“仅文本大小”放大需后续验收；M0 的 DPI 证据不自动等于新页面全量通过。干净 Windows 10/11 环境继续**待验**。

最终核对：SDK 清单中的 395 个文件哈希全部匹配；两个 BAT SHA-256 与 M0 基准一致。默认运行包页面已打开，未自动开始真实用户目录扫描。

## 使用

```powershell
powershell -NoProfile -File scripts/build-m1.ps1 -Action Build
powershell -NoProfile -File scripts/build-m1.ps1 -Action Test
powershell.exe -NoProfile -File scripts/test-m1.ps1
powershell -NoProfile -File scripts/build-m1.ps1 -Action Clippy
powershell -NoProfile -File scripts/build-m1.ps1 -Action Fmt
powershell -NoProfile -File scripts/build-m1.ps1 -Action Run
powershell -NoProfile -File scripts/build-m1.ps1 -Action Package
```

动态运行包位于 `artifacts/m1a-portable/`，包含 GUI、CLI、匹配 DLL 和许可；保留整个目录运行。

```powershell
target/release/cdrive-cli.exe volumes
target/release/cdrive-cli.exe scan
target/release/cdrive-cli.exe manifest-check C:/Users/YourName/.cdrive_migration_manifest.json
target/release/cdrive-cli.exe preview C:/Users/YourName/AppData/Local/Example D:/
```

`--sandbox <绝对目录>` 为显式 UI/CLI 测试模式。只读扫描夹具根直接子目录，UI 阈值降为零、从夹具根读取账本，持续显示“测试目录模式”；它不扩大生产预检范围。Rust 不读取 `CDM_MANIFEST` 等 BAT 环境覆盖变量。`--dark` 为画面复测参数，不是产品页主题开关。

系统接口依据：[SHGetKnownFolderPath](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shgetknownfolderpath)、[WTSQuerySessionInformationW](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsquerysessioninformationw)、[GetVolumeNameForVolumeMountPointW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getvolumenameforvolumemountpointw)、[GetFileInformationByHandle](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfileinformationbyhandle)。
