import React from 'react';
import { subscribeLevel } from '../../speech/levelBus';
import { onThemeChange } from '../../theme';

/*
 * 声波微动画基元：全站表达「正在收音 / 正在播报」只用这一份实现。
 *
 * 采用中心对称的有机声学轮廓（5 柱或 7 柱）：
 * 1. DOM 彻底解耦：振幅进入非响应式环形缓冲区，由 rAF 在高 DPI Canvas 上统一绘制，
 *    React 全程只渲染一次；
 * 2. 攻击快、回落慢包络平滑 + 静室微弱呼吸基底，聆听与播报两态均有细腻生命感；
 * 3. 静息收敛至 0.001 以下自动停表（待机 0% CPU），减弱动效下直接绘静态对称刻度。
 */

/** 每档几何：柱数、柱宽、画布高、柱间距与中心对称系数（逻辑像素）。 */
const GEOMETRY = {
  xs: { bars: 5, width: 2, height: 12, gap: 1.5, profile: [0.42, 0.78, 1, 0.78, 0.42] },
  sm: { bars: 5, width: 2.2, height: 14, gap: 2, profile: [0.42, 0.8, 1, 0.8, 0.42] },
  md: { bars: 7, width: 2.5, height: 18, gap: 2, profile: [0.34, 0.62, 0.88, 1, 0.88, 0.62, 0.34] },
} as const;

/** 振幅收敛到此值以下即停表：再画下去只是空转耗电。 */
const SLEEP_THRESHOLD = 0.001;

/** 环形缓冲区的采样数：60 帧每秒下约半秒包络历史。 */
const RING_SIZE = 32;

/** 中心向两侧扩散的采样步距：让声波呈现由中心向外推开的律动。 */
const CENTER_STRIDE = 3;

/** 包络攻击与回落系数：起音灵巧、收音柔和。 */
const ATTACK_ALPHA = 0.38;
const RELEASE_ALPHA = 0.15;

export type VoiceWaveSize = keyof typeof GEOMETRY;

export interface VoiceWaveProps {
  /** 是否处于活跃发声/收音态；静息时衰减并停表。 */
  active: boolean;
  /** 几何档位。 */
  size?: VoiceWaveSize;
  /** 附加类名，只用于布局与取色（取 currentColor）。 */
  className?: string;
}

/** 把包络电平映射为柱体高度占比（0.22..1）。 */
function scaleFor(level: number, factor: number, floor: number): number {
  const energy = Math.min(1, Math.max(0, level));
  return Math.min(1, 0.22 + (floor + energy * (1 - floor)) * factor * 0.78);
}

/** 系统是否要求减少动效；变化时跟着切换。 */
function usePrefersReducedMotion(): boolean {
  const query = '(prefers-reduced-motion: reduce)';
  const subscribe = React.useCallback((onChange: () => void) => {
    if (typeof window === 'undefined' || !window.matchMedia) return () => undefined;
    const media = window.matchMedia(query);
    media.addEventListener('change', onChange);
    return () => media.removeEventListener('change', onChange);
  }, []);
  const read = React.useCallback(() => {
    if (typeof window === 'undefined' || !window.matchMedia) return false;
    return window.matchMedia(query).matches;
  }, []);
  return React.useSyncExternalStore(subscribe, read, () => false);
}

/** 胶囊柱体的兼容画法。 */
function fillBar(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  width: number,
  height: number,
): void {
  const radius = Math.min(width / 2, height / 2);
  ctx.beginPath();
  if (typeof ctx.roundRect === 'function') {
    ctx.roundRect(x, y, width, height, radius);
  } else {
    ctx.moveTo(x + radius, y);
    ctx.arcTo(x + width, y, x + width, y + height, radius);
    ctx.arcTo(x + width, y + height, x, y + height, radius);
    ctx.arcTo(x, y + height, x, y, radius);
    ctx.arcTo(x, y, x + width, y, radius);
    ctx.closePath();
  }
  ctx.fill();
}

export const VoiceWave: React.FC<VoiceWaveProps> = ({ active, size = 'sm', className = '' }) => {
  const geometry = GEOMETRY[size];
  const canvasRef = React.useRef<HTMLCanvasElement>(null);
  const reduced = usePrefersReducedMotion();
  const ringRef = React.useRef<Float32Array>(new Float32Array(RING_SIZE));
  const headRef = React.useRef(0);
  const targetRef = React.useRef(0);
  const smoothedRef = React.useRef(0);
  const phaseRef = React.useRef(0);
  const lastTickAtRef = React.useRef(0);
  const rafRef = React.useRef(0);
  const runningRef = React.useRef(false);
  const inkRef = React.useRef('');
  const activeRef = React.useRef(active);
  activeRef.current = active;

  const readInk = React.useCallback(() => {
    const canvas = canvasRef.current;
    if (canvas === null) return;
    const ink = window.getComputedStyle(canvas).color;
    if (ink.length > 0) inkRef.current = ink;
  }, []);

  const pushSample = React.useCallback((level: number) => {
    const ring = ringRef.current;
    ring[headRef.current] = Math.min(1, Math.max(0, level));
    headRef.current = (headRef.current + 1) % RING_SIZE;
    let peak = 0;
    for (let index = 0; index < ring.length; index += 1) {
      if (ring[index] > peak) peak = ring[index];
    }
    return peak;
  }, []);

  const sampleAt = React.useCallback((offset: number) => {
    const index = (headRef.current - 1 - offset + RING_SIZE * 2) % RING_SIZE;
    return ringRef.current[index];
  }, []);

  const draw = React.useCallback(() => {
    const canvas = canvasRef.current;
    if (canvas === null) return;
    const dpr = window.devicePixelRatio > 0 ? window.devicePixelRatio : 1;
    const logicalWidth = geometry.bars * geometry.width + (geometry.bars - 1) * geometry.gap;
    const pixelWidth = Math.max(1, Math.round(logicalWidth * dpr));
    const pixelHeight = Math.max(1, Math.round(geometry.height * dpr));
    if (canvas.width !== pixelWidth || canvas.height !== pixelHeight) {
      canvas.width = pixelWidth;
      canvas.height = pixelHeight;
    }
    const ctx = canvas.getContext('2d');
    if (ctx === null) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, logicalWidth, geometry.height);
    if (inkRef.current.length > 0) ctx.fillStyle = inkRef.current;
    const center = (geometry.bars - 1) / 2;
    for (let index = 0; index < geometry.bars; index += 1) {
      const factor = geometry.profile[index];
      const distance = Math.abs(index - center);
      if (reduced) {
        const staticScale = activeRef.current ? 0.28 + factor * 0.62 : 0.22 + factor * 0.28;
        const barHeight = Math.max(2, geometry.height * staticScale);
        const x = index * (geometry.width + geometry.gap);
        fillBar(ctx, x, (geometry.height - barHeight) / 2, geometry.width, barHeight);
        continue;
      }
      const sample = sampleAt(Math.round(distance) * CENTER_STRIDE);
      // 活跃态在静室中也保留极柔和的微幅谐波呼吸，传达「麦克风/播报已就绪」。
      const harmonic = activeRef.current
        ? 0.09 + 0.06 * Math.sin(phaseRef.current + index * 0.85)
        : 0;
      const scale = scaleFor(sample, factor, harmonic);
      const barHeight = Math.max(2, geometry.height * scale);
      const x = index * (geometry.width + geometry.gap);
      fillBar(ctx, x, (geometry.height - barHeight) / 2, geometry.width, barHeight);
    }
  }, [geometry, reduced, sampleAt]);

  const startLoop = React.useCallback(() => {
    if (runningRef.current) return;
    runningRef.current = true;
    lastTickAtRef.current = 0;
    const tick = (now: number) => {
      rafRef.current = 0;
      const prev = lastTickAtRef.current;
      lastTickAtRef.current = now;
      const dt = prev > 0 ? Math.min(0.05, Math.max(0.004, (now - prev) / 1000)) : 1 / 60;
      const frameScale = dt * 60;
      const rawTarget = activeRef.current ? targetRef.current : 0;
      const baseAlpha = rawTarget > smoothedRef.current ? ATTACK_ALPHA : RELEASE_ALPHA;
      const alpha = 1 - Math.pow(1 - baseAlpha, frameScale);
      smoothedRef.current += (rawTarget - smoothedRef.current) * alpha;
      if (smoothedRef.current < SLEEP_THRESHOLD) smoothedRef.current = 0;
      phaseRef.current += 0.09 * frameScale;
      const peak = pushSample(smoothedRef.current);
      draw();
      if (!activeRef.current && peak < SLEEP_THRESHOLD) {
        ringRef.current.fill(0);
        targetRef.current = 0;
        smoothedRef.current = 0;
        lastTickAtRef.current = 0;
        runningRef.current = false;
        return;
      }
      rafRef.current = window.requestAnimationFrame(tick);
    };
    rafRef.current = window.requestAnimationFrame(tick);
  }, [draw, pushSample]);

  const stopLoop = React.useCallback(() => {
    if (rafRef.current !== 0) window.cancelAnimationFrame(rafRef.current);
    rafRef.current = 0;
    lastTickAtRef.current = 0;
    runningRef.current = false;
  }, []);

  React.useEffect(() => {
    readInk();
    draw();
    return onThemeChange(() => {
      readInk();
      draw();
    });
  }, [active, className, draw, readInk]);

  React.useEffect(() => {
    if (reduced) {
      stopLoop();
      ringRef.current.fill(0);
      targetRef.current = 0;
      smoothedRef.current = 0;
      draw();
      return undefined;
    }
    if (!active) {
      targetRef.current = 0;
      startLoop();
      return stopLoop;
    }
    const unsubscribe = subscribeLevel((level) => {
      targetRef.current = level;
      startLoop();
    });
    startLoop();
    return unsubscribe;
  }, [active, draw, reduced, startLoop, stopLoop]);

  React.useEffect(() => stopLoop, [stopLoop]);

  const logicalWidth = geometry.bars * geometry.width + (geometry.bars - 1) * geometry.gap;

  return (
    <canvas
      ref={canvasRef}
      aria-hidden="true"
      data-voice-wave={active ? 'active' : 'idle'}
      style={{ width: logicalWidth, height: geometry.height }}
      className={`inline-block shrink-0 ${active ? 'text-current' : 'text-current/45'} ${className}`}
    />
  );
};
