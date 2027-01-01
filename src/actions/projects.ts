import { type ActionResult, callAction } from "@/lib/call-action";

export const createProject = (input: { name: string; description?: string | null; color?: string; groupServices?: boolean }) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("projects/createProject", [input]);

export const updateProject = (
  projectId: string,
  input: {
    name: string;
    description?: string | null;
    color?: string;
    groupServices?: boolean;
  },
) => callAction<ActionResult>("projects/updateProject", [projectId, input]);

export const deleteProject = (projectId: string, password?: string | null) =>
  callAction<
    ActionResult<{
      warning: string;
    } | null>
  >("projects/deleteProject", [projectId, password]);

export const createEnvironment = (projectId: string, name: string) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("projects/createEnvironment", [projectId, name]);

export const deleteEnvironment = (environmentId: string, password?: string | null) =>
  callAction<
    ActionResult<{
      warning: string;
    } | null>
  >("projects/deleteEnvironment", [environmentId, password]);

export const saveSharedVars = (
  environmentId: string,
  vars: {
    key: string;
    value: string;
  }[],
) => callAction<ActionResult>("projects/saveSharedVars", [environmentId, vars]);

/** Queue redeploys for every service in an environment (after shared variable changes). */
export const redeployEnvironment = (environmentId: string) =>
  callAction<
    ActionResult<{
      count: number;
    }>
  >("projects/redeployEnvironment", [environmentId]);

/** Stop or start every service in an environment. Databases start first and stop last. */
export const controlEnvironment = (environmentId: string, command: "start" | "stop") =>
  callAction<
    ActionResult<{
      count: number;
    }>
  >("projects/controlEnvironment", [environmentId, command]);

/** Remember where services sit on an environment's canvas (merged: only moved services are sent). */
export const saveCanvasPositions = (
  environmentId: string,
  positions: Record<
    string,
    {
      x: number;
      y: number;
    }
  >,
) => callAction<ActionResult>("projects/saveCanvasPositions", [environmentId, positions]);

/** Forget the canvas layout: services go back to automatic places. */
export const resetCanvasLayout = (environmentId: string) => callAction<ActionResult>("projects/resetCanvasLayout", [environmentId]);
