"use client";

import Link from "next/link";
import { usePathname } from "next/navigation";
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
import { cn } from "@/lib/utils";
import { NeedsAttention, SectionPicker } from "./section-picker";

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

export type SectionNavItem = {
  href: string;
  label: string;
  icon: keyof typeof icons;
  warn?: boolean;
  exact?: boolean;
  /** Destructive actions (a danger zone): shown in red. */
  danger?: boolean;
};
/** `title` is left out when a section has only one group. */
export type SectionNavGroup = { title?: string; items: SectionNavItem[] };

/** Side navigation for a settings-like section; a section picker below `lg`. */
export function SectionNav({ groups }: { groups: SectionNavGroup[] }) {
  const pathname = usePathname();
  const isActive = (item: SectionNavItem) => (item.exact ? pathname === item.href : pathname === item.href || pathname.startsWith(`${item.href}/`));

  return (
    <>
      <SectionPicker
        className="lg:hidden"
        groups={groups.map((g) => ({ title: g.title, items: g.items.map((item) => ({ href: item.href, label: item.label, warn: item.warn, active: isActive(item) })) }))}
      />

      <nav className="sticky top-[4.5rem] hidden w-[208px] flex-none flex-col gap-5 self-start lg:flex">
        {groups.map((g, gi) => (
          <div key={g.title ?? gi} className="flex flex-col gap-0.5">
            {g.title && <p className="px-2 pb-1 text-xs font-medium text-muted-foreground">{g.title}</p>}
            {g.items.map((item) => {
              const active = isActive(item);
              const Icon = icons[item.icon];
              return (
                <Link
                  key={item.href}
                  href={item.href}
                  className={cn(
                    "flex h-8 items-center gap-2 rounded-md px-2 text-sm transition-colors",
                    item.danger
                      ? active
                        ? "bg-bad/10 text-bad"
                        : "text-bad/80 hover:bg-bad/10 hover:text-bad"
                      : active
                        ? "bg-muted font-medium"
                        : "text-muted-foreground hover:bg-muted hover:text-foreground",
                  )}
                >
                  <Icon className={cn("size-4 shrink-0", item.danger && "text-bad")} />
                  <span className="flex-1">{item.label}</span>
                  {item.warn && <NeedsAttention />}
                </Link>
              );
            })}
          </div>
        ))}
      </nav>
    </>
  );
}
