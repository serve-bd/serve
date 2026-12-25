import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { addKeyScript, removeKeyScript } from "@/server/servers/authorized-keys";

const OLD = "ssh-ed25519 AAAAold+/key old comment";
const NEW = "ssh-ed25519 AAAAnew+/key new";
const MINE = "ssh-rsa AAAAmine me@laptop";

describe("SSH key replacement on a server", () => {
  let home: string;
  let file: string;
  beforeEach(() => {
    home = fs.mkdtempSync(path.join(os.tmpdir(), "serve-keys-"));
    fs.mkdirSync(path.join(home, ".ssh"));
    file = path.join(home, ".ssh/authorized_keys");
  });
  afterEach(() => fs.rmSync(home, { recursive: true }));
  const run = (script: string) => execFileSync("sh", ["-c", script], { env: { ...process.env, HOME: home } });

  it("adds the new key once, with the old key's restrictions, after a file without a last line break", () => {
    fs.writeFileSync(file, `${MINE}\nfrom="10.0.0.1",no-pty ${OLD}`);
    run(addKeyScript(OLD, NEW));
    run(addKeyScript(OLD, NEW));
    expect(fs.readFileSync(file, "utf8")).toBe(`${MINE}\nfrom="10.0.0.1",no-pty ${OLD}\nfrom="10.0.0.1",no-pty ${NEW}\n`);
  });
  it("takes only the old key out and keeps the file's mode, through a link too", () => {
    const real = path.join(home, "keys");
    fs.writeFileSync(real, `# note\n${MINE}\n${OLD}\n${NEW}\n`, { mode: 0o600 });
    fs.symlinkSync(real, file);
    run(removeKeyScript(OLD, NEW));
    expect(fs.readFileSync(real, "utf8")).toBe(`# note\n${MINE}\n${NEW}\n`);
    expect(fs.lstatSync(file).isSymbolicLink()).toBe(true);
    expect(fs.statSync(real).mode & 0o777).toBe(0o600);
    expect(fs.readdirSync(home).sort()).toEqual([".ssh", "keys"]);
  });
  it("never removes the old key when the new one is not there", () => {
    fs.writeFileSync(file, `${OLD}\n`);
    expect(spawnSync("sh", ["-c", removeKeyScript(OLD, NEW)], { env: { ...process.env, HOME: home } }).status).not.toBe(0);
    expect(fs.readFileSync(file, "utf8")).toBe(`${OLD}\n`);
  });
});
