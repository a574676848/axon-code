import React, { useCallback, useEffect, useState } from 'react';
import { AlertCircleIcon, ArrowUpIcon, CheckIcon, RefreshIcon } from '@axon/ui-core/icons';
import * as ipc from '@axon/ui-core/ipc';
import type { SessionSubagentSummary } from '@axon/ui-core/subagentTypes';
import { Button, IconButton, Input } from '@axon/ui-core/components/ui/controls';
import { Banner, Chip, EmptyState, LoadingState, Panel, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import { MobileBottomSheet } from './MobileBottomSheet';

export interface MobileSubagentsSheetProps {
  open: boolean;
  sessionId: string | null;
  onClose: () => void;
  onOpenSubagent: (item: SessionSubagentSummary) => void;
}

const errorText = (caught: unknown, fallback: string): string =>
  caught instanceof Error ? caught.message : fallback;

/** 移动端当前会话子代理清单与追问面板（WBS 6.2.2）。 */
export const MobileSubagentsSheet: React.FC<MobileSubagentsSheetProps> = ({
  open,
  sessionId,
  onClose,
  onOpenSubagent,
}) => {
  const [items, setItems] = useState<SessionSubagentSummary[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [draftByAgent, setDraftByAgent] = useState<Record<string, string>>({});
  const [sendingId, setSendingId] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const load = useCallback(async (): Promise<void> => {
    if (sessionId === null || sessionId.trim().length === 0) {
      setItems([]);
      return;
    }
    setLoading(true);
    setError(null);
    try {
      const res = await ipc.conversationSessionSubagents(sessionId);
      setItems(res.subagents);
    } catch (caught: unknown) {
      setError(errorText(caught, '读取子代理列表失败'));
    } finally {
      setLoading(false);
    }
  }, [sessionId]);

  useEffect(() => {
    if (open) {
      setNotice(null);
      void load();
    }
  }, [open, load]);

  const sendMessage = async (agentId: string): Promise<void> => {
    if (sessionId === null) return;
    const text = (draftByAgent[agentId] ?? '').trim();
    if (text.length === 0) return;
    setSendingId(agentId);
    setError(null);
    setNotice(null);
    try {
      await ipc.conversationSendSubagentMessage(sessionId, agentId, text);
      setDraftByAgent((prev) => ({ ...prev, [agentId]: '' }));
      setNotice(`已向子代理 ${agentId} 投递消息`);
      await load();
    } catch (caught: unknown) {
      setError(errorText(caught, '向子代理投递消息失败'));
    } finally {
      setSendingId(null);
    }
  };

  return (
    <MobileBottomSheet
      open={open}
      onClose={onClose}
      title="子代理会话"
      actions={
        <IconButton
          label="刷新子代理"
          className="min-w-[44px] min-h-[44px]"
          onClick={() => void load()}
        >
          <RefreshIcon size={15} />
        </IconButton>
      }
    >
      <div className="space-y-3">
        <Text tone="secondary" size="xs" className="block">
          查看本会话派生的子代理运行态，或直接投递追问指令。
        </Text>

        {error !== null && (
          <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={error} />
        )}
        {notice !== null && <Banner tone="success" icon={<CheckIcon size={14} />} title={notice} />}

        {loading && items.length === 0 ? (
          <LoadingState label="正在读取子代理清单" />
        ) : items.length === 0 ? (
          <EmptyState
            title="暂无子代理记录"
            description="当前会话尚未派生子代理，或子代理运行记录尚未同步。"
          />
        ) : (
          <Panel className="divide-y divide-border-hairline overflow-hidden">
            {items.map((item, idx) => {
              const agentId = item.agentId ?? '';
              const running = item.status === 'active';
              const key = item.sessionId ?? (agentId || `sub-${idx}`);
              return (
                <div key={key} className="p-3 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2 min-w-0">
                      <StateDot state={running ? 'ongoing' : 'done'} />
                      <Text size="sm" strong className="truncate">
                        {item.title?.trim() || agentId || '未命名子代理'}
                      </Text>
                    </div>
                    <Chip tone={running ? 'accent' : 'neutral'}>
                      {running ? '运行中' : item.lastTurnStatus ?? item.status ?? '已结束'}
                    </Chip>
                  </div>

                  {item.unavailableReason && (
                    <Text tone="secondary" size="micro" className="block">
                      {item.unavailableReason}
                    </Text>
                  )}

                  <div className="flex items-center justify-end gap-2">
                    {item.sessionId !== null && (
                      <Button
                        variant="outline"
                        size="sm"
                        className="min-h-[44px]"
                        onClick={() => {
                          onClose();
                          onOpenSubagent(item);
                        }}
                      >
                        查看轨迹
                      </Button>
                    )}
                  </div>

                  {agentId.length > 0 && running && (
                    <div className="flex items-center gap-2 pt-1">
                      <Input
                        value={draftByAgent[agentId] ?? ''}
                        onChange={(e) =>
                          setDraftByAgent((prev) => ({ ...prev, [agentId]: e.target.value }))
                        }
                        placeholder="向此子代理发送消息"
                        className="flex-1 min-h-[44px]"
                      />
                      <IconButton
                        label="发送给子代理"
                        disabled={sendingId === agentId || (draftByAgent[agentId] ?? '').trim().length === 0}
                        className="min-w-[44px] min-h-[44px]"
                        onClick={() => void sendMessage(agentId)}
                      >
                        <ArrowUpIcon size={15} />
                      </IconButton>
                    </div>
                  )}
                </div>
              );
            })}
          </Panel>
        )}
      </div>
    </MobileBottomSheet>
  );
};
