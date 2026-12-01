import { useCallback, type Dispatch, type MutableRefObject } from 'react';
import * as ipc from '../ipc';
import type { SessionCapability } from './targets';
import type { ConversationAction, TurnState } from './transcript';

export interface AttachVoiceTurnDeps {
  sessionCapability: SessionCapability;
  turnsRef: MutableRefObject<TurnState[]>;
  subscribedIdsRef: MutableRefObject<Set<string>>;
  watchedRef: MutableRefObject<string | null>;
  generationRef: MutableRefObject<number>;
  dispatch: Dispatch<ConversationAction>;
  rememberSubscribed: (subscribeId: string) => void;
  rememberUnsubscribed: (subscribeId: string) => void;
  setSubmitError: (message: string | null) => void;
}

/**
 * 接管网关语音回合：在当前对话流补一条本地轮次，并以代次围栏守护增量子流订阅。
 */
export function useAttachVoiceTurn({
  sessionCapability,
  turnsRef,
  subscribedIdsRef,
  watchedRef,
  generationRef,
  dispatch,
  rememberSubscribed,
  rememberUnsubscribed,
  setSubmitError,
}: AttachVoiceTurnDeps): (
  interactionId: string,
  utterance: string,
  expectedSessionId?: string,
) => Promise<void> {
  return useCallback(
    async (interactionId: string, utterance: string, expectedSessionId?: string) => {
      const expected = expectedSessionId?.trim() ?? '';
      if (expected.length > 0 && sessionCapability.sessionId !== expected) return;
      const workspace = sessionCapability.workspaceId ?? '';
      if (!sessionCapability.available || interactionId.length === 0) return;
      if (
        !turnsRef.current.some(
          (turn) => turn.id === interactionId || turn.interactionId === interactionId,
        )
      ) {
        const nowMs = Date.now();
        const localTurnId = `voice-${nowMs}-${Math.random().toString(36).slice(2, 7)}`;
        dispatch({
          type: 'submit',
          turnId: localTurnId,
          text: utterance.trim(),
          nowMs,
          attachments: [],
        });
        dispatch({ type: 'bind', turnId: localTurnId, interactionId });
      }
      const subscribeKey = `interaction:${interactionId}`;
      if (subscribedIdsRef.current.has(subscribeKey)) return;
      const generation = generationRef.current;
      watchedRef.current = interactionId;
      rememberSubscribed(subscribeKey);
      try {
        await ipc.conversationWatch(workspace, interactionId, null);
        if (generationRef.current !== generation) {
          rememberUnsubscribed(subscribeKey);
          void ipc.conversationUnsubscribe(subscribeKey).catch(() => undefined);
        }
      } catch (failure) {
        rememberUnsubscribed(subscribeKey);
        if (generationRef.current === generation) {
          setSubmitError(failure instanceof Error ? failure.message : '订阅语音轮次失败');
        }
      }
    },
    [
      dispatch,
      generationRef,
      rememberSubscribed,
      rememberUnsubscribed,
      sessionCapability,
      setSubmitError,
      subscribedIdsRef,
      turnsRef,
      watchedRef,
    ],
  );
}
