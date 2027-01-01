/*
 * A service's chart over all the servers it runs on: each server's samples ("<service>@<server>"
 * scopes, see metrics) are averaged per bucket, then added up. Servers report on their own, so a
 * bucket can miss one: it then counts with its last value for a couple of buckets instead of
 * dipping. Network use is a byte counter per server; the combined counter only grows by each
 * server's own increases, so a gap, a server joining or a counter reset never shows as a spike.
 */

type ScopePoint = {
  scope: string;
  t: number;
  cpu: number;
  memory: number;
  memoryLimit: number;
  netRx: number | null;
  netTx: number | null;
  disk: number | null;
  diskTotal: number | null;
};

export type SeriesPoint = Omit<ScopePoint, "scope">;
