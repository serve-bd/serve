"use client";

import type * as React from "react";
import { Tabs as BaseTabs } from "@base-ui/react/tabs";
import { cn } from "@/lib/utils";

export const Tabs = BaseTabs.Root;
export const TabsPanel = BaseTabs.Panel;

export function TabsList({ className, children }: { className?: string; children: React.ReactNode }) {
  return (
    <BaseTabs.List className={cn("relative z-0 flex h-8 w-fit items-center rounded-lg bg-muted p-[3px] text-muted-foreground", className)}>
      {children}
      <BaseTabs.Indicator className="absolute top-1/2 left-0 -z-10 h-[var(--active-tab-height)] w-[var(--active-tab-width)] translate-x-[var(--active-tab-left)] -translate-y-1/2 rounded-md border border-transparent bg-background shadow-sm transition-all duration-200 ease-[var(--ease-out-quint)] dark:border-input dark:bg-input/30" />
    </BaseTabs.List>
  );
}

export function Tab({ className, ...props }: React.ComponentProps<typeof BaseTabs.Tab>) {
  return (
    <BaseTabs.Tab
      className={cn(
        "flex h-full items-center gap-1.5 rounded-md px-2.5 text-sm font-medium whitespace-nowrap text-foreground/60 outline-none transition-colors hover:text-foreground focus-visible:ring-3 focus-visible:ring-ring/50 data-[active]:text-foreground data-[selected]:text-foreground dark:text-muted-foreground [&_svg]:size-3.5",
        className as string,
      )}
      {...props}
    />
  );
}
