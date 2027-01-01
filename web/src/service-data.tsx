import type * as React from "react";
import type { BackupsManager } from "@/app/(app)/projects/[projectId]/services/[serviceId]/backups/backups-manager";
import type { ComposeBackups } from "@/app/(app)/projects/[projectId]/services/[serviceId]/backups/compose-backups";
import type { DatabaseOverview } from "@/app/(app)/projects/[projectId]/services/[serviceId]/database-overview";
import type { ServiceOverview } from "@/app/(app)/projects/[projectId]/services/[serviceId]/overview";
import { PreviewsCard } from "@/app/(app)/projects/[projectId]/services/[serviceId]/previews/previews-list";
import { UptimeCard } from "@/app/(app)/projects/[projectId]/services/[serviceId]/uptime-card";

type AppProps = React.ComponentProps<typeof ServiceOverview>;
type DatabaseProps = React.ComponentProps<typeof DatabaseOverview>;
type Uptime = React.ComponentProps<typeof UptimeCard>["summary"];

/** GET .../overview: of an app or a stack, or of a database. */
export type AppOverview = Omit<AppProps, "previewsCard"> & { previews: React.ComponentProps<typeof PreviewsCard>["previews"] | null };
export type DatabaseData = { database: Omit<DatabaseProps, "uptime" | "uptimeInSide" | "viewerIp"> & { uptime: Uptime }; imageCheck: AppProps["service"]["imageCheck"] };
export type OverviewAnswer = AppOverview | DatabaseData;

export const overviewProps = ({ previews, ...data }: AppOverview): AppProps => ({
  ...data,
  previewsCard: previews && <PreviewsCard key="previews" projectId={data.projectId} serviceId={data.service.id} previews={previews} />,
});

export const databaseProps = ({ database: { uptime, ...data } }: DatabaseData): Omit<DatabaseProps, "viewerIp"> => ({
  ...data,
  uptime: <UptimeCard summary={uptime} settingsHref={`/projects/${data.projectId}/services/${data.serviceId}/settings/monitoring`} />,
  uptimeInSide: !uptime.monitor,
});

/** GET .../backups: of a database, or of the volumes and databases of anything else. */
export type BackupsAnswer =
  | { database: Omit<React.ComponentProps<typeof BackupsManager>, "view" | "databaseChoices">; engine: string }
  | { stack: Omit<React.ComponentProps<typeof ComposeBackups>, "storage"> };
