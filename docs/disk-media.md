# 目标磁盘介质标识

扫描页选盘按钮显示盘符、SSD / HDD 和可用空间。查询失败或驱动不支持时显示“介质未知”；跨多块磁盘且类型不同则显示“混合介质”。不按容量、盘符或识别失败猜测 HDD。

仅在启动和刷新磁盘时，由后台工作线程查询。先通过卷的物理磁盘区间定位底层磁盘，再读取驱动报告的寻道属性；同一次刷新中相同物理磁盘只查询一次。查询只读，不需要 PowerShell 子进程。介质信息仅供展示，不进入序列化卷身份、迁移账本、事务或恢复契约，也不改变目标选择、空间检查和安全核验规则。虚拟磁盘、存储池或特殊控制器的识别取决于驱动报告，不能据此保证实际性能。

原生返回数据有数量、结构版本及字节长度检查；异常或截断返回未知，所有设备句柄由 File 自动关闭。参考微软 [卷物理区间查询](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-ioctl_volume_get_volume_disk_extents)和[寻道属性描述符](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-device_seek_penalty_descriptor)。

2026-12-14：本机实窗显示 D: HDD、E: SSD；640×600 客户区允许选盘按钮换行，保留“已选”文字和选中样式。两个纯逻辑测试覆盖原生返回长度/版本/异常值及跨盘 SSD、HDD、混合、未知聚合。Clippy、格式检查通过。两个 BAT 未修改；干净 Windows 10/11 及特殊磁盘控制器仍待验。
