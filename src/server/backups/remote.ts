import crypto from "node:crypto";
import type { LookupAddress } from "node:dns";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import path from "node:path";
import { PassThrough, type Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import tls from "node:tls";
import { Client as FtpClient, FTPError } from "basic-ftp";
import { keyLogin } from "@/server/servers/pq-key";
import { Client as SshClient, type SFTPWrapper } from "ssh2";
import { isPrivateAddress, publicLookup } from "@/server/net/public-fetch";
import type { S3Config } from "./s3";

/**
 * Backup storage that is not S3: an SFTP, FTPS or WebDAV server (a NAS, a storage box, Nextcloud).
 * The same settings as S3 with other meanings: endpoint is the server's address, bucket the folder
 * on it, accessKeyId the user name and secretAccessKey the password (or, for SFTP, a private key).
 */

/** What a server showed to prove who it is, given to `onTrust` when nothing is pinned yet. */
export type TrustCallback = (value: string) => void;
type RemoteConfig = S3Config & { onTrust?: TrustCallback };

const IDLE = 120_000;
const TEST_FILE = ".serve-write-test";

/** Where a key is on the server. A key never climbs out of the folder. */
export function remotePath(cfg: Pick<S3Config, "bucket">, key: string) {
  const parts = key.split("/").filter((p) => p && p !== ".");
  if (!parts.length || parts.includes("..") || /[\0\r\n]/.test(key)) throw new Error("That is not a path in the backup storage.");
  return path.posix.join(cfg.bucket || ".", ...parts);
}

/** Every folder above a file, outermost first. */
export function parents(file: string) {
  const out: string[] = [];
  for (let d = path.posix.dirname(file); d !== "." && d !== "/"; d = path.posix.dirname(d)) out.unshift(d);
  return out;
}

/** Host and port, with the host already resolved to a checked address for organizations other than Root. */
async function target(cfg: RemoteConfig, defaultPort: number) {
  const url = new URL(cfg.endpoint);
  const name = url.hostname.replace(/^\[|\]$/g, "");
  const port = Number(url.port) || defaultPort;
  if (!cfg.publicOnly) return { name, host: name, port };
  const host = await new Promise<string>((resolve, reject) =>
    publicLookup(name, { all: true } as never, (err, a) => (err ? reject(err) : resolve((a as unknown as LookupAddress[])[0].address))),
  );
  // An IP address written as such also passes here: dns.lookup answers it as it is.
  if (isPrivateAddress(host)) throw new Error("The storage address is on a private network.");
  return { name, host, port };
}

/* ---------------------------------- SFTP ---------------------------------- */

async function sftp<T>(cfg: RemoteConfig, run: (s: SFTPWrapper) => Promise<T>): Promise<T> {
  const { conn, session } = await sftpOpen(cfg);
  try {
    // A connection that breaks ends the work: some ssh2 calls would otherwise wait forever.
    const broken = new Promise<never>((_, reject) => {
      conn.once("error", reject);
      conn.once("close", () => reject(new Error("The connection to the storage closed.")));
    });
    broken.catch(() => {});
    return await Promise.race([run(session), broken]);
  } finally {
    conn.end();
  }
}

async function sftpOpen(cfg: RemoteConfig) {
  const at = await target(cfg, 22);
  const conn = new SshClient();
  const isKey = cfg.secretAccessKey.includes("-----BEGIN");
  let changed = false;
  await new Promise<void>((resolve, reject) => {
    conn.once("ready", resolve);
    conn.once("error", (e) =>
      reject(
        changed
          ? new Error("The server shows another host key than before. If you changed the server, edit this storage and accept its new host key.")
          : (e as { level?: string }).level === "client-authentication"
            ? new Error("The server refused the user name or the password or key.")
            : e,
      ),
    );
    conn.once("close", () => reject(new Error("The server closed the connection.")));
    conn.on("keyboard-interactive", (_n, _i, _l, prompts, finish) => finish(prompts.map(() => cfg.secretAccessKey)));
    conn.connect({
      host: at.host,
      port: at.port,
      ...(isKey ? keyLogin(cfg.accessKeyId, cfg.secretAccessKey) : { username: cfg.accessKeyId, password: cfg.secretAccessKey, tryKeyboard: true }),
      readyTimeout: 20_000,
      keepaliveInterval: 15_000,
      keepaliveCountMax: 4,
      hostVerifier: (blob: Buffer) => {
        const shown = `SHA256:${crypto.createHash("sha256").update(blob).digest("base64").replace(/=+$/, "")}`;
        if (cfg.hostKey) {
          changed = cfg.hostKey !== shown;
          return !changed;
        }
        cfg.onTrust?.(shown);
        return !!cfg.onTrust;
      },
    });
  });
  // Late errors (after a stream was handed out) must not take the process down.
  conn.on("error", () => {});
  const session = await new Promise<SFTPWrapper>((resolve, reject) => conn.sftp((e, s) => (e ? reject(new Error(`The server offers no SFTP: ${e.message}`)) : resolve(s)))).catch(
    (e) => {
      conn.end();
      throw e;
    },
  );
  return { conn, session };
}

const call = <T = void>(fn: (cb: (e: Error | null | undefined, v: T) => void) => void) => new Promise<T>((resolve, reject) => fn((e, v) => (e ? reject(e) : resolve(v))));
const sftpMissing = (e: unknown) => (e as { code?: number }).code === 2;

const sftpOps: Ops = {
  upload: (cfg, file, size, to) =>
    sftp(cfg, async (s) => {
      // Existing folders answer with an error; a folder that is really missing fails the upload below.
      for (const d of parents(to)) await call((cb) => s.mkdir(d, cb)).catch(() => {});
      try {
        await call((cb) => s.fastPut(file, to, cb));
        const stat = await call<{ size: number }>((cb) => s.stat(to, cb));
        if (stat.size !== size) throw new Error(`Only ${stat.size} of ${size} bytes arrived.`);
      } catch (e) {
        await call((cb) => s.unlink(to, cb)).catch(() => {});
        throw e;
      }
    }),
  download: (cfg, from, file) => sftp(cfg, (s) => call((cb) => s.fastGet(from, file, cb))),
  async stream(cfg, from) {
    const { conn, session } = await sftpOpen(cfg);
    try {
      const { size } = await call<{ size: number }>((cb) => session.stat(from, cb));
      const body = session.createReadStream(from);
      conn.once("close", () => body.destroy());
      body.once("close", () => conn.end());
      return { body, size };
    } catch (e) {
      conn.end();
      throw e;
    }
  },
  remove: (cfg, at) => sftp(cfg, (s) => call((cb) => s.unlink(at, cb))),
  missing: sftpMissing,
};

/* ----------------------------------- TLS ----------------------------------- */

/** A certificate the user accepted as it is (a NAS signs its own): that one, and only that one. */
export function tlsOptions(cfg: Pick<S3Config, "hostKey">): tls.ConnectionOptions {
  return cfg.hostKey ? { ca: [cfg.hostKey], allowPartialTrustChain: true, checkServerIdentity: () => undefined } : {};
}

function pem(socket: tls.TLSSocket) {
  const raw = socket.getPeerCertificate().raw;
  if (!raw) throw new Error("The server shows no certificate.");
  return `-----BEGIN CERTIFICATE-----\n${(raw.toString("base64").match(/.{1,64}/g) ?? []).join("\n")}\n-----END CERTIFICATE-----\n`;
}

/** Reads the certificate a server shows, before any password is sent to it. */
async function readCertificate(cfg: RemoteConfig) {
  if (cfg.kind === "ftps") {
    const { client, at, implicit } = await ftpConnect(cfg);
    try {
      // biome-ignore lint/correctness/useHookAtTopLevel: the FTP command, not a React hook
      if (!implicit) await client.useTLS({ servername: servername(at.name), rejectUnauthorized: false });
      return pem(client.ftp.socket as tls.TLSSocket);
    } finally {
      client.close();
    }
  }
  const at = await target(cfg, 443);
  return new Promise<string>((resolve, reject) => {
    const socket = tls.connect({ host: at.host, port: at.port, servername: servername(at.name), rejectUnauthorized: false, timeout: 20_000 }, () => {
      try {
        resolve(pem(socket));
      } catch (e) {
        reject(e);
      } finally {
        socket.destroy();
      }
    });
    socket.on("timeout", () => socket.destroy(new Error("The server did not answer in time.")));
    socket.on("error", reject);
  });
}

/** TLS sends names only, never an IP address. */
const servername = (host: string) => (/^[\d.]+$|:/.test(host) ? undefined : host);

/* ----------------------------------- FTPS ---------------------------------- */

async function ftpConnect(cfg: RemoteConfig, secureOptions?: tls.ConnectionOptions) {
  const at = await target(cfg, 21);
  const implicit = at.port === 990;
  // Files only ever come from and go to the server itself, never to an address it names.
  const client = new FtpClient(IDLE, { allowSeparateTransferHost: false });
  if (implicit) await client.connectImplicitTLS(at.host, at.port, { servername: servername(at.name), ...(secureOptions ?? { rejectUnauthorized: false }) });
  else await client.connect(at.host, at.port);
  return { client, at, implicit };
}

async function ftpOpen(cfg: RemoteConfig) {
  const options = tlsOptions(cfg);
  const { client, at, implicit } = await ftpConnect(cfg, options);
  try {
    // The password only goes over TLS: a server without it fails here.
    // biome-ignore lint/correctness/useHookAtTopLevel: the FTP command, not a React hook
    if (!implicit) await client.useTLS({ servername: servername(at.name), ...(servername(at.name) ? {} : { host: at.name }), ...options });
    await client.login(cfg.accessKeyId, cfg.secretAccessKey);
    // biome-ignore lint/correctness/useHookAtTopLevel: not a React hook either
    await client.useDefaultSettings();
    return client;
  } catch (e) {
    client.close();
    throw e;
  }
}

async function ftp<T>(cfg: RemoteConfig, run: (c: FtpClient) => Promise<T>) {
  const client = await ftpOpen(cfg);
  try {
    return await run(client);
  } finally {
    client.close();
  }
}

const ftpMissing = (e: unknown) => e instanceof FTPError && e.code === 550;

const ftpOps: Ops = {
  upload: (cfg, file, size, to) =>
    ftp(cfg, async (c) => {
      for (const d of parents(to)) await c.sendIgnoringError(`MKD ${d}`);
      try {
        await c.uploadFrom(file, to);
        // Not every server knows SIZE; the ones that do say whether all of it arrived.
        const arrived = await c.size(to).catch(() => size);
        if (arrived !== size) throw new Error(`Only ${arrived} of ${size} bytes arrived.`);
      } catch (e) {
        if (!c.closed) await c.remove(to, true).catch(() => {});
        throw e;
      }
    }),
  download: (cfg, from, file) => ftp(cfg, async (c) => void (await c.downloadTo(file, from))),
  async stream(cfg, from) {
    const c = await ftpOpen(cfg);
    try {
      const size = await c.size(from);
      const body = new PassThrough();
      body.once("close", () => c.close());
      c.downloadTo(body, from)
        .catch((e) => body.destroy(e))
        .finally(() => c.close());
      return { body, size };
    } catch (e) {
      c.close();
      throw e;
    }
  },
  remove: (cfg, at) => ftp(cfg, async (c) => void (await c.remove(at))),
  missing: ftpMissing,
};

/* ---------------------------------- WebDAV --------------------------------- */

class DavError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
  }
}

async function dav(cfg: RemoteConfig, method: string, at: string, body?: { file: string; size: number }) {
  const base = new URL(cfg.endpoint);
  const url = new URL(base.origin);
  url.pathname = `${base.pathname.replace(/\/+$/, "")}/${at.replace(/^\/+/, "").split("/").map(encodeURIComponent).join("/")}`;
  const host = url.hostname.replace(/^\[|\]$/g, "");
  if (cfg.publicOnly && /^[\d.]+$|:/.test(host) && isPrivateAddress(host)) throw new Error("The storage address is on a private network.");
  const res = await new Promise<http.IncomingMessage>((resolve, reject) => {
    const req = (url.protocol === "https:" ? https : http).request(
      url,
      {
        method,
        headers: {
          authorization: `Basic ${Buffer.from(`${cfg.accessKeyId}:${cfg.secretAccessKey}`).toString("base64")}`,
          ...(body ? { "content-length": String(body.size), "content-type": "application/octet-stream" } : {}),
        },
        lookup: cfg.publicOnly ? publicLookup : undefined,
        agent: false,
        // A server may put a large upload together after its last byte before it answers.
        timeout: body ? 10 * 60_000 : IDLE,
        ...tlsOptions(cfg),
      },
      resolve,
    );
    req.on("timeout", () => req.destroy(new Error("The storage did not answer in time.")));
    req.on("error", reject);
    if (body) pipeline(fs.createReadStream(body.file), req).catch(reject);
    else req.end();
  });
  const status = res.statusCode ?? 0;
  if (status >= 200 && status < 300) return res;
  res.resume();
  const why =
    status === 401
      ? "the user name or password is wrong"
      : status === 507
        ? "the storage is full"
        : status === 413
          ? "the server does not take files this large"
          : status >= 300 && status < 400
            ? `the address moved to ${String(res.headers.location ?? "another one")}`
            : (res.statusMessage ?? "");
  throw new DavError(status, `WebDAV ${method} failed: ${status}${why ? ` (${why})` : ""}`);
}

const davOps: Ops = {
  async upload(cfg, file, size, to) {
    for (const d of parents(to))
      await dav(cfg, "MKCOL", `${d}/`).then(
        (r) => r.resume(),
        (e) => {
          // The folder exists already: 405, or a redirect on some servers.
          if (!(e instanceof DavError) || e.status === 401) throw e;
        },
      );
    try {
      (await dav(cfg, "PUT", to, { file, size })).resume();
    } catch (e) {
      await dav(cfg, "DELETE", to).then(
        (r) => r.resume(),
        () => {},
      );
      throw e;
    }
  },
  async download(cfg, from, file) {
    await pipeline(await dav(cfg, "GET", from), fs.createWriteStream(file));
  },
  async stream(cfg, from) {
    const body = await dav(cfg, "GET", from);
    return { body, size: Number(body.headers["content-length"] ?? 0) || null };
  },
  remove: async (cfg, at) => void (await dav(cfg, "DELETE", at)).resume(),
  missing: (e) => e instanceof DavError && e.status === 404,
};

/* ----------------------------------- All ----------------------------------- */

type Ops = {
  upload: (cfg: RemoteConfig, file: string, size: number, to: string) => Promise<void>;
  download: (cfg: RemoteConfig, from: string, file: string) => Promise<void>;
  stream: (cfg: RemoteConfig, from: string) => Promise<{ body: Readable; size: number | null }>;
  remove: (cfg: RemoteConfig, at: string) => Promise<void>;
  missing: (e: unknown) => boolean;
};

const ops = (cfg: S3Config) => (cfg.kind === "sftp" ? sftpOps : cfg.kind === "ftps" ? ftpOps : davOps);

/** Says what to do about a certificate Serve does not trust. */
function certificateHint(cfg: S3Config, e: unknown) {
  const code = (e as { code?: string }).code ?? "";
  if (!/CERT|SELF_SIGNED|UNABLE_TO/.test(code)) return e;
  return new Error(
    cfg.hostKey
      ? "The server shows another certificate than the one you accepted. If you changed it, edit this storage and save it again."
      : `The server's certificate is not trusted (${code}). If it signs its own, turn on Trust its certificate.`,
  );
}

export async function remoteUpload(cfg: S3Config, key: string, file: string) {
  const { size } = await fs.promises.stat(file);
  try {
    await ops(cfg).upload(cfg, file, size, remotePath(cfg, key));
  } catch (e) {
    throw certificateHint(cfg, e);
  }
}

export async function remoteDownload(cfg: S3Config, key: string, file: string) {
  try {
    await ops(cfg).download(cfg, remotePath(cfg, key), file);
  } catch (e) {
    throw ops(cfg).missing(e) ? new Error("Backup not found in the storage") : e;
  }
}

/** Opens a file as a stream with its size, or null when it is missing. */
export async function remoteStream(cfg: S3Config, key: string) {
  try {
    return await ops(cfg).stream(cfg, remotePath(cfg, key));
  } catch (e) {
    if (ops(cfg).missing(e)) return null;
    throw e;
  }
}

/** Deletes a file; one that is gone already is fine. */
export async function remoteDelete(cfg: S3Config, key: string) {
  await ops(cfg)
    .remove(cfg, remotePath(cfg, key))
    .catch((e) => {
      if (!ops(cfg).missing(e)) throw e;
    });
}

/**
 * Writes, reads and deletes a small file, as a backup does. Answers what to pin: the SFTP server's
 * host key, or with `trust` the certificate an FTPS or WebDAV server shows now.
 */
export async function remoteTest(cfg: S3Config, trust = false): Promise<string | null> {
  let pinned = cfg.hostKey ?? null;
  const use: RemoteConfig = { ...cfg };
  if (trust || (cfg.kind === "sftp" && !pinned)) {
    if (cfg.kind === "sftp") {
      use.hostKey = null;
      use.onTrust = (v) => (pinned = v);
    } else if (cfg.kind === "ftps" || cfg.endpoint.startsWith("https:")) use.hostKey = pinned = await readCertificate(cfg);
  }
  const { default: os } = await import("node:os");
  const dir = await fs.promises.mkdtemp(path.join(os.tmpdir(), "serve-storage-"));
  const file = path.join(dir, "test");
  const to = remotePath(use, TEST_FILE);
  try {
    await fs.promises.writeFile(file, "Serve checks that it can write here.\n");
    await ops(use).upload(use, file, (await fs.promises.stat(file)).size, to);
    await ops(use).download(use, to, `${file}.back`);
    if (!(await fs.promises.readFile(file)).equals(await fs.promises.readFile(`${file}.back`))) throw new Error("The file came back different from what was sent.");
    await ops(use).remove(use, to);
  } catch (e) {
    throw certificateHint(use, e);
  } finally {
    await fs.promises.rm(dir, { recursive: true, force: true });
  }
  return pinned;
}
