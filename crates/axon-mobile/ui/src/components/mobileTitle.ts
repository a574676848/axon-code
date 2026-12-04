/** 移动端顶栏标题的可见字符上限。 */
export const MOBILE_TITLE_MAX_CHARS = 14;

/**
 * 顶栏标题按字符截断。
 *
 * 移动端顶栏只有一行宽度，长会话标题会把状态点与右侧操作挤走；这里只保留最前面的
 * 识别信息，完整标题仍通过按钮的无障碍标签提供。按码点切分，避免把 emoji 截成半个。
 */
export function shortenMobileTitle(title: string, maxChars = MOBILE_TITLE_MAX_CHARS): string {
  const trimmed = title.trim();
  const chars = Array.from(trimmed);
  return chars.length <= maxChars ? trimmed : `${chars.slice(0, maxChars).join('')}…`;
}
