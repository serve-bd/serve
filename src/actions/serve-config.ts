import { type ActionResult, callAction } from "@/lib/call-action";

/** Puts the values of the last applied serve.json back over changes made in the dashboard. Applies on the next deploy. */
export const resetToServeConfig = (serviceId: string) =>
  callAction<
    ActionResult<{
      ok: boolean;
    }>
  >("serve-config/resetToServeConfig", [serviceId]);

/** Puts the file's value back for one setting the dashboard changed; the other changes made there stay. */
export const restoreServeConfigValue = (serviceId: string, field: string) => callAction<ActionResult>("serve-config/restoreServeConfigValue", [serviceId, field]);

/** The service's settings written as a serve.json, to start one from what the dashboard has. */
export const exportServeConfig = (serviceId: string) =>
  callAction<
    ActionResult<{
      text: string;
    }>
  >("serve-config/exportServeConfig", [serviceId]);
