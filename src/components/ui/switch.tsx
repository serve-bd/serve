"use client";

import * as React from "react";
import { Switch as BaseSwitch } from "@base-ui/react/switch";
import { useNameFromLabel } from "@/lib/name-from-label";
import { cn } from "@/lib/utils";

export function Switch({ className, ref, ...props }: React.ComponentProps<typeof BaseSwitch.Root>) {
  const named = useNameFromLabel(ref, props);
  return (
    <BaseSwitch.Root
      className={cn(
        "relative inline-flex h-[18.4px] w-8 shrink-0 items-center rounded-full border border-transparent bg-input outline-none transition-all focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 data-[checked]:bg-primary dark:data-[unchecked]:bg-input/80 data-[disabled]:opacity-50",
        className as string,
      )}
      {...props}
      {...named}
    >
      <BaseSwitch.Thumb className="block size-4 rounded-full bg-background transition-transform data-[checked]:translate-x-[calc(100%-2px)] dark:data-[checked]:bg-primary-foreground dark:data-[unchecked]:bg-foreground" />
    </BaseSwitch.Root>
  );
}

/** Row with a title, description and a switch on the right. */
export function SwitchRow({
  title,
  description,
  checked,
  onCheckedChange,
  disabled,
  name,
}: {
  title: React.ReactNode;
  description?: React.ReactNode;
  checked?: boolean;
  onCheckedChange?: (checked: boolean) => void;
  disabled?: boolean;
  name?: string;
}) {
  const id = React.useId();
  return (
    <label className="flex items-start justify-between gap-6 py-1">
      <span className="flex flex-col gap-0.5">
        <span id={`${id}-title`} className="text-sm font-medium text-fg">
          {title}
        </span>
        {description && (
          <span id={`${id}-description`} className="text-[13px] leading-normal text-muted-foreground">
            {description}
          </span>
        )}
      </span>
      <Switch
        name={name}
        checked={checked}
        onCheckedChange={(v) => onCheckedChange?.(v)}
        disabled={disabled}
        aria-labelledby={`${id}-title`}
        aria-describedby={description ? `${id}-description` : undefined}
        className="mt-0.5"
      />
    </label>
  );
}
