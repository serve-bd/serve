import { hmac, randomSecret, timingSafeEqual } from "@/server/crypto";

/*
 * One-time links for MCP file transfers. An AI tool cannot send or receive files over MCP, but it
 * can run curl: the file_link tool signs one API request (method, path and query) for the caller's
 * token, and the link runs it once within 10 minutes. The token itself is never in the link.
 */

export const LINK_TTL_MS = 10 * 60_000;

type Link = { t: string; m: string; p: string; q: string; e: number; n: string };

/** Nonces used, until they expire: each link runs once. ponytail: one process; a second Serve process would need this in the database. */
const used = new Map<string, number>();

const sign = (payload: string) => hmac(`mcp-link:${payload}`);

export function signLink(tokenId: string, method: string, path: string, query: string, now = Date.now()) {
  const link: Link = { t: tokenId, m: method, p: path, q: query, e: now + LINK_TTL_MS, n: randomSecret(12) };
  const payload = Buffer.from(JSON.stringify(link)).toString("base64url");
  return { code: `${payload}.${sign(payload)}`, expiresAt: new Date(link.e) };
}

/** The request a link allows, once; null when it is forged, expired or used. */
export function takeLink(code: string, method: string, now = Date.now()): Omit<Link, "e" | "n"> | null {
  const [payload, sig] = code.split(".");
  if (!payload || !sig || !timingSafeEqual(sig, sign(payload))) return null;
  let link: Link;
  try {
    link = JSON.parse(Buffer.from(payload, "base64url").toString());
  } catch {
    return null;
  }
  // A request with another method (a HEAD first) does not use the link up.
  if (typeof link.e !== "number" || link.e <= now || link.m !== method || used.has(link.n)) return null;
  for (const [n, e] of used) if (e <= now) used.delete(n);
  used.set(link.n, link.e);
  return { t: link.t, m: link.m, p: link.p, q: link.q };
}
