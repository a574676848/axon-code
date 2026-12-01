import test from 'node:test';
import assert from 'node:assert/strict';

import { conversationReducer } from '../src/conversation/transcript/reducer.ts';
import { INITIAL_CONVERSATION } from '../src/conversation/transcript/state.ts';
import {
  shouldAcceptAudioFrame,
  shouldAcceptStopAudioFrame,
} from '../src/speech/voiceComposerHelpers.ts';

/*
 * P0-6 & P0-9 前端回归：
 * - 并发多轮（前脑轮 F1 -> 主会话委派 H -> 新前脑轮 F2）帧必须严格按归属交互隔离；
 * - 客户端 epoch 过滤拦截旧轮/已打断音频与过期 stopAudio，并放行 user_cancel 收口。
 */

function wireMsgFrame(interactionId, kind, sequence, recordedAtMs) {
  return {
    kind: 'frame',
    subscribeId: `interaction:${interactionId}`,
    eventType: 'wire_event',
    cursor: null,
    payloadJson: JSON.stringify({
      schemaVersion: 'axon.wire.v3',
      eventId: `${interactionId}:${sequence}`,
      correlationId: interactionId,
      interactionId,
      session: { sessionId: 'session-dual-brain' },
      sequence,
      recordedAtMs,
      kind,
    }),
  };
}

test('并发三轮 F1 + H + F2 时 H 的增量、终态与用量严格落到 H 而不收口或污染 F2 (P0-6)', () => {
  const F1 = '01F1FRONT00000000000000001';
  const H = '01H1HANDOFF000000000000002';
  const F2 = '01F2FRONT00000000000000003';

  let state = conversationReducer(INITIAL_CONVERSATION, {
    type: 'submit',
    turnId: 'local-f1',
    text: '帮我查一下目录',
    nowMs: 1_000,
    attachments: [],
  });
  state = conversationReducer(state, { type: 'bind', turnId: 'local-f1', interactionId: F1 });
  state = conversationReducer(state, {
    type: 'frames',
    frames: [
      {
        kind: 'frame',
        subscribeId: `interaction:${F1}`,
        eventType: 'turn_completed',
        cursor: null,
        payloadJson: JSON.stringify({ interactionId: F1, response: '已转交后台查看。', status: 'understood' }),
      },
    ],
    nowMs: 1_500,
  });

  state = conversationReducer(state, {
    type: 'submit',
    turnId: 'local-h',
    text: '列出目录结构',
    nowMs: 2_000,
    attachments: [],
  });
  state = conversationReducer(state, { type: 'bind', turnId: 'local-h', interactionId: H });

  state = conversationReducer(state, {
    type: 'submit',
    turnId: 'local-f2',
    text: '顺便说说现在几点',
    nowMs: 2_500,
    attachments: [],
  });
  state = conversationReducer(state, { type: 'bind', turnId: 'local-f2', interactionId: F2 });

  // 交错到达 H 与 F2 的增量，随后 H 先收口。
  state = conversationReducer(state, {
    type: 'frames',
    frames: [
      wireMsgFrame(
        H,
        { type: 'assistantMessage', payload: { partId: 'a-h', messageId: 'm-h', content: '目录有 crates/。', delta: true } },
        1,
        3_000,
      ),
      wireMsgFrame(
        F2,
        { type: 'assistantMessage', payload: { partId: 'a-f2', messageId: 'm-f2', content: '现在上午', delta: true } },
        1,
        3_100,
      ),
      {
        kind: 'frame',
        subscribeId: `interaction:${H}`,
        eventType: 'turn_completed',
        cursor: null,
        payloadJson: JSON.stringify({
          interactionId: H,
          response: '目录有 crates/。',
          status: 'completed',
          usage: { inputTokens: 120, cacheReadInputTokens: 30, outputTokens: 45, reasoningTokens: 0 },
        }),
      },
      {
        kind: 'frame',
        subscribeId: `interaction:${H}`,
        eventType: 'interaction.status',
        cursor: null,
        payloadJson: JSON.stringify('understood'),
      },
    ],
    nowMs: 3_500,
  });

  const turnH = state.turns.find((turn) => turn.interactionId === H);
  const turnF2 = state.turns.find((turn) => turn.interactionId === F2);
  assert.ok(turnH && turnF2);
  assert.equal(turnH.status, 'completed', 'H 必须由 H 的终态帧正常收口');
  assert.equal(turnH.usage.inputTokens, 120, 'H 的用量必须记在 H 上');
  assert.ok(
    turnF2.status === 'pending' || turnF2.status === 'streaming',
    'F2 仍在活跃进行中，绝不可被 H 的完成帧误收口',
  );
  assert.equal(turnF2.usage.inputTokens, 0, 'H 的用量绝不可写到 F2 上');
  assert.ok(
    turnF2.cells.some((cell) => cell.role === 'assistant' && cell.text === '现在上午'),
    'F2 自己的增量正文保持完整',
  );
  assert.equal(
    turnF2.cells.some((cell) => cell.text.includes('crates/')),
    false,
    'H 的正文绝不窜台到 F2',
  );
});

test('shouldAcceptAudioFrame 与 shouldAcceptStopAudioFrame 精确拦截旧轮/已打断帧并放行 user_cancel (P0-9)', () => {
  assert.equal(shouldAcceptAudioFrame(2, 2, 0), true, '当前活跃轮次的音频放行');
  assert.equal(shouldAcceptAudioFrame(1, 2, 0), false, '旧轮次 delayed audio 必须丢弃');
  assert.equal(shouldAcceptAudioFrame(2, 2, 2), false, '用户打断当前轮次后同代 delayed audio 必须丢弃');
  assert.equal(shouldAcceptAudioFrame(undefined, 2, 2), false, '刚打断当前轮次时缺省 epoch 音频也丢弃');

  assert.equal(shouldAcceptStopAudioFrame(1, 'turn_end', 2, 0), false, '旧轮次过期 stopAudio 丢弃');
  assert.equal(shouldAcceptStopAudioFrame(2, 'turn_end', 2, 2), false, '已本地打断轮次迟到的 turn_end 丢弃');
  assert.equal(
    shouldAcceptStopAudioFrame(2, 'user_cancel', 2, 2),
    true,
    '已本地打断轮次的 user_cancel 必须放行，以便回传 playbackDrained 关闭服务端状态机',
  );
  assert.equal(shouldAcceptStopAudioFrame(3, 'turn_end', 3, 2), true, '新轮次 turn_end 正常放行');
});
