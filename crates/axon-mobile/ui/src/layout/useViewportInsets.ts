import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { registerBackgroundHandler } from './nativeBridge';

/**
 * 计算移动端软键盘抬起导致的底部避让高度（逻辑像素）。
 *
 * 使用 `window.innerHeight - visualViewport.height - visualViewport.offsetTop`，
 * 仅在合理键盘高度差（>= 48px）时生效，避免浏览器地址栏抖动引起误触。
 */
export function computeKeyboardInset(
  windowInnerHeight: number,
  viewportHeight: number,
  viewportOffsetTop = 0,
): number {
  if (!Number.isFinite(windowInnerHeight) || !Number.isFinite(viewportHeight)) {
    return 0;
  }
  const safeOffset = Number.isFinite(viewportOffsetTop) ? Math.max(0, viewportOffsetTop) : 0;
  const delta = Math.round(windowInnerHeight - viewportHeight - safeOffset);
  return delta >= 48 ? delta : 0;
}

/** 判定键盘事件是否仍处于中文/日文 IME 组合输入态。 */
export function isImeComposingKey(event: {
  isComposing?: boolean;
  keyCode?: number;
  nativeEvent?: { isComposing?: boolean };
}): boolean {
  return (
    event.isComposing === true ||
    event.nativeEvent?.isComposing === true ||
    event.keyCode === 229
  );
}

export interface ViewportInsetsState {
  /** 当前软键盘占用高度（px）；收起时为 0。 */
  keyboardInset: number;
  /** 是否正处于中文等 IME 组词阶段。 */
  imeComposing: boolean;
}

/**
 * 订阅 `visualViewport` 尺寸变化与 IME 组词事件、页面前后台可见态。
 *
 * 严格遵守 UI 契约：不注册任何全局滚动事件监听器。
 */
export function useViewportInsets(): ViewportInsetsState {
  const [keyboardInset, setKeyboardInset] = useState(0);
  const [imeComposing, setImeComposing] = useState(false);

  useEffect(() => {
    const updateInset = (): void => {
      const vv = window.visualViewport;
      const inset =
        vv !== undefined && vv !== null
          ? computeKeyboardInset(window.innerHeight, vv.height, vv.offsetTop)
          : 0;
      setKeyboardInset(inset);
      document.documentElement.style.setProperty('--keyboard-inset', `${inset}px`);
    };

    const onCompStart = (): void => setImeComposing(true);
    const onCompEnd = (): void => setImeComposing(false);
    const releaseMicOnBackground = (): void => {
      void invoke('mobile_set_foreground', { foreground: false }).catch(() => {});
      void invoke('voice_cancel', { reason: 'client_close' }).catch(() => {});
    };
    const onVisibility = (): void => {
      const foreground = !document.hidden;
      void invoke('mobile_set_foreground', { foreground }).catch(() => {
        /* 预览环境无宿主页签状态时忽略 */
      });
      if (!foreground) {
        void invoke('voice_cancel', { reason: 'client_close' }).catch(() => {});
      }
    };

    updateInset();
    onVisibility();

    const vv = window.visualViewport;
    vv?.addEventListener('resize', updateInset);
    window.addEventListener('resize', updateInset);
    window.addEventListener('pagehide', releaseMicOnBackground);
    document.addEventListener('compositionstart', onCompStart);
    document.addEventListener('compositionend', onCompEnd);
    document.addEventListener('visibilitychange', onVisibility);
    const offBackground = registerBackgroundHandler(releaseMicOnBackground);

    return () => {
      vv?.removeEventListener('resize', updateInset);
      window.removeEventListener('resize', updateInset);
      window.removeEventListener('pagehide', releaseMicOnBackground);
      document.removeEventListener('compositionstart', onCompStart);
      document.removeEventListener('compositionend', onCompEnd);
      document.removeEventListener('visibilitychange', onVisibility);
      offBackground();
      document.documentElement.style.removeProperty('--keyboard-inset');
    };
  }, []);

  return { keyboardInset, imeComposing };
}
