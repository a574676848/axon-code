import React, { useEffect, useRef, useState } from 'react';
import { Button } from '@axon/ui-core/components/ui/controls';
import { Banner, Text } from '@axon/ui-core/components/ui/surfaces';
import { AlertCircleIcon, SearchIcon } from '@axon/ui-core/icons';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileBottomSheet } from './MobileBottomSheet';

interface DetectedBarcode {
  rawValue?: string;
}

interface BarcodeDetectorLike {
  detect(source: ImageBitmapSource): Promise<DetectedBarcode[]>;
}

interface BarcodeDetectorCtor {
  new (options: { formats: string[] }): BarcodeDetectorLike;
}

export interface MobileQrScannerSheetProps {
  open: boolean;
  onClose: () => void;
  onDetected: (rawValue: string) => void;
}

function getBarcodeDetectorCtor(): BarcodeDetectorCtor | null {
  const host = globalThis as { BarcodeDetector?: BarcodeDetectorCtor };
  return typeof host.BarcodeDetector === 'function' ? host.BarcodeDetector : null;
}

/** 原生摄像头扫码配对与相册二维码识别底部表单（WBS 6.1.3）。 */
export const MobileQrScannerSheet: React.FC<MobileQrScannerSheetProps> = ({
  open,
  onClose,
  onDetected,
}) => {
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const albumInputRef = useRef<HTMLInputElement | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [scanning, setScanning] = useState(false);

  useEffect(() => {
    if (!open) {
      return;
    }
    let active = true;
    let stream: MediaStream | null = null;
    let timerId: number | null = null;
    setError(null);
    setScanning(false);

    const stopAll = (): void => {
      if (timerId !== null) {
        window.clearInterval(timerId);
        timerId = null;
      }
      if (stream !== null) {
        for (const track of stream.getTracks()) {
          track.stop();
        }
        stream = null;
      }
    };

    const startCamera = async (): Promise<void> => {
      if (typeof navigator.mediaDevices?.getUserMedia !== 'function') {
        setError('当前宿主环境暂不支持摄像头采集，请改用从相册识别或直接粘贴配对链接');
        return;
      }
      try {
        stream = await navigator.mediaDevices.getUserMedia({
          video: { facingMode: { ideal: 'environment' } },
          audio: false,
        });
        if (!active) {
          stopAll();
          return;
        }
        const video = videoRef.current;
        if (video !== null) {
          video.srcObject = stream;
          await video.play().catch(() => {});
        }
        const Detector = getBarcodeDetectorCtor();
        if (Detector === null) {
          setError('当前 WebView 未启用原生二维码引擎，可点击下方按钮从相册选择或粘贴配对链接');
          return;
        }
        const detector = new Detector({ formats: ['qr_code'] });
        setScanning(true);
        timerId = window.setInterval(() => {
          const el = videoRef.current;
          if (!active || el === null || el.readyState < 2) return;
          void detector
            .detect(el)
            .then((hits) => {
              const first = hits.find((item) => (item.rawValue ?? '').trim().length > 0);
              const val = first?.rawValue?.trim();
              if (val !== undefined && val.length > 0 && active) {
                active = false;
                stopAll();
                triggerHaptic('confirm');
                onDetected(val);
                onClose();
              }
            })
            .catch(() => {});
        }, 220);
      } catch (caught: unknown) {
        const msg =
          caught instanceof Error && caught.message.length > 0
            ? caught.message
            : '摄像头权限被拒绝或设备不可用';
        setError(`无法启动摄像头扫码：${msg}`);
      }
    };

    void startCamera();

    return () => {
      active = false;
      stopAll();
    };
  }, [open, onClose, onDetected]);

  const handleAlbumPick = async (event: React.ChangeEvent<HTMLInputElement>): Promise<void> => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (file === undefined) return;
    const Detector = getBarcodeDetectorCtor();
    if (Detector === null || typeof createImageBitmap !== 'function') {
      setError('当前运行环境不支持从图片解码二维码，请直接复制配对链接粘贴兑换');
      return;
    }
    try {
      const bitmap = await createImageBitmap(file);
      try {
        const detector = new Detector({ formats: ['qr_code'] });
        const hits = await detector.detect(bitmap);
        const val = hits.find((item) => (item.rawValue ?? '').trim().length > 0)?.rawValue?.trim();
        if (val === undefined || val.length === 0) {
          setError('未在该图片中识别到有效的配对二维码');
          return;
        }
        triggerHaptic('confirm');
        onDetected(val);
        onClose();
      } finally {
        bitmap.close();
      }
    } catch {
      setError('解析二维码图片失败，请换一张清晰的截图再试');
    }
  };

  return (
    <MobileBottomSheet open={open} onClose={onClose} title="扫描配对二维码">
      <div className="space-y-3 pb-2">
        {error !== null && (
          <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={error} />
        )}

        <div className="relative mx-auto w-full max-w-[300px] aspect-square rounded-2xl overflow-hidden bg-surface-sunken hairline border-border-hairline flex items-center justify-center">
          <video ref={videoRef} playsInline muted autoPlay className="w-full h-full object-cover" />
          <div
            aria-hidden="true"
            className="pointer-events-none absolute inset-8 rounded-xl border-2 border-focus/75"
          />
        </div>

        <Text tone="secondary" size="xs" className="block text-center">
          {scanning ? '请将主机端展示的配对二维码置于取景框内' : '支持后置摄像头实时扫码或相册截图识别'}
        </Text>

        <input
          ref={albumInputRef}
          type="file"
          accept="image/*"
          className="hidden"
          onChange={(event) => void handleAlbumPick(event)}
        />
        <Button
          variant="outline"
          size="md"
          className="w-full min-h-[48px] mobile-pressable"
          onClick={() => albumInputRef.current?.click()}
        >
          <SearchIcon size={15} />
          从相册截图识别二维码
        </Button>
      </div>
    </MobileBottomSheet>
  );
};
