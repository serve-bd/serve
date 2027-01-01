import YAML from "yaml";

/**
 * Storage of one compose service, read from and written back to the compose file. The file stays
 * the source of truth: the storage page only edits `volumes` and `configs` of a service, keeping
 * comments and everything else as written.
 */
export type ComposeMount =
  /** A named volume of the stack (`data:/var/lib/app`). */
  | { kind: "volume"; source: string; target: string; readOnly?: boolean }
  /** A path on the server (`/srv/media:/media`, `./conf:/etc/app`). */
  | {
      kind: "bind";
      source: string;
      target: string;
      readOnly?: boolean;
      /** "file": an existing file; written so Docker does not create a directory in its place. */
      hostType?: "file" | "directory";
    }
  /** A file whose content lives in the compose file (top-level `configs` with `content`); always read-only. */
  | { kind: "file"; name: string; target: string; content: string }
  /** Anything else (tmpfs, anonymous volumes, interpolated paths, configs from files): kept as written. */
  | { kind: "other"; from: "volumes" | "configs"; index: number; target: string; label: string };

type ServiceMounts = { service: string; mounts: ComposeMount[] };
const unescapeDollars = (s: string) => s.replace(/\$\$/g, "$");

function parse(content: string) {
  const doc = YAML.parseDocument(content, { merge: true });
  if (doc.errors.length) throw new Error(doc.errors[0].message);
  return doc;
}

// The colons between the fields of `source:target:mode`, not the ones inside ${VAR:-default}.
const splitShort = (raw: string) => raw.split(/:(?![^{}]*\})/);

function shortVolume(raw: string, index: number): ComposeMount {
  const parts = splitShort(raw);
  // Windows drive letters are not a concern on Linux servers; a single part is an anonymous volume.
  if (parts.length === 1) return { kind: "other", from: "volumes", index, target: parts[0], label: "Anonymous volume" };
  const [source, target, mode] = parts;
  const modes = (mode ?? "").split(",").filter(Boolean);
  const readOnly = modes.includes("ro") || undefined;
  if (source.includes("$")) return { kind: "other", from: "volumes", index, target, label: `Path from a variable (${source})` };
  // Options the page cannot edit (SELinux z, nocopy, ...): kept as written rather than dropped.
  if (modes.some((m) => m !== "ro" && m !== "rw")) return { kind: "other", from: "volumes", index, target, label: `${source} with options (${mode})` };
  if (/^[/.~]/.test(source)) return { kind: "bind", source, target, readOnly };
  return { kind: "volume", source, target, readOnly };
}

function longVolume(v: Record<string, unknown>, index: number): ComposeMount {
  const target = String(v.target ?? "");
  const source = typeof v.source === "string" ? v.source : "";
  const readOnly = v.read_only === true || undefined;
  // `bind: { create_host_path: false }` is how the page writes a server file.
  const bind = v.bind as Record<string, unknown> | undefined;
  const fileBind = !!bind && Object.keys(bind).length === 1 && bind.create_host_path === false;
  const extra = Object.keys(v).some((k) => !["type", "source", "target", "read_only"].includes(k) && !(k === "bind" && fileBind));
  if (!extra && !source.includes("$")) {
    if (v.type === "volume" && source && !bind) return { kind: "volume", source, target, readOnly };
    if (v.type === "bind" && source) return fileBind ? { kind: "bind", source, target, readOnly, hostType: "file" } : { kind: "bind", source, target, readOnly };
  }
  return { kind: "other", from: "volumes", index, target, label: v.type === "tmpfs" ? "Temporary (tmpfs)" : `${String(v.type ?? "mount")} mount` };
}

/** The storage of every service in a compose file. */
export function readComposeMounts(content: string): ServiceMounts[] {
  const data = parse(content).toJS() as {
    services?: Record<string, { volumes?: unknown[]; configs?: unknown[] } | null>;
    configs?: Record<string, { content?: unknown; file?: unknown } | null>;
  } | null;
  const configs = data?.configs ?? {};
  return Object.entries(data?.services ?? {}).map(([service, svc]) => {
    const mounts: ComposeMount[] = [];
    (Array.isArray(svc?.volumes) ? svc.volumes : []).forEach((v, i) => {
      if (typeof v === "string") mounts.push(shortVolume(v, i));
      else if (v && typeof v === "object") mounts.push(longVolume(v as Record<string, unknown>, i));
    });
    (Array.isArray(svc?.configs) ? svc.configs : []).forEach((c, i) => {
      const ref = typeof c === "string" ? { source: c } : ((c ?? {}) as { source?: string; target?: string; uid?: unknown; gid?: unknown; mode?: unknown });
      const name = String(ref.source ?? "");
      const target = ref.target ?? `/${name}`;
      const def = configs[name];
      const plain = typeof c === "string" || Object.keys(ref).every((k) => k === "source" || k === "target");
      if (plain && def && typeof def.content === "string") mounts.push({ kind: "file", name, target, content: unescapeDollars(def.content) });
      else mounts.push({ kind: "other", from: "configs", index: i, target, label: def?.file ? `Config file (${String(def.file)})` : "Config" });
    });
    return { service, mounts };
  });
}
