import { type ActionResult, callAction } from "@/lib/call-action";

export const saveTask = (
  serviceId: string,
  taskId: string | null,
  input: {
    name: string;
    schedule: string;
    command: string;
    composeService?: string | null;
    timeoutSeconds?: number;
    /** Left out: a new task is on, an edited one stays as it was (editing must not turn a paused task back on). */
    enabled?: boolean;
  },
) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("tasks/saveTask", [serviceId, taskId, input]);

export const toggleTask = (taskId: string, enabled: boolean) => callAction<ActionResult>("tasks/toggleTask", [taskId, enabled]);

export const deleteTask = (taskId: string) => callAction<ActionResult>("tasks/deleteTask", [taskId]);

export const runTaskNow = (taskId: string) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("tasks/runTaskNow", [taskId]);
