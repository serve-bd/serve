import crypto from "node:crypto";
import { timingSafeEqual } from "@/server/crypto";

const hmac = (secret: string, body: string) => crypto.createHmac("sha256", secret).update(body).digest("hex");

/**
 * True when a git webhook delivery is authentic: GitHub (X-Hub-Signature-256), Gitea/Forgejo/Gogs
 * (X-Gitea-Signature, hex HMAC), GitLab (X-Gitlab-Token), Bitbucket Cloud and Data Center (X-Hub-Signature: sha256=…)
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
const MAX_DELIVERIES = 5000;

/** Deliveries seen lately, so a captured signed request cannot be replayed to deploy again. */
const deliveries = new Map<string, { at: number; answer: Promise<DeliveryAnswer> }>();

/**
 * Handles each webhook delivery once. A copy seen within the hour (a proxy that sent the request
 * twice, the provider's Redeliver, or a captured request replayed) does not deploy again: it gets
 * the first copy's answer, so the provider still shows why the push did or did not deploy. A
 * delivery whose handling failed is forgotten, so a redelivery handles it again.
 *
 * A copy is recognized by its signed body, not by a delivery id header: headers are not signed, so a
 * replay could carry a new id. `endpoint` names the webhook that verified the delivery (a GitHub
 * App's credential, or a service), so one sender never sees, or blocks, another's answer.
 */
export async function onceDelivery(endpoint: string, raw: string, handle: () => Promise<DeliveryAnswer>): Promise<DeliveryAnswer> {
  const id = crypto.createHash("sha256").update(endpoint).update("\0").update(raw).digest("base64url");
  const now = Date.now();
  const seen = deliveries.get(id);
  if (seen && seen.at > now - HOUR) {
    const first = await seen.answer;
    return { status: first.status, body: { ...first.body, duplicate: true } };
  }
  if (deliveries.size >= MAX_DELIVERIES) {
    for (const [k, d] of deliveries) if (d.at < now - HOUR) deliveries.delete(k);
    // Still full: drop the oldest. That only shortens how long their copies are recognized.
    for (const k of deliveries.keys()) {
      if (deliveries.size < MAX_DELIVERIES) break;
      deliveries.delete(k);
    }
  }
  const answer = handle();
  // Deleted first, so a re-entry goes to the end and the oldest stay first.
  deliveries.delete(id);
  deliveries.set(id, { at: now, answer });
  // A newer copy may have replaced this entry after the hour: only this delivery's own entry goes.
  const forget = () => {
    if (deliveries.get(id)?.answer === answer) deliveries.delete(id);
  };
  try {
    const result = await answer;
    if (result.status >= 500) forget();
    return result;
  } catch (error) {
    forget();
    throw error;
  }
}
