import * as React from "react";
import { KeyRound, RotateCw, Search } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Badge, CopyButton, EmptyState, Skeleton } from "@/components/ui/misc";
import { cn } from "@/lib/utils";
import { explorerKey, explorerKeys } from "@/actions/database-explorer";
import type { KeyInfo, KeyValue } from "@/lib/api-types";
import { useRead, ErrorBox, TableSkeleton, count, ResultTable } from "./data-parts";

/** Databases 0 to 15 of a Redis or Valkey server, with the key counts of the ones that have keys. */
export function kvDatabases(found: { name: string; size: number | null }[]) {
  const max = Math.max(15, ...found.map((d) => Number(d.name)));
  return Array.from({ length: max + 1 }, (_, i) => found.find((d) => d.name === String(i)) ?? { name: String(i), size: 0 });
}

/* ------------------------------------------------------------------ Redis / Valkey */

function ttlText(ms: number) {
  if (ms === -1) return "No expiry";
  if (ms < 0) return "Gone";
  const s = Math.round(ms / 1000);
  if (s < 90) return `Expires in ${s}s`;
  const m = Math.round(s / 60);
  if (m < 90) return `Expires in ${m}m`;
  const h = Math.round(m / 60);
  if (h < 48) return `Expires in ${h}h`;
  return `Expires in ${Math.round(h / 24)}d`;
}

const KV_TONES: Record<string, "neutral" | "accent" | "info" | "ok" | "warn"> = { string: "neutral", hash: "accent", list: "info", set: "ok", zset: "warn", stream: "info" };

export function KvBrowser({ serviceId, database }: { serviceId: string; database: string }) {
  const [pattern, setPattern] = React.useState("*");
  const [applied, setApplied] = React.useState("*");
  const [keys, setKeys] = React.useState<KeyInfo[]>([]);
  const [cursor, setCursor] = React.useState("0");
  const [scan, runScan] = useRead<{ cursor: string; keys: KeyInfo[] }>();
  const [selected, setSelected] = React.useState<string | null>(null);

  const load = React.useCallback(
    async (from: string, match: string) => {
      const data = await runScan(() => explorerKeys(serviceId, { database, pattern: match, cursor: from }));
      if (!data) return;
      setKeys((k) => {
        const seen = new Set(from === "0" ? [] : k.map((x) => x.key));
        return [...(from === "0" ? [] : k), ...data.keys.filter((x) => !seen.has(x.key))].sort((a, b) => a.key.localeCompare(b.key));
      });
      setCursor(data.cursor);
    },
    [serviceId, database, runScan],
  );

  React.useEffect(() => {
    void load("0", applied);
  }, [load, applied]);

  return (
    <div className="grid @3xl/page:grid-cols-[19rem_minmax(0,1fr)]">
      <aside className="flex min-w-0 flex-col border-b border-line @3xl/page:max-h-[44rem] @3xl/page:border-r @3xl/page:border-b-0">
        <form
          className="flex items-center gap-1.5 border-b border-line p-2"
          onSubmit={(e) => {
            e.preventDefault();
            setSelected(null);
            if (pattern === applied) void load("0", applied);
            setApplied(pattern || "*");
          }}
        >
          <div className="relative min-w-0 flex-1">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-faint" />
            <Input
              value={pattern}
              onChange={(e) => setPattern(e.target.value)}
              placeholder="Pattern, like user:*"
              className="h-8 pl-8 font-mono text-xs"
              aria-label="Key pattern"
            />
          </div>
          <Button size="sm" type="submit" loading={scan.loading && cursor === "0"}>
            Scan
          </Button>
        </form>
        {scan.error && <p className="px-3 py-2 text-sm text-bad">{scan.error}</p>}
        <nav className="scrollbar-thin max-h-72 flex-1 overflow-y-auto p-1.5 @3xl/page:max-h-none">
          {keys.map((k) => (
            <button
              key={k.key}
              type="button"
              onClick={() => setSelected(k.key)}
              className={cn(
                "flex w-full min-w-0 items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors",
                selected === k.key ? "bg-primary-soft text-primary-strong" : "text-fg-2 hover:bg-hover hover:text-fg",
              )}
            >
              <span className="min-w-0 flex-1 truncate font-mono text-xs">{k.key}</span>
              {k.ttl >= 0 && <span className="flex-none text-xs text-faint">TTL</span>}
              <Badge tone={KV_TONES[k.type] ?? "neutral"} className="flex-none">
                {k.type}
              </Badge>
            </button>
          ))}
          {!keys.length && !scan.loading && !scan.error && (
            <p className="px-2 py-3 text-sm text-muted-foreground">{applied === "*" ? "This database has no keys." : "No keys match."}</p>
          )}
          {!keys.length && scan.loading && (
            <div className="flex flex-col gap-2 p-1.5">
              {[0, 1, 2, 3].map((i) => (
                <Skeleton key={i} className="h-6 w-full" />
              ))}
            </div>
          )}
        </nav>
        {cursor !== "0" && (
          <div className="border-t border-line p-2">
            <Button size="sm" variant="ghost" className="w-full" loading={scan.loading} onClick={() => void load(cursor, applied)}>
              Load more keys
            </Button>
          </div>
        )}
      </aside>
      <div className="min-w-0">
        {selected ? (
          <KeyView key={selected} serviceId={serviceId} database={database} name={selected} />
        ) : (
          <EmptyState icon={<KeyRound />} title="Choose a key" description="Its type, time to live and value show here." />
        )}
      </div>
    </div>
  );
}

function KeyView({ serviceId, database, name }: { serviceId: string; database: string; name: string }) {
  const [value, setValue] = React.useState<KeyValue | null>(null);
  const [state, run] = useRead<KeyValue>();

  const load = React.useCallback(
    async (at: string) => {
      const data = await run(() => explorerKey(serviceId, { database, key: name, at }));
      if (data) setValue((v) => (at === "0" || !v ? data : { ...data, entries: [...v.entries, ...data.entries] }));
    },
    [serviceId, database, name, run],
  );
  React.useEffect(() => {
    void load("0");
  }, [load]);

  if (state.error && !value) {
    return (
      <div className="p-4 sm:p-5">
        <ErrorBox message={state.error} />
      </div>
    );
  }
  if (!value) {
    return (
      <div className="p-4 sm:p-5">
        <TableSkeleton />
      </div>
    );
  }
  const columns: Record<string, string[]> = { hash: ["field", "value"], list: ["index", "value"], set: ["member"], zset: ["member", "score"], stream: ["id", "fields"] };
  const sizeNoun: Record<string, string> = { string: "bytes", hash: "fields", list: "items", set: "members", zset: "members", stream: "entries" };
  return (
    <div className="flex min-w-0 flex-col gap-3 p-4 sm:p-5">
      <div className="flex flex-col gap-1">
        <h4 className="font-mono text-sm font-medium break-all whitespace-pre-wrap text-fg">{value.key}</h4>
        <p className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
          <Badge tone={KV_TONES[value.type] ?? "neutral"}>{value.type}</Badge>
          <span>{ttlText(value.ttl)}</span>
          {value.size >= 0 && (
            <span>
              · {count(value.size)} {sizeNoun[value.type] ?? ""}
            </span>
          )}
          <Button size="icon-sm" variant="ghost" className="ml-auto" onClick={() => void load("0")} aria-label="Refresh the value" title="Refresh">
            <RotateCw className={cn(state.loading && "animate-spin")} />
          </Button>
        </p>
      </div>
      {value.type === "none" ? (
        <p className="text-sm text-muted-foreground">This key is gone. It may have expired.</p>
      ) : value.type === "string" ? (
        <>
          <div className="relative">
            <pre className="scrollbar-thin max-h-[32rem] overflow-auto rounded-lg border border-line bg-sunken/60 p-3 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap text-fg">
              {value.entries[0]?.[0] ?? ""}
            </pre>
            <CopyButton value={value.entries[0]?.[0] ?? ""} label="Copy the value" className="absolute top-2 right-2" />
          </div>
          {value.truncated && <p className="text-xs text-warn">Showing the first 64 KB.</p>}
        </>
      ) : columns[value.type] ? (
        <>
          <ResultTable
            columns={columns[value.type]}
            rows={value.entries}
            loading={state.loading}
            empty="Empty."
            first={value.type === "list" || value.type === "hash" ? "label" : undefined}
          />
          <div className="flex items-center justify-between text-xs text-muted-foreground">
            <span className="tabular-nums">
              {count(value.entries.length)} of {count(value.size)}
            </span>
            {value.next !== "0" && (
              <Button size="xs" variant="ghost" loading={state.loading} onClick={() => void load(value.next)}>
                Load more
              </Button>
            )}
          </div>
        </>
      ) : (
        <p className="text-sm text-muted-foreground">Values of type {value.type} cannot be shown here. Use the Query tab.</p>
      )}
    </div>
  );
}
