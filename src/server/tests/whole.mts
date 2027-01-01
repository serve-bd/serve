/**
 * Uses a fresh install like a person does, over HTTP: the first account, apps, a database with a backup, a stack, a task, a
 * domain and the CLI's token. See "Test" in src/server/README.md.
 *
 *   npx tsx src/server/tests/whole.mts http://127.0.0.1:18000 http://127.0.0.1:18080
 *
 * Each answer is held next to the type the dashboard has for it (web/scripts/answers.ts).
 */
import { actions, check, pageOf, pages, problems } from "../../../web/scripts/answers.ts";

const [BASE, SITES, ONLY] = process.argv.slice(2);
if (!BASE || !SITES) throw new Error("Usage: whole.mts <dashboard> <proxy>");
const PASSWORD = "correct horse battery";
let cookie = "";
let failed = 0;

const jar = new Map<string, string>();
const http = async (path: string, init: RequestInit = {}) => {
  const res = await fetch(`${BASE}${path}`, { redirect: "manual", signal: AbortSignal.timeout(60_000), ...init, headers: { cookie, origin: BASE, ...init.headers } });
  for (const c of res.headers.getSetCookie()) jar.set(c.split("=")[0], c.split(";")[0]);
  cookie = [...jar.values()].join("; ");
  return res;
};
// biome-ignore lint/suspicious/noExplicitAny: answers of many shapes
type Any = any;
/** What the dashboard expects and did not get: each once, with the address. */
const misfits = new Map<string, string>();
const seen = new Set<string>();
const note = (what: string, found: string[] = []) => {
  for (const f of found) misfits.set(`${what}: ${f.replace(/ is .*?, and /, ", ")}`, `${what}: ${f}`);
};
const json = async (path: string): Promise<Any> => {
  const res = await http(path);
  const body = await res.json();
  if (res.ok) {
    const page = pageOf(path);
    if (page) seen.add(page.address);
    note(page?.address ?? path, check(path, body));
  }
  return body;
};
const act = async (name: string, ...args: unknown[]): Promise<Any> => {
  const res = await http(`/api/app/actions/${name}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(args) });
  const body = (await res.json()) as Any;
  if (!body.result?.ok) throw new Error(`${name}: ${JSON.stringify(body).slice(0, 500)}`);
  const shape = actions.get(name);
  if (shape) note(name, problems(shape, body.result.data));
  return body.result.data;
};
const step = async (what: string, run: () => Promise<unknown>) => {
  if (ONLY && !new RegExp(ONLY).test(what) && !what.startsWith("*")) return;
  const at = Date.now();
  try {
    const said = await run();
    console.log(`ok    ${what} (${((Date.now() - at) / 1000).toFixed(1)}s)${typeof said === "string" ? `: ${said}` : ""}`);
  } catch (e) {
    failed++;
    console.log(`FAIL  ${what}: ${(e as Error).message}`);
  }
};
const until = async <T,>(what: string, get: () => Promise<T | false | null | undefined>, seconds = 240): Promise<T> => {
  for (const end = Date.now() + seconds * 1000; Date.now() < end; await new Promise((r) => setTimeout(r, 1000))) {
    const v = await get().catch(() => null);
    if (v) return v;
  }
  throw new Error(`${what}: not within ${seconds}s`);
};
const is = (ok: unknown, what: string) => {
  if (!ok) throw new Error(what);
};
const api = async (method: string, path: string, body?: unknown): Promise<Any> => {
  const res = await fetch(`${BASE}/api/v1${path}`, {
    method,
    headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  if (!res.ok) throw new Error(`${method} ${path}: ${res.status} ${text.slice(0, 300)}`);
  return JSON.parse(text);
};
/** The newest deployment of a service, when it has ended well. */
const deployed = (id: string, seconds?: number) =>
  until(
    `the deployment of ${id}`,
    async () => {
      const [d] = (await api("GET", `/services/${id}/deployments`)).deployments;
      if (d?.status === "failed") {
        const { logs } = await api("GET", `/deployments/${d.id}/logs`);
        console.log(logs.split("\n").slice(-15).join("\n"));
        throw Object.assign(new Error("failed"), { over: true });
      }
      return d?.status === "success" && d;
    },
    seconds,
  );
const site = (host: string, path = "/") => fetchSite(host, path);
const fetchSite = async (host: string, path: string) => {
  const { request } = await import("node:http");
  const url = new URL(path, SITES);
  return new Promise<{ status: number; text: string }>((ok, no) => {
    const r = request(url, { headers: { host }, timeout: 8000 }, (res) => {
      let text = "";
      res.on("data", (c) => (text += c)).on("end", () => ok({ status: res.statusCode ?? 0, text }));
    });
    r.on("error", no)
      .on("timeout", () => r.destroy(new Error("no answer")))
      .end();
  });
};

const own = Date.now().toString(36);
let token = "";
let project = "";
let environment = "";
const ids: Record<string, string> = {};

await step("* the first account", async () => {
  const first = await http("/");
  is(first.status === 307 && first.headers.get("location")?.startsWith("/login"), `/ answered ${first.status}`);
  const setup = await http("/api/app/public/setup");
  if (setup.ok) await act("auth/setupInstance", { name: "Ann", email: "ann@example.test", password: PASSWORD });
  else {
    const res = await http("/api/auth/sign-in/email", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ email: "ann@example.test", password: PASSWORD }),
    });
    is(res.ok, `sign-in ${res.status}`);
  }
  is((await json("/api/app/me")).email || (await json("/api/app/me")).user, "nobody is signed in");
  if ((await http("/api/app/shell")).status === 409) await act("server/finishOnboarding");
  const page = await http("/projects");
  is(page.ok && (await page.text()).includes('id="root"'), `/projects answered ${page.status}`);
  is((await http("/nothing/here")).status === 404, "an unknown page is not 404");
});
await step("* a token and a project", async () => {
  const made = await act("org/createApiToken", { name: "test", scopes: ["admin"], projectIds: null, expiresInDays: null });
  token = made.token;
  ({ id: project } = await act("projects/createProject", { name: `Shop ${Date.now() % 10_000}` }));
  environment = (await api("GET", `/projects/${project}/environments`)).environments[0].id;
});
const app = async (name: string, source: object, more: object = {}) => {
  const made = await act("services/createAppService", { projectId: project, environmentId: environment, name, source, deploy: true, ...more });
  ids[name] = made.serviceId ?? made.id;
  return ids[name];
};
await step("an app from an image, with a domain", async () => {
  const id = await app("web", { type: "image", image: "traefik/whoami" }, { port: 80 });
  await deployed(id);
  await act("services/addDomain", id, { hostname: `web-${own}.example.test`, port: 80, https: false });
  const got = await until(
    "the site",
    async () => {
      const r = await site(`web-${own}.example.test`);
      return r.status === 200 && r.text.includes("Hostname:") && r;
    },
    60,
  );
  return got.text.split("\n")[0];
});
await step("environment variables and a second replica", async () => {
  const id = ids.web;
  await act("services/saveEnvVars", id, [{ key: "WHOAMI_NAME", value: "renamed", secret: false }], false);
  await api("PATCH", `/services/${id}`, { runtime: { replicas: 2 } }).catch(() => act("services/updateService", id, { runtime: { replicas: 2 } }));
  await act("services/deployService", id);
  await new Promise((r) => setTimeout(r, 2000));
  await deployed(id);
  await until("the new version", async () => (await site(`web-${own}.example.test`)).text.includes("Name: renamed"), 60);
  const names = new Set<string>();
  for (let i = 0; i < 12; i++) names.add(/Hostname: (\S+)/.exec((await site(`web-${own}.example.test`)).text)?.[1] ?? "");
  is(names.size === 2, `${names.size} replicas answered`);
});
await step("an app from git, built with its Dockerfile", async () => {
  const id = await app("git", { type: "git", repository: "https://github.com/traefik/whoami", branch: "master" }, { build: { builder: "dockerfile" }, port: 80 });
  await deployed(id, 400);
});
await step("an app from a typed Dockerfile", async () => {
  const id = await app(
    "typed",
    { type: "dockerfile", content: 'FROM alpine:3.22\nRUN echo built > /x\nCMD ["sh","-c","while :; do cat /x | nc -l -p 9000; done"]' },
    { port: 9000 },
  );
  await deployed(id);
  const said = await api("POST", `/services/${id}/exec`, { command: "cat /x", json: true });
  is(said.output.trim() === "built", JSON.stringify(said));
});
await step("stop, start and restart", async () => {
  const status = async () => (await api("GET", `/services/${ids.web}`)).service.status;
  for (const [what, want] of [
    ["stop", "stopped"],
    ["start", "running"],
    ["restart", "running"],
  ]) {
    await act("services/serviceControl", ids.web, what);
    await new Promise((r) => setTimeout(r, 1500));
    await until(what, async () => (await status()) === want, 60);
  }
  await until("the site after it", async () => (await site(`web-${own}.example.test`)).status === 200, 60);
});
await step("going back to the version before", async () => {
  const all = (await api("GET", `/services/${ids.web}/deployments`)).deployments;
  const first = all.at(-1);
  await act("services/rollbackTo", first.id);
  await new Promise((r) => setTimeout(r, 2000));
  await deployed(ids.web);
});
await step("a database, its backup and restore", async () => {
  const made = await act("services/createDatabaseService", { projectId: project, environmentId: environment, name: "db", engine: "postgres", deploy: true });
  const id = (ids.db = made.serviceId ?? made.id);
  await deployed(id);
  const run = async (query: string) => api("POST", `/services/${id}/exec`, { command: `psql -U "$POSTGRES_USER" -d "$POSTGRES_DB" -Atc "${query}"`, json: true });
  await until("it answers", async () => (await run("select 1")).exitCode === 0, 60);
  is((await run("create table t (n int); insert into t values (1), (2)")).exitCode === 0, "no table");
  await act("services/createBackup", id);
  const backup = await until(
    "the backup",
    async () => {
      const [b] = (await api("GET", `/services/${id}/backups`)).backups;
      if (b?.status === "failed") throw new Error(b.error);
      return b?.status === "success" && b;
    },
    120,
  );
  await run("drop table t");
  await api("POST", `/backups/${backup.id}/restore`, {});
  await until(
    "the restore",
    async () => {
      const b = (await api("GET", `/services/${id}/backups`)).backups.find((b: Any) => b.id === backup.id);
      return b.restoreStatus === "success";
    },
    120,
  );
  is((await run("select sum(n) from t")).output.trim() === "3", "the data is not back");
  await act("services/testBackup", backup.id);
  await until("the test of the backup", async () => (await api("GET", `/services/${id}/backups`)).backups.find((b: Any) => b.id === backup.id).verifyStatus === "passed", 180);
});
await step("an app that uses the database", async () => {
  const id = ids.typed;
  await act("services/saveEnvVars", id, [{ key: "URL", value: "${{db.DATABASE_URL}}", secret: false }], false);
  await act("services/deployService", id);
  await new Promise((r) => setTimeout(r, 2000));
  await deployed(id);
  const said = await api("POST", `/services/${id}/exec`, { command: 'h=$(echo $URL | sed "s/.*@//; s/:.*//"); nc -z -w 3 $h 5432 && echo reached', json: true });
  is(said.output.includes("reached"), JSON.stringify(said));
});
await step("a stack", async () => {
  const content = "services:\n  front:\n    image: nginx:alpine\n    depends_on: [cache]\n  cache:\n    image: redis:8-alpine\n    volumes: [data:/data]\nvolumes:\n  data:\n";
  const made = await act("services/createComposeService", { projectId: project, environmentId: environment, name: "stack", mode: "inline", content, deploy: true });
  const id = (ids.stack = made.serviceId ?? made.id);
  await deployed(id);
  await act("services/addDomain", id, { hostname: `stack-${own}.example.test`, port: 80, composeService: "front", https: false });
  await until("its site", async () => (await site(`stack-${own}.example.test`)).text.includes("nginx"), 60);
});
await step("a scheduled task", async () => {
  const { id } = await act("tasks/saveTask", ids.typed, { name: "Say", schedule: "* * * * *", command: "echo said", enabled: true, timeoutSeconds: 60 }, null).catch(
    async () => (await api("POST", `/services/${ids.typed}/tasks`, { name: "Say", schedule: "* * * * *", command: "echo said" })).task ?? {},
  );
  const runs = async () => {
    const all = (await api("GET", `/services/${ids.typed}/tasks`)).tasks;
    return all[0]?.lastStatus === "success";
  };
  await until("the clock to start it", runs, 90);
  return String(id ?? "");
});
// With SERVER=root@<host> SERVER_KEY=<file of a private key> HERE=<address of this install for the other server>.
const other = process.env.SERVER?.split("@");
if (other) {
  let far = "";
  await step("another server", async () => {
    const { readFileSync } = await import("node:fs");
    const key = await act("servers/createPrivateKey", { name: `key ${own}`, privateKey: readFileSync(process.env.SERVER_KEY ?? "", "utf8") });
    ({ id: far } = await act("servers/createServer", { host: other[1], port: 22, name: `far ${own}`, username: other[0], privateKeyId: key.id }));
    await act("servers/validateServer", far, { installDocker: true });
    await until("it to be ready", async () => {
      const text = JSON.stringify(await json("/api/app/servers"));
      if (/"status":"(error|failed|unreachable)"/.test(text)) throw new Error(text.slice(0, 500));
      return (text.match(/"status":"ready"/g)?.length ?? 0) >= 2;
    });
    await act("servers/updateServer", far, { metricsEnabled: true });
    await until("its metrics", async () => JSON.stringify(await json(`/api/servers/${far}/metrics?hours=1`)).includes('"cpu":'), 150);
  });
  const sshSite = (host: string) => `curl -s -m 5 -H 'host: ${host}' http://127.0.0.1/ || wget -qO- -T 5 --header 'host: ${host}' http://127.0.0.1/ 2>&1 || true`;
  await step("an app there, seen through its proxy", async () => {
    const id = await app("far-web", { type: "image", image: "traefik/whoami" }, { port: 80, serverId: far });
    await deployed(id);
    await act("services/addDomain", id, { hostname: `far-${own}.example.test`, port: 80, https: false });
    const res = await until(
      "the site",
      async () => {
        const { execFileSync } = await import("node:child_process");
        const text = execFileSync("ssh", [
          "-i",
          process.env.SERVER_KEY ?? "",
          "-o",
          "StrictHostKeyChecking=no",
          "-o",
          "UserKnownHostsFile=/dev/null",
          "-o",
          "LogLevel=ERROR",
          process.env.SERVER ?? "",
          sshSite(`far-${own}.example.test`),
        ]).toString();
        return text.includes("Hostname:") && text;
      },
      60,
    );
    return res.split("\n")[0];
  });
  await step("a private network between the two", async () => {
    const net = await act("mesh/createNetwork", `net ${own}`);
    // The networks count only when it joins: an install that was used before is in another one.
    await act("mesh/saveMesh", "local", { enabled: false });
    await act("mesh/saveMesh", "local", { enabled: true, endpoint: process.env.HERE, networks: [net.id] });
    await act("mesh/saveMesh", far, { enabled: true, endpoint: other[1], networks: [net.id] });
    // From the app here to the one there, by its private name.
    const { service } = await api("GET", `/services/${ids["far-web"]}`);
    const name = service.hostname || service.slug;
    // Only names that its variables use get a way there.
    await act("services/saveEnvVars", ids.typed, [{ key: "FAR", value: `http://${name}`, secret: false }], false);
    await act("services/deployService", ids.typed);
    await new Promise((r) => setTimeout(r, 2000));
    await deployed(ids.typed);
    await until(
      "the name there to answer here",
      async () => {
        const said = await api("POST", `/services/${ids.typed}/exec`, { command: "wget -qO- -T 3 $FAR", json: true });
        return said.output.includes("Hostname:");
      },
      180,
    );
  });
  await step("a database that moves there", async () => {
    const made = await act("services/createDatabaseService", {
      projectId: project,
      environmentId: environment,
      name: "moving",
      engine: "redis",
      password: "moving-pass-1",
      deploy: true,
    });
    const id = made.serviceId ?? made.id;
    await deployed(id);
    const run = (c: string) => api("POST", `/services/${id}/exec`, { command: `redis-cli -a moving-pass-1 --no-auth-warning ${c}`, json: true });
    await until("it answers", async () => (await run("set a 42")).output.includes("OK"), 60).catch(async (e) => {
      throw new Error(`${e.message} ${JSON.stringify(await run("ping"))}`);
    });
    await act("services/moveService", id, far, { force: true });
    await new Promise((r) => setTimeout(r, 2000));
    await deployed(id, 120);
    // Serve says it before: the data stays on the old server.
    await until("it answers there", async () => (await run("get a")).output.trim() === "", 60);
  });
  await step("removing that server", async () => {
    await act("servers/deleteServer", far, { services: "stop", removeData: true, removeProxy: true, password: PASSWORD });
    await until("it to be gone", async () => !JSON.stringify(await json("/api/app/servers")).includes(far), 120);
  });
}
await step("what the worker keeps", async () => {
  const jobs = await json("/api/app/settings/jobs");
  const text = JSON.stringify(jobs);
  is(text.includes("heartbeat"), "no rounds are noted");
  const bad = (jobs.schedulers ?? []).filter((s: Any) => s.lastError).map((s: Any) => `${s.name}: ${s.lastError}`);
  is(!bad.length, bad.join("; "));
  await until("requests are counted", async () => (await json(`/api/services/${ids.web}/requests?hours=1`)).totals?.requests > 0, 90);
  await until("metrics are kept", async () => JSON.stringify(await json(`/api/metrics?scope=${ids.web}&hours=1`)).includes('"cpu":'), 90);
});
await step("every page of the dashboard gets what it expects", async () => {
  const { deployments } = await api("GET", `/services/${ids.web}/deployments`);
  const org = (await json("/api/app/shell")).org.id;
  const { id: status } = await act("status-pages/createStatusPage", { name: `Status ${own}` });
  const sections = ["general", "source", "build", "runtime", "healthcheck", "network", "database", "compose", "monitoring", "deploy", "backups", "danger"];
  /** What may stand for the open part of an address that follows a word. */
  const known: Record<string, string[]> = {
    projects: [project],
    servers: ["local"],
    server: ["local"],
    domains: [ids.web],
    storage: [ids.stack],
    services: [ids.web, ids.typed, ids.git, ids.db, ids.stack],
    deployments: [deployments[0].id],
    settings: sections,
    organizations: [org],
    "status-page": [status],
    "new-channel": ["discord", "email", "webhook"],
    invite: ["none"],
  };
  const fill = (address: string): string[] => {
    const at = address.indexOf("*");
    if (at < 0) return [address];
    return (known[address.slice(0, at).split("/").at(-2) ?? ""] ?? []).flatMap((v) => fill(address.slice(0, at) + v + address.slice(at + 1)));
  };
  const bad: string[] = [];
  const all = pages.flatMap((p) => fill(p.address));
  for (const path of all) {
    const res = await http(path);
    // 404: a part that this kind of service does not have. 409: the browser has to go elsewhere.
    if (res.status >= 500 || (res.status >= 400 && ![404, 409].includes(res.status) && !path.startsWith("/api/metrics") && path !== "/api/search"))
      bad.push(`${path} ${res.status} ${(await res.text()).slice(0, 100)}`);
    else if (res.ok) await json(path);
  }
  for (const path of [`/api/metrics?scope=${ids.web}&hours=1`, "/api/metrics?scope=server&hours=1", "/api/search?q=web", `/api/projects/${project}/services?env=${environment}`])
    await json(path);
  is(!bad.length, bad.join("; "));
  const not = pages.map((p) => p.address).filter((p) => !seen.has(p));
  return `${seen.size} of ${pages.length} addresses${not.length ? `; not seen: ${not.join(" ")}` : ""}`;
});
await step("a backup of Serve itself", async () => {
  await act("instance/startInstanceBackup");
  await until(
    "it ends",
    async () => {
      const all = (await json("/api/app/settings/backups")).backups ?? [];
      if (all[0]?.status === "failed") throw new Error(all[0].error);
      return all[0]?.status === "success";
    },
    120,
  );
});
await step("cleanup", async () => {
  await act("server/runCleanup", "local");
  await until("it ends", async () => JSON.stringify(await json("/api/app/servers/local/cleanup")).includes('"trigger":"manual"'), 120);
});
await step("removal", async () => {
  for (const name of ["stack", "typed", "git"]) if (ids[name]) await act("services/deleteService", ids[name], true, PASSWORD);
  await until(
    "the jobs",
    async () => {
      const text = JSON.stringify(await json("/api/app/settings/jobs"));
      return !text.includes('"status":"running"') && !text.includes('"status":"pending"');
    },
    120,
  );
  is((await site(`stack-${own}.example.test`).catch(() => ({ status: 0 }))).status !== 200, "the stack still answers");
});
if (misfits.size) {
  failed++;
  console.log(`FAIL  ${misfits.size} answers are not what the dashboard has a type for:\n      ${[...misfits.values()].join("\n      ")}`);
}
console.log(failed ? `${failed} failed` : "all good");
process.exit(failed ? 1 : 0);
