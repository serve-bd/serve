import { BrandingSettings } from "@/app/(app)/settings/branding/branding-settings";
import { type BrandingData, brandingProps } from "../branding-props";
import { usePage } from "../use-page";

export default function Page() {
  const page = usePage<BrandingData>("/api/app/settings/branding", "Branding");
  return page.data ? <BrandingSettings {...brandingProps(page.data)} /> : page.state;
}
