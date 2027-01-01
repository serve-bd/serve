import { Field } from "@/components/ui/field";
import { Input, InputGroup, Textarea } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { SwitchRow } from "@/components/ui/switch";
import type { KeyValue, RuntimeConfig } from "@/lib/service-types";
import { CAPABILITIES, DROP_CAPABILITIES } from "@/lib/deploy-options";
import { CapabilityPicker } from "./capability-picker";
import { digits, KeyValueEditor, linesOf, num, Section } from "./section";
import { FromFile } from "./serve-config";
import { UlimitEditor, ulimitRows, ulimitValues } from "./ulimit-editor";
import { type Save, REDEPLOY } from "./section-save";

/* -------------------------------- Advanced -------------------------------- */

/**
 * Container options most apps never need, one card per topic (each saves on its own): the
 * process, logs, network, labels, security, and host access for the Root organization.
 */
export function AdvancedSection({ runtime, save, isRootAdmin }: { runtime: RuntimeConfig; save: Save; isRootAdmin: boolean }) {
  return (
    <>
      <Section
        id="advanced"
        title="Process"
        description="How the app's main process runs inside the container."
        footerNote={REDEPLOY}
        initial={{
          init: runtime.init ?? true,
          ulimits: ulimitRows(runtime.ulimits ?? []),
          sysctls: Object.entries(runtime.sysctls ?? {}).map(([key, value]) => ({ key, value })),
        }}
        onSave={(v) =>
          save({
            runtime: {
              init: v.init,
              ulimits: ulimitValues(v.ulimits),
              sysctls: Object.fromEntries(v.sysctls.filter((s) => s.key.trim()).map((s) => [s.key.trim(), s.value.trim()])),
            },
          })
        }
      >
        {(v, set) => (
          <>
            <SwitchRow
              title={
                <>
                  Init process
                  <FromFile field="runtime.init" />
                </>
              }
              description="Passes stop signals to the app and cleans up finished child processes."
              checked={v.init}
              onCheckedChange={(c) => set({ init: c })}
            />
            <hr className="border-line" />
            <UlimitEditor value={v.ulimits} onChange={(ulimits) => set({ ulimits })} />
            <hr className="border-line" />
            <KeyValueEditor
              label="Kernel parameters"
              description="Sysctls of this container only: net.*, kernel.shm*, kernel.msg*, kernel.sem and fs.mqueue.*."
              value={v.sysctls}
              onChange={(sysctls) => set({ sysctls })}
              keyPlaceholder="net.core.somaxconn"
              valuePlaceholder="1024"
              addLabel="Add parameter"
            />
          </>
        )}
      </Section>

      <Section
        id="advanced-logs"
        title="Log files"
        description="How much output Docker keeps on the server for each container."
        footerNote={REDEPLOY}
        initial={{ logMaxSizeMb: String(runtime.logMaxSizeMb ?? 20), logMaxFiles: String(runtime.logMaxFiles ?? 5) }}
        onSave={(v) => save({ runtime: { logMaxSizeMb: num(v.logMaxSizeMb), logMaxFiles: num(v.logMaxFiles) } })}
      >
        {(v, set) => (
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field
              label={
                <>
                  Log file size
                  <FromFile field="runtime.logMaxSizeMb" />
                </>
              }
              description="Per file, before rotating."
            >
              <InputGroup suffix="MB">
                <Input value={v.logMaxSizeMb} onChange={(e) => set({ logMaxSizeMb: digits(e.target.value) })} inputMode="numeric" />
              </InputGroup>
            </Field>
            <Field
              label={
                <>
                  Log files kept
                  <FromFile field="runtime.logMaxFiles" />
                </>
              }
            >
              <Input value={v.logMaxFiles} onChange={(e) => set({ logMaxFiles: digits(e.target.value) })} inputMode="numeric" />
            </Field>
          </div>
        )}
      </Section>

      <Section
        id="advanced-network"
        title="Hosts and DNS"
        description="Names the container can look up, beyond what Docker gives it."
        footerNote={REDEPLOY}
        initial={{
          extraHosts: (runtime.extraHosts ?? []).join("\n"),
          dns: (runtime.dns ?? []).join("\n"),
          dnsSearch: (runtime.dnsSearch ?? []).join(" "),
          dnsOptions: (runtime.dnsOptions ?? []).join(" "),
        }}
        onSave={(v) => save({ runtime: { extraHosts: linesOf(v.extraHosts), dns: linesOf(v.dns), dnsSearch: words(v.dnsSearch), dnsOptions: words(v.dnsOptions) } })}
      >
        {(v, set) => (
          <>
            <Field label="Extra hosts" optional description="Entries added to /etc/hosts, one hostname:ip per line.">
              <Textarea value={v.extraHosts} onChange={(e) => set({ extraHosts: e.target.value })} rows={2} placeholder="db.internal:10.0.0.5" className="font-mono text-xs" />
            </Field>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field label="DNS servers" optional description="IP addresses, one per line (at most 3). Empty: Docker's resolver.">
                <Textarea value={v.dns} onChange={(e) => set({ dns: e.target.value })} rows={2} placeholder="1.1.1.1" className="font-mono text-xs" />
              </Field>
              <div className="flex flex-col gap-4">
                <Field label="DNS search domains" optional>
                  <Input value={v.dnsSearch} onChange={(e) => set({ dnsSearch: e.target.value })} placeholder="corp.internal" className="font-mono text-sm" />
                </Field>
                <Field label="DNS options" optional>
                  <Input value={v.dnsOptions} onChange={(e) => set({ dnsOptions: e.target.value })} placeholder="ndots:2 timeout:1" className="font-mono text-sm" />
                </Field>
              </div>
            </div>
          </>
        )}
      </Section>

      <Section
        id="advanced-labels"
        title="Container labels"
        description="Docker labels for external tools, like monitoring or backup agents."
        footerNote={REDEPLOY}
        initial={{ labels: runtime.labels ?? ([] as KeyValue[]) }}
        onSave={(v) => save({ runtime: { labels: v.labels.filter((l) => l.key.trim()) } })}
      >
        {(v, set) => (
          <KeyValueEditor
            description="Names that start with serve. are reserved."
            value={v.labels}
            onChange={(labels) => set({ labels })}
            keyPlaceholder="com.example.team"
            valuePlaceholder="web"
            addLabel="Add label"
          />
        )}
      </Section>

      <Section
        id="advanced-security"
        title="Security"
        description="Take rights away from the container. An app that needs a missing right can fail."
        footerNote={REDEPLOY}
        initial={{ noNewPrivileges: runtime.noNewPrivileges ?? false, capDrop: runtime.capDrop ?? ([] as string[]) }}
        onSave={(v) => save({ runtime: { noNewPrivileges: v.noNewPrivileges, capDrop: v.capDrop as (typeof DROP_CAPABILITIES)[number][] } })}
      >
        {(v, set) => (
          <>
            <SwitchRow
              title="No new privileges"
              description="The app cannot gain more rights after it starts. Safe for most apps."
              checked={v.noNewPrivileges}
              onCheckedChange={(c) => set({ noNewPrivileges: c })}
            />
            <hr className="border-line" />
            <SwitchRow
              title="Drop all capabilities"
              description="Takes away every special right that Docker gives by default. The strictest choice."
              checked={v.capDrop.includes("ALL")}
              onCheckedChange={(on) => set({ capDrop: on ? ["ALL", ...v.capDrop] : v.capDrop.filter((c) => c !== "ALL") })}
            />
            {/* With all of them dropped, single ones change nothing. They stay stored for when the switch goes off. */}
            {!v.capDrop.includes("ALL") && (
              <>
                <hr className="border-line" />
                <CapabilityPicker
                  label="Drop single capabilities"
                  description="Take away only the rights you tick."
                  all={DROP_CAPABILITIES.filter((c) => c !== "ALL")}
                  value={v.capDrop}
                  onChange={(capDrop) => set({ capDrop })}
                />
              </>
            )}
          </>
        )}
      </Section>

      {isRootAdmin && (
        <Section
          id="advanced-host"
          title="Host access"
          description="Gives the container parts of the server itself. Root organization only: only for tools that need it, like Docker-in-Docker."
          footerNote={REDEPLOY}
          initial={{
            privileged: runtime.privileged ?? false,
            capAdd: runtime.capAdd ?? ([] as string[]),
            securityOpt: (runtime.securityOpt ?? []).join("\n"),
            gpus: runtime.gpus == null ? "" : String(runtime.gpus),
            devices: (runtime.devices ?? []).map((d) => [d.host, d.container ?? "", d.permissions ?? ""].join(":").replace(/:+$/, "")).join("\n"),
          }}
          onSave={(v) =>
            save({
              runtime: {
                privileged: v.privileged,
                capAdd: v.capAdd as (typeof CAPABILITIES)[number][],
                securityOpt: linesOf(v.securityOpt),
                gpus: v.gpus === "" ? null : v.gpus === "all" ? "all" : Number(v.gpus),
                devices: linesOf(v.devices).map(parseDevice),
              },
            })
          }
        >
          {(v, set) => (
            <>
              <SwitchRow
                title="Privileged"
                description="Full access to the host's devices. Only for tools that need it, like Docker-in-Docker."
                checked={v.privileged}
                onCheckedChange={(c) => set({ privileged: c })}
              />
              <hr className="border-line" />
              <CapabilityPicker
                label="Extra capabilities"
                description="Tick a right to give it on top of Docker's defaults."
                all={CAPABILITIES}
                value={v.capAdd}
                onChange={(capAdd) => set({ capAdd })}
              />
              <hr className="border-line" />
              <Field label="Security options" optional description="One per line, like apparmor=my-profile, seccomp=unconfined or label=disable.">
                <Textarea value={v.securityOpt} onChange={(e) => set({ securityOpt: e.target.value })} rows={2} placeholder="seccomp=unconfined" className="font-mono text-xs" />
              </Field>
              <Field label="GPUs" optional description="NVIDIA GPUs for the container. The server needs the NVIDIA driver and Container Toolkit.">
                <Select
                  // "" reads as no choice to the select: "none" stands for it.
                  value={v.gpus || "none"}
                  onValueChange={(g) => set({ gpus: g === "none" ? "" : g })}
                  options={[{ value: "none", label: "None" }, { value: "all", label: "All" }, ...[1, 2, 3, 4, 8].map((n) => ({ value: String(n), label: String(n) }))]}
                />
              </Field>
              <Field label="Devices" optional description="One per line: host path, then optionally :container path and :permissions (r, rw or rwm).">
                <Textarea value={v.devices} onChange={(e) => set({ devices: e.target.value })} rows={2} placeholder="/dev/ttyUSB0" className="font-mono text-xs" />
              </Field>
            </>
          )}
        </Section>
      )}
    </>
  );
}

const words = (text: string) => text.split(/[\s,]+/).filter(Boolean);

/** "/dev/ttyUSB0", "/dev/ttyUSB0:/dev/serial" or "/dev/ttyUSB0:/dev/serial:rw". */
function parseDevice(line: string) {
  const [host, container, permissions] = line.split(":").map((p) => p.trim());
  return { host, ...(container ? { container } : {}), ...(permissions ? { permissions: permissions as "rwm" | "r" | "rw" } : {}) };
}
