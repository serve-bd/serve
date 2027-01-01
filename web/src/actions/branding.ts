import { type ActionResult, callAction } from "@/lib/call-action";
import type { BrandAssetKind } from "@/lib/branding";

/** Save the product name, "show name" and accent colour. Images are uploaded one by one. */
export const saveBranding = (input: { name: string; showName: boolean; accent: string | null }) => callAction<ActionResult>("branding/saveBranding", [input]);

/** Upload a logo, dark mode logo or favicon. The type is checked from the bytes, not the file name. */
export const uploadBrandImage = (kind: BrandAssetKind, form: FormData) =>
  callAction<
    ActionResult<{
      hash: string;
    }>
  >("branding/uploadBrandImage", [kind, form]);

export const removeBrandImage = (kind: BrandAssetKind) => callAction<ActionResult>("branding/removeBrandImage", [kind]);

/** Back to the default name, logo, icon and colour. */
export const resetBranding = () => callAction<ActionResult>("branding/resetBranding", []);
