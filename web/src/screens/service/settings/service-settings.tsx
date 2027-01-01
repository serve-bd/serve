import * as React from "react";
import { TagsSection } from "./tags-section";
import type { PickerRegistry } from "@/components/image-picker";
import { useRouter } from "@/lib/navigation";
import { Card, CardBody, CardHeader } from "@/components/ui/misc";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { useCan } from "@/components/permissions";
import { applyDatabaseChanges, updateService } from "@/actions/services";
import type { BuildConfig, RuntimeConfig, VolumeMount, MaintenanceConfig, PreviewDatabaseConfig, RequestLogConfig } from "@/lib/service-types";
import { AdvancedSection } from "./advanced-section";
import { DeploySection } from "./deploy-section";
import { HealthSection } from "./health-section";
import { ResourcesSection } from "./resources-section";
import { RuntimeSection } from "./runtime-section";
import { ApplyBar, DatabaseSections } from "./database-sections";
import type { DatabaseSettingsProps } from "./database-save";
import { DeployedCompose } from "./deployed-compose";
import { addPendingApply, clearPendingApply, usePendingApply } from "./pending-apply";
import { StorageSection } from "./storage-section";
import { ConfigFileProvider, ServeConfigCard } from "./serve-config";
import type { ServiceConfigFile, MonitorSummary } from "@/lib/api-types";
import { ComposeStorageSection } from "./compose-storage-section";
import { MonitoringSection, RequestLogSection } from "./monitoring-section";
import { LogDrainsSection } from "./log-drains-section";
import { ApprovalSection } from "./approval-section";
import type { DrainItem, DrainProject } from "@/screens/integrations/log-drains/log-drains";
import { MaintenanceSection } from "./maintenance-section";
import { PreviewDatabaseSection } from "./preview-database-section";
import { DistributionSection } from "./distribution-section";
import { updateDatabaseSettings } from "@/actions/databases";
import { type Source, ServerCard } from "./source-parts";
import { GeneralSection } from "./general-section";
import { GitSourceSection, ImageSourceSection, DockerfileSourceSection, BuildSettings } from "./source-sections";
import { PreviewsSection } from "./previews-section";
import { ComposeNetworkSection, ComposeFileSection } from "./compose-sections";
import { WebhooksSection } from "./webhooks-section";
import { DangerSection } from "./danger-section";

export type Props = {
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

export function ServiceSettings(props: Props) {
  const _router = useRouter();
  const can = useCan();
  const _confirm = useConfirm();
  const { service } = props;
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

  const { section } = props;
  const show = (id: string) => section === id;

  return (
    <ConfigFileProvider file={service.configFile} build={service.build} runtime={service.runtime}>
      <div className="flex min-w-0 flex-1 flex-col gap-6">
        {isDb && can("services.deploy") && <ApplyBar pending={pendingApply} running={running} applying={applyDb.pending} onApply={() => applyDb.run()} />}
        {show("general") && <GeneralSection props={props} save={save} />}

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

        {show("source") && service.source?.type === "git" && <GitSourceSection props={props} save={save} />}

        {show("previews") && service.type === "app" && (service.source?.type === "git" || service.source?.type === "image") && !service.isPreview && (
          <PreviewsSection props={props} save={save} />
        )}

        {show("previews") && service.type === "app" && (service.source?.type === "git" || service.source?.type === "image") && !service.isPreview && props.previewDatabase && (
          <PreviewDatabaseSection
            serviceId={service.id}
            config={props.previewDatabase.config}
            databases={props.previewDatabase.databases}
            previewsEnabled={service.previewsEnabled}
          />
        )}

        {show("source") && service.source?.type === "image" && <ImageSourceSection props={props} save={save} />}

        {show("source") && service.source?.type === "dockerfile" && <DockerfileSourceSection props={props} save={save} />}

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

        {show("build") && service.build && (service.source?.type === "git" || service.source?.type === "upload") && <BuildSettings props={props} save={save} />}

        {show("networking") && service.compose && <ComposeNetworkSection props={props} save={save} />}

        {show("compose") && service.compose && <ComposeFileSection props={props} save={save} />}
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

        {show("webhooks") && service.type !== "database" && <WebhooksSection props={props} />}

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

        {show("danger") && <DangerSection props={props} />}
      </div>
    </ConfigFileProvider>
  );
}
