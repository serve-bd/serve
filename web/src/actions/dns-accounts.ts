import { type ActionResult, callAction } from "@/lib/call-action";

export const addDnsAccount = (input: { provider: "hetzner" | "digitalocean"; name?: string; token?: string }) =>
  callAction<
    ActionResult<{
      id: string;
      zones: number;
    }>
  >("dns-accounts/addDnsAccount", [input]);

/** Rename an account or give it a new token. Its domains and certificates stay. */
export const updateDnsAccount = (
  id: string,
  input: {
    name?: string;
    token?: string;
  },
) => callAction<ActionResult>("dns-accounts/updateDnsAccount", [id, input]);

export const testDnsAccount = (id: string) => callAction<ActionResult>("dns-accounts/testDnsAccount", [id]);

/** Forget an account. The records Serve made stay, so nothing that runs goes offline. */
export const deleteDnsAccount = (id: string) => callAction<ActionResult>("dns-accounts/deleteDnsAccount", [id]);
