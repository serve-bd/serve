"use client";

import * as React from "react";
import { useTheme as useNextTheme } from "next-themes";
import { useBrand } from "@/components/brand";
import { Card, CardHeader } from "@/components/ui/misc";
import { Select } from "@/components/ui/select";
import { accentTokens } from "@/lib/branding";
import { PALETTE_KEY, PALETTES, type PaletteId, paletteOf } from "@/lib/palettes";
import { cn } from "@/lib/utils";

const CHANGED = "serve-palette-change";

function subscribe(cb: () => void) {
  // Another tab picked one: this tab follows, like next-themes does for light and dark.
  const other = (e: StorageEvent) => {
    if (e.key !== PALETTE_KEY) return;
    document.documentElement.dataset.palette = paletteOf(e.newValue);
    cb();
  };
  window.addEventListener("storage", other);
  window.addEventListener(CHANGED, cb);
  return () => {
    window.removeEventListener("storage", other);
    window.removeEventListener(CHANGED, cb);
  };
}

function pick(id: PaletteId) {
  document.documentElement.dataset.palette = id;
  try {
    localStorage.setItem(PALETTE_KEY, id);
  } catch {
    // Storage is blocked: the choice lasts until the page is left.
  }
  window.dispatchEvent(new Event(CHANGED));
}

const noop = () => () => {};

/** How the dashboard looks in this browser. */
export function AppearanceCard() {
  const { theme, setTheme } = useNextTheme();
  const { accentCss } = useBrand();
  const mounted = React.useSyncExternalStore(
    noop,
    () => true,
    () => false,
  );
  const palette = React.useSyncExternalStore<PaletteId | null>(
    subscribe,
    () => paletteOf(document.documentElement.dataset.palette),
    () => null,
  );
  // The instance has its own accent colour: only the tint of the greys is left to choose.
  const choices = accentCss ? PALETTES.filter((p) => !("accent" in p)) : PALETTES;
  return (
    <Card>
      <CardHeader title="Appearance" description="For this browser only." />
      <div className="flex items-center justify-between gap-4 px-4 py-3.5">
        <span className="text-sm font-medium text-fg">Mode</span>
        <Select
          aria-label="Mode"
          className="w-32"
          value={mounted ? (theme ?? "system") : "system"}
          onValueChange={setTheme}
          options={[
            { value: "system", label: "System" },
            { value: "light", label: "Light" },
            { value: "dark", label: "Dark" },
          ]}
        />
      </div>
      <fieldset className="flex flex-col gap-3 border-t border-line px-4 py-3.5">
        <legend className="sr-only">Color</legend>
        <span className="text-sm font-medium text-fg" aria-hidden>
          Color
        </span>
        <div className="flex flex-wrap gap-2">
          {choices.map((p) => {
            const accent = "accent" in p ? accentTokens(p.accent) : null;
            return (
              <label
                key={p.id}
                className={cn(
                  "flex h-8 cursor-pointer items-center gap-2 rounded-lg border px-2.5 text-sm transition-colors has-focus-visible:ring-3 has-focus-visible:ring-ring/50",
                  palette === p.id ? "border-foreground/50 bg-muted text-fg" : "border-line text-muted-foreground hover:bg-muted/50 hover:text-fg",
                )}
              >
                <input type="radio" name="palette" className="sr-only" checked={palette === p.id} onChange={() => pick(p.id)} />
                <span
                  aria-hidden
                  className="size-3.5 flex-none rounded-full bg-(--dot) dark:bg-(--dot-dark)"
                  style={
                    {
                      "--dot": accent?.light.accent ?? ("tint" in p ? `oklch(0.45 0.045 ${p.tint.light.split(" ")[1]})` : "oklch(0.3 0 0)"),
                      "--dot-dark": accent?.dark.accent ?? ("tint" in p ? `oklch(0.7 0.045 ${p.tint.dark.split(" ")[1]})` : "oklch(0.9 0 0)"),
                    } as React.CSSProperties
                  }
                />
                {p.label}
              </label>
            );
          })}
        </div>
      </fieldset>
    </Card>
  );
}
