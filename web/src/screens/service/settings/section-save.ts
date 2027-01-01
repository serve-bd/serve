import type { updateService } from "@/actions/services";

export type Save = (patch: Parameters<typeof updateService>[1]) => Promise<unknown>;

export const REDEPLOY = "Applies on the next deploy";

/** Saves a change of the service's settings. */
export type SaveService = { run: Save; pending: boolean };
