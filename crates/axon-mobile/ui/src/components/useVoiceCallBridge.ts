import { useEffect, useRef, useState } from 'react';

import type { TurnState } from '@axon/ui-core/conversation/transcript';
import { commitCallLine, setCallDraft } from './callStream';

/*
 * 通话页与主对话之间的桥：字幕同步，以及把「开始／挂断」暴露给宿主。
 *
 * 这三段都只改通话页的轻量 store 或令牌，与对话正文的渲染无关；单独成篇让会话视图
 * 只保留布局与提交链路，也让「哪一句该进字幕」只有一份判据。
 */

export interface VoiceCallBridgeOptions {
  /** 当前会话的轮次投影：字幕取最后一条 assistant 单元。 */
  turns: readonly TurnState[];
  /** 宿主（首屏顶栏）注入的「开始语音」回调。 */
  voiceStartHook?: (start: () => void) => void;
  /** 宿主注入的「挂断」回调。 */
  voiceStopHook?: (stop: () => void) => void;
}

export interface VoiceCallBridge {
  /** 输入坞据此重新开始一路语音：令牌 +1。 */
  voiceStartToken: number;
  /** 输入坞据此收线（与 Esc 同一条 closeToIdle）：令牌 +1。 */
  voiceStopToken: number;
  /** 视图自己的「打电话」入口：切到通话页并起一路语音。 */
  startVoice: () => void;
}

export function useVoiceCallBridge({
  turns,
  voiceStartHook,
  voiceStopHook,
}: VoiceCallBridgeOptions): VoiceCallBridge {
  const [voiceStartToken, setVoiceStartToken] = useState(0);
  const [voiceStopToken, setVoiceStopToken] = useState(0);
  /** 已经定稿进字幕的那条 assistant 单元：同一个单元只提交一次。 */
  const callAssistantRef = useRef<string | null>(null);

  useEffect(() => {
    for (let turnIndex = turns.length - 1; turnIndex >= 0; turnIndex -= 1) {
      const cells = turns[turnIndex].cells;
      for (let cellIndex = cells.length - 1; cellIndex >= 0; cellIndex -= 1) {
        const cell = cells[cellIndex];
        if (cell.role !== 'assistant') continue;
        if (cell.streaming) {
          setCallDraft('assistant', cell.text);
          return;
        }
        if (cell.id !== callAssistantRef.current) {
          callAssistantRef.current = cell.id;
          commitCallLine('assistant', cell.text);
        }
        return;
      }
    }
  }, [turns]);

  // 宿主（首屏顶栏）要能直接发起通话：把内部这条「令牌 +1」暴露出去。
  useEffect(() => {
    if (voiceStartHook === undefined) return undefined;
    voiceStartHook(() => setVoiceStartToken((value) => value + 1));
    return () => voiceStartHook(() => {});
  }, [voiceStartHook]);

  // 挂断要走同一条收口：令牌 +1 让输入坞自己 closeToIdle，而不是只掐后端会话。
  useEffect(() => {
    if (voiceStopHook === undefined) return undefined;
    voiceStopHook(() => setVoiceStopToken((value) => value + 1));
    return () => voiceStopHook(() => {});
  }, [voiceStopHook]);

  return {
    voiceStartToken,
    voiceStopToken,
    startVoice: () => setVoiceStartToken((value) => value + 1),
  };
}
