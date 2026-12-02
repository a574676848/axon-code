/**
 * 会话与右栏共用的纯资源地址构造与解析。
 *
 * 从桌面右栏注册表拆出：对话动作钩子、Markdown 链接渲染与移动详查页只需构造
 * 这些稳定地址格式，不必依赖桌面侧栏实现。
 */

/** 资源地址前缀：只认自己这一套，外部地址不会被当成本地文件。 */
export const FILE_PREFIX = 'axon-resource://file/';

/** 改动对比地址前缀：一轮一个地址，文件下标走导航参数。 */
export const CHANGES_PREFIX = 'axon-resource://changes/';

/** 引用歧义的候选页地址前缀。 */
export const CHOICE_PREFIX = 'axon-resource://choice/';

/** 一份引用的候选集：同一条正文路径可能对上多份文件。 */
export interface ReferenceChoice {
  /** 正文里那一段原文，用来解释「在给什么选」。 */
  reference: string;
  /** 候选的绝对路径，按「更浅优先」排好。 */
  candidates: string[];
}

/** 从改动对比地址里解出的一次性导航坐标。 */
export interface ChangesAddress {
  /** 轮次序号（从 1 开始），用作 tab 标题「第 N 轮改动」。 */
  turnNumber: number;
  /** 轮次交互标识。 */
  turnId: string;
}

/** 把轮次标识与序号变成改动对比地址。 */
export function changesAddress(turnId: string, turnNumber: number): string {
  return `${CHANGES_PREFIX}${turnNumber}/${encodeURIComponent(turnId)}`;
}

/** 资源地址还原成改动坐标；不是改动地址或格式不合法时返回 null。 */
export function parseChangesAddress(address: string): ChangesAddress | null {
  if (!address.startsWith(CHANGES_PREFIX)) return null;
  const remainder = address.slice(CHANGES_PREFIX.length);
  const separator = remainder.indexOf('/');
  if (separator <= 0) return null;
  const turnNumber = Number.parseInt(remainder.slice(0, separator), 10);
  if (!Number.isSafeInteger(turnNumber) || turnNumber <= 0) return null;
  try {
    const turnId = decodeURIComponent(remainder.slice(separator + 1));
    return turnId.length === 0 ? null : { turnNumber, turnId };
  } catch {
    return null;
  }
}

/** 把文件相对路径变成资源地址。 */
export function fileAddress(path: string): string {
  return `${FILE_PREFIX}${encodeURIComponent(path)}`;
}

/**
 * 把引用与候选变成候选页地址。
 *
 * 每一段各自转义再用 `|` 连接：`encodeURIComponent` 会转义 `|` 与 `/`，
 * 因此路径里出现分隔符也不会把地址切错。
 */
export function choiceAddress(reference: string, candidates: readonly string[]): string {
  return `${CHOICE_PREFIX}${[reference, ...candidates].map(encodeURIComponent).join('|')}`;
}

/** 候选页地址还原成引用与候选；不是候选页地址或格式不合法时返回 null。 */
export function parseChoiceAddress(address: string): ReferenceChoice | null {
  if (!address.startsWith(CHOICE_PREFIX)) return null;
  const parts = address.slice(CHOICE_PREFIX.length).split('|');
  if (parts.length < 2) return null;
  try {
    const [reference, ...candidates] = parts.map((part) => decodeURIComponent(part));
    if (reference === undefined || candidates.length === 0) return null;
    return { reference, candidates };
  } catch {
    return null;
  }
}

/** 资源地址还原成文件相对路径；不是文件地址时返回 null。 */
export function addressPath(address: string): string | null {
  if (!address.startsWith(FILE_PREFIX)) return null;
  try {
    return decodeURIComponent(address.slice(FILE_PREFIX.length));
  } catch {
    return null;
  }
}

/** 地址是否是本套资源协议的地址。 */
export function isResourceAddress(address: string): boolean {
  return address.startsWith('axon-resource://');
}
