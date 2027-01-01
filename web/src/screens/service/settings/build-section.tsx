import { RefreshCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input, InputGroup, Textarea } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { SwitchRow } from "@/components/ui/switch";
import { useAction } from "@/hooks/use-action";
import { useCan } from "@/components/permissions";
import { useRouter } from "@/lib/navigation";
import { useConfirm } from "@/components/ui/confirm";
import { deployWithoutCache } from "@/actions/services";
import type { BuildConfig, KeyValue } from "@/lib/service-types";
import { digits, KeyValueEditor, linesOf, num, Section } from "./section";
import { NixpacksHint } from "@/components/nixpacks-hint";
import { FromFile } from "./serve-config";
import { type Save, REDEPLOY } from "./section-save";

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
