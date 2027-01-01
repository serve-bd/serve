import { type ActionResult, callAction } from "@/lib/call-action";

/**
 * Save a service's HTTP options and apply them. nginx tests the new site
 * first; when it fails, the files and the saved options are both restored.
 */
export const updateServiceProxy = (
  serviceId: string,
  input: {
    maxBodySize?: string | null;
    connectTimeout?: number | null;
    readTimeout?: number | null;
    websockets?: boolean;
    buffering?: boolean;
    balancing?: "round-robin" | "least-busy" | "sticky" | "main-first";
    /** Older API callers: true is the "sticky" strategy. */
    sticky?: boolean;
    basicAuth?: {
      enabled: boolean;
      username?: string;
      password?: string;
    };
    login?: boolean;
    /** id: a saved guest; its password may be left out to keep it. */
    guests?: {
      email: string;
      id?: string;
      password?: string;
    }[];
    allow?: string[];
    deny?: string[];
    headers?: {
      name: string;
      value: string;
    }[];
    securityHeaders?: boolean;
    corsOrigins?: string[];
    wwwRedirect?: "none" | "to-apex" | "to-www";
    gzip?: boolean;
    cacheStatic?: boolean;
    redirects?: {
      from: string;
      to: string;
      permanent?: boolean;
    }[];
    customDirectives?: string | null;
    caddyDirectives?: string | null;
    traefikMiddlewares?: string | null;
  },
) => callAction<ActionResult>("service-proxy/updateServiceProxy", [serviceId, input]);

/**
 * Replace the generated site with a custom one for the current proxy (or go back
 * to the generated one with `null`). The proxy validates it; a rejected file is restored.
 */
export const saveServiceProxyCustom = (serviceId: string, content: string | null) => callAction<ActionResult>("service-proxy/saveServiceProxyCustom", [serviceId, content]);
