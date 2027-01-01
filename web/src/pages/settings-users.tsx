import type * as React from "react";
import { UsersView } from "@/app/(app)/settings/users/users-view";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<React.ComponentProps<typeof UsersView>>("/api/app/settings/users", "Users");
  return page.data ? <UsersView {...page.data} /> : page.state;
}
