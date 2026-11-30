"use server";

import { and, eq, inArray } from "drizzle-orm";
import { z } from "zod";
import { act, UserError } from "@/server/action";
import { requireUser } from "@/server/auth";
import { db, schema } from "@/server/db";
import { memberAccess } from "@/server/permissions";
import { allowedGrants, normalizeGrants } from "@/lib/api-scopes";
import { createCode, getClient, redirectBack } from "@/server/oauth";

const request = z.object({
  clientId: z.string().min(1).max(100),
  redirectUri: z.string().min(1).max(2000),
  state: z.string().max(2000).nullable(),
});

/** The app and where it goes back to, checked again: the page's values came from the URL. */
async function checked(input: z.infer<typeof request>) {
  const client = await getClient(input.clientId);
  if (!client?.redirectUris.includes(input.redirectUri)) throw new UserError("This app or its return address is not registered. Start connecting again from the app.");
  return client;
}

/** Approves an app: a single-use code, sent back to the app, which exchanges it for an API token. */
export async function approveOAuth(input: z.input<typeof approveSchema>) {
  return act(async () => {
    const user = await requireUser();
    const data = approveSchema.parse(input);
    await checked(data);
    const access = await memberAccess(data.organizationId, user.id);
    if (!access) throw new UserError("You are not a member of that organization.");
    const allowed = allowedGrants(access.permissions, access.roleId === "owner" || access.roleId === "admin");
    const scopes = normalizeGrants(data.scopes);
    if (!scopes.length) throw new UserError("Choose at least one permission.");
    const denied = scopes.filter((s) => !allowed.has(s));
    if (denied.length) throw new UserError(`Your role does not allow ${denied.join(", ")}.`);
    // A member limited to some projects gives the app only those, at most.
    if (access.projectIds && !data.projectIds) throw new UserError("Choose the projects the app may reach.");
    let projectIds: string[] | null = null;
    if (data.projectIds) {
      if (!data.projectIds.length) throw new UserError("Choose at least one project.");
      const owned = await db
        .select({ id: schema.project.id })
        .from(schema.project)
        .where(and(eq(schema.project.organizationId, data.organizationId), inArray(schema.project.id, data.projectIds)));
      const reachable = owned.map((p) => p.id).filter((id) => !access.projectIds || access.projectIds.includes(id));
      if (reachable.length !== new Set(data.projectIds).size) throw new UserError("One of the selected projects was not found.");
      projectIds = reachable;
    }
    const code = await createCode({
      clientId: data.clientId,
      organizationId: data.organizationId,
      userId: user.id,
      scopes,
      projectIds,
      tokenDays: data.tokenDays,
      redirectUri: data.redirectUri,
      codeChallenge: data.codeChallenge,
    });
    return { redirect: redirectBack(data.redirectUri, { code, state: data.state }) };
  });
}

const approveSchema = request.extend({
  codeChallenge: z.string().regex(/^[A-Za-z0-9_-]{43}$/, "The app sent an invalid PKCE challenge."),
  organizationId: z.string().min(1),
  scopes: z.array(z.string()).max(50),
  projectIds: z.array(z.string()).max(200).nullable(),
  tokenDays: z.number().int().min(1).max(3650).nullable(),
});

/** Turns an app down: it is sent back with access_denied. */
export async function denyOAuth(input: z.input<typeof request>) {
  return act(async () => {
    await requireUser();
    const data = request.parse(input);
    await checked(data);
    return { redirect: redirectBack(data.redirectUri, { error: "access_denied", error_description: "The request was denied.", state: data.state }) };
  });
}
