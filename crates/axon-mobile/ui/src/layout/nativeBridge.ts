import { invoke } from '@tauri-apps/api/core';

export type MobileHapticKind = 'selection' | 'long_press' | 'confirm';

declare global {
  interface Window {
    __axonHandleBack?: () => boolean;
    __axonOnAppBackground?: () => void;
    __axonOnNewIntent?: () => void;
  }
}

const backStack: Array<() => boolean> = [];
const backgroundListeners = new Set<() => void>();
const newIntentListeners = new Set<() => void>();

/** 同步 Android 顶部状态栏与底部导航栏图标极性（纸白用深色图标，黑曜石用浅色图标）。 */
export function syncSystemBars(dark: boolean): void {
  void invoke('mobile_sync_system_bars', { dark }).catch(() => {
    // 浏览器预览或非 Android 平台忽略系统栏桥接。
  });
}

/** 触发一次轻量原生触觉反馈。 */
export function triggerHaptic(kind: MobileHapticKind = 'selection'): void {
  void invoke('mobile_haptic', { kind }).catch(() => {
    // 非移动原生环境静默退化。
  });
}

/**
 * 判断右键/长按原生网页菜单是否应当屏蔽。
 *
 * 仅允许真实输入框与显式标记可选的正文/代码块唤起系统选区菜单，其余控件与壳层一律拦截。
 */
export function shouldSuppressContextMenu(tagName: string, insideSelectable: boolean): boolean {
  const upper = tagName.trim().toUpperCase();
  if (upper === 'INPUT' || upper === 'TEXTAREA') {
    return false;
  }
  return !insideSelectable;
}

/** 分发当前系统返回动作（后进先出，由最顶层浮层优先消费）。 */
export function dispatchMobileBack(): boolean {
  for (let i = backStack.length - 1; i >= 0; i -= 1) {
    const handler = backStack[i];
    if (handler !== undefined && handler()) {
      return true;
    }
  }
  return false;
}

/** 注册系统返回拦截处理器，返回注销函数。 */
export function registerBackHandler(handler: () => boolean): () => void {
  backStack.push(handler);
  if (typeof window !== 'undefined') {
    window.__axonHandleBack = dispatchMobileBack;
  }
  return () => {
    const idx = backStack.lastIndexOf(handler);
    if (idx >= 0) {
      backStack.splice(idx, 1);
    }
    if (typeof window !== 'undefined' && backStack.length === 0) {
      window.__axonHandleBack = dispatchMobileBack;
    }
  };
}

/** 派发系统切后台信号（来电/锁屏/切出应用），用于 0 延迟释放麦克风与租约。 */
export function dispatchAppBackground(): void {
  for (const listener of backgroundListeners) {
    listener();
  }
}

/** 注册切后台实时回调，返回注销函数。 */
export function registerBackgroundHandler(handler: () => void): () => void {
  backgroundListeners.add(handler);
  if (typeof window !== 'undefined') {
    window.__axonOnAppBackground = dispatchAppBackground;
  }
  return () => {
    backgroundListeners.delete(handler);
  };
}

/** 派发前台新 Intent（通知深链 / 分屏分享）到达事件。 */
export function dispatchNewIntent(): void {
  for (const listener of newIntentListeners) {
    listener();
  }
}

/** 注册前台新 Intent 实时刷新回调，返回注销函数。 */
export function registerNewIntentHandler(handler: () => void): () => void {
  newIntentListeners.add(handler);
  if (typeof window !== 'undefined') {
    window.__axonOnNewIntent = dispatchNewIntent;
  }
  return () => {
    newIntentListeners.delete(handler);
  };
}
