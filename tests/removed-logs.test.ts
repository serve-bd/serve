import { describe, expect, it } from "vitest";
import { describeContainer, trimLog } from "@/server/docker/removed-logs";
import { parseLine } from "@/app/(app)/projects/[projectId]/services/[serviceId]/logs/removed-logs";

const info = (state: object = {}, labels: object = {}) =>
  ({
    Id: "c1",
    Name: "/web-abc123-1",
    Config: { Image: "web:1", Labels: { "serve.service": "s1", "serve.kind": "app", "serve.deployment": "d1", ...labels } },
    State: { Running: true, Restarting: false, ExitCode: 0, OOMKilled: false, StartedAt: "2026-12-25T10:00:00Z", ...state },
  }) as Parameters<typeof describeContainer>[0];

describe("describeContainer", () => {
  it("has no exit code for a container that still ran", () => {
    expect(describeContainer(info())).toMatchObject({ serviceId: "s1", deploymentId: "d1", name: "web-abc123-1", exitCode: null, oomKilled: false });
  });
  it("keeps how a container ended, also between two crashes", () => {
    expect(describeContainer(info({ Running: false, ExitCode: 137, OOMKilled: true }))).toMatchObject({ exitCode: 137, oomKilled: true });
    expect(describeContainer(info({ Restarting: true, ExitCode: 1 }))).toMatchObject({ exitCode: 1 });
  });
  it("skips containers that never started, helpers and other people's", () => {
    expect(describeContainer(info({ Running: false, StartedAt: "0001-01-01T00:00:00Z" }))).toBeNull();
    expect(describeContainer(info({}, { "serve.kind": "predeploy" }))).toBeNull();
    expect(describeContainer(info({}, { "serve.service": undefined }))).toBeNull();
    expect(describeContainer(info({}, { "serve.kind": "compose", "com.docker.compose.oneoff": "True" }))).toBeNull();
  });
});

describe("trimLog", () => {
  it("keeps the end, from a whole line, without NUL", () => {
    expect(trimLog("a\0b\n")).toBe("ab\n");
    expect(trimLog("first line\nsecond\nthird\n", 10)).toBe("third\n");
    expect(trimLog("x".repeat(50), 10)).toBe("x".repeat(10));
  });
});

it("splits Docker's timestamp from a line", () => {
  expect(parseLine("2026-12-25T10:00:00.123456789Z hello  world")).toEqual({ time: "2026-12-25T10:00:00.123456789Z", text: "hello  world" });
  expect(parseLine("no time here")).toEqual({ text: "no time here" });
});
