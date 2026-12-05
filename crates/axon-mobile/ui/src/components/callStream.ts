import * as React from 'react';

/*
 * 通话页字幕流的进程级小仓库。
 *
 * 为什么不用 React state 逐层传：语音识别中间结果每秒会变好几次，若把它放进
 * MobileWorkspaceHome 这类整页组件的 state，一帧要重建整棵工作台树。这里把
 * 「谁在说、说了什么」收成订阅式的外部快照，只有真正画字幕的那一小块订阅。
 *
 * 规模也是固定的：历史行最多 MAX_LINES 条，多余的整条丢弃，DOM 不随通话时长增长。
 */

/** 一条已经定稿的字幕。`id` 只用于稳定 key。 */
export interface CallLine {
  id: number;
  role: 'user' | 'assistant';
  text: string;
}

export interface CallStreamState {
  /** 已定稿的历史行，最多 MAX_LINES 条。 */
  lines: CallLine[];
  /** 正在生成的那一条（ASR 中间结果或流式回复）；没有则为 null。 */
  draft: { role: 'user' | 'assistant'; text: string } | null;
}

const MAX_LINES = 4;

let nextId = 1;
let state: CallStreamState = { lines: [], draft: null };
let version = 0;
const listeners = new Set<() => void>();

function emit(next: CallStreamState): void {
  state = next;
  version += 1;
  for (const listener of listeners) listener();
}

export function subscribeCallStream(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function readVersion(): number {
  return version;
}

export function getCallStream(): CallStreamState {
  return state;
}

/** 覆盖当前草稿；空串表示这一条散场。内容没变时不动版本，避免无意义重渲染。 */
export function setCallDraft(role: 'user' | 'assistant', text: string): void {
  const next: CallStreamState['draft'] = text.length === 0 ? null : { role, text };
  if (next === null && state.draft === null) return;
  if (
    next !== null &&
    state.draft !== null &&
    state.draft.role === role &&
    state.draft.text === text
  ) {
    return;
  }
  emit({ lines: state.lines, draft: next });
}

/** 定稿一条，插到末尾；超过上限的旧行整条丢弃。 */
export function commitCallLine(role: 'user' | 'assistant', text: string): void {
  const body = text.trim();
  if (body.length === 0) return;
  const lines = [...state.lines, { id: nextId, role, text: body }];
  nextId += 1;
  emit({ lines: lines.slice(-MAX_LINES), draft: null });
}

/** 挂断时清场，下一次通话从空字幕开始。 */
export function resetCallStream(): void {
  if (state.lines.length === 0 && state.draft === null) return;
  emit({ lines: [], draft: null });
}

/**
 * 订阅字幕快照。
 *
 * `useSyncExternalStore` 的 getSnapshot 必须是稳定标量，这里用自增版本号，
 * 快照本体通过 `getCallStream()` 读，`useMemo` 让同版本下引用不变。
 */
export function useCallStream(): CallStreamState {
  const liveVersion = React.useSyncExternalStore(
    subscribeCallStream,
    readVersion,
    readVersion,
  );
  return React.useMemo(() => getCallStream(), [liveVersion]);
}
