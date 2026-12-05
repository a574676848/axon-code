import React from 'react';
import { Button, IconButton } from '@axon/ui-core/components/ui/controls';
import { Banner, Text } from '@axon/ui-core/components/ui/surfaces';
import { AlertCircleIcon, DownloadIcon } from '@axon/ui-core/icons';
import { MobileBottomSheet } from './MobileBottomSheet';
import { triggerHaptic } from '../layout/nativeBridge';
import {
  closeUpdatePrompt,
  installUpdate,
  openUpdatePrompt,
  useMobileUpdate,
} from './mobileUpdate';

/*
 * 抽屉底部的「新版本」入口与确认层。
 *
 * 只在真的拿到更新、且确实有 APK 地址时出现：没有可点的地址却摆一个入口，
 * 用户点下去只会得到一次无解的失败。确认走底部弹层而不是跳浏览器，
 * 因为下一步是下载安装包并拉起系统安装器，把用户丢给浏览器等于中断流程。
 */

export interface MobileUpdateHintProps {
  /** 窄栏形态：只放图标与角标，不显示版本号。 */
  compact?: boolean;
}

/** 询问层：与入口同源，两处入口共用同一份「是否要现在更新」的状态。 */
const UpdatePrompt: React.FC = () => {
  const { result, error, acting, promptOpen } = useMobileUpdate();
  if (result === null) return null;
  const latest = result.latest.replace(/^v/, '');
  return (
    <MobileBottomSheet open={promptOpen} onClose={closeUpdatePrompt} title="发现新版本">
      <div className="space-y-3 pb-2">
        <Text size="sm" tone="secondary" className="block">
          当前版本 {result.current}，最新版本 {latest}。
        </Text>
        {error !== null && (
          <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={error} />
        )}
        {acting !== null && (
          <Text size="sm" tone="secondary" className="block">
            {acting}
          </Text>
        )}
        <Button
          variant="primary"
          className="w-full min-h-[48px]"
          disabled={acting !== null}
          onClick={() => void installUpdate()}
        >
          立即更新
        </Button>
        <Button
          variant="ghost"
          className="w-full min-h-[44px]"
          disabled={acting !== null}
          onClick={closeUpdatePrompt}
        >
          稍后
        </Button>
      </div>
    </MobileBottomSheet>
  );
};

/** 抽屉与窄栏共用的「新版本」入口；没有可用更新时整块不渲染。 */
export const MobileUpdateHint: React.FC<MobileUpdateHintProps> = ({ compact = false }) => {
  const { result, acting } = useMobileUpdate();
  if (result === null || !result.update_available || result.download_url.length === 0) {
    return null;
  }
  const latest = result.latest.replace(/^v/, '');
  const open = (): void => {
    triggerHaptic('selection');
    openUpdatePrompt();
  };

  if (compact) {
    return (
      <>
        <IconButton
          label={`新版本 ${latest}`}
          className="relative min-w-[44px] min-h-[44px] mobile-pressable"
          onClick={open}
        >
          <DownloadIcon size={18} />
          <span className="absolute top-1.5 right-1.5 w-2 h-2 rounded-full bg-primary" />
        </IconButton>
        <UpdatePrompt />
      </>
    );
  }

  return (
    <>
      <Button
        variant="outline"
        size="sm"
        className="w-full min-h-[44px] mb-1.5 mobile-pressable"
        onClick={open}
      >
        <DownloadIcon size={15} />
        {acting ?? `新版本 ${latest}`}
      </Button>
      <UpdatePrompt />
    </>
  );
};
