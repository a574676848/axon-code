import type { HeaderSegment, HeaderSegmentKind } from '@axon/ui-core/conversation/metrics';

/** 移动端顶部只保留两项：上下文消耗与累计 Token；其余读数一律收进「指标详情」。 */
const COMPACT_PRIORITY: readonly HeaderSegmentKind[] = ['context', 'sessionTokens'];

/** 按优先级抽取顶部指标条摘要段；若均未观测到，则按原始顺序回退前若干段。 */
export function pickMobileMetricsSummary(
  segments: readonly HeaderSegment[],
  limit = 2,
): HeaderSegment[] {
  if (segments.length === 0 || limit <= 0) return [];
  const picked: HeaderSegment[] = [];
  for (const kind of COMPACT_PRIORITY) {
    const match = segments.find((seg) => seg.kind === kind);
    if (match !== undefined) {
      picked.push(match);
      if (picked.length >= limit) return picked;
    }
  }
  return picked.length > 0 ? picked : segments.slice(0, limit);
}

/** 格式化顶部上下文摘要文案，例如 `上下文 122K/1M (12%)`。 */
export function formatMobileContextSummary(
  segText: string,
  percentText: string | null,
): string {
  const base = `上下文 ${segText}`;
  return percentText !== null && percentText.trim().length > 0
    ? `${base} (${percentText})`
    : base;
}
