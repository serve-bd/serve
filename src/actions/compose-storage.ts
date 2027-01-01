import { type ActionResult, callAction } from "@/lib/call-action";
import type { ComposeVolumeUsage } from "@/lib/api-types";
import type { ComposeMount } from "@/lib/compose-mounts";

/**
 * Replaces the storage of one service of a stack by editing its compose file. The new file goes
 * through the same save as the compose editor, with the same checks (host paths for Root admins).
 */
export const saveComposeMounts = (serviceId: string, name: string, mounts: ComposeMount[]) =>
  callAction<ActionResult>("compose-storage/saveComposeMounts", [serviceId, name, mounts]);

/** Named volumes of a stack as Docker has them on its server: size and how many containers use them. */
export const composeVolumeUsage = (serviceId: string) =>
  callAction<
    ActionResult<{
      volumes: ComposeVolumeUsage[];
      leftovers: {
        volume: string;
        dockerName: string;
        exists: boolean;
        size: number | null;
        containers: number;
      }[];
    }>
  >("compose-storage/composeVolumeUsage", [serviceId]);
