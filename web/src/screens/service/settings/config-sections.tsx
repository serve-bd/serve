import { Checkbox } from "@/components/ui/checkbox";
import { RefreshCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input, InputGroup, Textarea } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { SwitchRow } from "@/components/ui/switch";
import { useAction, showError } from "@/hooks/use-action";
import { useCan } from "@/components/permissions";
import { useRouter } from "@/lib/navigation";
import { useConfirm } from "@/components/ui/confirm";
import { deployWithoutCache } from "@/actions/services";
import type { updateService } from "@/actions/services";
import { type BuildConfig, DEFAULT_CRASH_LIMIT, type KeyValue, type RuntimeConfig } from "@/lib/service-types";
import { CAPABILITIES, DROP_CAPABILITIES, joinArgs, PLATFORMS, splitArgs } from "@/lib/deploy-options";
import { CapabilityPicker } from "./capability-picker";
import { digits, KeyValueEditor, linesOf, num, Section } from "./section";
import { NixpacksHint } from "@/components/nixpacks-hint";
import { FromFile } from "./serve-config";
import { UlimitEditor, ulimitRows, ulimitValues } from "./ulimit-editor";

type Save = (patch: Parameters<typeof updateService>[1]) => Promise<unknown>;

const REDEPLOY = "Applies on the next deploy";

/* ---------------------------------- Build --------------------------------- */

export function BuildSection({
  serviceId,
  build,
  nixpacks,
  save,
  composeHref,
}: {
  serviceId: string;
  build: BuildConfig;
  nixpacks: boolean;
  save: Save;
  /** New-service form filled in with this repository, to deploy its compose file as a stack. */
  composeHref?: string;
}) {
  const fresh = useAction(() => deployWithoutCache(serviceId));
  const can = useCan();
  const router = useRouter();
  const confirm = useConfirm();
  return (
    <>
      <Section
        id="build"
        title="Build"
        description="How the image is built from your repository."
        footerNote={REDEPLOY}
        initial={{ builder: build.builder, rootDir: build.rootDir, dockerfile: build.dockerfile, target: build.target ?? "", buildpacksBuilder: build.buildpacksBuilder ?? "" }}
        onSave={(v) =>
          save({
            build: { builder: v.builder, rootDir: v.rootDir, dockerfile: v.dockerfile, target: v.target || null, buildpacksBuilder: v.buildpacksBuilder.trim() || null },
          })
        }
      >
        {(v, set) => (
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field
              label={
                <>
                  Builder
                  <FromFile field="build.builder" />
                </>
              }
              description={v.builder === "nixpacks" && !nixpacks ? <NixpacksHint /> : undefined}
            >
              <Select
                value={v.builder}
                onValueChange={async (b) => {
                  if (b !== "compose") return set({ builder: b as BuildConfig["builder"] });
                  if (
                    composeHref &&
                    (await confirm({
                      title: "Deploy the compose file as a new service?",
                      description:
                        "A compose file runs as its own service, with every container shown on its own. The new service form opens with this repository filled in. This app stays as it is until you delete it.",
                      confirmLabel: "Continue",
                    }))
                  )
                    router.push(composeHref);
                }}
                options={[
                  {
                    value: "auto",
                    label: "Automatic",
                    // Apps that deployed before Railpack became the default keep Nixpacks.
                    description:
                      build.autoBuilder === "nixpacks" && nixpacks
                        ? "Dockerfile if present, otherwise Nixpacks (as before). Pick Railpack to switch"
                        : "Dockerfile if present, otherwise Railpack detects the framework",
                  },
                  { value: "dockerfile", label: "Dockerfile" },
                  { value: "nixpacks", label: "Nixpacks", description: nixpacks ? undefined : "Not installed yet" },
                  { value: "railpack", label: "Railpack", description: "Detects the language and builds with BuildKit" },
                  { value: "buildpacks", label: "Cloud Native Buildpacks", description: "Builds with a buildpacks builder image" },
                  { value: "static", label: "Static site" },
                  ...(composeHref ? [{ value: "compose", label: "Docker Compose", description: "Runs the repository's compose file as a new service" }] : []),
                ]}
              />
            </Field>
            <Field label="Root directory" description="Build context inside the repository.">
              <InputGroup prefix="/">
                <Input value={v.rootDir.replace(/^\//, "")} onChange={(e) => set({ rootDir: `/${e.target.value.replace(/^\//, "")}` })} />
              </InputGroup>
            </Field>
            {v.builder === "buildpacks" && (
              <Field
                label={
                  <>
                    Builder image
                    <FromFile field="build.buildpacksBuilder" />
                  </>
                }
                optional
                description="Leave empty for heroku/builder:24. Paketo builders work too."
              >
                <Input
                  value={v.buildpacksBuilder}
                  onChange={(e) => set({ buildpacksBuilder: e.target.value })}
                  placeholder="heroku/builder:24"
                  className="font-mono text-sm"
                  spellCheck={false}
                />
              </Field>
            )}
            {(v.builder === "dockerfile" || v.builder === "auto") && (
              <>
                <Field
                  label={
                    <>
                      Dockerfile path
                      <FromFile field="build.dockerfile" />
                    </>
                  }
                >
                  <Input value={v.dockerfile} onChange={(e) => set({ dockerfile: e.target.value })} className="font-mono text-sm" />
                </Field>
                <Field
                  label={
                    <>
                      Target stage
                      <FromFile field="build.target" />
                    </>
                  }
                  optional
                >
                  <Input value={v.target} onChange={(e) => set({ target: e.target.value })} className="font-mono text-sm" />
                </Field>
              </>
            )}
          </div>
        )}
      </Section>

      {build.builder !== "dockerfile" && (
        <Section
          id="commands"
          title="Commands"
          description={
            build.builder === "auto"
              ? "Used when the repository has no Dockerfile. Leave empty to detect them."
              : build.builder === "buildpacks"
                ? "The buildpacks install and build the project themselves. Leave empty to use their start command."
                : "Leave empty to detect them from the project."
          }
          footerNote={REDEPLOY}
          initial={{
            installCommand: build.installCommand ?? "",
            buildCommand: build.buildCommand ?? "",
            startCommand: build.startCommand ?? "",
            publishDir: build.publishDir ?? "",
          }}
          onSave={(v) =>
            save({
              build: { installCommand: v.installCommand || null, buildCommand: v.buildCommand || null, startCommand: v.startCommand || null, publishDir: v.publishDir || null },
            })
          }
        >
          {(v, set) => (
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              {build.builder !== "buildpacks" && (
                <>
                  <Field
                    label={
                      <>
                        Install command
                        <FromFile field="build.installCommand" />
                      </>
                    }
                    optional
                  >
                    <Input value={v.installCommand} onChange={(e) => set({ installCommand: e.target.value })} placeholder="npm ci" className="font-mono text-sm" />
                  </Field>
                  <Field
                    label={
                      <>
                        Build command
                        <FromFile field="build.buildCommand" />
                      </>
                    }
                    optional
                  >
                    <Input value={v.buildCommand} onChange={(e) => set({ buildCommand: e.target.value })} placeholder="npm run build" className="font-mono text-sm" />
                  </Field>
                </>
              )}
              {build.builder !== "static" && (
                <Field
                  label={
                    <>
                      Start command
                      <FromFile field="build.startCommand" />
                    </>
                  }
                  optional
                >
                  <Input value={v.startCommand} onChange={(e) => set({ startCommand: e.target.value })} placeholder="npm start" className="font-mono text-sm" />
                </Field>
              )}
              {(build.builder === "auto" || build.builder === "static") && (
                <Field
                  label={
                    <>
                      Output directory
                      <FromFile field="build.publishDir" />
                    </>
                  }
                  optional
                  description="For static sites."
                >
                  <Input value={v.publishDir} onChange={(e) => set({ publishDir: e.target.value })} placeholder="dist" className="font-mono text-sm" />
                </Field>
              )}
            </div>
          )}
        </Section>
      )}

      <Section
        id="build-options"
        title="Build options"
        description="Arguments, when to build, and the build cache."
        footerNote={REDEPLOY}
        initial={{
          buildArgs: build.buildArgs ?? ([] as KeyValue[]),
          noCache: build.noCache ?? false,
          submodules: build.submodules ?? true,
          buildTimeoutMinutes: String(build.buildTimeoutMinutes ?? ""),
          watchPaths: (build.watchPaths ?? []).join("\n"),
        }}
        onSave={(v) =>
          save({
            build: {
              buildArgs: v.buildArgs.filter((a) => a.key.trim()),
              noCache: v.noCache,
              submodules: v.submodules,
              buildTimeoutMinutes: num(v.buildTimeoutMinutes),
              watchPaths: linesOf(v.watchPaths),
            },
          })
        }
        footerAction={() =>
          can("services.deploy") && (
            <Button size="sm" onClick={() => fresh.run()} loading={fresh.pending}>
              <RefreshCw /> Deploy without cache
            </Button>
          )
        }
      >
        {(v, set) => (
          <>
            <KeyValueEditor
              label={
                <>
                  Build arguments
                  <FromFile field="build.buildArgs" />
                </>
              }
              description="Passed as --build-arg. Use variables marked Build time for secrets."
              value={v.buildArgs}
              onChange={(buildArgs) => set({ buildArgs })}
              keyPlaceholder="NODE_VERSION"
              valuePlaceholder="22"
              addLabel="Add argument"
            />
            <Field
              label={
                <>
                  Watch paths
                  <FromFile field="build.watchPaths" />
                </>
              }
              optional
              description="One glob per line, like src/** or !docs/**. Pushes that change none of them do not deploy. Applies to push webhooks."
            >
              <Textarea
                value={v.watchPaths}
                onChange={(e) => set({ watchPaths: e.target.value })}
                rows={3}
                placeholder={"apps/web/**\npackages/ui/**"}
                className="font-mono text-xs"
              />
            </Field>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field
                label={
                  <>
                    Build timeout
                    <FromFile field="build.buildTimeoutMinutes" />
                  </>
                }
                optional
                description="Stop builds that run longer."
              >
                <InputGroup suffix="minutes">
                  <Input value={v.buildTimeoutMinutes} onChange={(e) => set({ buildTimeoutMinutes: digits(e.target.value) })} placeholder="No limit" inputMode="numeric" />
                </InputGroup>
              </Field>
            </div>
            <SwitchRow
              title={
                <>
                  Git submodules
                  <FromFile field="build.submodules" />
                </>
              }
              description="Clone submodules together with the repository."
              checked={v.submodules}
              onCheckedChange={(c) => set({ submodules: c })}
            />
            <SwitchRow
              title={
                <>
                  Always build without cache
                  <FromFile field="build.noCache" />
                </>
              }
              description="Slower, but every build starts from fresh base images."
              checked={v.noCache}
              onCheckedChange={(c) => set({ noCache: c })}
            />
          </>
        )}
      </Section>
    </>
  );
}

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
