import { requireOrg } from "@/server/auth";
import { canAddServers } from "@/server/servers/access";
import { PageHeader } from "@/components/shell/page-header";
import { SectionNav } from "@/components/shell/section-nav";

export default async function KeysLayout({ children }: LayoutProps<"/keys">) {
  const ctx = await requireOrg();
  return (
    <>
      <PageHeader title="Keys & tokens" />
      <div className="mx-auto flex w-full max-w-[1200px] flex-col gap-6 px-4 pt-4 pb-16 sm:px-8 lg:flex-row lg:gap-10 lg:pt-6">
        <SectionNav
          title="Keys & tokens"
          root="/keys"
          back={{ href: "/", label: "Main menu" }}
          groups={[
            {
              title: ctx.org.name,
              items: [
                { href: "/keys/api-tokens", label: "API tokens", icon: "KeyRound" as const },
                // An organization's SSH keys reach the servers it brings.
                ...(!ctx.isRoot && canAddServers(ctx) ? [{ href: "/keys/ssh", label: "SSH keys", icon: "LockKeyhole" as const }] : []),
              ],
            },
            ...(ctx.isRoot && canAddServers(ctx) ? [{ title: "Instance", items: [{ href: "/keys/ssh", label: "SSH keys", icon: "LockKeyhole" as const }] }] : []),
          ]}
        />
        {/* Sections size their columns by this area, not the window: the menu beside it takes room. */}
        <div className="@container/page flex min-w-0 flex-1 flex-col gap-6">{children}</div>
      </div>
    </>
  );
}
