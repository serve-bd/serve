import { usePathname } from "@/lib/navigation";
import {
  Activity,
  BellRing,
  Boxes,
  Brush,
  CalendarClock,
  Download,
  FolderOpen,
  Globe,
  Hammer,
  HardDriveDownload,
  KeyRound,
  LockKeyhole,
  Mail,
  Network,
  Palette,
  Building2,
  Layers3,
  Settings2,
  ShieldCheck,
  SlidersHorizontal,
  SquareTerminal,
  TriangleAlert,
  Users,
  Variable,
  Waypoints,
} from "lucide-react";
import { SectionPicker } from "./section-picker";
import { useSidebarView } from "./sidebar-view";

/** Icons by name, so server layouts can describe navigation without passing components. */
const icons = {
  Activity,
  BellRing,
  Boxes,
  Brush,
  CalendarClock,
  Download,
  FolderOpen,
  Globe,
  Hammer,
  HardDriveDownload,
  KeyRound,
  LockKeyhole,
  Mail,
  Network,
  Palette,
  Building2,
  Layers3,
  Settings2,
  ShieldCheck,
  SlidersHorizontal,
  SquareTerminal,
  TriangleAlert,
  Users,
  Variable,
  Waypoints,
};

type SectionNavItem = {
  href: string;
  label: string;
  icon: keyof typeof icons;
  warn?: boolean;
  exact?: boolean;
  /** Destructive actions (a danger zone): shown in red. */
  danger?: boolean;
};
/** `title` is left out when a section has only one group. */
type SectionNavGroup = { title?: string; items: SectionNavItem[] };

type SectionNavProps = {
  groups: SectionNavGroup[];
  /** The area this menu belongs to: its name, the path it covers and the way back. */
  title: string;
  root: string;
  back: { href: string; label: string };
};

const useIsActive = () => {
  const pathname = usePathname();
  return (item: SectionNavItem) => (item.exact ? pathname === item.href : pathname === item.href || pathname.startsWith(`${item.href}/`));
};

/** The pages of a settings-like area: in the sidebar on wide screens, a section picker below `lg`. */
export function SectionNav({ groups, title, root, back }: SectionNavProps) {
  const isActive = useIsActive();
  useSidebarView({
    id: root,
    depth: 1,
    root,
    back,
    title,
    groups: groups.map((g) => ({
      title: g.title,
      items: g.items.map((item) => {
        const Icon = icons[item.icon];
        return { href: item.href, label: item.label, icon: <Icon />, active: isActive(item), issue: item.warn ? ("warn" as const) : null, danger: item.danger };
      }),
    })),
  });
  return <SectionNavPicker groups={groups} />;
}

/** The section picker alone, for areas whose sidebar lists these pages already. */
export function SectionNavPicker({ groups }: { groups: SectionNavGroup[] }) {
  const isActive = useIsActive();
  return (
    <SectionPicker
      className="lg:hidden"
      groups={groups.map((g) => ({
        title: g.title,
        items: g.items.map((item) => ({ href: item.href, label: item.label, warn: item.warn, danger: item.danger, active: isActive(item) })),
      }))}
    />
  );
}
