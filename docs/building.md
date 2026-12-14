# Cargo 与 IDE 构建

普通 Cargo 已配置默认 SDK 路径与清单哈希，不必手工设置 `ONEUI_SDK_DIR`。工作目录为仓库根目录或其应用子目录；IDE 加载仓库根 `Cargo.toml`。

首次配置需要当前仓库旁的原始 OneUI preview.7 SDK 目录与 ZIP。源码绑定仍由原目录提供；构建输入由以下命令从原始 ZIP 按锁定清单准备，默认位于 `.tools/oneui-sdk-input`：

```powershell
powershell -NoProfile -File scripts/prepare-oneui-sdk.ps1
cargo build --package win-cdrive-migrator --bin win-cdrive-migrator --locked
cargo run --package win-cdrive-migrator --bin win-cdrive-migrator --locked
```

现有 `scripts/build-m0.ps1`、`scripts/build-m1.ps1` 会自动准备/核验输入。准备完成后普通 Cargo 和 IDE 可以直接构建；初始化后的副本已存在时不再需要 ZIP，但原目录中的 Rust 绑定源码仍须保留。

## 正式应用、IDE 与发布包

- 仓库根直接 `cargo run --locked`，或明确指定 `cargo run --package win-cdrive-migrator --bin win-cdrive-migrator --locked`。
- RustRover 重新加载 Cargo 项目后选择共享配置 **Run Win CDrive Migrator**（`.run/Run Win CDrive Migrator.run.xml`）；旧的本机 `Run cdrive-m0` 配置已失效，应移除或停止使用。
- 标准脚本 `powershell -NoProfile -File scripts/build.ps1 -Action Run`；打包将 `Run` 改为 `Package`。
- 发布目录 `artifacts/win-cdrive-migrator-0.1.0-windows-x64/`，ZIP 同名加 `.zip`；主程序 `win-cdrive-migrator.exe`，辅助命令行 `cdrive-cli.exe`，同目录保留 `oneui.dll` 与许可证。
- 500 行模拟原型独立为 `cargo run --bin cdrive-ui-lab --locked`。旧 M0/M1 脚本保留兼容；开发阶段编号不再用于正式应用名。旧 artifacts 是历史产物，不作为最新运行入口。

## 为什么隔离 SDK 输入

IDE 对 SDK 的 `bindings/rust` 独立 workspace 做 Cargo 同步时，会移除分发版 `Cargo.lock` 中未使用的示例包。这会使该文件从原始 8773 字节变为 4938 字节，触发 SDK 的完整分发清单校验失败。

因此编译读取独立、按原始清单验证的副本，IDE 可索引的绑定工作区与编译输入不再共用锁文件。保留 395 项文件校验，不修改 SDK 校验代码，也不改写 SDK 清单。源码目录旧锁文件的诊断副本保存在 `artifacts/build-config-fix/`。

显式设置的 `ONEUI_SDK_DIR` 和 `ONEUI_SDK_MANIFEST_SHA256` 仍优先于默认值；若 IDE 配置了旧路径，清除覆盖即可使用仓库默认配置。Cargo 的配置搜索与相对路径规则参见 [Cargo 配置文档](https://doc.rust-lang.org/cargo/reference/config.html#env)。从仓库外部仅传 `--manifest-path` 时不保证加载本仓库配置，建议先切换工作目录或调用现有构建脚本。

## 本机验证

2026-12-12：清除脚本注入的 SDK 和链接器变量后，仓库根目录直接 `cargo build --package win-cdrive-migrator --bin win-cdrive-migrator --locked`、应用子目录直接 `cargo check --locked` 以及原脚本 `Check` 均通过。直接 `cargo test --workspace --locked` 的 18 个测试、Clippy 与格式检查通过；395 项独立 SDK 输入校验通过，Debug 目录 `oneui.dll` 与输入一致。两个 BAT 哈希保持基线，不参与此次构建修复。
