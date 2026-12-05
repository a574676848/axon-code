import React from 'react';
import * as ipc from '@axon/ui-core/ipc';
import type { UpdateCheck } from '@axon/ui-core/types';

/*
 * 移动端的版本更新事实。
 *
 * 判据与桌面端同源：启动自动检测一次，抽屉入口和询问层读同一份结论。
 * 差别只在动作：移动端不能原地替换二进制，只能下载 APK 后拉起系统安装器，
 * 而且每一步都要用户在场，所以这里不设「静默更新」这种幻想。
 */

/** 检测阶段：还没开始、正在检测、已拿到结论（结论本身可能是失败）。 */
export type MobileUpdatePhase = 'idle' | 'checking' | 'ready';

/** 一份移动端更新事实。 */
export interface MobileUpdateState {
  phase: MobileUpdatePhase;
  /** 后端回执；还没检测完为空。 */
  result: UpdateCheck | null;
  /** 命令本身没跑通的原因；与「检测结论是失败」是两回事。 */
  error: string | null;
  /** 下载或安装的进行态文案；空闲为空。 */
  acting: string | null;
  /** 是否展示「是否现在更新」的询问层。 */
  promptOpen: boolean;
}

const INITIAL: MobileUpdateState = {
  phase: 'idle',
  result: null,
  error: null,
  acting: null,
  promptOpen: false,
};

let state: MobileUpdateState = INITIAL;
const listeners = new Set<() => void>();
/** 正在跑的那一次检测；同一时刻只允许一份。 */
let inFlight: Promise<void> | null = null;
/** 正在跑的那一次下载安装；避免连点重复下载几十兆。 */
let actionInFlight: Promise<void> | null = null;
/** 自动检测是否已经发起过：进程内只自动跑一次。 */
let autoStarted = false;

function publish(next: MobileUpdateState): void {
  state = next;
  for (const listener of listeners) listener();
}

/** 订阅更新事实，供 useSyncExternalStore 使用。 */
export function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 当前快照。引用只在事实变化时换，因此订阅方不会白渲染。 */
export function snapshot(): MobileUpdateState {
  return state;
}

/**
 * 检测一次更新。
 *
 * 重检期间保留上一份结论：入口不会在检测过程中闪一下，也不会先塌成「尚未检测」。
 */
export function checkForUpdate(): Promise<void> {
  if (inFlight !== null) return inFlight;
  publish({ ...state, phase: 'checking', error: null });
  inFlight = ipc
    .checkUpdate()
    .then((result) => {
      publish({ ...state, phase: 'ready', result, error: null });
    })
    .catch((failure: unknown) => {
      publish({
        ...state,
        phase: 'ready',
        result: null,
        error: failure instanceof Error ? failure.message : '检测更新失败',
      });
    })
    .finally(() => {
      inFlight = null;
    });
  return inFlight;
}

/**
 * 启动时自动检测一次；重复调用不会重复请求。
 *
 * 失败不自动重试：离线时重试只会把一次瞬时故障变成一串请求；要不要再试由用户决定。
 */
export function ensureUpdateChecked(): void {
  if (autoStarted) return;
  autoStarted = true;
  void checkForUpdate();
}

/** 打开「是否现在更新」的询问层；没有可用更新时不动。 */
export function openUpdatePrompt(): void {
  if (state.result === null || !state.result.update_available) return;
  publish({ ...state, promptOpen: true, error: null });
}

/** 关闭询问层。 */
export function closeUpdatePrompt(): void {
  if (!state.promptOpen) return;
  publish({ ...state, promptOpen: false });
}

/**
 * 下载 APK 并拉起系统安装器。
 *
 * 同一时刻只跑一次：下载是几十兆的写入，连点几次会把缓存目录写乱、也会白耗流量。
 */
export function installUpdate(): Promise<void> {
  if (actionInFlight !== null) return actionInFlight;
  const url = state.result?.download_url ?? '';
  if (url.length === 0) {
    publish({
      ...state,
      promptOpen: false,
      acting: null,
      error: '这次发布没有可安装的 APK 资产',
    });
    return Promise.resolve();
  }
  publish({ ...state, promptOpen: false, acting: '正在下载安装包…', error: null });
  actionInFlight = ipc
    .updateDownload(url)
    .then((path) => {
      publish({ ...state, acting: '正在拉起系统安装器…' });
      return ipc.updateInstall(path);
    })
    .then(() => {
      publish({ ...state, acting: null });
    })
    .catch((failure: unknown) => {
      publish({
        ...state,
        acting: null,
        error: failure instanceof Error ? failure.message : '更新失败',
      });
    })
    .finally(() => {
      actionInFlight = null;
    });
  return actionInFlight;
}

/** 订阅更新事实的 React 接口。 */
export function useMobileUpdate(): MobileUpdateState {
  return React.useSyncExternalStore(subscribe, snapshot, snapshot);
}
