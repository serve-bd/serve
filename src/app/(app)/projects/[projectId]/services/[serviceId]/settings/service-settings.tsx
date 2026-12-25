"use client";

import { toast } from "@/components/ui/toast";
import { TagsSection } from "./tags-section";
import { useDeleteGuard } from "@/app/(app)/account/confirm-identity";
import { ImagePicker, type PickerRegistry } from "@/components/image-picker";
import { typedServiceName } from "@/lib/service-name";
import { BranchField } from "@/components/branch-field";
import * as React from "react";
import { CodeEditor } from "@/components/code-editor";
import Link from "next/link";
import { useRouter } from "@/hooks/use-router";
import { ArrowRightLeft, Check, LayoutTemplate, RefreshCw, Server as ServerIcon, Trash2, TriangleAlert } from "lucide-react";
import { Button, buttonVariants } from "@/components/ui/button";
import { Card, CardBody, CardFooter, CardHeader, CopyField, TimeAgo } from "@/components/ui/misc";
import { SecretField } from "@/components/ui/secret-field";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { SwitchRow } from "@/components/ui/switch";
import { Checkbox } from "@/components/ui/checkbox";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { useCan } from "@/components/permissions";
import { applyDatabaseChanges, deleteService, moveService, regenerateWebhookSecret, updateService } from "@/server/actions/services";
import { cn } from "@/lib/utils";
import type { BuildConfig, RepoWebhook, RuntimeConfig, VolumeMount } from "@/server/services/types";
import { registerServiceWebhook, removeServiceWebhook } from "@/server/actions/integrations";
import { Section } from "./section";
import { normalizePreviewTemplate } from "@/lib/preview-url";
import { AdvancedSection, BuildSection, DeploySection, HealthSection, ResourcesSection, RuntimeSection } from "./config-sections";
import { ApplyBar, DatabaseSections, type DatabaseSettingsProps } from "./database-sections";
import { DeployedCompose } from "./deployed-compose";
import { addPendingApply, clearPendingApply, usePendingApply } from "./pending-apply";
import { StorageSection } from "./storage-section";
import { ConfigFileProvider, ServeConfigCard } from "./serve-config";
import type { ServiceConfigFile } from "@/server/db/schema";
import { ComposeStorageSection } from "./compose-storage-section";
import { MonitoringSection, RequestLogSection } from "./monitoring-section";
import { LogDrainsSection } from "./log-drains-section";
import { ApprovalSection } from "./approval-section";
import type { DrainItem, DrainProject } from "@/app/(app)/integrations/log-drains/log-drains";
import { MaintenanceSection } from "./maintenance-section";
import { PreviewDatabaseSection } from "./preview-database-section";
import type { MaintenanceConfig, PreviewDatabaseConfig, RequestLogConfig } from "@/server/services/types";
import { DistributionSection } from "./distribution-section";
import type { MonitorSummary } from "@/server/monitoring/queries";
import { updateDatabaseSettings } from "@/server/actions/databases";

type Source =
  | { type: "git"; repository: string; branch: string; credentialId?: string | null; webhook?: RepoWebhook | null; commitStatuses?: boolean; githubDeployments?: boolean }
  | { type: "image"; image: string; registryId: string | null; registryUsername: string | null; hasPassword: boolean }
  | { type: "dockerfile"; content: string }
  | { type: "upload" };

type Props = {
  projectId: string;
  /** Name of the service's environment (links to the new-service form keep it). */
  environmentName: string;
  service: {
    id: string;
    name: string;
    slug: string;
    hostname: string | null;
    type: string;
    autoDeploy: boolean;
    previewsEnabled: boolean;
    previewDomain: string | null;
    isPreview: boolean;
    source: Source | null;
    build: BuildConfig | null;
    runtime: RuntimeConfig;
    compose: { mode: "inline" | "git"; content: string; path: string; isolated: boolean } | null;
    database: { engine: string; version: string } | null;
    status: string;
    /** The serve.json the last new deploy applied (apps from Git or the CLI). */
    configFile: ServiceConfigFile | null;
  };
  /** Database services: everything the database sections need. */
  db: (Omit<DatabaseSettingsProps, "onNeedsRestart" | "serviceId" | "running" | "restartPolicy" | "stopTimeout"> & { dataPath: string; defaultDataPath: string }) | null;
  versions: string[];
  credentials: { id: string; name: string; provider: string }[];
  /** Saved container registries an image service can pull with. */
  imageRegistries: PickerRegistry[];
  nixpacks: boolean;
  webhookUrl: string;
  viaGithubApp: boolean;
  /** The git credential is a token or OAuth connection Serve can add repository webhooks with. */
  managedWebhook?: boolean;
  webhookSecret: string;
  deployHookUrl: string;
  /** The role cannot see secret values: secrets arrive masked and are not copyable. */
  hideSecrets?: boolean;
  /** Server the service runs on, and the servers it could move to. */
  server: { id: string; name: string; host: string; isLocal: boolean };
  servers: { id: string; name: string; host: string; status: string; isLocal: boolean }[];
  /** Admin of the Root organization: may grant host access (privileged, capabilities). */
  isRootAdmin: boolean;
  /** The settings sub-page shown. */
  section: string;
  /** Uptime check (only loaded for the Monitoring page). */
  monitoring?: { monitor: MonitorSummary["monitor"]; defaultUrl: string | null };
  /** Request log settings (apps and stacks that are not previews). */
  requestLog?: { config: RequestLogConfig; kept: number; hasDomains: boolean };
  /** The service's own deploy approval (apps and stacks). */
  approval?: { mode: "always" | "never" | null; projectWaits: boolean; canChange: boolean };
  /** The service's tags and the organization's (only loaded for the General page). */
  tags?: { names: string[]; all: { name: string; color: string }[]; canEdit: boolean };
  /** The organization's log drains (only loaded for the Log drains page). */
  logDrains?: { drains: DrainItem[]; projects: DrainProject[]; canManage: boolean };
  /** Maintenance page (only loaded for the Maintenance page). */
  maintenance?: { config: MaintenanceConfig | null; domains: string[]; traefikBehindProxy?: boolean };
  /** Database copies for previews (only loaded for the Source page of Git apps). */
  previewDatabase?: { config: PreviewDatabaseConfig | null; databases: { id: string; name: string; engine: string; label: string }[]; previewVars: string[] };
  /** Build server, registry and extra servers (only loaded for the Servers & registry page). */
  distribution?: Omit<React.ComponentProps<typeof DistributionSection>, "serviceId" | "projectId" | "slug" | "primary">;
  /** Why the git provider refused this service's commit statuses lately (only loaded for the Source page). */
  commitStatusProblem?: string | null;
  /** The same for GitHub Deployments. */
  githubDeploymentsProblem?: string | null;
  /** Database services of the environment, for "back up before each deploy". */
  deployDatabases?: { id: string; name: string }[];
};

function ServerCard({ service, server, servers }: { service: Props["service"]; server: Props["server"]; servers: Props["servers"] }) {
  const router = useRouter();
  const confirm = useConfirm();
  const others = servers.filter((s) => s.id !== server.id);
  const [target, setTarget] = React.useState<string | null>(null);
  const move = useAction((force: boolean) => moveService(service.id, target!, { force }), {
    onSuccess: () => {
      setTarget(null);
      router.refresh();
    },
  });
  const to = servers.find((s) => s.id === target);
  return (
    <Card id="server" className="scroll-mt-6">
      <CardHeader title="Server" description="The machine this service runs on." />
      <CardBody className="flex flex-col gap-4 py-5">
        <div className="flex items-center gap-3">
          <span className={cn("flex size-9 flex-none items-center justify-center rounded-lg", server.isLocal ? "bg-fg text-bg" : "bg-surface-2 text-fg-2 ring-1 ring-line")}>
            <ServerIcon className="size-4" />
          </span>
          <div className="flex min-w-0 flex-col">
            <span className="truncate text-sm font-medium text-fg">{server.name}</span>
            <span className="truncate font-mono text-xs text-muted-foreground">{server.isLocal ? "The server this dashboard runs on" : server.host}</span>
          </div>
        </div>
        {!service.isPreview && others.length > 0 && (
          <div className="flex flex-col gap-2 border-t border-line pt-4 sm:flex-row sm:items-end">
            <Field label="Move to" className="min-w-0 flex-1">
              <Select
                value={target}
                onValueChange={setTarget}
                placeholder="Choose a server"
                options={others.map((s) => ({
                  value: s.id,
                  label: s.isLocal ? `${s.name} (this server)` : s.name,
                  description: s.isLocal ? "Where this dashboard runs" : s.host,
                  disabled: !s.isLocal && s.status !== "ready",
                }))}
              />
            </Field>
            <Button
              disabled={!target}
              loading={move.pending}
              onClick={async () => {
                if (!to) return;
                const isDb = service.type === "database";
                const ok = await confirm({
                  title: `Move ${service.name} to ${to.name}?`,
                  description: isDb
                    ? `The database starts empty on ${to.name}. Its data stays in a volume on ${server.name}. Back it up first and restore the backup after the move.`
                    : `The containers on ${server.name} stop and deploy again on ${to.name}. Expect a short downtime. Volumes are not copied, and domains pointing at ${server.name} must be pointed at ${to.name}.`,
                  confirmLabel: isDb ? "Move without data" : "Move service",
                  danger: isDb,
                });
                if (ok) await move.run(isDb);
              }}
            >
              <ArrowRightLeft /> Move
            </Button>
          </div>
        )}
      </CardBody>
    </Card>
  );
}

const PROVIDER_NAMES: Record<string, string> = {
  github: "GitHub",
  "github-app": "GitHub",
  gitlab: "GitLab",
  gitea: "Gitea or Forgejo",
  bitbucket: "Bitbucket",
  "bitbucket-dc": "Bitbucket",
};

/** Report deployments on their commits: needs a git connection that can write commit statuses. */
function CommitStatusRow({
  credentialId,
  credentials,
  checked,
  onChange,
}: {
  credentialId: string;
  credentials: Props["credentials"];
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  const provider = credentials.find((c) => c.id === credentialId)?.provider;
  const name = provider ? PROVIDER_NAMES[provider] : undefined;
  const description =
    credentialId === "public"
      ? "Needs a git connection under Access: a public repository gives no token to report with."
      : !name
        ? "A deploy key cannot report to the provider. Use a token, an OAuth connection or the GitHub App."
        : `Each deployment shows as a check on its commit and pull request in ${name}: building, deployed or failed, with a link to the deployment.`;
  return <SwitchRow title="Report deployments on commits" description={description} checked={checked && !!name} disabled={!name} onCheckedChange={onChange} />;
}

function GitProblem({ text }: { text?: string | null }) {
  if (!text) return null;
  return (
    <p className="flex gap-2 rounded-xl border border-warn/25 bg-warn-soft px-3.5 py-2.5 text-xs leading-relaxed text-fg-2">
      <TriangleAlert className="mt-px size-3.5 flex-none text-warn" />
      <span>{text} Serve tries again with a later deployment.</span>
    </p>
  );
}

export function ServiceSettings(props: Props) {
  const router = useRouter();
  const can = useCan();
  const confirm = useConfirm();
  const { service } = props;
  const savedCredential = service.source?.type === "git" ? service.source.credentialId : null;
  const save = useAction((patch: Parameters<typeof updateService>[1]) => updateService(service.id, patch));
  // Kept outside the page so it survives moving between settings sub-pages.
  const pendingApply = usePendingApply(service.id);
  const needsRestart = React.useCallback((what: string) => addPendingApply(service.id, what), [service.id]);
  const applyDb = useAction(() => applyDatabaseChanges(service.id), { onSuccess: () => clearPendingApply(service.id) });
  const saveDataMount = useAction((dataMountPath: string | null) => updateDatabaseSettings(service.id, { dataMountPath }));
  const isDb = service.type === "database";
  const running = service.status === "running" || service.status === "deploying" || service.status === "restarting";
  /** Runtime saves on a database also need a restart. */
  const saveRuntime = async (patch: Parameters<typeof updateService>[1], what: string) => {
    const r = await save.run(patch);
    if (r !== undefined && isDb) needsRestart(what);
    return r;
  };
  const saveStorage = async (volumes: VolumeMount[], dataMountPath?: string | null) => {
    const r = await save.run({ runtime: { volumes } });
    if (r === undefined) return undefined;
    if (isDb && dataMountPath !== undefined) {
      if ((await saveDataMount.run(dataMountPath)) === undefined) return undefined;
    }
    if (isDb) needsRestart("Storage");
    return r;
  };
  const regen = useAction(() => regenerateWebhookSecret(service.id));
  const deleteGuard = useDeleteGuard();
  const remove = useAction((volumes: boolean, password: string | null) => deleteGuard.guard(() => deleteService(service.id, volumes, password)), {
    refresh: false,
    onSuccess: (d) => {
      if (d?.warning) toast.warning(`${service.name} deleted`, d.warning);
      router.replace(`/projects/${props.projectId}`);
    },
  });
  const [removeVolumes, setRemoveVolumes] = React.useState(true);

  const { section } = props;
  const show = (id: string) => section === id;

  return (
    <ConfigFileProvider file={service.configFile} build={service.build} runtime={service.runtime}>
      <div className="flex min-w-0 flex-1 flex-col gap-6">
        {isDb && can("services.deploy") && <ApplyBar pending={pendingApply} running={running} applying={applyDb.pending} onApply={() => applyDb.run()} />}
        {show("general") && (
          <Section
            id="general"
            title="General"
            // The name it answers to is shown as is: its own slug until another one is chosen.
            initial={{ name: service.name, hostname: service.hostname ?? service.slug }}
            onSave={(v) => save.run({ name: v.name, ...(service.type !== "compose" ? { hostname: v.hostname.trim() || null } : {}) })}
            footerNote={service.type !== "compose" ? "A new hostname applies after redeploying this service and the services that reference it." : undefined}
          >
            {(v, set) => (
              <>
                <Field label="Service name" description="Letters, numbers and hyphens. Other services reference it as ${{name.KEY}}, so it is unique in the environment.">
                  <Input value={v.name} onChange={(e) => set({ name: typedServiceName(e.target.value) })} required />
                </Field>
                {service.type === "compose" ? (
                  <Field label="Private hostname" description="Other services in this environment reach this one at this hostname.">
                    <CopyField value={service.slug} />
                  </Field>
                ) : (
                  <Field
                    label="Private hostname"
                    description={
                      v.hostname.trim() && v.hostname.trim() !== service.slug
                        ? `Other services in this environment reach this one at this name. ${service.slug} keeps working as well.`
                        : "Other services in this environment reach this one at this name."
                    }
                  >
                    <Input
                      value={v.hostname}
                      onChange={(e) => set({ hostname: e.target.value.toLowerCase().replace(/[^a-z0-9-]/g, "") })}
                      maxLength={63}
                      className="font-mono text-sm"
                    />
                  </Field>
                )}
              </>
            )}
          </Section>
        )}

        {show("general") &&
          !service.isPreview &&
          ((service.type === "app" && (service.source?.type === "git" || service.source?.type === "upload")) ||
            (service.type === "compose" && service.compose?.mode === "git")) && <ServeConfigCard serviceId={service.id} canManage={can("services.manage")} />}

        {show("general") && props.tags && <TagsSection serviceId={service.id} tags={props.tags.names} all={props.tags.all} canEdit={props.tags.canEdit} />}

        {show("server") && <ServerCard service={service} server={props.server} servers={props.servers} />}

        {props.db && (
          <DatabaseSections
            section={section}
            {...props.db}
            serviceId={service.id}
            running={running}
            restartPolicy={service.runtime.restartPolicy}
            stopTimeout={service.runtime.stopTimeout ?? null}
            onNeedsRestart={needsRestart}
          />
        )}

        {show("source") && service.source?.type === "git" && (
          <Section
            id="source"
            title="Source"
            description={<>The repository and branch to build from.</>}
            initial={{
              repository: service.source.repository,
              branch: service.source.branch,
              credentialId: service.source.credentialId ?? "public",
              autoDeploy: service.autoDeploy,
              commitStatuses: service.source.commitStatuses !== false,
              githubDeployments: service.source.githubDeployments === true,
            }}
            onSave={(v) =>
              save.run({
                source: {
                  type: "git",
                  repository: v.repository,
                  branch: v.branch,
                  credentialId: v.credentialId === "public" ? null : v.credentialId,
                  // A preview follows its app's choice.
                  ...(service.isPreview ? {} : { commitStatuses: v.commitStatuses, githubDeployments: v.githubDeployments }),
                },
                autoDeploy: v.autoDeploy,
              })
            }
          >
            {(v, set) => (
              <>
                <Field label="Repository">
                  <Input value={v.repository} onChange={(e) => set({ repository: e.target.value })} className="font-mono text-sm" />
                </Field>
                <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                  <Field label="Branch">
                    <BranchField
                      repository={v.repository}
                      credentialId={v.credentialId === "public" ? null : v.credentialId}
                      value={v.branch}
                      onChange={(branch) => set({ branch })}
                    />
                  </Field>
                  <Field label="Access">
                    <Select
                      value={v.credentialId}
                      onValueChange={(c) => set({ credentialId: c })}
                      options={[{ value: "public", label: "Public repository" }, ...props.credentials.map((c) => ({ value: c.id, label: c.name }))]}
                    />
                  </Field>
                </div>
                <SwitchRow
                  title="Deploy on push"
                  description="Pushes to this branch trigger a deployment through the webhook below."
                  checked={v.autoDeploy}
                  onCheckedChange={(c) => set({ autoDeploy: c })}
                />
                {!service.isPreview && (
                  <CommitStatusRow credentialId={v.credentialId} credentials={props.credentials} checked={v.commitStatuses} onChange={(c) => set({ commitStatuses: c })} />
                )}
                {!service.isPreview && v.commitStatuses && v.credentialId === savedCredential && <GitProblem text={props.commitStatusProblem} />}
                {!service.isPreview && /^github/.test(props.credentials.find((c) => c.id === v.credentialId)?.provider ?? "") && (
                  <>
                    <SwitchRow
                      title="GitHub Deployments"
                      description="Also lists each deployment under Deployments in the repository, with a button on the pull request that opens the app."
                      checked={v.githubDeployments}
                      onCheckedChange={(c) => set({ githubDeployments: c })}
                    />
                    {v.githubDeployments && v.credentialId === savedCredential && <GitProblem text={props.githubDeploymentsProblem} />}
                  </>
                )}
              </>
            )}
          </Section>
        )}

        {show("previews") && service.type === "app" && (service.source?.type === "git" || service.source?.type === "image") && !service.isPreview && (
          <Section
            id="previews"
            title="Preview deployments"
            description={
              service.source?.type === "image" ? (
                <>Run other tags of this image as previews, each with its own address. Start them on the Previews tab.</>
              ) : (
                <>Every pull request runs as its own preview with its own address. It is removed when the pull request closes.</>
              )
            }
            initial={{ previewsEnabled: service.previewsEnabled, previewDomain: service.previewDomain ?? "" }}
            onSave={(v) => save.run({ previewsEnabled: v.previewsEnabled, previewDomain: v.previewDomain.trim() || null })}
          >
            {(v, set) => {
              const template = normalizePreviewTemplate(v.previewDomain);
              return (
                <>
                  <SwitchRow
                    title={service.source?.type === "image" ? "Allow previews" : "Deploy pull requests"}
                    description={
                      service.source?.type === "image"
                        ? "Previews of an image app are started by hand, or through the API, with the tag to run."
                        : "Pull request events arrive through the same webhook as pushes. Pull requests from forks are never deployed."
                    }
                    checked={v.previewsEnabled}
                    onCheckedChange={(c) => set({ previewsEnabled: c })}
                  />
                  <Field
                    label="URL template"
                    optional
                    description={
                      <>
                        Where each preview is reached. <code className="font-mono">{"{pr}"}</code> becomes the pull request number. Empty: a generated address.
                      </>
                    }
                  >
                    <Input
                      value={v.previewDomain}
                      onChange={(e) => set({ previewDomain: e.target.value })}
                      placeholder="pr-{pr}.example.com"
                      className="font-mono"
                      autoComplete="off"
                      spellCheck={false}
                    />
                  </Field>
                  {template && (
                    <div className="flex flex-col gap-1.5 rounded-xl border border-line bg-surface-2 px-3.5 py-3 text-xs">
                      <span className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
                        <span className="text-muted-foreground">Pull request #12</span>
                        <span className="min-w-0 truncate font-mono text-fg">{template.replace("{pr}", "12")}</span>
                      </span>
                      <span className="leading-relaxed text-muted-foreground">
                        Through a Cloudflare Tunnel, or with its DNS in a connected Cloudflare account, each preview gets its own DNS record. Otherwise point a wildcard record{" "}
                        <code className="font-mono text-fg-2">*.{template.slice(template.indexOf(".") + 1)}</code> at this server.
                      </span>
                    </div>
                  )}
                  {v.previewsEnabled && props.previewDatabase && !props.previewDatabase.config && (
                    <p className="flex gap-2 rounded-xl border border-warn/25 bg-warn-soft px-3.5 py-2.5 text-xs leading-relaxed text-fg-2">
                      <TriangleAlert className="mt-px size-3.5 flex-none text-warn" />
                      <span>
                        Previews get this app&apos;s variables, so they use its production database
                        {props.previewDatabase.previewVars.length ? ` unless one of your preview variables (${props.previewDatabase.previewVars.join(", ")}) replaces it` : ""}.
                        Turn on &quot;Copy a database for each preview&quot; below, or set{" "}
                        {service.previewsEnabled ? (
                          <Link href={`/projects/${props.projectId}/services/${service.id}/variables?tab=previews`} className="text-primary hover:underline">
                            preview variables
                          </Link>
                        ) : (
                          "preview variables on the Variables tab after you save"
                        )}
                        .
                      </span>
                    </p>
                  )}
                </>
              );
            }}
          </Section>
        )}

        {show("previews") && service.type === "app" && (service.source?.type === "git" || service.source?.type === "image") && !service.isPreview && props.previewDatabase && (
          <PreviewDatabaseSection
            serviceId={service.id}
            config={props.previewDatabase.config}
            databases={props.previewDatabase.databases}
            previewsEnabled={service.previewsEnabled}
          />
        )}

        {show("source") && service.source?.type === "image" && (
          <Section
            id="source"
            title="Image"
            initial={{
              image: service.source.image,
              registry: service.source.registryId ?? (service.source.registryUsername ? "manual" : ""),
              registryUsername: service.source.registryUsername ?? "",
              registryPassword: "",
            }}
            onSave={(v) => {
              const saved = props.imageRegistries.some((r) => r.id === v.registry) ? v.registry : null;
              const manual = v.registry === "manual";
              return save.run({
                source: {
                  type: "image",
                  image: v.image.trim(),
                  registryId: saved,
                  registryUsername: manual ? v.registryUsername || null : null,
                  registryPassword: !manual ? null : v.registryPassword ? v.registryPassword : v.registryUsername ? undefined : null,
                },
              });
            }}
          >
            {(v, set) => (
              <>
                <ImagePicker registries={props.imageRegistries} registry={v.registry} image={v.image} onChange={(registry, image) => set({ registry, image })} />
                {v.registry === "manual" && (
                  <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                    <Field label="Registry username" optional>
                      <Input value={v.registryUsername} onChange={(e) => set({ registryUsername: e.target.value })} autoComplete="off" />
                    </Field>
                    <Field
                      label="Registry password"
                      optional
                      description={service.source?.type === "image" && service.source.hasPassword ? "Leave empty to keep the saved password." : undefined}
                    >
                      <Input type="password" value={v.registryPassword} onChange={(e) => set({ registryPassword: e.target.value })} autoComplete="new-password" />
                    </Field>
                  </div>
                )}
              </>
            )}
          </Section>
        )}

        {show("source") && service.source?.type === "dockerfile" && (
          <Section
            id="source"
            title="Dockerfile"
            description="Built on every deploy. The build has no other files: COPY and ADD of local files fail. Build-time variables are passed as build arguments."
            footerNote="Applies on the next deploy"
            initial={{ content: service.source.content }}
            onSave={(v) => save.run({ source: { type: "dockerfile", content: v.content } })}
          >
            {(v, set) => <CodeEditor value={v.content} onChange={(content) => set({ content })} minRows={12} maxHeight="40rem" aria-label="Dockerfile" />}
          </Section>
        )}

        {show("source") && service.source?.type === "upload" && (
          <Card id="source" className="scroll-mt-6">
            <CardHeader title="Source" description="This app has no repository. Each deploy uploads the project folder from your computer." />
            <CardBody className="flex flex-col gap-2 py-5 text-sm text-fg-2">
              <p>
                Deployed from the CLI: run <code className="rounded bg-surface-2 px-1.5 py-0.5 font-mono text-xs text-fg">serve deploy</code> in the project folder.
              </p>
              <p className="text-muted-foreground">The files of the last 5 uploads are kept, so Redeploy builds them again without the CLI.</p>
            </CardBody>
          </Card>
        )}

        {show("build") && service.build && (service.source?.type === "git" || service.source?.type === "upload") && (
          <BuildSection
            serviceId={service.id}
            build={service.build}
            nixpacks={props.nixpacks}
            save={save.run}
            composeHref={
              service.source?.type === "git" && !service.isPreview
                ? `/projects/${props.projectId}/new?${new URLSearchParams({
                    env: props.environmentName,
                    type: "git",
                    builder: "compose",
                    repo: service.source.repository,
                    branch: service.source.branch,
                    server: props.server.id,
                    ...(service.build?.rootDir && service.build.rootDir !== "/" ? { root: service.build.rootDir } : {}),
                    ...(service.source.credentialId ? { credential: service.source.credentialId } : {}),
                  })}`
                : undefined
            }
          />
        )}

        {show("networking") && service.compose && (
          <Section
            id="networking"
            title="Network"
            description="Who the services of this stack can reach on the private network."
            initial={{ reach: !service.compose.isolated }}
            onSave={(v) => save.run({ compose: { isolated: !v.reach } })}
            footerNote="Applies on the next deploy."
          >
            {(v, set) => (
              <>
                <SwitchRow
                  title="Reach other services in this environment"
                  description={
                    v.reach
                      ? "The stack's services can connect to databases and apps of this environment, and they can connect to it."
                      : "The stack keeps to itself: its services reach only each other. Domains still work; the proxy joins the stack's own network."
                  }
                  checked={v.reach}
                  onCheckedChange={(c) => set({ reach: c })}
                />
                {!v.reach && (
                  <p className="rounded-xl border border-warn/25 bg-warn-soft px-3.5 py-2.5 text-xs leading-relaxed text-fg-2">
                    References like <span className="font-mono">{"${{postgres.DATABASE_URL}}"}</span> still resolve, but the address is not reachable from this stack. Add the
                    database to the compose file instead.
                  </p>
                )}
              </>
            )}
          </Section>
        )}

        {show("compose") && service.compose && (
          <Section
            id="compose"
            title="Compose file"
            description={service.compose.mode === "git" ? "Read from the repository on every deploy." : "Edit the stack and deploy to apply."}
            initial={{ content: service.compose.content, path: service.compose.path }}
            onSave={(v) => save.run({ compose: service.compose?.mode === "git" ? { path: v.path } : { content: v.content } })}
            footerAction={() =>
              service.compose?.mode === "inline" &&
              can("integrations.manage") && (
                <Link href={`/templates/new?service=${service.id}`} className={buttonVariants({ variant: "ghost", size: "sm" })}>
                  <LayoutTemplate /> Save as template
                </Link>
              )
            }
          >
            {(v, set) =>
              service.compose?.mode === "git" ? (
                <Field label="Compose file path">
                  <Input value={v.path} onChange={(e) => set({ path: e.target.value })} className="font-mono text-sm" />
                </Field>
              ) : (
                <CodeEditor value={v.content} onChange={(content) => set({ content })} minRows={14} maxHeight="40rem" aria-label="docker-compose.yml" />
              )
            }
          </Section>
        )}
        {show("compose") && service.compose && <DeployedCompose serviceId={service.id} />}
        {show("compose") && service.compose && props.approval && <ApprovalSection serviceId={service.id} projectId={props.projectId} {...props.approval} />}

        {service.type === "app" && (
          <>
            {show("deploy") && <DeploySection runtime={service.runtime} save={save.run} databases={props.deployDatabases ?? []} />}
            {show("deploy") && props.approval && <ApprovalSection serviceId={service.id} projectId={props.projectId} {...props.approval} />}
            {show("health") && <HealthSection runtime={service.runtime} save={save.run} />}
            {show("runtime") && <RuntimeSection runtime={service.runtime} save={save.run} />}
          </>
        )}

        {show("storage") && props.db && (
          <StorageSection
            serviceId={service.id}
            volumes={service.runtime.volumes}
            running={running}
            isRootAdmin={props.isRootAdmin}
            onSave={saveStorage}
            data={{ mountPath: props.db.dataPath, defaultPath: props.db.defaultDataPath }}
          />
        )}

        {show("resources") && service.type !== "compose" && <ResourcesSection runtime={service.runtime} save={(p) => saveRuntime(p, "Resources")} />}

        {show("storage") && service.type === "app" && (
          <StorageSection serviceId={service.id} volumes={service.runtime.volumes} running={running} isRootAdmin={props.isRootAdmin} onSave={saveStorage} />
        )}

        {show("storage") && service.compose && (
          <ComposeStorageSection serviceId={service.id} mode={service.compose.mode} content={service.compose.content} running={running} isRootAdmin={props.isRootAdmin} />
        )}

        {show("advanced") && service.type !== "compose" && <AdvancedSection runtime={service.runtime} save={(p) => saveRuntime(p, "Advanced")} isRootAdmin={props.isRootAdmin} />}

        {show("webhooks") && service.type !== "database" && (
          <Card id="webhooks" className="scroll-mt-6">
            <CardHeader
              title="Webhooks"
              description={
                service.source?.type === "upload"
                  ? "Trigger deployments from CI. Git webhooks do not apply: this app is deployed from the CLI."
                  : "Trigger deployments from your Git provider or CI."
              }
            />
            <CardBody className="flex flex-col gap-4 py-5">
              {service.source?.type === "upload" ? null : props.viaGithubApp ? (
                <>
                  <p className="flex items-start gap-2 rounded-xl bg-ok-soft px-3.5 py-3 text-sm leading-relaxed text-fg-2">
                    <Check className="mt-0.5 size-4 shrink-0 text-ok" />
                    Push and pull request events arrive automatically through the GitHub App. No webhook setup is needed.
                  </p>
                  <details className="group text-sm">
                    <summary className="cursor-pointer text-muted-foreground select-none hover:text-fg">Git webhook URL, for a webhook of your own</summary>
                    <div className="mt-3">
                      <Field
                        label="Git webhook URL"
                        description="Not needed with the GitHub App: a webhook added as well deploys every push twice. Use the secret below. Content type: application/json."
                      >
                        <CopyField value={props.webhookUrl} />
                      </Field>
                    </div>
                  </details>
                </>
              ) : (
                <>
                  {props.managedWebhook && service.source?.type === "git" && <RepoWebhookStatus serviceId={service.id} webhook={service.source.webhook ?? null} />}
                  <Field
                    label="Git webhook URL"
                    description={
                      props.managedWebhook
                        ? "This is added to the repository for you. Add it yourself only if automatic setup is not possible."
                        : "Add to GitHub, GitLab, Gitea or Bitbucket as a push webhook. Use the secret below. Content type: application/json."
                    }
                  >
                    <CopyField value={props.webhookUrl} />
                  </Field>
                </>
              )}
              <Field label="Webhook secret">
                <div className="flex gap-2">
                  <SecretField value={props.webhookSecret} hidden={props.hideSecrets} className="flex-1" />
                  <Button
                    onClick={async () => {
                      if (
                        await confirm({
                          title: "Generate a new secret?",
                          description: "Existing webhooks and deploy hooks stop working until you update them.",
                          confirmLabel: "Generate",
                        })
                      )
                        regen.run();
                    }}
                    loading={regen.pending}
                  >
                    <RefreshCw /> Rotate
                  </Button>
                </div>
              </Field>
              <Field
                label="Deploy hook"
                description={service.source?.type === "upload" ? "POST to this URL to build the newest upload again." : "POST to this URL from CI to deploy the latest commit."}
              >
                <SecretField value={props.deployHookUrl} hidden={props.hideSecrets} shape={props.deployHookUrl} />
              </Field>
            </CardBody>
          </Card>
        )}

        {show("maintenance") && props.maintenance && (
          <MaintenanceSection
            serviceId={service.id}
            config={props.maintenance.config}
            domains={props.maintenance.domains}
            traefikBehindProxy={props.maintenance.traefikBehindProxy}
          />
        )}
        {show("servers") && props.distribution && (
          <DistributionSection
            // A new main server (Make main) changes the saved servers: start the form again from them.
            key={`${props.server.id}:${JSON.stringify(props.distribution.initial)}`}
            serviceId={service.id}
            projectId={props.projectId}
            slug={service.slug}
            primary={{ id: props.server.id, name: props.server.name }}
            {...props.distribution}
          />
        )}

        {show("monitoring") && props.monitoring && (
          <MonitoringSection serviceId={service.id} type={service.type} monitor={props.monitoring.monitor} defaultUrl={props.monitoring.defaultUrl} />
        )}
        {show("monitoring") && props.requestLog && (
          <RequestLogSection
            serviceId={service.id}
            config={props.requestLog.config}
            kept={props.requestLog.kept}
            hasDomains={props.requestLog.hasDomains}
            metricsHref={`/projects/${props.projectId}/services/${service.id}/metrics?tab=traffic`}
          />
        )}

        {show("log-drains") && props.logDrains && <LogDrainsSection serviceId={service.id} projectId={props.projectId} {...props.logDrains} />}

        {show("danger") && (
          <Card id="danger" className="scroll-mt-6 border-bad/30">
            <CardHeader
              title="Delete service"
              description="Stops and removes all containers, images, domains and backups on this server for this service. Backup copies in S3 stay."
            />
            <CardBody className="flex flex-col gap-3">
              <label className="flex items-center gap-2 text-sm text-fg-2">
                <Checkbox checked={removeVolumes} onCheckedChange={(c) => setRemoveVolumes(!!c)} />
                Also delete volumes and stored data
              </label>
            </CardBody>
            <CardFooter className="justify-end">
              <Button
                variant="danger"
                size="sm"
                loading={remove.pending}
                onClick={async () => {
                  let password: string | null = null;
                  if (
                    await confirm({
                      password: (p) => {
                        password = p;
                      },
                      title: `Delete ${service.name}?`,
                      description: removeVolumes
                        ? "All data stored in volumes is permanently deleted. This cannot be undone."
                        : service.type === "database"
                          ? "The data is kept on the server. Start a new database from it on the New service page."
                          : "Volumes are kept on the server.",
                      confirmLabel: "Delete service",
                      danger: true,
                      typeToConfirm: service.name,
                    })
                  )
                    remove.run(removeVolumes, password);
                }}
              >
                <Trash2 /> Delete service
              </Button>
              {deleteGuard.dialog}
            </CardFooter>
          </Card>
        )}
      </div>
    </ConfigFileProvider>
  );
}

const hookProviderNames: Record<string, string> = { github: "GitHub", gitlab: "GitLab", gitea: "Gitea", bitbucket: "Bitbucket", "bitbucket-dc": "Bitbucket" };

/** Status of the repository webhook Serve manages through the provider API. */
function RepoWebhookStatus({ serviceId, webhook }: { serviceId: string; webhook: RepoWebhook | null }) {
  const register = useAction(() => registerServiceWebhook(serviceId));
  const remove = useAction(() => removeServiceWebhook(serviceId));
  const name = webhook ? hookProviderNames[webhook.provider] : "the provider";
  if (webhook?.id) {
    return (
      <div className="flex flex-wrap items-center gap-3 rounded-xl bg-ok-soft px-3.5 py-3 text-sm text-fg-2">
        <Check className="size-4 shrink-0 text-ok" />
        <span className="min-w-0 flex-1">
          Registered on {name} · hook <span className="font-mono">#{webhook.id.replace(/[{}]/g, "").slice(0, 12)}</span> · <TimeAgo date={webhook.createdAt} />
        </span>
        <Button size="sm" variant="ghost" onClick={() => register.run()} loading={register.pending}>
          <RefreshCw /> Re-register
        </Button>
        <Button size="sm" variant="ghost" onClick={() => remove.run()} loading={remove.pending}>
          Remove
        </Button>
      </div>
    );
  }
  return (
    <div className="flex flex-wrap items-center gap-3 rounded-xl bg-warn-soft px-3.5 py-3 text-sm text-fg-2">
      <TriangleAlert className="size-4 shrink-0 text-warn" />
      <span className="min-w-0 flex-1">
        {webhook?.error ? (
          <>
            Could not add the webhook on {name}: {webhook.error}
          </>
        ) : (
          "Deploy on push is not set up on the repository yet."
        )}
      </span>
      <Button size="sm" onClick={() => register.run()} loading={register.pending}>
        <RefreshCw /> {webhook?.error ? "Retry" : "Register webhook"}
      </Button>
    </div>
  );
}
