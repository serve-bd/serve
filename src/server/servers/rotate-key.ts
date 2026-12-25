import { and, eq, inArray, sql as dsql } from "drizzle-orm";
import { decrypt } from "@/server/crypto";
import { db, schema } from "@/server/db";
import type { KeyRotation } from "@/server/db/schema";
import { addKeyScript, removeKeyScript } from "./authorized-keys";
import { getServer, sshTargetFor, type ServerRow } from "./context";
import { ed25519Pair } from "./keys";
import { isPqKey } from "./pq-key";
import { closeConnection, connect, sh, sshExec, type SshTarget } from "./ssh";

/*
 * Replacing an SSH key on every server that uses it. The new key is its own row; a server moves to
 * it only after a login with the new key alone worked, so a server that is offline or refuses the
 * new key simply stays on the old one. The old key leaves the servers last, once no server entry
 * that signs in to the same account needs it. What is left to do stays in the new key's `rotation`,
 * so a run that was cut off or failed on some servers can be run again.
 */

type KeyRow = typeof schema.privateKey.$inferSelect;

const run = async (t: SshTarget, script: string) => {
  const res = await sshExec(t, `sh -c ${sh(script)}`, { timeoutMs: 30_000 });
  if (res.code !== 0) throw new Error(`Could not change ~/.ssh/authorized_keys: ${res.stderr.trim().split("\n").pop() || `exit code ${res.code}`}`);
};

/** Whether the server lets this key in, on a connection of its own. Throws when it cannot be reached. */
async function accepts(t: SshTarget, privateKey: string) {
  const probe = { ...t, id: `${t.id}:key-check`, privateKey };
  try {
    await connect(probe);
    return true;
  } catch (e) {
    if (/^SSH rejected the key/.test((e as Error).message)) return false;
    throw e;
  } finally {
    closeConnection(probe.id);
  }
}

/** Puts the new key on one server and moves the server to it. */
async function switchServer(row: ServerRow, from: KeyRow, to: KeyRow) {
  if (!row.hostKey) throw new Error("Its setup is not finished, so Serve cannot sign in yet.");
  const target = await sshTargetFor(row);
  await run(target, addKeyScript(from.publicKey, to.publicKey));
  if (!(await accepts(target, decrypt(to.privateKey)))) {
    await run(target, removeKeyScript(to.publicKey)).catch(() => {});
    if (isPqKey(to.publicKey)) throw new Error("The server refused the new key. A quantum-safe key needs OpenSSH 10.6 or newer on the server.");
    throw new Error("The server refused the new key. It may read its allowed keys from another place than ~/.ssh/authorized_keys.");
  }
  await db
    .update(schema.server)
    .set({ privateKeyId: to.id })
    .where(and(eq(schema.server.id, row.id), eq(schema.server.privateKeyId, from.id)));
  // Work that runs on the server now goes on with the new key (see getServer), builds too.
  await (await getServer(row.id)).cliEnv();
}

/** Takes the old key off a server that uses the new one, and checks that it no longer opens it. */
async function retireKey(row: ServerRow, fromPublicKey: string, from: KeyRow | undefined, to: KeyRow) {
  const target = await sshTargetFor(row);
  await run(target, removeKeyScript(fromPublicKey, to.publicKey));
  if (!from || !(await accepts(target, decrypt(from.privateKey)))) return;
  // A server that lets any key in (Tailscale SSH) decides by other means.
  if (await accepts(target, ed25519Pair().private)) return;
  throw new Error("Uses the new key, but still lets the old one in. Remove the old key on the server: it is allowed in another place than ~/.ssh/authorized_keys.");
}

const account = (s: ServerRow) => `${s.username}@${s.host}:${s.port}`;

/** The job: moves every server of the old key to `keyId`, then retires the old key. */
export async function rotateKey(keyId: string) {
  const [to] = await db.select().from(schema.privateKey).where(eq(schema.privateKey.id, keyId));
  const rotation = to?.rotation;
  if (!rotation) return;
  const [from] = await db.select().from(schema.privateKey).where(eq(schema.privateKey.id, rotation.fromId));
  const onOld = () => db.select().from(schema.server).where(eq(schema.server.privateKeyId, rotation.fromId));
  const save = (r: KeyRotation | null) => db.update(schema.privateKey).set({ rotation: r }).where(eq(schema.privateKey.id, keyId));

  const waiting = from ? await onOld() : [];
  // Saved before anything changes: a run that is cut off still knows where the old key is.
  const cleanup = new Set([...rotation.cleanup, ...(rotation.removeOld ? waiting.map((s) => s.id) : [])]);
  await save({ ...rotation, cleanup: [...cleanup], failed: [] });
  const failed: KeyRotation["failed"] = [];
  const attempt = (rows: ServerRow[], fn: (row: ServerRow) => Promise<void>) =>
    Promise.all(rows.map((row) => fn(row).catch((e: Error) => void failed.push({ serverId: row.id, name: row.name, error: e.message }))));

  if (from) await attempt(waiting, (row) => switchServer(row, from, to));

  if (cleanup.size) {
    const rows = await db
      .select()
      .from(schema.server)
      .where(inArray(schema.server.id, [...cleanup]));
    // Deleted meanwhile, or given another key by hand: not ours to change.
    for (const id of [...cleanup]) if (!rows.some((r) => r.id === id && (r.privateKeyId === keyId || r.privateKeyId === rotation.fromId))) cleanup.delete(id);
    const stillOld = new Map((await onOld()).map((s) => [account(s), s.name]));
    await attempt(
      rows.filter((r) => r.privateKeyId === keyId),
      async (row) => {
        const other = stillOld.get(account(row));
        if (other) throw new Error(`Uses the new key. The old one stays until ${other}, the same machine, has moved too.`);
        await retireKey(row, rotation.fromPublicKey, from, to);
        cleanup.delete(row.id);
      },
    );
  }

  if (failed.length) return void (await save({ ...rotation, cleanup: [...cleanup], failed: failed.sort((a, b) => a.name.localeCompare(b.name)) }));
  await save(null);
  // Kept when a server was given the old key meanwhile, or when the user wants it to stay valid.
  if (from && rotation.removeOld && !(await onOld()).length) await db.delete(schema.privateKey).where(eq(schema.privateKey.id, from.id));
}

/** The job could not run to its end (Serve restarted, or it took too long). */
export async function failRotation(keyId: string, error: string) {
  const [key] = await db.select({ rotation: schema.privateKey.rotation }).from(schema.privateKey).where(eq(schema.privateKey.id, keyId));
  if (key?.rotation)
    await db
      .update(schema.privateKey)
      .set({ rotation: { ...key.rotation, error } })
      .where(eq(schema.privateKey.id, keyId));
}

/** New keys whose replacement is waiting or running now. */
export async function rotatingKeys(): Promise<Set<string>> {
  const rows = await db
    .select({ id: dsql<string>`${schema.job.payload}->>'keyId'` })
    .from(schema.job)
    .where(and(eq(schema.job.type, "ssh-key.rotate"), inArray(schema.job.status, ["pending", "running"])));
  return new Set(rows.map((r) => r.id));
}
