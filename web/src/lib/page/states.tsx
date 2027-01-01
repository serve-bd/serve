import * as React from "react";
import { TriangleAlert } from "lucide-react";
import { useOutletContext, useParams, useRouteError } from "react-router";
import { NoAccess } from "@/components/no-access";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { Button } from "@/components/ui/button";
import { Card, EmptyState, Skeleton } from "@/components/ui/misc";
import { projectCrumbs } from "@/frames/project";
import type { ShellData } from "@/frames/shell-data";
import type { Permission } from "@/lib/permissions";
import { cn } from "@/lib/utils";
import NothingHere from "@/screens/not-found";
import { NoPermission, NotFound } from "./load";

const InFrame = React.createContext(false);

/** Around the pages of a frame that draws the top bar itself. */
export const Framed = ({ children }: { children: React.ReactNode }) => <InFrame.Provider value>{children}</InFrame.Provider>;

/** A page that is on its way: its top bar, when no frame draws one, and a card in grey. */
export function Loading({ title = "" }: { title?: string }) {
  const framed = React.useContext(InFrame);
  const { projectId } = useParams();
  // What the frame around it says, when that is the shell: others say other things.
  const around = useOutletContext<Pick<ShellData, "projects"> | undefined>();
  const shell = framed ? undefined : around;
  // Before sign-in there is no frame, and nothing worth a grey box.
  if (!framed && !shell) return null;
  const project = shell?.projects.find((p) => p.id === projectId);
  return (
    <>
      {!framed && <PageHeader title={title || <>&nbsp;</>} breadcrumbs={project && projectCrumbs(project)} />}
      <PageBody className="flex animate-fade-in flex-col gap-6">
        <span role="status" className="sr-only">
          Loading
        </span>
        <Card className="divide-y divide-line">
          <div className="px-4 py-4">
            <Skeleton className="h-4 w-36" />
          </div>
          {["w-40", "w-56", "w-32", "w-48"].map((width) => (
            <div key={width} className="flex items-center justify-between gap-6 px-4 py-4">
              <div className="flex min-w-0 flex-col gap-2">
                <Skeleton className={cn("h-3.5 max-w-full", width)} />
                <Skeleton className="h-3 w-24" />
              </div>
              <Skeleton className="h-3 w-14" />
            </div>
          ))}
        </Card>
      </PageBody>
    </>
  );
}

export function LoadError({ error }: { error: Error }) {
  if (error instanceof NotFound) return <NothingHere />;
  if (error instanceof NoPermission) return <NoAccess permission={error.permission as Permission} />;
  return (
    <PageBody>
      <Card>
        <EmptyState
          icon={<TriangleAlert />}
          title="This page could not load"
          description={error.message}
          action={
            <Button size="sm" onClick={() => window.location.reload()}>
              Try again
            </Button>
          }
        />
      </Card>
    </PageBody>
  );
}

/** Shown in place of a page that broke while drawing. Moving to another page leaves it. */
export function Broken() {
  const error = useRouteError();
  React.useEffect(() => console.error(error), [error]);
  return <LoadError error={new Error("Something went wrong on this page. Try again, or tell your admin what you did.")} />;
}
