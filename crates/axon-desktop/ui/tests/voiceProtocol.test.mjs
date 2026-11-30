import test from 'node:test';
import assert from 'node:assert/strict';
import { describeVoiceError } from '../src/speech/voiceProtocol.ts';

test('describeVoiceError translates voice_busy into actionable Chinese guidance', () => {
  const message = describeVoiceError('voice_busy', 'fallback');
  assert.match(message, /正在进行的语音会话/);
  assert.notEqual(message, 'fallback');
});
