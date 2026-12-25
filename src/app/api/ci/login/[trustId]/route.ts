import { ciLogin } from "@/server/ci-login";
import { CiLoginError } from "@/server/ci-verify";
import { takeRequest } from "@/server/api/rate-limit";
import { dashboardVisitorIp } from "@/server/proxy/trusted-proxies";
import { getSettings } from "@/server/settings";

export const dynamic = "force-dynamic";

/** Per CI sign-in: a busy pipeline fits, a loop does not. */
const LOGINS_PER_MINUTE = 60;

/**
 * A CI job signs in with the identity token its provider signed (Authorization: Bearer). The answer
 * is the API token as plain text, ready for a shell variable, or JSON when asked for.
 */
export async function POST(request: Request, { params }: RouteContext<"/api/ci/login/[trustId]">) {
  const { trustId } = await params;
  const asJson = (request.headers.get("accept") ?? "").includes("application/json");
  const answer = (status: number, text: string, body: object, headers: Record<string, string> = {}) =>
    asJson
      ? Response.json(body, { status, headers: { "cache-control": "no-store", ...headers } })
      : new Response(text, { status, headers: { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store", ...headers } });
  const fail = (status: number, error: string, headers?: Record<string, string>) => answer(status, `${error}\n`, { error }, headers);

  const ip = await dashboardVisitorIp(request.headers);
  for (const key of [`ci-login:${trustId}`, `ci-login-ip:${ip ?? "unknown"}`]) {
    const rate = takeRequest(key, LOGINS_PER_MINUTE);
    if (!rate.allowed) return fail(429, "Too many sign-ins. Try again in a minute.", rate.headers);
  }
  if (!(await getSettings()).apiEnabled) return fail(503, "The API is turned off on this Serve instance.");
  const idToken = /^Bearer\s+(\S+)$/i.exec(request.headers.get("authorization") ?? "")?.[1];
  if (!idToken) return fail(401, "Send the job's identity token as a Bearer Authorization header. It was empty: may the job ask for one (GitHub: permissions, id-token: write)?");
  try {
    const { token, expiresAt } = await ciLogin(trustId, idToken, ip);
    return answer(200, token, { token, expiresAt: expiresAt.toISOString() });
  } catch (e) {
    if (e instanceof CiLoginError) return fail(e.status, e.message);
    console.error("[ci-login]", e);
    return fail(500, "Something went wrong. Check the server logs for details.");
  }
}
