import { type ActionResult, callAction } from "@/lib/call-action";

export const saveDatabaseDomain = (
  serviceId: string,
  raw: string | null,
  via?: "tunnel" | "direct",
  opts?: {
    allow?: string[] | null;
  },
) =>
  callAction<
    ActionResult<{
      warnings: string[];
      port: number | null;
    }>
  >("database-domains/saveDatabaseDomain", [serviceId, raw, via, opts]);

/** Ask again for the certificate of a database's domain, or of its pooler's or replicas' (on each of their servers). */
export const retryDatabaseCertificate = (serviceId: string, which?: "database" | "pooler" | "replicas") =>
  callAction<ActionResult>("database-domains/retryDatabaseCertificate", [serviceId, which]);
