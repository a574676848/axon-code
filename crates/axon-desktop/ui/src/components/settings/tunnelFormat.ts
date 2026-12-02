import type { TunnelConnectionState, TunnelStatusView } from '@axon/ui-core/connectionTypes';

/** 把穿透连接阶段映射为简洁的中文状态标签。 */
export function tunnelStateLabel(state: TunnelConnectionState): string {
  switch (state) {
    case 'disabled':
      return '未启用';
    case 'connecting':
      return '正在建连';
    case 'connected':
      return '已就绪';
    case 'degraded':
      return '降级重连中';
  }
}

/** 格式化配对码剩余有效时间。 */
export function formatRemainingSeconds(expiresAtMs: number, nowMs: number = Date.now()): string {
  const diffMs = expiresAtMs - nowMs;
  if (diffMs <= 0) return '已过期，请重新生成';
  const totalSecs = Math.ceil(diffMs / 1000);
  const mins = Math.floor(totalSecs / 60);
  const secs = totalSecs % 60;
  if (mins > 0) {
    return `${mins} 分 ${secs} 秒后失效`;
  }
  return `${secs} 秒后失效`;
}

/** 概括穿透通道与 P2P 升级状态的单行可读摘要。 */
export function formatTunnelSummary(status: TunnelStatusView): string {
  if (!status.enabled) {
    return '零配置穿透尚未开启，移动端扫码默认走局域网或自定义域名直连';
  }
  const relayText = status.activeRelayUrl ?? (status.relayUrls[0] || '未配置中继地址');
  const p2pText = status.p2pEnabled ? `P2P 直连 ${status.p2pSessions} 路` : '仅走 Relay 中继';
  return `中继 ${relayText}，在线会话 ${status.activeSessions} 路（${p2pText}）`;
}
