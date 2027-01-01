import { type ActionResult, callAction } from "@/lib/call-action";

/** Turn maintenance mode on or off (and save its page), then update the proxy right away. */
export const setMaintenance = (
  serviceId: string,
  input: {
    enabled: boolean;
    title?: string;
    message?: string;
    allow?: string[];
    retryAfterMinutes?: number;
  },
) =>
  callAction<
    ActionResult<{
      enabled: boolean;
    }>
  >("maintenance/setMaintenance", [serviceId, input]);
