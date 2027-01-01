/**
 * Opens every page of the dashboard in a real browser, on an install that src/server/tests/whole.mts used before, and fails
 * when one is broken or empty. CHROME: the browser, when it is not at /usr/bin/chromium.
 *
 *   pnpm test:pages http://127.0.0.1:18000
 */
import { readFileSync } from "node:fs";
import { chromium, type Request } from "playwright-core";

const base = process.argv[2];
if (!base) throw new Error("Usage: pnpm test:pages <address>");
const browser = await chromium.launch({ executablePath: process.env.CHROME ?? "/usr/bin/chromium" });
const context = await browser.newContext();
const first = await context.newPage();
await first.goto(`${base}/login`);
await first.fill("input[type=email]", "ann@example.test");
await first.fill("input[type=password]", "correct horse battery");
const answer = first.waitForResponse((r) => r.url().includes("/api/auth/sign-in/"));
await first.keyboard.press("Enter");
if (!(await answer).ok()) throw new Error("The sign-in did not work: run src/server/tests/whole.mts first.");
await first.waitForTimeout(1500);
const get = async (path: string) => (await context.request.get(`${base}${path}`)).json();

/** What stands for the open parts of the addresses in routes.tsx. */
const shell = await get("/api/app/shell");
/** The project with the most kinds of services. */
const found = await Promise.all(
  (shell.projects as { id: string }[]).map(async ({ id }) => {
    const { environment } = await get(`/api/app/projects/${id}/view`);
    const { services } = (await get(`/api/projects/${id}/services?env=${environment.id}`)) as { services: { id: string; type: string }[] };
    return { id, services };
  }),
);
const { id: project, services } = found.sort((a, b) => b.services.length - a.services.length)[0];
const sections = [
  "general",
  "source",
  "build",
  "deploy",
  "health",
  "runtime",
  "resources",
  "networking",
  "compose",
  "storage",
  "database",
  "webhooks",
  "monitoring",
  "advanced",
  "danger",
];
const known: Record<string, string[]> = {
  projectId: [project],
  serviceId: services.map((s) => s.id),
  section: sections,
  serverId: ["local"],
  orgId: [shell.org.id],
  provider: ["discord", "email"],
};
const fill = (path: string): string[] => {
  const open = /:(\w+)/.exec(path);
  return open ? (known[open[1]] ?? []).flatMap((v) => fill(path.replace(open[0], v))) : [path];
};
const routes = readFileSync(new URL("../src/routes.tsx", import.meta.url), "utf8");
const paths = [...new Set([...routes.matchAll(/path: "(\/[^"*]*)"/g)].flatMap((m) => fill(m[1])))].filter((p) => p !== "/setup" && p !== "/login");

const problems = new Set<string>();
const open = [...paths];
await Promise.all(
  Array.from({ length: 6 }, async () => {
    // A context of its own: a browser opens six connections to a plain http address, and each tab keeps one.
    const own = await browser.newContext({ storageState: await context.storageState() });
    const page = await own.newPage();
    let at = "";
    /** Streams stay open; all else has to end. */
    const loading = new Set<Request>();
    page.on("request", (r) => ["fetch", "xhr", "script", "document"].includes(r.resourceType()) && loading.add(r));
    for (const end of ["requestfinished", "requestfailed"] as const) page.on(end as "requestfinished", (r) => loading.delete(r));
    page.on("pageerror", (e) => problems.add(`${at}: ${e.message.slice(0, 200)}`));
    page.on("response", (r) => r.status() >= 500 && problems.add(`${at}: ${r.status()} ${r.url().replace(base, "")}`));
    for (let next = open.shift(); next; next = open.shift()) {
      at = next;
      loading.clear();
      await page.goto(base + at);
      // The page is there once its data came and was drawn: the menu around it is there before.
      const isDrawn = () => page.evaluate(() => document.body.innerText.trim().length > 20 && !document.querySelector(".skeleton")).catch(() => false);
      const settled = async () => {
        for (let quiet = 0, i = 0; quiet < 3 && i < 200; i++) {
          quiet = loading.size || !(await isDrawn()) ? 0 : quiet + 1;
          await page.waitForTimeout(50);
        }
      };
      await settled();
      if (loading.size) problems.add(`${at}: still loads ${[...loading].map((r) => r.url().replace(base, "")).join(", ")}`);
      if (!(await isDrawn())) problems.add(`${at}: stays empty`);
      const text = await page.evaluate(() => document.body.innerText);
      for (const word of ["could not load", "Something went wrong", "undefined", "NaN", "[object Object]"]) if (text.includes(word)) problems.add(`${at}: shows "${word}"`);
    }
  }),
);
await browser.close();
console.log(`${paths.length} pages`);
if (problems.size) console.log([...problems].join("\n"));
process.exit(problems.size ? 1 : 0);
