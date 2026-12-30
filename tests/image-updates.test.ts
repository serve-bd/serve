import { describe, expect, it } from "vitest";
import { mainImage, withVersion } from "@/lib/compose-main-image";
import { buildNote, newestVersions, versionWith, fixedTagFor, newerVersionTag, replaceImage, safeUpdateTag, smallUpdateTag, versionChoices } from "@/lib/image-versions";

describe("newer version tags", () => {
  it("picks the highest tag of the same form", () => {
    const tags = ["latest", "7-alpine", "8-alpine", "9-alpine", "9", "10-rc1-alpine", "9.1-alpine", "8.10-alpine"];
    expect(newerVersionTag("8-alpine", tags)).toBe("9-alpine");
    expect(newerVersionTag("8.4", ["8.4", "9.7", "26", "9.7.1", "10.0-rc"])).toBe("9.7");
    expect(newerVersionTag("v1.4.2", ["v1.4.10", "1.5.0", "v1.5.0-beta", "v1.4.3"])).toBe("v1.4.10");
  });

  it("finds nothing above the newest, or for tags that are not versions", () => {
    expect(newerVersionTag("9-alpine", ["8-alpine", "9-alpine"])).toBeNull();
    expect(newerVersionTag("latest", ["9", "10"])).toBeNull();
    expect(newerVersionTag("stable-alpine", ["stable-alpine", "9-alpine"])).toBeNull();
  });
});

describe("small and big steps", () => {
  it("stays on the same line", () => {
    const tags = ["5.3.1", "5.3.9", "5.10.0", "6.0.0"];
    expect(smallUpdateTag("acme/app", "5.3.1", tags)).toBe("5.10.0");
    expect(smallUpdateTag("acme/app", "5.10.0", tags)).toBeNull();
    // 0.x and some databases change with the second number.
    expect(smallUpdateTag("acme/app", "0.4.1", ["0.4.7", "0.5.0"])).toBe("0.4.7");
    expect(smallUpdateTag("mysql", "8.0", ["8.4", "9.7"])).toBeNull();
    expect(smallUpdateTag("gitlab/gitlab-ce", "19.7.0-ce.0", ["19.7.4-ce.0", "19.11.0-ce.0"])).toBe("19.7.4-ce.0");
    expect(smallUpdateTag("getmeili/meilisearch", "v1.10.1", ["v1.10.3", "v1.12.0"])).toBe("v1.10.3");
  });

  it("never goes above what the project calls latest", async () => {
    const digests: Record<string, string> = { latest: "a", "3.7.7": "a", "3.8.3": "beta", "3.7.1": "old", "4.0.0": "beta2" };
    const digestOf = async (t: string) => digests[t] ?? null;
    const tags = Object.keys(digests);
    expect(await safeUpdateTag("acme/app", "3.7.1", tags, digestOf)).toEqual({ tag: "3.7.7", newest: true });
    expect(await safeUpdateTag("acme/app", "3.7.7", tags, digestOf)).toEqual({ tag: null, newest: true });
    // latest is on another line: the end of this one is released.
    expect(await safeUpdateTag("acme/app", "2.1.0", ["2.1.0", "2.4.0", ...tags], digestOf)).toEqual({ tag: "2.4.0", newest: false });
    // latest is a build of its own: nobody can tell, so nothing is installed.
    expect(await safeUpdateTag("acme/app", "3.7.1", ["latest", "3.7.1", "3.8.3"], async (t) => (t === "latest" ? "own" : "x"))).toEqual({ tag: null, newest: false });
    // No latest at all: the highest one.
    expect(await safeUpdateTag("acme/app", "3.7.1", ["3.7.1", "3.8.3"], digestOf)).toEqual({ tag: "3.8.3", newest: false });
  });

  it("does not take a stray build number for a new main version", () => {
    expect(newerVersionTag("5", ["5", "5.13.2", "511"])).toBeNull();
    expect(newerVersionTag("5", ["5", "5.13.2", "511", "6", "6.0.1"])).toBe("6");
    expect(newerVersionTag("5", ["5", "6"])).toBe("6");
  });

  it("does not take an old date tag for a version", () => {
    expect(newerVersionTag("1.6.3", ["2021.11.28", "1.7.0"])).toBe("1.7.0");
    expect(newerVersionTag("2025.1", ["2026.2"])).toBe("2026.2");
  });

  it("finds the version that is the same build as a moving tag", () => {
    expect(fixedTagFor("acme/app", "latest", { latest: "a", "5.3.1": "a", "5.3": "a", "5": "a", "4": "b" })).toBe("5");
    expect(fixedTagFor("acme/app", "latest", { latest: "a", "0.5.1": "a", "0.5": "a", "0": "a" })).toBe("0.5");
    expect(fixedTagFor("acme/app", "apache", { apache: "a", "32-apache": "a", "32": "a", "32-fpm": "c" })).toBe("32");
    expect(fixedTagFor("acme/app", "latest", { latest: "a", "5.3.1-arm64": "a", "20261229": "a" })).toBeNull();
    expect(fixedTagFor("acme/app", "latest", { latest: null, "5": null })).toBeNull();
    expect(fixedTagFor("nginx", "stable-alpine", { "stable-alpine": "a", "1.30-alpine": "a", latest: "b", "1.31": "b" })).toBeNull();
    expect(fixedTagFor("getmeili/meilisearch", "latest", { latest: "a", v1: "a", "v1.60": "a" })).toBe("v1.60");
    expect(fixedTagFor("acme/app", "pg17", { pg17: "a", "1.0.0": "a" })).toBeNull();
  });

  it("replaces only that image in a compose file", () => {
    const file = 'services:\n  a:\n    image: "redis:7"  # cache\n  b:\n    image: redis:7-alpine\n  c:\n    image: my/redis:7\n';
    expect(replaceImage(file, "redis:7", "redis:8")).toBe(file.replace('"redis:7"', '"redis:8"'));
  });
});

describe("choosing a version for a template", () => {
  it("offers versions of the same kind, high to low", () => {
    expect(versionChoices("5", ["latest", "5", "5.3.1", "5.10.0", "6.0.0-rc1", "6", "5-alpine", "20210101"])).toEqual(["5", "latest", "6", "5.10.0", "5.3.1"]);
    expect(versionChoices("apache", ["apache", "32-apache", "33-apache", "33-fpm", "latest"])).toEqual(["apache", "latest", "33-apache", "32-apache"]);
    expect(versionChoices("latest", ["latest", "v2.0", "v1.0"])).toEqual(["latest", "v2.0", "v1.0"]);
  });

  it("moves every part of the app and leaves its database alone", () => {
    const file =
      "services:\n  web:\n    image: ghcr.io/acme/web:v1\n  worker:\n    image: ghcr.io/acme/worker:v1\n  tool:\n    image: ghcr.io/other/tool:v1\n  db:\n    image: postgres:17\n";
    const main = mainImage(file, "web");
    expect(main).toEqual({ image: "ghcr.io/acme/web", tag: "v1", refs: ["ghcr.io/acme/web:v1", "ghcr.io/acme/worker:v1"] });
    expect(withVersion(file, main!, "v2")).toBe(file.replace("web:v1", "web:v2").replace("worker:v1", "worker:v2"));
  });

  it("offers nothing when the domain is on a proxy, or the image is a variable", () => {
    expect(mainImage("services:\n  p:\n    image: caddy:2\n  a:\n    image: acme/app:1\n", "p")).toBeNull();
    expect(mainImage("services:\n  p:\n    image: caddy:2\n", "p")?.tag).toBe("2");
    expect(mainImage("services:\n  p:\n    image: acme/app:${TAG}\n", "p")).toBeNull();
    expect(mainImage("services:\n  p:\n    image: acme/app\n", null)?.tag).toBe("latest");
  });
});

describe("what a newer build means", () => {
  it("is the same version only for a tag with a number", () => {
    expect(buildNote({ ref: "redis:8-alpine" })).toBe("same version, usually security fixes");
    expect(buildNote({ ref: "acme/app:latest" })).toMatch(/can be a new main version: make a backup/);
    expect(buildNote({ ref: "localhost:5000/acme/app" })).toMatch(/can be a new main version/);
    expect(buildNote({ ref: "acme/app:latest", from: "3.1.0", to: "3.2.0" })).toBe("version 3.1.0 to 3.2.0");
    expect(buildNote({ ref: "acme/app:latest", from: "3.2.0", to: "4.0.1" })).toMatch(/3\.2\.0 to 4\.0\.1, a big step/);
    expect(buildNote({ ref: "acme/app:latest", from: "0.4.0", to: "0.5.0" })).toMatch(/big step/);
    expect(buildNote({ ref: "acme/app:latest", from: null, to: "4.0.1" })).toMatch(/version 4\.0\.1, can be a big step/);
    expect(buildNote({ ref: "acme/app:latest", from: "3.2.0", to: "3.2.0" })).toMatch(/still version 3\.2\.0/);
  });

  it("finds the version by digest", () => {
    const tags = ["latest", "4", "4.0", "4.0.1", "3.2.0", "4.1.0-rc1", "20261229"];
    expect(newestVersions("latest", tags, 12)).toEqual(["4.0.1", "4", "4.0", "3.2.0"]);
    const digests = { "4": "new", "4.0.1": "new", "3.2.0": "old", "4.0": null };
    expect(versionWith(digests, (d) => d === "new")).toBe("4.0.1");
    expect(versionWith(digests, (d) => d === "old")).toBe("3.2.0");
    expect(versionWith(digests, (d) => d === "x")).toBeNull();
  });
});
