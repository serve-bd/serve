import { type ActionResult, callAction } from "@/lib/call-action";
import type { ImageList, TagEntry } from "@/lib/api-types";

export const addRegistry = (input: { kind: "gitlab" | "dockerhub" | "ghcr" | "generic"; name: string; username: string; host?: string; password?: string; namespace?: string }) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("registries/addRegistry", [input]);

/** Edit a registry. An empty password keeps the stored one; the login is checked again. */
export const updateRegistry = (
  id: string,
  input: {
    kind: "gitlab" | "dockerhub" | "ghcr" | "generic";
    name: string;
    username: string;
    host?: string;
    password?: string;
    namespace?: string;
  },
) => callAction<ActionResult>("registries/updateRegistry", [id, input]);

export const deleteRegistry = (id: string) => callAction<ActionResult>("registries/deleteRegistry", [id]);

export const testRegistry = (id: string) => callAction<ActionResult>("registries/testRegistry", [id]);

/**
 * Save where an app builds and runs. Servers taken off the list lose the
 * service's containers and site right away (their volumes stay).
 */
export const saveDistribution = (
  serviceId: string,
  input: {
    buildServerId?: string | null;
    registryId?: string | null;
    repository?: string | null;
    tag?: string | null;
    tagLatest?: boolean;
    extraServerIds?: string[];
    /** Left out (an API call or form that does not know it): keeps the current choice. */
    loadBalance?: boolean | null;
  },
  opts?: {
    deploy?: boolean;
  },
) =>
  callAction<
    ActionResult<{
      deploymentId: string | null;
      added: string[];
      removed: string[];
    }>
  >("registries/saveDistribution", [serviceId, input, opts]);

/** The images of a saved registry, for the Docker image form. */
export const browseRegistryImages = (registryId: string) => callAction<ActionResult<ImageList>>("registries/browseRegistryImages", [registryId]);

/** The versions a template's app can be created with, the template's own first. Null: nothing to choose. */
export const templateVersions = (templateId: string) =>
  callAction<
    ActionResult<{
      image: string;
      versions: string[];
    } | null>
  >("registries/templateVersions", [templateId]);

/** The tags of an image, newest first: from a saved registry, or a public one. */
export const browseImageTags = (input: { registryId?: string | null; image: string }) =>
  callAction<
    ActionResult<{
      tags: TagEntry[];
    }>
  >("registries/browseImageTags", [input]);
