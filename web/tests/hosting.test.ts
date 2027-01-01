import { describe, expect, it } from "vitest";
import { bestCertificate, certificateCovers } from "@/lib/certificate-match";
import { relativeRecordName } from "@/lib/dns-name";
import { type EntryDomain, type EntryServer, entryPlan, entryProblem } from "@/lib/entry-plan";
import { splitImage } from "@/lib/image-name";

describe("certificates", () => {
  it("covers a name itself or one level of a wildcard", () => {
    expect(certificateCovers(["Example.com"], "example.com")).toBe(true);
    expect(certificateCovers(["*.example.com"], "a.example.com")).toBe(true);
    for (const host of ["example.com", "a.b.example.com", "aexample.com"]) expect(certificateCovers(["*.example.com"], host)).toBe(false);
  });

  it("prefers one that browsers trust, then the exact name, then the longest", () => {
    const make = (id: string, more: object) => ({ id, domains: ["*.a.test"], status: "active", expiresAt: "2030-01-01", ...more });
    const all = [
      make("origin", { domains: ["x.a.test"], provider: "cloudflare-origin" }),
      make("short", { expiresAt: "2029-01-01" }),
      make("long", {}),
      make("dead", { status: "expired", domains: ["x.a.test"] }),
    ];
    expect(bestCertificate("x.a.test", all)?.id).toBe("long");
    expect(bestCertificate("x.a.test", [...all, make("exact", { domains: ["x.a.test"], expiresAt: "2028-01-01" })])?.id).toBe("exact");
    expect(bestCertificate("b.test", all)).toBeUndefined();
  });
});

describe("another main server", () => {
  const server: EntryServer = { id: "b", name: "b", main: false, reachable: true, proxyKind: "nginx", proxyStopped: false, publicIp: "203.0.113.9", tunnels: [], deployed: true };
  const domain: EntryDomain = {
    id: "d",
    hostname: "a.test",
    generated: false,
    tunnelId: null,
    tunnelAccountId: null,
    cloudflareAccountId: null,
    cloudflareZoneId: null,
    managedRecord: false,
  };

  it("needs a way in", () => {
    expect(entryProblem(server)).toBeNull();
    expect(entryProblem({ ...server, proxyKind: "none" })).toContain("No proxy runs");
    expect(entryProblem({ ...server, publicIp: null })).toContain("no public IP");
    expect(entryProblem({ ...server, deployed: false })).toContain("Deploy it first");
  });

  it("says how each domain gets there", () => {
    const zone = { cloudflareAccountId: "cf", cloudflareZoneId: "z" };
    const plan = entryPlan(server, [domain, { ...domain, ...zone }, { ...domain, generated: true }, { ...domain, ...zone, tunnelId: "t", tunnelAccountId: "cf" }]);
    expect(plan.moves.map((m) => m.kind)).toEqual(["manual", "record", "rename", "untunnel"]);
    expect(plan.blockers).toEqual([]);
  });

  it("refuses when a domain would stop working", () => {
    const hidden = { ...server, publicIp: null, tunnels: [{ id: "t2", accountId: "cf" }] };
    const zone = { cloudflareAccountId: "cf", cloudflareZoneId: "z" };
    expect(entryPlan(hidden, [{ ...domain, ...zone }]).moves).toMatchObject([{ kind: "tunnel", tunnelId: "t2" }]);
    expect(entryPlan(hidden, [domain, { ...domain, ...zone, hostname: "*.a.test" }]).blockers).toHaveLength(2);
  });
});

it("names a record below its zone", () => {
  expect(["a.b.example.com", "example.com", "www.shop.co.uk", "shop.co.uk"].map(relativeRecordName)).toEqual(["a.b", "@", "www", "@"]);
});

it("reads an image's registry, name and tag", () => {
  expect(splitImage("nginx")).toEqual({ host: "docker.io", repo: "library/nginx", tag: null });
  expect(splitImage("localhost:5000/Team/app:1.2")).toEqual({ host: "localhost:5000", repo: "team/app", tag: "1.2" });
  expect(splitImage(`ghcr.io/a/b:v1@sha256:${"a".repeat(64)}`)).toEqual({ host: "ghcr.io", repo: "a/b", tag: "v1" });
});
