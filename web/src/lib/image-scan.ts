/** Known security holes in the images a service runs, as Grype reports them (see src/server/src/images/scan.rs). */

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

/** `fixable`: any severity; `urgent`: critical ones. Both only with a version out that fixes them. */
export type ScanCounts = Record<ScanSeverity, number> & { fixable: number; urgent: number };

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
