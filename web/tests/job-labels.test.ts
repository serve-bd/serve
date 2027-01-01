import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { SCHEDULER_LABELS } from "@/lib/jobs";

it("names every scheduler of the worker for Settings → Jobs", () => {
  const worker = readFileSync("../src/server/src/worker/mod.rs", "utf8");
  const names = [...worker.matchAll(/\bc\.every(?:_minute)?\([^"]*"([a-z-]+)"/g)].map((m) => m[1]);
  expect(names.length).toBeGreaterThan(30);
  expect(names.filter((n) => !SCHEDULER_LABELS[n])).toEqual([]);
});
