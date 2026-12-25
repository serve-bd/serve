import { hasHostAccess, replicaInstances } from "@/server/services/types";
import { and, eq, or } from "drizzle-orm";
import { db, schema } from "@/server/db";
import { decrypt, decryptOrNull } from "@/server/crypto";
import { engines } from "@/server/databases/engines";
import { INFLUX_ORG } from "@/server/databases/influx";
import { databaseUrl } from "@/server/databases/options";
import { composeVarSuffix, PRIVATE_VARS, pickList, REF, REPLICA_REF, referenceName, replicaCount, replicaEnv, replicaPick } from "@/lib/refs";
import { pickPrimaryDomain } from "@/lib/domains";
import { privateHost } from "@/lib/hostname";
import { meshMemberIds, reachesPrivately } from "@/server/mesh/members";
import { runServerIds } from "@/server/deploy/distribution";
import { resolveSecretRefs } from "@/server/secrets/resolve";
import { branchVars } from "@/server/databases/branches";
import { SECRETS_SCOPE } from "@/lib/secret-providers";
import { composeVariables } from "@/lib/compose-vars";
import { composeSecurityIssues } from "@/server/security";
import { composeServiceNames } from "@/server/deploy/compose";
import { composeAlias } from "@/server/proxy/names";
import { UserError } from "@/server/action";

type Service = typeof schema.service.$inferSelect;
type Domain = typeof schema.domain.$inferSelect;

/** Variables every service exposes to others via ${{service.VAR}} references. */
export function providedVars(service: Service, domains: Domain[] = []): Record<string, string> {
  const vars: Record<string, string> = {
    SERVE_SERVICE_NAME: service.name,
    SERVE_PRIVATE_DOMAIN: privateHost(service),
  };
  const primary = pickPrimaryDomain(domains);
  if (primary) {
    vars.SERVE_PUBLIC_DOMAIN = primary.hostname;
    // Tunnel domains are HTTPS at Cloudflare even though the proxy serves them over HTTP.
    vars.SERVE_PUBLIC_URL = `${primary.https || primary.tunnelId ? "https" : "http"}://${primary.hostname}`;
  }
  // A stack whose services have domains of their own (an API next to the web app) gets each one too.
  if (service.type === "compose") {
    // A stack's containers answer on the environment network as <slug>-<service> only (an
    // isolated stack not at all). The stack's own name leads to the service with its main domain,
    // else to the first one.
    if (service.compose && !service.compose.isolated) {
      const names = composeServiceNames(service.compose.content);
      for (const name of names) vars[`SERVE_PRIVATE_DOMAIN_${composeVarSuffix(name)}`] = composeAlias(service.slug, name);
      // The stack's own name leads to its main service (see stackMainService); SERVE_PRIVATE_DOMAIN stays it.
    } else if (service.compose?.isolated) delete vars.SERVE_PRIVATE_DOMAIN;
    const byService = new Map<string, Domain[]>();
    for (const d of domains) if (d.composeService) byService.set(d.composeService, [...(byService.get(d.composeService) ?? []), d]);
    for (const [name, list] of byService) {
      const main = pickPrimaryDomain(list);
      if (!main) continue;
      const suffix = composeVarSuffix(name);
      vars[`SERVE_PUBLIC_DOMAIN_${suffix}`] = main.hostname;
      vars[`SERVE_PUBLIC_URL_${suffix}`] = `${main.https || main.tunnelId ? "https" : "http"}://${main.hostname}`;
    }
  }
  if (service.type === "app" && service.runtime.port) {
    vars.PORT = String(service.runtime.port);
  }
  if (service.type === "database" && service.database) {
    const cfg = service.database;
    const engine = engines[cfg.engine];
    const creds = {
      username: cfg.username,
      password: decryptOrNull(cfg.password) ?? "",
      database: cfg.database,
    };
    const url = databaseUrl(cfg, creds, privateHost(service), engine.port);
    Object.assign(vars, {
      HOST: privateHost(service),
      PORT: String(engine.port),
      USERNAME: creds.username,
      PASSWORD: creds.password,
      DATABASE: creds.database,
      DATABASE_URL: url,
    });
    if (cfg.engine === "redis" || cfg.engine === "valkey") vars.REDIS_URL = url;
    if (cfg.engine === "mongodb") vars.MONGO_URL = url;
    if (cfg.engine === "postgres") vars.POSTGRES_URL = url;
    if (cfg.engine === "mysql" || cfg.engine === "mariadb") vars.MYSQL_URL = url;
    if (cfg.engine === "influxdb")
      Object.assign(vars, { INFLUXDB_URL: url, INFLUXDB_TOKEN: decryptOrNull(cfg.token) ?? "", INFLUXDB_ORG: INFLUX_ORG, INFLUXDB_BUCKET: cfg.database });
    if (cfg.publicPort) vars.DATABASE_PUBLIC_PORT = String(cfg.publicPort);
    // PostgreSQL add-ons: the same login and database, another host.
    if (cfg.engine === "postgres" && cfg.pooler?.enabled) {
      vars.POOLER_HOST = `${privateHost(service)}-pooler`;
      vars.POOLED_DATABASE_URL = databaseUrl(cfg, creds, vars.POOLER_HOST, engine.port);
    }
    // Read replicas: one name over all of them, and each one's own.
    const replicas = replicaInstances(service);
    if (replicas.length) {
      vars.READ_HOST = `${privateHost(service)}-replica`;
      vars.READ_DATABASE_URL = databaseUrl(cfg, creds, vars.READ_HOST, engine.port, { replica: true });
      for (const r of replicas) vars[`READ_DATABASE_URL_${r.id}`] = databaseUrl(cfg, creds, `${privateHost(service)}-replica-${r.id}`, engine.port, { replica: true });
    }
  }
  return vars;
}

/** Variables that point at the private network (unreachable from another server). */

export type ResolvedEnv = {
  runtime: Record<string, string>;
  build: Record<string, string>;
  /** Secrets that must be redacted from logs. */
  secrets: string[];
  /** References that could not be resolved. */
  missing: string[];
  /** Secret manager references that could not be read: the deploy stops on these. */
  failedSecrets: string[];
  /** Runtime variables of single replicas, by replica number (from 1); they win over `runtime`. */
  replicas: Record<number, Record<string, string>>;
  /** Keys whose values stay as written: replica references in them are not filled either. */
  literal?: string[];
};

/** Resolve service variables, shared variables and ${{ref}} references. */
export async function resolveEnv(service: Service): Promise<ResolvedEnv> {
  const [scope] = await db
    .select({ projectId: schema.project.id, organizationId: schema.project.organizationId })
    .from(schema.environment)
    .innerJoin(schema.project, eq(schema.environment.projectId, schema.project.id))
    .where(eq(schema.environment.id, service.environmentId));
  const [shared, siblings, siblingDomains, mesh, branches, serverVars, envVars] = await Promise.all([
    db
      .select()
      .from(schema.sharedVar)
      .where(
        or(
          eq(schema.sharedVar.environmentId, service.environmentId),
          scope ? eq(schema.sharedVar.projectId, scope.projectId) : undefined,
          scope ? eq(schema.sharedVar.organizationId, scope.organizationId) : undefined,
        ),
      ),
    db.select().from(schema.service).where(eq(schema.service.environmentId, service.environmentId)),
    db
      .select({ domain: schema.domain })
      .from(schema.domain)
      .innerJoin(schema.service, eq(schema.domain.serviceId, schema.service.id))
      .where(eq(schema.service.environmentId, service.environmentId)),
    meshMemberIds(),
    // Branches of the environment's Postgres databases: ${{postgres.branches.<name>.DATABASE_URL}}.
    db
      .select({ branch: schema.databaseBranch })
      .from(schema.databaseBranch)
      .innerJoin(schema.service, eq(schema.databaseBranch.serviceId, schema.service.id))
      .where(eq(schema.service.environmentId, service.environmentId)),
    // The organization's variables of the server the service runs on: ${{server.KEY}}.
    scope
      ? db
          .select()
          .from(schema.serverVar)
          .where(and(eq(schema.serverVar.serverId, service.serverId), eq(schema.serverVar.organizationId, scope.organizationId)))
      : Promise.resolve([]),
    // Every service's own variables: this one's, and the others' for ${{garage.SECRET_KEY}}.
    db
      .select({ envVar: schema.envVar })
      .from(schema.envVar)
      .innerJoin(schema.service, eq(schema.envVar.serviceId, schema.service.id))
      .where(eq(schema.service.environmentId, service.environmentId)),
  ]);
  const own = envVars.map((r) => r.envVar).filter((v) => v.serviceId === service.id);
  // A service with host-level access takes no values others can edit: only Root admins change what
  // reaches it (see saveEnvVars), and another service's variables are open to every editor.
  const hostLevel = (service.type === "app" && hasHostAccess(service.runtime)) || !!service.compose?.hostAccess;
  const siblingVars = hostLevel ? [] : envVars.map((r) => r.envVar).filter((v) => v.serviceId !== service.id);

  const domainsBy = new Map<string, Domain[]>();
  for (const { domain } of siblingDomains) {
    domainsBy.set(domain.serviceId, [...(domainsBy.get(domain.serviceId) ?? []), domain]);
  }

  // Shared variables of every scope are used by reference only.
  const sharedMap: Record<string, string> = {};
  const projectMap: Record<string, string> = {};
  const orgMap: Record<string, string> = {};
  for (const v of shared) {
    const target = v.environmentId ? sharedMap : v.projectId ? projectMap : orgMap;
    target[v.key] = decryptOrNull(v.value) ?? "";
  }
  const serverMap: Record<string, string> = {};
  for (const v of serverVars) serverMap[v.key] = decryptOrNull(v.value) ?? "";

  // Another service's own values, by service. One that holds references of its own is filled in
  // where that service deploys, not here: it is reported, so the reference points at the source.
  const ownOf = new Map<string, Record<string, string>>();
  /** Row ids of those values: a reference reads one only when its holder was bound to that row (see envVar.borrows). */
  const idOf = new Map<string, Record<string, string>>();
  const referencing = new Map<string, Set<string>>();
  /** Values of their secret-looking variables, redacted where they end up. */
  const siblingValues = new Set<string>();
  for (const v of siblingVars) {
    const value = decryptOrNull(v.value) ?? "";
    if (!v.literal && /\$\{\{/.test(value)) {
      referencing.set(v.serviceId, (referencing.get(v.serviceId) ?? new Set()).add(v.key));
      continue;
    }
    ownOf.set(v.serviceId, { ...(ownOf.get(v.serviceId) ?? {}), [v.key]: value });
    idOf.set(v.serviceId, { ...(idOf.get(v.serviceId) ?? {}), [v.key]: v.id });
    if (/SECRET|TOKEN|PASS|KEY|URL|DSN|AUTH|PRIVATE|CREDENTIAL/i.test(v.key)) siblingValues.add(value);
  }
  const referencingByName = new Map<string, Set<string>>();

  const lookup = new Map<string, Record<string, string>>();
  const nameCount = new Map<string, number>();
  for (const s of siblings) nameCount.set(referenceName(s.name), (nameCount.get(referenceName(s.name)) ?? 0) + 1);
  const ambiguous = new Set([...nameCount].filter(([, n]) => n > 1).map(([k]) => k));
  // Private hostnames only resolve where the service runs too, or across a shared private network,
  // from every server this service runs on (extra servers get the same variables).
  const runsOn = (x: Service) => runServerIds(x.serverId, x.type === "app" ? x.distribution : null);
  const mine = runsOn(service);
  const remoteOnly = new Map<string, Set<string>>();
  // Slugs are unique and always win over a name that happens to match one.
  const slugs = new Set(siblings.map((s) => s.slug.toLowerCase()));
  /** Per service scope: its own variables (not values Serve gives it), by key, with their row ids (see `allowed` below). */
  const borrowable = new WeakMap<object, Record<string, string>>();
  for (const s of siblings) {
    const served = {
      ...providedVars(s, domainsBy.get(s.id) ?? []),
      ...branchVars(
        s,
        branches.filter((b) => b.branch.serviceId === s.id).map((b) => b.branch),
      ),
    };
    // Serve's own names win over a variable of the same name.
    let provided: Record<string, string> = { ...(ownOf.get(s.id) ?? {}), ...served };
    const ownIds = Object.fromEntries(Object.entries(idOf.get(s.id) ?? {}).filter(([k]) => !(k in served)));
    if (s.id !== service.id && !reachesPrivately(mesh, mine, { serverId: s.serverId, servers: runsOn(s) })) {
      // Branch variables are named branches.<name>.KEY: their last part says whether they are private.
      const hidden = new Set(Object.keys(provided).filter((k) => PRIVATE_VARS.test(k.split(".").pop() ?? k)));
      provided = Object.fromEntries(Object.entries(provided).filter(([k]) => !hidden.has(k)));
      for (const name of [s.slug, s.name, referenceName(s.name)]) remoteOnly.set(name.toLowerCase(), hidden);
    }
    borrowable.set(provided, ownIds);
    lookup.set(s.slug.toLowerCase(), provided);
    const refs = referencing.get(s.id);
    if (refs) for (const name of [s.slug, s.name, referenceName(s.name)]) referencingByName.set(name.toLowerCase(), refs);
    // Two services with the same name: neither answers to it, only to its unique slug.
    if (ambiguous.has(referenceName(s.name))) continue;
    if (!slugs.has(s.name.toLowerCase())) lookup.set(s.name.toLowerCase(), provided);
    // Preferred form: names with spaces or symbols become dashed ("postgresql-sd").
    if (!lookup.has(referenceName(s.name)) && !slugs.has(referenceName(s.name))) lookup.set(referenceName(s.name), provided);
  }
  // Secret manager values, fetched now for the references this service's values use.
  // Literal values are never filled in: their ${{secrets.…}} text is not fetched either.
  const ownValues = own.filter((v) => !v.literal).map((v) => decrypt(v.value));
  const secretRefs = scope
    ? await resolveSecretRefs(scope.organizationId, scope.projectId, service.environmentId, [
        ...ownValues,
        ...Object.values(sharedMap),
        ...Object.values(projectMap),
        ...Object.values(orgMap),
        ...Object.values(serverMap),
        ...Object.values(service.replicaVars ?? {}).flatMap((vars) => Object.values(vars).map((v) => decryptOrNull(v) ?? "")),
      ])
    : { found: new Map<string, string>(), errors: [] as { ref: string; message: string }[] };
  lookup.set(SECRETS_SCOPE, Object.fromEntries(secretRefs.found));

  // Scope names win over services with the same name.
  lookup.set("shared", sharedMap);
  lookup.set("environment", sharedMap);
  lookup.set("project", projectMap);
  lookup.set("org", orgMap);
  lookup.set("team", orgMap);
  // A service named "server" keeps answering for the keys the server has no variable for.
  // The merged scope keeps the protection of the service's own variables the server does not cover.
  const named = lookup.get("server");
  const merged = { ...(named ?? {}), ...serverMap };
  const namedIds = named ? borrowable.get(named) : undefined;
  if (namedIds) borrowable.set(merged, Object.fromEntries(Object.entries(namedIds).filter(([k]) => !(k in serverMap))));
  lookup.set("server", merged);

  // A pull request preview runs the pull request's code: it reads no other service's own variables.
  const NONE: ReadonlySet<string> = new Set();
  const ownRaw: Record<string, { value: string; build: boolean; runtime: boolean; literal: boolean; allowed: ReadonlySet<string> }> = {};
  for (const v of own)
    ownRaw[v.key] = { value: decrypt(v.value), build: v.buildTime, runtime: v.runtime, literal: v.literal, allowed: service.parentServiceId ? NONE : new Set(v.borrows) };

  const self = providedVars(service, domainsBy.get(service.id) ?? []);
  const missing = new Set<string>();

  // Each value of a replica.pick list is filled in on its own and escaped again, so a filled-in
  // value with commas or brackets stays one value.
  // Each reference expands once (a value made of thousands of references to itself would
  // otherwise multiply at every level), and everything expanded stays under a megabyte.
  // `allowed`: the rows of other services' own variables this text may read. Someone allowed to see
  // secrets binds a value to the rows its references reach when saving it (envVar.borrows); shared,
  // server and per-replica values are bound to none. A rename, a move or a variable added later
  // reaches another row, which stays empty.
  const expanded = new Map<string, string>();
  let budget = 1024 * 1024;
  const expand = (value: string, depth: number, allowed: ReadonlySet<string>): string => {
    let out = "";
    let last = 0;
    for (const m of value.matchAll(REPLICA_REF)) {
      out += expandRefs(value.slice(last, m.index), depth, allowed);
      out += m[2] !== undefined ? replicaPick(pickList(m[2]).map((item) => expandRefs(item, depth, allowed))) : m[0];
      last = m.index + m[0].length;
    }
    return out + expandRefs(value.slice(last), depth, allowed);
  };
  const expandRefs = (value: string, depth: number, allowed: ReadonlySet<string>): string =>
    value.replace(REF, (_match, ref: string) => {
      let childAllowed = NONE;
      // Filled in per container when replicas start (replicaEnv).
      if (/^replica\.(index|number|count)$/i.test(ref)) return _match;
      const dot = ref.indexOf(".");
      let result: string | undefined;
      if (dot === -1) {
        // A literal variable goes in as written, its own ${{…}} left alone.
        if (ownRaw[ref]?.literal && !(ref.startsWith("SERVE_") && self[ref] !== undefined)) return ownRaw[ref].value;
        // Serve's own names win: SERVE_PUBLIC_URL=${{SERVE_PUBLIC_URL}} is the domain, not itself.
        const serveOwn = ref.startsWith("SERVE_") && self[ref] !== undefined;
        result = serveOwn ? self[ref] : (ownRaw[ref]?.value ?? sharedMap[ref] ?? self[ref]);
        // An own variable's value is read with its own binding: it is in this service's environment already.
        if (!serveOwn && ownRaw[ref]) childAllowed = ownRaw[ref].allowed;
      } else {
        const scope = lookup.get(ref.slice(0, dot).toLowerCase());
        result = scope?.[ref.slice(dot + 1)];
        const row = scope ? borrowable.get(scope)?.[ref.slice(dot + 1)] : undefined;
        if (result !== undefined && row && !allowed.has(row)) {
          missing.add(`${ref} (another service's own variable is filled in only for the variable it was saved for, by someone allowed to view secrets: save this value again)`);
          return "";
        }
        if (result === undefined && referencingByName.get(ref.slice(0, dot).toLowerCase())?.has(ref.slice(dot + 1))) {
          missing.add(`${ref} (its value is made of references: reference what it refers to instead)`);
          return "";
        }
        if (result === undefined && remoteOnly.get(ref.slice(0, dot).toLowerCase())?.has(ref.slice(dot + 1))) {
          missing.add(`${ref} (runs on another server: put both servers in the same private network, or use its public domain or port)`);
          return "";
        }
      }
      if (result === undefined) {
        missing.add(ref);
        return "";
      }
      const key = `${[...childAllowed].sort().join(",")}|${ref}`;
      const cached = expanded.get(key);
      if (cached !== undefined) return cached;
      const value = depth < 5 ? expand(result, depth + 1, childAllowed) : result;
      budget -= value.length;
      if (budget < 0) {
        missing.add(`${ref} (the variables expand to more than 1 MB)`);
        return "";
      }
      expanded.set(key, value);
      return value;
    });

  const runtime: Record<string, string> = {};
  const build: Record<string, string> = {};
  // Shared variables only reach a service through references like KEY=${{environment.KEY}}.
  if (service.type === "app" && service.runtime.port) runtime.PORT = String(service.runtime.port);
  const literal: string[] = [];
  for (const [k, v] of Object.entries(ownRaw)) {
    if (v.literal) literal.push(k);
    const value = v.literal ? v.value : expand(v.value, 0, v.allowed);
    if (v.runtime) runtime[k] = value;
    if (v.build) build[k] = value;
  }

  // Builds happen once: they see the first replica.
  Object.assign(build, replicaEnv(build, 0, service.type === "app" ? replicaCount(service.runtime.replicas, service.distribution?.extraServerIds?.length ?? 0) : 1, literal));
  delete build.SERVE_REPLICA_INDEX;
  delete build.SERVE_REPLICA_COUNT;

  const replicas: Record<number, Record<string, string>> = {};
  for (const [n, vars] of Object.entries(service.replicaVars ?? {})) {
    const out: Record<string, string> = {};
    // Per-replica values carry no mark of who wrote them: they never fill in another service's own variables.
    for (const [k, v] of Object.entries(vars)) out[k] = expand(decryptOrNull(v) ?? "", 0, NONE);
    if (Object.keys(out).length) replicas[Number(n)] = out;
  }

  const secretKey = /SECRET|TOKEN|PASS|KEY|URL|DSN|AUTH|PRIVATE|CREDENTIAL/i;
  const values = Object.entries(runtime).concat(Object.entries(build), ...Object.values(replicas).map((r) => Object.entries(r)));
  // What each replica gets from a replica.pick list is redacted like a value of its own.
  for (const [k, v] of [...values]) for (const m of v.matchAll(REPLICA_REF)) if (m[2] !== undefined) for (const item of pickList(m[2])) values.push([k, item]);
  const secrets = values.filter(([k, v]) => v.length >= 6 && (secretKey.test(k) || v.length >= 20)).map(([, v]) => v);
  // Shared values of any scope that ended up in the environment are redacted too.
  for (const [k, v] of [...Object.entries(sharedMap), ...Object.entries(projectMap), ...Object.entries(orgMap), ...Object.entries(serverMap)]) {
    if (v.length >= 6 && secretKey.test(k) && values.some(([, x]) => x.includes(v))) secrets.push(v);
  }

  // Another service's values that ended up here are redacted like its secrets.
  for (const v of siblingValues) if (v.length >= 6 && values.some(([, x]) => x.includes(v))) secrets.push(v);

  // Values from a secret manager are always redacted.
  for (const v of secretRefs.found.values()) if (v.length >= 4) secrets.push(v);
  const failedRefs = new Set(secretRefs.errors.map((e) => e.ref));
  return {
    runtime,
    build,
    secrets: [...new Set(secrets)],
    // A secret that failed is reported once, with its reason, in failedSecrets.
    missing: [...missing].filter((m) => !failedRefs.has(m)),
    failedSecrets: secretRefs.errors.map((e) => `\${{${e.ref}}}: ${e.message}`),
    replicas,
    literal,
  };
}

/**
 * The variables a compose stack with host options passes into them, through references at any depth:
 * "own:KEY" for its own variables, "environment:KEY", "project:KEY" and "org:KEY" for shared ones.
 */
export function hostStackReach(
  content: string,
  own: Record<string, string>,
  shared: { environment: Record<string, string>; project: Record<string, string>; org: Record<string, string>; server?: Record<string, string> },
) {
  const reached = new Set<string>();
  const texts: string[] = [];
  const visit = (id: string, value: string | undefined) => {
    if (reached.has(id)) return;
    reached.add(id);
    if (value !== undefined) texts.push(value);
  };
  for (const v of composeVariables(content)) visit(`own:${v.name}`, own[v.name]);
  const scopes: Record<string, "environment" | "project" | "org" | "server"> = {
    shared: "environment",
    environment: "environment",
    project: "project",
    org: "org",
    team: "org",
    server: "server",
  };
  while (texts.length) {
    for (const m of texts.pop()!.matchAll(REF)) {
      const ref = m[1];
      const dot = ref.indexOf(".");
      if (dot === -1) {
        if (own[ref] !== undefined) visit(`own:${ref}`, own[ref]);
        else visit(`environment:${ref}`, shared.environment[ref]);
        continue;
      }
      const scope = scopes[ref.slice(0, dot).toLowerCase()];
      const key = ref.slice(dot + 1);
      if (scope) visit(`${scope}:${key}`, shared[scope]?.[key]);
    }
  }
  return reached;
}

/**
 * The changed shared variables (by key) that a compose stack with host options in the scope passes
 * into those options: like the stack's own variables, only admins of the Root organization change them.
 */
export async function hostStackSharedUse(
  scope: { environmentId: string } | { projectId: string } | { organizationId: string } | { serverId: string; organizationId: string },
  before: Record<string, string>,
  after: Record<string, string>,
) {
  const changed = [...new Set([...Object.keys(before), ...Object.keys(after)])].filter((k) => before[k] !== after[k]);
  if (!changed.length) return [];
  const rows = await db
    .select({ service: schema.service, organizationId: schema.project.organizationId })
    .from(schema.service)
    .innerJoin(schema.project, eq(schema.service.projectId, schema.project.id))
    .where(
      and(
        eq(schema.service.type, "compose"),
        "environmentId" in scope
          ? eq(schema.service.environmentId, scope.environmentId)
          : "projectId" in scope
            ? eq(schema.service.projectId, scope.projectId)
            : "serverId" in scope
              ? and(eq(schema.service.serverId, scope.serverId), eq(schema.project.organizationId, scope.organizationId))
              : eq(schema.project.organizationId, scope.organizationId),
      ),
    );
  const stacks = rows.filter(({ service: s }) => {
    if (!s.compose?.hostAccess) return false;
    try {
      return composeSecurityIssues(s.compose.content).length > 0;
    } catch {
      return true;
    }
  });
  const name = "environmentId" in scope ? "environment" : "projectId" in scope ? "project" : "serverId" in scope ? "server" : "org";
  const used = new Set<string>();
  for (const { service: s, organizationId } of stacks) {
    const reach = await hostStackReachOf(s, organizationId);
    for (const k of changed) if (reach.has(`${name}:${k}`)) used.add(k);
  }
  return [...used];
}

/** Shared variables a compose stack with host options passes into them change only by admins of the Root organization. */
export async function assertHostStackShared(
  ctx: { isInstanceAdmin: boolean; isRoot: boolean },
  scope: { environmentId: string } | { projectId: string } | { organizationId: string } | { serverId: string; organizationId: string },
  data: { key: string; value: string }[],
) {
  if (ctx.isInstanceAdmin && ctx.isRoot) return;
  const stored =
    "serverId" in scope
      ? await db
          .select({ key: schema.serverVar.key, value: schema.serverVar.value })
          .from(schema.serverVar)
          .where(and(eq(schema.serverVar.serverId, scope.serverId), eq(schema.serverVar.organizationId, scope.organizationId)))
      : await db
          .select({ key: schema.sharedVar.key, value: schema.sharedVar.value })
          .from(schema.sharedVar)
          .where(
            "organizationId" in scope
              ? eq(schema.sharedVar.organizationId, scope.organizationId)
              : "projectId" in scope
                ? eq(schema.sharedVar.projectId, scope.projectId)
                : eq(schema.sharedVar.environmentId, scope.environmentId),
          );
  const used = await hostStackSharedUse(scope, Object.fromEntries(stored.map((v) => [v.key, decryptOrNull(v.value) ?? ""])), Object.fromEntries(data.map((v) => [v.key, v.value])));
  if (used.length) throw new UserError(`A compose file with host options uses ${used.slice(0, 3).join(", ")}, so only admins of the Root organization can change it.`);
}

/** hostStackReach with the stack's stored variables. */
export async function hostStackReachOf(s: Service, organizationId: string) {
  const [own, shared, server] = await Promise.all([
    db.select().from(schema.envVar).where(eq(schema.envVar.serviceId, s.id)),
    db
      .select()
      .from(schema.sharedVar)
      .where(or(eq(schema.sharedVar.environmentId, s.environmentId), eq(schema.sharedVar.projectId, s.projectId), eq(schema.sharedVar.organizationId, organizationId))),
    db
      .select()
      .from(schema.serverVar)
      .where(and(eq(schema.serverVar.serverId, s.serverId), eq(schema.serverVar.organizationId, organizationId))),
  ]);
  const maps = { environment: {} as Record<string, string>, project: {} as Record<string, string>, org: {} as Record<string, string>, server: {} as Record<string, string> };
  for (const v of shared) (v.environmentId ? maps.environment : v.projectId ? maps.project : maps.org)[v.key] = decryptOrNull(v.value) ?? "";
  for (const v of server) maps.server[v.key] = decryptOrNull(v.value) ?? "";
  return hostStackReach(s.compose?.content ?? "", Object.fromEntries(own.map((v) => [v.key, decryptOrNull(v.value) ?? ""])), maps);
}

/**
 * The references in `values` to another service's own variables (not the values Serve gives it).
 * Placing one hands that value to this service, so it needs the right to see secrets.
 */
export async function ownVariableRefs(service: Service, values: string[]): Promise<string[]> {
  // The deploy also reads the items of replica.pick(...) unescaped (\$\{{ becomes ${{): so does this.
  const texts = values.flatMap((v) => [v, ...[...v.matchAll(REPLICA_REF)].flatMap((m) => (m[2] !== undefined ? pickList(m[2]) : []))]);
  const refs = texts.flatMap((v) => [...v.matchAll(REF)].map((m) => m[1])).filter((r) => r.includes("."));
  if (!refs.length) return [];
  const [siblings, vars] = await Promise.all([
    db.select().from(schema.service).where(eq(schema.service.environmentId, service.environmentId)),
    db
      .select({ envVar: schema.envVar })
      .from(schema.envVar)
      .innerJoin(schema.service, eq(schema.envVar.serviceId, schema.service.id))
      .where(eq(schema.service.environmentId, service.environmentId))
      .then((rows) => rows.map((r) => r.envVar)),
  ]);
  const found: string[] = [];
  for (const ref of refs) {
    const dot = ref.indexOf(".");
    const name = ref.slice(0, dot).toLowerCase();
    const key = ref.slice(dot + 1);
    const s = siblings.find((x) => x.id !== service.id && [x.slug, x.name, referenceName(x.name)].some((n) => n.toLowerCase() === name));
    if (s && vars.some((v) => v.serviceId === s.id && v.key === key) && providedVars(s)[key] === undefined) found.push(ref);
  }
  return [...new Set(found)];
}

/**
 * For each value, the rows of other services' own variables its references reach right now, found
 * by the same names a deploy uses: what a value saved by someone allowed to see secrets is bound to
 * (envVar.borrows). A later rename, move or new variable reaches other rows, which stay empty.
 */
export async function referenceBindings(service: Service, values: string[]): Promise<string[][]> {
  const [siblings, rows] = await Promise.all([
    db.select().from(schema.service).where(eq(schema.service.environmentId, service.environmentId)),
    db
      .select({ envVar: schema.envVar })
      .from(schema.envVar)
      .innerJoin(schema.service, eq(schema.envVar.serviceId, schema.service.id))
      .where(eq(schema.service.environmentId, service.environmentId))
      .then((r) => r.map((x) => x.envVar)),
  ]);
  const previews = new Set(siblings.filter((s) => s.parentServiceId).map((s) => s.id));
  // The names a reference may use for a service, with the precedence resolveEnv gives them.
  const byName = new Map<string, string>();
  const count = new Map<string, number>();
  for (const s of siblings) count.set(referenceName(s.name), (count.get(referenceName(s.name)) ?? 0) + 1);
  const slugs = new Set(siblings.map((s) => s.slug.toLowerCase()));
  for (const s of siblings) {
    byName.set(s.slug.toLowerCase(), s.id);
    if ((count.get(referenceName(s.name)) ?? 0) > 1) continue;
    if (!slugs.has(s.name.toLowerCase())) byName.set(s.name.toLowerCase(), s.id);
    if (!byName.has(referenceName(s.name)) && !slugs.has(referenceName(s.name))) byName.set(referenceName(s.name), s.id);
  }
  for (const scope of ["shared", "environment", "project", "org", "team"]) byName.delete(scope);
  return values.map((value) => {
    const texts = [value, ...[...value.matchAll(REPLICA_REF)].flatMap((m) => (m[2] !== undefined ? pickList(m[2]) : []))];
    const ids = new Set<string>();
    for (const text of texts)
      for (const m of text.matchAll(REF)) {
        const ref = m[1];
        const dot = ref.indexOf(".");
        if (dot === -1) continue;
        const target = byName.get(ref.slice(0, dot).toLowerCase());
        // A pull request preview's rows take the parent's values on their own: never a target.
        if (!target || target === service.id || previews.has(target)) continue;
        const row = rows.find((r) => r.serviceId === target && r.key === ref.slice(dot + 1));
        if (row) ids.add(row.id);
      }
    return [...ids];
  });
}

/**
 * The rows a save of a service's variables writes. A row stays the same row (its id, which other
 * services' references are bound to) only when the same variable is saved again: a value moved in
 * from another name (`from`) is a new row. A value left as it was keeps its binding; one changed in
 * this save is bound to what its references reach now (`bindings`, by position) when the person
 * saving may see secrets, and to nothing otherwise. Turning "literal" off changes how a value is read.
 */
export function variableRows<V extends { key: string; value: string; literal?: boolean; from: string | null }>(
  stored: { id: string; key: string; value: string; literal: boolean; borrows: string[] }[],
  next: V[],
  seesSecrets: boolean,
  bindings: string[][],
): (V & { id?: string; borrows: string[] })[] {
  return next.map((v, i) => {
    const was = stored.find((s) => s.key === v.key);
    const sameRow = !!was && (v.from === null || v.from === v.key);
    const unchanged = sameRow && was.value === v.value && was.literal === (v.literal ?? false);
    return { ...v, id: sameRow ? was.id : undefined, borrows: unchanged ? was.borrows : seesSecrets && !v.literal ? (bindings[i] ?? []) : [] };
  });
}
