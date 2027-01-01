import * as React from "react";
import { CircleCheck, Rss, X } from "lucide-react";
import { cn } from "@/lib/utils";
import type { StatusView as View } from "@/lib/api-types";
import { useWords } from "./status-parts";

export type SubscribeOptions = { email: boolean; slack: boolean; discord: boolean; webhook: boolean; rss: boolean; components: boolean };

type Way = "email" | "slack" | "discord" | "webhook" | "rss";

const PLACEHOLDER: Record<Exclude<Way, "rss">, string> = {
  email: "you@example.com",
  slack: "https://hooks.slack.com/services/…",
  discord: "https://discord.com/api/webhooks/…",
  webhook: "https://example.com/hooks/status",
};

/** The Subscribe dialog: one tab per way the page offers. */
export function SubscribeDialog({ view, base, live, options, onClose }: { view: View; base: string; live: boolean; options: SubscribeOptions; onClose: () => void }) {
  const { w } = useWords();
  const ways = (["email", "slack", "discord", "webhook", "rss"] as const).filter((k) => options[k]);
  const [way, setWay] = React.useState<Way>(ways[0] ?? "rss");
  const [target, setTarget] = React.useState("");
  const [picked, setPicked] = React.useState<string[]>([]);
  const [state, setState] = React.useState<{ busy?: boolean; error?: string; done?: string } | null>(null);
  const components = view.groups.flatMap((g) => g.components);
  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  const feed = typeof window === "undefined" ? `${base}/feed.xml` : new URL(`${base}/feed.xml`, window.location.href).toString();

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (way === "rss") return;
    if (!live) return setState({ error: "This is a preview: subscribing works on the published page." });
    setState({ busy: true });
    const res = await fetch(`${base}/subscribe`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ kind: way, target, componentIds: picked }),
    }).catch(() => null);
    const data = (await res?.json().catch(() => null)) as { state?: string; error?: string } | null;
    if (!res?.ok || !data?.state) return setState({ error: data?.error ?? "That did not work. Try again." });
    setState({ done: data.state === "check-email" ? w["sub.checkEmail"] : w["sub.done"] });
  };

  return (
    <div
      className="sp-dialog fixed inset-0 z-50 flex items-start justify-center overflow-y-auto bg-black/40 px-4 py-16 backdrop-blur-[2px]"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="sp-sub-title"
        className="relative w-full max-w-[420px] rounded-[var(--sp-radius)] border border-[var(--sp-line)] bg-[var(--sp-surface)] p-6 text-[var(--sp-fg)] shadow-2xl"
      >
        <button type="button" onClick={onClose} aria-label="Close" className="absolute top-4 right-4 rounded-md p-1 text-[var(--sp-muted)] hover:text-[var(--sp-fg)]">
          <X className="size-4" />
        </button>
        <h2 id="sp-sub-title" className="text-[18px] font-semibold tracking-tight">
          {w["sub.title"]}
        </h2>
        <p className="mt-1 text-[14px] text-[var(--sp-muted)]">{w["sub.intro"]}</p>
        {ways.length > 1 && (
          <div className="mt-4 flex flex-wrap gap-1 rounded-lg bg-[var(--sp-sunken)] p-1" role="tablist">
            {ways.map((k) => (
              <button
                key={k}
                type="button"
                role="tab"
                aria-selected={way === k}
                onClick={() => {
                  setWay(k);
                  setTarget("");
                  setState(null);
                }}
                className={cn(
                  "flex-1 rounded-md px-2.5 py-1.5 text-[13px] font-medium text-[var(--sp-muted)] transition-colors",
                  way === k && "bg-[var(--sp-surface)] text-[var(--sp-fg)] shadow-sm",
                )}
              >
                {w[`sub.${k}`]}
              </button>
            ))}
          </div>
        )}
        {state?.done ? (
          <p className="mt-5 flex items-start gap-2 text-[14px] text-[var(--sp-fg2)]">
            <CircleCheck className="mt-0.5 size-4 flex-none" style={{ color: "var(--sp-ok)" }} /> {state.done}
          </p>
        ) : way === "rss" ? (
          <div className="mt-5">
            <input
              readOnly
              value={feed}
              onFocus={(e) => e.currentTarget.select()}
              className="h-10 w-full rounded-lg border border-[var(--sp-line)] bg-transparent px-3 font-mono text-[12px] outline-none"
              aria-label="RSS feed address"
            />
            <a href={feed} className="mt-3 inline-flex text-[13px] font-medium text-[var(--sp-accent)] hover:underline">
              <Rss className="mr-1.5 size-3.5 self-center" /> {w["sub.rss"]}
            </a>
          </div>
        ) : (
          <form onSubmit={submit} className="mt-5 flex flex-col gap-3">
            <input
              type={way === "email" ? "email" : "url"}
              required
              value={target}
              onChange={(e) => setTarget(e.target.value)}
              placeholder={PLACEHOLDER[way]}
              aria-label={w[`sub.${way}`]}
              autoComplete={way === "email" ? "email" : "off"}
              className="h-10 w-full rounded-lg border border-[var(--sp-line)] bg-transparent px-3 text-[14px] outline-none focus:border-[var(--sp-accent)]"
            />
            {options.components && components.length > 1 && (
              <fieldset className="rounded-lg border border-[var(--sp-line)] px-3 py-2">
                <legend className="px-1 text-[12px] text-[var(--sp-muted)]">{w["sub.components"]}</legend>
                <div className="flex max-h-40 flex-col gap-1.5 overflow-y-auto py-1">
                  {components.map((c) => (
                    <label key={c.id} className="flex items-center gap-2 text-[13px]">
                      <input type="checkbox" checked={picked.includes(c.id)} onChange={(e) => setPicked((p) => (e.target.checked ? [...p, c.id] : p.filter((x) => x !== c.id)))} />
                      {c.name}
                    </label>
                  ))}
                </div>
              </fieldset>
            )}
            {state?.error && (
              <p className="text-[13px]" style={{ color: "var(--sp-bad)" }}>
                {state.error}
              </p>
            )}
            <button
              type="submit"
              disabled={state?.busy}
              className="h-10 rounded-lg text-[14px] font-semibold disabled:opacity-60"
              style={{ background: "var(--sp-accent)", color: "var(--sp-accent-fg)" }}
            >
              {w["sub.submit"]}
            </button>
          </form>
        )}
      </div>
    </div>
  );
}
