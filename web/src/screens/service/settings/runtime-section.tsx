import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input, InputGroup } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { showError } from "@/hooks/use-action";
import { DEFAULT_CRASH_LIMIT, type RuntimeConfig } from "@/lib/service-types";
import { joinArgs, PLATFORMS, splitArgs } from "@/lib/deploy-options";
import { digits, num, Section } from "./section";
import { FromFile } from "./serve-config";
import { type Save, REDEPLOY } from "./section-save";

/* --------------------------------- Runtime -------------------------------- */

export function RuntimeSection({ runtime, save }: { runtime: RuntimeConfig; save: Save }) {
  return (
    <Section
      id="runtime"
      title="Runtime"
      description="How containers run."
      footerNote={REDEPLOY}
      initial={{
        port: String(runtime.port ?? ""),
        replicas: String(runtime.replicas),
        command: runtime.command ?? "",
        entrypoint: runtime.entrypoint?.length ? joinArgs(runtime.entrypoint) : "",
        platform: runtime.platform ?? "",
        pullPolicy: runtime.pullPolicy ?? "always",
        workingDir: runtime.workingDir ?? "",
        user: runtime.user ?? "",
        restartPolicy: runtime.restartPolicy,
        crashLimit: runtime.crashLimit === undefined ? String(DEFAULT_CRASH_LIMIT) : String(runtime.crashLimit ?? ""),
        stopSignal: runtime.stopSignal ?? "SIGTERM",
        stopTimeout: String(runtime.stopTimeout ?? 10),
      }}
      footerAction={(v, set) =>
        (v.command || v.entrypoint) && (
          <Button type="button" variant="ghost" size="sm" onClick={() => set({ command: "", entrypoint: "" })}>
            Use image defaults
          </Button>
        )
      }
      onSave={(v) => {
        let entrypoint: string[] | null = null;
        try {
          entrypoint = v.entrypoint.trim() ? splitArgs(v.entrypoint) : null;
        } catch (e) {
          showError("Entrypoint", (e as Error).message);
          return Promise.resolve(undefined);
        }
        return save({
          runtime: {
            port: num(v.port),
            replicas: Math.max(1, Number(v.replicas) || 1),
            command: v.command.trim() || null,
            entrypoint,
            platform: (v.platform || null) as RuntimeConfig["platform"],
            pullPolicy: v.pullPolicy,
            workingDir: v.workingDir.trim() || null,
            user: v.user.trim() || null,
            restartPolicy: v.restartPolicy,
            // Empty: never stopped for crashing.
            crashLimit: Number(v.crashLimit) > 0 ? Number(v.crashLimit) : null,
            stopSignal: v.stopSignal as RuntimeConfig["stopSignal"],
            stopTimeout: num(v.stopTimeout),
          },
        });
      }}
    >
      {(v, set) => (
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          <Field
            label={
              <>
                Port
                <FromFile field="runtime.port" />
              </>
            }
            description="The port your app listens on."
          >
            <Input value={v.port} onChange={(e) => set({ port: digits(e.target.value) })} inputMode="numeric" placeholder="3000" />
          </Field>
          <Field
            label={
              <>
                Replicas
                <FromFile field="runtime.replicas" />
              </>
            }
            description="Traffic is balanced across replicas."
          >
            <Input value={v.replicas} onChange={(e) => set({ replicas: digits(e.target.value) })} inputMode="numeric" />
          </Field>
          <Field
            label={
              <>
                Start command
                <FromFile field="runtime.command" />
              </>
            }
            optional
            description="Overrides the image's command."
          >
            <Input value={v.command} onChange={(e) => set({ command: e.target.value })} placeholder="node server.js" className="font-mono text-sm" />
          </Field>
          <Field
            label={
              <>
                Entrypoint
                <FromFile field="runtime.entrypoint" />
              </>
            }
            optional
            description="Replaces the image's entrypoint. Quote arguments with spaces."
          >
            <Input value={v.entrypoint} onChange={(e) => set({ entrypoint: e.target.value })} placeholder="/docker-entrypoint.sh" className="font-mono text-sm" />
          </Field>
          <Field label="Platform" description="Architecture to pull or build for. Another one than the server's runs under emulation.">
            <Select
              value={v.platform}
              onValueChange={(p) => set({ platform: p })}
              options={[{ value: "", label: "The server's own" }, ...PLATFORMS.map((p) => ({ value: p, label: p }))]}
            />
          </Field>
          <Field label="Pull policy" description="For image sources.">
            <Select
              value={v.pullPolicy}
              onValueChange={(p) => set({ pullPolicy: p as NonNullable<RuntimeConfig["pullPolicy"]> })}
              options={[
                { value: "always", label: "Pull on every deploy" },
                { value: "missing", label: "Only if missing on the server" },
              ]}
            />
          </Field>
          <Field
            label={
              <>
                Working directory
                <FromFile field="runtime.workingDir" />
              </>
            }
            optional
          >
            <Input value={v.workingDir} onChange={(e) => set({ workingDir: e.target.value })} placeholder="/app" className="font-mono text-sm" />
          </Field>
          <Field
            label={
              <>
                User
                <FromFile field="runtime.user" />
              </>
            }
            optional
            description="Name or uid:gid."
          >
            <Input value={v.user} onChange={(e) => set({ user: e.target.value })} placeholder="1000:1000" className="font-mono text-sm" />
          </Field>
          <Field
            label={
              <>
                Restart policy
                <FromFile field="runtime.restartPolicy" />
              </>
            }
          >
            <Select
              value={v.restartPolicy}
              onValueChange={(r) => set({ restartPolicy: r as RuntimeConfig["restartPolicy"] })}
              options={[
                { value: "unless-stopped", label: "Unless stopped" },
                { value: "always", label: "Always" },
                { value: "on-failure", label: "On failure" },
                { value: "no", label: "Never" },
              ]}
            />
          </Field>
          {(v.restartPolicy === "always" || v.restartPolicy === "unless-stopped") && (
            <Field
              label={
                <>
                  Stop after crashes
                  <FromFile field="runtime.crashLimit" />
                </>
              }
              optional
              description="A replica that crashes this many times in a row stops until the next deploy or start. Empty: restart forever."
            >
              <InputGroup suffix="crashes">
                <Input value={v.crashLimit} onChange={(e) => set({ crashLimit: digits(e.target.value) })} inputMode="numeric" placeholder="Never" />
              </InputGroup>
            </Field>
          )}
          <Field
            label={
              <>
                Stop signal
                <FromFile field="runtime.stopSignal" />
              </>
            }
            description="Sent when a container stops."
          >
            <Select
              value={v.stopSignal}
              onValueChange={(s) => set({ stopSignal: s as NonNullable<RuntimeConfig["stopSignal"]> })}
              options={["SIGTERM", "SIGINT", "SIGQUIT", "SIGHUP", "SIGUSR1", "SIGUSR2"].map((s) => ({ value: s, label: s }))}
            />
          </Field>
          <Field
            label={
              <>
                Graceful stop timeout
                <FromFile field="runtime.stopTimeout" />
              </>
            }
            description="Time to shut down before being killed."
          >
            <InputGroup suffix="seconds">
              <Input value={v.stopTimeout} onChange={(e) => set({ stopTimeout: digits(e.target.value) })} inputMode="numeric" />
            </InputGroup>
          </Field>
        </div>
      )}
    </Section>
  );
}
