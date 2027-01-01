import { Outlet } from "react-router";
import useSWR from "swr";
import { NewProjectDialog } from "@/components/new-project-dialog";
import { AppShell } from "@/components/shell/app-shell";
import { type TemplateBrand, TemplateBrandsProvider } from "@/components/template-brands";
import { load } from "@/lib/page/load";
import type { ShellData } from "./shell-data";
import { LoadError } from "@/lib/page/states";

const none = {};

/** The frame around every signed-in page. */
export function Shell() {
  const { data, error } = useSWR<ShellData>("/api/app/shell", load);
  const { data: brands } = useSWR<Record<string, TemplateBrand>>("/api/app/template-brands", load, { revalidateOnFocus: false });
  if (!data) return error ? <LoadError error={error} /> : null;
  return (
    <TemplateBrandsProvider brands={brands ?? none}>
      <AppShell {...data}>
        <Outlet context={data} />
        {data.access.permissions.includes("projects.manage") && <NewProjectDialog />}
      </AppShell>
    </TemplateBrandsProvider>
  );
}
