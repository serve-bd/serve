import { type ActionResult, callAction } from "@/lib/call-action";
import type { Ownership } from "@/lib/api-types";

/** Whether this organization may use a domain, and the TXT record to add when not yet. Remembers a new proof. */
export const checkDomainOwnership = (hostname: string) => callAction<ActionResult<Ownership>>("verified-domains/checkDomainOwnership", [hostname]);

/** Forgets a verification. Domains already added keep working; new ones need the proof again. */
export const removeVerifiedDomain = (id: string) => callAction<ActionResult>("verified-domains/removeVerifiedDomain", [id]);
