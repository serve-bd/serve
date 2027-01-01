import type * as React from "react";
import useSWR from "swr";
import { UsersView } from "@/app/(app)/projects/[projectId]/services/[serviceId]/users/users-view";
import { PageBody } from "@/components/shell/page-header";
import { listDatabaseUsers } from "@/actions/database-users";
import { useServiceApi } from "../service-frame";
import { LoadError, Loading } from "../states";
import { usePage } from "../use-page";

type Props = React.ComponentProps<typeof UsersView>;

export default function Page() {
  const page = usePage<Omit<Props, "error" | "users" | "databases">>(useServiceApi("users"), "Users");
  const { data: read, error } = useSWR(page.data?.running ? ["database-users", page.data.serviceId] : null, ([, id]) => listDatabaseUsers(id));
  if (!page.data) return page.state;
  if (error) return <LoadError error={error} />;
  if (page.data.running && !read) return <Loading />;
  return (
    <PageBody>
      <UsersView {...page.data} error={read && !read.ok ? read.error : null} users={read?.ok ? read.data.users : []} databases={read?.ok ? read.data.databases : []} />
    </PageBody>
  );
}
