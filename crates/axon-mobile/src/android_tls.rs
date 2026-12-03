//! Android 平台根证书验证器与 Kotlin 原生桥接类缓存（JVM 入口）。
//!
//! Android 上 `rustls-platform-verifier` 0.7、Keystore、本地通知与深链桥接均需
//! 访问 JVM；本模块在 Tauri 2 WebView 就绪后通过 `wry::JniHandle::exec` 捕获
//! `JavaVM`、Activity 上下文及应用类加载器内的 Kotlin 静态类全局引用，供任意后台
//! Rust 线程复用，非 Android 平台编译为空实现。

#[cfg(target_os = "android")]
mod imp {
    use std::ffi::c_void;
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::time::Duration;

    use jni::JavaVM;
    use jni::objects::{JClass, JObject};
    use jni::refs::Global;
    use tauri::Manager;

    /// 等待 Android JVM 初始化完成的最长时间；正常在几毫秒内完成。
    const READY_TIMEOUT: Duration = Duration::from_secs(3);

    /// 已缓存的 Android JVM 上下文与应用类全局引用。
    pub struct AndroidBridgeHandles {
        /// 当前进程唯一的 Android ART JavaVM 实例。
        pub vm: JavaVM,
        /// 主 Activity 上下文全局引用。
        pub context: Global<JObject<'static>>,
        /// `com.axon.mobile.AxonKeyStore` 类引用。
        pub keystore_class: Global<JClass<'static>>,
        /// `com.axon.mobile.AxonNotifier` 类引用。
        pub notifier_class: Global<JClass<'static>>,
        /// `com.axon.mobile.AxonDeepLinkBridge` 类引用。
        pub deeplink_class: Global<JClass<'static>>,
        /// `com.axon.mobile.AxonNativeUi` 类引用。
        pub native_ui_class: Global<JClass<'static>>,
        /// `com.axon.mobile.AxonShareBridge` 类引用。
        pub share_class: Global<JClass<'static>>,
    }

    static HANDLES: OnceLock<AndroidBridgeHandles> = OnceLock::new();

    fn ready_gate() -> &'static (Mutex<bool>, Condvar) {
        static GATE: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
        GATE.get_or_init(|| (Mutex::new(false), Condvar::new()))
    }

    fn mark_ready() {
        let (lock, condvar) = ready_gate();
        let mut ready = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *ready = true;
        condvar.notify_all();
    }

    fn cache_handles(
        env: &mut jni::Env<'_>,
        context: &JObject<'_>,
    ) -> Result<(), jni::errors::Error> {
        if HANDLES.get().is_some() {
            return Ok(());
        }
        let vm = env.get_java_vm()?;
        let ctx_global = env.new_global_ref(context)?;
        let ks_cls = env.find_class(jni::jni_str!("com/axon/mobile/AxonKeyStore"))?;
        let ks_global = env.new_global_ref(&ks_cls)?;
        let nt_cls = env.find_class(jni::jni_str!("com/axon/mobile/AxonNotifier"))?;
        let nt_global = env.new_global_ref(&nt_cls)?;
        let dl_cls = env.find_class(jni::jni_str!("com/axon/mobile/AxonDeepLinkBridge"))?;
        let dl_global = env.new_global_ref(&dl_cls)?;
        let ui_cls = env.find_class(jni::jni_str!("com/axon/mobile/AxonNativeUi"))?;
        let ui_global = env.new_global_ref(&ui_cls)?;
        let sh_cls = env.find_class(jni::jni_str!("com/axon/mobile/AxonShareBridge"))?;
        let sh_global = env.new_global_ref(&sh_cls)?;
        let _ = HANDLES.set(AndroidBridgeHandles {
            vm,
            context: ctx_global,
            keystore_class: ks_global,
            notifier_class: nt_global,
            deeplink_class: dl_global,
            native_ui_class: ui_global,
            share_class: sh_global,
        });
        Ok(())
    }

    /// 在 `jni 0.22` 域内完成 `rustls-platform-verifier` 与 Kotlin 桥接类注册。
    fn init_verifier_from_raw(raw_env: *mut c_void, raw_ctx: *mut c_void) -> Result<(), String> {
        if raw_env.is_null() || raw_ctx.is_null() {
            return Err("Android JNI 环境或 Activity 上下文指针为空".to_owned());
        }
        // SAFETY: `raw_env` 来自当前已附着 JVM 的 Android UI 线程；`raw_ctx` 是调用方
        // 通过 `new_local_ref` 新建并经 `into_raw` 移交所有权的独立局部引用。
        let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env.cast::<jni::sys::JNIEnv>()) };
        match unowned
            .with_env(|env| -> Result<(), jni::errors::Error> {
                let context = unsafe { jni::objects::JObject::from_raw(env, raw_ctx.cast()) };
                if let Err(err) = cache_handles(env, &context) {
                    eprintln!("WARNING: 缓存 Android 原生桥接类失败：{err}");
                }
                rustls_platform_verifier::android::init_with_env(env, context)
            })
            .into_outcome()
        {
            jni::Outcome::Ok(()) => Ok(()),
            jni::Outcome::Err(error) => Err(format!("注册 Android 平台根证书验证器失败：{error}")),
            jni::Outcome::Panic(_) => Err("注册 Android 平台根证书验证器时发生异常中断".to_owned()),
        }
    }

    /// 从 Tauri 主窗口的 WebView 调度一次 JNI 回调，完成平台根证书与桥接注册。
    pub fn install_from_app(app: &tauri::App) {
        let Some(window) = app.get_webview_window("main") else {
            eprintln!("WARNING: 未找到 main 窗口，跳过 Android 平台根证书验证器注册");
            mark_ready();
            return;
        };
        let scheduled = window.with_webview(|platform_webview| {
            platform_webview
                .jni_handle()
                .exec(|env, activity, _webview| {
                    match env.new_local_ref(activity) {
                        Ok(local_ctx) => {
                            let raw_env = env.get_raw();
                            let raw_ctx = local_ctx.into_raw();
                            if let Err(reason) =
                                init_verifier_from_raw(raw_env.cast(), raw_ctx.cast())
                            {
                                eprintln!("WARNING: {reason}");
                            }
                        }
                        Err(error) => {
                            eprintln!("WARNING: 无法复制 Android Activity 局部引用：{error}");
                        }
                    }
                    mark_ready();
                });
        });
        if let Err(error) = scheduled {
            eprintln!("WARNING: 调度 Android WebView JNI 初始化失败：{error}");
            mark_ready();
        }
    }

    /// 等待 Android 平台根证书验证器与桥接就绪，避免冷启动首条调用抢跑。
    pub fn wait_ready() {
        let (lock, condvar) = ready_gate();
        let ready = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *ready {
            return;
        }
        let _ = condvar.wait_timeout_while(ready, READY_TIMEOUT, |done| !*done);
    }

    /// 在附着当前线程的 JNI 域内调用缓存的 Android Kotlin 桥接类。
    ///
    /// # Errors
    ///
    /// 宿主未完成初始化或 JNI 调用失败时返回中文错误说明。
    pub fn with_android_bridge<F, T>(f: F) -> Result<T, String>
    where
        F: FnOnce(&mut jni::Env<'_>, &AndroidBridgeHandles) -> Result<T, jni::errors::Error>,
    {
        wait_ready();
        let handles = HANDLES
            .get()
            .ok_or_else(|| "Android 原生桥接尚未完成初始化".to_owned())?;
        handles
            .vm
            .attach_current_thread(|env| f(env, handles))
            .map_err(|error| format!("调用 Android 原生桥接失败：{error}"))
    }
}

#[cfg(not(target_os = "android"))]
mod imp {
    /// 非 Android 平台无需额外的 JVM 验证器注册。
    pub fn install_from_app(_app: &tauri::App) {}

    /// 非 Android 平台直接返回。
    pub fn wait_ready() {}
}

#[cfg(target_os = "android")]
pub use imp::with_android_bridge;
pub use imp::{install_from_app, wait_ready};
