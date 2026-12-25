import type { Metadata, Viewport } from "next";
import { Geist, Geist_Mono } from "next/font/google";
import { Providers } from "@/components/providers";
import { paletteCss, paletteScript } from "@/lib/palettes";
import { getBrand } from "@/server/branding";
import "./globals.css";

const body = Geist({ variable: "--font-body", subsets: ["latin"] });
const code = Geist_Mono({ variable: "--font-code", subsets: ["latin"] });

export async function generateMetadata(): Promise<Metadata> {
  const brand = await getBrand();
  return {
    // The page alone, or the name when a page has no title. Sign-in pages add the name (their layouts).
    title: { default: brand.name, template: "%s" },
    description: "Deploy apps, databases and services on your own servers.",
    // The URL carries the image hash, so a new icon shows without a hard reload.
    // Without an uploaded favicon: the default mark (SVG follows the tab's light or dark look, ICO for older browsers).
    icons: brand.faviconUrl
      ? { icon: brand.faviconUrl, apple: brand.faviconUrl }
      : {
          icon: [
            { url: "/icon.svg", type: "image/svg+xml" },
            { url: "/favicon.ico", sizes: "16x16 32x32 48x48" },
          ],
          apple: "/apple-touch-icon.png",
        },
  };
}

export const viewport: Viewport = {
  themeColor: [
    { media: "(prefers-color-scheme: light)", color: "#ffffff" },
    { media: "(prefers-color-scheme: dark)", color: "#0a0a0a" },
  ],
};

export default async function RootLayout({ children }: LayoutProps<"/">) {
  const brand = await getBrand();
  // next-themes (in Providers) sets data-theme before paint.
  return (
    <html lang="en" suppressHydrationWarning className={`${body.variable} ${code.variable} h-full`}>
      <body className="min-h-full">
        {/* The person's own colour theme, before paint. Both strings are constants. */}
        <script>{paletteScript}</script>
        <style>{paletteCss}</style>
        {/* Accent override: built only from a validated hex colour. */}
        {brand.accentCss && <style>{brand.accentCss}</style>}
        <div className="root min-h-full">
          <Providers brand={brand}>{children}</Providers>
        </div>
      </body>
    </html>
  );
}
