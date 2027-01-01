import type * as React from "react";
import type { NewServiceWizard } from "@/app/(app)/projects/[projectId]/new/wizard";

type Props = React.ComponentProps<typeof NewServiceWizard>;
type FromAddress = "initialServerId" | "initialType" | "initialTemplate" | "initialGit" | "initialKept";

/** GET /api/app/projects/{id}/new-service */
export type NewServiceData = Omit<Props, "header" | FromAddress> & { projectName: string };

/** The props of the page that makes a service: what there is to choose from, and what the address chose. */
export function newServiceProps({ projectName, ...data }: NewServiceData, search: URLSearchParams): Props {
  const get = (key: string) => search.get(key);
  const repository = get("repo");
  const server = get("server");
  return {
    ...data,
    header: {
      breadcrumbs: [{ label: "Projects", href: "/projects" }, { label: projectName, href: `/projects/${data.projectId}?env=${data.environmentName}` }, { label: "New service" }],
    },
    initialServerId: data.servers.some((s) => s.id === server) ? server : null,
    initialType: get("type"),
    initialTemplate: get("template"),
    initialKept: get("kept"),
    initialGit: repository ? { repository, branch: get("branch") || "main", credentialId: get("credential") || null, builder: get("builder"), rootDir: get("root") } : null,
  };
}
