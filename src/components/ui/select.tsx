"use client";

import type * as React from "react";
import { Select as BaseSelect } from "@base-ui/react/select";
import { Check, ChevronDown } from "lucide-react";
import { cn } from "@/lib/utils";

export type SelectOption = {
  value: string;
  label: React.ReactNode;
  description?: React.ReactNode;
  icon?: React.ReactNode;
  disabled?: boolean;
};

export function Select({
  value,
  onValueChange,
  options,
  placeholder = "Select…",
  className,
  disabled,
  name,
  size = "md",
  "aria-label": ariaLabel,
}: {
  value: string | null;
  onValueChange: (value: string) => void;
  options: SelectOption[];
  placeholder?: string;
  className?: string;
  disabled?: boolean;
  name?: string;
  size?: "sm" | "md";
  "aria-label"?: string;
}) {
  const items = options.map((o) => ({ value: o.value, label: o.label }));
  const selected = options.find((o) => o.value === value);
  return (
    <BaseSelect.Root items={items} value={value} onValueChange={(v) => v !== null && onValueChange(v as string)} disabled={disabled} name={name}>
      <BaseSelect.Trigger
        aria-label={ariaLabel}
        className={cn(
          "flex w-full min-w-0 items-center justify-between gap-2 rounded-lg border border-input bg-transparent text-sm text-foreground outline-none transition-colors pr-2 pl-2.5 text-left focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 data-[disabled]:opacity-50 dark:bg-input/30 dark:hover:bg-input/50",
          size === "sm" ? "h-7 rounded-md text-[0.8rem]" : "h-8",
          className,
        )}
      >
        <span className="flex min-w-0 items-center gap-2 truncate">
          {selected?.icon}
          <BaseSelect.Value className="truncate data-[placeholder]:text-muted-foreground" placeholder={placeholder} />
        </span>
        <BaseSelect.Icon className="text-muted-foreground">
          <ChevronDown className="size-4" />
        </BaseSelect.Icon>
      </BaseSelect.Trigger>
      <BaseSelect.Portal>
        <BaseSelect.Positioner sideOffset={4} className="z-50 outline-none" alignItemWithTrigger={false}>
          <BaseSelect.Popup className="max-h-[min(var(--available-height),22rem)] min-w-[var(--anchor-width)] origin-[var(--transform-origin)] overflow-y-auto rounded-lg bg-popover p-1 text-popover-foreground shadow-md ring-1 ring-foreground/10 outline-none transition-[transform,opacity] duration-150 data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0 scrollbar-thin">
            <BaseSelect.List>
              {options.map((o) => (
                <BaseSelect.Item
                  key={o.value}
                  value={o.value}
                  disabled={o.disabled}
                  className="group flex cursor-default items-center gap-2 rounded-md px-1.5 py-1 text-sm outline-none select-none data-[disabled]:opacity-50 data-[highlighted]:bg-accent data-[highlighted]:text-accent-foreground"
                >
                  {o.icon}
                  <span className="flex min-w-0 flex-1 flex-col">
                    <BaseSelect.ItemText className="truncate">{o.label}</BaseSelect.ItemText>
                    {o.description && <span className="truncate text-xs text-muted-foreground">{o.description}</span>}
                  </span>
                  <BaseSelect.ItemIndicator>
                    <Check className="size-3.5" />
                  </BaseSelect.ItemIndicator>
                </BaseSelect.Item>
              ))}
            </BaseSelect.List>
          </BaseSelect.Popup>
        </BaseSelect.Positioner>
      </BaseSelect.Portal>
    </BaseSelect.Root>
  );
}
