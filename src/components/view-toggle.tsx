"use client";

import { LayoutGrid, List, Workflow } from "lucide-react";
import { cn } from "@/lib/utils";
import { Tooltip } from "@/components/ui/tooltip";

export type View = "grid" | "list" | "canvas";

const options = {
  grid: [LayoutGrid, "Grid"],
  list: [List, "List"],
  canvas: [Workflow, "Canvas"],
} as const;

/** Switches between the views a page offers, as tall as the small buttons beside it. Icons only; the name shows on hover and to screen readers. */
export function ViewToggle<V extends View>({ view, views, onChange }: { view: V; views: readonly V[]; onChange: (v: V) => void }) {
  return (
    <div role="radiogroup" aria-label="View" className="flex h-7 items-center rounded-md border border-line bg-surface-2 p-0.5">
      {views.map((v) => {
        const [Icon, label] = options[v];
        return (
          <Tooltip key={v} content={label}>
            <button
              type="button"
              role="radio"
              aria-checked={view === v}
              aria-label={label}
              onClick={() => onChange(v)}
              className={cn(
                "flex h-full w-7 items-center justify-center rounded-sm transition-colors [&_svg]:size-3.5",
                view === v ? "bg-surface text-fg" : "text-muted-foreground hover:text-fg",
              )}
            >
              <Icon />
            </button>
          </Tooltip>
        );
      })}
    </div>
  );
}
