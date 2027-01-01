import { type ActionResult, callAction } from "@/lib/call-action";
import type { UpdateCheck, UpdateRun } from "@/lib/api-types";

export const saveInstanceBackupSettings = (input: { schedule: string | null; retention: number; s3DestinationId: string | null }) =>
  callAction<ActionResult>("instance/saveInstanceBackupSettings", [input]);

export const startInstanceBackup = () =>
  callAction<
    ActionResult<{
      backupId: string;
    }>
  >("instance/startInstanceBackup", []);

export const removeInstanceBackup = (id: string) => callAction<ActionResult>("instance/removeInstanceBackup", [id]);

/** The key that decrypts secrets in the database. Needed to restore a backup; never part of one. */
export const revealEncryptionKey = () =>
  callAction<
    ActionResult<{
      key: string;
      variable: string;
    }>
  >("instance/revealEncryptionKey", []);

export const checkUpdatesNow = () => callAction<ActionResult<UpdateCheck>>("instance/checkUpdatesNow", []);

/** How often to look for releases, and whether to install them on a schedule. */
export const saveUpdateSettings = (input: { checkEnabled: boolean; checkSchedule: string; autoUpdate: boolean; autoSchedule: string; channel: "stable" | "beta" }) =>
  callAction<ActionResult>("instance/saveUpdateSettings", [input]);

export const startSelfUpdate = () => callAction<ActionResult>("instance/startSelfUpdate", []);

/** Polled while an update runs: the stored progress plus the update container's output. */
export const updateStatus = () =>
  callAction<
    ActionResult<{
      run: UpdateRun | null;
      live: string | null;
    }>
  >("instance/updateStatus", []);
