import test from 'node:test';
import assert from 'node:assert/strict';
import { createVoiceStreamPlayer } from '../src/speech/streamPlayer.ts';

function encodePcmBase64(samples) {
  const bytes = new Uint8Array(samples.length * 2);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < samples.length; i += 1) {
    view.setInt16(i * 2, samples[i], true);
  }
  let binary = '';
  for (let i = 0; i < bytes.length; i += 1) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary);
}

function installFakeAudioContext() {
  const previous = globalThis.AudioContext;
  const created = [];
  class FakeAudioContext {
    constructor() {
      this.currentTime = 0;
      this.state = 'running';
      this.destination = {};
      this.sources = [];
      this.resumeCalls = 0;
      created.push(this);
    }
    resume() {
      this.resumeCalls += 1;
      return Promise.resolve();
    }
    close() {
      return Promise.resolve();
    }
    createBuffer(_channels, length, sampleRate) {
      return {
        duration: length / sampleRate,
        copyToChannel() {},
      };
    }
    createBufferSource() {
      const source = {
        buffer: null,
        startedAt: null,
        stopped: false,
        onended: null,
        connect() {},
        start(when) {
          source.startedAt = when;
        },
        stop() {
          source.stopped = true;
        },
      };
      this.sources.push(source);
      return source;
    }
  }
  globalThis.AudioContext = FakeAudioContext;
  return {
    created,
    restore() {
      globalThis.AudioContext = previous;
    },
  };
}

test('句间间隙未收到 endOfStream 时不得提前触发 onDrained，末块播完后才回执', () => {
  const fake = installFakeAudioContext();
  try {
    let drained = 0;
    const player = createVoiceStreamPlayer({
      onDrained: () => {
        drained += 1;
      },
      onError: (msg) => {
        throw new Error(msg);
      },
    });
    const chunk = encodePcmBase64([100, -100, 200, -200]);

    // 第 1 块播完时还未收到 endOfStream：不得提前回执。
    player.push(chunk);
    const ctx = fake.created[0];
    ctx.sources[0].onended?.();
    assert.equal(drained, 0, '句间间隙不得提前触发 onDrained');

    // 第 2 块推入后收到 endOfStream：等第 2 块自然播完才回执。
    player.push(chunk);
    player.endOfStream();
    assert.equal(drained, 0, '第 2 块尚未播完不得回执');
    ctx.sources[1].onended?.();
    assert.equal(drained, 1, '末块播完后应触发一次 onDrained');

    player.destroy();
  } finally {
    fake.restore();
  }
});

test('显式打断 stop(drain=true) 立即停播并触发一次 onDrained，且 reset 后可复用下一轮', () => {
  const fake = installFakeAudioContext();
  try {
    let drained = 0;
    const player = createVoiceStreamPlayer({
      onDrained: () => {
        drained += 1;
      },
      onError: (msg) => {
        throw new Error(msg);
      },
    });
    const chunk = encodePcmBase64([300, -300]);

    player.push(chunk);
    const ctx = fake.created[0];
    player.stop({ drain: true });
    assert.equal(ctx.sources[0].stopped, true, '打断必须立即 stop 在途音源');
    assert.equal(drained, 1);

    // 开启第 2 轮连续对话：reset 后重新按自然排空运作。
    player.reset();
    player.push(chunk);
    player.endOfStream();
    assert.equal(drained, 1, 'reset 后第 2 轮未播完前不得回执');
    ctx.sources[1].onended?.();
    assert.equal(drained, 2, '第 2 轮末块播完应再次触发 onDrained');

    player.destroy();
  } finally {
    fake.restore();
  }
});

test('unlock 尝试唤醒 suspended 上下文，且持续挂起时 endOfStream 靠 400ms 兜底防死锁 (P0-3)', async () => {
  const fake = installFakeAudioContext();
  try {
    let drained = 0;
    const player = createVoiceStreamPlayer({
      onDrained: () => {
        drained += 1;
      },
      onError: (msg) => {
        throw new Error(msg);
      },
    });
    const origCtor = globalThis.AudioContext;
    globalThis.AudioContext = class extends origCtor {
      constructor() {
        super();
        this.state = 'suspended';
      }
    };

    player.unlock();
    const ctx = fake.created[0];
    assert.equal(ctx.resumeCalls, 1, 'unlock 应在手势期调用 AudioContext.resume()');

    player.push(encodePcmBase64([120, -120]));
    player.endOfStream();
    assert.equal(drained, 0, '未到 400ms 兜底阈值前尚不立即触发');

    await new Promise((resolve) => setTimeout(resolve, 460));
    assert.equal(drained, 1, 'WebView 仍处 suspended 导致 onended 不触发时必须靠兜底定时回执 onDrained');
    assert.equal(ctx.sources[0].stopped, true);

    player.destroy();
  } finally {
    fake.restore();
  }
});

test('畸形 base64 音频帧安全跳过不崩流，destroy 清理排程电平定时器', () => {
  const fake = installFakeAudioContext();
  try {
    let drained = 0;
    let errors = 0;
    const player = createVoiceStreamPlayer({
      onDrained: () => {
        drained += 1;
      },
      onError: () => {
        errors += 1;
      },
    });
    // 无效 base64 不得抛异常也不会终止后续合法帧播放。
    player.push('!!!invalid-base64!!!');
    const longSamples = new Array(3200).fill(500);
    player.push(encodePcmBase64(longSamples));
    player.push(encodePcmBase64([200, -200]));
    const ctx = fake.created[0];
    assert.equal(ctx.sources.length, 2, '仅两条合法帧排入播放队列');
    assert.equal(errors, 0);

    player.destroy();
    assert.equal(drained, 0);
  } finally {
    fake.restore();
  }
});
