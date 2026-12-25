"use client";

import { AlertTriangle } from "lucide-react";
import { Checkbox } from "@/components/ui/checkbox";
import { ADMIN_GRANT_INFO, isTokenGrant, TOKEN_PRESETS, type TokenGrant } from "@/lib/api-scopes";
import { PERMISSION_GROUPS, PERMISSION_INFO, type Permission } from "@/lib/permissions";
import { cn } from "@/lib/utils";

/** Permissions that read secrets or change who has access: a token with one gets a warning. */
export const SENSITIVE: Permission[] = ["variables.view-secrets", "console.access", "members.manage", "integrations.manage"];

/** What a token may do and where: its permissions (presets or one by one) and its projects. */
export function TokenAccess({
  allowed,
  grants,
  onGrants: setGrants,
  projects,
  limitedToProjects,
  restrict,
  onRestrict: setRestrict,
  projectIds,
  onProjectIds: setProjectIds,
}: {
  /** What the member's role allows: a token never has more. */
  allowed: TokenGrant[];
  grants: TokenGrant[];
  onGrants: (grants: TokenGrant[]) => void;
  projects: { id: string; name: string }[];
  /** The member only reaches some projects, so the token is limited to some too. */
  limitedToProjects: boolean;
  restrict: boolean;
  onRestrict: (restrict: boolean) => void;
  projectIds: string[];
  onProjectIds: (update: (ids: string[]) => string[]) => void;
}) {
  const preset = TOKEN_PRESETS.find((p) => p.grants.length === grants.length && p.grants.every((g) => grants.includes(g)))?.id ?? null;
  return (
    <>
      <div className="flex flex-col gap-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-sm font-medium text-fg">Permissions</span>
          <div className="flex flex-wrap gap-1">
            {TOKEN_PRESETS.filter((p) => p.grants.every((g) => allowed.includes(g))).map((p) => (
              <button
                key={p.id}
                type="button"
                onClick={() => setGrants(p.grants)}
                className={cn(
                  "rounded-full border px-2.5 py-0.5 text-xs transition-colors",
                  preset === p.id ? "border-primary bg-primary-soft/60 text-fg" : "border-line text-muted-foreground hover:bg-hover hover:text-fg",
                )}
              >
                {p.label}
              </button>
            ))}
          </div>
        </div>
        <PermissionList allowed={allowed} grants={grants} onGrants={setGrants} />
      </div>

      <div className="flex flex-col gap-2">
        <span className="text-sm font-medium text-fg">Projects</span>
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          {[
            { value: false, title: "All projects", description: "Including projects created later." },
            { value: true, title: "Selected projects", description: "Other projects return 404." },
          ].map((o) => (
            <button
              key={String(o.value)}
              type="button"
              disabled={limitedToProjects && !o.value}
              title={limitedToProjects && !o.value ? "Your access is limited to some projects." : undefined}
              onClick={() => setRestrict(o.value)}
              className={cn(
                "flex flex-col gap-0.5 rounded-xl border px-3.5 py-2.5 text-left transition-colors disabled:cursor-not-allowed disabled:opacity-50",
                restrict === o.value ? "border-primary bg-primary-soft/50 ring-1 ring-primary" : "border-line hover:bg-hover",
              )}
            >
              <span className="text-sm font-medium text-fg">{o.title}</span>
              <span className="text-xs text-muted-foreground">{o.description}</span>
            </button>
          ))}
        </div>
        {restrict && <ProjectPicker projects={projects} projectIds={projectIds} onProjectIds={setProjectIds} />}
      </div>
    </>
  );
}

/** Each permission with its description, as checkboxes; ones the role does not allow are off. */
export function PermissionList({
  allowed,
  grants,
  onGrants: setGrants,
  who = "This token",
}: {
  allowed: TokenGrant[];
  grants: TokenGrant[];
  onGrants: (grants: TokenGrant[]) => void;
  /** Named in the warning about sensitive permissions. */
  who?: string;
}) {
  const admin = grants.includes("admin");
  const toggle = (g: TokenGrant, on: boolean) => setGrants(on ? [...grants, g] : grants.filter((x) => x !== g));
  const reads = admin || grants.some((g) => SENSITIVE.includes(g as Permission));
  return (
    <>
      <div className="scrollbar-thin max-h-[340px] divide-y divide-line overflow-y-auto rounded-xl border border-line">
        {allowed.includes("admin") && (
          <label className="flex cursor-pointer items-start gap-3 px-3.5 py-3 transition-colors hover:bg-hover">
            <Checkbox checked={admin} onCheckedChange={(on) => setGrants(on ? ["admin"] : [])} className="mt-0.5" />
            <span className="flex min-w-0 flex-col gap-0.5">
              <span className="text-sm font-medium text-fg">{ADMIN_GRANT_INFO.label}</span>
              <span className="text-xs leading-snug text-muted-foreground">{ADMIN_GRANT_INFO.description}</span>
            </span>
          </label>
        )}
        {PERMISSION_GROUPS.map((group) => (
          <div key={group.title} className="flex flex-col py-1.5">
            <span className="px-3.5 pt-1.5 pb-1 text-xs font-medium text-faint">{group.title}</span>
            {group.permissions.filter(isTokenGrant).map((p) => {
              const denied = !allowed.includes(p);
              const checked = admin || (!denied && grants.includes(p));
              return (
                <label
                  key={p}
                  className={cn("flex cursor-pointer items-start gap-3 px-3.5 py-2 transition-colors hover:bg-hover", (denied || admin) && "cursor-default hover:bg-transparent")}
                >
                  <Checkbox checked={checked} disabled={denied || admin} onCheckedChange={(on) => toggle(p, on)} className="mt-0.5" />
                  <span className="flex min-w-0 flex-col gap-0.5">
                    <span className="flex items-center gap-2 text-sm font-medium text-fg">
                      {PERMISSION_INFO[p].label}
                      {denied && <span className="text-xs font-normal text-faint">Your role does not allow it</span>}
                    </span>
                    <span className="text-xs leading-snug text-muted-foreground">{PERMISSION_INFO[p].description}</span>
                  </span>
                </label>
              );
            })}
          </div>
        ))}
      </div>
      {reads && (
        <p className="flex items-start gap-2 text-xs text-warn">
          <AlertTriangle className="mt-0.5 size-3.5 flex-none" /> {who} can read secrets or change who has access. Keep it out of logs and public repositories.
        </p>
      )}
    </>
  );
}

/** Projects to pick, as checkboxes. */
export function ProjectPicker({
  projects,
  projectIds,
  onProjectIds: setProjectIds,
}: {
  projects: { id: string; name: string }[];
  projectIds: string[];
  onProjectIds: (update: (ids: string[]) => string[]) => void;
}) {
  return (
    <div className="scrollbar-thin flex max-h-44 flex-col overflow-y-auto rounded-xl border border-line p-1">
      {projects.length === 0 && <p className="px-2.5 py-2 text-sm text-muted-foreground">No projects yet.</p>}
      {projects.map((p) => (
        <label key={p.id} className="flex cursor-pointer items-center gap-2.5 rounded-lg px-2.5 py-2 text-sm text-fg-2 hover:bg-hover">
          <Checkbox checked={projectIds.includes(p.id)} onCheckedChange={(on) => setProjectIds((all) => (on ? [...all, p.id] : all.filter((x) => x !== p.id)))} />
          <span className="truncate">{p.name}</span>
        </label>
      ))}
    </div>
  );
}
