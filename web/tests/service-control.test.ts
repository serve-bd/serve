import { describe, expect, it } from "vitest";
import { controlGroups } from "@/lib/service-control";

const services = [
  { id: "web", type: "app", status: "running" },
  { id: "db", type: "database", status: "running" },
  { id: "cache", type: "database", status: "stopped" },
  { id: "worker", type: "compose", status: "crashed" },
  { id: "new", type: "app", status: "idle" },
  { id: "busy", type: "app", status: "deploying" },
];

describe("controlGroups", () => {
  it("starts databases first and skips what runs or is on its way", () => {
    expect(controlGroups(services, "start")).toEqual([["cache"], ["worker", "new"]]);
  });

  it("stops apps first, databases last, and skips what is already stopped", () => {
    expect(controlGroups(services, "stop")).toEqual([["web", "worker", "busy"], ["db"]]);
  });

  it("leaves out an empty group", () => {
    expect(controlGroups([{ id: "web", type: "app", status: "stopped" }], "start")).toEqual([["web"]]);
    expect(controlGroups([{ id: "web", type: "app", status: "stopped" }], "stop")).toEqual([]);
  });
});
