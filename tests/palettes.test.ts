import { expect, it } from "vitest";
import { accentTokens, contrast } from "@/lib/branding";
import { PALETTES, paletteCss, paletteOf } from "@/lib/palettes";

it("keeps button text readable in every colour theme", () => {
  for (const p of PALETTES) {
    if (!("accent" in p)) continue;
    const { light, dark } = accentTokens(p.accent)!;
    for (const t of [light, dark]) expect(contrast(t.accent, t.fg), p.id).toBeGreaterThanOrEqual(4);
  }
});

it("falls back to neutral for a theme that does not exist", () => {
  expect(paletteOf("gone")).toBe("neutral");
  expect(paletteOf(null)).toBe("neutral");
  expect(paletteCss).not.toContain('"neutral"');
});
