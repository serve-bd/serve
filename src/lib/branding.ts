/** White-label branding: product name, logos, favicon and accent colour. Pure helpers, shared by server and tests. */

export const DEFAULT_PRODUCT_NAME = "Serve";

export type BrandAssetKind = "logo" | "logoDark" | "favicon";

type BrandImageMime = "image/png" | "image/jpeg" | "image/webp" | "image/svg+xml" | "image/x-icon";

/** Stored with the settings: which images exist, by content hash (the bytes live in their own rows). */
export type BrandingConfig = {
  /** Show the product name next to a custom logo. */
  showName: boolean;
  /** Accent colour as #rrggbb, or null for the default. */
  accent: string | null;
  logo: { hash: string; mime: BrandImageMime } | null;
  logoDark: { hash: string; mime: BrandImageMime } | null;
  favicon: { hash: string; mime: BrandImageMime } | null;
};

const defaultBranding: BrandingConfig = { showName: true, accent: null, logo: null, logoDark: null, favicon: null };

/** Types each asset accepts. The favicon also takes .ico; logos do not. */
export const acceptedTypes: Record<BrandAssetKind, BrandImageMime[]> = {
  logo: ["image/png", "image/jpeg", "image/webp", "image/svg+xml"],
  logoDark: ["image/png", "image/jpeg", "image/webp", "image/svg+xml"],
  favicon: ["image/png", "image/svg+xml", "image/x-icon"],
};

export function normalizeHex(value: string): string | null {
  const v = value.trim().toLowerCase();
  const short = /^#?([0-9a-f])([0-9a-f])([0-9a-f])$/.exec(v);
  if (short) return `#${short[1]}${short[1]}${short[2]}${short[2]}${short[3]}${short[3]}`;
  const long = /^#?([0-9a-f]{6})$/.exec(v);
  return long ? `#${long[1]}` : null;
}

type Rgb = [number, number, number];

function toRgb(hex: string): Rgb {
  const n = Number.parseInt(hex.slice(1), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

function toHex([r, g, b]: Rgb) {
  return `#${[r, g, b]
    .map((c) =>
      Math.round(Math.min(255, Math.max(0, c)))
        .toString(16)
        .padStart(2, "0"),
    )
    .join("")}`;
}

function mix(a: Rgb, b: Rgb, t: number): Rgb {
  return [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
}

/** WCAG relative luminance. */
function luminance(hex: string) {
  const [r, g, b] = toRgb(hex).map((c) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

export function contrast(a: string, b: string) {
  const [x, y] = [luminance(a), luminance(b)].sort((m, n) => n - m);
  return (x + 0.05) / (y + 0.05);
}

const WHITE: Rgb = [255, 255, 255];
const BLACK: Rgb = [0, 0, 0];
// The least contrasting surfaces a control sits on: the muted grey, and the dark card.
const LIGHT_BG = "#f5f5f7";
const DARK_BG = "#171717";

export type AccentTokens = { accent: string; strong: string; fg: string; soft: string; ring: string };

/**
 * The accent variables for one theme. The colour is nudged until it stands out from the
 * page (3:1, like other controls), and its text colour is whichever of white or black reads best.
 */
function themeTokens(hex: string, theme: "light" | "dark"): AccentTokens {
  const bg = theme === "light" ? LIGHT_BG : DARK_BG;
  let rgb = toRgb(hex);
  for (let i = 0; i < 12 && contrast(toHex(rgb), bg) < 3; i++) rgb = mix(rgb, theme === "light" ? BLACK : WHITE, 0.12);
  const accent = toHex(rgb);
  const strong = toHex(mix(rgb, theme === "light" ? BLACK : WHITE, 0.14));
  // White text like the default accent, unless the colour is too light for it.
  const fg = contrast(accent, "#ffffff") >= 3 ? "#ffffff" : "#000000";
  const [r, g, b] = rgb.map(Math.round);
  return {
    accent,
    strong,
    fg,
    soft: `rgb(${r} ${g} ${b} / ${theme === "light" ? 0.1 : 0.16})`,
    ring: `rgb(${r} ${g} ${b} / ${theme === "light" ? 0.45 : 0.55})`,
  };
}

export function accentTokens(hex: string): { light: AccentTokens; dark: AccentTokens } | null {
  const valid = normalizeHex(hex);
  if (!valid) return null;
  return { light: themeTokens(valid, "light"), dark: themeTokens(valid, "dark") };
}

/** CSS that overrides the accent variables in both themes. Only built from validated hex values. */
function accentCss(hex: string | null): string | null {
  const tokens = hex ? accentTokens(hex) : null;
  if (!tokens) return null;
  const block = (t: AccentTokens) => `--primary:${t.accent};--primary-strong:${t.strong};--primary-foreground:${t.fg};--primary-soft:${t.soft};--ring:${t.ring};`;
  return `:root:root{${block(tokens.light)}}:root:root[data-theme="dark"]{${block(tokens.dark)}}`;
}

/** What pages need to draw the brand. Image URLs carry the content hash, so a new upload shows at once. */
export type Brand = {
  name: string;
  showName: boolean;
  logoUrl: string | null;
  logoDarkUrl: string | null;
  faviconUrl: string | null;
  accentCss: string | null;
};

const assetPath = { logo: "logo", logoDark: "logo-dark", favicon: "favicon" } as const;

export function brandFromConfig(name: string | null | undefined, config: BrandingConfig | null): Brand {
  const c = config ?? defaultBranding;
  const url = (kind: BrandAssetKind, hash: string) => `/api/branding/${assetPath[kind]}?v=${hash}`;
  // Without its own favicon the logo stands in; without either, the default icon.
  const icon = c.favicon ?? c.logo;
  return {
    name: name?.trim() || DEFAULT_PRODUCT_NAME,
    showName: c.logo ? c.showName : true,
    logoUrl: c.logo ? url("logo", c.logo.hash) : null,
    logoDarkUrl: c.logoDark ? url("logoDark", c.logoDark.hash) : null,
    faviconUrl: icon ? url("favicon", icon.hash) : null,
    accentCss: accentCss(c.accent),
  };
}
