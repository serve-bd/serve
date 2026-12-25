/** Known security holes in the images a service runs, as Grype reports them (see server/images/scan.ts). */

export const SEVERITIES = ["critical", "high", "medium", "low", "unknown"] as const;
export type ScanSeverity = (typeof SEVERITIES)[number];

export type Finding = {
  id: string;
  severity: ScanSeverity;
  package: string;
  version: string;
  /** Where the package comes from: apk, deb, npm, go-module, ... */
  type: string;
  /** Versions without the hole; empty when none is out. */
  fixedIn: string[];
  url: string | null;
};

const severityOf = (v: unknown): ScanSeverity => {
  const s = String(v).toLowerCase();
  // Grype's "negligible" is what distributions call a hole not worth fixing.
  return s === "negligible" ? "low" : (SEVERITIES as readonly string[]).includes(s) ? (s as ScanSeverity) : "unknown";
};

/** Critical or high, with a version out that fixes it: the ones worth a message. */
export const isSerious = (f: Finding) => f.fixedIn.length > 0 && (f.severity === "critical" || f.severity === "high");

/** Reads the scanner's lines (one JSON object each): worst first, fixable first, each hole of a package once. */
export function parseFindings(output: string): Finding[] {
  const found = new Map<string, Finding>();
  for (const line of output.split("\n")) {
    if (!line.trim()) continue;
    const m = JSON.parse(line) as Record<string, unknown>;
    const url = String(m.url ?? "");
    const f: Finding = {
      id: String(m.id),
      severity: severityOf(m.sev),
      package: String(m.pkg),
      version: String(m.ver),
      type: String(m.type),
      fixedIn: m.state === "fixed" && Array.isArray(m.fix) ? m.fix.map(String).filter(Boolean) : [],
      // The address comes from a downloaded list: only web links become links.
      url: /^https?:\/\//.test(url) ? url : null,
    };
    found.set(`${f.id}|${f.package}|${f.version}`, f);
  }
  const rank = (f: Finding) => SEVERITIES.indexOf(f.severity) * 2 + (f.fixedIn.length ? 0 : 1);
  return [...found.values()].sort((a, b) => rank(a) - rank(b) || a.package.localeCompare(b.package) || a.id.localeCompare(b.id));
}

/** `fixable`: any severity; `urgent`: critical ones. Both only with a version out that fixes them. */
export type ScanCounts = Record<ScanSeverity, number> & { fixable: number; urgent: number };

export function countFindings(findings: Finding[]): ScanCounts {
  const counts = { critical: 0, high: 0, medium: 0, low: 0, unknown: 0, fixable: 0, urgent: 0 };
  for (const f of findings) {
    counts[f.severity]++;
    if (!f.fixedIn.length) continue;
    counts.fixable++;
    if (f.severity === "critical") counts.urgent++;
  }
  return counts;
}

/** Serious holes that were not there at the previous look (all of them the first time), by hole and package. */
export function newSerious(before: Finding[] | null, now: Finding[]) {
  const known = new Set((before ?? []).filter(isSerious).map((f) => `${f.id}|${f.package}`));
  return now.filter((f) => isSerious(f) && !known.has(`${f.id}|${f.package}`));
}

export type PackageFindings = Pick<Finding, "package" | "version" | "type" | "severity"> & {
  /** The version that fixes the most holes: the highest one named. Null when none is out. */
  fixedIn: string | null;
  holes: Finding[];
};

/** One entry per package, worst first: a package is what gets updated, however many holes it has. */
export function byPackage(findings: Finding[]): PackageFindings[] {
  const groups = Map.groupBy(findings, (f) => `${f.package}|${f.version}|${f.type}`);
  // The findings come worst first, so a group's first one is its worst, and the groups keep that order.
  return [...groups.values()].map((holes) => ({
    package: holes[0].package,
    version: holes[0].version,
    type: holes[0].type,
    severity: holes[0].severity,
    fixedIn:
      holes
        .flatMap((h) => h.fixedIn)
        .sort((a, b) => a.localeCompare(b, undefined, { numeric: true }))
        .at(-1) ?? null,
    holes,
  }));
}

/**
 * What the user can do about the holes in an image: "update" when the registry has a newer build,
 * "wait" when it runs the newest one (its maker has to rebuild it), "rebuild" for images built
 * from the user's own files.
 */
export function remedy(
  service: { type: string; fromImage: boolean; check: { images: { composeService: string | null; newerBuild: boolean }[] } | null },
  composeService: string | null,
): "update" | "wait" | "rebuild" {
  const checked = service.check?.images.find((i) => i.composeService === composeService);
  if (checked) return checked.newerBuild ? "update" : "wait";
  return service.type === "database" || service.fromImage ? "wait" : "rebuild";
}
