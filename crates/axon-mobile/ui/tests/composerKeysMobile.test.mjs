import test from 'node:test';
import assert from 'node:assert/strict';
import { createComposerKeyHandler } from '../../../../packages/axon-ui-core/src/components/conversation/composerKeys.ts';

function makeHandler(enterSubmits, submittedRef) {
  return createComposerKeyHandler({
    text: 'hello',
    caret: 5,
    openCandidates: null,
    setCandidateIndex: () => {},
    acceptCandidate: () => {},
    dismissCandidates: () => {},
    undo: () => {},
    redo: () => {},
    selectAll: () => {},
    commitText: () => {},
    requestCaret: () => {},
    previousHistory: async () => null,
    nextHistory: () => null,
    caretPlacement: () => ({ first: true, last: true }),
    historyActive: false,
    enterSubmits,
    submit: () => {
      submittedRef.count += 1;
    },
  });
}

function makeKeyEvent(overrides = {}) {
  let prevented = false;
  return {
    key: 'Enter',
    shiftKey: false,
    altKey: false,
    ctrlKey: false,
    metaKey: false,
    nativeEvent: { isComposing: false },
    preventDefault: () => {
      prevented = true;
    },
    isPrevented: () => prevented,
    ...overrides,
  };
}

test('enterSubmits 为 false 时普通 Enter 保留换行，Cmd/Ctrl+Enter 触发提交', () => {
  const submitted = { count: 0 };
  const handler = makeHandler(false, submitted);

  const plainEnter = makeKeyEvent();
  handler(plainEnter);
  assert.equal(submitted.count, 0);
  assert.equal(plainEnter.isPrevented(), false);

  const modEnter = makeKeyEvent({ ctrlKey: true });
  handler(modEnter);
  assert.equal(submitted.count, 1);
  assert.equal(modEnter.isPrevented(), true);
});

test('enterSubmits 默认 true 时保持桌面普通 Enter 提交行为', () => {
  const submitted = { count: 0 };
  const handler = makeHandler(true, submitted);

  const plainEnter = makeKeyEvent();
  handler(plainEnter);
  assert.equal(submitted.count, 1);
  assert.equal(plainEnter.isPrevented(), true);
});
