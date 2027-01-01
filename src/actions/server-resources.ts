import { type ActionResult, callAction } from "@/lib/call-action";

/** Start, stop or restart a container Serve does not manage, on any server. */
export const controlUnmanagedContainer = (raw: { id: string; action: "restart" | "start" | "stop"; serverId?: string }) =>
  callAction<ActionResult>("server-resources/controlUnmanagedContainer", [raw]);
