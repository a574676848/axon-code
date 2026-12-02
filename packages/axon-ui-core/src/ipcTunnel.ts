import { call } from './backend';
import type {
  CreatePairingInput,
  PairingSessionView,
  TunnelStatusView,
} from './connectionTypes';

/** 读取当前连接后端的零配置内网穿透运行态。 */
export const connectionTunnelStatus = (): Promise<TunnelStatusView> =>
  call('connection_tunnel_status');

/** 由超管生成一次性移动端扫码配对会话（含矢量二维码路径与可选穿透参数）。 */
export const connectionKeysCreatePair = (
  input?: CreatePairingInput,
): Promise<PairingSessionView> => call('connection_keys_create_pair', { input: input ?? null });
