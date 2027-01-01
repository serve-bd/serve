import { Outlet } from "react-router";
import { SectionNavPicker } from "@/components/shell/section-nav";
import { PageHeader } from "@/components/shell/page-header";
import { useShell } from "@/frames/shell-data";
import { Framed } from "@/lib/page/states";

/** The frame of the key pages. */
export default function KeysLayout() {
  const shell = useShell();
  const { isRoot, name } = shell.org;
  // canAddServers(): the instance's keys in Root, an organization's keys elsewhere.
  const canAddServers = isRoot ? shell.isInstanceAdmin : shell.isOrgAdmin;
  const ssh = { href: "/keys/ssh", label: "SSH keys", icon: "LockKeyhole" as const };
  return (
    <>
      <PageHeader title="Keys & tokens" />
      <div className="mx-auto flex w-full max-w-[1200px] flex-col gap-6 px-4 pt-4 pb-16 sm:px-8 lg:flex-row lg:gap-10 lg:pt-6">
        <SectionNavPicker
          groups={[
            { title: name, items: [{ href: "/keys/api-tokens", label: "API tokens", icon: "KeyRound" }, ...(!isRoot && canAddServers ? [ssh] : [])] },
            ...(isRoot && canAddServers ? [{ title: "Instance", items: [ssh] }] : []),
          ]}
        />
        {/* Sections size their columns by this area, not the window: the menu beside it takes room. */}
        <div className="@container/page flex min-w-0 flex-1 flex-col gap-6">
          <Framed>
            <Outlet context={shell} />
          </Framed>
        </div>
      </div>
    </>
  );
}
