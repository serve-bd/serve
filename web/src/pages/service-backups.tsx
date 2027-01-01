import type * as React from "react";
import { Navigate, useLocation } from "react-router";
import useSWR from "swr";
import { BackupsManager } from "@/app/(app)/projects/[projectId]/services/[serviceId]/backups/backups-manager";
import { ComposeBackups } from "@/app/(app)/projects/[projectId]/services/[serviceId]/backups/compose-backups";
import { PageBody } from "@/components/shell/page-header";
import { backupDatabaseChoices } from "@/actions/services";
import { load } from "../api";
import type { BackupsAnswer } from "../service-data";
import { useService, useServiceApi } from "../service-frame";
import { Loading } from "../states";
import { usePage } from "../use-page";

const titles = { list: "Backups", import: "Import backup", auto: "Auto backup" };

/** A database's backups, importing one and the schedule; anything else has them all on one page. */
export default function Page() {
  const { frame } = useService();
  const last = useLocation().pathname.split("/").pop();
  const view = last === "import" || last === "auto" ? last : "list";
  const page = usePage<BackupsAnswer>(useServiceApi("backups"), titles[view]);
  const running = page.data && "database" in page.data && page.data.database.running;
  // Read from the running containers.
  const choices = useSWR(running ? ["backup-databases", frame.service.id] : null, () => backupDatabaseChoices(frame.service.id), { revalidateOnFocus: false });
  const storage = useSWR<React.ComponentProps<typeof ComposeBackups>["storage"]>(page.data && "stack" in page.data ? `/api/app/storage/${frame.service.id}` : null, load);
  if (!page.data) return page.state;
  const base = `/projects/${frame.project.id}/services/${frame.service.id}/backups`;
  if ("stack" in page.data) {
    if (view !== "list") return <Navigate to={base} replace />;
    return <PageBody>{storage.isLoading ? <Loading /> : <ComposeBackups {...page.data.stack} storage={storage.data ?? []} />}</PageBody>;
  }
  const { database, engine } = page.data;
  if (view === "import" && !database.isAdmin) return <Navigate to={base} replace />;
  const read = choices.data;
  const databaseChoices = read?.ok && read.data.supported ? { databases: read.data.databases, selected: read.data.selected, main: read.data.main, engine } : null;
  return <PageBody>{choices.isLoading ? <Loading /> : <BackupsManager {...database} view={view} databaseChoices={databaseChoices} />}</PageBody>;
}
