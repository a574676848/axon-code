import test from 'node:test';
import assert from 'node:assert/strict';
import { createTauriHostBridge, getHostBridge, registerHostBridge } from '@axon/ui-core/hostBridge';
import { isDesktopHost, listenConversation } from '@axon/ui-core/ipc';

const HAD_WINDOW = 'window' in globalThis;
const REAL_WINDOW = globalThis.window;

function restoreWindow() {
  if (HAD_WINDOW) globalThis.window = REAL_WINDOW;
  else delete globalThis.window;
}

test('app 宿主桥接正确上报身份且优先使用 bridge.listen 收帧', async () => {
  const previousBridge = getHostBridge();
  const capturedInvokes = [];
  const capturedEvents = [];
  let subscribedEvent = null;

  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke: async (cmd, args) => {
        capturedInvokes.push({ cmd, args });
        return null;
      },
    },
  };

  try {
    const appBridge = createTauriHostBridge('app');
    assert.ok(appBridge !== null, 'Tauri 窗口内应构造宿主桥接');
    assert.equal(appBridge.kind, 'app');
    assert.equal(appBridge.isDesktopHost?.(), false);

    let activeHandler = null;
    registerHostBridge({
      kind: 'app',
      isDesktopHost: () => false,
      invoke: appBridge.invoke,
      listen: async (event, handler) => {
        subscribedEvent = event;
        activeHandler = handler;
        return () => {
          activeHandler = null;
        };
      },
    });

    assert.equal(isDesktopHost(), false, 'app 桥接注册后 isDesktopHost 应返回 false');

    const unlisten = await listenConversation((frame) => {
      capturedEvents.push(frame);
    });
    assert.equal(subscribedEvent, 'axon://conversation');
    assert.ok(activeHandler !== null);

    activeHandler({
      batch: [
        {
          kind: 'subscribed',
          subscribeId: 'interaction:i-1',
          baseline: 1,
          replayTruncated: false,
          resumeCursor: 'c1',
        },
      ],
    });
    assert.equal(capturedEvents.length, 1);
    assert.equal(capturedEvents[0].subscribeId, 'interaction:i-1');
    unlisten();
  } finally {
    if (previousBridge !== null) registerHostBridge(previousBridge);
    restoreWindow();
  }
});
