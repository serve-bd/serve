/** Linux capabilities that can be added (without the CAP_ prefix). */
export const CAPABILITIES = [
  "NET_ADMIN",
  "NET_RAW",
  "NET_BIND_SERVICE",
  "SYS_ADMIN",
  "SYS_PTRACE",
  "SYS_TIME",
  "SYS_NICE",
  "SYS_RESOURCE",
  "IPC_LOCK",
  "MKNOD",
  "AUDIT_WRITE",
] as const;

/**
 * Capabilities that can be dropped: Docker's defaults, or ALL of them. Dropping only takes rights
 * away, so any member may do it.
 */
export const DROP_CAPABILITIES = [
  "ALL",
  "AUDIT_WRITE",
  "CHOWN",
  "DAC_OVERRIDE",
  "FOWNER",
  "FSETID",
  "KILL",
  "MKNOD",
  "NET_BIND_SERVICE",
  "NET_RAW",
  "SETFCAP",
  "SETGID",
  "SETPCAP",
  "SETUID",
  "SYS_CHROOT",
] as const;

/** Resource limits Docker can set per container (`--ulimit`). */
export const ULIMIT_NAMES = ["core", "cpu", "data", "fsize", "locks", "memlock", "msgqueue", "nice", "nofile", "nproc", "rss", "rtprio", "rttime", "sigpending", "stack"] as const;

export const PLATFORMS = ["linux/amd64", "linux/arm64", "linux/arm/v7"] as const;

/** Splits a command line into arguments like a shell does: spaces separate, quotes group, \ escapes. */
export function splitArgs(line: string): string[] {
  const out: string[] = [];
  let cur = "";
  let quote: '"' | "'" | null = null;
  let has = false;
  for (let i = 0; i < line.length; i++) {
    const c = line[i];
    if (quote === "'") {
      if (c === "'") quote = null;
      else cur += c;
    } else if (c === "\\" && i + 1 < line.length && (quote === null || /["\\$`]/.test(line[i + 1]))) {
      cur += line[++i];
      has = true;
    } else if (quote === '"') {
      if (c === '"') quote = null;
      else cur += c;
    } else if (c === '"' || c === "'") {
      quote = c;
      has = true;
    } else if (/\s/.test(c)) {
      if (has || cur) out.push(cur);
      cur = "";
      has = false;
    } else cur += c;
  }
  if (quote) throw new Error("A quote is not closed.");
  if (has || cur) out.push(cur);
  return out;
}

/** Arguments as one line that splitArgs reads back the same. */
export function joinArgs(args: string[]): string {
  return args.map((a) => (/^[\w@%+=:,./-]+$/.test(a) ? a : `'${a.replace(/'/g, `'\\''`)}'`)).join(" ");
}
