import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("server-only", () => ({}));
const pullImage = vi.fn();
vi.mock("@/server/docker/client", () => ({ pullImage: (...a: unknown[]) => pullImage(...a) }));
vi.mock("@/server/deploy/containers", () => ({
  sleep: (ms: number, signal?: AbortSignal) =>
    new Promise<void>((resolve, reject) => {
      signal?.addEventListener("abort", () => reject(new Error("Deployment cancelled")));
      setTimeout(resolve, ms);
    }),
}));

import { pullForDeploy, retryReason, runsAfterPush } from "@/server/deploy/pull";

const MISSING = '(HTTP code 404) unexpected - failed to resolve reference "ghcr.io/acme/bot:latest": ghcr.io/acme/bot:latest: not found';

describe("retryReason", () => {
  it("waits for a missing image only right after a push", () => {
    expect(retryReason(MISSING, true)).toMatch(/new push/);
    expect(retryReason(MISSING, false)).toBeNull();
    expect(runsAfterPush("deploy-hook")).toBe(true);
    expect(runsAfterPush("manual")).toBe(false);
  });

  it("tries again after a passing problem, never after a refused login", () => {
    expect(retryReason("(HTTP code 500) server error - unexpected status from HEAD request to https://ghcr.io/v2/a/b: 503 Service Unavailable", false)).toMatch(/can pass/);
    expect(retryReason("dial tcp 1.2.3.4:443: i/o timeout", false)).toMatch(/can pass/);
    expect(retryReason("pull access denied for acme/bot, repository does not exist or may require 'docker login'", true)).toBeNull();
    expect(retryReason('failed to resolve reference "ghcr.io/acme/503:502": unauthorized', true)).toBeNull();
    expect(retryReason("no matching manifest for linux/arm64 in the manifest list entries: not found", true)).toBeNull();
  });
});

describe("pullForDeploy", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    pullImage.mockReset();
  });
  afterEach(() => vi.useRealTimers());
  const opts = (extra: object = {}) => ({ justPushed: true, log: vi.fn(), auth: null, docker: {} as never, ...extra });

  it("succeeds when the image shows up", async () => {
    pullImage.mockRejectedValueOnce(new Error(MISSING)).mockResolvedValueOnce(undefined);
    const o = opts();
    const done = pullForDeploy("ghcr.io/acme/bot", o);
    await vi.advanceTimersByTimeAsync(5_000);
    await done;
    expect(pullImage).toHaveBeenCalledTimes(2);
    expect(o.log.mock.calls.flat().join("\n")).toMatch(/Trying again in 5 seconds/);
  });

  it("fails with the registry's answer after about a minute", async () => {
    pullImage.mockRejectedValue(new Error(MISSING));
    const done = expect(pullForDeploy("ghcr.io/acme/bot", opts())).rejects.toThrow(/not found/);
    await vi.advanceTimersByTimeAsync(60_000);
    await done;
    expect(pullImage).toHaveBeenCalledTimes(5);
  });

  it("stops waiting when the deployment is cancelled", async () => {
    pullImage.mockRejectedValue(new Error(MISSING));
    const c = new AbortController();
    const done = expect(pullForDeploy("ghcr.io/acme/bot", opts({ signal: c.signal }))).rejects.toThrow(/cancelled/);
    await vi.advanceTimersByTimeAsync(1_000);
    c.abort();
    await done;
    expect(pullImage).toHaveBeenCalledTimes(1);
  });

  it("fails at once for a wrong name typed by hand", async () => {
    pullImage.mockRejectedValue(new Error(MISSING));
    await expect(pullForDeploy("ghcr.io/acme/bot", opts({ justPushed: false }))).rejects.toThrow(/not found/);
    expect(pullImage).toHaveBeenCalledTimes(1);
  });
});
