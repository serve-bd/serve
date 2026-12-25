import crypto from "node:crypto";
import { type ConnectConfig, type ParsedKey, utils } from "ssh2";

/*
 * Quantum-safe SSH keys: ssh-mldsa44-ed25519, on by default since OpenSSH 10.6. A key is an ML-DSA-44
 * and an Ed25519 key together and a login needs the signatures of both, so it stays safe while
 * either one holds. ssh2 does not know the type (it does have a quantum-safe key exchange), so the
 * file format and the signature are made here.
 */

export const PQ_KEY_TYPE = "ssh-mldsa44-ed25519";
const LABEL = "COMPSIG-MLDSA44-Ed25519-SHA512";
const MAGIC = Buffer.from("openssh-key-v1\0");
const SEED = 32;

/** The PKCS#8 bytes before a private key given as its 32-byte seed. */
const ML_DSA_44_PKCS8 = Buffer.from("3034020100300b060960864801650304031104228020", "hex");
const ED25519_PKCS8 = Buffer.from("302e020100300506032b657004220420", "hex");

const string = (v: Buffer | string) => {
  const data = Buffer.from(v as Buffer);
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length);
  return Buffer.concat([length, data]);
};

/** Both private keys from the 64 secret bytes: the ML-DSA seed, then the Ed25519 one. */
function halves(secret: Buffer) {
  const load = (prefix: Buffer, seed: Buffer) => crypto.createPrivateKey({ key: Buffer.concat([prefix, seed]), format: "der", type: "pkcs8" });
  try {
    return { mldsa: load(ML_DSA_44_PKCS8, secret.subarray(0, SEED)), ed25519: load(ED25519_PKCS8, secret.subarray(SEED)) };
  } catch {
    throw new Error("Quantum-safe SSH keys need Node.js 24.8 or newer.");
  }
}

const rawPublic = (key: crypto.KeyObject, bytes: number) => crypto.createPublicKey(key).export({ format: "der", type: "spki" }).subarray(-bytes);

/** The public key as SSH sends it. */
function publicBlob(secret: Buffer) {
  const { mldsa, ed25519 } = halves(secret);
  return Buffer.concat([string(PQ_KEY_TYPE), string(Buffer.concat([rawPublic(mldsa, 1312), rawPublic(ed25519, 32)]))]);
}

function sign(secret: Buffer, data: Buffer) {
  const { mldsa, ed25519 } = halves(secret);
  const message = Buffer.concat([Buffer.from(`CompositeAlgorithmSignatures2025${LABEL}\0`), crypto.createHash("sha512").update(data).digest()]);
  const context = Buffer.from(LABEL);
  return Buffer.concat([crypto.sign(null, message, { key: mldsa, context } as crypto.SignKeyObjectInput), crypto.sign(null, message, ed25519)]);
}

/** New key pair in OpenSSH format, like ssh-keygen writes it. */
export function pqKeyPair(comment: string) {
  const secret = crypto.randomBytes(SEED * 2);
  const pub = publicBlob(secret);
  const check = crypto.randomBytes(4);
  let body = Buffer.concat([check, check, pub, string(secret), string(comment)]);
  // Padded with 1, 2, 3… to whole blocks of 8.
  body = Buffer.concat([body, Buffer.from(Array.from({ length: (8 - (body.length % 8)) % 8 }, (_, i) => i + 1))]);
  const file = Buffer.concat([MAGIC, string("none"), string("none"), string(""), Buffer.from([0, 0, 0, 1]), string(pub), string(body)]);
  const lines = file.toString("base64").match(/.{1,70}/g) ?? [];
  return {
    private: `-----BEGIN OPENSSH PRIVATE KEY-----\n${lines.join("\n")}\n-----END OPENSSH PRIVATE KEY-----\n`,
    public: `${PQ_KEY_TYPE} ${pub.toString("base64")} ${comment}`,
  };
}

/** The 64 secret bytes of a quantum-safe private key file, or null when it is another kind of key. */
function readSecret(pem: string): Buffer | null {
  const base64 = /-----BEGIN OPENSSH PRIVATE KEY-----([\s\S]+?)-----END/.exec(pem)?.[1];
  if (!base64) return null;
  const file = Buffer.from(base64, "base64");
  let at = MAGIC.length;
  const next = (buf: Buffer) => {
    const end = at + 4 + buf.readUInt32BE(at);
    if (end > buf.length) throw new RangeError("short");
    const value = buf.subarray(at + 4, end);
    at = end;
    return value;
  };
  try {
    if (!file.subarray(0, at).equals(MAGIC)) return null;
    const cipher = next(file).toString();
    next(file);
    next(file);
    at += 4;
    const pub = next(file);
    if (pub.subarray(4, 4 + PQ_KEY_TYPE.length).toString() !== PQ_KEY_TYPE) return null;
    if (cipher !== "none") throw new Error("Keys protected by a passphrase are not supported. Remove the passphrase first.");
    const body = next(file);
    at = 8;
    next(body);
    next(body);
    const secret = Buffer.from(next(body));
    if (secret.length !== SEED * 2 || !publicBlob(secret).equals(pub)) throw new Error("This private key is damaged: its two halves do not belong together.");
    return secret;
  } catch (e) {
    if (e instanceof RangeError) return null;
    throw e;
  }
}

/** A quantum-safe private key as ssh2 wants its keys, or null when it is another kind of key. */
export function parsePqKey(pem: string): ParsedKey | null {
  const secret = readSecret(pem);
  if (!secret) return null;
  const pub = publicBlob(secret);
  // ssh2 takes only key objects it made itself: one of those, with the parts it uses replaced.
  const key = utils.parseKey(utils.generateKeyPairSync("ed25519").private) as ParsedKey;
  return Object.assign(key, { type: PQ_KEY_TYPE, getPublicSSH: () => pub, sign: (data: Buffer | string) => sign(secret, Buffer.from(data as Buffer)) });
}

export const isPqKey = (publicKey: string) => publicKey.startsWith(`${PQ_KEY_TYPE} `);

/** The part of an ssh2 connection's settings that signs in with a private key of any type. */
export function keyLogin(username: string, privateKey: string): ConnectConfig {
  const key = parsePqKey(privateKey);
  if (!key) return { username, privateKey };
  const tries = [{ type: "publickey" as const, username, key }];
  return { username, authHandler: (_left, _partial, next) => next((tries.shift() ?? false) as never) };
}
