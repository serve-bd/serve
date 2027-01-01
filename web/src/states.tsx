import * as React from "react";
import { TriangleAlert } from "lucide-react";
import { useRouteError } from "react-router";
import { NoAccess } from "@/components/no-access";
import { PageBody } from "@/components/shell/page-header";
import { Button } from "@/components/ui/button";
import { Card, EmptyState, Skeleton } from "@/components/ui/misc";
import type { Permission } from "@/lib/permissions";
import NothingHere from "@/app/(app)/not-found";
import { NoPermission, NotFound } from "./api";

export function Loading() {
  return (
    <PageBody>
      <Skeleton className="h-40 w-full" />
    </PageBody>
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
