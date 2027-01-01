import { type ActionResult, callAction } from "@/lib/call-action";

export const createTag = (input: { name: string; color?: string }) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("tags/createTag", [input]);

export const updateTag = (
  tagId: string,
  input: {
    name?: string;
    color?: string;
  },
) => callAction<ActionResult>("tags/updateTag", [tagId, input]);

/** The tag goes from every service; the services stay. */
export const deleteTag = (tagId: string) => callAction<ActionResult>("tags/deleteTag", [tagId]);

/** A new secret for the tag's deploy hook: the old URL stops working. */
export const rotateTagHook = (tagId: string) => callAction<ActionResult>("tags/rotateTagHook", [tagId]);

/** The tags of a service, by name; new names become tags of the organization. */
export const saveServiceTags = (serviceId: string, names: string[]) => callAction<ActionResult>("tags/saveServiceTags", [serviceId, names]);

/** Deploys every service of the tag the member can reach. */
export const deployTagAction = (tagId: string) =>
  callAction<
    ActionResult<{
      queued: {
        serviceId: string;
        deploymentId: string;
      }[];
      skipped: {
        service: string;
        reason: string;
      }[];
    }>
  >("tags/deployTagAction", [tagId]);
