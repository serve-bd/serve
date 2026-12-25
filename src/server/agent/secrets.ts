import { and, eq, isNotNull, or } from "drizzle-orm";
import { db, schema } from "@/server/db";
import { decryptOrNull } from "@/server/crypto";
import { redactor } from "@/server/process";

const SECRET_KEY = /SECRET|TOKEN|PASS|KEY|URL|DSN|AUTH|PRIVATE|CREDENTIAL/i;

/** Values worth hiding: secret by their name, or long enough to be one. "true" and "production" stay readable. */
export const worthHiding = (key: string, value: string) => value.length >= 6 && (SECRET_KEY.test(key) || value.length >= 20);

/** The same secret as it looks inside a URL or JSON. */
export const spellings = (v: string) => [...new Set([v, encodeURIComponent(v), JSON.stringify(v).slice(1, -1), Buffer.from(v).toString("base64")])];

/**
 * Takes every secret value Serve knows in the organization out of a text before it goes to the AI
 * company: variables, database passwords and hook secrets can be printed in a log or a command's
 * output. Secrets Serve does not know get through; the setup page says so.
 */
export async function organizationRedactor(organizationId: string) {
  const inOrg = eq(schema.project.organizationId, organizationId);
  const [vars, shared, services, providers] = await Promise.all([
    db
      .select({ key: schema.envVar.key, value: schema.envVar.value })
      .from(schema.envVar)
      .innerJoin(schema.service, eq(schema.envVar.serviceId, schema.service.id))
      .innerJoin(schema.project, eq(schema.service.projectId, schema.project.id))
      .where(inOrg),
    db
      .select({ key: schema.sharedVar.key, value: schema.sharedVar.value })
      .from(schema.sharedVar)
      .leftJoin(schema.environment, eq(schema.sharedVar.environmentId, schema.environment.id))
      .leftJoin(schema.project, or(eq(schema.sharedVar.projectId, schema.project.id), eq(schema.environment.projectId, schema.project.id)))
      .where(or(eq(schema.sharedVar.organizationId, organizationId), inOrg)),
    db
      .select({ hook: schema.service.webhookSecret, database: schema.service.database, replicaVars: schema.service.replicaVars })
      .from(schema.service)
      .innerJoin(schema.project, eq(schema.service.projectId, schema.project.id))
      .where(inOrg),
    db
      .select({ key: schema.aiProvider.apiKey })
      .from(schema.aiProvider)
      .where(and(eq(schema.aiProvider.organizationId, organizationId), isNotNull(schema.aiProvider.apiKey))),
  ]);
  const found: string[] = [];
  const add = (key: string, stored: string | null | undefined) => {
    const value = decryptOrNull(stored);
    if (value && worthHiding(key, value)) found.push(value);
  };
  for (const v of [...vars, ...shared]) add(v.key, v.value);
  for (const s of services) {
    found.push(s.hook);
    add("PASSWORD", s.database?.password);
    add("TOKEN", s.database?.token);
    for (const values of Object.values(s.replicaVars ?? {})) for (const [k, v] of Object.entries(values)) add(k, v);
  }
  for (const p of providers) add("KEY", p.key);
  // Longest first: a secret inside a longer one must not leave the rest of it behind.
  return redactor([...new Set(found.flatMap(spellings))].sort((a, b) => b.length - a.length));
}
