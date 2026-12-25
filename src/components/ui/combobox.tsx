"use client";

import { Combobox as BaseCombobox } from "@base-ui/react/combobox";
import { Check, ChevronDown } from "lucide-react";
import { cn } from "@/lib/utils";

export type ComboboxOption = { value: string; label: string; description?: string };

/** Searchable single select for long lists (timezones, regions…). */
export function Combobox({
  value,
  onValueChange,
  options,
  placeholder = "Search…",
  emptyText = "No matches",
  className,
  disabled,
  size = "md",
}: {
  value: string | null;
  onValueChange: (value: string) => void;
  options: ComboboxOption[];
  placeholder?: string;
  emptyText?: string;
  className?: string;
  disabled?: boolean;
  size?: "sm" | "md";
}) {
  const selected = options.find((o) => o.value === value) ?? null;
  return (
    <BaseCombobox.Root
      items={options}
      value={selected}
      onValueChange={(item) => item && onValueChange((item as ComboboxOption).value)}
      itemToStringLabel={(item) => (item as ComboboxOption).label}
      isItemEqualToValue={(a, b) => (a as ComboboxOption).value === (b as ComboboxOption).value}
      disabled={disabled}
    >
      <div className={cn("relative w-full min-w-0", className)}>
        <BaseCombobox.Input
          placeholder={placeholder}
          className={cn(
            "w-full min-w-0 rounded-lg border border-input bg-transparent text-sm text-foreground outline-none transition-colors pr-8 pl-2.5 placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:opacity-50 dark:bg-input/30",
            size === "sm" ? "h-7 rounded-md text-[0.8rem]" : "h-8",
          )}
        />
        <BaseCombobox.Trigger className="absolute inset-y-0 right-0 flex w-8 items-center justify-center text-muted-foreground hover:text-fg" aria-label="Show options">
          <ChevronDown className="size-4" />
        </BaseCombobox.Trigger>
      </div>
      <BaseCombobox.Portal>
        <BaseCombobox.Positioner sideOffset={4} className="z-50 outline-none">
          <BaseCombobox.Popup className="scrollbar-thin max-h-[min(var(--available-height),20rem)] w-[var(--anchor-width)] origin-[var(--transform-origin)] overflow-y-auto rounded-lg bg-popover p-1 text-popover-foreground shadow-md ring-1 ring-foreground/10 outline-none transition-[transform,opacity] duration-150 data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
            <BaseCombobox.Empty className="px-2 py-1.5 text-sm text-muted-foreground empty:hidden">{emptyText}</BaseCombobox.Empty>
            <BaseCombobox.List>
              {(item: ComboboxOption) => (
                <BaseCombobox.Item
                  key={item.value}
                  value={item}
                  className="flex cursor-default items-center gap-2 rounded-md px-1.5 py-1 text-sm outline-none select-none data-[highlighted]:bg-accent data-[highlighted]:text-accent-foreground"
                >
                  <span className="flex min-w-0 flex-1 flex-col">
                    <span className="truncate">{item.label}</span>
                    {item.description && <span className="truncate text-xs text-muted-foreground">{item.description}</span>}
                  </span>
                  <BaseCombobox.ItemIndicator>
                    <Check className="size-3.5" />
                  </BaseCombobox.ItemIndicator>
                </BaseCombobox.Item>
              )}
            </BaseCombobox.List>
          </BaseCombobox.Popup>
        </BaseCombobox.Positioner>
      </BaseCombobox.Portal>
    </BaseCombobox.Root>
  );
}
