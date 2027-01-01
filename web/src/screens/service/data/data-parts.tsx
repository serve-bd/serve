import * as React from "react";
import { ArrowDown, ArrowUp, ChevronLeft, ChevronRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogBody, DialogContent, DialogHeader } from "@/components/ui/dialog";
import { CopyButton, Skeleton } from "@/components/ui/misc";
import { cn } from "@/lib/utils";
import type { ActionResult } from "@/lib/call-action";
import type { Cell, ExplorerOverview } from "@/lib/api-types";

export type Family = ExplorerOverview["family"];

export type TableRef = { schema: string | null; name: string };

const PAGE_SIZE = 50;

export const number = new Intl.NumberFormat("en-US");

export const count = (n: number | null | undefined) => (n === null || n === undefined ? "" : number.format(n));

/** Runs server reads in order: an answer to an older request is dropped. */
export function useRead<T>() {
  const [state, setState] = React.useState<{ data: T | null; error: string | null; loading: boolean }>({ data: null, error: null, loading: false });
  const seq = React.useRef(0);
  const run = React.useCallback(async (request: () => Promise<ActionResult<T>>) => {
    const id = ++seq.current;
    setState((s) => ({ ...s, loading: true }));
    let res: ActionResult<T>;
    try {
      res = await request();
    } catch (e) {
      res = { ok: false, error: (e as Error).message || "The request failed." };
    }
    if (id !== seq.current) return null;
    setState(res.ok ? { data: res.data, error: null, loading: false } : { data: null, error: res.error, loading: false });
    return res.ok ? res.data : null;
  }, []);
  const clear = React.useCallback(() => {
    seq.current++;
    setState({ data: null, error: null, loading: false });
  }, []);
  return [state, run, clear] as const;
}

/* ------------------------------------------------------------- Shared pieces */

export function ErrorBox({ message }: { message: string }) {
  return <pre className="rounded-lg border border-bad/30 bg-bad-soft px-3 py-2.5 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap text-bad">{message}</pre>;
}

export function TableSkeleton() {
  return (
    <div className="flex flex-col gap-2 rounded-lg border border-line p-3">
      {[0, 1, 2, 3, 4].map((i) => (
        <Skeleton key={i} className={cn("h-5", i === 0 ? "w-1/2" : "w-full")} />
      ))}
    </div>
  );
}

export function Pager({
  page,
  shown,
  total,
  capped,
  loading,
  onPage,
  noun,
}: {
  page: number;
  shown: number;
  total: number | null;
  capped: boolean;
  loading: boolean;
  onPage: (page: number) => void;
  noun: string;
}) {
  const from = page * PAGE_SIZE;
  const more = total === null ? shown === PAGE_SIZE : capped || from + shown < total;
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
      <span className="tabular-nums">
        {shown ? `${count(from + 1)}–${count(from + shown)}` : "0"}
        {total !== null && ` of ${count(total)}${capped ? "+" : ""} ${noun}`}
      </span>
      <span className="flex items-center gap-1">
        <Button size="xs" variant="ghost" disabled={page === 0 || loading} onClick={() => onPage(page - 1)} aria-label="Previous page">
          <ChevronLeft /> Previous
        </Button>
        <Button size="xs" variant="ghost" disabled={!more || loading} onClick={() => onPage(page + 1)} aria-label="Next page">
          Next <ChevronRight />
        </Button>
      </span>
    </div>
  );
}

/** Rows in a box that scrolls on its own; a click on a value shows all of it (and changes it, where it can). */
export function ResultTable({
  columns,
  rows,
  loading,
  sort,
  onSort,
  empty,
  first,
}: {
  columns: string[];
  rows: Cell[][];
  loading?: boolean;
  sort?: { column: string; desc: boolean } | null;
  onSort?: (column: string) => void;
  empty: string;
  /** Pairs and lists: the first column is a label (field, index), not data. */
  first?: "label";
}) {
  const [open, setOpen] = React.useState<{ column: string; value: Cell; row: Cell[] } | null>(null);
  return (
    <>
      <div className={cn("scrollbar-thin max-h-[36rem] overflow-auto rounded-lg border border-line transition-opacity", loading && "opacity-60")}>
        <table className="w-max min-w-full border-separate border-spacing-0 text-xs">
          <thead>
            <tr>
              {columns.map((c, i) => {
                const sorted = sort?.column === c ? sort : null;
                return (
                  <th
                    key={`${i}-${c}`}
                    className="sticky top-0 z-10 border-b border-line bg-surface-2 px-3 py-2 text-left font-medium whitespace-nowrap text-fg-2"
                    aria-sort={sorted ? (sorted.desc ? "descending" : "ascending") : undefined}
                  >
                    {onSort ? (
                      <button type="button" onClick={() => onSort(c)} className="flex items-center gap-1 font-mono hover:text-fg">
                        {c}
                        {sorted ? sorted.desc ? <ArrowDown className="size-3" /> : <ArrowUp className="size-3" /> : null}
                      </button>
                    ) : (
                      <span className="font-mono">{c}</span>
                    )}
                  </th>
                );
              })}
            </tr>
          </thead>
          <tbody>
            {rows.map((row, r) => (
              <tr key={r} className="hover:bg-hover/60">
                {columns.map((c, i) => {
                  const v = row[i] ?? null;
                  return (
                    <td key={`${i}-${c}`} className="border-b border-line/70 p-0">
                      <button
                        type="button"
                        onClick={() => setOpen({ column: c, value: v, row })}
                        className={cn(
                          "block max-w-[22rem] min-w-0 truncate px-3 py-1.5 text-left font-mono",
                          v === null ? "text-faint italic" : first === "label" && i === 0 ? "text-muted-foreground" : "text-fg",
                        )}
                        title={v !== null && v.length > 40 ? "Show all" : undefined}
                      >
                        {v === null ? "NULL" : v === "" ? " " : v.replace(/\n/g, "↵ ")}
                      </button>
                    </td>
                  );
                })}
              </tr>
            ))}
          </tbody>
        </table>
        {!rows.length && <p className="px-3 py-6 text-center text-sm text-muted-foreground">{empty}</p>}
      </div>
      {open && <ValueDialog title={open.column} value={open.value} onClose={() => setOpen(null)} />}
    </>
  );
}

function ValueDialog({ title, value, onClose }: { title: string; value: Cell; onClose: () => void }) {
  const pretty = React.useMemo(() => {
    if (value === null) return null;
    const t = value.trim();
    if ((t.startsWith("{") && t.endsWith("}")) || (t.startsWith("[") && t.endsWith("]"))) {
      try {
        return JSON.stringify(JSON.parse(t), null, 2);
      } catch {}
    }
    return value;
  }, [value]);
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent size="lg">
        <DialogHeader title={<span className="font-mono break-all">{title}</span>} description={value === null ? "NULL" : `${count(value.length)} characters`} />
        <DialogBody className="flex flex-col gap-2">
          {pretty !== null && (
            <pre className="scrollbar-thin max-h-[60vh] overflow-auto rounded-lg border border-line bg-sunken p-3 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap text-fg">
              {pretty}
            </pre>
          )}
          {pretty !== null && (
            <div className="flex justify-end">
              <CopyButton value={value ?? ""} label="Copy the value" />
            </div>
          )}
        </DialogBody>
      </DialogContent>
    </Dialog>
  );
}
