import type * as React from "react";
import {
  Activity,
  Bell,
  Blocks,
  Bot,
  BrainCircuit,
  Building2,
  ChartLine,
  Cloud,
  Container,
  FolderGit2,
  FolderOpen,
  Gauge,
  Globe,
  HardDriveUpload,
  HeartPulse,
  KeyRound,
  LayoutGrid,
  LayoutTemplate,
  MessageSquare,
  Network,
  RadioTower,
  ScrollText,
  Server,
  Settings,
  ShieldCheck,
  SquareTerminal,
  Tag,
  Users,
  Variable,
  Vault,
  Waypoints,
  Link2,
} from "lucide-react";

export type NavItem = {
  href: string;
  label: string;
  icon: React.ComponentType<{ className?: string }>;
  exact?: boolean;
  /** Lit for every page under this path (href is its first page). */
  section?: string;
};

export const mainNav: NavItem[] = [
  { href: "/", label: "Overview", icon: LayoutGrid, exact: true },
  { href: "/agent", label: "Agent", icon: MessageSquare },
  { href: "/projects", label: "Projects", icon: Blocks },
  { href: "/domains", label: "Domains", icon: Globe },
  { href: "/certificates", label: "Certificates", icon: ShieldCheck },
  { href: "/monitoring", label: "Monitoring", icon: HeartPulse },
  { href: "/status-pages", label: "Status pages", icon: RadioTower },
  { href: "/activity", label: "Activity", icon: Activity },
];

export const integrationNav: NavItem[] = [
  { href: "/integrations/cloudflare", label: "Cloudflare", icon: Cloud },
  { href: "/integrations/dns", label: "DNS providers", icon: Globe },
  { href: "/integrations/git", label: "Git providers", icon: FolderGit2 },
  { href: "/integrations/storage", label: "Backup storage", icon: HardDriveUpload },
  { href: "/integrations/registries", label: "Registries", icon: Container },
  { href: "/integrations/secrets", label: "Secret managers", icon: Vault },
  { href: "/integrations/notifications", label: "Notifications", icon: Bell },
  { href: "/integrations/ai", label: "AI providers", icon: BrainCircuit },
  { href: "/integrations/log-drains", label: "Log drains", icon: ScrollText },
  { href: "/integrations/metrics", label: "Metrics", icon: ChartLine },
  // Servers are the instance's: their tailnet is managed by Root admins only.
  { href: "/integrations/tailscale", label: "Tailscale", icon: Network },
];

/** The organization's own menu, opened from one entry of the main menu. */
export const orgNav: NavItem[] = [
  { href: "/organization", label: "General", icon: Building2, exact: true },
  { href: "/organization/members", label: "Members", icon: Users },
  { href: "/organization/usage", label: "Usage", icon: Gauge },
  { href: "/organization/roles", label: "Roles", icon: ShieldCheck },
  { href: "/shared-variables", label: "Shared variables", icon: Variable },
  { href: "/tags", label: "Tags", icon: Tag },
  { href: "/templates", label: "Templates", icon: LayoutTemplate },
  { href: "/keys/api-tokens", section: "/keys", label: "Keys & tokens", icon: KeyRound },
  { href: "/ai-tools", label: "AI tools", icon: Bot },
];

/** Pages linked from the sidebar outside the lists above. */
const otherNav: NavItem[] = [
  { href: "/terminal", label: "Terminal", icon: SquareTerminal },
  { href: "/files", label: "Files", icon: FolderOpen },
  { href: "/servers", label: "Servers", icon: Server },
  { href: "/private-networks", label: "Private networks", icon: Waypoints },
  { href: "/settings", label: "Settings", icon: Settings },
];

/** The sidebar's icon for a link: the page it opens or the closest section, a globe for other sites. */
export function navIconFor(href: string): React.ComponentType<{ className?: string }> {
  if (!href.startsWith("/")) return Globe;
  const path = href.split(/[?#]/)[0];
  const all = [...mainNav, ...integrationNav, ...orgNav, ...otherNav];
  const hit = all
    .filter((n) => (n.exact ? path === n.href : path === n.href || path.startsWith(`${n.section ?? n.href}/`) || path === n.section))
    .sort((a, b) => b.href.length - a.href.length)[0];
  return hit?.icon ?? Link2;
}
