import { describe, expect, it, vi } from "vitest";
import { onceDelivery } from "@/server/git/signature";

const ok = (body: Record<string, unknown>) => ({ status: 200, body });
const push = (sha: string) => JSON.stringify({ ref: "refs/heads/main", after: sha });

describe("onceDelivery", () => {
  it("handles a delivery the first time", async () => {
    const handle = vi.fn(async () => ok({ ok: true, results: [{ deploymentId: "d1" }] }));
    expect(await onceDelivery("app:1", push("a1"), handle)).toEqual(ok({ ok: true, results: [{ deploymentId: "d1" }] }));
    expect(handle).toHaveBeenCalledTimes(1);
  });

  it("answers a copy with the first answer instead of handling it again", async () => {
    await onceDelivery("app:1", push("a2"), async () => ok({ ok: true, results: [{ skipped: "Auto deploy is off" }] }));
    const again = vi.fn(async () => ok({ ok: true }));
    expect(await onceDelivery("app:1", push("a2"), again)).toEqual(ok({ ok: true, results: [{ skipped: "Auto deploy is off" }], duplicate: true }));
    expect(again).not.toHaveBeenCalled();
  });

  it("handles a different push to the same webhook", async () => {
    await onceDelivery("app:1", push("b1"), async () => ok({ first: true }));
    const next = vi.fn(async () => ok({ second: true }));
    expect(await onceDelivery("app:1", push("b2"), next)).toEqual(ok({ second: true }));
  });

  it("makes a copy that arrives while the first is still running wait for its answer", async () => {
    let finish: (v: { status: number; body: Record<string, unknown> }) => void = () => {};
    const first = onceDelivery("app:1", push("a3"), () => new Promise((r) => (finish = r)));
    const copy = onceDelivery("app:1", push("a3"), async () => ok({ wrong: true }));
    finish(ok({ ok: true, results: [] }));
    expect(await first).toEqual(ok({ ok: true, results: [] }));
    expect(await copy).toEqual(ok({ ok: true, results: [], duplicate: true }));
  });

  it("fails a copy waiting on a first that fails, and then handles a redelivery", async () => {
    let fail: (e: Error) => void = () => {};
    const first = onceDelivery("app:1", push("a7"), () => new Promise((_, reject) => (fail = reject)));
    const copy = onceDelivery("app:1", push("a7"), async () => ok({ wrong: true }));
    fail(new Error("database down"));
    await expect(first).rejects.toThrow("database down");
    await expect(copy).rejects.toThrow("database down");
    const retry = vi.fn(async () => ok({ ok: true }));
    expect(await onceDelivery("app:1", push("a7"), retry)).toEqual(ok({ ok: true }));
  });

  it("forgets a delivery whose handling failed, so a redelivery is handled", async () => {
    await expect(
      onceDelivery("app:1", push("a4"), async () => {
        throw new Error("database down");
      }),
    ).rejects.toThrow("database down");
    const retry = vi.fn(async () => ok({ ok: true }));
    expect(await onceDelivery("app:1", push("a4"), retry)).toEqual(ok({ ok: true }));
    expect(retry).toHaveBeenCalledTimes(1);
  });

  it("forgets a delivery answered with a server error", async () => {
    await onceDelivery("app:1", push("a5"), async () => ({ status: 503, body: { error: "busy" } }));
    const retry = vi.fn(async () => ok({ ok: true }));
    expect(await onceDelivery("app:1", push("a5"), retry)).toEqual(ok({ ok: true }));
  });

  it("keeps each webhook's deliveries apart, so one sender cannot see or block another's", async () => {
    await onceDelivery("app:victim", push("shared"), async () => ok({ ok: true, results: [{ service: "secret-service" }] }));
    const attacker = vi.fn(async () => ok({ ok: true, results: [] }));
    expect(await onceDelivery("service:attacker", push("shared"), attacker)).toEqual(ok({ ok: true, results: [] }));
    expect(attacker).toHaveBeenCalledTimes(1);
  });

  it("handles a copy again once the first is over an hour old", async () => {
    vi.useFakeTimers();
    try {
      await onceDelivery("app:1", push("a6"), async () => ok({ first: true }));
      vi.advanceTimersByTime(3_600_001);
      const later = vi.fn(async () => ok({ second: true }));
      expect(await onceDelivery("app:1", push("a6"), later)).toEqual(ok({ second: true }));
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps at most 5000 deliveries, dropping the oldest first", async () => {
    for (let i = 0; i < 5001; i++) await onceDelivery("app:cap", push(`c${i}`), async () => ok({ n: i }));
    // The oldest was dropped, so its copy is handled again; the newest is still recognized.
    const oldest = vi.fn(async () => ok({ again: true }));
    expect(await onceDelivery("app:cap", push("c0"), oldest)).toEqual(ok({ again: true }));
    const newest = vi.fn(async () => ok({ again: true }));
    expect(await onceDelivery("app:cap", push("c5000"), newest)).toEqual(ok({ n: 5000, duplicate: true }));
    expect(newest).not.toHaveBeenCalled();
  });
});
