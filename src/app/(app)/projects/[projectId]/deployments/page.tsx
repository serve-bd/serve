import Link from "next/link";
import { Rocket } from "lucide-react";
import { buttonVariants } from "@/components/ui/button";
import { Card, CardBody, EmptyState } from "@/components/ui/misc";
import { recentDeployments } from "@/server/queries";
import { DeployTimeline } from "../../../_components/deploy-timeline";
import { ProjectPageShell, projectOf } from "../project-page";

export const metadata = { title: "Deployments" };

export default async function Page(props: PageProps<"/projects/[projectId]/deployments">) {
  const { ctx, project } = await projectOf(props.params);
  const asked = Number((await props.searchParams).show);
  const show = Number.isInteger(asked) && asked > 0 ? Math.min(asked, 1000) : 50;
  // One more than shown tells whether there are older ones.
  const rows = await recentDeployments(ctx.org.id, show + 1, project.id, ctx.projectIds);
  return (
    <ProjectPageShell project={project} title="Deployments">
      <Card>
        {rows.length ? (
          <CardBody className="flex flex-col gap-5">
            <DeployTimeline rows={rows.slice(0, show)} inProject />
            {rows.length > show && show < 1000 && (
              <Link href={`/projects/${project.id}/deployments?show=${show + 50}`} scroll={false} className={buttonVariants({ size: "sm", className: "self-center" })}>
                Show more
              </Link>
            )}
          </CardBody>
        ) : (
          <EmptyState icon={<Rocket />} title="No deployments yet" />
        )}
      </Card>
    </ProjectPageShell>
  );
}
