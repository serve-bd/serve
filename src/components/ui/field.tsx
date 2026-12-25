"use client";

import type * as React from "react";
import { Field as BaseField } from "@base-ui/react/field";
import { cn } from "@/lib/utils";

export function Field({
  label,
  description,
  error,
  className,
  children,
  htmlFor,
  optional,
}: {
  label?: React.ReactNode;
  description?: React.ReactNode;
  error?: string | null;
  className?: string;
  children: React.ReactNode;
  htmlFor?: string;
  optional?: boolean;
}) {
  return (
    <BaseField.Root className={cn("flex flex-col gap-2", className)} invalid={!!error}>
      {label && (
        <BaseField.Label htmlFor={htmlFor} className="text-sm font-medium">
          {label}
          {optional && <span className="ml-1.5 font-normal text-muted-foreground">Optional</span>}
        </BaseField.Label>
      )}
      {children}
      {description && !error && <BaseField.Description className="text-[13px] leading-normal text-muted-foreground">{description}</BaseField.Description>}
      {error && <p className="text-[13px] text-destructive">{error}</p>}
    </BaseField.Root>
  );
}

export function Label({ className, ...props }: React.LabelHTMLAttributes<HTMLLabelElement>) {
  return <label className={cn("text-sm font-medium", className)} {...props} />;
}
