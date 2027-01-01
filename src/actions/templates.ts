import { type ActionResult, callAction } from "@/lib/call-action";

export const saveCustomTemplate = (
  id: string | null,
  input: {
    name: string;
    compose: string;
    vars: {
      key: string;
      generate?: "secret" | "password" | "strongPassword" | "hex32" | "hex16" | "base64key";
      prefix?: string;
      value?: string;
      publicUrl?: boolean;
      publicHost?: boolean;
      label?: string;
    }[];
    description?: string;
    category?: string;
    iconUrl?: string | null;
    exposeService?: string | null;
    exposePort?: number | null;
  },
) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("templates/saveCustomTemplate", [id, input]);

export const deleteCustomTemplate = (id: string) => callAction<ActionResult>("templates/deleteCustomTemplate", [id]);

/** Fetches a compose file from a public URL (GitHub "raw" links, gists, …). */
export const fetchComposeFromUrl = (raw: string) => callAction<ActionResult<string>>("templates/fetchComposeFromUrl", [raw]);

/** Loads the built-in template list from GitHub now. */
export const reloadTemplateCatalog = () =>
  callAction<
    ActionResult<{
      count: number;
    }>
  >("templates/reloadTemplateCatalog", []);
