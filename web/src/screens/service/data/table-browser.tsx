import * as React from "react";
import { Eye, FileJson, KeyRound, RotateCw, Search, Table2, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Badge, EmptyState } from "@/components/ui/misc";
import { Select } from "@/components/ui/select";
import { Combobox } from "@/components/ui/combobox";
import { Tab, Tabs, TabsList } from "@/components/ui/tabs";
import { cn, formatBytes } from "@/lib/utils";
import { explorerSaveChanges, explorerRows, explorerStructure } from "@/actions/database-explorer";
import type { DocumentsPage, ExplorerOverview, RowsPage, Structure } from "@/lib/api-types";
import { EditableGrid, type GridChanges } from "./editable-grid";
import { type Family, type TableRef, count, number, useRead, ErrorBox, TableSkeleton, ResultTable, Pager } from "./data-parts";
import { DocumentsView } from "./documents";

type FilterOp = "eq" | "ne" | "lt" | "le" | "gt" | "ge" | "contains" | "null" | "notnull";

/* ------------------------------------------------------------ Tables and collections */

export function TableBrowser({
  serviceId,
  overview,
  family,
  readOnly,
  onRefresh,
}: {
  serviceId: string;
  overview: ExplorerOverview;
  family: Family;
  readOnly: boolean;
  onRefresh: () => void;
}) {
  const tables = overview.tables;
  const [selected, setSelected] = React.useState<TableRef | null>(tables[0] ? { schema: tables[0].schema, name: tables[0].name } : null);
  const [search, setSearch] = React.useState("");
  const keyOf = (t: TableRef) => `${t.schema ?? ""}\u0000${t.name}`;
  const shown = tables.filter((t) => !search || t.name.toLowerCase().includes(search.toLowerCase()));
  const schemas = [...new Set(shown.map((t) => t.schema))];
  const noun = family === "mongo" ? "collection" : "table";
  const current = selected ? tables.find((t) => keyOf(t) === keyOf(selected)) : undefined;

  if (!tables.length) {
    return (
      <EmptyState
        icon={<Table2 />}
        title={`No ${noun}s in ${overview.database}`}
        description={family === "mongo" ? "Collections appear here once they have documents." : "Tables appear here once they are created, for example from the Query tab."}
        action={
          <Button size="sm" onClick={onRefresh}>
            <RotateCw /> Refresh
          </Button>
        }
      />
    );
  }

  return (
    <div className="grid @3xl/page:grid-cols-[15rem_minmax(0,1fr)]">
      <aside className="hidden max-h-[44rem] flex-col border-r border-line @3xl/page:flex">
        <div className="flex items-center gap-1.5 border-b border-line p-2">
          <div className="relative min-w-0 flex-1">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-faint" />
            <Input value={search} onChange={(e) => setSearch(e.target.value)} placeholder={`Find a ${noun}`} className="h-8 pl-8 text-sm" aria-label={`Find a ${noun}`} />
          </div>
          <Button size="icon-sm" variant="ghost" onClick={onRefresh} aria-label={`Refresh the ${noun}s`} title="Refresh">
            <RotateCw />
          </Button>
        </div>
        <nav className="scrollbar-thin flex-1 overflow-y-auto p-1.5">
          {schemas.map((schema) => (
            <div key={schema ?? ""} className="mb-1">
              {schema !== null && overview.schemas.length > 1 && <p className="px-2 pt-2 pb-1 text-xs font-medium text-faint">{schema}</p>}
              {shown
                .filter((t) => t.schema === schema)
                .map((t) => {
                  const active = !!selected && keyOf(t) === keyOf(selected);
                  return (
                    <button
                      key={keyOf(t)}
                      type="button"
                      onClick={() => setSelected({ schema: t.schema, name: t.name })}
                      className={cn(
                        "flex w-full min-w-0 items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm transition-colors",
                        active ? "bg-primary-soft text-primary-strong" : "text-fg-2 hover:bg-hover hover:text-fg",
                      )}
                    >
                      {t.kind.includes("view") ? (
                        <Eye className="size-3.5 flex-none opacity-60" />
                      ) : family === "mongo" ? (
                        <FileJson className="size-3.5 flex-none opacity-60" />
                      ) : (
                        <Table2 className="size-3.5 flex-none opacity-60" />
                      )}
                      <span className="min-w-0 flex-1 truncate font-mono text-xs">{t.name}</span>
                      {t.rows !== null && <span className="flex-none text-xs text-faint tabular-nums">{compact(t.rows)}</span>}
                    </button>
                  );
                })}
            </div>
          ))}
          {!shown.length && <p className="px-2 py-3 text-sm text-muted-foreground">No {noun} matches.</p>}
        </nav>
      </aside>
      <div className="min-w-0">
        <div className="border-b border-line p-3 @3xl/page:hidden">
          <Combobox
            size="sm"
            value={selected ? keyOf(selected) : null}
            onValueChange={(v) => {
              const t = tables.find((x) => keyOf(x) === v);
              if (t) setSelected({ schema: t.schema, name: t.name });
            }}
            placeholder={`Find a ${noun}`}
            options={tables.map((t) => ({
              value: keyOf(t),
              label: t.schema && overview.schemas.length > 1 ? `${t.schema}.${t.name}` : t.name,
              description: t.rows !== null ? `${count(t.rows)} rows` : undefined,
            }))}
          />
        </div>
        {selected && current ? (
          <TableView
            key={keyOf(selected)}
            serviceId={serviceId}
            database={overview.database}
            table={selected}
            family={family}
            info={current}
            showSchema={overview.schemas.length > 1}
            readOnly={readOnly}
            editable={overview.engine !== "clickhouse"}
          />
        ) : (
          <EmptyState icon={<Table2 />} title={`Choose a ${noun}`} />
        )}
      </div>
    </div>
  );
}

/** Large counts in a few characters, for the table list. */
function compact(n: number) {
  return n < 10_000 ? number.format(n) : new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 }).format(n);
}

function TableView({
  serviceId,
  database,
  table,
  family,
  info,
  showSchema,
  readOnly,
  editable,
}: {
  serviceId: string;
  database: string;
  table: TableRef;
  family: Family;
  info: ExplorerOverview["tables"][number];
  showSchema: boolean;
  readOnly: boolean;
  /** Rows of this engine can be changed one value at a time. */
  editable: boolean;
}) {
  const [view, setView] = React.useState<"rows" | "structure">("rows");
  const [structure, loadStructure] = useRead<Structure>();
  const ref = React.useMemo(() => ({ database, schema: table.schema, table: table.name }), [database, table.schema, table.name]);

  React.useEffect(() => {
    void loadStructure(() => explorerStructure(serviceId, ref));
  }, [serviceId, ref, loadStructure]);

  return (
    <div className="flex min-w-0 flex-col">
      <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-4 pt-4 sm:px-5">
        <div className="flex min-w-0 flex-col gap-0.5">
          <h4 className="min-w-0 font-mono text-sm font-medium break-all text-fg">
            {showSchema && table.schema ? <span className="text-muted-foreground">{table.schema}.</span> : null}
            {table.name}
          </h4>
          <p className="text-xs text-muted-foreground">
            {[info.kind, info.rows !== null ? `about ${count(info.rows)} ${family === "mongo" ? "documents" : "rows"}` : null, info.bytes ? formatBytes(info.bytes) : null]
              .filter(Boolean)
              .join(" · ")}
          </p>
        </div>
        <Tabs value={view} onValueChange={(v) => setView(v as "rows" | "structure")}>
          <TabsList>
            <Tab value="rows">{family === "mongo" ? "Documents" : "Rows"}</Tab>
            <Tab value="structure">Structure</Tab>
          </TabsList>
        </Tabs>
      </div>
      {view === "rows" ? (
        family === "mongo" ? (
          <DocumentsView serviceId={serviceId} reference={ref} readOnly={readOnly} />
        ) : (
          <RowsView
            serviceId={serviceId}
            reference={ref}
            structure={structure.data}
            structureLoaded={!!structure.data || !!structure.error}
            readOnly={readOnly}
            editable={editable && !info.kind.includes("view")}
          />
        )
      ) : (
        <StructureView state={structure} family={family} />
      )}
    </div>
  );
}

const FILTER_LABELS: { value: FilterOp; label: string }[] = [
  { value: "eq", label: "equals" },
  { value: "ne", label: "is not" },
  { value: "contains", label: "contains" },
  { value: "lt", label: "less than" },
  { value: "le", label: "at most" },
  { value: "gt", label: "more than" },
  { value: "ge", label: "at least" },
  { value: "null", label: "is NULL" },
  { value: "notnull", label: "is not NULL" },
];

/** Types whose values show as hex or text that would not write back as they read (the server checks too). */

function RowsView({
  serviceId,
  reference,
  structure,
  structureLoaded,
  readOnly,
  editable,
}: {
  serviceId: string;
  reference: { database: string; schema: string | null; table: string };
  structure: Structure | null;
  /** Rows wait for it: without a sort they are in primary key order, so a changed row stays in its place. */
  structureLoaded: boolean;
  readOnly: boolean;
  editable: boolean;
}) {
  const columns = structure?.columns.map((c) => c.name) ?? [];
  const keyOrder = (structure?.columns ?? []).filter((c) => c.primaryKey).map((c) => c.name);
  const orderKey = keyOrder.join("\u0000");
  const [page, setPage] = React.useState(0);
  const [sort, setSort] = React.useState<{ column: string; desc: boolean } | null>(null);
  const [filter, setFilter] = React.useState<{ column: string; op: FilterOp; value: string } | null>(null);
  const [draft, setDraft] = React.useState<{ column: string; op: FilterOp; value: string }>({ column: "", op: "eq", value: "" });
  const [rows, loadRows] = useRead<RowsPage | DocumentsPage>();
  const [reload, setReload] = React.useState(0);

  React.useEffect(() => {
    void reload;
    if (!structureLoaded) return;
    const order = orderKey ? orderKey.split("\u0000") : [];
    void loadRows(() => explorerRows(serviceId, { ...reference, page, sort, filter, order }));
  }, [serviceId, reference, page, sort, filter, loadRows, reload, structureLoaded, orderKey]);

  const data = rows.data && "rows" in rows.data ? rows.data : null;
  const shownColumns = data?.columns.length ? data.columns : columns;
  const column = draft.column || shownColumns[0] || "";
  const needsValue = draft.op !== "null" && draft.op !== "notnull";
  const [changed, setDirty] = React.useState(false);
  const grid = editable && !readOnly && structure && data;
  // Read only turned back on drops the grid and its unsaved changes: they no longer hold the page.
  const dirty = changed && !!grid;
  const saveChanges = async (changes: GridChanges) => {
    const res = await explorerSaveChanges(serviceId, { ...reference, ...changes }).catch((e: Error) => ({ ok: false as const, error: e.message }));
    if (!res.ok) return res.error;
    setDirty(false);
    setReload((n) => n + 1);
    return null;
  };
  const apply = () => {
    if (!column) return;
    setPage(0);
    setFilter({ column, op: draft.op, value: draft.value });
  };

  return (
    <div className="flex min-w-0 flex-col gap-3 p-4 sm:p-5">
      <form
        className="flex flex-wrap items-center gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          apply();
        }}
      >
        <Select
          size="sm"
          aria-label="Column"
          className="w-auto max-w-full min-w-32 flex-1 sm:flex-none"
          value={column || null}
          placeholder="Column"
          onValueChange={(v) => setDraft((d) => ({ ...d, column: v }))}
          options={shownColumns.map((c) => ({ value: c, label: c }))}
        />
        <Select
          size="sm"
          aria-label="Condition"
          className="w-auto min-w-28"
          value={draft.op}
          onValueChange={(v) => setDraft((d) => ({ ...d, op: v as FilterOp }))}
          options={FILTER_LABELS}
        />
        {needsValue && (
          <Input
            value={draft.value}
            onChange={(e) => setDraft((d) => ({ ...d, value: e.target.value }))}
            placeholder="Value"
            className="h-8 min-w-32 flex-1 text-sm"
            aria-label="Value"
          />
        )}
        <Button size="sm" type="submit" disabled={!column || dirty} title={dirty ? "Save or discard your changes first" : undefined}>
          Filter
        </Button>
        {filter && (
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              setFilter(null);
              setPage(0);
            }}
          >
            <X /> Clear
          </Button>
        )}
        <Button
          size="icon-sm"
          variant="ghost"
          className="ml-auto"
          onClick={() => setReload((n) => n + 1)}
          disabled={dirty}
          aria-label="Refresh the rows"
          title={dirty ? "Save or discard your changes first" : "Refresh"}
        >
          <RotateCw className={cn(rows.loading && "animate-spin")} />
        </Button>
      </form>
      {filter && (
        <p className="text-xs text-muted-foreground">
          Rows where <span className="font-mono text-fg-2">{filter.column}</span> {FILTER_LABELS.find((f) => f.value === filter.op)?.label}
          {filter.op !== "null" && filter.op !== "notnull" && (
            <>
              {" "}
              <span className="font-mono text-fg-2">{JSON.stringify(filter.value)}</span>
            </>
          )}
        </p>
      )}
      {rows.error ? (
        <ErrorBox message={rows.error} />
      ) : !data ? (
        <TableSkeleton />
      ) : (
        <>
          {grid ? (
            <EditableGrid
              columns={shownColumns}
              structure={structure}
              rows={data.rows}
              loading={rows.loading}
              sort={sort}
              onSort={
                dirty
                  ? undefined
                  : (c) => {
                      setPage(0);
                      setSort((s) => (s?.column !== c ? { column: c, desc: false } : s.desc ? null : { column: c, desc: true }));
                    }
              }
              empty={filter ? "No rows match the filter." : "This table has no rows."}
              onSave={saveChanges}
              onDirty={setDirty}
            />
          ) : (
            <ResultTable
              columns={shownColumns}
              rows={data.rows}
              loading={rows.loading}
              sort={sort}
              onSort={(c) => {
                setPage(0);
                setSort((s) => (s?.column !== c ? { column: c, desc: false } : s.desc ? null : { column: c, desc: true }));
              }}
              empty={filter ? "No rows match the filter." : "This table has no rows."}
            />
          )}
          {data.truncated && <p className="text-xs text-warn">Some values were too large and the page was cut short. Use the Query tab to choose fewer columns.</p>}
          <Pager page={page} shown={data.rows.length} total={data.total} capped={data.totalCapped} loading={rows.loading || dirty} onPage={setPage} noun="rows" />
        </>
      )}
    </div>
  );
}

function StructureView({ state, family }: { state: { data: Structure | null; error: string | null; loading: boolean }; family: Family }) {
  if (state.error) {
    return (
      <div className="p-4 sm:p-5">
        <ErrorBox message={state.error} />
      </div>
    );
  }
  if (!state.data) {
    return (
      <div className="p-4 sm:p-5">
        <TableSkeleton />
      </div>
    );
  }
  const { columns, indexes } = state.data;
  return (
    <div className="flex min-w-0 flex-col gap-5 p-4 sm:p-5">
      <section className="flex min-w-0 flex-col gap-2">
        <h5 className="text-sm font-medium text-fg">{family === "mongo" ? "Fields" : "Columns"}</h5>
        {family === "mongo" && <p className="text-xs text-muted-foreground">Seen in the first 100 documents, with their types.</p>}
        <div className="scrollbar-thin overflow-x-auto rounded-lg border border-line">
          <table className="w-full min-w-max text-sm">
            <thead className="bg-surface-2 text-left text-xs text-muted-foreground">
              <tr>
                <th className="px-3 py-2 font-medium">Name</th>
                <th className="px-3 py-2 font-medium">Type</th>
                {family !== "mongo" && <th className="px-3 py-2 font-medium">Null</th>}
                {family !== "mongo" && <th className="px-3 py-2 font-medium">Default</th>}
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {columns.map((c) => (
                <tr key={c.name}>
                  <td className="px-3 py-2 font-mono text-xs text-fg">
                    <span className="flex items-center gap-2">
                      {c.name}
                      {c.primaryKey && (
                        <Badge tone="accent">
                          <KeyRound /> {family === "mongo" ? "id" : "primary key"}
                        </Badge>
                      )}
                    </span>
                  </td>
                  <td className="px-3 py-2 font-mono text-xs text-fg-2">{c.type}</td>
                  {family !== "mongo" && <td className="px-3 py-2 text-fg-2">{c.nullable ? "yes" : "no"}</td>}
                  {family !== "mongo" && <td className="max-w-80 truncate px-3 py-2 font-mono text-xs text-muted-foreground">{c.default ?? ""}</td>}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        {!columns.length && <p className="text-sm text-muted-foreground">No {family === "mongo" ? "documents to read fields from" : "columns"}.</p>}
      </section>
      <section className="flex min-w-0 flex-col gap-2">
        <h5 className="text-sm font-medium text-fg">{indexes.some((i) => ["Primary key", "Sorting key", "Partition key"].includes(i.name)) ? "Keys and indexes" : "Indexes"}</h5>
        {indexes.length ? (
          <ul className="divide-y divide-line rounded-lg border border-line">
            {indexes.map((i) => (
              <li key={i.name} className="flex flex-col gap-1 px-3 py-2.5">
                <span className="flex flex-wrap items-center gap-2">
                  <span className="font-mono text-xs font-medium text-fg">{i.name}</span>
                  {i.primary ? <Badge tone="accent">primary</Badge> : i.unique ? <Badge tone="info">unique</Badge> : null}
                </span>
                <code className="font-mono text-xs break-all text-muted-foreground">{i.definition}</code>
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-sm text-muted-foreground">No indexes.</p>
        )}
      </section>
    </div>
  );
}
