import * as React from "react";
import { Database, GitBranch, Play, RotateCw, ShieldAlert, Table2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useConfirm } from "@/components/ui/confirm";
import { Badge, Card, CardHeader, EmptyState } from "@/components/ui/misc";
import { Select } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Tab, Tabs, TabsList } from "@/components/ui/tabs";
import { cn, formatBytes } from "@/lib/utils";
import { explorerOverview } from "@/actions/database-explorer";
import type { ExplorerOverview } from "@/lib/api-types";
import { type Family, count } from "./data-parts";
import { kvDatabases, KvBrowser } from "./kv-browser";
import { TableBrowser } from "./table-browser";
import { QueryPanel } from "./query-panel";

export function DataBrowser({
  serviceId,
  serviceName,
  engine,
  running,
  error,
  initial,
  mainDatabase,
  branches = [],
  canWrite = true,
}: {
  serviceId: string;
  serviceName: string;
  engine: string;
  running: boolean;
  error: string | null;
  initial: ExplorerOverview | null;
  mainDatabase?: string;
  /** Branches of this database: each is a database (or a Redis database number) of the same server. */
  branches?: { name: string; database: string; copies?: { original: string; database: string }[] }[];
  /** May change the data (manage services); otherwise the page stays read only. */
  canWrite?: boolean;
}) {
  const confirm = useConfirm();
  const [readOnly, setReadOnly] = React.useState(true);
  const [tab, setTab] = React.useState<"browse" | "query">("browse");
  const [overview, setOverview] = React.useState(initial);
  const [loadError, setLoadError] = React.useState(error);
  const [loading, setLoading] = React.useState(false);
  // Opened while the database was stopped: once it runs, the page refresh brings the tables.
  if (!overview && initial) {
    setOverview(initial);
    setLoadError(null);
  }
  const family: Family = overview?.family ?? (engine === "mongodb" ? "mongo" : engine === "redis" || engine === "valkey" ? "kv" : "sql");

  const load = async (database: string | null) => {
    setLoading(true);
    const res = await explorerOverview(serviceId, database).catch((e: Error) => ({ ok: false as const, error: e.message }));
    setLoading(false);
    if (res.ok) {
      setOverview(res.data);
      setLoadError(null);
    } else setLoadError(res.error);
  };

  const toggleReadOnly = async (on: boolean) => {
    if (on) return setReadOnly(true);
    const ok = await confirm({
      title: "Allow changes?",
      description:
        family === "kv"
          ? "Commands can then write and delete keys. Each command you run is written to the activity log."
          : family === "mongo"
            ? "Insert, update and delete become available, and pipelines may write with $out and $merge. Each operation you run is written to the activity log."
            : "Queries can then add, change and delete rows, and change or drop tables. Each query you run is written to the activity log.",
      confirmLabel: "Allow changes",
      danger: true,
    });
    if (ok) setReadOnly(false);
  };

  // Branch databases are picked as branches, not among the databases of the main data.
  const branchDatabases = new Set(branches.flatMap((b) => [b.database, ...(b.copies ?? []).map((c) => c.database)]));
  const branch = branches.find((b) => b.database === overview?.database || b.copies?.some((c) => c.database === overview?.database)) ?? null;
  const databases = (overview?.databases ?? []).filter((d) => !branchDatabases.has(d.name));
  const databaseLabel = (d: { name: string; size: number | null }) =>
    family === "kv" ? `Database ${d.name}${d.size ? ` · ${count(d.size)} ${d.size === 1 ? "key" : "keys"}` : ""}` : d.name;

  return (
    <div className="flex flex-col gap-4">
      <Card>
        <CardHeader
          title="Data"
          description={`Browse and query the data inside ${serviceName}. Read only mode keeps it safe from changes.`}
          actions={
            running &&
            overview &&
            canWrite && (
              <div className="flex items-center gap-2.5">
                {!readOnly && (
                  <Badge tone="warn">
                    <ShieldAlert /> Changes allowed
                  </Badge>
                )}
                <label className="flex cursor-pointer items-center gap-2 text-sm font-medium text-fg-2">
                  <Switch checked={readOnly} onCheckedChange={(v) => void toggleReadOnly(v)} aria-label="Read only" />
                  Read only
                </label>
              </div>
            )
          }
        />
        {!running ? (
          <EmptyState icon={<Database />} title="The database is not running" description="The data is read from the running database. Start it to browse and query it." />
        ) : !overview ? (
          <div className="flex flex-col items-start gap-3 px-5 py-4">
            <p className="text-sm whitespace-pre-wrap text-bad">{loadError ?? "Could not read the database."}</p>
            <Button size="sm" loading={loading} onClick={() => void load(null)}>
              <RotateCw /> Try again
            </Button>
          </div>
        ) : (
          <Tabs value={tab} onValueChange={(v) => setTab(v as "browse" | "query")}>
            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-2.5 sm:px-5">
              <TabsList>
                <Tab value="browse">
                  <Table2 /> Browse
                </Tab>
                <Tab value="query">
                  <Play /> Query
                </Tab>
              </TabsList>
              <div className="flex flex-wrap items-center gap-2">
                {branches.length > 0 && (
                  <Select
                    size="sm"
                    aria-label="Branch"
                    className="w-auto min-w-36 max-w-full"
                    value={branch ? `branch:${branch.name}` : "main"}
                    onValueChange={(v) => {
                      const next = branches.find((b) => `branch:${b.name}` === v);
                      void load(next ? next.database : (mainDatabase ?? null));
                    }}
                    options={[
                      { value: "main", label: "Main data", description: serviceName, icon: <Database className="size-3.5" /> },
                      ...branches.map((b) => ({ value: `branch:${b.name}`, label: b.name, description: "Branch", icon: <GitBranch className="size-3.5" /> })),
                    ]}
                  />
                )}
                {branch && !!branch.copies?.length && (
                  <Select
                    size="sm"
                    aria-label="Branch database"
                    className="w-auto min-w-40 max-w-full"
                    value={overview.database}
                    onValueChange={(v) => void load(v)}
                    options={[
                      { value: branch.database, label: mainDatabase ?? branch.database, description: branch.database },
                      ...branch.copies.map((c) => ({ value: c.database, label: c.original, description: c.database })),
                    ]}
                  />
                )}
                {!branch && (databases.length > 1 || family === "kv") && (
                  <Select
                    size="sm"
                    aria-label="Database"
                    className="w-auto min-w-40 max-w-full"
                    value={overview.database}
                    onValueChange={(v) => void load(v)}
                    options={(family === "kv" ? kvDatabases(databases).filter((d) => !branchDatabases.has(d.name)) : databases).map((d) => ({
                      value: d.name,
                      label: databaseLabel(d),
                      description: family !== "kv" && d.size ? formatBytes(d.size) : undefined,
                    }))}
                  />
                )}
              </div>
            </div>
            {loadError && <p className="border-b border-line px-5 py-2.5 text-sm text-bad">{loadError}</p>}
            <div className={cn(loading && "pointer-events-none opacity-60 transition-opacity")}>
              {tab === "browse" ? (
                family === "kv" ? (
                  <KvBrowser key={`kv-${overview.database}`} serviceId={serviceId} database={overview.database} />
                ) : (
                  <TableBrowser
                    key={`${family}-${overview.database}`}
                    serviceId={serviceId}
                    overview={overview}
                    family={family}
                    readOnly={readOnly}
                    onRefresh={() => void load(overview.database)}
                  />
                )
              ) : (
                <QueryPanel key={`q-${overview.database}`} serviceId={serviceId} engine={engine} family={family} overview={overview} readOnly={readOnly} />
              )}
            </div>
          </Tabs>
        )}
      </Card>
      <p className="px-1 text-xs leading-relaxed text-muted-foreground">
        Like the console, this page needs the console permission{canWrite ? "" : "; changing the data also needs the permission to manage services"}. Queries run as Serve&apos;s
        own login, stop after 30 seconds and show up to 1,000 rows.
      </p>
    </div>
  );
}
