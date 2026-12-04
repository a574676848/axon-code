import assert from 'node:assert/strict';
import test from 'node:test';
import {
  formatRemainingSeconds,
  formatTunnelSummary,
  tunnelStateLabel,
} from '../../../../packages/axon-ui-core/src/components/settings/tunnelFormat.ts';

test('tunnelStateLabel maps all four tunnel connection states cleanly', () => {
  assert.equal(tunnelStateLabel('disabled'), '未启用');
  assert.equal(tunnelStateLabel('connecting'), '正在建连');
  assert.equal(tunnelStateLabel('connected'), '已就绪');
  assert.equal(tunnelStateLabel('degraded'), '降级重连中');
});

test('formatRemainingSeconds renders minutes, seconds, and expiry correctly', () => {
  assert.equal(formatRemainingSeconds(1_000, 1_000), '已过期，请重新生成');
  assert.equal(formatRemainingSeconds(45_000, 1_000), '44 秒后失效');
  assert.equal(formatRemainingSeconds(125_000, 0), '2 分 5 秒后失效');
});

test('formatTunnelSummary reports disabled, relay, and P2P active counts', () => {
  assert.match(
    formatTunnelSummary({
      enabled: false,
      state: 'disabled',
      nodeId: null,
      publicKey: null,
      fingerprint: null,
      shortFingerprint: null,
      relayUrls: [],
      activeRelayUrl: null,
      p2pEnabled: true,
      activeSessions: 0,
      p2pSessions: 0,
      lastError: null,
    }),
    /未开启/,
  );

  const live = formatTunnelSummary({
    enabled: true,
    state: 'connected',
    nodeId: 'node-1',
    publicKey: 'pk',
    fingerprint: 'sha256:abc',
    shortFingerprint: 'abcdef0123456789',
    relayUrls: ['wss://relay.example.com/relay/v1/ws'],
    activeRelayUrl: 'wss://relay.example.com/relay/v1/ws',
    p2pEnabled: true,
    activeSessions: 2,
    p2pSessions: 1,
    lastError: null,
  });
  assert.match(live, /在线会话 2 路/);
  assert.match(live, /P2P 直连 1 路/);
  assert.match(live, /wss:\/\/relay\.example\.com\/relay\/v1\/ws/);
});
