import { BrandingSettings } from "@/screens/settings/branding/branding-settings";
import { type BrandingData, brandingProps } from "@/pages/settings/branding-props";
import { usePage } from "@/lib/page/use-page";

export default function Page() {
  const page = usePage<BrandingData>("/api/app/settings/branding", "Branding");
  return page.data ? <BrandingSettings {...brandingProps(page.data)} /> : page.state;
}
