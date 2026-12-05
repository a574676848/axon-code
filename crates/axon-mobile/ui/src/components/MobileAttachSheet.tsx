import React from 'react';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import { CameraIcon, FileIcon, ImageIcon } from '@axon/ui-core/icons';
import { PhoneHandsetIcon } from './MobileIncomingCall';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileBottomSheet } from './MobileBottomSheet';

export interface MobileAttachSheetProps {
  open: boolean;
  onClose: () => void;
  onCamera: () => void;
  onAlbum: () => void;
  onFile: () => void;
  onStartVoice: () => void;
}

/**
 * 移动端附件入口：相机、相册、文件与连续语音。
 *
 * 这一块只依赖四个回调，从会话视图里拆出来，主视图的渲染树因此少一段。
 */
export const MobileAttachSheet: React.FC<MobileAttachSheetProps> = ({
  open,
  onClose,
  onCamera,
  onAlbum,
  onFile,
  onStartVoice,
}) => {
  const items = [
    { key: 'camera', label: '相机', action: onCamera },
    { key: 'album', label: '相册', action: onAlbum },
    { key: 'file', label: '文件', action: onFile },
    {
      key: 'call',
      label: '打电话',
      action: () => {
        onClose();
        onStartVoice();
      },
    },
  ];

  return (
    <MobileBottomSheet open={open} onClose={onClose} title="添加附件">
      <div className="grid grid-cols-4 gap-2 pb-2">
        {items.map((item) => (
          <button
            key={item.key}
            type="button"
            className="flex flex-col items-center justify-center gap-1.5 rounded-xl bg-surface-sunken py-3 min-h-[76px] text-xs text-text-secondary mobile-pressable"
            onClick={() => {
              triggerHaptic('selection');
              if (item.key !== 'call') onClose();
              item.action();
            }}
          >
            <span className="flex h-9 w-9 items-center justify-center rounded-full bg-surface hairline border-border-hairline text-text-primary">
              {item.key === 'camera' && <CameraIcon size={16} />}
              {item.key === 'album' && <ImageIcon size={16} />}
              {item.key === 'file' && <FileIcon size={16} />}
              {item.key === 'call' && <PhoneHandsetIcon size={16} />}
            </span>
            <span>{item.label}</span>
          </button>
        ))}
      </div>
      <Text tone="tertiary" size="micro" className="block pb-1">
        打电话会用连续语音对话：可以随时打断，也可以一边做别的一边聊。
      </Text>
    </MobileBottomSheet>
  );
};
