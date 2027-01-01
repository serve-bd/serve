import { Field } from "@/components/ui/field";
import { Input, InputGroup } from "@/components/ui/input";
import type { RuntimeConfig } from "@/lib/service-types";
import { digits, num, Section } from "./section";
import { FromFile } from "./serve-config";
import { type Save, REDEPLOY } from "./section-save";

/* -------------------------------- Resources ------------------------------- */

export function ResourcesSection({ runtime, save }: { runtime: RuntimeConfig; save: Save }) {
  return (
    <Section
      id="resources"
      title="Resources"
      description="Per container. Leave empty for no limit."
      footerNote={REDEPLOY}
      initial={{
        cpu: String(runtime.cpuLimit ?? ""),
        memory: String(runtime.memoryLimit ?? ""),
        reservation: String(runtime.memoryReservation ?? ""),
        shm: String(runtime.shmSize ?? ""),
        cpuset: runtime.cpuset ?? "",
        cpuWeight: String(runtime.cpuWeight ?? ""),
        swap: String(runtime.swapLimit ?? ""),
        swappiness: String(runtime.swappiness ?? ""),
      }}
      onSave={(v) =>
        save({
          runtime: {
            cpuLimit: v.cpu ? Number(v.cpu) : null,
            memoryLimit: num(v.memory),
            memoryReservation: num(v.reservation),
            shmSize: num(v.shm),
            cpuset: v.cpuset.replace(/\s/g, "") || null,
            cpuWeight: num(v.cpuWeight),
            swapLimit: num(v.swap),
            swappiness: num(v.swappiness),
          },
        })
      }
    >
      {(v, set) => (
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          <Field
            label={
              <>
                CPU limit
                <FromFile field="runtime.cpuLimit" />
              </>
            }
          >
            <InputGroup suffix="cores">
              <Input value={v.cpu} onChange={(e) => set({ cpu: e.target.value.replace(/[^\d.]/g, "") })} placeholder="1.0" inputMode="decimal" />
            </InputGroup>
          </Field>
          <Field
            label={
              <>
                Memory limit
                <FromFile field="runtime.memoryLimit" />
              </>
            }
            description="The container is stopped above this."
          >
            <InputGroup suffix="MB">
              <Input value={v.memory} onChange={(e) => set({ memory: digits(e.target.value) })} placeholder="512" inputMode="numeric" />
            </InputGroup>
          </Field>
          <Field
            label={
              <>
                Memory reservation
                <FromFile field="runtime.memoryReservation" />
              </>
            }
            optional
            description="Soft limit kept free under memory pressure."
          >
            <InputGroup suffix="MB">
              <Input value={v.reservation} onChange={(e) => set({ reservation: digits(e.target.value) })} placeholder="256" inputMode="numeric" />
            </InputGroup>
          </Field>
          <Field
            label={
              <>
                Shared memory
                <FromFile field="runtime.shmSize" />
              </>
            }
            optional
            description="/dev/shm size, for browsers and databases."
          >
            <InputGroup suffix="MB">
              <Input value={v.shm} onChange={(e) => set({ shm: digits(e.target.value) })} placeholder="64" inputMode="numeric" />
            </InputGroup>
          </Field>
          <Field label="CPU cores" optional description="Only these cores, like 0-3 or 0,2. Empty: any core.">
            <Input value={v.cpuset} onChange={(e) => set({ cpuset: e.target.value.replace(/[^\d,-]/g, "") })} placeholder="0-3" className="font-mono text-sm" />
          </Field>
          <Field label="CPU weight" optional description="Share of CPU time when the server is busy. 1024 is normal, 2048 twice as much.">
            <Input value={v.cpuWeight} onChange={(e) => set({ cpuWeight: digits(e.target.value) })} placeholder="1024" inputMode="numeric" />
          </Field>
          <Field
            label="Swap"
            optional
            description={v.memory ? "Disk used as extra memory, on top of the memory limit. 0: no swap." : "Needs a memory limit: swap is added on top of it."}
          >
            <InputGroup suffix="MB">
              <Input
                value={v.swap}
                onChange={(e) => set({ swap: digits(e.target.value) })}
                placeholder={v.memory ? "Docker's default" : ""}
                inputMode="numeric"
                disabled={!v.memory && !v.swap}
              />
            </InputGroup>
          </Field>
          <Field label="Swappiness" optional description="0 to 100: how readily memory moves to swap. 0 for databases. Servers with cgroup v2 (most new Linux) ignore it.">
            <Input value={v.swappiness} onChange={(e) => set({ swappiness: digits(e.target.value).slice(0, 3) })} placeholder="60" inputMode="numeric" />
          </Field>
        </div>
      )}
    </Section>
  );
}
