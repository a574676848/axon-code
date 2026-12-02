# Axon 客户端核心拆包与跨端架构规范

> **定位**：定义桌面端与移动端共享底座（`crates/axon-client-core` 与 `packages/axon-ui-core`）的分层边界、抽象端口与复用原则。

---

## 1. 设计目标与硬性边界

1. **纯远程遥控边界**：移动端仅通过网关接口与加密隧道连接已运行的 `axon-daemon`，不在手机内嵌本地执行环境，不引入任何工具审批流（仅支持 `builtin_ask_user_question` 交互式问答卡片）。
2. **数据一律经网关**：`axon-client-core` 与各客户端壳均不得依赖 `axon-daemon`、`axon-cli`、`axon-session`、`axon-session-runtime`、`axon-domain`、`rusqlite` 或 `axon-persona`。
3. **核心库与宿主框架解耦**：`crates/axon-client-core` 禁止依赖 `tauri` 或任何桌面/移动原生 GUI 库，确保同一份纯 Rust 核心可同时装配到 `axon-desktop`、未来的 `axon-mobile` 以及原生测试/CLI 工具。

---

## 2. Rust 客户端核心（`crates/axon-client-core`）

### 2.1 四大抽象端口（由宿主在组合根装配）

| 端口 | 职责 | 桌面端实现 | 移动端实现（规划） |
| :--- | :--- | :--- | :--- |
| `ClientIdentity` | 注入 `session_channel` 与 `client_name`（决定提交信封渠道与来源） | `desktop` | `app` |
| `GatewayTransport` | 统一底层 HTTP 与 WebSocket 传输 | `DirectHttpWsTransport` | `DirectHttpWsTransport` / `TunnelTransport` |
| `SecretStorePort` | 云档案凭据读写删（明文仅走系统凭据库，不可用时显式降级 `SessionOnly`） | `DesktopSecretStore`（`keyring`） | Android Keystore / iOS Keychain |
| `VoiceEventSink` | 向 UI 宿主投递实时语音状态与控制事件 | `TauriVoiceSink`（`AppHandle::emit`） | Mobile `VoiceEventSink` |

### 2.2 共享职责边界

- **下沉至 `axon-client-core`**：连接档案与探活（`connection`）、网关 HTTP 客户端与语音/配置路由（`gateway` / `gateway_voice` / `config_gateway`）、会话流订阅与断点续订（`conversation`）、纯通知判定与摘要引擎（`notifications`）、工作区与会话投影（`workspace` / `session_source` / `session_menu` / `session_context`）、共享业务客户端（`automation` / `catalog` / `config` / `discovery` / `documents` / `goals` / `input_history` / `mcp_runtime` / `persona` / `pricing` / `secrets` / `usage` / `voice` / `voice_config`）。
- **留在 `axon-desktop` 独享**：系统托盘与全局热键（`desktop_shell`）、DWM Mica / Vibrancy 窗口材质（`window_effects`）、窗口几何记忆（`window_state`）、本地终端（`terminal`）、原生目录与文件关联（`picker` / `workspace_apps` / `workspace_files`）、WebView2 失败看护（`ui_failure`）、本地服务拉起（`service_recovery`）、本地调试桥（`dev_server`）与桌面自检（`self_check`）。

---

## 3. 前端共享核心（`packages/axon-ui-core`）

- 共享令牌 `packages/axon-ui-core/src/tokens.css` 是唯一主题事实源，桌面端与移动端通过 `@source` 与 `@import` 接入，不复制令牌文件。
- 通过 `HostBridge`（`packages/axon-ui-core/src/hostBridge.ts`）抽象原生 `invoke` 与外部请求通道，使 `backend.ts`、`ipc*.ts`、`connectionState.ts` 与全部会话/问答/目标/记忆/用量视图实现零重复维护。
- 桌面布局壳（`WindowChrome`、280px 侧栏、45% 右侧停靠栏、命令面板与桌面快捷键）留在 `crates/axon-desktop/ui`。
