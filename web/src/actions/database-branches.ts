import { type ActionResult, callAction } from "@/lib/call-action";

/**
 * The clean-up SQL branches made with "hide personal data" run on their copy (for example, replace
 * emails and names, delete sessions). Null removes it.
 */
export const saveBranchCleanupSql = (serviceId: string, sql: string | null) => callAction<ActionResult>("database-branches/saveBranchCleanupSql", [serviceId, sql]);

export const createDatabaseBranch = (
  serviceId: string,
  rawName: string,
  opts?: {
    hidePersonalData?: boolean;
    sourceBranchId?: string | null;
    allDatabases?: boolean;
  },
) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("database-branches/createDatabaseBranch", [serviceId, rawName, opts]);

export const resetDatabaseBranch = (id: string) => callAction<ActionResult>("database-branches/resetDatabaseBranch", [id]);

/**
 * Deletes a branch. withChildren: the branches copied from it (and from those) go too, the
 * deepest first; otherwise they stay, and copy the main data on their next reset.
 */
export const deleteDatabaseBranch = (
  id: string,
  opts?: {
    withChildren?: boolean;
  },
) =>
  callAction<
    ActionResult<{
      deleted: number;
    }>
  >("database-branches/deleteDatabaseBranch", [id, opts]);
