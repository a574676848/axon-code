import React from 'react';
import {
  SPACE_HOLD_MS,
  canStartSpaceHold,
  isSpaceHoldCancelledByKey,
  spaceHoldProgress,
  type SpaceKeyInput,
} from '../../speech/spaceHold';

/*
 * Space 长按唤醒与关闭的接线层：只管键盘事件、按住进度与到点回调。
 *
 * 全部防误触口径收在 spaceHold.ts，这里负责把它接到窗口事件上：
 * - 捕获阶段监听 keydown：蓄力起点与蓄力期间的全部 Space repeat 一律消费，
 *   防止页面向下滚动或触发按钮激活；
 * - 蓄力期间按下任意其它键、焦点落入输入区/按钮、松手、窗口失焦或切后台
 *   一律立即撤销蓄力，不留悬停态；
 * - 到点先归零再回调 toggle，用户看到的是「蓄满即开 / 蓄满即关」。
 */

export interface SpaceHoldOptions {
  /** 当前是否允许通过长按空格切换语音：入口可用且无授权弹窗时为真。 */
  armed: boolean;
  /** 输入坞是否有草稿或附件；有内容时空格属于打字。 */
  hasDraft: boolean;
  /** 按住满 3 秒后触发一次（开关连续语音）。 */
  onTrigger: () => void;
}

export interface SpaceHold {
  /** 蓄力进度，0..1；未在长按时为 0。 */
  progress: number;
}

/**
 * 焦点是否占住了空格。
 *
 * 文本框、可编辑区、按钮、弹窗与菜单等交互控件都要把空格留给自己或阻止误触发，
 * 这些时候空格不属于语音，长按判定直接让路。
 */
export function focusOwnsSpace(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  const tag = target.tagName;
  if (
    tag === 'INPUT' ||
    tag === 'TEXTAREA' ||
    tag === 'SELECT' ||
    tag === 'BUTTON' ||
    tag === 'A' ||
    tag === 'SUMMARY'
  ) {
    return true;
  }
  const role = target.getAttribute('role');
  if (
    role === 'textbox' ||
    role === 'button' ||
    role === 'combobox' ||
    role === 'listbox' ||
    role === 'dialog' ||
    role === 'alertdialog' ||
    role === 'menu' ||
    role === 'menuitem' ||
    role === 'menuitemcheckbox' ||
    role === 'menuitemradio' ||
    role === 'switch' ||
    role === 'checkbox' ||
    role === 'radio' ||
    role === 'tab' ||
    role === 'slider' ||
    role === 'spinbutton' ||
    role === 'option' ||
    role === 'link'
  ) {
    return true;
  }
  return (
    typeof target.closest === 'function' &&
    target.closest('[role="dialog"], [role="alertdialog"], [role="menu"]') !== null
  );
}

/** 从浏览器事件取出判定所需的字段。 */
function keyInput(event: KeyboardEvent): SpaceKeyInput {
  return {
    code: event.code,
    repeat: event.repeat,
    ctrlKey: event.ctrlKey,
    metaKey: event.metaKey,
    altKey: event.altKey,
    shiftKey: event.shiftKey,
    isComposing: event.isComposing,
    defaultPrevented: event.defaultPrevented,
  };
}

/** 蓄力进度 UI 更新最小间隔，避免 60/144fps 重绘整棵输入坞。 */
const PROGRESS_THROTTLE_MS = 32;
/** 蓄力进度变化最小步长。 */
const PROGRESS_THROTTLE_DELTA = 0.02;

export function useSpaceHold({ armed, hasDraft, onTrigger }: SpaceHoldOptions): SpaceHold {
  const [progress, setProgress] = React.useState(0);
  /** 按住起点；0 表示当前没有在按。 */
  const startedAt = React.useRef(0);
  const frame = React.useRef<number | null>(null);
  /** 满 3 秒触发后直到松开空格前继续吞掉 OS repeat，防止页面滚动。 */
  const suppressUntilKeyUp = React.useRef(false);
  const lastProgressRef = React.useRef({ at: 0, value: 0 });
  /** 监听器只读最新选项，文字或状态变化不必重新注册。 */
  const options = React.useRef({ armed, hasDraft, onTrigger });
  options.current = { armed, hasDraft, onTrigger };

  const cancel = React.useCallback((clearSuppress = true) => {
    if (frame.current !== null) {
      cancelAnimationFrame(frame.current);
      frame.current = null;
    }
    if (clearSuppress) suppressUntilKeyUp.current = false;
    startedAt.current = 0;
    lastProgressRef.current = { at: 0, value: 0 };
    setProgress(0);
  }, []);

  React.useEffect(() => {
    if (!armed && startedAt.current !== 0) cancel();
  }, [armed, cancel]);

  React.useEffect(() => {
    const tick = () => {
      const start = startedAt.current;
      if (start === 0) return;
      const now = performance.now();
      const elapsed = now - start;
      if (elapsed >= SPACE_HOLD_MS) {
        suppressUntilKeyUp.current = true;
        cancel(false);
        options.current.onTrigger();
        return;
      }
      const next = spaceHoldProgress(elapsed);
      const last = lastProgressRef.current;
      if (
        Math.abs(next - last.value) >= PROGRESS_THROTTLE_DELTA ||
        now - last.at >= PROGRESS_THROTTLE_MS
      ) {
        lastProgressRef.current = { at: now, value: next };
        setProgress(next);
      }
      frame.current = requestAnimationFrame(tick);
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (suppressUntilKeyUp.current) {
        if (event.code === 'Space') {
          event.preventDefault();
          event.stopImmediatePropagation();
          return;
        }
        suppressUntilKeyUp.current = false;
      }
      if (startedAt.current !== 0) {
        // 蓄力期间若按了其它键或组合修饰键，立即取消蓄力并放行该按键。
        if (isSpaceHoldCancelledByKey(event)) {
          cancel();
          return;
        }
        // 持续按住产生的 OS key-repeat 必须继续截停，否则 500ms 后页面会滚动。
        event.preventDefault();
        event.stopImmediatePropagation();
        return;
      }
      const current = options.current;
      if (!current.armed) return;
      const allowed = canStartSpaceHold(keyInput(event), {
        hasDraft: current.hasDraft,
        focusedInText: focusOwnsSpace(event.target),
      });
      if (!allowed) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      startedAt.current = performance.now();
      lastProgressRef.current = { at: startedAt.current, value: 0 };
      frame.current = requestAnimationFrame(tick);
    };

    const onKeyUp = (event: KeyboardEvent) => {
      if (event.code !== 'Space') return;
      if (suppressUntilKeyUp.current) {
        suppressUntilKeyUp.current = false;
        event.preventDefault();
      }
      if (startedAt.current !== 0) {
        event.preventDefault();
        cancel();
      }
    };

    const onFocusIn = (event: FocusEvent) => {
      if (startedAt.current !== 0 && focusOwnsSpace(event.target)) {
        cancel();
      }
    };

    const onVisibility = () => {
      if (document.hidden) cancel();
    };

    const onBlur = () => {
      cancel();
    };

    window.addEventListener('keydown', onKeyDown, { capture: true });
    window.addEventListener('keyup', onKeyUp, { capture: true });
    document.addEventListener('focusin', onFocusIn, { capture: true });
    window.addEventListener('blur', onBlur);
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      window.removeEventListener('keydown', onKeyDown, { capture: true });
      window.removeEventListener('keyup', onKeyUp, { capture: true });
      document.removeEventListener('focusin', onFocusIn, { capture: true });
      window.removeEventListener('blur', onBlur);
      document.removeEventListener('visibilitychange', onVisibility);
      if (frame.current !== null) cancelAnimationFrame(frame.current);
      suppressUntilKeyUp.current = false;
      startedAt.current = 0;
    };
  }, [cancel]);

  return { progress };
}
