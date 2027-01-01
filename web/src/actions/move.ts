import { type ActionResult, callAction } from "@/lib/call-action";
import type { BrokenReference } from "@/lib/api-types";

/** What a move would do: new names, references that break, services worth moving along. Changes nothing. */
export const planServiceMove = (serviceIds: string[], targetEnvironmentId: string) =>
  callAction<
    ActionResult<{
      rewritten: string[];
      services: {
        id: string;
        name: string;
        newName: string;
        type: string;
        clearHostname: boolean;
        notes: string[];
      }[];
      broken: BrokenReference[];
      suggestions: {
        id: string;
        name: string;
        reason: string;
      }[];
      target: {
        projectId: string;
        projectName: string;
        environmentId: string;
        environmentName: string;
      };
      blockers: string[];
      /** Previews and their databases that follow the chosen services. */
      childIds: string[];
    }>
  >("move/planServiceMove", [serviceIds, targetEnvironmentId]);

export const moveServicesTo = (serviceIds: string[], targetEnvironmentId: string) =>
  callAction<
    ActionResult<{
      projectId: string;
      environmentName: string;
      moved: number;
      warnings: string[];
    }>
  >("move/moveServicesTo", [serviceIds, targetEnvironmentId]);

/** Projects and environments the member may move services into. */
export const moveTargets = () =>
  callAction<
    ActionResult<
      {
        id: string;
        name: string;
        environments: {
          id: string;
          name: string;
        }[];
      }[]
    >
  >("move/moveTargets", []);
