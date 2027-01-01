import { z } from "zod";
import { BALANCING, type Balancing, balancingOf } from "@/lib/balancing";

export { BALANCING, type Balancing, balancingOf };

/** An exact request path: plain URL characters only, so it is safe in every proxy's config. */
const redirectFrom = z
  .string()
  .trim()
  .max(300)
  .regex(/^\/[A-Za-z0-9._~%/-]*$/, "Use a path like /old-page (letters, digits and . _ ~ % - /)");
/** Where a redirect goes: a path on the same site or an http(s) address, without quotes, spaces or query strings. */
const redirectTo = z
  .string()
  .trim()
  .max(500)
  .regex(/^(\/[A-Za-z0-9._~%/-]*|https?:\/\/[A-Za-z0-9.-]+(:\d{1,5})?(\/[A-Za-z0-9._~%/-]*)?)$/, "Use a path like /new-page or an address like https://example.com/page");
export const redirectsSchema = z
  .array(z.object({ from: redirectFrom, to: redirectTo, permanent: z.boolean().optional() }))
  .max(100)
  .refine((list) => new Set(list.map((r) => r.from)).size === list.length, "Each path can have one redirect.");

/** Header names nginx or the proxy manage themselves. */
const RESERVED_HEADERS = new Set(["content-length", "transfer-encoding", "connection", "upgrade", "host", "keep-alive"]);

export const headerName = z
  .string()
  .trim()
  .regex(/^[A-Za-z0-9-]{1,64}$/, "Header names may use letters, digits and dashes")
  .refine((n) => !RESERVED_HEADERS.has(n.toLowerCase()), "This header is managed by the proxy");

// Printable ASCII without quotes, backslashes or "$" (nginx variables): the value goes inside "…".
export const headerValue = z
  .string()
  .max(512)
  .regex(/^[\x20-\x7e]*$/, "Header values must be plain text on one line")
  // Braces and backticks: Caddy placeholders ({env.X}, {file.…}) and Traefik templates would run.
  .refine((v) => !/["\\${}`]/.test(v), 'Header values cannot contain ", \\, $, braces or backticks');

export const origin = z
  .string()
  .trim()
  .refine((v) => v === "*" || /^https?:\/\/[a-z0-9.-]+(:\d{1,5})?$/i.test(v), "Use * or an origin like https://app.example.com");
