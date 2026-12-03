import React from 'react';
import { isNativeHost } from '../../backend';
import * as ipc from '../../ipc';
import { createVoiceCapture, type VoiceCapture } from '../../speech/capture';
import { selectedDeviceId } from '../../speech/devices';
import { resetLevel } from '../../speech/levelBus';
import { createVoiceStreamPlayer, type VoiceStreamPlayer } from '../../speech/streamPlayer';
import {
  describeVoiceFailure,
  shouldAcceptAudioFrame,
  shouldAcceptStopAudioFrame,
} from '../../speech/voiceComposerHelpers';
import {
  describeVoiceError,
  joinDraft,
  phaseFromServerState,
  resolveVoiceTurnSessionId,
  shouldCloseVoiceOnAvailabilityChange,
  shouldCloseVoiceOnSessionChange,
  type VoicePhase,
  type VoiceServerFrame,
} from '../../speech/voiceProtocol';
import { listenVoiceSession, startVoiceSession, stopVoiceSession } from '../../speech/voiceSession';
import {
  isBlockedBySystem,
  readMicrophoneAccess,
  readVoiceRuntime,
  VOICE_RUNTIME_MISSING_TEXT,
} from '../../speech/voicePermission';
import { useVoicePermission } from './useVoicePermission';
import type { ComposerVoice, ComposerVoiceOptions, VoiceEntry } from './useComposerVoice.types';
export type {
  ComposerPermissionPrompt,
  ComposerVoice,
  ComposerVoiceOptions,
  VoiceEntry,
  VoiceMode,
} from './useComposerVoice.types';
import { useExpiringNotice } from './composerNotice';
import { useSpaceHold } from './useSpaceHold';
import { useVoiceWindowGuards } from './useVoiceWindowGuards';

/*
 * 语音控制器：连续对话与听写共用一套采集、授权、播放与状态机。
 *
 * 目标态（输入坞默认 `conversation` + `readAloud: true`）：
 * - 长按 Space 3 秒或点击麦克风唤醒连续语音对话；
 * - 用户说完一轮后暂停麦克风上行并进入思考/播报，播报结束或点击「打断」后自动恢复聆听，
 *   支持免提多轮连续对话；
 * - 任意活跃态按 Esc、窗口 blur 或页面隐藏（visibilitychange）立即关闭麦克风、停止播报并落回 idle。
 */

/** 听写关闭后等待定稿的上限；超时静默收口，不把入口挂在等待态。 */
const FINALIZE_TIMEOUT_MS = 8_000;

/** 状态行的计时刷新间隔。 */
const ELAPSED_TICK_MS = 200;

/** 单轮聆听上限（120 秒），与网关会话预算一致。 */
const MAX_RECORDING_MS = 120_000;

export function useComposerVoice({
  enabled,
  capabilityPending = false,
  workspaceId,
  replyDestination,
  sessionId,
  text,
  hasAttachments = false,
  commit,
  mode = 'conversation',
  readAloud = true,
  ensureSession,
  onTurn,
  model,
  reasoningEffort,
}: ComposerVoiceOptions): ComposerVoice {
  const [phase, setPhase] = React.useState<VoicePhase>('idle');
  const [partial, setPartial] = React.useState('');
  const [error, setError] = React.useState<string | null>(null);
  const [active, setActive] = React.useState(false);
  const [elapsedMs, setElapsedMs] = React.useState(0);

  const captureRef = React.useRef<VoiceCapture | null>(null);
  const playerRef = React.useRef<VoiceStreamPlayer | null>(null);
  const generationRef = React.useRef(0);
  const finalizeTimer = React.useRef<number | null>(null);
  const elapsedTimer = React.useRef<number | null>(null);
  const startedAt = React.useRef(0);
  const pendingFinal = React.useRef('');
  const lastFinalSeq = React.useRef<number | null>(null);
  const epochRef = React.useRef(0);
  const interruptedEpochRef = React.useRef(0);
  const drainEpoch = React.useRef(0);
  const deadRef = React.useRef(false);
  const discardRef = React.useRef(false);
  const closeAfterFinalRef = React.useRef(false);
  const startingRef = React.useRef(false);

  const textRef = React.useRef(text);
  textRef.current = text;
  const commitRef = React.useRef(commit);
  commitRef.current = commit;
  const onTurnRef = React.useRef(onTurn);
  onTurnRef.current = onTurn;
  const readAloudRef = React.useRef(readAloud);
  readAloudRef.current = readAloud;
  const modelRef = React.useRef(model);
  modelRef.current = model;
  const reasoningEffortRef = React.useRef(reasoningEffort);
  reasoningEffortRef.current = reasoningEffort;
  const activeRef = React.useRef(active);
  activeRef.current = active;
  const phaseRef = React.useRef(phase);
  phaseRef.current = phase;
  const boundSessionIdRef = React.useRef<string | null>(null);
  const boundWorkspaceIdRef = React.useRef<string | null>(null);
  const boundConfirmedRef = React.useRef(false);
  const sessionIdRef = React.useRef(sessionId);
  sessionIdRef.current = sessionId;
  const startRef = React.useRef<() => void>(() => undefined);

  const access = useVoicePermission({
    mode,
    onConfirmed: () => startRef.current(),
    onError: setError,
  });

  useExpiringNotice(error, () => setError(null));

  const clearFinalizeTimer = React.useCallback(() => {
    if (finalizeTimer.current === null) return;
    window.clearTimeout(finalizeTimer.current);
    finalizeTimer.current = null;
  }, []);

  const stopElapsed = React.useCallback(() => {
    if (elapsedTimer.current !== null) {
      window.clearInterval(elapsedTimer.current);
      elapsedTimer.current = null;
    }
    startedAt.current = 0;
    setElapsedMs(0);
  }, []);

  const autoFinishRef = React.useRef<() => void>(() => undefined);

  const startElapsed = React.useCallback(() => {
    stopElapsed();
    startedAt.current = Date.now();
    setElapsedMs(0);
    elapsedTimer.current = window.setInterval(() => {
      const elapsed = Date.now() - startedAt.current;
      setElapsedMs(elapsed);
      if (elapsed >= MAX_RECORDING_MS) autoFinishRef.current();
    }, ELAPSED_TICK_MS);
  }, [stopElapsed]);

  const stopCapture = React.useCallback(() => {
    captureRef.current?.stop();
    captureRef.current = null;
    resetLevel();
    setActive(false);
  }, []);

  const releasePlayer = React.useCallback(() => {
    playerRef.current?.stop();
    playerRef.current?.destroy();
    playerRef.current = null;
    epochRef.current = 0;
    interruptedEpochRef.current = 0;
    drainEpoch.current = 0;
  }, []);

  const writeDraft = React.useCallback((utterance: string) => {
    const next = utterance.trim();
    if (next.length === 0) return;
    commitRef.current(joinDraft(textRef.current, next));
  }, []);

  const closeSession = React.useCallback(() => {
    if (!closeAfterFinalRef.current) return;
    closeAfterFinalRef.current = false;
    void ipc.voiceCancel('client_close').catch(() => undefined);
  }, []);

  /** 安静收口：停采集、停播、停计时、回待机。 */
  const settle = React.useCallback(
    (nextPhase: VoicePhase) => {
      deadRef.current = true;
      boundSessionIdRef.current = null;
      boundWorkspaceIdRef.current = null;
      boundConfirmedRef.current = false;
      clearFinalizeTimer();
      stopCapture();
      stopElapsed();
      releasePlayer();
      setPartial('');
      setPhase(nextPhase);
    },
    [clearFinalizeTimer, releasePlayer, stopCapture, stopElapsed],
  );

  const fail = React.useCallback(
    (message: string) => {
      generationRef.current += 1;
      if (!deadRef.current) {
        deadRef.current = true;
        void ipc.voiceCancel('client_close').catch(() => undefined);
      }
      settle('idle');
      setError(message);
    },
    [settle],
  );

  /** 停播回执：只有收到过 `stopAudio` 才发，避免与服务端轮次判定错位。 */
  const acknowledgeDrain = React.useCallback(() => {
    const epoch = drainEpoch.current;
    if (epoch === 0) return;
    drainEpoch.current = 0;
    void ipc.voicePlaybackDrained(epoch).catch(() => undefined);
  }, []);

  /** 任意态立即关麦收线并落回 idle（Esc / blur / visibilitychange / 连续对话结束共用）。 */
  const closeToIdle = React.useCallback(() => {
    generationRef.current += 1;
    discardRef.current = true;
    closeAfterFinalRef.current = false;
    pendingFinal.current = '';
    settle('idle');
    void ipc.voiceCancel('client_close').catch(() => undefined);
  }, [settle]);

  /** 播报中显式打断：立即静音当前播放队列，保持连续对话并恢复麦克风上行。 */
  const interrupt = React.useCallback(() => {
    if (mode !== 'conversation' || !activeRef.current || phaseRef.current !== 'speaking') return;
    if (epochRef.current > 0) interruptedEpochRef.current = epochRef.current;
    playerRef.current?.stop({ drain: false });
    void ipc.voiceCancel('user_cancel').catch(() => undefined);
    setPartial('');
    setPhase('interrupted');
    captureRef.current?.setForwarding(true);
    startElapsed();
  }, [mode, startElapsed]);

  const handleFrame = React.useCallback(
    (frame: VoiceServerFrame) => {
      if (deadRef.current && frame.type !== 'closed' && frame.type !== 'final') return;
      switch (frame.type) {
        case 'ready':
          setPhase((current) => (current === 'idle' ? 'arming' : current));
          break;
        case 'state': {
          const next = phaseFromServerState(frame.phase);
          if (next === 'idle') {
            setPartial('');
            return;
          }
          if (next === 'listening') {
            if (!activeRef.current) {
              setPartial('');
              return;
            }
            if (mode === 'conversation') {
              captureRef.current?.setForwarding(true);
              startElapsed();
            }
          } else if (next === 'thinking' || next === 'speaking') {
            if (mode === 'conversation') {
              captureRef.current?.setForwarding(false);
              stopElapsed();
            }
          } else if (next === 'interrupted' && mode === 'conversation' && activeRef.current) {
            captureRef.current?.setForwarding(true);
            startElapsed();
          }
          setPhase(next);
          break;
        }
        case 'partial':
          if (
            phaseRef.current === 'arming' ||
            phaseRef.current === 'listening' ||
            phaseRef.current === 'interrupted'
          ) {
            setPartial(frame.text ?? '');
            setPhase('listening');
          }
          break;
        case 'final': {
          if (discardRef.current) {
            discardRef.current = false;
            deadRef.current = true;
            clearFinalizeTimer();
            settle('idle');
            break;
          }
          const finalText = (frame.text ?? '').trim();
          const seq = typeof frame.utteranceSeq === 'number' ? frame.utteranceSeq : null;
          if (seq !== null && lastFinalSeq.current === seq) break;
          lastFinalSeq.current = seq;
          pendingFinal.current = finalText;
          if (mode === 'dictation') {
            writeDraft(finalText);
            settle('idle');
            closeSession();
            break;
          }
          // 连续对话模式：暂停麦克风上行等待网关提交与回复，保持会话不断开。
          clearFinalizeTimer();
          captureRef.current?.setForwarding(false);
          stopElapsed();
          setPartial('');
          setPhase('thinking');
          break;
        }
        case 'turn': {
          if (mode !== 'conversation') break;
          const interactionId = frame.interactionId ?? '';
          const targetSessionId = resolveVoiceTurnSessionId(frame.sessionId, boundSessionIdRef.current);
          if (targetSessionId === null) break;
          if (frame.background === true) {
            if (interactionId.length > 0) {
              onTurnRef.current?.(interactionId, frame.text ?? '', targetSessionId);
            }
            break;
          }
          clearFinalizeTimer();
          playerRef.current?.reset();
          const nextEpoch = typeof frame.epoch === 'number' ? frame.epoch : 0;
          epochRef.current = nextEpoch;
          if (interruptedEpochRef.current === nextEpoch) interruptedEpochRef.current = 0;
          const utterance =
            pendingFinal.current.trim().length > 0 ? pendingFinal.current : (frame.text ?? '');
          pendingFinal.current = '';
          if (interactionId.length > 0) {
            setPhase('thinking');
            onTurnRef.current?.(interactionId, utterance, targetSessionId);
          }
          break;
        }
        case 'audio': {
          if (mode !== 'conversation' || frame.pcmBase64 === undefined) break;
          if (!shouldAcceptAudioFrame(frame.epoch, epochRef.current, interruptedEpochRef.current)) {
            break;
          }
          if (phaseRef.current !== 'speaking') {
            captureRef.current?.setForwarding(false);
            setPhase('speaking');
          }
          playerRef.current?.push(frame.pcmBase64);
          break;
        }
        case 'stopAudio': {
          if (mode !== 'conversation') break;
          if (
            !shouldAcceptStopAudioFrame(
              frame.epoch,
              frame.reason,
              epochRef.current,
              interruptedEpochRef.current,
            )
          ) {
            break;
          }
          const epoch = typeof frame.epoch === 'number' ? frame.epoch : epochRef.current;
          if (interruptedEpochRef.current === epoch) interruptedEpochRef.current = 0;
          if (epoch > 0) drainEpoch.current = epoch;
          const player = playerRef.current;
          if (player === null) acknowledgeDrain();
          else if (frame.reason === 'turn_end') player.endOfStream();
          else player.stop({ drain: true });
          break;
        }
        case 'error': {
          if (frame.code === 'backpressure') break;
          if (frame.code === 'submit_rejected') {
            if (mode === 'dictation') settle('idle');
            else {
              captureRef.current?.setForwarding(true);
              setPhase('listening');
              startElapsed();
            }
            break;
          }
          if (mode === 'dictation') writeDraft(pendingFinal.current);
          fail(describeVoiceError(frame.code, frame.message ?? '语音输入失败，请重试'));
          break;
        }
        case 'closed':
          generationRef.current += 1;
          settle('idle');
          break;
        default:
          break;
      }
    },
    [
      acknowledgeDrain,
      clearFinalizeTimer,
      closeSession,
      fail,
      mode,
      settle,
      startElapsed,
      stopElapsed,
      writeDraft,
    ],
  );

  React.useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listenVoiceSession((frame) => {
      if (!disposed) handleFrame(frame);
    }).then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [handleFrame]);

  /** 主动关闭语音：连续对话直接收线落回 idle；听写等定稿落草稿后再收线。 */
  const shutdown = React.useCallback(() => {
    if (mode === 'conversation') {
      closeToIdle();
      return;
    }
    generationRef.current += 1;
    clearFinalizeTimer();
    stopCapture();
    stopElapsed();
    setPartial('');
    setPhase('idle');
    void stopVoiceSession().catch(() => undefined);
    closeAfterFinalRef.current = true;
    deadRef.current = true;
    finalizeTimer.current = window.setTimeout(() => {
      finalizeTimer.current = null;
      pendingFinal.current = '';
      closeSession();
    }, FINALIZE_TIMEOUT_MS);
  }, [clearFinalizeTimer, closeSession, closeToIdle, mode, stopCapture, stopElapsed]);

  /** 真正开始采集；此时授权已经确认。 */
  const beginCapture = React.useCallback(
    async (workspace: string, destination: string, session: string) => {
      const generation = generationRef.current + 1;
      generationRef.current = generation;
      setError(null);
      setPartial('');
      pendingFinal.current = '';
      epochRef.current = 0;
      drainEpoch.current = 0;
      lastFinalSeq.current = null;
      interruptedEpochRef.current = 0;
      deadRef.current = false;
      discardRef.current = false;
      boundSessionIdRef.current = session;
      boundWorkspaceIdRef.current = workspace;
      boundConfirmedRef.current = sessionIdRef.current.trim() === session;
      setPhase('arming');
      setActive(true);
      startElapsed();
      let sessionStarted = false;
      try {
        if (mode === 'conversation') {
          playerRef.current = createVoiceStreamPlayer({
            onDrained: () => acknowledgeDrain(),
            onError: (message) => {
              if (generationRef.current === generation) setError(message);
            },
          });
          playerRef.current.unlock();
        }
        await startVoiceSession(workspace, destination, session, {
          tts: readAloudRef.current,
          submit: mode === 'conversation',
          model: modelRef.current,
          reasoningEffort: reasoningEffortRef.current,
        });
        sessionStarted = true;
        if (generationRef.current !== generation) {
          void ipc.voiceCancel('client_close').catch(() => undefined);
          return;
        }
        const capture = createVoiceCapture(
          {
            onError: (message) => {
              if (generationRef.current === generation) fail(message);
            },
          },
          { deviceId: selectedDeviceId() },
        );
        captureRef.current = capture;
        await capture.start();
        if (generationRef.current !== generation) {
          capture.stop();
          void ipc.voiceCancel('client_close').catch(() => undefined);
          return;
        }
        capture.setForwarding(true);
        setPhase('listening');
        startElapsed();
      } catch (failure) {
        if (generationRef.current !== generation) return;
        if (sessionStarted && !deadRef.current) {
          deadRef.current = true;
          void ipc.voiceCancel('client_close').catch(() => undefined);
        }
        captureRef.current?.stop();
        captureRef.current = null;
        releasePlayer();
        boundSessionIdRef.current = null;
        boundWorkspaceIdRef.current = null;
        boundConfirmedRef.current = false;
        setActive(false);
        setPhase('idle');
        stopElapsed();
        const message = describeVoiceFailure(failure);
        if (/权限|NotAllowedError|禁止|拒绝/.test(message)) {
          const blocked = await readMicrophoneAccess().catch(() => null);
          if (blocked !== null && isBlockedBySystem(blocked)) {
            void access.ensureAccess();
            return;
          }
        }
        setError(message);
      }
    },
    [access, acknowledgeDrain, fail, mode, releasePlayer, startElapsed, stopElapsed],
  );

  /** 解析目标会话：首屏没有会话时先建一条。 */
  const resolveTarget = React.useCallback(async (): Promise<VoiceEntry | null> => {
    const destination = replyDestination.trim();
    const session = sessionId.trim();
    if (workspaceId !== null && destination.length > 0 && session.length > 0) {
      return { workspaceId, replyDestination: destination, sessionId: session };
    }
    if (ensureSession === undefined) return null;
    return ensureSession();
  }, [ensureSession, replyDestination, sessionId, workspaceId]);

  /** 入口可用：原生宿主（桌面或移动），并且有工作区或能在首屏建一条。 */
  const available = React.useMemo(
    () => enabled && isNativeHost() && (workspaceId !== null || ensureSession !== undefined),
    [enabled, ensureSession, workspaceId],
  );

  const startListening = React.useCallback(async () => {
    if (!available || startingRef.current || activeRef.current || phaseRef.current !== 'idle') {
      return;
    }
    startingRef.current = true;
    const initialSession = sessionIdRef.current.trim();
    try {
      if (!(await access.ensureAccess())) return;
      const runtime = await readVoiceRuntime();
      if (runtime !== null && !runtime.available) {
        setError(VOICE_RUNTIME_MISSING_TEXT);
        return;
      }
      const target = await resolveTarget();
      if (target === null) {
        setError('当前会话尚未就绪，无法开启语音对话');
        return;
      }
      const currentSession = sessionIdRef.current.trim();
      if (
        initialSession.length > 0 &&
        currentSession.length > 0 &&
        currentSession !== initialSession
      ) {
        return;
      }
      await beginCapture(target.workspaceId, target.replyDestination, target.sessionId);
    } finally {
      startingRef.current = false;
    }
  }, [access, available, beginCapture, resolveTarget]);

  startRef.current = () => void startListening();

  const finish = shutdown;
  const cancel = closeToIdle;

  const toggle = React.useCallback(() => {
    if (access.prompt !== null) {
      access.dismiss();
      return;
    }
    if (active || phase !== 'idle') {
      finish();
      return;
    }
    void startListening();
  }, [access, active, finish, phase, startListening]);

  /*
   * Space 长按 3 秒唤醒或关闭连续对话：待机与活跃态均可触发（输入坞空且焦点不在输入控件时）。
   */
  const spaceHold = useSpaceHold({
    armed: available && access.prompt === null,
    hasDraft: text.trim().length > 0 || hasAttachments,
    onTrigger: toggle,
  });

  /*
   * 任意活跃态下 Esc / window.blur / visibilitychange (hidden) 立即关闭麦克风并落回 idle。
   */
  useVoiceWindowGuards(active || phase !== 'idle', closeToIdle);

  autoFinishRef.current = () => {
    if (!activeRef.current || phaseRef.current !== 'listening') return;
    shutdown();
    setError('单轮收音已达 120 秒上限，已自动结束');
  };

  React.useEffect(() => {
    if (
      !shouldCloseVoiceOnAvailabilityChange({
        active,
        available,
        capabilityPending,
        boundSessionId: boundSessionIdRef.current,
        currentSessionId: sessionId,
      })
    ) {
      return;
    }
    closeToIdle();
  }, [active, available, capabilityPending, closeToIdle, sessionId]);

  React.useEffect(() => {
    const bound = boundSessionIdRef.current;
    if ((!active && phase === 'idle') || bound === null) return;
    const current = sessionId.trim();
    if (current === bound) {
      boundConfirmedRef.current = true;
      return;
    }
    if (
      shouldCloseVoiceOnSessionChange({
        boundSessionId: bound,
        boundWorkspaceId: boundWorkspaceIdRef.current,
        boundConfirmed: boundConfirmedRef.current,
        currentSessionId: current,
        currentWorkspaceId: workspaceId,
      })
    ) {
      closeToIdle();
    }
  }, [active, closeToIdle, phase, sessionId, workspaceId]);

  React.useEffect(
    () => () => {
      generationRef.current += 1;
      if (finalizeTimer.current !== null) window.clearTimeout(finalizeTimer.current);
      if (elapsedTimer.current !== null) window.clearInterval(elapsedTimer.current);
      captureRef.current?.stop();
      captureRef.current = null;
      playerRef.current?.destroy();
      playerRef.current = null;
      void ipc.voiceCancel('client_close').catch(() => undefined);
      resetLevel();
    },
    [],
  );

  return {
    available,
    phase,
    partial,
    error,
    active,
    elapsedMs,
    holdProgress: spaceHold.progress,
    permission: access.prompt,
    toggle,
    finish,
    interrupt,
    cancel,
    confirmPermission: access.confirm,
    dismissPermission: access.dismiss,
    openSettings: access.openSettings,
    retryPermission: access.retry,
  };
}
