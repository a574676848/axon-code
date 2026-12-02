/**
 * 语音输入控制器纯辅助函数（从 `useComposerVoice.ts` 拆出，保持 Hook 单一职责与可测性）。
 */

/** 把未知异常翻成中文结论。 */
export function describeVoiceFailure(failure: unknown): string {
  if (failure instanceof Error && failure.message.length > 0) return failure.message;
  if (typeof failure === 'string' && failure.length > 0) return failure;
  return '语音输入失败，请重试';
}

/**
 * 判断下行音频帧是否属于当前未被打断的轮次（P0-9 epoch 校验）。
 *
 * - 已被本地打断（`interruptedEpoch`）的同代或过期帧一律丢弃，避免延迟到达的音频块重入播放；
 * - 当当前已知轮次（`currentEpoch > 0`）与帧携带的 `frameEpoch` 不一致时拒绝旧帧。
 */
export function shouldAcceptAudioFrame(
  frameEpoch: number | undefined,
  currentEpoch: number,
  interruptedEpoch: number,
): boolean {
  if (typeof frameEpoch !== 'number' || frameEpoch <= 0) {
    return interruptedEpoch === 0 || (currentEpoch > 0 && currentEpoch !== interruptedEpoch);
  }
  if (interruptedEpoch > 0 && frameEpoch === interruptedEpoch) return false;
  if (currentEpoch > 0 && frameEpoch !== currentEpoch) return false;
  return true;
}

/**
 * 判断 `stopAudio` 控制帧是否应当作用于当前播放器。
 *
 * - 早于或晚于当前已知轮次的陈旧 `stopAudio` 直接忽略；
 * - 若该轮已被用户本地手动打断（`interruptedEpoch === frameEpoch`），
 *   仅放行 `reason === 'user_cancel'` 以便回传 `playbackDrained` 完成状态机收口，
 *   屏蔽同一旧轮迟到的 `turn_end` / `barge`。
 */
export function shouldAcceptStopAudioFrame(
  frameEpoch: number | undefined,
  reason: string | undefined,
  currentEpoch: number,
  interruptedEpoch: number,
): boolean {
  if (typeof frameEpoch !== 'number' || frameEpoch <= 0) return true;
  if (currentEpoch > 0 && frameEpoch !== currentEpoch) return false;
  if (interruptedEpoch > 0 && frameEpoch === interruptedEpoch) {
    return reason === 'user_cancel';
  }
  return true;
}
