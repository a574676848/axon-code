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

---

## 4. 移动端宿主工程（`crates/axon-mobile`）与跨平台构建基线

- **客户端根目录与身份注入**：移动端在 Tauri `setup` 早期注入 `ClientIdentity::app()`，并通过 `axon_client_core::connection::store::install_client_root` 将应用专属数据目录（`app_data_dir()`）写入运行态，不修改进程环境变量，也不在零档案时自动生成本机 `local` 档案。
- **Android 系统证书验证桥接**：`crates/axon-mobile/src/android_tls.rs` 在 WebView 就绪后经 `wry::JniHandle::exec` 复制 Activity 上下文局部引用并移交至 `rustls_platform_verifier::android::init_with_env`，配合条件变量门控避免冷启动首次 HTTPS / WebSocket 探活抢跑；Android Gradle 侧通过 `cargo metadata` 动态接入 `rustls-platform-verifier-android` Maven 产物并保留 ProGuard 规则。
- **零本机污染的容器化 Android 构建**：可通过 `tools/android-builder/Dockerfile` 与 `scripts/build-android-docker.ps1` 在任意可用的 Docker 引擎（含远程 SSH 上下文）构建 `aarch64-linux-android` 与 `x86_64-linux-android` 双架构 APK，使用命名卷持久化 Cargo 与 Gradle 缓存而不依赖本机 JDK/NDK 安装。

---

## 5. 移动端原生交互与阅读规范

1. **禁止 Web 交互违和感**：
   - 禁止双指缩放、双击放大、长按图片/链接系统呼出菜单、非正文与非输入区右键/长按浏览器菜单；
   - Android `WebView` 关闭边缘拉伸光晕（`OVER_SCROLL_NEVER`）、关闭原生双轴滚动条并固定字号缩放比例（`textZoom = 100`）；
   - 触控设备禁止粘滞悬浮反馈，交互项仅保留按下态微缩与不透明度反馈（动效只使用合成器属性 `transform` 与 `opacity`）。
2. **原生导航几何与单一顶栏**：
   - 全页共用唯一的 `52px` 顶部应用栏（左侧退回上一条或抽屉按钮、中部可点击主机与会话标题、右侧高频会话操作），禁止桌面端与子视图双顶栏叠放；
   - 导航抽屉支持左边缘向右滑动手势呼出与滑回关闭；次级操作（子代理列表、会话重命名/置顶/归档、主机快捷切换与重连）统一使用带顶部拖把条（grab handle）的原生底部弹出表单（Bottom Sheet），操作键高不小于 `48px`；
   - 手机竖屏底部切换栏仅在软键盘收起时常驻，软键盘弹出自动隐藏，避免挤压正文与输入坞。
3. **Android 原生系统集成**：
   - 配置 `windowSoftInputMode="adjustResize"`，切换 `paper` / `obsidian` 主题时同步更新系统状态栏与导航栏图标极性；
   - 接入 `OnBackPressedDispatcher`，按「底部表单 -> 导航抽屉 -> 上层会话 -> 切回对话页 -> `moveTaskToBack` 退至后台」优先级响应系统返回手势与物理返回键；
   - 导航切换、长按触发菜单与发送确认等高频动作触发原生触觉反馈（Haptic）。
4. **移动端阅读与输入人体工学**：
   - 对话流使用贴合窄屏的全宽边距（`14px`），移除桌面端右侧悬浮刻度条（`MessageRail`），「回到最新」按钮放大为触控友好尺寸；
   - 移动端正文与代码块行间舒适可读（`15.5px / 1.65`），代码块与宽表支持单手横向惯性滑动并隔离返回手势冲突；
   - 输入框字号取 `16px` 防止 iOS 聚焦自动放大，软键盘按 `Enter` 执行换行（发送按钮或外接键盘 `Cmd/Ctrl + Enter` 提交），主按钮区内置图片选择入口，点击对话流空白处自动收起软键盘。
