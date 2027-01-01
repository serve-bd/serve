import { type ActionResult, callAction } from "@/lib/call-action";

export const saveNotificationChannel = (
  id: string | null,
  input: {
    name: string;
    kind: string;
    config: Record<string, string>;
    events: string[];
    scope: {
      projectIds: string[];
      environmentIds: string[];
      serviceIds: string[];
      includeGlobal: boolean;
    } | null;
    quietHours: {
      enabled: boolean;
      start: string;
      end: string;
      timezone: string;
      allowCritical: boolean;
      digest: boolean;
    } | null;
    throttleMinutes: number;
    template: {
      title: string;
      body: string;
    } | null;
    /** No longer used: the ticked events decide. Accepted so older API clients keep working. */
    minSeverity?: "info" | "warning" | "critical";
  },
) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("notifications/saveNotificationChannel", [id, input]);

export const toggleNotificationChannel = (id: string, enabled: boolean) => callAction<ActionResult>("notifications/toggleNotificationChannel", [id, enabled]);

export const deleteNotificationChannel = (id: string) => callAction<ActionResult>("notifications/deleteNotificationChannel", [id]);

/**
 * Sends a test. With a form it tests the unsaved settings (saved secrets fill empty fields);
 * a saved channel's test is recorded in its history.
 */
export const testNotificationChannel = (
  id: string | null,
  form?: {
    config: Record<string, string>;
    kind: string;
    template: {
      title: string;
      body: string;
    } | null;
  },
) => callAction<ActionResult>("notifications/testNotificationChannel", [id, form]);

/** Sends a failed delivery again now. */
export const retryNotificationDelivery = (deliveryId: string) => callAction<ActionResult>("notifications/retryNotificationDelivery", [deliveryId]);
