import { type ActionResult, callAction } from "@/lib/call-action";

/**
 * Delete data a deleted service left behind. The record is claimed first (removed in one step), so
 * a database starting on the same data at the same time cannot get it half deleted; it comes back
 * when the volume cannot be removed. Only Serve's own Docker volumes are removed: a host folder
 * or a volume made outside Serve is only forgotten.
 */
export const deleteKeptData = (kind: "database" | "volume", id: string, password?: string | null) =>
  callAction<
    ActionResult<{
      note: string;
    } | null>
  >("kept-data/deleteKeptData", [kind, id, password]);
