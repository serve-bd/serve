import { Checkbox } from "@/components/ui/checkbox";
import { Field } from "@/components/ui/field";
import { Input, InputGroup } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import type { RuntimeConfig } from "@/lib/service-types";
import { digits, num, Section } from "./section";
import { FromFile } from "./serve-config";
import { type Save, REDEPLOY } from "./section-save";

/* --------------------------------- Deploy --------------------------------- */

export function DeploySection({ runtime, save, databases = [] }: { runtime: RuntimeConfig; save: Save; databases?: { id: string; name: string }[] }) {
  return (
    <Section
      id="deploy"
      title="Deploy"
      description="What happens between a successful build and live traffic. A failed step keeps the previous version running."
      footerNote={REDEPLOY}
      initial={{
        preDeployCommand: runtime.preDeployCommand ?? "",
        postDeployCommand: runtime.postDeployCommand ?? "",
        deployStrategy: runtime.deployStrategy ?? "rolling",
        drainSeconds: String(runtime.drainSeconds ?? 3),
        restartSchedule: runtime.restartSchedule ?? "",
        backupBeforeDeploy: (runtime.backupBeforeDeploy ?? []).filter((id) => databases.some((d) => d.id === id)),
      }}
      onSave={(v) =>
        save({
          runtime: {
            preDeployCommand: v.preDeployCommand.trim() || null,
            postDeployCommand: v.postDeployCommand.trim() || null,
            deployStrategy: v.deployStrategy,
            drainSeconds: num(v.drainSeconds),
            restartSchedule: v.restartSchedule.trim() || null,
            backupBeforeDeploy: v.backupBeforeDeploy,
          },
        })
      }
    >
      {(v, set) => (
        <>
          {databases.length > 0 && (
            <Field
              label="Back up before each deploy"
              optional
              description="These databases are backed up before the pre-deploy command runs. If a backup fails, nothing is deployed."
            >
              <div className="flex flex-wrap gap-x-4 gap-y-2">
                {databases.map((d) => (
                  <label key={d.id} className="flex items-center gap-2 text-sm text-fg-2">
                    <Checkbox
                      checked={v.backupBeforeDeploy.includes(d.id)}
                      onCheckedChange={(c) => set({ backupBeforeDeploy: c ? [...v.backupBeforeDeploy, d.id] : v.backupBeforeDeploy.filter((x) => x !== d.id) })}
                    />
                    {d.name}
                  </label>
                ))}
              </div>
            </Field>
          )}
          <Field
            label={
              <>
                Pre-deploy command
                <FromFile field="runtime.preDeployCommand" />
              </>
            }
            optional
            description="Runs once in a container from the new image, with its variables, before traffic switches. For migrations."
          >
            <Input value={v.preDeployCommand} onChange={(e) => set({ preDeployCommand: e.target.value })} placeholder="npm run migrate" className="font-mono text-sm" />
          </Field>
          <Field
            label={
              <>
                Post-deploy command
                <FromFile field="runtime.postDeployCommand" />
              </>
            }
            optional
            description="Runs once in the new version's first container, after it is live. A failure is shown in the deploy log and the new version keeps running."
          >
            <Input value={v.postDeployCommand} onChange={(e) => set({ postDeployCommand: e.target.value })} placeholder="php artisan cache:clear" className="font-mono text-sm" />
          </Field>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field
              label={
                <>
                  Strategy
                  <FromFile field="runtime.deployStrategy" />
                </>
              }
            >
              <Select
                value={v.deployStrategy}
                onValueChange={(s) => set({ deployStrategy: s as "rolling" | "recreate" })}
                options={[
                  { value: "rolling", label: "Rolling", description: "Start new, then stop old. No downtime" },
                  { value: "recreate", label: "Recreate", description: "Stop old first. For single-writer apps" },
                ]}
              />
            </Field>
            <Field
              label={
                <>
                  Drain time
                  <FromFile field="runtime.drainSeconds" />
                </>
              }
              description="Old containers finish in-flight requests."
            >
              <InputGroup suffix="seconds">
                <Input
                  value={v.drainSeconds}
                  onChange={(e) => set({ drainSeconds: digits(e.target.value) })}
                  inputMode="numeric"
                  disabled={v.deployStrategy === "recreate" || runtime.ports.length > 0}
                />
              </InputGroup>
            </Field>
          </div>
          {runtime.ports.length > 0 && v.deployStrategy === "rolling" && (
            <p className="text-xs leading-relaxed text-warn">
              This app publishes host ports, and two containers cannot hold the same port: each deploy stops the old version first, like Recreate. Route traffic through a domain
              instead to deploy with no downtime.
            </p>
          )}
          <Field
            label={
              <>
                Scheduled restart
                <FromFile field="runtime.restartSchedule" />
              </>
            }
            optional
            description="Cron expression in the server timezone, like 0 4 * * * for 04:00 every day."
          >
            <Input value={v.restartSchedule} onChange={(e) => set({ restartSchedule: e.target.value })} placeholder="0 4 * * *" className="font-mono text-sm" />
          </Field>
          <p className="text-xs leading-relaxed text-muted-foreground">
            Rollback is automatic: when the pre-deploy command or a health check fails, the new containers are removed and the previous version keeps serving.
          </p>
        </>
      )}
    </Section>
  );
}
