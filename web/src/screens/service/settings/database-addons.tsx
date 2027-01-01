import * as React from "react";
import { useRouter } from "@/lib/navigation";
import { Play, Plus, Trash2, TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { CopyField } from "@/components/ui/misc";
import { SecretField } from "@/components/ui/secret-field";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { SwitchRow } from "@/components/ui/switch";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { databaseAddonStatus, setDatabasePooler, promoteDatabaseReplica, startDatabaseReplica, setDatabaseReplicas } from "@/actions/databases";
import { Section, digits } from "./section";
import { cn } from "@/lib/utils";
import type { DatabaseSettingsProps } from "./database-save";

/** One database settings sub-page (storage is rendered by the shared storage section). */
/** Polls how the pooler and the replica are doing, while the page is open. */
function useAddonStatus(serviceId: string, active: boolean) {
  const [status, setStatus] = React.useState<{ pooler: string | null; replicas: { id: string; state: string; lagSeconds: number | null; error?: string | null }[] } | null>(null);
  React.useEffect(() => {
    if (!active) return;
    let stop = false;
    const load = async () => {
      const r = await databaseAddonStatus(serviceId).catch(() => null);
      if (!stop && r?.ok) setStatus(r.data);
    };
    void load();
    const t = setInterval(load, 5000);
    return () => {
      stop = true;
      clearInterval(t);
    };
  }, [serviceId, active]);
  return status;
}

export function PoolingSection(props: DatabaseSettingsProps) {
  const router = useRouter();
  const save = useAction((v: { enabled: boolean; mode: "transaction" | "session"; poolSize: number; maxClients: number }) => setDatabasePooler(props.serviceId, v), {
    onSuccess: () => router.refresh(),
  });
  const p = props.config.pooler;
  const status = useAddonStatus(props.serviceId, !!p?.enabled);
  return (
    <Section
      id="pooling"
      title="Connection pooling"
      description="PgBouncer in front of the database: many app connections share a few real ones. The database keeps running and its URL stays the same; apps opt in with the pooled URL."
      initial={{ enabled: !!p?.enabled, mode: p?.mode ?? ("transaction" as const), poolSize: String(p?.poolSize ?? 20), maxClients: String(p?.maxClients ?? 1000) }}
      onSave={(v) => save.run({ enabled: v.enabled, mode: v.mode, poolSize: Number(v.poolSize) || 20, maxClients: Number(v.maxClients) || 1000 })}
      footerNote={p?.enabled ? (status?.pooler === "running" ? "Running" : status ? "Not running" : undefined) : undefined}
    >
      {(v, set) => (
        <>
          <SwitchRow
            title="Enable connection pooling"
            description="Starts a pooler next to the database. No restart, no data touched."
            checked={v.enabled}
            onCheckedChange={(c) => set({ enabled: c })}
          />
          {v.enabled && (
            <>
              <Field label="Pooled URL" description={`Use \${{${props.refName}.POOLED_DATABASE_URL}} in the app's variables. Run migrations over the direct URL.`}>
                {props.hideSecrets ? <CopyField value={props.poolerUrl} /> : <SecretField value={props.poolerUrl} />}
              </Field>
              <Field
                label="Mode"
                description={
                  v.mode === "transaction"
                    ? "Most efficient. Session features (LISTEN/NOTIFY, session advisory locks, SET for the whole connection) do not work through it."
                    : "Each app connection keeps one database connection while it is open: everything works, with less saving."
                }
              >
                <Select
                  value={v.mode}
                  onValueChange={(m) => set({ mode: m as "transaction" | "session" })}
                  options={[
                    { value: "transaction", label: "Transaction", description: "A connection per transaction" },
                    { value: "session", label: "Session", description: "A connection per app connection" },
                  ]}
                />
              </Field>
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <Field label="Database connections" description="Per database and login.">
                  <Input value={v.poolSize} onChange={(e) => set({ poolSize: digits(e.target.value).slice(0, 3) })} inputMode="numeric" />
                </Field>
                <Field label="App connections" description="The most the pooler accepts.">
                  <Input value={v.maxClients} onChange={(e) => set({ maxClients: digits(e.target.value).slice(0, 5) })} inputMode="numeric" />
                </Field>
              </div>
            </>
          )}
        </>
      )}
    </Section>
  );
}

/** What each engine's replicas do and cost, in the words of the replicas card. */
function replicaFacts(engine: string) {
  switch (engine) {
    case "mysql":
      return {
        how: "it copies the database once (with every user), then follows it by GTID",
        restart: null,
        cost: "Each replica uses as much disk as the database. A replica stopped for longer than the database keeps its binary log (30 days) must be copied again: remove it and add it back.",
      };
    case "mariadb":
      return {
        how: "it copies the database once (with every user), then follows it by GTID",
        restart: "The first replica restarts the database once, for a few seconds, to turn on its binary log.",
        cost: "Each replica uses as much disk as the database. The database keeps 7 days of its binary log for replicas; one stopped for longer must be copied again: remove it and add it back.",
      };
    case "mongodb":
      return {
        how: "it joins the database's replica set, copies it, then follows every change. It takes reads but never votes or becomes the primary",
        restart: "The first replica restarts the database once, for a few seconds, to start its replica set.",
        cost: "Each replica uses as much disk as the database. Connection URLs carry directConnection=true from then on: update URLs you copied before.",
      };
    case "redis":
    case "valkey":
      return {
        how: "it copies the data once, then follows every write",
        restart: null,
        cost: "Each replica holds the whole data set in memory, like the database.",
      };
    default:
      return {
        how: "it copies the database once, then follows every change within about a second",
        restart: null,
        cost: "Each replica uses as much disk as the database. If one stops, the database keeps at most 4 GB of changes for it, so the disk cannot fill up.",
      };
  }
}

function replicaLabel(state: { state: string; lagSeconds: number | null } | undefined) {
  if (!state) return "Checking…";
  if (state.state === "following") return state.lagSeconds ? `Following, ${state.lagSeconds}s behind` : "Following, up to date";
  if (state.state === "copying") return "Copying the database";
  if (state.state === "failed") return "Not running: see its logs";
  return "Not running";
}

export function ReplicaSection(props: DatabaseSettingsProps) {
  const confirm = useConfirm();
  const router = useRouter();
  const save = useAction((instances: { id?: string; serverId: string }[]) => setDatabaseReplicas(props.serviceId, instances), {
    // The saved replicas come back with their numbers: the list shows them with their status.
    onSuccess: () => router.refresh(),
  });
  const saved = props.config.replica?.enabled ? props.config.replica.instances : [];
  const promote = useAction((id: string) => promoteDatabaseReplica(props.serviceId, id), {
    onSuccess: () => router.refresh(),
  });
  const startOne = useAction((id: string) => startDatabaseReplica(props.serviceId, id), {
    onSuccess: () => router.refresh(),
  });
  const status = useAddonStatus(props.serviceId, saved.length > 0);
  const home = props.replicaServers.find((s) => s.home)?.id ?? props.replicaServers[0]?.id ?? "";
  const homeName = props.replicaServers.find((s) => s.home)?.name ?? "the database's server";
  const facts = replicaFacts(props.config.engine);
  return (
    <Section
      key={JSON.stringify(saved)}
      id="replica"
      title="Read replicas"
      description="Live read-only copies of the database, for heavy reads like reports and search. Writes still go to the database, and its URL stays the same."
      initial={{ instances: saved as { id?: string; serverId: string }[] }}
      onSave={async (v) => {
        // MariaDB and MongoDB restart once, the first time, to be ready for replicas.
        if (facts.restart && !props.config.replica?.primed && v.instances.length && props.running) {
          const ok = await confirm({
            title: "Restart the database once?",
            description: `${facts.restart} Replicas start after it.`,
            confirmLabel: "Restart and add",
          });
          if (!ok) return undefined;
        }
        const removed = saved.filter((r) => !v.instances.some((x) => x.id === r.id && x.serverId === r.serverId));
        if (removed.length) {
          const ok = await confirm({
            title: removed.length === 1 ? `Remove replica ${removed[0].id}?` : `Remove ${removed.length} replicas?`,
            description: "Their copies are deleted. Apps reading from them move to the others, or lose the read URL if none are left. The database itself is not touched.",
            confirmLabel: "Remove",
            danger: true,
          });
          if (!ok) return undefined;
        }
        return save.run(v.instances);
      }}
      footerAction={(v, set) => (
        <Button type="button" size="sm" disabled={!home} onClick={() => set({ instances: [...v.instances, { serverId: home }] })}>
          <Plus /> Add replica
        </Button>
      )}
    >
      {(v, set) => (
        <>
          {v.instances.length === 0 ? (
            <p className="text-sm text-muted-foreground">
              No replicas. Add one: {facts.how}. {facts.restart && !props.config.replica?.primed ? facts.restart : "The database keeps running and its data is not touched."}
            </p>
          ) : (
            <div className="flex flex-col divide-y divide-line rounded-xl border border-line">
              {v.instances.map((r, i) => {
                const live = r.id ? status?.replicas.find((x) => x.id === r.id) : undefined;
                const tone = !r.id ? "bg-faint" : live?.state === "following" ? "bg-ok" : live?.state === "copying" || !live ? "bg-info" : "bg-bad";
                return (
                  <div key={r.id ?? `new-${i}`} className="flex flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3 sm:flex-nowrap">
                    <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                      <span className="text-sm font-medium text-fg">{r.id ? `Replica ${r.id}` : "New replica"}</span>
                      <span className="flex items-center gap-1.5 text-xs text-muted-foreground">
                        <span className={cn("size-1.5 flex-none rounded-full", tone)} />
                        {r.id ? replicaLabel(live) : "Starts after you save"}
                      </span>
                      {live?.error && <span className="line-clamp-2 text-xs text-bad">{live.error}</span>}
                    </div>
                    <Select
                      size="sm"
                      aria-label="Server"
                      className="w-full sm:w-56"
                      value={r.serverId}
                      onValueChange={(serverId) => set({ instances: v.instances.map((x, j) => (j === i ? { ...x, serverId } : x)) })}
                      options={props.replicaServers.map((s) => ({
                        value: s.id,
                        label: s.name,
                        disabled: !s.linked,
                        description: s.home
                          ? "The database's server"
                          : s.linked
                            ? "Over the private network"
                            : `Not on a private network with ${homeName}. Add it under Servers → ${s.name} → Private network.`,
                      }))}
                    />
                    {/* Stopped by hand (Docker then leaves it stopped) or failed: start it again. */}
                    {r.id && props.running && (live?.state === "stopped" || live?.state === "failed") && saved.some((x) => x.id === r.id && x.serverId === r.serverId) && (
                      <Button type="button" size="sm" loading={startOne.pending} onClick={() => startOne.run(r.id!)}>
                        <Play /> Start
                      </Button>
                    )}
                    {r.id && saved.some((x) => x.id === r.id && x.serverId === r.serverId) && (
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        loading={promote.pending}
                        onClick={async () => {
                          if (
                            await confirm({
                              title: `Make replica ${r.id} the database?`,
                              description: `For when the database's server is lost. The database stops (if its server answers) and starts again on ${props.replicaServers.find((s) => s.id === r.serverId)?.name ?? "the replica's server"} with this replica's data: changes it had not received yet are lost. The old data stays in its volume. Other replicas copy the new database again; public access of the pooler and replicas is turned off.`,
                              confirmLabel: "Promote",
                              danger: true,
                            })
                          )
                            promote.run(r.id!);
                        }}
                      >
                        Promote
                      </Button>
                    )}
                    <Button type="button" size="sm" variant="ghost" aria-label="Remove replica" onClick={() => set({ instances: v.instances.filter((_, j) => j !== i) })}>
                      <Trash2 />
                    </Button>
                  </div>
                );
              })}
            </div>
          )}
          {v.instances.length > 0 && (
            <>
              <Field
                label="Read URL"
                description={`Use \${{${props.refName}.READ_DATABASE_URL}} for reads: it spreads them over every replica. Writes to it are refused; send them to the database URL.`}
              >
                {props.hideSecrets ? <CopyField value={props.replicaUrl} /> : <SecretField value={props.replicaUrl} />}
              </Field>
              <p className="text-xs leading-relaxed text-muted-foreground">
                One replica only: <code className="font-mono">{`\${{${props.refName}.READ_DATABASE_URL_${v.instances.find((r) => r.id)?.id ?? "1"}}}`}</code> and so on.
                {v.instances.some((r) => r.serverId !== home) &&
                  ` Replicas on another server reach the database over the private network, and apps on ${homeName} reach them the same way.`}
              </p>
              <p className="flex items-start gap-1.5 rounded-xl bg-surface-2 px-3 py-2.5 text-xs leading-relaxed text-muted-foreground">
                <TriangleAlert className="mt-px size-3.5 flex-none text-warn" />
                {facts.cost}
              </p>
            </>
          )}
        </>
      )}
    </Section>
  );
}
