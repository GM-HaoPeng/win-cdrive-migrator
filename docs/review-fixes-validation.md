# 四项评审修复与回归验证

2026-12-14。基于 `6b3c160`，只修改 Rust 实现及回归测试。

## 修复契约

1. 结束进程不再只依赖 PID。检测时记录创建时间和映像路径；执行时通过同一个已打开的句柄重新读取并核对创建时间、映像路径、名称和系统保护规则，再用此句柄终止。身份未知或变化时拒绝。界面传递完整进程快照。
2. 状态快读逐条反序列化完整 `Entry`，校验基线结构、字段类型、重复/未知字段、条目数量和精确 JSON 容量；不保留整份条目向量。标记基线、当前基线及还原基线均检查。快读不作为历史快照删除的授权，删除授权使用完整契约与状态读取器。
3. 扫描历史状态快照时保存所属事务的状态 SHA256。执行清理先取得全局操作锁，在删除任何文件前完整核对所有相关事务：阶段必须已完成或已回滚，状态指纹必须与扫描时一致。状态变化、损坏或未完成则拒绝整个计划，保留所有文件。`state.json`、执行标记及迁移账本不属于快照清理范围。
4. 完整核验按单条精确 JSON 大小增量累计，结尾仍做一次完整容量检查。取消“估算越过阈值后，每新增一项就重算整个向量”的路径；JSON 转义、非 ASCII 内容和容量上限仍严格处理。

## 新增回归

- `changed_or_unknown_identity_never_terminates_test_child`：仅启动专用测试子进程，模拟创建时间变化、映像路径变化、身份未知，确认子进程持续存活；正确身份才允许终止。保护规则也在最终身份检查中验证。
- `streaming_inventory_rejects_corrupt_types_missing_and_unknown_fields`：损坏类型、缺字段、未知字段和重复字段必须被拒绝。
- `corrupt_or_changed_state_never_authorizes_snapshot_deletion`：真实隔离测试目录迁移后，损坏三类基线均在事务发现中报错、不可进入快照清理。修改已完成状态的 revision 会令原计划失效。还原在 `RestorePublishIntent` 中断且账本未变化时仍拒绝旧计划；恢复成功后，重新扫描才可清理旧快照，当前状态、标记和数据保持不变。
- `near_capacity_counting_is_linear_and_preserves_exact_json_limits`：构造 13,000 项、接近 4 MiB 的合法基线，验证计数结果精确且累计序列化工作量不超过两遍清单；条目超限、JSON 转义造成容量超限仍拒绝。该测试核对工作量，不使用不稳定的运行耗时阈值。

## 执行结果

- `scripts/build.ps1 -Action Test`：45 项常规测试通过，含真实测试目录迁移/还原、错误与取消回滚、发布后恢复及进程强制退出检查点；2 项默认忽略项分别为大目录专项和被上述进程身份测试显式启动的子进程入口。
- `scripts/build.ps1 -Action Check`、`Clippy`、`Fmt` 及 `git diff --check` 通过。
- 大目录专项 `transaction::tests::large_capacity_custom_target_restores_after_settings_change` 单独通过，耗时 166.89 秒：12,000 个长中文文件名、大于 8 MiB 的基线、发布阶段中断恢复、调低全局设置后还原最新目标数据均通过。合计 45 项常规测试及 1 项大目录专项通过。
- `scripts/build.ps1 -Action Package` 成功生成 `artifacts/win-cdrive-migrator-2.0.0-windows-x64.zip`，包内可执行文件 SHA256 与本次 Release 构建一致。

测试没有执行真实用户目录搬移或缓存清理，也没有结束用户软件进程。干净 Windows 10/11 环境验收不在本轮本机测试覆盖范围内。
