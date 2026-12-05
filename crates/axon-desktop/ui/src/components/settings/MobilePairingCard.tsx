import React, { useCallback, useEffect, useState } from 'react';
import {
  AlertCircleIcon,
  CheckIcon,
  CopyIcon,
  GlobeIcon,
  RefreshIcon,
} from '@axon/ui-core/icons';
import type { PairingSessionView, TunnelStatusView } from '@axon/ui-core/connectionTypes';
import * as ipc from '@axon/ui-core/ipc';
import { Button } from '@axon/ui-core/components/ui/controls';
import { Modal } from '@axon/ui-core/components/ui/modal';
import {
  Banner,
  Chip,
  LoadingState,
  Panel,
  SectionHeading,
  Text,
} from '@axon/ui-core/components/ui/surfaces';
import {
  formatRemainingSeconds,
  formatTunnelSummary,
  tunnelStateLabel,
} from '@axon/ui-core/components/settings/tunnelFormat';

const errorText = (failure: unknown, fallback: string): string =>
  failure instanceof Error ? failure.message : fallback;

const isLoopbackEndpoint = (endpoint: string): boolean => {
  try {
    const host = new URL(endpoint).hostname.toLowerCase();
    return host === '127.0.0.1' || host === 'localhost' || host === '::1' || host === '[::1]';
  } catch {
    return false;
  }
};

/** 超管专用：零配置内网穿透状态观测与移动端一键扫码配对卡片。 */
export const MobilePairingCard: React.FC = () => {
  const [status, setStatus] = useState<TunnelStatusView | null>(null);
  const [loadingStatus, setLoadingStatus] = useState(true);
  const [statusError, setStatusError] = useState<string | null>(null);

  const [creatingPair, setCreatingPair] = useState(false);
  const [pairError, setPairError] = useState<string | null>(null);
  const [pairing, setPairing] = useState<PairingSessionView | null>(null);
  const [copiedUri, setCopiedUri] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const refreshStatus = useCallback(async () => {
    setLoadingStatus(true);
    setStatusError(null);
    try {
      setStatus(await ipc.connectionTunnelStatus());
    } catch (caught: unknown) {
      setStatus(null);
      setStatusError(errorText(caught, '读取穿透状态失败'));
    } finally {
      setLoadingStatus(false);
    }
  }, []);

  useEffect(() => {
    void refreshStatus();
  }, [refreshStatus]);

  useEffect(() => {
    if (pairing === null) return undefined;
    const current = Date.now();
    setNowMs(current);
    if (current >= pairing.expiresAtMs) return undefined;
    const timer = window.setInterval(() => {
      const tick = Date.now();
      setNowMs(tick);
      if (tick >= pairing.expiresAtMs) {
        window.clearInterval(timer);
      }
    }, 1000);
    return () => window.clearInterval(timer);
  }, [pairing]);

  const isExpired = pairing !== null && nowMs >= pairing.expiresAtMs;
  const isLoopbackOnly =
    pairing !== null &&
    !pairing.tunnel &&
    pairing.endpoints.length > 0 &&
    pairing.endpoints.every(isLoopbackEndpoint);

  const generatePair = async () => {
    setCreatingPair(true);
    setPairError(null);
    setCopiedUri(false);
    try {
      const next = await ipc.connectionKeysCreatePair({ ttlSecs: 300 });
      setPairing(next);
      setNowMs(Date.now());
    } catch (caught: unknown) {
      setPairError(errorText(caught, '生成配对二维码失败'));
    } finally {
      setCreatingPair(false);
    }
  };

  const copyPairingUri = async () => {
    if (pairing === null || isExpired) return;
    try {
      await ipc.clipboardWriteText(pairing.qrUri);
      setCopiedUri(true);
    } catch (caught: unknown) {
      setPairError(errorText(caught, '写入系统剪贴板失败'));
    }
  };

  return (
    <div className="space-y-2.5">
      <SectionHeading
        title="移动端配对与内网穿透"
        description="生成一次性配对二维码；开启零配置穿透时会自动内嵌公钥指纹与中继地址"
        action={
          <div className="flex items-center gap-1.5">
            <Button
              variant="ghost"
              size="sm"
              disabled={loadingStatus}
              onClick={() => void refreshStatus()}
            >
              <RefreshIcon size={13} />
              刷新状态
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={creatingPair}
              onClick={() => void generatePair()}
            >
              <GlobeIcon size={13} />
              {creatingPair ? '正在生成' : '生成配对二维码'}
            </Button>
          </div>
        }
      />

      <Panel className="p-4">
        {loadingStatus && status === null && (
          <LoadingState label="正在读取穿透状态" />
        )}

        {!loadingStatus && statusError !== null && (
          <Banner
            tone="danger"
            icon={<AlertCircleIcon size={13} />}
            title={`读取穿透状态失败：${statusError}`}
            action={
              <Button variant="ghost" size="sm" onClick={() => void refreshStatus()}>
                重试
              </Button>
            }
          />
        )}

        {status !== null && (
          <div className="space-y-2">
            <div className="flex flex-wrap items-center gap-2">
              <Chip tone={status.state === 'connected' ? 'accent' : undefined}>
                {tunnelStateLabel(status.state)}
              </Chip>
              {status.shortFingerprint !== null && (
                <Text tone="secondary" size="micro" mono>
                  {`指纹 ${status.shortFingerprint}`}
                </Text>
              )}
              {status.nodeId !== null && (
                <Text tone="tertiary" size="micro" mono>
                  {`节点 ${status.nodeId.slice(0, 12)}`}
                </Text>
              )}
            </div>
            <Text tone="secondary" size="xs" className="block">
              {formatTunnelSummary(status)}
            </Text>
            {status.lastError !== null && (
              <Banner
                tone="danger"
                icon={<AlertCircleIcon size={13} />}
                title={`最近穿透异常：${status.lastError}`}
              />
            )}
          </div>
        )}

        {pairError !== null && (
          <div className="mt-3">
            <Banner tone="danger" icon={<AlertCircleIcon size={13} />} title={pairError} />
          </div>
        )}

      </Panel>

      <Modal
        open={pairing !== null}
        onClose={() => setPairing(null)}
        title="移动端配对二维码"
        placement="upper"
        panelClassName="w-full max-w-xl"
      >
        {pairing !== null && (
        <div className="space-y-3">
            {isExpired && (
              <Banner
                tone="danger"
                icon={<AlertCircleIcon size={13} />}
                title="当前配对二维码已过期，请重新生成后再扫码"
                action={
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={creatingPair}
                    onClick={() => void generatePair()}
                  >
                    重新生成
                  </Button>
                }
              />
            )}

            {!isExpired && isLoopbackOnly && (
              <Banner
                tone="danger"
                icon={<AlertCircleIcon size={13} />}
                title="当前仅包含本机回环地址，同一局域网下的手机无法访问；请在配置中监听 0.0.0.0 或启用零配置内网穿透。"
              />
            )}

            <div className="flex flex-col sm:flex-row items-start gap-4">
              <div
                className={`inline-flex rounded-md border border-border bg-swatch-paper-card text-swatch-paper-accent p-2 shrink-0 ${
                  isExpired ? 'opacity-40' : ''
                }`}
              >
                {pairing.qrWidth > 0 && pairing.qrPath.length > 0 ? (
                  <svg
                    viewBox={`0 0 ${pairing.qrWidth} ${pairing.qrWidth}`}
                    role="img"
                    aria-label={
                      isExpired ? '移动端一次性配对二维码（已过期）' : '移动端一次性配对二维码'
                    }
                    className="w-40 h-40 block"
                  >
                    <path d={pairing.qrPath} fill="currentColor" />
                  </svg>
                ) : (
                  <Text tone="secondary" size="xs">
                    二维码图像暂不可用
                  </Text>
                )}
              </div>

              <div className="flex-1 min-w-0 space-y-2">
                <div className="flex flex-wrap items-center gap-1.5">
                  <Chip tone={isExpired ? 'danger' : 'accent'}>
                    {isExpired ? '已过期' : '一次性生效'}
                  </Chip>
                  <Chip tone={isLoopbackOnly ? 'warning' : 'neutral'}>
                    {pairing.tunnel
                      ? '已嵌入零配置穿透'
                      : isLoopbackOnly
                        ? '仅本机回环'
                        : '局域网直连模式'}
                  </Chip>
                  <Text tone={isExpired ? 'danger' : 'secondary'} size="micro" className="tabular-nums">
                    {formatRemainingSeconds(pairing.expiresAtMs, nowMs)}
                  </Text>
                </div>

                <Text tone="secondary" size="xs" className="block">
                  使用 Axon 移动端扫此二维码或粘贴配对链接，将自动兑换受限设备 Key 并完成验证。
                </Text>

                {pairing.endpoints.length > 0 && (
                  <Text tone="tertiary" size="micro" mono className="block break-all">
                    {`直连候选：${pairing.endpoints.join(' · ')}`}
                  </Text>
                )}

                {pairing.tunnel && (
                  <Text tone="tertiary" size="micro" mono className="block break-all">
                    {`中继节点：${pairing.tunnel.relayUrls.join(' · ')}`}
                  </Text>
                )}

                <div className="pt-1 flex items-center gap-2">
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={isExpired}
                    onClick={() => void copyPairingUri()}
                  >
                    {copiedUri ? <CheckIcon size={13} /> : <CopyIcon size={13} />}
                    {copiedUri ? '已复制配对链接' : '复制配对链接'}
                  </Button>
                </div>
              </div>
            </div>
        </div>
        )}
      </Modal>
    </div>
  );
};
