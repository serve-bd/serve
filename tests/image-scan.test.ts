import { describe, expect, it } from "vitest";
import { byPackage, countFindings, newSerious, parseFindings, remedy } from "@/lib/image-scan";

const line = (o: object) => JSON.stringify({ id: "CVE-1", sev: "High", pkg: "busybox", ver: "1.0", type: "apk", state: "fixed", fix: ["1.1"], url: "https://example.com", ...o });

describe("image scan", () => {
  it("sorts worst and fixable first, and lists a hole of a package once", () => {
    const found = parseFindings(
      [
        line({ id: "A", sev: "Low" }),
        line({ id: "B", state: "not-fixed", fix: [] }),
        line({ id: "C" }),
        line({ id: "C" }),
        line({ id: "D", sev: "Critical" }),
        line({ id: "E", sev: "Negligible" }),
        line({ id: "F", sev: "odd" }),
        "",
      ].join("\n"),
    );
    expect(found.map((f) => f.id)).toEqual(["D", "C", "B", "A", "E", "F"]);
    expect(countFindings(found)).toEqual({ critical: 1, high: 2, medium: 0, low: 2, unknown: 1, fixable: 5, urgent: 1 });
  });
  it("only makes web addresses links, and ignores versions of a hole without a fix", () => {
    expect(parseFindings(line({ url: "javascript:alert(1)" }))[0].url).toBeNull();
    expect(parseFindings(line({ state: "wont-fix", fix: null }))[0].fixedIn).toEqual([]);
  });
  it("reports serious holes once", () => {
    const old = parseFindings([line({ id: "A" }), line({ id: "B", state: "not-fixed", fix: [] })].join("\n"));
    const now = parseFindings([line({ id: "A", ver: "1.0.1" }), line({ id: "B" }), line({ id: "C", sev: "Medium" })].join("\n"));
    expect(newSerious(null, old).map((f) => f.id)).toEqual(["A"]);
    // B has a fix now: news, though the hole was known.
    expect(newSerious(old, now).map((f) => f.id)).toEqual(["B"]);
  });
  it("groups by package, with the version that fixes the most", () => {
    const rows = byPackage(
      parseFindings(
        [line({ id: "A", fix: ["1.0-r9"] }), line({ id: "B", sev: "Critical", fix: ["1.0-r12"] }), line({ id: "C", pkg: "zlib", state: "not-fixed", fix: [] })].join("\n"),
      ),
    );
    expect(rows.map((r) => [r.package, r.severity, r.fixedIn, r.holes.length])).toEqual([
      ["busybox", "critical", "1.0-r12", 2],
      ["zlib", "high", null, 1],
    ]);
  });
  it("knows whether the user can close the holes", () => {
    const check = {
      images: [
        { composeService: "db", newerBuild: false },
        { composeService: "cache", newerBuild: true },
      ],
    };
    const stack = { type: "compose", fromImage: false, check };
    expect(["db", "cache", "web"].map((s) => remedy(stack, s))).toEqual(["wait", "update", "rebuild"]);
    expect(remedy({ type: "database", fromImage: false, check: null }, null)).toBe("wait");
    expect(remedy({ type: "app", fromImage: true, check: { images: [{ composeService: null, newerBuild: true }] } }, null)).toBe("update");
    expect(remedy({ type: "app", fromImage: false, check: null }, null)).toBe("rebuild");
  });
  it("fails on output that is not the scanner's", () => {
    expect(() => parseFindings("panic: oops")).toThrow();
  });
});
