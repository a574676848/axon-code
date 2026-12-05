import { useEffect, useRef } from 'react';

/*
 * 输入坞与外部语音入口之间的两条桥：字幕外送与「挂断」收线。
 *
 * 两件事都只改对端的轻量 store 或触发同一条 closeToIdle，与输入坞自身的渲染无关；
 * 单独成篇让输入坞只保留布局与提交链路。字幕不 setState：每个识别帧都重建输入坞
 * 会把整张卡片连带草稿一起重排。
 */

export interface VoiceDockBridgeOptions {
  /** 中间识别结果：只在变化时外送一次。 */
  partial: string;
  /** 收线：与 Esc、窗口失焦走同一条 closeToIdle。 */
  cancel: () => void;
  /** 对端的字幕 store；没有对端时省略。 */
  captionSink?: (text: string) => void;
  /** 外部入口发来的收线令牌：值变化即收线。 */
  stopToken?: number;
}

export function useVoiceDockBridge({
  partial,
  cancel,
  captionSink,
  stopToken = 0,
}: VoiceDockBridgeOptions): void {
  useEffect(() => {
    captionSink?.(partial);
  }, [partial, captionSink]);

  const stopTokenRef = useRef(stopToken);
  const cancelRef = useRef(cancel);
  cancelRef.current = cancel;
  useEffect(() => {
    if (stopToken === stopTokenRef.current) return;
    stopTokenRef.current = stopToken;
    cancelRef.current();
  }, [stopToken]);
}
