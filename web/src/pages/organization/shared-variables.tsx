import type * as React from "react";
import { SharedVariables } from "@/screens/shared-variables/shared-variables";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { useSearchParams } from "@/lib/navigation";
import { usePage } from "@/lib/page/use-page";

export default function SharedVariablesPage() {
  const query = useSearchParams().toString();
  const page = usePage<React.ComponentProps<typeof SharedVariables>>(`/api/app/shared-variables${query && `?${query}`}`, "Shared variables");
  if (!page.data) return page.state;
  const { scope, project, environment, server } = page.data;
  return (
    <>
      <PageHeader title="Shared variables" />
      <PageBody>
        <SharedVariables key={`${scope}:${project?.id ?? ""}:${environment?.id ?? ""}:${server?.id ?? ""}`} {...page.data} />
      </PageBody>
    </>
  );
}
