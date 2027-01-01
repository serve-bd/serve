import * as React from "react";
import { typedServiceName } from "@/lib/service-name";
import { useRouter } from "@/lib/navigation";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { ServiceIcon } from "@/components/service-icon";
import { useAction } from "@/hooks/use-action";
import { createDatabaseService } from "@/actions/services";
import { cn } from "@/lib/utils";
import type { DbEngine } from "@/lib/service-types";
import { type Props, FormShell } from "./form-parts";

export function DatabaseForm({ props, onBack, initialEngine }: { props: Props; onBack: () => void; initialEngine?: DbEngine }) {
  const router = useRouter();
  const [engine, setEngine] = React.useState<DbEngine>(initialEngine ?? "postgres");
  const info = props.engines.find((e) => e.engine === engine)!;
  const [version, setVersion] = React.useState(info.defaultVersion);
  // The defaults are filled in, not only hinted: what you see is what gets made.
  // Kept data picked on the canvas ("Start a database on it").
  const preset = props.kept?.find((k) => k.id === props.initialKept) ?? null;
  const [name, setName] = React.useState(preset?.name ?? info.label.toLowerCase());
  const [username, setUsername] = React.useState(info.defaultUser);
  const [database, setDatabase] = React.useState(info.defaultDatabase);
  const pickEngine = (e: DbEngine) => {
    const next = props.engines.find((x) => x.engine === e)!;
    // Values still at the old engine's defaults follow the new engine.
    if (name === info.label.toLowerCase()) setName(next.label.toLowerCase());
    if (username === info.defaultUser) setUsername(next.defaultUser);
    if (database === info.defaultDatabase) setDatabase(next.defaultDatabase);
    setEngine(e);
    setVersion(next.defaultVersion);
  };
  const kept = props.kept ?? [];
  const [from, setFrom] = React.useState(preset?.id ?? "new");
  const keptRow = kept.find((k) => k.id === from) ?? null;
  const keptInfo = keptRow ? props.engines.find((e) => e.engine === keptRow.engine) : null;
  const { run, pending } = useAction(createDatabaseService, {
    refresh: false,
    onSuccess: (d) => router.push(`/projects/${props.projectId}/services/${d.id}`),
  });
  return (
    <FormShell
      title="Add a database"
      description={
        keptRow ? "It starts on the kept data, with the user and password it had." : "A strong password is generated for you. Other services reach it on the private network."
      }
      onBack={onBack}
      onSubmit={() =>
        run(
          keptRow
            ? {
                projectId: props.projectId,
                environmentId: props.environmentId,
                name: name || keptRow.name,
                engine: keptRow.engine,
                keptId: keptRow.id,
              }
            : {
                projectId: props.projectId,
                environmentId: props.environmentId,
                serverId: props.serverId,
                name: name || info.label.toLowerCase(),
                engine,
                version,
                // Hidden fields keep the engine's defaults (Redis: database "0"): only shown ones are sent.
                username: (info.hasUser && username) || undefined,
                database: (info.hasDatabase && database) || undefined,
              },
        )
      }
      footer={
        <Button type="submit" variant="primary" size="sm" loading={pending}>
          Create database
        </Button>
      }
    >
      {kept.length > 0 && (
        <Field label="Start from">
          <Select
            value={from}
            onValueChange={(v) => {
              setFrom(v);
              const k = kept.find((x) => x.id === v);
              setName(k ? k.name : info.label.toLowerCase());
            }}
            options={[
              { value: "new", label: "A new, empty database" },
              ...kept.map((k) => ({
                value: k.id,
                label: `Kept data of ${k.name}`,
                description: `${props.engines.find((e) => e.engine === k.engine)?.label ?? k.engine} ${k.version} · ${k.serverName} · deleted ${new Date(k.createdAt).toLocaleDateString()}`,
              })),
            ]}
          />
        </Field>
      )}
      {keptRow ? (
        <>
          <div className="flex items-center gap-3 rounded-xl border border-line px-3.5 py-3">
            <ServiceIcon type="database" engine={keptRow.engine} size="sm" />
            <div className="flex min-w-0 flex-col">
              <span className="text-sm font-medium text-fg">
                {keptInfo?.label ?? keptRow.engine} {keptRow.version}
              </span>
              <span className="text-xs text-muted-foreground">Runs on {keptRow.serverName}, where its data is.</span>
            </div>
          </div>
          <Field label="Name">
            <Input value={name} onChange={(e) => setName(typedServiceName(e.target.value))} />
          </Field>
        </>
      ) : (
        <>
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
            {props.engines.map((e) => (
              <button
                key={e.engine}
                type="button"
                onClick={() => pickEngine(e.engine)}
                className={cn(
                  "flex flex-col items-center gap-2 rounded-xl border p-3 text-sm font-medium transition-all",
                  engine === e.engine
                    ? "border-primary bg-primary-soft text-fg shadow-[0_0_0_1px_var(--primary)]"
                    : "border-line text-fg-2 hover:border-line-strong hover:bg-hover/50",
                )}
              >
                <ServiceIcon type="database" engine={e.engine} size="sm" />
                {e.label}
              </button>
            ))}
          </div>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field label="Name">
              <Input value={name} onChange={(e) => setName(typedServiceName(e.target.value))} required />
            </Field>
            <Field label="Version">
              <Select value={version} onValueChange={setVersion} options={info.versions.map((v) => ({ value: v, label: v }))} />
            </Field>
            {info.hasUser && (
              <Field label="Username">
                <Input value={username} onChange={(e) => setUsername(e.target.value)} required />
              </Field>
            )}
            {info.hasDatabase && (
              <Field label={engine === "influxdb" ? "Bucket" : "Database name"}>
                <Input value={database} onChange={(e) => setDatabase(e.target.value)} required />
              </Field>
            )}
          </div>
        </>
      )}
    </FormShell>
  );
}
