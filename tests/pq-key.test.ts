import crypto from "node:crypto";
import { utils } from "ssh2";
import { describe, expect, it, vi } from "vitest";

vi.mock("@/server/db", () => ({ db: {}, schema: {} }));

import { generateKeyPair, parsePrivateKey } from "@/server/servers/keys";
import { isPqKey, keyLogin, parsePqKey, PQ_KEY_TYPE } from "@/server/servers/pq-key";

describe("quantum-safe SSH keys", () => {
  const key = generateKeyPair("web-servers", "quantum-safe");

  it("makes a key that reads back as the same key", () => {
    expect(isPqKey(key.publicKey)).toBe(true);
    expect(key.publicKey.endsWith(" web-servers")).toBe(true);
    const parsed = parsePrivateKey(key.privateKey, "web-servers");
    expect(parsed).toMatchObject({ publicKey: key.publicKey, fingerprint: key.fingerprint });
  });

  it("signs with both halves, over OpenSSH's composite message", () => {
    const parsed = parsePqKey(key.privateKey)!;
    const data = Buffer.from("login request");
    const signature = parsed.sign(data) as Buffer;
    expect(signature.length).toBe(2420 + 64);
    const label = "COMPSIG-MLDSA44-Ed25519-SHA512";
    const message = Buffer.concat([Buffer.from(`CompositeAlgorithmSignatures2025${label}\0`), crypto.createHash("sha512").update(data).digest()]);
    const raw = parsed.getPublicSSH().subarray(4 + PQ_KEY_TYPE.length + 4);
    const load = (prefix: string, bytes: Buffer) => crypto.createPublicKey({ key: Buffer.concat([Buffer.from(prefix, "hex"), bytes]), format: "der", type: "spki" });
    const mldsa = load("30820532300b06096086480165030403110382052100", raw.subarray(0, 1312));
    const ed25519 = load("302a300506032b6570032100", raw.subarray(1312));
    expect(crypto.verify(null, message, { key: mldsa, context: Buffer.from(label) } as crypto.VerifyKeyObjectInput, signature.subarray(0, 2420))).toBe(true);
    expect(crypto.verify(null, message, ed25519, signature.subarray(2420))).toBe(true);
  });

  it("leaves other keys to ssh2", () => {
    const old = generateKeyPair("old");
    expect(isPqKey(old.publicKey)).toBe(false);
    expect(parsePqKey(old.privateKey)).toBeNull();
    expect(keyLogin("root", old.privateKey)).toEqual({ username: "root", privateKey: old.privateKey });
    expect(utils.parseKey(old.privateKey)).not.toBeInstanceOf(Error);
    expect(parsePqKey("not a key")).toBeNull();
    expect(() => parsePrivateKey("not a key")).toThrow("not a valid private key");
  });

  it("refuses a damaged key and one with a passphrase", () => {
    const lines = key.privateKey.trim().split("\n");
    const bytes = Buffer.from(lines.slice(1, -1).join(""), "base64");
    const file = (b: Buffer) => `${lines[0]}\n${b.toString("base64")}\n${lines.at(-1)}\n`;
    const damaged = Buffer.from(bytes);
    damaged[bytes.length - 60] ^= 1;
    expect(() => parsePrivateKey(file(damaged))).toThrow("damaged");
    expect(parsePqKey(file(bytes.subarray(0, 1500)))).toBeNull();
    const locked = Buffer.concat([bytes.subarray(0, 15), Buffer.from([0, 0, 0, 10]), Buffer.from("aes256-ctr"), bytes.subarray(23)]);
    expect(() => parsePrivateKey(file(locked))).toThrow("passphrase");
  });
});
