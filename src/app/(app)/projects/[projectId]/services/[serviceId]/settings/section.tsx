"use client";

import * as React from "react";
import { Plus, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardBody, CardFooter, CardHeader } from "@/components/ui/misc";
import { Input } from "@/components/ui/input";
import { cn } from "@/lib/utils";

/** A settings card with its own form state and save button. */
export function Section<T>({
  id,
  title,
  description,
  initial,
  onSave,
  children,
  footerNote,
  footerAction,
}: {
  /** Anchor for the settings navigation. */
  id?: string;
  title: string;
  description?: React.ReactNode;
  initial: T;
  onSave: (value: T) => Promise<unknown>;
  children: (value: T, set: (patch: Partial<T>) => void) => React.ReactNode;
  footerNote?: React.ReactNode;
  /** Secondary action shown at the start of the footer, like "Add volume". */
  footerAction?: (value: T, set: (patch: Partial<T>) => void) => React.ReactNode;
}) {
  const [value, setValue] = React.useState<T>(initial);
  const [saved, setSaved] = React.useState(JSON.stringify(initial));
  const [pending, setPending] = React.useState(false);
  const dirty = JSON.stringify(value) !== saved;
  const set = (patch: Partial<T>) => setValue((v) => ({ ...v, ...patch }));
  return (
    <Card id={id} className="scroll-mt-6">
      <form
        onSubmit={async (e) => {
          e.preventDefault();
          setPending(true);
          const ok = await onSave(value);
          setPending(false);
          if (ok !== undefined) setSaved(JSON.stringify(value));
        }}
      >
        <CardHeader title={title} description={description} />
        <CardBody className="flex flex-col gap-4 py-5">{children(value, set)}</CardBody>
        <CardFooter>
          <div className="flex min-w-0 items-center gap-3">
            {footerAction?.(value, set)}
            <span className="truncate text-xs text-muted-foreground">{dirty ? "Unsaved changes" : footerNote}</span>
          </div>
          <div className="flex flex-none gap-2">
            {dirty && (
              <Button type="button" variant="ghost" size="sm" onClick={() => setValue(JSON.parse(saved))}>
                Discard
              </Button>
            )}
            <Button type="submit" variant="primary" size="sm" disabled={!dirty} loading={pending}>
              Save
            </Button>
          </div>
        </CardFooter>
      </form>
    </Card>
  );
}

export const num = (v: string) => (v.trim() === "" ? null : Number(v));
export const digits = (v: string) => v.replace(/\D/g, "");

/** A list setting: name and help on the left, the add button on the right, the rows below. */
export function ListField({
  label,
  description,
  addLabel,
  onAdd,
  children,
}: {
  /** Leave out when the card title already names the list. */
  label?: React.ReactNode;
  description?: React.ReactNode;
  addLabel: string;
  /** Leave out when nothing more can be added. */
  onAdd?: () => void;
  /** The rows, or nothing while the list is empty. */
  children?: React.ReactNode;
}) {
  const id = React.useId();
  return (
    <div role="group" aria-labelledby={id} className="flex flex-col gap-3">
      <div className={cn("flex justify-between gap-6", label ? "items-start" : "items-center")}>
        <div id={id} className="flex min-w-0 flex-col gap-0.5">
          {label && <span className="text-sm font-medium text-fg">{label}</span>}
          {description && <span className="text-[13px] leading-normal text-muted-foreground">{description}</span>}
        </div>
        <Button size="sm" className="flex-none" disabled={!onAdd} onClick={onAdd}>
          <Plus /> {addLabel}
        </Button>
      </div>
      {children}
    </div>
  );
}

/** Editable list of key/value pairs (build args, labels, kernel parameters). */
export function KeyValueEditor({
  value,
  onChange,
  keyPlaceholder = "KEY",
  valuePlaceholder = "value",
  ...field
}: {
  label?: React.ReactNode;
  description?: React.ReactNode;
  addLabel: string;
  value: { key: string; value: string }[];
  onChange: (next: { key: string; value: string }[]) => void;
  keyPlaceholder?: string;
  valuePlaceholder?: string;
}) {
  return (
    <ListField {...field} onAdd={() => onChange([...value, { key: "", value: "" }])}>
      {value.length > 0 && (
        <div className="flex flex-col gap-2">
          {value.map((row, i) => (
            <div key={i} className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_32px] items-center gap-2">
              <Input
                aria-label="Name"
                value={row.key}
                onChange={(e) => onChange(value.map((r, j) => (j === i ? { ...r, key: e.target.value } : r)))}
                placeholder={keyPlaceholder}
                className="font-mono text-xs"
              />
              <Input
                aria-label="Value"
                value={row.value}
                onChange={(e) => onChange(value.map((r, j) => (j === i ? { ...r, value: e.target.value } : r)))}
                placeholder={valuePlaceholder}
                className="font-mono text-xs"
              />
              <Button variant="ghost" size="icon" onClick={() => onChange(value.filter((_, j) => j !== i))} aria-label="Remove">
                <Trash2 />
              </Button>
            </div>
          ))}
        </div>
      )}
    </ListField>
  );
}

/** Textarea-like list editor: one entry per line. */
export function linesOf(text: string) {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean);
}
