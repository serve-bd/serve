import { DeploymentsIndicator } from "./deployments-indicator";
import { HealthIndicator } from "./health-indicator";
import { NavContext } from "./nav-context";
import { LiveUpdates } from "./live-updates";
import { integrationNav, mainNav, type NavItem, orgNav } from "./nav-items";
import * as React from "react";
import Link from "@/components/link";
import { usePathname } from "@/lib/navigation";
import { useRouter } from "@/lib/navigation";
import { Dialog as BaseDialog } from "@base-ui/react/dialog";
import { BookOpen, Building2, FolderOpen, LogOut, Moon, Server, Settings, SquareTerminal, Sun, User, Waypoints } from "lucide-react";
import { Logo, useBrand } from "@/components/brand";
import { Menu, MenuContent, MenuItem, MenuLabel, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { Avatar } from "@/components/ui/misc";
import { authClient } from "@/lib/auth-client";
import { prepareCode } from "@/lib/page/early";
import { cn } from "@/lib/utils";
import { rememberPage } from "@/components/agent/handoff";
import { SidebarNav, SidebarViewProvider, useSidebarView } from "./sidebar-view";
import { type OrgItem, useOrgSwitch } from "./org-switcher";
import { CommandPalette, SearchButton } from "./command-palette";
import { useTheme } from "@/hooks/use-client";
import { PermissionsProvider } from "@/components/permissions";
import type { Permission } from "@/lib/permissions";

type ShellProps = {
  user: { id: string; name: string; email: string; image: string | null };
  org: OrgItem;
  orgs: OrgItem[];
  projects: { id: string; name: string; color: string }[];
  isInstanceAdmin: boolean;
  /** Admins of this organization: they manage the servers it brings. */
  isOrgAdmin?: boolean;
  access: { permissions: Permission[]; roleName: string; isAdmin: boolean };
  canCreateOrg: boolean;
  instanceName: string;
  workerOnline: boolean;
  /** The worker runs older code than the dashboard (restart or rebuild it). */
  workerOutdated?: boolean;
  /** The running version, and a newer release when one is out (shown to instance admins only). */
  version: string;
  updateTo?: string | null;
  children: React.ReactNode;
};

function isActive(pathname: string, item: NavItem) {
  const base = item.section ?? item.href;
  return item.exact ? pathname === base : pathname === base || pathname.startsWith(`${base}/`);
}

function NavLink({ item, pathname, onNavigate }: { item: NavItem; pathname: string; onNavigate?: () => void }) {
  const active = isActive(pathname, item);
  const Icon = item.icon;
  React.useEffect(() => prepareCode(item.href), [item.href]);
  return (
    <Link
      href={item.href}
      onClick={onNavigate}
      aria-current={active ? "page" : undefined}
      className={cn("flex h-8 items-center gap-2 rounded-md px-2 text-sm transition-colors hover:bg-foreground/5", active ? "bg-foreground/[0.07] font-medium" : "text-fg-2")}
    >
      <Icon className={cn("size-4 shrink-0", !active && "text-muted-foreground")} />
      {item.label}
    </Link>
  );
}

function NavGroup({ title, children }: { title?: string; children: React.ReactNode }) {
  return (
    <div className="flex flex-col gap-0.5 not-first:pt-3">
      {title && <div className="flex h-8 items-end px-2 pb-1.5 text-xs font-medium text-muted-foreground">{title}</div>}
      {children}
    </div>
  );
}

/** The menu outside any project, server or settings area. */
function MainMenu({ props, onNavigate }: { props: ShellProps; onNavigate?: () => void }) {
  const pathname = usePathname();
  return (
    <>
      <NavGroup>
        {mainNav
          .filter((item) => item.href !== "/agent" || props.access.permissions.includes("agent.use"))
          .map((item) => (
            <NavLink key={item.href} item={item} pathname={pathname} onNavigate={onNavigate} />
          ))}
        {/* Consoles and a service's files need console access; server shells and files, an admin who manages servers. */}
        {(props.access.permissions.includes("console.access") || props.isInstanceAdmin || props.isOrgAdmin) && (
          <>
            <NavLink item={{ href: "/terminal", label: "Terminal", icon: SquareTerminal }} pathname={pathname} onNavigate={onNavigate} />
            <NavLink item={{ href: "/files", label: "Files", icon: FolderOpen }} pathname={pathname} onNavigate={onNavigate} />
          </>
        )}
      </NavGroup>

      {props.access.permissions.includes("integrations.manage") && (
        <NavGroup title="Integrations">
          {integrationNav
            .filter((item) => (item.href !== "/integrations/tailscale" || props.isInstanceAdmin) && (item.href !== "/integrations/ai" || props.access.isAdmin))
            .map((item) => (
              <NavLink key={item.href} item={item} pathname={pathname} onNavigate={onNavigate} />
            ))}
        </NavGroup>
      )}

      <NavGroup title="Manage">
        {/* Every member sees the servers read-only; admins also manage networks. */}
        <NavLink item={{ href: "/servers", label: "Servers", icon: Server }} pathname={pathname} onNavigate={onNavigate} />
        {(props.isInstanceAdmin || props.isOrgAdmin) && (
          <NavLink item={{ href: "/private-networks", label: "Private networks", icon: Waypoints }} pathname={pathname} onNavigate={onNavigate} />
        )}
        <NavLink item={{ href: "/organization", label: "Organization settings", icon: Building2 }} pathname={pathname} onNavigate={onNavigate} />
        <a
          href="https://serve.bd/docs"
          target="_blank"
          rel="noreferrer"
          onClick={onNavigate}
          className="flex h-8 items-center gap-2 rounded-md px-2 text-sm text-fg-2 transition-colors hover:bg-foreground/5"
        >
          <BookOpen className="size-4 shrink-0 text-muted-foreground" />
          Documentation
        </a>
        {props.isInstanceAdmin && <NavLink item={{ href: "/settings", label: "Settings", icon: Settings }} pathname={pathname} onNavigate={onNavigate} />}
      </NavGroup>
    </>
  );
}

/** The organization's pages as their own menu. They keep their addresses, so it covers several paths. */
function OrganizationMenu({ access, org, isInstanceAdmin }: Pick<ShellProps, "access" | "org" | "isInstanceAdmin">) {
  const pathname = usePathname();
  const items = orgNav.filter((item) => item.href !== "/templates" || access.permissions.includes("integrations.manage"));
  useSidebarView({
    id: "organization",
    depth: 1,
    root: orgNav.map((item) => item.section ?? item.href),
    back: { href: "/", label: "Main menu" },
    title: "Organization settings",
    groups: [
      {
        items: items.map((item) => ({
          href: item.href,
          label: item.label,
          icon: <item.icon />,
          active: isActive(pathname, item),
          // As canAddServers: an organization's SSH keys reach the servers it brings.
          sub:
            item.section === "/keys" && (org.isRoot ? isInstanceAdmin : access.isAdmin)
              ? [
                  { href: "/keys/api-tokens", label: "API tokens" },
                  { href: "/keys/ssh", label: "SSH keys" },
                ].map((s) => ({ ...s, active: pathname.startsWith(s.href) }))
              : undefined,
        })),
      },
    ],
  });
  return null;
}

function SidebarContent({ props, onNavigate }: { props: ShellProps; onNavigate?: () => void }) {
  const router = useRouter();
  const { theme, toggle } = useTheme();
  const brand = useBrand();
  const orgSwitch = useOrgSwitch({ current: props.org, orgs: props.orgs, canCreate: props.canCreateOrg });

  return (
    <div className="flex h-full flex-col">
      {/* As high as the page's top bar beside it. */}
      <div className="flex-none border-b">
        <div className="flex h-12 items-center gap-2.5 pr-3 pl-4">
          <Link href="/" onClick={onNavigate} className="flex flex-none" aria-label={brand.name}>
            <Logo withText={false} markClassName="size-7" logoClassName="h-7" />
          </Link>
          {(!brand.logoUrl || brand.showName) && (
            <Link href="/" onClick={onNavigate} className="min-w-0 truncate text-sm font-medium">
              {brand.name}
            </Link>
          )}
          <span className="ml-auto flex flex-none">
            <SearchButton onOpen={onNavigate} />
          </span>
        </div>
      </div>

      <SidebarNav main={<MainMenu props={props} onNavigate={onNavigate} />} onNavigate={onNavigate} />

      <div className="flex items-center gap-1 border-t p-2">
        <Menu>
          <MenuTrigger className="flex min-w-0 flex-1 items-center gap-2.5 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-foreground/5 data-[popup-open]:bg-foreground/5">
            <Avatar name={props.user.name} src={props.user.image} />
            <span className="flex min-w-0 flex-1 flex-col leading-tight">
              <span className="truncate text-sm font-medium text-fg">{props.user.name}</span>
              <span className="truncate text-xs text-muted-foreground">{props.org.name}</span>
            </span>
          </MenuTrigger>
          <MenuContent side="top" align="start" className="w-60">
            <MenuLabel>
              <span className="block truncate">{props.user.email}</span>
            </MenuLabel>
            <MenuItem onClick={() => router.push("/account")}>
              <User /> Account
            </MenuItem>
            {props.isInstanceAdmin && (
              <MenuItem onClick={() => router.push("/settings")}>
                <Settings /> Settings
              </MenuItem>
            )}
            <MenuItem onClick={toggle}>
              {theme === "dark" ? <Sun /> : <Moon />} {theme === "dark" ? "Light theme" : "Dark theme"}
            </MenuItem>
            <MenuSeparator />
            {orgSwitch.items}
            <MenuSeparator />
            <MenuItem
              onClick={async () => {
                await authClient.signOut();
                router.replace("/login");
                router.refresh();
              }}
            >
              <LogOut /> Sign out
            </MenuItem>
          </MenuContent>
        </Menu>
        {orgSwitch.dialogs}
        <span className="flex flex-none pr-2">
          <VersionTag version={props.version} updateTo={props.updateTo} admin={props.isInstanceAdmin} onNavigate={onNavigate} />
        </span>
      </div>
    </div>
  );
}

export function AppShell(props: ShellProps) {
  const [mobileOpen, setMobileOpen] = React.useState(false);
  const pathname = usePathname();
  React.useEffect(() => rememberPage(pathname), [pathname]);
  // The drawer is hidden from lg up: a window widened (or a tablet turned) while it is open would
  // keep an invisible modal that blocks the page.
  React.useEffect(() => {
    const wide = window.matchMedia("(min-width: 64rem)");
    const close = () => wide.matches && setMobileOpen(false);
    wide.addEventListener("change", close);
    return () => wide.removeEventListener("change", close);
  }, []);

  const [sidebar, setSidebar] = React.useState(true);
  const nav = React.useMemo(() => ({ open: () => setMobileOpen(true), sidebar, setSidebar }), [sidebar]);

  return (
    <PermissionsProvider value={props.access}>
      <CommandPalette
        projects={props.projects}
        isInstanceAdmin={props.isInstanceAdmin}
        isOrgAdmin={!!props.isOrgAdmin}
        canManageIntegrations={props.access.permissions.includes("integrations.manage")}
      >
        <NavContext.Provider value={nav}>
          <SidebarViewProvider>
            <OrganizationMenu access={props.access} org={props.org} isInstanceAdmin={props.isInstanceAdmin} />
            <div className="flex min-h-screen">
              <aside
                inert={!sidebar}
                className={cn(
                  "sticky top-0 hidden h-screen w-[248px] shrink-0 border-r bg-sidebar transition-[margin] duration-300 ease-[var(--ease-out-quint)] motion-reduce:transition-none lg:block",
                  !sidebar && "-ml-[248px]",
                )}
              >
                <SidebarContent props={props} />
              </aside>

              <BaseDialog.Root open={mobileOpen} onOpenChange={setMobileOpen}>
                <BaseDialog.Portal>
                  <BaseDialog.Backdrop className="fixed inset-0 z-50 bg-[var(--backdrop)] transition-opacity duration-200 data-[ending-style]:opacity-0 data-[starting-style]:opacity-0 lg:hidden" />
                  <BaseDialog.Popup className="fixed inset-y-0 left-0 z-50 w-[280px] border-r bg-sidebar shadow-lg outline-none transition-transform duration-300 ease-[var(--ease-out-quint)] data-[ending-style]:-translate-x-full data-[starting-style]:-translate-x-full lg:hidden">
                    <BaseDialog.Title className="sr-only">Navigation</BaseDialog.Title>
                    <SidebarContent props={props} onNavigate={() => setMobileOpen(false)} />
                  </BaseDialog.Popup>
                </BaseDialog.Portal>
              </BaseDialog.Root>

              <div className="flex min-w-0 flex-1 flex-col">
                <main className="flex-1">{props.children}</main>
                {/* One corner for live status: running deployments, then instance problems. */}
                <div
                  className={cn(
                    "pointer-events-none fixed right-4 bottom-4 z-40 flex max-w-[calc(100vw-2rem)] items-end justify-end gap-2",
                    // The agent's Send button is in this corner on narrow windows.
                    /^\/agent(\/|$)/.test(pathname) && "max-xl:hidden",
                  )}
                >
                  <DeploymentsIndicator />
                  <HealthIndicator workerOnline={props.workerOnline} workerOutdated={props.workerOutdated} />
                </div>
                <LiveUpdates scope={`${props.org.id}|${props.access.roleName}|${props.access.permissions.join(",")}`} />
              </div>
            </div>
          </SidebarViewProvider>
        </NavContext.Provider>
      </CommandPalette>
    </PermissionsProvider>
  );
}

/** The running version beside the account; for instance admins a newer release turns it into a link to Updates. */
function VersionTag({ version, updateTo, admin, onNavigate }: { version: string; updateTo?: string | null; admin: boolean; onNavigate?: () => void }) {
  if (updateTo && admin)
    return (
      <Link
        href="/settings/updates"
        onClick={onNavigate}
        title={`Update to v${updateTo}`}
        className="flex flex-none items-center gap-1 rounded-full bg-primary-soft px-2 py-px text-xs font-medium text-primary transition-colors hover:bg-primary/20"
      >
        <span className="size-1.5 rounded-full bg-primary" aria-hidden />
        Update
      </Link>
    );
  const tag = <span className="font-mono text-xs text-faint">v{version}</span>;
  return admin ? (
    <Link href="/settings/updates" onClick={onNavigate} title="Updates" className="flex-none rounded transition-colors hover:text-muted-foreground">
      {tag}
    </Link>
  ) : (
    <span className="flex-none">{tag}</span>
  );
}
