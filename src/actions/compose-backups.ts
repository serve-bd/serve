import { type ActionResult, callAction } from "@/lib/call-action";

/** Adds a database, volume or directory to the stack's backups (manual until a schedule is set). */
export const addComposeBackup = (serviceId: string, key: string) =>
  callAction<
    ActionResult<{
      key: string;
    }>
  >("compose-backups/addComposeBackup", [serviceId, key]);

/** Schedule, retention and S3 storage of one backup of a stack. */
export const saveComposeBackup = (
  serviceId: string,
  key: string,
  input: {
    schedule: string | null;
    retention: number;
    retentionS3: number | null;
    s3DestinationId: string | null;
    local?: boolean;
    timeoutMinutes?: number | null;
    lowPriority?: boolean;
    /** A new passphrase encrypts the backups from now on; null stops encrypting; left out keeps it. */
    passphrase?: string | null;
    copyDestinationIds?: string[];
  },
) => callAction<ActionResult>("compose-backups/saveComposeBackup", [serviceId, key, input]);

/** Stops backing up a database, volume or directory. Backups already taken stay until deleted. */
export const removeComposeBackup = (serviceId: string, key: string) => callAction<ActionResult>("compose-backups/removeComposeBackup", [serviceId, key]);
