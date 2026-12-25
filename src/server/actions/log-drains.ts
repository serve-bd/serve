"use server";

import { and, eq, inArray } from "drizzle-orm";
import { z } from "zod";
import { act, UserError } from "@/server/action";
import { publicLookup } from "@/server/net/public-fetch";
import { type OrgContext, requirePermission } from "@/server/auth";
import { db, schema } from "@/server/db";
import { decryptOrNull, encrypt } from "@/server/crypto";
import { newId } from "@/server/id";
import { logActivity } from "@/server/activity";
import { hostIsPrivate, publicAddress } from "@/server/net/public-host";
import { AWS_REGION, cloudwatchUrl, LOG_GROUP, signingRegion } from "@/lib/cloudwatch";
import { sampleLine, syslogTarget } from "@/server/log-drains/config";

/** CloudWatch is picked by its region: "eu-west-1" is stored as that region's address. */
const withAddress = (input: unknown) => {
  const d = input as { kind?: unknown; url?: unknown } | null;
  const region = d?.kind === "cloudwatch" && typeof d.url === "string" ? d.url.trim().toLowerCase() : "";
  return AWS_REGION.test(region) ? { ...d, url: cloudwatchUrl(region) } : input;
};

const drainFields = z
  .object({
    name: z.string().trim().min(1, "Enter a name.").max(80),
    kind: z.enum(["http", "loki", "elasticsearch", "splunk", "syslog", "cloudwatch"]),
    url: z.string().trim().url("Enter a URL like https://logs.example.com/ingest, or a region like eu-west-1 for CloudWatch."),
    /** Empty keeps the stored value when editing. */
    headerName: z
      .string()
      .trim()
      .max(100)
      .regex(/^[A-Za-z0-9-]*$/, "Use letters, digits and dashes in the header name."),
    headerValue: z.string().max(4000),
    username: z.string().trim().max(200),
    password: z.string().max(4000),
    projectIds: z.array(z.string().max(64)).max(200),
    serviceIds: z.array(z.string().max(64)).max(1000).default([]),
    index: z.string().trim(),
    sourcetype: z.string().trim().max(100),
    insecure: z.boolean().default(false),
  })
  // Syslog takes tcp://, tls:// or udp:// with a port; the others http or https.
  .refine((d) => (d.kind === "syslog" ? !!syslogTarget(d.url) : /^https?:\/\//.test(d.url)), {
    path: ["url"],
    message: "Use tcp://, tls:// or udp:// with a port for syslog, and an http or https URL for the others.",
  })
  .superRefine((d, c) => {
    const issue = (message: string) => c.addIssue({ code: "custom", path: ["index"], message });
    if (d.kind === "cloudwatch") {
      if (d.index && !LOG_GROUP.test(d.index)) issue("Use letters, digits and . _ - / # in the log group.");
      if (!d.username) c.addIssue({ code: "custom", path: ["username"], message: "Enter the access key ID." });
    } else if (!/^[a-z0-9_.-]{0,100}$/.test(d.index)) issue("Use up to 100 lowercase letters, digits, dots, dashes and underscores in the index.");
  });
const drainSchema = z.preprocess(withAddress, drainFields);
type DrainInput = z.input<typeof drainFields>;

type Secrets = { header?: { name: string; value: string }; username?: string; password?: string };

/**
 * Log drains cover the whole organization (any project's logs or events can go to them): members
 * limited to some projects cannot change them, as with tags.
 */
async function requireOrgWide() {
  const ctx = await requirePermission("integrations.manage");
  if (ctx.projectIds) throw new UserError("Log drains cover every project: only members with access to all projects manage them.");
  return ctx;
}

async function assertTarget(ctx: OrgContext, url: string) {
  // Logs and the test line go to this address: only the Root organization may point inside the network.
  if (!ctx.isRoot && (await hostIsPrivate(url))) throw new UserError("That address is on a private network or does not resolve.");
}

/** The organization's own services among these ids; none: null. */
async function knownServices(organizationId: string, ids: string[]) {
  if (!ids.length) return null;
  const rows = await db
    .select({ id: schema.service.id })
    .from(schema.service)
    .innerJoin(schema.project, eq(schema.service.projectId, schema.project.id))
    .where(and(eq(schema.project.organizationId, organizationId), inArray(schema.service.id, ids)));
  return rows.length ? rows.map((r) => r.id) : null;
}

async function knownProjects(organizationId: string, ids: string[]) {
  if (!ids.length) return null;
  const rows = await db
    .select({ id: schema.project.id })
    .from(schema.project)
    .where(and(eq(schema.project.organizationId, organizationId), inArray(schema.project.id, ids)));
  return rows.length ? rows.map((r) => r.id) : null;
}

/** The secrets to store: typed values, or the stored ones where a field was left empty. */
function mergeSecrets(data: z.infer<typeof drainFields>, stored: Secrets): Secrets {
  if (data.kind === "cloudwatch") {
    // A secret belongs to its key ID: with another ID, the stored one is not it.
    const password = data.password || (stored.username === data.username ? stored.password : "");
    if (!password) throw new UserError("Enter the secret access key.");
    return { username: data.username, password };
  }
  if (data.kind === "loki" || data.kind === "elasticsearch") return { username: data.username || stored.username, password: data.password || stored.password };
  if (data.kind === "splunk") return { password: data.password || stored.password };
  if (data.kind === "syslog") return {};
  if (!data.headerName) return {};
  return { header: { name: data.headerName, value: data.headerValue || (stored.header?.name === data.headerName ? stored.header.value : "") } };
}

function optionsOf(data: z.infer<typeof drainFields>) {
  const options = {
    ...(data.kind === "elasticsearch" || data.kind === "splunk" || data.kind === "cloudwatch" ? { index: data.index || null } : {}),
    ...(data.kind === "splunk" ? { sourcetype: data.sourcetype || null } : {}),
    ...(data.insecure ? { insecure: true } : {}),
  };
  return Object.keys(options).length ? options : null;
}

/** Resync Vector on every server in the background: the drain works within a minute either way. */
function resync() {
  void import("@/server/log-drains/sync").then((m) => m.syncLogDrains()).catch(() => {});
}

export async function addLogDrain(input: DrainInput) {
  return act(async () => {
    const ctx = await requireOrgWide();
    const data = drainSchema.parse(input);
    await assertTarget(ctx, data.url);
    const id = newId();
    await db.insert(schema.logDrain).values({
      id,
      organizationId: ctx.org.id,
      name: data.name,
      kind: data.kind,
      url: data.url,
      secrets: encrypt(JSON.stringify(mergeSecrets(data, {}))),
      projectIds: await knownProjects(ctx.org.id, data.projectIds),
      serviceIds: await knownServices(ctx.org.id, data.serviceIds),
      options: optionsOf(data),
    });
    await logActivity({
      userId: ctx.user.id,
      organizationId: ctx.org.id,
      action: "log-drain.added",
      message: `Added the log drain ${data.name}`,
      targetType: "log-drain",
      targetId: id,
    });
    resync();
    return { id };
  });
}

async function getDrain(id: string, organizationId: string) {
  const [row] = await db
    .select()
    .from(schema.logDrain)
    .where(and(eq(schema.logDrain.id, id), eq(schema.logDrain.organizationId, organizationId)));
  if (!row) throw new UserError("Log drain not found.");
  return row;
}

export async function updateLogDrain(id: string, input: DrainInput) {
  return act(async () => {
    const ctx = await requireOrgWide();
    const row = await getDrain(id, ctx.org.id);
    const data = drainSchema.parse(input);
    await assertTarget(ctx, data.url);
    // Stored secrets only go to the address they were saved for.
    const stored: Secrets = data.url === row.url ? JSON.parse(decryptOrNull(row.secrets) ?? "{}") : {};
    await db
      .update(schema.logDrain)
      .set({
        name: data.name,
        kind: data.kind,
        url: data.url,
        secrets: encrypt(JSON.stringify(mergeSecrets(data, stored))),
        projectIds: await knownProjects(ctx.org.id, data.projectIds),
        serviceIds: await knownServices(ctx.org.id, data.serviceIds),
        options: optionsOf(data),
        updatedAt: new Date(),
      })
      .where(eq(schema.logDrain.id, id));
    resync();
    return null;
  });
}

export async function setLogDrainEnabled(id: string, enabled: boolean) {
  return act(async () => {
    const ctx = await requireOrgWide();
    await getDrain(id, ctx.org.id);
    await db.update(schema.logDrain).set({ enabled, updatedAt: new Date() }).where(eq(schema.logDrain.id, id));
    resync();
    return null;
  });
}

/**
 * From a service's settings: send its logs to a drain, or stop. A drain that covers the service's
 * whole project already sends them: that is changed on the drain itself.
 */
export async function setServiceLogDrain(drainId: string, serviceId: string, on: boolean) {
  return act(async () => {
    const ctx = await requireOrgWide();
    const row = await getDrain(drainId, ctx.org.id);
    const { serviceInOrg } = await import("@/server/services/access");
    const { service } = await serviceInOrg(serviceId, ctx.org.id);
    const projects = row.projectIds ?? [];
    const services = row.serviceIds ?? [];
    if (projects.includes(service.projectId)) throw new UserError(`${row.name} sends the logs of this whole project. Change it in Integrations → Log drains.`);
    const next = on ? [...new Set([...services, serviceId])] : services.filter((id) => id !== serviceId);
    await db
      .update(schema.logDrain)
      .set({ serviceIds: next.length ? next : null, updatedAt: new Date() })
      .where(eq(schema.logDrain.id, drainId));
    resync();
    return null;
  });
}

export async function deleteLogDrain(id: string) {
  return act(async () => {
    const ctx = await requireOrgWide();
    const row = await getDrain(id, ctx.org.id);
    await db.delete(schema.logDrain).where(eq(schema.logDrain.id, id));
    await logActivity({
      userId: ctx.user.id,
      organizationId: ctx.org.id,
      action: "log-drain.removed",
      message: `Removed the log drain ${row.name}`,
      targetType: "log-drain",
      targetId: id,
    });
    resync();
    return null;
  });
}

/** Send one sample line from the dashboard, the way Vector sends them, and report the answer. */
export async function testLogDrain(id: string) {
  return act(async () => {
    const ctx = await requireOrgWide();
    const row = await getDrain(id, ctx.org.id);
    await assertTarget(ctx, row.url);
    const secrets: Secrets = JSON.parse(decryptOrNull(row.secrets) ?? "{}");
    const line = sampleLine(ctx.org.id);
    if (row.kind === "syslog") {
      await sendSyslogTest(row.url, line, !!row.options?.insecure, !ctx.isRoot);
      return null;
    }
    if (row.kind === "cloudwatch") {
      await sendCloudwatchTest(row.url, row.options?.index || "serve", secrets, line, !!row.options?.insecure, !ctx.isRoot);
      return null;
    }
    let url = row.url;
    const headers: Record<string, string> = { "content-type": "application/json" };
    let body: string;
    const basic = () => {
      if (secrets.username || secrets.password) headers.authorization = `Basic ${Buffer.from(`${secrets.username ?? ""}:${secrets.password ?? ""}`).toString("base64")}`;
    };
    if (row.kind === "loki") {
      url = `${row.url.replace(/\/loki\/api\/v1\/push\/?$/, "").replace(/\/$/, "")}/loki/api/v1/push`;
      basic();
      body = JSON.stringify({
        streams: [
          {
            stream: { project: line.project, environment: line.environment, service: line.service, stream: line.stream, server: line.server },
            values: [[`${Date.now()}000000`, JSON.stringify(line)]],
          },
        ],
      });
    } else if (row.kind === "elasticsearch") {
      const day = new Date().toISOString().slice(0, 10).replace(/-/g, ".");
      url = `${row.url.replace(/\/$/, "")}/_bulk`;
      headers["content-type"] = "application/x-ndjson";
      basic();
      body = `${JSON.stringify({ create: { _index: `${row.options?.index || "serve-logs"}-${day}` } })}\n${JSON.stringify({ ...line, "@timestamp": line.timestamp })}\n`;
    } else if (row.kind === "splunk") {
      url = `${row.url.replace(/\/services\/collector.*$/, "").replace(/\/$/, "")}/services/collector/event`;
      headers.authorization = `Splunk ${secrets.password ?? ""}`;
      body = JSON.stringify({ event: line, sourcetype: row.options?.sourcetype || "serve", host: line.server, ...(row.options?.index ? { index: row.options.index } : {}) });
    } else {
      if (secrets.header?.name) headers[secrets.header.name] = secrets.header.value;
      body = JSON.stringify([line]);
    }
    let res: { status: number; text: string };
    try {
      res = await post(url, headers, body, !!row.options?.insecure, !ctx.isRoot);
    } catch (error) {
      throw new UserError(`Could not reach ${new URL(url).host}: ${(error as Error).message}`);
    }
    const text = res.text.slice(0, 300);
    if (res.status < 200 || res.status >= 300) throw new UserError(`${new URL(url).host} answered ${res.status}${text ? `: ${text}` : ""}`);
    // A bulk request answers 200 even when every line was refused.
    if (row.kind === "elasticsearch" && /"errors"\s*:\s*true/.test(text)) throw new UserError(`Elasticsearch refused the line: ${text}`);
    return null;
  });
}

/**
 * One RFC 5424 line over TCP, TLS or UDP, the way Vector sends them. `publicOnly`: the address
 * connected to is checked, not only the one resolved earlier (a name could change in between).
 */
async function sendSyslogTest(url: string, line: ReturnType<typeof sampleLine>, insecure: boolean, publicOnly: boolean) {
  const target = syslogTarget(url);
  if (!target) throw new UserError("Use tcp://, tls:// or udp:// with a port.");
  const text = `<14>1 ${line.timestamp} ${line.server} ${line.service} - - - ${line.message}\n`;
  const fail = (error: Error) => new UserError(`Could not reach ${target.host}:${target.port}: ${error.message}`);
  if (target.mode === "udp") {
    const dgram = await import("node:dgram");
    const address = publicOnly ? await publicAddress(target.host) : target.host;
    if (!address) throw new UserError(`${target.host} is on a private network or does not resolve.`);
    const socket = dgram.createSocket(address.includes(":") ? "udp6" : "udp4");
    await new Promise<void>((resolve, reject) => socket.send(text, target.port, address, (error) => (error ? reject(fail(error)) : resolve()))).finally(() => socket.close());
    return;
  }
  const net = await import("node:net");
  const tls = await import("node:tls");
  await new Promise<void>((resolve, reject) => {
    const socket = target.tls
      ? tls.connect({ host: target.host, port: target.port, servername: target.host, rejectUnauthorized: !insecure, ...(publicOnly ? { lookup: publicLookup } : {}) })
      : net.connect({ host: target.host, port: target.port, ...(publicOnly ? { lookup: publicLookup } : {}) });
    const timer = setTimeout(() => {
      socket.destroy();
      reject(new UserError(`${target.host}:${target.port} did not answer in time.`));
    }, 10_000);
    socket.once(target.tls ? "secureConnect" : "connect", () =>
      socket.end(text, () => {
        clearTimeout(timer);
        resolve();
      }),
    );
    socket.once("error", (error) => {
      clearTimeout(timer);
      reject(fail(error));
    });
  });
}

/** One line in the log group, made first when it is missing, as Vector does. */
async function sendCloudwatchTest(url: string, group: string, secrets: Secrets, line: ReturnType<typeof sampleLine>, insecure: boolean, publicOnly: boolean) {
  const { signV4 } = await import("@/server/secrets/providers");
  const target = new URL(url);
  const names = { logGroupName: group, logStreamName: line.service };
  /** Null when it worked, else the error AWS names and why. */
  const call = async (action: string, payload: unknown): Promise<{ type: string; message: string } | null> => {
    const body = JSON.stringify(payload);
    const { host: _host, ...headers } = signV4({
      method: "POST",
      host: target.host,
      path: "/",
      headers: { "content-type": "application/x-amz-json-1.1", "x-amz-target": `Logs_20140328.${action}` },
      body,
      region: signingRegion(url),
      service: "logs",
      accessKeyId: secrets.username ?? "",
      secretAccessKey: secrets.password ?? "",
      amzDate: new Date().toISOString().replace(/[:-]|\.\d{3}/g, ""),
    });
    let res: { status: number; text: string };
    try {
      res = await post(`${target.origin}/`, headers, body, insecure, publicOnly);
    } catch (error) {
      throw new UserError(`Could not reach ${target.host}: ${(error as Error).message}`);
    }
    let answer: { __type?: string; message?: string; Message?: string; rejectedLogEventsInfo?: unknown } = {};
    try {
      answer = JSON.parse(res.text || "{}");
    } catch {
      // Not from CloudWatch: the status says it.
    }
    if (res.status >= 200 && res.status < 300) return answer.rejectedLogEventsInfo ? { type: "Rejected", message: "The line was refused. Check the clock of this server." } : null;
    return { type: answer.__type?.split("#").pop() ?? "", message: answer.message ?? answer.Message ?? `${target.host} answered ${res.status}` };
  };
  let denied: string | null = null;
  for (const [action, payload] of [
    ["CreateLogGroup", { logGroupName: group }],
    ["CreateLogStream", names],
  ] as const) {
    const error = await call(action, payload);
    if (error && error.type !== "ResourceAlreadyExistsException") denied ??= error.message;
  }
  const error = await call("PutLogEvents", { ...names, logEvents: [{ timestamp: Date.now(), message: JSON.stringify(line) }] });
  // A key that may only write is fine when the group exists. When it does not, not being able to make it is the reason.
  if (error) throw new UserError(`CloudWatch: ${error.type === "ResourceNotFoundException" && denied ? denied : error.message}`);
}

/** One POST, the way Vector sends it: with `insecure`, a self-signed certificate is accepted. `publicOnly`: as for syslog. */
async function post(url: string, headers: Record<string, string>, body: string, insecure: boolean, publicOnly: boolean): Promise<{ status: number; text: string }> {
  const target = new URL(url);
  const lib = target.protocol === "https:" ? await import("node:https") : await import("node:http");
  return new Promise((resolve, reject) => {
    const req = lib.request(
      target,
      {
        method: "POST",
        headers: { ...headers, "content-length": Buffer.byteLength(body) },
        timeout: 10_000,
        ...(insecure ? { rejectUnauthorized: false } : {}),
        ...(publicOnly ? { lookup: publicLookup } : {}),
      },
      (res) => {
        let text = "";
        res.setEncoding("utf8");
        res.on("data", (chunk: string) => {
          if (text.length < 2000) text += chunk;
        });
        res.on("end", () => resolve({ status: res.statusCode ?? 0, text }));
      },
    );
    req.on("timeout", () => req.destroy(new Error("no answer in 10 seconds")));
    req.on("error", reject);
    req.end(body);
  });
}
