import test from 'node:test';
import assert from 'node:assert/strict';
import {
  describeVoiceError,
  resolveVoiceTurnSessionId,
  shouldCloseVoiceOnAvailabilityChange,
  shouldCloseVoiceOnSessionChange,
} from '../src/speech/voiceProtocol.ts';

test('describeVoiceError translates voice_busy into actionable Chinese guidance', () => {
  const message = describeVoiceError('voice_busy', 'fallback');
  assert.match(message, /正在进行的语音会话/);
  assert.notEqual(message, 'fallback');
});

test('resolveVoiceTurnSessionId guards against mismatched cross-session turn frames', () => {
  assert.equal(resolveVoiceTurnSessionId('sess-a', 'sess-a'), 'sess-a');
  assert.equal(resolveVoiceTurnSessionId(undefined, 'sess-a'), 'sess-a');
  assert.equal(resolveVoiceTurnSessionId('sess-a', 'sess-b'), null);
  assert.equal(resolveVoiceTurnSessionId('', null), null);
});

test('shouldCloseVoiceOnSessionChange closes on switch while sparing newly materialized sessions', () => {
  assert.equal(
    shouldCloseVoiceOnSessionChange({
      boundSessionId: 'sess-new',
      boundWorkspaceId: 'ws-1',
      boundConfirmed: false,
      currentSessionId: '',
      currentWorkspaceId: 'ws-1',
    }),
    false,
  );
  assert.equal(
    shouldCloseVoiceOnSessionChange({
      boundSessionId: 'sess-a',
      boundWorkspaceId: 'ws-1',
      boundConfirmed: true,
      currentSessionId: 'sess-b',
      currentWorkspaceId: 'ws-1',
    }),
    true,
  );
  assert.equal(
    shouldCloseVoiceOnSessionChange({
      boundSessionId: 'sess-a',
      boundWorkspaceId: 'ws-1',
      boundConfirmed: true,
      currentSessionId: '',
      currentWorkspaceId: 'ws-1',
    }),
    true,
  );
  assert.equal(
    shouldCloseVoiceOnSessionChange({
      boundSessionId: 'sess-a',
      boundWorkspaceId: 'ws-1',
      boundConfirmed: true,
      currentSessionId: 'sess-a',
      currentWorkspaceId: 'ws-2',
    }),
    true,
  );
});

test('shouldCloseVoiceOnAvailabilityChange spares newly created session while capability loads', () => {
  assert.equal(
    shouldCloseVoiceOnAvailabilityChange({
      active: true,
      available: false,
      capabilityPending: true,
      boundSessionId: 'sess-new',
      currentSessionId: 'sess-new',
    }),
    false,
  );
  assert.equal(
    shouldCloseVoiceOnAvailabilityChange({
      active: true,
      available: false,
      capabilityPending: true,
      boundSessionId: 'sess-new',
      currentSessionId: '',
    }),
    false,
  );
  assert.equal(
    shouldCloseVoiceOnAvailabilityChange({
      active: true,
      available: false,
      capabilityPending: false,
      boundSessionId: 'sess-new',
      currentSessionId: 'sess-new',
    }),
    true,
  );
  assert.equal(
    shouldCloseVoiceOnAvailabilityChange({
      active: true,
      available: false,
      capabilityPending: true,
      boundSessionId: 'sess-new',
      currentSessionId: 'sess-other',
    }),
    true,
  );
});
