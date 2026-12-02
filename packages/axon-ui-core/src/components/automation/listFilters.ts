import type { CronJob } from "../../types";
import { formatMoment } from "../pageFormat";

/*
 * 自动化列表的状态分档与空态口径。
 *
 * 分档与网关的 status 参数一一对应：全部传空串，其余原样下发。判定逻辑放在纯函数层，
 * 组件只负责渲染，因此页签顺序、默认档与空态文案都由 npm test 锁定。
 */

/** 任务状态筛选：全部、进行中、已暂停、已结束。 */
export type JobFilter = "all" | "active" | "paused" | "completed";

/** 打开页面落在的默认档：进行中。 */
export const DEFAULT_JOB_FILTER: JobFilter = "active";

export const JOB_FILTERS: readonly { value: JobFilter; label: string }[] = [
  { value: "all", label: "全部" },
  { value: "active", label: "进行中" },
  { value: "paused", label: "已暂停" },
  { value: "completed", label: "已结束" },
];

/** 页签值转网关的 status 参数；「全部」不筛。 */
export const jobFilterStatus = (filter: JobFilter): string =>
  filter === "all" ? "" : filter;

/**
 * 任务行右侧的时刻读数。
 *
 * 已结束的任务不会再被调度，写「下次」等于对着一份已经收口的计划说谎，
 * 因此改读上次执行；一次都没跑过时只写状态结论。
 */
export function jobMomentText(
  job: Pick<CronJob, "status" | "nextRunAtMs" | "lastRunAtMs">,
): string {
  if (job.status === "completed") {
    return job.lastRunAtMs == null
      ? "已结束"
      : `上次 ${formatMoment(job.lastRunAtMs)}`;
  }
  return job.nextRunAtMs == null
    ? "未安排"
    : `下次 ${formatMoment(job.nextRunAtMs)}`;
}

/** 空态的主行动。 */
export type JobEmptyAction = "create" | "showAll" | "clearSearch";

export interface JobEmptyState {
  title: string;
  description: string;
  action: JobEmptyAction;
}

/**
 * 空态文案：搜索优先，其次按页签说明这批任务去哪了。
 *
 * 默认档是「进行中」，因此不能把这一档的空列表读成「后台没有任何任务」：
 * 暂停与已结束的任务仍然存在，空态必须给出看它们的出口。
 */
export function jobEmptyState(
  filter: JobFilter,
  searching: boolean,
): JobEmptyState {
  if (searching) {
    return {
      title: "没有匹配的任务",
      description: "换个关键词再看一次。",
      action: "clearSearch",
    };
  }
  switch (filter) {
    case "active":
      return {
        title: "没有进行中的任务",
        description: "新建一个任务，或到已暂停与已结束页签里找旧任务。",
        action: "create",
      };
    case "paused":
      return {
        title: "没有已暂停的任务",
        description: "暂停的任务会留在这里，恢复后按原计划继续。",
        action: "showAll",
      };
    case "completed":
      return {
        title: "没有已结束的任务",
        description: "一次性任务执行完、或计划不会再触发时，会收进这里。",
        action: "showAll",
      };
    default:
      return {
        title: "还没有自动化任务",
        description:
          "新建一个任务，让它按计划自动运行；每次执行都会留下记录。",
        action: "create",
      };
  }
}
