type DailyRow = { day: string; checks: number; failures: number; latencySum?: number; latencyCount?: number };
export type DayBar = { day: string; uptime: number | null; checks: number; failures: number };

/** Uptime percent over rows, or null without any check. */
export function uptimePercent(rows: Pick<DailyRow, "checks" | "failures">[]): number | null {
  const checks = rows.reduce((a, r) => a + r.checks, 0);
  if (!checks) return null;
  const failures = rows.reduce((a, r) => a + r.failures, 0);
  return ((checks - failures) / checks) * 100;
}
