import * as React from "react";
import { Play } from "lucide-react";
import { Button } from "@/components/ui/button";
import { CodeEditor } from "@/components/code-editor";
import { Input } from "@/components/ui/input";
import { CopyButton, Kbd } from "@/components/ui/misc";
import { Select } from "@/components/ui/select";
import { Combobox } from "@/components/ui/combobox";
import { explorerQuery } from "@/actions/database-explorer";
import type { ExplorerOverview, ExplorerQueryResult } from "@/lib/api-types";
import { type Family, ErrorBox, number, count, ResultTable } from "./data-parts";
import { DocumentList } from "./documents";

/* ------------------------------------------------------------------------- Query */

const MONGO_OPS = [
  { value: "find", label: "find", hint: 'A filter, like { "status": "active" }', write: false },
  { value: "aggregate", label: "aggregate", hint: 'A pipeline, like [{ "$group": { "_id": "$status", "n": { "$sum": 1 } } }]', write: false },
  { value: "count", label: "count", hint: "A filter. {} counts every document.", write: false },
  { value: "distinct", label: "distinct", hint: "A filter. {} looks at every document.", write: false },
  { value: "insert", label: "insert", hint: 'A document or a list of documents, like { "name": "Ada" }', write: true },
  { value: "update", label: "update", hint: 'Every matching document: { "filter": {…}, "update": { "$set": {…} } }', write: true },
  { value: "delete", label: "delete", hint: "Every document matching the filter. {} deletes all.", write: true },
] as const;

type MongoOperation = (typeof MONGO_OPS)[number]["value"];

/** The last query of each service stays in this browser (local storage may be off: then it is not kept). */
function useStoredText(key: string, fallback: string) {
  const [text, setText] = React.useState(fallback);
  React.useEffect(() => {
    try {
      const saved = window.localStorage.getItem(key);
      if (saved !== null) setText(saved);
    } catch {}
  }, [key]);
  const set = React.useCallback(
    (v: string) => {
      setText(v);
      try {
        window.localStorage.setItem(key, v);
      } catch {}
    },
    [key],
  );
  return [text, set] as const;
}

export function QueryPanel({
  serviceId,
  engine,
  family,
  overview,
  readOnly,
}: {
  serviceId: string;
  engine: string;
  family: Family;
  overview: ExplorerOverview;
  readOnly: boolean;
}) {
  const firstTable = overview.tables.find((t) => !t.kind.includes("view")) ?? overview.tables[0];
  const example =
    family === "kv"
      ? "SCAN 0 MATCH * COUNT 100"
      : family === "mongo"
        ? "{}"
        : firstTable
          ? `SELECT * FROM ${quoteName(engine, firstTable.schema && firstTable.schema !== "public" ? firstTable.schema : null, firstTable.name)} LIMIT 100;`
          : engine === "clickhouse"
            ? "SELECT version();"
            : "SELECT version();";
  const [text, setText] = useStoredText(`serve:data:${serviceId}:${family === "mongo" ? "mongo" : "query"}`, example);
  const [collection, setCollection] = React.useState(overview.tables[0]?.name ?? "");
  const [operation, setOperation] = React.useState<MongoOperation>("find");
  const [field, setField] = React.useState("");
  const [result, setResult] = React.useState<ExplorerQueryResult | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [running, setRunning] = React.useState(false);
  const [history, setHistory] = React.useState<string[]>([]);
  const op = MONGO_OPS.find((o) => o.value === operation) ?? MONGO_OPS[0];

  React.useEffect(() => {
    if (readOnly && op.write) setOperation("find");
  }, [readOnly, op.write]);

  const runQuery = async (query = text) => {
    if (running || (!query.trim() && family !== "mongo")) return;
    setRunning(true);
    setError(null);
    const res = await explorerQuery(serviceId, {
      database: overview.database,
      query,
      readOnly,
      ...(family === "mongo" ? { collection, operation, field: operation === "distinct" ? field : undefined } : {}),
    }).catch((e: Error) => ({ ok: false as const, error: e.message }));
    setRunning(false);
    if (!res.ok) {
      setResult(null);
      setError(res.error);
      return;
    }
    setResult(res.data);
    if (family === "kv") setHistory((h) => [query, ...h.filter((x) => x !== query)].slice(0, 12));
  };

  const shortcut = (e: React.KeyboardEvent) => {
    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
      e.preventDefault();
      e.stopPropagation();
      void runQuery();
    }
  };

  const limits = family === "kv" ? "Up to 30 seconds." : "Up to 1,000 rows and 30 seconds.";
  return (
    <div className="flex min-w-0 flex-col gap-3 p-4 sm:p-5">
      {family === "kv" ? (
        <form
          className="flex flex-wrap items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void runQuery();
          }}
        >
          <Input
            value={text}
            onChange={(e) => setText(e.target.value)}
            placeholder='A command, like GET "user:1"'
            className="min-w-48 flex-1 font-mono text-sm"
            aria-label="Command"
            spellCheck={false}
          />
          <Button type="submit" variant="primary" loading={running} disabled={!text.trim()}>
            <Play /> Run
          </Button>
        </form>
      ) : (
        <>
          {family === "mongo" && (
            <div className="flex flex-wrap items-center gap-2">
              <Combobox
                size="sm"
                className="w-auto min-w-48 flex-1 sm:max-w-72"
                value={collection || null}
                onValueChange={setCollection}
                placeholder="Collection"
                options={overview.tables.map((t) => ({ value: t.name, label: t.name }))}
              />
              <Select
                size="sm"
                aria-label="Operation"
                className="w-auto min-w-32"
                value={operation}
                onValueChange={(v) => setOperation(v as MongoOperation)}
                options={MONGO_OPS.map((o) => ({
                  value: o.value,
                  label: o.label,
                  disabled: o.write && readOnly,
                  description: o.write && readOnly ? "Allow changes to use it" : undefined,
                }))}
              />
              {operation === "distinct" && (
                <Input value={field} onChange={(e) => setField(e.target.value)} placeholder="Field" className="h-8 w-40 font-mono text-xs" aria-label="Field" />
              )}
            </div>
          )}
          {/* Capture: the editor would take Mod-Enter as a new line. */}
          <div onKeyDownCapture={shortcut}>
            <CodeEditor
              value={text}
              onChange={setText}
              language={family === "mongo" ? "json" : "sql"}
              minRows={family === "mongo" ? 4 : 6}
              maxHeight="20rem"
              placeholder={family === "mongo" ? op.hint : "SELECT …"}
              aria-label={family === "mongo" ? "Query" : "SQL"}
            />
          </div>
          <div className="flex flex-wrap items-center gap-3">
            <Button variant="primary" loading={running} onClick={() => void runQuery()} disabled={family !== "mongo" && !text.trim()}>
              <Play /> Run
            </Button>
            <span className="hidden items-center gap-1 text-xs text-faint sm:flex">
              <Kbd>Ctrl</Kbd>
              <Kbd>Enter</Kbd>
            </span>
            <span className="text-xs text-muted-foreground">{family === "mongo" ? op.hint : limits}</span>
          </div>
        </>
      )}
      {family === "kv" && (
        <p className="text-xs text-muted-foreground">
          {readOnly ? "Read only: read commands run (GET, HGETALL, SCAN, TTL…), commands that write are refused." : "Changes allowed: every command runs, and is logged."} {limits}
        </p>
      )}
      {family === "kv" && history.length > 0 && (
        <div className="flex flex-wrap gap-1.5">
          {history.map((h) => (
            <button
              key={h}
              type="button"
              onClick={() => {
                setText(h);
                void runQuery(h);
              }}
              className="max-w-full truncate rounded-md border border-line bg-surface-2 px-2 py-0.5 font-mono text-xs text-fg-2 hover:bg-hover hover:text-fg"
            >
              {h}
            </button>
          ))}
        </div>
      )}
      {error && <ErrorBox message={error} />}
      {result && <QueryResultView result={result} />}
    </div>
  );
}

/** A table name as the engine quotes it, for the example query. */
function quoteName(engine: string, schema: string | null, name: string) {
  const q = (s: string) => (engine === "mysql" || engine === "mariadb" || engine === "clickhouse" ? `\`${s.replace(/`/g, "``")}\`` : `"${s.replace(/"/g, '""')}"`);
  const plain = (s: string) => /^[a-z_][a-z0-9_]*$/.test(s);
  const part = (s: string) => (plain(s) ? s : q(s));
  return schema ? `${part(schema)}.${part(name)}` : part(name);
}

function QueryResultView({ result }: { result: ExplorerQueryResult }) {
  const time = `${number.format(result.ms)} ms`;
  if (result.error) {
    return (
      <div className="flex flex-col gap-1.5">
        <p className="text-xs text-muted-foreground">Failed after {time}</p>
        <ErrorBox message={result.error} />
      </div>
    );
  }
  const r = result.result;
  if (!r) return null;
  const status = (text: string) => <p className="text-xs text-muted-foreground tabular-nums">{text}</p>;
  switch (r.kind) {
    case "rows":
      return (
        <div className="flex min-w-0 flex-col gap-2">
          {status(r.truncated ? `First ${count(r.rows.length)} rows · ${time}` : `${count(r.rows.length)} ${r.rows.length === 1 ? "row" : "rows"} · ${time}`)}
          <ResultTable columns={r.columns} rows={r.rows} empty="No rows." />
        </div>
      );
    case "documents":
      return (
        <div className="flex min-w-0 flex-col gap-2">
          {status(`${r.truncated ? "First " : ""}${count(r.documents.length)} ${r.documents.length === 1 ? "document" : "documents"} · ${time}`)}
          <DocumentList documents={r.documents} empty="No documents." />
        </div>
      );
    case "done":
      return (
        <p className="rounded-lg border border-line bg-surface-2 px-3 py-2.5 text-sm text-fg-2">
          {r.message
            ? `Done. ${r.message}.`
            : r.affected === null
              ? "Done."
              : r.affected === 0
                ? "Done. No rows changed."
                : `Done. ${count(r.affected)} ${r.affected === 1 ? "row" : "rows"} changed.`}{" "}
          <span className="text-muted-foreground">{time}</span>
        </p>
      );
    case "value":
    case "text":
      return (
        <div className="flex min-w-0 flex-col gap-2">
          {status(time)}
          <div className="relative">
            <pre className="scrollbar-thin max-h-[32rem] overflow-auto rounded-lg border border-line bg-sunken/60 p-3 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap text-fg">
              {r.kind === "value" ? r.value : r.text}
            </pre>
            <CopyButton value={r.kind === "value" ? r.value : r.text} className="absolute top-2 right-2" />
          </div>
        </div>
      );
  }
}
