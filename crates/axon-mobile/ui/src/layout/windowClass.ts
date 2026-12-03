import { useEffect, useState } from 'react';

/** 移动端与平板三档窗口尺寸分级（设计系统 §16.1）。 */
export type MobileWindowClass = 'compact' | 'medium' | 'expanded';

/** 高度兜底阈值：低于该高度的横屏手机强制归入 `compact`，避免多栏压扁正文与输入区。 */
export const COMPACT_HEIGHT_CEILING = 480;
/** `Compact` 与 `Medium` 宽度分界（逻辑像素）。 */
export const MEDIUM_WIDTH_MIN = 600;
/** `Medium` 与 `Expanded` 宽度分界（逻辑像素）。 */
export const EXPANDED_WIDTH_MIN = 840;

/**
 * 按设计系统 §16.1 对逻辑像素视口进行三档布局分级。
 *
 * 任何 `height < 480` 的横屏手机（如 `915x412`）强制归入 `compact`。
 */
export function classifyWindow(width: number, height: number): MobileWindowClass {
  if (!Number.isFinite(width) || !Number.isFinite(height)) {
    return 'compact';
  }
  if (width < MEDIUM_WIDTH_MIN || height < COMPACT_HEIGHT_CEILING) {
    return 'compact';
  }
  if (width < EXPANDED_WIDTH_MIN) {
    return 'medium';
  }
  return 'expanded';
}

function readViewportClass(): MobileWindowClass {
  if (typeof window === 'undefined') {
    return 'compact';
  }
  return classifyWindow(window.innerWidth, window.innerHeight);
}

/** 实时跟踪窗口尺寸分级的 React Hook，并将结论同步到根属性便于样式与自动化验收。 */
export function useWindowClass(): MobileWindowClass {
  const [windowClass, setWindowClass] = useState<MobileWindowClass>(readViewportClass);

  useEffect(() => {
    const sync = (): void => {
      const next = readViewportClass();
      setWindowClass(next);
      document.documentElement.dataset.layoutClass = next;
    };
    sync();
    window.addEventListener('resize', sync);
    return () => {
      window.removeEventListener('resize', sync);
    };
  }, []);

  return windowClass;
}
