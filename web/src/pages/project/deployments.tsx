import { Rocket } from "lucide-react";
import { useParams } from "react-router";
import Link from "@/components/link";
import { type DeploymentTableRow, DeployTimeline } from "@/screens/overview/deploy-timeline";
import { buttonVariants } from "@/components/ui/button";
import { Card, CardBody, EmptyState } from "@/components/ui/misc";
import { ProjectFrame, type ProjectName } from "@/frames/project";
import { useSearchParams } from "@/lib/navigation";
import { deploymentsShown } from "@/lib/page/queries";
import { usePage } from "@/lib/page/use-page";

type Row = Omit<DeploymentTableRow, "createdAt" | "startedAt" | "finishedAt"> & { createdAt: string; startedAt: string | null; finishedAt: string | null };

const date = (v: string | null) => (v ? new Date(v) : null);

export default function Page() {
  const { projectId = "" } = useParams();
  const show = deploymentsShown(useSearchParams());
  const page = usePage<{ project: ProjectName; rows: Row[]; more: boolean }>(`/api/app/projects/${encodeURIComponent(projectId)}/deployments?show=${show}`, "Deployments", {
    keep: true,
  });
  if (!page.data) return page.state;
  const { project, rows, more } = page.data;
  return (
    <ProjectFrame project={project} title="Deployments">
      <Card>
        {rows.length ? (
          <CardBody className="flex flex-col gap-5">
            <DeployTimeline rows={rows.map((r) => ({ ...r, createdAt: new Date(r.createdAt), startedAt: date(r.startedAt), finishedAt: date(r.finishedAt) }))} inProject />
            {more && show < 1000 && (
              <Link href={`/projects/${project.id}/deployments?show=${show + 50}`} scroll={false} className={buttonVariants({ size: "sm", className: "self-center" })}>
                Show more
              </Link>
            )}
          </CardBody>
        ) : (
          <EmptyState icon={<Rocket />} title="No deployments yet" />
        )}
      </Card>
    </ProjectFrame>
  );
}
