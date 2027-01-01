import { type BrandingConfig, brandFromConfig } from "@/lib/branding";

export type BrandingData = { name: string; config: BrandingConfig | null };

/** What the branding page shows, from the saved settings. */
export const brandingProps = ({ name, config }: BrandingData) => ({
  initial: { name, showName: config?.showName ?? true, accent: config?.accent ?? "" },
  brand: brandFromConfig(name, config),
  has: { logo: !!config?.logo, logoDark: !!config?.logoDark, favicon: !!config?.favicon },
});
