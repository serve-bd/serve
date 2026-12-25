import { createLocalJWKSet, errors, type JSONWebKeySet, jwtVerify } from "jose";

/** Reads a JSON document of the issuer (its address has been checked). */
export type FetchJson = (url: string) => Promise<unknown>;

export class CiLoginError extends Error {
  constructor(
    message: string,
    readonly status = 401,
  ) {
    super(message);
  }
}

const KEYS_TTL = 10 * 60_000;
/** A token signed with a key not seen yet: the keys are read again, but not more often than this. */
const KEYS_RETRY = 30_000;
const cache = new Map<string, { at: number; keys: JSONWebKeySet }>();

async function issuerKeys(issuer: string, scope: string, maxAge: number, fetchJson: FetchJson) {
  // Per organization: whether an address may be asked at all differs between them.
  const key = `${scope} ${issuer}`;
  const hit = cache.get(key);
  if (hit && Date.now() - hit.at < maxAge) return hit.keys;
  let keys: JSONWebKeySet;
  try {
    const doc = (await fetchJson(`${issuer}/.well-known/openid-configuration`)) as { issuer?: string; jwks_uri?: string };
    if (doc?.issuer !== issuer) throw new Error(`it names itself ${String(doc?.issuer)}`);
    const uri = new URL(String(doc.jwks_uri));
    if (uri.origin !== new URL(issuer).origin) throw new Error("its keys are on another server");
    keys = (await fetchJson(uri.href)) as JSONWebKeySet;
    if (!Array.isArray(keys?.keys)) throw new Error("it lists no keys");
  } catch (e) {
    throw new CiLoginError(`Serve could not read the signing keys of ${issuer}: ${(e as Error).message}`, 502);
  }
  if (cache.size > 500) cache.clear();
  cache.set(key, { at: Date.now(), keys });
  return keys;
}

/** The claims of an identity token signed by `issuer` for this Serve instance, or a CiLoginError. */
export async function verifyCiToken(token: string, want: { issuer: string; audience: string; scope: string }, fetchJson: FetchJson): Promise<Record<string, unknown>> {
  const check = async (maxAge: number) =>
    (
      await jwtVerify(token, createLocalJWKSet(await issuerKeys(want.issuer, want.scope, maxAge, fetchJson)), {
        issuer: want.issuer,
        audience: want.audience,
        // Public-key signatures only: never one made with a shared secret.
        algorithms: ["RS256", "RS384", "RS512", "PS256", "PS384", "PS512", "ES256", "ES384", "ES512"],
        requiredClaims: ["exp", "iat"],
        clockTolerance: 60,
      })
    ).payload as Record<string, unknown>;
  try {
    try {
      return await check(KEYS_TTL);
    } catch (e) {
      if (!(e instanceof errors.JWKSNoMatchingKey)) throw e;
      return await check(KEYS_RETRY);
    }
  } catch (e) {
    if (e instanceof CiLoginError) throw e;
    if (e instanceof errors.JWTExpired) throw new CiLoginError("The identity token expired. Ask for a new one in the same step.");
    if (e instanceof errors.JWTClaimValidationFailed) {
      if (e.claim === "aud") throw new CiLoginError(`The identity token is for another audience. Ask for one with the audience ${want.audience}`);
      if (e.claim === "iss") throw new CiLoginError(`The identity token is not from ${want.issuer}.`);
      throw new CiLoginError(`The identity token is not valid: ${e.message}`);
    }
    throw new CiLoginError("The identity token is not valid.");
  }
}
