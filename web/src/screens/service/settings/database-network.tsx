import { Download, ShieldCheck } from "lucide-react";
import { CopyField } from "@/components/ui/misc";
import { Field } from "@/components/ui/field";
import { Input, Textarea } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { SwitchRow } from "@/components/ui/switch";
import { useAction } from "@/hooks/use-action";
import { updateService } from "@/actions/services";
import type { RestartPolicy } from "@/lib/service-types";
import { Section, digits, num } from "./section";
import { type DatabaseSettingsProps, useDbSave } from "./database-save";

export function ConfigurationSection(props: DatabaseSettingsProps) {
  const saveDb = useDbSave(props, "Configuration");
  const { config, engine } = props;
  const pg = engine.config.kind === "pg-args";
  return (
    <Section
      id="configuration"
      title="Configuration"
      description={
        pg
          ? "postgresql.conf settings, one per line. They are passed as -c options, so they win over the file in the data directory."
          : `Written to ${engine.config.path} and loaded on start.`
      }
      initial={{ customConfig: config.customConfig ?? "", extraArgs: config.extraArgs ?? "" }}
      onSave={(v) => saveDb({ customConfig: v.customConfig, extraArgs: v.extraArgs })}
    >
      {(v, set) => (
        <>
          <Field label={pg ? "Settings" : `Custom ${config.engine === "clickhouse" ? "configuration (XML)" : "configuration"}`} optional>
            <Textarea
              value={v.customConfig}
              onChange={(e) => set({ customConfig: e.target.value })}
              rows={Math.min(24, Math.max(8, v.customConfig.split("\n").length + 1))}
              placeholder={engine.config.placeholder}
              spellCheck={false}
              className="font-mono text-xs"
            />
          </Field>
          <Field label="Extra server arguments" optional description={`Appended to the ${engine.label} command. Quotes work like in a shell.`}>
            <Input
              value={v.extraArgs}
              onChange={(e) => set({ extraArgs: e.target.value })}
              placeholder={pg ? "-c log_statement=ddl" : config.engine.startsWith("m") ? "--max-connections=500" : ""}
              className="font-mono text-sm"
            />
          </Field>
        </>
      )}
    </Section>
  );
}

export function NetworkSection(props: DatabaseSettingsProps) {
  const save = useAction((patch: Parameters<typeof updateService>[1]) => updateService(props.serviceId, patch));
  return (
    <Section
      id="network"
      title="Runtime and network"
      description="How the container restarts, and how services in this environment reach it."
      initial={{ restartPolicy: props.restartPolicy, stopTimeout: props.stopTimeout?.toString() ?? "" }}
      onSave={async (v) => {
        const r = await save.run({ runtime: { restartPolicy: v.restartPolicy, stopTimeout: num(v.stopTimeout) } });
        if (r !== undefined) props.onNeedsRestart("Network");
        return r;
      }}
    >
      {(v, set) => (
        <>
          <Field label="Internal connection URL" description="For services in this environment, over the private network. Reaching it from outside Serve is under Public access.">
            <CopyField value={props.internalUrl} secret />
          </Field>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field label="Restart policy">
              <Select
                value={v.restartPolicy}
                onValueChange={(p) => set({ restartPolicy: p as RestartPolicy })}
                options={[
                  { value: "unless-stopped", label: "Unless stopped" },
                  { value: "always", label: "Always" },
                  { value: "on-failure", label: "On failure" },
                  { value: "no", label: "Never" },
                ]}
              />
            </Field>
            <Field label="Graceful stop timeout" optional description="Seconds to flush and shut down before being killed.">
              <Input value={v.stopTimeout} onChange={(e) => set({ stopTimeout: digits(e.target.value) })} inputMode="numeric" placeholder="10" />
            </Field>
          </div>
        </>
      )}
    </Section>
  );
}

export function TlsSection(props: DatabaseSettingsProps) {
  const saveDb = useDbSave(props, "TLS");
  const { config, engine } = props;
  if (!engine.tls) return null;
  // These take TLS or plain connections, not both.
  const only = { redis: "rediss://", valkey: "rediss://", influxdb: "https://" }[config.engine];
  return (
    <Section
      id="tls"
      title="TLS"
      description={<>Encrypts connections with a certificate from a private authority made for this database. Applies on restart.</>}
      initial={{ enabled: !!config.tls?.enabled, mode: config.tls?.mode ?? "prefer" }}
      onSave={(v) => saveDb({ tls: v.enabled ? { enabled: true, mode: v.mode } : null })}
      footerNote={
        config.tls?.enabled ? (
          <a href={`/api/services/${props.serviceId}/database/ca`} className="inline-flex items-center gap-1 text-primary hover:underline">
            <Download className="size-3.5" /> Download CA certificate
          </a>
        ) : undefined
      }
    >
      {(v, set) => (
        <>
          <SwitchRow
            title="Enable TLS"
            description={only ? `The database then only accepts TLS connections (${only}).` : "Clients can then connect with TLS."}
            checked={v.enabled}
            onCheckedChange={(c) => set({ enabled: c })}
          />
          {v.enabled && !only && (
            <Field
              label="Mode"
              description={
                config.engine === "postgres"
                  ? "Postgres always offers TLS. Require refuses plain connections from outside the private network; inside it, apps connect with or without TLS."
                  : "Require rejects connections without TLS."
              }
            >
              <Select
                value={v.mode}
                onValueChange={(m) => set({ mode: m as "prefer" | "require" })}
                options={[
                  { value: "prefer", label: "Prefer", description: "TLS when the client supports it" },
                  { value: "require", label: "Require", description: "Only TLS connections" },
                ]}
              />
            </Field>
          )}
          {v.enabled && (
            <p className="flex items-start gap-1.5 rounded-xl bg-surface-2 px-3 py-2.5 text-xs leading-relaxed text-muted-foreground">
              <ShieldCheck className="mt-px size-3.5 flex-none text-ok" />
              Clients that verify certificates need the CA certificate (download it after the first restart). The certificate is valid for the private hostname and the server
              address.
            </p>
          )}
        </>
      )}
    </Section>
  );
}

export function HealthSection(props: DatabaseSettingsProps) {
  const saveDb = useDbSave(props, "Health check");
  const h = props.config.healthcheck ?? {};
  return (
    <Section
      id="health"
      title="Health check"
      description="Docker runs this check inside the container. Deploys wait until it passes."
      initial={{ interval: h.interval?.toString() ?? "", timeout: h.timeout?.toString() ?? "", retries: h.retries?.toString() ?? "", startPeriod: h.startPeriod?.toString() ?? "" }}
      onSave={(v) => saveDb({ healthcheck: { interval: num(v.interval), timeout: num(v.timeout), retries: num(v.retries), startPeriod: num(v.startPeriod) } })}
    >
      {(v, set) => (
        <>
          <Field label="Command">
            <code className="block overflow-x-auto rounded-lg bg-sunken px-3 py-2 font-mono text-xs whitespace-pre text-fg-2">{props.engine.healthcheck}</code>
          </Field>
          <div className="grid grid-cols-2 gap-4 @2xl/page:grid-cols-4">
            <Field label="Interval" description="Seconds">
              <Input value={v.interval} onChange={(e) => set({ interval: digits(e.target.value) })} inputMode="numeric" placeholder="5" />
            </Field>
            <Field label="Timeout" description="Seconds">
              <Input value={v.timeout} onChange={(e) => set({ timeout: digits(e.target.value) })} inputMode="numeric" placeholder="5" />
            </Field>
            <Field label="Retries">
              <Input value={v.retries} onChange={(e) => set({ retries: digits(e.target.value) })} inputMode="numeric" placeholder="10" />
            </Field>
            <Field label="Start period" description="Seconds">
              <Input value={v.startPeriod} onChange={(e) => set({ startPeriod: digits(e.target.value) })} inputMode="numeric" placeholder="10" />
            </Field>
          </div>
        </>
      )}
    </Section>
  );
}
