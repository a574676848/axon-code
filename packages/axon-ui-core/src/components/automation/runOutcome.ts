import type { CronRun } from "../../types";

/*
 * 一次定时任务运行的三态结论。
 *
 * 中断既不是成功也不是失败：任务确实跑到过，但没有可交付结果。因此运行历史的标识、
 * 文案与摘要配色都按三态分派，不把一次手工停止读成故障。
 */

/** 运行结论。 */
export type CronRunOutcome = "succeeded" | "interrupted" | "failed";

/** 按记录给出结论；旧记录没有 `interrupted` 列时沿用成败两态。 */
export const cronRunOutcome = (
  run: Pick<CronRun, "success" | "interrupted">,
): CronRunOutcome => {
  if (run.interrupted === true) return "interrupted";
  return run.success ? "succeeded" : "failed";
};

/** 行首状态点：中断取警示档（按人的意思结束），失败取错误档，成功取完成档。 */
export const cronRunDotState = (
  outcome: CronRunOutcome,
): "done" | "warning" | "error" => {
  if (outcome === "interrupted") return "warning";
  return outcome === "succeeded" ? "done" : "error";
};

/** 结论文案；不输出后端枚举。 */
export const cronRunLabel = (outcome: CronRunOutcome): string => {
  if (outcome === "interrupted") return "已中断";
  return outcome === "succeeded" ? "执行成功" : "执行失败";
};

/** 摘要是否按错误呈现：中断的理由是事实说明，不该染成危险色。 */
export const cronRunSummaryIsFailure = (outcome: CronRunOutcome): boolean =>
  outcome === "failed";
