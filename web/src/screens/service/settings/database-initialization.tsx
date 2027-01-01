import { Plus, Trash2, TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input, Textarea } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Section } from "./section";
import { type DatabaseSettingsProps, useDbSave } from "./database-save";

export function InitializationSection(props: DatabaseSettingsProps) {
  const saveDb = useDbSave(props, "Initialization");
  const { config, engine } = props;
  const pg = config.engine === "postgres";
  const mysql = config.engine === "mysql" || config.engine === "mariadb";
  if (!pg && !mysql && !engine.initScripts) return null;
  return (
    <Section
      id="initialization"
      title="Initialization"
      description="Used when the database starts on an empty volume. Changing these later does not touch existing data."
      initial={{
        initdbArgs: config.initdbArgs ?? "",
        hostAuthMethod: config.hostAuthMethod ?? "default",
        charset: config.charset ?? "",
        collation: config.collation ?? "",
        initScripts: config.initScripts,
      }}
      onSave={(v) =>
        saveDb({
          ...(pg ? { initdbArgs: v.initdbArgs, hostAuthMethod: v.hostAuthMethod === "default" ? null : (v.hostAuthMethod as "md5") } : {}),
          ...(mysql ? { charset: v.charset, collation: v.collation } : {}),
          ...(engine.initScripts ? { initScripts: v.initScripts.filter((s) => s.name.trim() || s.content.trim()) } : {}),
        })
      }
      footerAction={
        engine.initScripts
          ? (v, set) => (
              <Button
                size="sm"
                onClick={() =>
                  set({
                    initScripts: [
                      ...v.initScripts,
                      {
                        name: `${String(v.initScripts.length + 1).padStart(2, "0")}-init.${config.engine === "mongodb" ? "js" : config.engine === "influxdb" ? "sh" : "sql"}`,
                        content: "",
                      },
                    ],
                  })
                }
              >
                <Plus /> Add script
              </Button>
            )
          : undefined
      }
    >
      {(v, set) => (
        <>
          {pg && (
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field label="initdb arguments" optional description="POSTGRES_INITDB_ARGS, like --data-checksums --locale=en_US.UTF-8">
                <Input value={v.initdbArgs} onChange={(e) => set({ initdbArgs: e.target.value })} placeholder="--data-checksums" className="font-mono text-sm" />
              </Field>
              <Field label="Host authentication" description="POSTGRES_HOST_AUTH_METHOD for network connections.">
                <Select
                  value={v.hostAuthMethod}
                  onValueChange={(m) => set({ hostAuthMethod: m as typeof v.hostAuthMethod })}
                  options={[
                    { value: "default", label: "Image default (scram-sha-256)" },
                    { value: "scram-sha-256", label: "scram-sha-256" },
                    { value: "md5", label: "md5", description: "For old clients" },
                    { value: "trust", label: "trust", description: "No password. Unsafe" },
                  ]}
                />
              </Field>
            </div>
          )}
          {v.hostAuthMethod === "trust" && (
            <p className="flex items-start gap-1.5 text-xs text-bad">
              <TriangleAlert className="mt-px size-3.5 flex-none" /> trust lets anyone who reaches the database connect without a password.
            </p>
          )}
          {mysql && (
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field label="Character set" optional description="--character-set-server (applies on every start)">
                <Input value={v.charset} onChange={(e) => set({ charset: e.target.value })} placeholder="utf8mb4" className="font-mono text-sm" />
              </Field>
              <Field label="Collation" optional description="--collation-server">
                <Input value={v.collation} onChange={(e) => set({ collation: e.target.value })} placeholder="utf8mb4_0900_ai_ci" className="font-mono text-sm" />
              </Field>
            </div>
          )}
          {engine.initScripts && (
            <div className="flex flex-col gap-2">
              <div className="flex flex-col gap-0.5">
                <span className="text-sm font-medium text-fg-2">Initialization scripts</span>
                <span className="text-xs text-muted-foreground">
                  Run in name order from /docker-entrypoint-initdb.d, only when the data directory is empty. .sql, .sh{config.engine === "mongodb" ? " and .js" : " and .sql.gz"}{" "}
                  files.
                </span>
              </div>
              {v.initScripts.map((s, i) => {
                const update = (patch: Partial<typeof s>) => set({ initScripts: v.initScripts.map((x, j) => (j === i ? { ...x, ...patch } : x)) });
                return (
                  <div key={i} className="flex flex-col gap-2 rounded-xl border border-line p-3">
                    <div className="flex gap-2">
                      <Input value={s.name} onChange={(e) => update({ name: e.target.value })} placeholder="01-schema.sql" className="h-8 font-mono text-xs" />
                      <Button variant="ghost" size="icon" onClick={() => set({ initScripts: v.initScripts.filter((_, j) => j !== i) })} aria-label="Remove script">
                        <Trash2 />
                      </Button>
                    </div>
                    <Textarea
                      value={s.content}
                      onChange={(e) => update({ content: e.target.value })}
                      rows={Math.min(18, Math.max(5, s.content.split("\n").length + 1))}
                      placeholder={config.engine === "mongodb" ? 'db.createCollection("events");' : "CREATE EXTENSION IF NOT EXISTS pg_trgm;"}
                      spellCheck={false}
                      className="font-mono text-xs"
                    />
                  </div>
                );
              })}
              {v.initScripts.length === 0 && <p className="text-sm text-muted-foreground">No scripts.</p>}
            </div>
          )}
        </>
      )}
    </Section>
  );
}
