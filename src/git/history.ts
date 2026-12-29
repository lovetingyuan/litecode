import { desktop } from "../core/bridge";
import type { GitHistoryCommit, GitHistoryPage, HistoryPeriod } from "../types/gitHistory";

export const HISTORY_PAGE_SIZE = 50;
export const HISTORY_ROW_HEIGHT = 48;
export const HISTORY_LOAD_THRESHOLD = 240;

export function appendHistoryCommits(
  existing: readonly GitHistoryCommit[],
  incoming: readonly GitHistoryCommit[],
): GitHistoryCommit[] {
  if (!incoming.length) {
    return [...existing];
  }
  const seen = new Set(existing.map((commit) => commit.sha));
  const appended = incoming.filter((commit) => !seen.has(commit.sha));
  return appended.length ? [...existing, ...appended] : [...existing];
}

export function shouldKeepHistoryOnRefresh(
  currentHead: string | null,
  currentCount: number,
  incoming: GitHistoryPage,
): boolean {
  return (
    currentHead !== null && incoming.head === currentHead && currentCount >= incoming.commits.length
  );
}

export function shouldLoadMoreHistory(
  scrollTop: number,
  viewportHeight: number,
  totalCount: number,
  rowHeight = HISTORY_ROW_HEIGHT,
): boolean {
  return (
    viewportHeight > 0 &&
    scrollTop + viewportHeight >= totalCount * rowHeight - HISTORY_LOAD_THRESHOLD
  );
}

export async function copyCommitHash(sha: string) {
  if (desktop) {
    await (await import("@tauri-apps/plugin-clipboard-manager")).writeText(sha);
  } else {
    await navigator.clipboard.writeText(sha);
  }
}

export function historyDates(period: HistoryPeriod, now = new Date()) {
  if (!period) {
    return { since: null, until: null };
  }
  const until = Math.floor(now.getTime() / 1000);
  if (period === "month" || period === "threeMonths") {
    const start = new Date(now);
    // Find the target month's last day before restoring the day of the month.
    start.setMonth(start.getMonth() - (period === "month" ? 1 : 3) + 1, 0);
    start.setDate(Math.min(now.getDate(), start.getDate()));
    return { since: Math.floor(start.getTime() / 1000), until };
  }
  const hours = { hour: 1, day: 24, threeDays: 72, week: 168 };
  return { since: until - hours[period] * 3600, until };
}
