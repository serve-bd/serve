import { expect, it, vi } from "vitest";
import { lineDiff } from "@/lib/line-diff";

vi.mock("@/server/db", () => ({ db: {}, schema: {} }));
const { proxyConfigText } = await import("@/server/proxy/history");

it("shows changed lines with a little around them", () => {
  const before = Array.from({ length: 20 }, (_, i) => `l${i}`);
  const after = before.with(10, "new").toSpliced(15, 1);
  expect(lineDiff(before.join("\n"), after.join("\n"), 1)).toEqual([
    { kind: "skip", count: 9 },
    { kind: "same", text: "l9" },
    { kind: "remove", text: "l10" },
    { kind: "add", text: "new" },
    { kind: "same", text: "l11" },
    { kind: "skip", count: 2 },
    { kind: "same", text: "l14" },
    { kind: "remove", text: "l15" },
    { kind: "same", text: "l16" },
    { kind: "skip", count: 3 },
  ]);
});

it("handles texts too large to compare line by line", () => {
  const big = (p: string) => Array.from({ length: 3000 }, (_, i) => p + i).join("\n");
  const diff = lineDiff(big("a"), big("b"));
  expect(diff.filter((l) => l.kind === "remove")).toHaveLength(3000);
  expect(diff.filter((l) => l.kind === "add")).toHaveLength(3000);
});

it("hides secrets but shows that they changed", () => {
  const text = (value: string, passwordHash: string) =>
    proxyConfigText({ traefik: { container: { env: [{ name: "TOKEN", value }] }, dashboard: { enabled: true, hostname: "t.example.com", username: "a", passwordHash } } });
  expect(text("enc-1", "hash-1")).not.toMatch(/enc-1|hash-1/);
  expect(text("enc-1", "hash-1")).not.toBe(text("enc-2", "hash-1"));
  expect(text("enc-1", "hash-1")).not.toBe(text("enc-1", "hash-2"));
});

it("does not count unset values as settings", () => {
  expect(proxyConfigText({ nginx: { gzipLevel: null, maxBodySize: null, files: [] } })).toBe(proxyConfigText({ nginx: {} }));
});
