import { useEffect, useState } from 'react';

import * as ipc from '@axon/ui-core/ipc';
import type { WorkspaceItem } from '@axon/ui-core/types';

/*
 * 通话页的两张图：先生的形象照与自己的头像。
 *
 * 两张都放在 `.axon` 工作区里，走同一条工作区读取通道，读不到就留空让页面画默认外观；
 * 这里不新增 IPC，也不猜路径以外的东西。抽出来的理由是视图本身：它们只与工作区清单
 * 有关，与页面布局无关。
 */

const PORTRAIT_CANDIDATES = [
  'persona/art-halfbody.png',
  'persona/image-01.png',
  'persona/art-fullbody.png',
] as const;

const AVATAR_CANDIDATES = ['identity/avatar.png', 'identity/image-01.png'] as const;

/** 第一张读得出来的图；全都读不到时返回 null。 */
async function firstReadable(
  workspacePath: string,
  candidates: readonly string[],
  isCancelled: () => boolean,
): Promise<string | null> {
  for (const relativePath of candidates) {
    try {
      const file = await ipc.readWorkspaceBytes(workspacePath, relativePath);
      if (isCancelled()) return null;
      return `data:${file.mime};base64,${file.data_base64}`;
    } catch {
      // 换下一个候选；都不行就交给调用方画默认外观。
    }
  }
  return null;
}

export interface CallPortraits {
  /** 通话页背景：形象照。 */
  portraitUrl: string | null;
  /** 通话页的「我」：先生自己的头像。 */
  userAvatarUrl: string | null;
}

export function useCallPortraits(workspaces: readonly WorkspaceItem[]): CallPortraits {
  const [portraitUrl, setPortraitUrl] = useState<string | null>(null);
  const [userAvatarUrl, setUserAvatarUrl] = useState<string | null>(null);
  const axonWorkspace = workspaces.find(
    (ws) => ws.name === '.axon' || ws.path.endsWith('.axon'),
  );
  const workspacePath = axonWorkspace?.path ?? null;

  useEffect(() => {
    if (workspacePath === null) return undefined;
    let cancelled = false;
    void firstReadable(workspacePath, PORTRAIT_CANDIDATES, () => cancelled).then((url) => {
      if (!cancelled && url !== null) setPortraitUrl(url);
    });
    return () => {
      cancelled = true;
    };
  }, [workspacePath]);

  useEffect(() => {
    if (workspacePath === null) return undefined;
    let cancelled = false;
    void firstReadable(workspacePath, AVATAR_CANDIDATES, () => cancelled).then((url) => {
      if (!cancelled && url !== null) setUserAvatarUrl(url);
    });
    return () => {
      cancelled = true;
    };
  }, [workspacePath]);

  return { portraitUrl, userAvatarUrl };
}
