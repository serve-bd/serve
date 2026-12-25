import { type AccentTokens, accentTokens } from "@/lib/branding";

/** Colour themes a person picks for their own browser. `tint` colours the greys, `accent` the buttons and links. */
export const PALETTES = [
  { id: "neutral", label: "Neutral" },
  { id: "slate", label: "Slate", tint: { light: "0.004 257", dark: "0.016 257" } },
  { id: "stone", label: "Stone", tint: { light: "0.003 65", dark: "0.008 65" } },
  { id: "blue", label: "Blue", accent: "#2563eb" },
  { id: "green", label: "Green", accent: "#15803d" },
  { id: "violet", label: "Violet", accent: "#7c3aed" },
  { id: "orange", label: "Orange", accent: "#c2410c" },
  { id: "rose", label: "Rose", accent: "#e11d48" },
] as const satisfies readonly { id: string; label: string; tint?: { light: string; dark: string }; accent?: string }[];

export type PaletteId = (typeof PALETTES)[number]["id"];
export const PALETTE_KEY = "serve-palette";

export const paletteOf = (value: string | null | undefined): PaletteId => PALETTES.find((p) => p.id === value)?.id ?? "neutral";

const accentVars = (t: AccentTokens) => `--primary:${t.accent};--primary-strong:${t.strong};--primary-foreground:${t.fg};--primary-soft:${t.soft};--ring:${t.ring};`;

/** The variables of every colour theme. An instance's own accent colour has the same weight and comes later, so it wins. */
export const paletteCss = PALETTES.map((p) => {
  const root = `:root[data-palette="${p.id}"]`;
  const tokens = "accent" in p ? accentTokens(p.accent) : null;
  return (
    ("tint" in p ? `${root}{--tint:${p.tint.light};}${root}[data-theme="dark"]{--tint:${p.tint.dark};}` : "") +
    (tokens ? `${root}{${accentVars(tokens.light)}}${root}[data-theme="dark"]{${accentVars(tokens.dark)}}` : "")
  );
}).join("");

/** Runs before the first paint, so a page never flashes in the default colours. */
export const paletteScript = `try{var p=localStorage.getItem(${JSON.stringify(PALETTE_KEY)});if(p)document.documentElement.dataset.palette=p}catch(e){}`;
