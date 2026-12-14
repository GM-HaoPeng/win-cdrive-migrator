# M0：Rust + OneUI 交互原型

日期：2026-12-11。分支：`dev`。范围只限模拟交互，不执行两个 BAT，不读取实际用户目录、不调用 robocopy、不读写迁移账本、不迁移或清理用户文件。八类垃圾清理仍在 v1.0 规划内，本次 M0 不实现其文件操作。

## 构建与启动

需要 Rust MSVC 工具链、Visual Studio C++ Build Tools/Windows SDK，以及仓库根目录中完整解压的 `oneui-0.1.0-preview.7-windows-modern-x86_64-shared`。SDK 和原 ZIP 不提交到 Git。

```powershell
powershell -NoProfile -File scripts/build-m0.ps1 -Action Build
powershell -NoProfile -File scripts/build-m0.ps1 -Action Run
powershell -NoProfile -File scripts/build-m0.ps1 -Action Test
powershell -NoProfile -File scripts/build-m0.ps1 -Action Fmt
powershell -NoProfile -File scripts/build-m0.ps1 -Action Clippy
powershell -NoProfile -File scripts/build-m0.ps1 -Action Smoke
powershell -NoProfile -File scripts/build-m0.ps1 -Action Package
```

开发 EXE：`target/release/cdrive-m0.exe`，匹配的 `oneui.dll` 必须放在同一目录。绿色目录：`artifacts/m0-portable/`，包含 EXE、DLL 和第三方许可。不能只复制 EXE。`Smoke` 输出 `artifacts/m0-smoke.json`、布局 JSON 与 stdout/stderr 日志，失败返回非零退出码。`sdk-input.lock.json` 是本项目的本地输入锁，不冒充 `oneui-site` 自动生成的锁文件。

仅格式化应用包：`cargo fmt --package cdrive-m0`。不要对当前目录执行 `cargo fmt --all`：本地 path 依赖可能连带格式化 SDK，破坏清单校验。应用工作区显式排除 SDK 包，脚本的编译、测试和 Clippy 都选择 `cdrive-m0`。

原型按 `asInvoker` 启动，无需管理员权限，以便隔离纯 UI 验证。已嵌入 PerMonitorV2 与 longPathAware；真实迁移版本的 requireAdministrator/UAC 及所需权限启用仍须在核心接入时独立验收，不能把当前原型当成已完成提权验证。

## 实际接入方式

- UI 由 `ui/app.one`、`ui/dialog.one`、`ui/app.oneschema` 声明，SDK 的 `oneui-viewc` 编译 IR 与类型化 Rust 适配器。无 C++ 胶水、无 WebView。
- Rust 只创建 SDK 提供的空挂载边界；对话框实际通过 `OverlayHost::add_modal_anchored_overlay` 挂载，负责遮罩、外部输入阻断与焦点边界，所有可见内容和按钮仍来自 `.one`。
- 普通模板 `Overlay` 默认不能代替原生模态模式。早期实际点击发现焦点可到背景，因此改为显式模态挂载；不能仅凭对话框“看起来弹出”就判定通过。
- 列表使用 `VirtualTemplateList` 和 `StableList<ScanRow>`，按稳定 ID 插入新行。行根节点采用 `Column`，包含可选择按钮和说明文字。早期 `InteractiveSurface` 包裹行被压缩为零内容高度，已经调整，自动自检增加可见中文行高度断言。
- 后台线程仅生成 owned 模拟数据，经 `UiDispatcher::latest_signal` 回 UI；通道最多保留一个最新累计快照，UI 仅插入未见后缀，不因中间通知合并丢行，不随进度重置整张列表。
- 每次任务带 generation，旧结果被忽略；取消先置原子标志，界面显示等待停止，收到终态才允许重启。关闭确认后同样等到停止，再退出事件循环；退出后 join worker、撤销订阅并释放视图。
- 快照终态不会被同一 worker 后续进度覆盖；运行中不允许第二个 worker。线程启动失败显示错误。UI 与绑定借用只发生在主线程；强制 flush 前释放 VM 可变借用，避免 OneUI `REENTRANT(-10)`。
- 进度百分比仅表示模拟数据生成比例，不能当作未来 robocopy 进度。正式复制仍按方案固定 `/NP`，显示阶段和耗时。

## 输入与环境证据

| 输入 | 本次核对结果 |
| :--- | :--- |
| SDK | 0.1.0-preview.7 / Windows modern x86_64 shared / ABI 47 |
| SDK 来源提交 | `1bf7bdade923cab1ac3909c11046bb1b3dc3dd74` |
| SDK manifest SHA-256 | `2ebab370606a3eed582e23024eaf44f739065d093d277e5dd078eba2da2448b0` |
| 运行库 SHA-256 | `eec76579109ba5c540481b44bcc3b10d2832b54388a15990781a3d338eb17167` |
| 用户另行提供的 DLL | 与 SDK 内 DLL 字节相同，不混入另一版运行库 |
| SDK 完整性 | 清单内 395 个文件全部核对；任何恢复或格式检查后重新检查，SDK 源文件保持原包内容 |
| Rust/Cargo | 1.100.1，MSVC x64，应用静态 CRT，OneUI 仍是共享 DLL |
| MSVC | 本机 BuildTools 14.42.34433；SDK 本身由其发布方预编译，不重新构建 Skia |
| 系统 | Windows 10 专业版，10.0.19045；当前窗口布局报告 DPI scale 1.25 |
| 字体 | 随 SDK 的 Noto Sans SC，嵌入 EXE，并随包提供 OFL 许可 |

Rust 1.100 的 `OUT_DIR` 相比旧版本多了一层包名目录，DLL 部署按 `build` 祖先定位 profile，不用固定 `ancestors().nth(3)`；同时把 DLL 放到测试所需的 out/deps 位置。SDK 清单分发链接路径不会自动复制 DLL，必须由应用负责部署。

## 验收项目与边界

| 项目 | 证据与状态 |
| :--- | :--- |
| 500 行增量数据 | 实际窗口 IR/绑定/dispatcher 自检，共 500 个唯一中文条目，51 次 UI 投递；最终布局中中文首行高度非零 |
| 后台与取消 | 3 个 worker 单元测试：500 行完整生成、取消只有一个终态且无后续进度、接收端关闭后停止；窗口自检验证取消后保留部分结果并可重新开始 |
| 选择与身份 | 自检跨多个后续批次验证同一行 Rc 身份及已选状态保持；注入旧 generation 验证拒绝过期结果 |
| 关闭 | 窗口自检验证关闭确认与后台停止后退出，不在事件循环里等待长期工作 |
| 模态实际输入 | Windows computer-use 实测：显式模态挂载后背景按钮不进入可操作树；背景坐标点击被阻挡；Tab 在确认/返回按钮间循环。普通 Overlay 的旧实现未通过，已替换 |
| 取消实际输入 | 实测点击安全取消，保留 370/500 行、进度 74%，显示已安全取消并禁用取消按钮；当时虚拟行布局尚待修正，数据取消验证与最终文本渲染验证分别记录 |
| 最终列表文本、滚动与指针选择 | Windows 实际输入已验证：生成期间中文行可读，点击第 2 条更新选择反馈，滚轮移动后选择保持；拖动滚动条到底部，第 500 条中文长名称与路径可见 |
| 主题 | 解锁后 Windows 实际输入复测通过：浅色→深色→浅色，背景、行表面、中文标题/路径、进度条与模态标题/正文均清晰可读。500 行完成后选择第 2 条并滚动至第 6 条附近，往返切换后位置、选择反馈与 100% 进度保持。修正命令回调内调用 set_styles 导致的 REENTRANT：通过 dispatch_local 延后替换两个 mount 的样式；补齐 dialog 的标题与副标题颜色。标题栏仍为系统原生外观 |
| 系统 DPI | 真实 Windows 显示设置 100% / 150% / 200% 下启动验收通过；原型自身状态报告分别为 1.0 / 1.5 / 2.0，未使用 `--scale` 替代。具体环境与证据见下表；两块显示器均已恢复原来的 125% |
| 窄窗口 | 768×600 客户区空态，以及 640×480 客户区的中文列表、500 行完成、滚动、条目选择与模态框实测通过；640×480 在三个系统 DPI 下均已查看实际画面。尺寸单位是 OneUI 逻辑客户区，不含标题栏。更小窗口未承诺通过 |
| 干净机器 | 待验：当前没有无 SDK 的干净 Windows 10/11 环境，按用户要求保留发布验收项，不记为通过 |

`m0-smoke.json` 的 `physical_input_verified=false` 表示该自动流程没有物理输入断言，不代表上表的独立 Windows 输入检查未进行。`max_ui_apply_ms` 仅为 UI 回调耗时，不是鼠标响应 P95；取消耗时从请求到终态应用，不作为所有机器的保证。

最新自动窗口自检（DPI 与窄窗口复测后）：500 行、51 次 UI 投递，取消确认约 13.75 ms，最大 UI 应用回调约 0.73 ms，总耗时约 11.27 秒；可见中文行、跨批次选择、过期结果拒绝和等待后台退出全部通过。应用包格式检查与 Clippy 通过，运行包已更新。数值来自一次本机运行，不代表通用性能保证。

M0 初步结论：四项核心交互、主题切换、100/150/200% 系统 DPI 下启动和本次窄窗口范围均已取得通过证据，SDK 可继续用于核心接入。干净 Windows 10/11 发布验收保留待验；任意跨屏热切换、独立的 Windows“仅文本大小”设置和完整读屏支持不在本次通过结论内。保持 3～5 个工作日时间盒，不把尚未完成的门禁写为通过。

## 系统 DPI 与窄窗口复测（2026-12-11）

已调用本机已安装的 [apple-design 技能](C:/Users/pc/.agents/skills/apple-design/SKILL.md)，来源为 [dickwu/apple-design-skill](https://github.com/dickwu/apple-design-skill)。本次按其布局、可读性、窗口与模态原则核验 Windows + Rust + OneUI 原型，保留 Windows 原生窗口习惯；不是完整 Apple HIG 合规或全量可访问性认证。

| 系统缩放 | 显示器 | 原型报告 DPI | 逻辑客户区 | 物理客户区 | 实际画面及操作 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| 100% | 1，1920×1080 | 1.0 | 640×480 | 640×480 | 浅色中文列表、500 行完成、选择第 2 条、滚动后反馈保持，开始确认框完整可操作 |
| 150% | 1，1920×1080 | 1.5 | 640×480 | 960×720 | 中文列表与完成进度、选择第 2 条、深浅主题、开始确认框清晰可用 |
| 200% | 2，2560×1440 | 2.0 | 640×480 | 1280×960 | 深色开始确认框完整；500 行完成，选择第 2 条后滚至第 6 条，切回浅色仍保持选择和滚动位置 |

证据来自 SDK `Window::observe_state`，本机原始记录为 `artifacts/m0-dpi-100.json`、`m0-dpi-150.json`、`m0-dpi-200.json`（运行产物不提交）。截图通过 Windows computer-use 实际查看，未把 UIA 树中预加载但不在视口内的虚拟行当作可见证据。

显示器 1 的常规列表最高为 175%，因此 200% 使用显示器 2，未设置需要注销的自定义缩放。两块显示器的原始设置均为 125%，结束时已逐一恢复并查看确认。200%→125% 恢复后，同一原型仍显示 500 行、已选第 2 条、视口第 6 条附近；客户区约 638.4×477.6，存在像素取整。早先 100%→150% 的首次热切换观察到尺寸变化和视口回到顶部，重新启动后尺寸正确；因缺少稳定复现与完整状态快照，不将任意热切换记为通过，也不据此断言数据丢失。

技能复核结论：本次已测范围的布局可用，主操作、进度和确认框没有因窄窗口失去可达性。依据已阅读的 `layout.md › Size classes`（“Keep functionality the same as size classes change”），相同操作在不同尺寸保留；`typography.md › Ensuring legibility`（“Test legibility in different contexts”）用于不同 DPI 的中文文本复核；`modality.md › Best practices`（“Always give people an obvious way to dismiss a modal view”）用于确认/返回/关闭出口检查。文本和路径保持可辨识，原型的安静工具界面适合此项验证；正式迁移 UI、完整读屏与极端文本放大继续独立验收。

为精确复测新增的入口均为原型可选参数，默认启动行为不变：

```powershell
target/release/cdrive-m0.exe --client-size 640 480 --geometry-report artifacts/m0-geometry.json
# 左侧显示器位置取决于本机布局；该坐标仅对应本次双屏环境。
target/release/cdrive-m0.exe --position -1800 100 --client-size 640 480 --geometry-report artifacts/m0-geometry.json --dark
```

`--client-size` 设置真实逻辑客户区；`--position` 通过 OneUI 自身窗口定位 API 选择显示器；`--geometry-report` 按窗口状态变化写入最新 DPI/逻辑尺寸/像素尺寸，仅在显式传参时启用。`--scale` 仍只代表应用内容缩放。

## 手工复测步骤

1. 点击开始，先返回，确认没有启动 worker；再次开始并确认。
2. 加载过程中选择一行并滚动，观察后续批次不重置选择/滚动；安全取消后条数不再增长，再次开始应从新任务生成。
3. 等待 500 行，滚动到底部确认第 500 条中文长名称及路径可见。
4. 打开模态框，点击背景、滚轮和 Tab/Shift+Tab，确认焦点不泄漏；确认/返回/关闭框均能退出模态。
5. 切换深浅色；任务运行时关闭主窗口，选择返回继续或确认停止并关闭；反复启动不得遗留 worker。

参考：[官方文档入口](https://oneui.too1.net/docs)、[Overlay 与 Popup](https://oneui.too1.net/docs/11-overlay-popup)、[VirtualList](https://oneui.too1.net/docs/17-virtual-list)、[Rust SDK](https://oneui.too1.net/docs/sdk-rust)。网站个别章节标题仍标 preview.4，接入 API/ABI 以本地锁定 preview.7 SDK 为准。
