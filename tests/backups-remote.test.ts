import fs from "node:fs";
import http from "node:http";
import type { AddressInfo } from "node:net";
import os from "node:os";
import path from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { leaksStoredSecret } from "@/lib/storage-kinds";
import { parents, remotePath, remoteTest } from "@/server/backups/remote";
import { s3Delete, s3Download, s3Stream, s3Upload } from "@/server/backups/s3";

/** A tiny WebDAV server: files and folders in a map. */
const files = new Map<string, Buffer | "folder">([["/dav", "folder"]]);
let server: http.Server;
let endpoint = "";
let dir = "";

beforeAll(async () => {
  dir = fs.mkdtempSync(path.join(os.tmpdir(), "serve-remote-test-"));
  server = http.createServer(async (req, res) => {
    const url = decodeURIComponent(req.url ?? "").replace(/\/+$/, "");
    const end = (status: number, body?: Buffer) => res.writeHead(status, body ? { "content-length": body.length } : {}).end(body);
    const chunks: Buffer[] = [];
    for await (const c of req) chunks.push(c as Buffer);
    if (req.headers.authorization !== `Basic ${Buffer.from("me:secret").toString("base64")}`) return end(401);
    if (req.method === "MKCOL") return files.has(url) ? end(405) : (files.set(url, "folder"), end(201));
    if (req.method === "PUT") {
      if (url.includes("full")) return end(507);
      return files.get(path.posix.dirname(url)) === "folder" ? (files.set(url, Buffer.concat(chunks)), end(201)) : end(409);
    }
    const file = files.get(url);
    if (!file || file === "folder") return end(404);
    if (req.method === "DELETE") return files.delete(url), end(204);
    end(200, file);
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  endpoint = `http://127.0.0.1:${(server.address() as AddressInfo).port}/dav`;
});
afterAll(() => {
  server.close();
  fs.rmSync(dir, { recursive: true, force: true });
});

const cfg = () => ({ kind: "webdav" as const, endpoint, region: "", bucket: "my backups/serve", accessKeyId: "me", secretAccessKey: "secret" });

describe("paths on a storage server", () => {
  it("stay in the folder", () => {
    expect(remotePath({ bucket: "backups" }, "app/x.dump")).toBe("backups/app/x.dump");
    expect(remotePath({ bucket: "/srv/b/" }, "/app//x.dump")).toBe("/srv/b/app/x.dump");
    for (const key of ["../x", "a/../../x", "", "a\nDELE b"]) expect(() => remotePath({ bucket: "b" }, key)).toThrow();
  });
  it("list the folders to make, outermost first", () => {
    expect(parents("a/b/c.dump")).toEqual(["a", "a/b"]);
    expect(parents("/srv/b/c.dump")).toEqual(["/srv", "/srv/b"]);
    expect(parents("c.dump")).toEqual([]);
  });
});

describe("WebDAV", () => {
  it("writes, reads and deletes like a bucket", async () => {
    const file = path.join(dir, "x");
    fs.writeFileSync(file, "dump");
    await s3Upload(cfg(), "app/x.dump", file);
    expect(files.get("/dav/my backups/serve/app/x.dump")?.toString()).toBe("dump");
    await s3Download(cfg(), "app/x.dump", `${file}.back`);
    expect(fs.readFileSync(`${file}.back`, "utf8")).toBe("dump");
    expect((await s3Stream(cfg(), "app/x.dump"))?.size).toBe(4);
    await s3Delete(cfg(), "app/x.dump");
    await s3Delete(cfg(), "app/x.dump");
    expect(await s3Stream(cfg(), "app/x.dump")).toBeNull();
    await expect(s3Download(cfg(), "app/x.dump", `${file}.gone`)).rejects.toThrow("not found");
    expect(fs.existsSync(`${file}.gone`)).toBe(false);
  });
  it("checks a storage by writing to it, and says what is wrong", async () => {
    expect(await remoteTest(cfg())).toBeNull();
    expect([...files.keys()].some((f) => f.includes("write-test"))).toBe(false);
    await expect(remoteTest({ ...cfg(), secretAccessKey: "no" })).rejects.toThrow("password is wrong");
    await expect(remoteTest({ ...cfg(), bucket: "full" })).rejects.toThrow("the storage is full");
    await expect(remoteTest({ ...cfg(), publicOnly: true })).rejects.toThrow("private network");
  });
});

it("asks for the password again when a storage moves to another address or kind", () => {
  const dav = { kind: "webdav" as const, endpoint: "https://a.example.com" };
  expect(leaksStoredSecret(dav, dav)).toBe(false);
  expect(leaksStoredSecret(dav, { ...dav, endpoint: "https://b.example.com" })).toBe(true);
  expect(leaksStoredSecret({ ...dav, kind: "s3" }, dav)).toBe(true);
  // S3 sends a signature, never the secret.
  expect(leaksStoredSecret({ kind: "s3", endpoint: "https://a" }, { kind: "s3", endpoint: "https://b" })).toBe(false);
});
