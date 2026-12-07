import crypto from "node:crypto";
import { timingSafeEqual } from "@/server/crypto";

const hmac = (secret: string, body: string) => crypto.createHmac("sha256", secret).update(body).digest("hex");

/**
 * True when a git webhook delivery is authentic: GitHub (X-Hub-Signature-256), Gitea/Forgejo/Gogs
 * (X-Gitea-Signature, hex HMAC), GitLab (X-Gitlab-Token), Bitbucket (X-Hub-Signature: sha256=…)
 * or a ?secret= query for providers without signing.
 */
export function verifyWebhookSignature(headers: Headers, raw: string, secret: string, query?: string | null): boolean {
  const gh = headers.get("x-hub-signature-256");
  const gitea = headers.get("x-gitea-signature") ?? headers.get("x-gogs-signature");
  const gitlab = headers.get("x-gitlab-token");
  // GitHub also sends a sha1 X-Hub-Signature; only Bitbucket deliveries (X-Event-Key) are checked with it.
  const bitbucket = headers.get("x-event-key") ? headers.get("x-hub-signature") : null;
  return !!(
    (gh && timingSafeEqual(gh, `sha256=${hmac(secret, raw)}`)) ||
    (gitea && timingSafeEqual(gitea, hmac(secret, raw))) ||
    (gitlab && timingSafeEqual(gitlab, secret)) ||
    (bitbucket && timingSafeEqual(bitbucket, `sha256=${hmac(secret, raw)}`)) ||
    (query && timingSafeEqual(query, secret))
  );
}

export type DeliveryAnswer = { status: number; body: Record<string, unknown> };

const HOUR = 3_600_000;

/** Deliveries seen lately, so a captured signed request cannot be replayed to deploy again. */
const deliveries = new Map<string, { at: number; answer: Promise<DeliveryAnswer> }>();

/**
 * Handles each webhook delivery once. A copy seen within the hour (a proxy that sent the request
 * twice, the provider's Redeliver, or a captured request replayed) does not deploy again: it gets
 * the first copy's answer, so the provider still shows why the push did or did not deploy. A
 * delivery whose handling failed is forgotten, so a redelivery handles it again.
 */
export async function onceDelivery(headers: Headers, handle: () => Promise<DeliveryAnswer>): Promise<DeliveryAnswer> {
  const id = headers.get("x-github-delivery") ?? headers.get("x-gitlab-event-uuid") ?? headers.get("x-gitea-delivery") ?? headers.get("x-request-id");
  if (!id) return handle();
  const now = Date.now();
  if (deliveries.size > 5000) for (const [k, d] of deliveries) if (d.at < now - HOUR) deliveries.delete(k);
  const seen = deliveries.get(id);
  if (seen && seen.at > now - HOUR) {
    const first = await seen.answer;
    return { status: first.status, body: { ...first.body, duplicate: true } };
  }
  const answer = handle();
  deliveries.set(id, { at: now, answer });
  try {
    const result = await answer;
    if (result.status >= 500) deliveries.delete(id);
    return result;
  } catch (error) {
    deliveries.delete(id);
    throw error;
  }
}
