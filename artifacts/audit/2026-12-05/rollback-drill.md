# 回滚演练记录（D9）

- 演练时间：2026-12-05
- 安装根：`%USERPROFILE%\.axon\bin`
- 当前 `current.json`：见同目录 `current.json.snapshot`
- 版本目录清单：仅 `0.0.5`（同版本号重装会原地覆盖该目录，见下）

## 结论

**同版本号重装不可回滚**：安装脚本对同一 `versionId` 会替换版本目录内的二进制，旧产物不留存。因此本机当前没有可回转的上一版本目录。

## 回滚路径（下次发布前必须补齐）

1. 发布新版本号（例如 0.0.6）时，安装树会新增独立版本目录，`current.json` 指向新目录；
2. 回滚即把 `current.json` 的 `versionId` 改回旧目录，并重启 Daemon；
3. 为验证该路径，下一次发布前需保留至少两个版本目录并演练一次。

## 已核验事实

- `current.json` 内容与哈希已冻结在同目录 `current.json.snapshot`；
- `axon-desktop.exe --self-check` 输出见 `self-check.json`（success=true，6 步全过）。
