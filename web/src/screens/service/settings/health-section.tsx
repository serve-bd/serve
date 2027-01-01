import { Field } from "@/components/ui/field";
import { Input, InputGroup } from "@/components/ui/input";
import type { RuntimeConfig } from "@/lib/service-types";
import { digits, num, Section } from "./section";
import { FromFile } from "./serve-config";
import { type Save, REDEPLOY } from "./section-save";

/* ------------------------------ Health check ------------------------------ */

export function HealthSection({ runtime, save }: { runtime: RuntimeConfig; save: Save }) {
  return (
    <Section
      id="health"
      title="Health check"
      description="New containers must pass this before they get traffic."
      footerNote={REDEPLOY}
      initial={{
        path: runtime.healthcheckPath ?? "",
        port: String(runtime.healthcheckPort ?? ""),
        status: runtime.healthcheckStatus ?? "",
        timeout: String(runtime.healthcheckTimeout ?? 120),
        interval: String(runtime.healthcheckInterval ?? 1),
        startPeriod: String(runtime.healthcheckStartPeriod ?? 0),
        successes: String(runtime.healthcheckSuccesses ?? 1),
      }}
      onSave={(v) =>
        save({
          runtime: {
            healthcheckPath: v.path.trim() || null,
            healthcheckPort: num(v.port),
            healthcheckStatus: v.status.trim() || null,
            healthcheckTimeout: num(v.timeout),
            healthcheckInterval: num(v.interval),
            healthcheckStartPeriod: num(v.startPeriod),
            healthcheckSuccesses: num(v.successes),
          },
        })
      }
    >
      {(v, set) => (
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          <Field
            label={
              <>
                Path
                <FromFile field="runtime.healthcheckPath" />
              </>
            }
            optional
            description={<>Without a path, the deploy waits for the port to accept connections.</>}
          >
            <Input value={v.path} onChange={(e) => set({ path: e.target.value })} placeholder="/health" className="font-mono text-sm" />
          </Field>
          <Field
            label={
              <>
                Port
                <FromFile field="runtime.healthcheckPort" />
              </>
            }
            optional
            description="Defaults to the app port."
          >
            <Input value={v.port} onChange={(e) => set({ port: digits(e.target.value) })} placeholder={String(runtime.port ?? 3000)} inputMode="numeric" />
          </Field>
          <Field
            label={
              <>
                Expected status
                <FromFile field="runtime.healthcheckStatus" />
              </>
            }
            optional
            description="Default: any status below 500."
          >
            <Input value={v.status} onChange={(e) => set({ status: e.target.value })} placeholder="200-399" className="font-mono text-sm" />
          </Field>
          <Field
            label={
              <>
                Timeout
                <FromFile field="runtime.healthcheckTimeout" />
              </>
            }
            description="Give up and roll back after this long."
          >
            <InputGroup suffix="seconds">
              <Input value={v.timeout} onChange={(e) => set({ timeout: digits(e.target.value) })} inputMode="numeric" />
            </InputGroup>
          </Field>
          <Field
            label={
              <>
                Interval
                <FromFile field="runtime.healthcheckInterval" />
              </>
            }
            description="Time between checks."
          >
            <InputGroup suffix="seconds">
              <Input value={v.interval} onChange={(e) => set({ interval: digits(e.target.value) })} inputMode="numeric" />
            </InputGroup>
          </Field>
          <Field
            label={
              <>
                Start period
                <FromFile field="runtime.healthcheckStartPeriod" />
              </>
            }
            description="Wait before the first check."
          >
            <InputGroup suffix="seconds">
              <Input value={v.startPeriod} onChange={(e) => set({ startPeriod: digits(e.target.value) })} inputMode="numeric" />
            </InputGroup>
          </Field>
          <Field
            label={
              <>
                Successes needed
                <FromFile field="runtime.healthcheckSuccesses" />
              </>
            }
            description="Consecutive passing checks."
          >
            <Input value={v.successes} onChange={(e) => set({ successes: digits(e.target.value) })} inputMode="numeric" />
          </Field>
        </div>
      )}
    </Section>
  );
}
