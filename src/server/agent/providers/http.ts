import http from "node:http";
import https from "node:https";
import net from "node:net";
import { Readable } from "node:stream";
import { isPrivateAddress, PublicFetchError, publicLookup } from "@/server/net/public-fetch";

/**
 * fetch for an address an admin typed. The connection itself refuses private addresses (unless a
 * Root admin saved it), and a redirect is not followed: it could lead to one, with the key.
 */
export function ownAddressFetch(allowPrivate: boolean) {
  return async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const req = new Request(input, init);
    const url = new URL(req.url);
    if (url.protocol !== "https:" && url.protocol !== "http:") throw new PublicFetchError("Only http and https addresses are allowed.");
    const host = url.hostname.replace(/^\[|\]$/g, "");
    if (!allowPrivate && net.isIP(host) && isPrivateAddress(host)) throw new PublicFetchError("That address points at a private network.");
    const body = req.body ? Buffer.from(await req.arrayBuffer()) : undefined;
    const res = await new Promise<http.IncomingMessage>((resolve, reject) => {
      const out = (url.protocol === "https:" ? https : http).request(
        url,
        {
          method: req.method,
          headers: { ...Object.fromEntries(req.headers), ...(body ? { "content-length": String(body.length) } : {}) },
          signal: req.signal,
          ...(allowPrivate ? {} : { lookup: publicLookup }),
        },
        resolve,
      );
      out.on("error", reject);
      out.end(body);
    });
    const status = res.statusCode ?? 502;
    if (status >= 300 && status < 400) {
      res.destroy();
      throw new PublicFetchError("The address answers with a redirect. Enter the address it leads to.");
    }
    const headers = new Headers();
    for (const [k, v] of Object.entries(res.headers)) if (v !== undefined) headers.set(k, String(v));
    const empty = status === 204 || req.method === "HEAD";
    if (empty) res.resume();
    return new Response(empty ? null : (Readable.toWeb(res) as ReadableStream<Uint8Array>), { status, headers });
  };
}
