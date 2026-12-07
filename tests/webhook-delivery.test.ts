import { describe, expect, it, vi } from "vitest";
import { onceDelivery } from "@/server/git/signature";

const headers = (id?: string) => new Headers(id ? { "x-github-delivery": id } : {});
const ok = (body: Record<string, unknown>) => ({ status: 200, body });

describe("onceDelivery", () => {
  it("handles a delivery the first time", async () => {
    const handle = vi.fn(async () => ok({ ok: true, results: [{ deploymentId: "d1" }] }));
    expect(await onceDelivery(headers("a1"), handle)).toEqual(ok({ ok: true, results: [{ deploymentId: "d1" }] }));
    expect(handle).toHaveBeenCalledTimes(1);
  });

  it("answers a copy with the first answer instead of handling it again", async () => {
    await onceDelivery(headers("a2"), async () => ok({ ok: true, results: [{ skipped: "Auto deploy is off" }] }));
    const again = vi.fn(async () => ok({ ok: true }));
    expect(await onceDelivery(headers("a2"), again)).toEqual(ok({ ok: true, results: [{ skipped: "Auto deploy is off" }], duplicate: true }));
    expect(again).not.toHaveBeenCalled();
  });

  it("makes a copy that arrives while the first is still running wait for its answer", async () => {
    let finish: (v: { status: number; body: Record<string, unknown> }) => void = () => {};
    const first = onceDelivery(headers("a3"), () => new Promise((r) => (finish = r)));
    const copy = onceDelivery(headers("a3"), async () => ok({ wrong: true }));
    finish(ok({ ok: true, results: [] }));
    expect(await first).toEqual(ok({ ok: true, results: [] }));
    expect(await copy).toEqual(ok({ ok: true, results: [], duplicate: true }));
  });

  it("forgets a delivery whose handling failed, so a redelivery is handled", async () => {
    await expect(
      onceDelivery(headers("a4"), async () => {
        throw new Error("database down");
      }),
    ).rejects.toThrow("database down");
    const retry = vi.fn(async () => ok({ ok: true }));
    expect(await onceDelivery(headers("a4"), retry)).toEqual(ok({ ok: true }));
    expect(retry).toHaveBeenCalledTimes(1);
  });

  it("forgets a delivery answered with a server error", async () => {
    await onceDelivery(headers("a5"), async () => ({ status: 503, body: { error: "busy" } }));
    const retry = vi.fn(async () => ok({ ok: true }));
    expect(await onceDelivery(headers("a5"), retry)).toEqual(ok({ ok: true }));
  });

  it("handles every request that has no delivery id", async () => {
    const handle = vi.fn(async () => ok({ ok: true }));
    await onceDelivery(headers(), handle);
    await onceDelivery(headers(), handle);
    expect(handle).toHaveBeenCalledTimes(2);
  });

  it("handles a copy again once the first is over an hour old", async () => {
    vi.useFakeTimers();
    try {
      await onceDelivery(headers("a6"), async () => ok({ first: true }));
      vi.advanceTimersByTime(3_600_001);
      const later = vi.fn(async () => ok({ second: true }));
      expect(await onceDelivery(headers("a6"), later)).toEqual(ok({ second: true }));
    } finally {
      vi.useRealTimers();
    }
  });
});
