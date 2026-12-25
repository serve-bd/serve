import { execFile } from "node:child_process";
import fs from "node:fs/promises";
import type { AddressInfo } from "node:net";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fakeDns } from "./fixtures/fake-dns.mjs";

vi.mock("@/server/db", () => ({ db: {}, schema: {} }));
vi.mock("@/server/cloudflare/oauth", () => ({ credentialToken: vi.fn() }));

const { plainDnsClient, relativeName } = await import("@/server/cloudflare/plain-dns");
const { DNS_HOOK } = await import("@/server/ssl/dns-hook");

let fake: ReturnType<typeof fakeDns>;
let base: string;
const start = async (options = {}) => {
  fake = fakeDns({ hetzner: ["example.com", "lame.net"], digitalocean: ["example.com"], ...options });
  await new Promise<void>((r) => fake.server.listen(0, "127.0.0.1", r));
  base = `http://127.0.0.1:${(fake.server.address() as AddressInfo).port}`;
  process.env.SERVE_HETZNER_API = `${base}/h`;
  process.env.SERVE_DIGITALOCEAN_API = `${base}/d`;
};
beforeEach(() => start());
afterEach(() => {
  fake.server.close();
  delete process.env.SERVE_HETZNER_API;
  delete process.env.SERVE_DIGITALOCEAN_API;
});

it("names a record inside its zone", () => {
  expect(relativeName("example.com", "example.com")).toBe("@");
  expect(relativeName("*.App.example.com", "example.com")).toBe("*.app");
  expect(() => relativeName("badexample.com", "example.com")).toThrow("is not in");
});

describe.each(["hetzner", "digitalocean"] as const)("%s", (provider) => {
  const records = (): string[] => fake[provider]();
  const addresses = () => records().filter((r) => / A /.test(r));
  const ready = async () => {
    const cf = plainDnsClient(provider, "good");
    return { cf, zone: (await cf.zoneFor("app.example.com"))! };
  };

  it("makes, moves and removes its own record, and leaves nothing behind", async () => {
    const { cf, zone } = await ready();
    for (const host of ["app.example.com", "example.com", "*.example.com"]) {
      const made = await cf.upsertARecord(zone.id, host, "192.0.2.1", true);
      expect(made).toMatchObject({ name: host, content: "192.0.2.1", proxied: false });
      const moved = await cf.upsertARecord(zone.id, host, "192.0.2.2", false);
      expect(await cf.dnsRecords(zone.id, { name: host, type: "A" })).toMatchObject([{ id: moved!.id, content: "192.0.2.2", comment: "Managed by Serve" }]);
      await cf.removeDnsRecord(zone.id, moved!.id);
      // Again: gone already is fine.
      await cf.removeDnsRecord(zone.id, moved!.id);
      expect(records()).toEqual([]);
    }
  });

  it("never takes over a record someone else made", async () => {
    const { cf, zone } = await ready();
    await cf.createDnsRecord(zone.id, { type: "A", name: "app.example.com", content: "192.0.2.9" });
    await expect(cf.upsertARecord(zone.id, "app.example.com", "192.0.2.1", false)).rejects.toThrow(/already has a A record \(192.0.2.9\)\. Remove it in (Hetzner|DigitalOcean)/);
    expect(await cf.upsertARecord(zone.id, "app.example.com", "192.0.2.9", false)).toBeNull();
    expect(addresses()).toHaveLength(1);
  });

  it("keeps one address per server and moves a user's record without claiming it", async () => {
    const { cf, zone } = await ready();
    await cf.setARecords(zone.id, "db.example.com", ["192.0.2.1", "192.0.2.2"], "db");
    await cf.setARecords(zone.id, "db.example.com", ["192.0.2.2", "192.0.2.3"], "db");
    expect((await cf.dnsRecords(zone.id, { name: "db.example.com", type: "A" })).map((r) => `${r.content} ${r.comment}`).sort()).toEqual(["192.0.2.2 db", "192.0.2.3 db"]);
    await cf.createDnsRecord(zone.id, { type: "A", name: "www.example.com", content: "192.0.2.1" });
    expect(await cf.moveARecords(zone.id, "www.example.com", "192.0.2.1", "192.0.2.5")).toEqual({ result: "moved", record: null });
    expect(await cf.dnsRecords(zone.id, { name: "www.example.com", type: "A" })).toMatchObject([{ content: "192.0.2.5", comment: null }]);
  });

  it("tells a token that can only read", async () => {
    const { cf, zone } = await ready();
    expect(await cf.canWrite(zone.id)).toBe(true);
    expect(await plainDnsClient(provider, "good-readonly").canWrite(zone.id)).toBe(false);
    await expect(plainDnsClient(provider, "bad").zones()).rejects.toThrow(/unable to authenticate/i);
    expect(records()).toEqual([]);
  });

  it("answers certbot's DNS check for a name and its wildcard together", async () => {
    const { cf, zone } = await ready();
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), "serve-hook-"));
    const [script, config] = [path.join(dir, "hook.py"), path.join(dir, "config")];
    await fs.writeFile(script, DNS_HOOK);
    await fs.writeFile(config, JSON.stringify({ provider, api: `${base}/${provider[0]}`, token: "good", zones: { "app.example.com": zone }, wait: 0 }));
    const hook = (action: string, value: string, left = "0") =>
      promisify(execFile)("python3", [script, action, config], {
        env: { ...process.env, CERTBOT_DOMAIN: "app.example.com", CERTBOT_VALIDATION: value, CERTBOT_REMAINING_CHALLENGES: left },
      });
    await cf.upsertARecord(zone.id, "app.example.com", "192.0.2.1", false);
    const before = records();
    await hook("auth", "one", "1");
    await hook("auth", "two");
    const challenge = await cf.dnsRecords(zone.id, { name: "_acme-challenge.app.example.com" });
    expect(challenge.map((r) => r.content.replaceAll('"', "")).sort()).toEqual(["one", "two"]);
    await hook("cleanup", "one");
    await hook("cleanup", "two");
    expect(records()).toEqual(before);
    await fs.writeFile(config, JSON.stringify({ provider, api: `${base}/${provider[0]}`, token: "bad", zones: { "app.example.com": zone }, wait: 0 }));
    await expect(hook("auth", "one")).rejects.toThrow("DNS provider answered 401");
    await fs.rm(dir, { recursive: true });
  });
});

it("shows a Hetzner zone whose nameservers are not set as pending", async () => {
  expect((await plainDnsClient("hetzner", "good").zones()).map((z) => `${z.name} ${z.status}`)).toEqual(["example.com active", "lame.net pending"]);
});
