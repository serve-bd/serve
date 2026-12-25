"use client";

import Link from "next/link";
import { AlertTriangle, Check, ChevronsUpDown } from "lucide-react";
import { Menu, MenuContent, MenuLabel, MenuLinkItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { cn } from "@/lib/utils";

export type SectionPickerItem = { href: string; label: string; active: boolean; warn?: boolean; danger?: boolean };
export type SectionPickerGroup = { title?: string; items: SectionPickerItem[] };

/** Section navigation on small screens: one button with the current section that opens the full list. */
/** Marks a section that needs a look: a shape and a name, not a colored dot alone. */
export function NeedsAttention({ tone = "warn" }: { tone?: "bad" | "warn" }) {
  return (
    <span className={cn("flex flex-none", tone === "bad" ? "text-bad" : "text-warn")} title="Needs attention">
      <AlertTriangle className="size-3.5" aria-hidden />
      <span className="sr-only">Needs attention</span>
    </span>
  );
}

export function SectionPicker({ groups, className }: { groups: SectionPickerGroup[]; className?: string }) {
  const current = groups.flatMap((g) => g.items).find((i) => i.active);
  const warn = groups.some((g) => g.items.some((i) => i.warn));
  return (
    <Menu>
      <MenuTrigger
        className={cn(
          "flex h-9 w-full items-center gap-2 rounded-lg border border-input bg-transparent px-3 dark:bg-input/30 text-left text-sm font-medium text-fg outline-none transition-colors hover:bg-hover focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50",
          className,
        )}
      >
        <span className="text-sm font-normal text-muted-foreground">Section</span>
        <span className={cn("min-w-0 flex-1 truncate", current?.danger && "text-bad")}>{current?.label ?? "Choose a section"}</span>
        {warn && !current?.warn && <NeedsAttention />}
        <ChevronsUpDown className="size-4 flex-none text-muted-foreground" />
      </MenuTrigger>
      <MenuContent align="start" className="max-h-[min(70vh,28rem)] w-[var(--anchor-width)] overflow-y-auto">
        {groups.map((g, gi) => (
          <div key={g.title ?? gi}>
            {gi > 0 && <MenuSeparator />}
            {g.title && <MenuLabel>{g.title}</MenuLabel>}
            {g.items.map((item) => (
              <MenuLinkItem
                key={item.href}
                render={<Link href={item.href} />}
                aria-current={item.active ? "page" : undefined}
                className={cn("h-9 text-sm", item.active && "text-fg", item.danger && "text-bad data-[highlighted]:text-bad")}
              >
                <span className="flex-1 truncate">{item.label}</span>
                {item.warn && <NeedsAttention />}
                {item.active && <Check className="text-primary!" />}
              </MenuLinkItem>
            ))}
          </div>
        ))}
      </MenuContent>
    </Menu>
  );
}
