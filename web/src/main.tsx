import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "./styles.css";
import * as React from "react";
import { createRoot } from "react-dom/client";
import { createBrowserRouter, RouterProvider } from "react-router";
import { Providers } from "@/components/providers";
import { brandFromConfig } from "@/lib/branding";
import { prepare, setRoutes } from "./lib/page/early";
import { routes } from "./routes";

/** Name and look of this instance, put in the page by the server so they are right from the first paint. */
const boot = JSON.parse(document.getElementById("boot")?.textContent ?? "{}") as { name?: string | null; config?: Parameters<typeof brandFromConfig>[1] };
const brand = brandFromConfig(boot.name, boot.config ?? null);

if (brand.accentCss) document.head.append(Object.assign(document.createElement("style"), { textContent: brand.accentCss }));
for (const [rel, href, type] of brand.faviconUrl
  ? [
      ["icon", brand.faviconUrl],
      ["apple-touch-icon", brand.faviconUrl],
    ]
  : [
      ["icon", "/icon.svg", "image/svg+xml"],
      ["icon", "/favicon.ico"],
      ["apple-touch-icon", "/apple-touch-icon.png"],
    ]) {
  document.head.append(Object.assign(document.createElement("link"), { rel, href, ...(type ? { type } : {}) }));
}

setRoutes(routes);
// The data of the first page, while the frame around it loads.
prepare(location.pathname + location.search, true);

const router = createBrowserRouter(routes);
const root = document.getElementById("root");
if (root)
  createRoot(root).render(
    <React.StrictMode>
      <Providers brand={brand}>
        <React.Suspense>
          {/* Without transitions: these keep the last page on the screen, as if the click did nothing, until the next one is ready. */}
          <RouterProvider router={router} useTransitions={false} />
        </React.Suspense>
      </Providers>
    </React.StrictMode>,
  );
