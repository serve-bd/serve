"use client";

import * as React from "react";
import Link from "next/link";
import { CheckCircle2 } from "lucide-react";
import { Logo } from "@/components/brand";
import { Button } from "@/components/ui/button";
import { Select } from "@/components/ui/select";
import { PermissionList, ProjectPicker } from "@/components/token-access";
import { EXPIRY_OPTIONS, TOKEN_PRESETS, type TokenGrant } from "@/lib/api-scopes";
import { approveOAuth, denyOAuth } from "@/server/actions/oauth";
import { cn } from "@/lib/utils";

type Organization = { id: string; name: string; allowed: TokenGrant[]; limitedToProjects: boolean; projects: { id: string; name: string }[] };

/** Each preset in plain words: what the app can do with it. */
const PRESET_TEXT: Record<string, string> = {
  read: "See projects, services and logs.",
  deploy: "Read only, plus deploy, restart, start and stop.",
  manage: "Deploy, plus create services and change variables and domains.",
  admin: "Everything your role allows, members and settings included.",
};

const presetsFor = (allowed: TokenGrant[]) => TOKEN_PRESETS.filter((p) => p.grants.every((g) => allowed.includes(g)));
/** Deploy when the role allows it, else the most it allows. */
const startingPreset = (allowed: TokenGrant[]) => {
  const list = presetsFor(allowed);
  return list.find((p) => p.id === "deploy")?.id ?? list.at(-1)?.id ?? "custom";
};

/** A letter in a color of its own, for apps that bring no logo. */
function AppMark({ name }: { name: string }) {
  const hues = [18, 200, 145, 265, 330, 45];
  const hue = hues[[...name].reduce((sum, c) => sum + c.charCodeAt(0), 0) % hues.length];
  return (
    <span className="flex size-11 items-center justify-center rounded-xl text-[18px] font-semibold text-white" style={{ background: `hsl(${hue} 62% 58%)` }}>
      {name.trim()[0]?.toUpperCase() ?? "?"}
    </span>
  );
}

export function OAuthApproval({
  appName,
  email,
  returnTo,
  request,
  organizations,
  defaultOrganization,
  apiEnabled,
}: {
  appName: string;
  email: string;
  /** The return address without its query, as shown. */
  returnTo: string;
  request: { clientId: string; redirectUri: string; state: string | null; codeChallenge: string };
  organizations: Organization[];
  defaultOrganization: string | null;
  apiEnabled: boolean;
}) {
  const [organizationId, setOrganizationId] = React.useState(defaultOrganization);
  const org = organizations.find((o) => o.id === organizationId) ?? null;
  const allowed = org?.allowed ?? [];
  const presets = presetsFor(allowed);
  const [choice, setChoice] = React.useState(() => startingPreset(allowed));
  const [custom, setCustom] = React.useState<TokenGrant[]>([]);
  const [switching, setSwitching] = React.useState(false);
  const [restrict, setRestrict] = React.useState(!!org?.limitedToProjects);
  const [projectIds, setProjectIds] = React.useState<string[]>([]);
  const [expiry, setExpiry] = React.useState("90");
  const [pending, setPending] = React.useState<"allow" | "deny" | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [leaving, setLeaving] = React.useState(false);
  const grants = choice === "custom" ? custom : (presets.find((p) => p.id === choice)?.grants ?? []);

  const pickOrganization = (id: string) => {
    const next = organizations.find((o) => o.id === id);
    setOrganizationId(id);
    setChoice(startingPreset(next?.allowed ?? []));
    setRestrict(!!next?.limitedToProjects);
    setProjectIds([]);
    setSwitching(false);
  };
  const customize = () => {
    setCustom(grants);
    setChoice("custom");
  };

  const answer = async (kind: "allow" | "deny") => {
    setPending(kind);
    setError(null);
    const res =
      kind === "allow"
        ? await approveOAuth({
            ...request,
            organizationId: organizationId ?? "",
            scopes: grants,
            projectIds: restrict ? projectIds : null,
            tokenDays: expiry === "never" ? null : Number(expiry),
          })
        : await denyOAuth({ clientId: request.clientId, redirectUri: request.redirectUri, state: request.state });
    if (!res.ok) {
      setPending(null);
      return setError(res.error);
    }
    setLeaving(true);
    window.location.href = res.data.redirect;
  };

  return (
    <div className="overflow-hidden rounded-[18px] border border-line bg-surface shadow-sm">
      <div className="flex flex-col items-center gap-1.5 px-6 pt-6 pb-5 text-center">
        <div className="mb-3 flex items-center gap-2.5">
          <AppMark name={appName} />
          <span className="flex gap-1" aria-hidden>
            <span className="size-1 rounded-full bg-faint" />
            <span className="size-1 rounded-full bg-faint" />
            <span className="size-1 rounded-full bg-faint" />
          </span>
          <Logo withText={false} markClassName="size-11" logoClassName="h-11" />
        </div>
        <h1 className="font-display text-[21px] font-semibold tracking-tight text-fg">Allow {appName} to use Serve?</h1>
        <p className="text-[13px] text-muted">
          Signed in as <span className="text-fg-2">{email}</span>
          {org && (
            <>
              {" "}
              in <span className="text-fg-2">{org.name}</span>
            </>
          )}
          {organizations.length > 1 && !switching && (
            <>
              {" · "}
              <button type="button" className="text-accent hover:underline" onClick={() => setSwitching(true)}>
                Switch
              </button>
            </>
          )}
        </p>
        {switching && (
          <div className="mt-2 w-full max-w-60">
            <Select value={organizationId} onValueChange={pickOrganization} options={organizations.map((o) => ({ value: o.id, label: o.name }))} />
          </div>
        )}
      </div>

      <div className="border-t border-line px-6 py-5">
        {leaving ? (
          <p className="flex items-start gap-2.5 text-[13px] leading-relaxed text-muted">
            <CheckCircle2 className="mt-0.5 size-4 flex-none text-ok" /> Going back to {appName}. You can close this tab once it has connected.
          </p>
        ) : !org ? (
          <p className="text-[13px] text-bad">You are not a member of any organization, so {appName} would have nothing to work on.</p>
        ) : (
          <div className="flex flex-col gap-5">
            <div className="flex flex-col gap-2">
              <div className="flex items-baseline justify-between">
                <span className="text-[12.5px] font-semibold text-fg-2">What {appName} can do</span>
                {choice === "custom" ? (
                  presets.length > 0 && (
                    <button type="button" className="text-[12.5px] font-medium text-accent hover:underline" onClick={() => setChoice(startingPreset(allowed))}>
                      Use a preset
                    </button>
                  )
                ) : (
                  <button type="button" className="text-[12.5px] font-medium text-accent hover:underline" onClick={customize}>
                    Customize
                  </button>
                )}
              </div>
              {choice === "custom" ? (
                <PermissionList allowed={allowed} grants={custom} onGrants={setCustom} who={appName} />
              ) : (
                <div role="radiogroup" className="flex flex-col gap-2">
                  {presets.map((p) => {
                    const on = choice === p.id;
                    return (
                      <button
                        key={p.id}
                        type="button"
                        role="radio"
                        aria-checked={on}
                        onClick={() => setChoice(p.id)}
                        className={cn(
                          "flex items-start gap-3 rounded-xl border px-3.5 py-3 text-left transition-colors",
                          on ? "border-accent bg-accent-soft" : "border-line hover:bg-hover",
                        )}
                      >
                        <span className={cn("mt-0.5 size-4 flex-none rounded-full border-[1.5px] border-faint", on && "border-[5px] border-accent")} />
                        <span className="flex min-w-0 flex-col gap-0.5">
                          <span className="text-[13.5px] font-medium text-fg">{p.label}</span>
                          <span className="text-[12.5px] leading-snug text-muted">{PRESET_TEXT[p.id]}</span>
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              <label className="flex flex-col gap-2">
                <span className="text-[12.5px] font-semibold text-fg-2">Projects</span>
                <Select
                  value={restrict ? "some" : "all"}
                  onValueChange={(v) => setRestrict(v === "some")}
                  options={[...(org.limitedToProjects ? [] : [{ value: "all", label: "All projects" }]), { value: "some", label: "Choose projects…" }]}
                />
              </label>
              <label className="flex flex-col gap-2">
                <span className="text-[12.5px] font-semibold text-fg-2">Access ends</span>
                <Select
                  value={expiry}
                  onValueChange={setExpiry}
                  options={EXPIRY_OPTIONS.map((o) => ({ value: o.value, label: o.value === "never" ? "Never" : `In ${o.label}` }))}
                />
              </label>
            </div>
            {restrict && <ProjectPicker projects={org.projects} projectIds={projectIds} onProjectIds={setProjectIds} />}

            {!apiEnabled && (
              <p className="rounded-lg border border-bad/20 bg-bad-soft px-3 py-2 text-[13px] text-bad">
                The API is turned off, so {appName} cannot do anything yet. An admin of this Serve instance can turn it on in Settings → Security.
              </p>
            )}
            {error && (
              <p role="alert" className="rounded-lg border border-bad/20 bg-bad-soft px-3 py-2 text-[13px] text-bad">
                {error}
              </p>
            )}

            <div className="grid grid-cols-2 gap-2.5">
              <Button variant="secondary" size="lg" className="w-full" loading={pending === "deny"} disabled={!!pending} onClick={() => answer("deny")}>
                Deny
              </Button>
              <Button
                variant="primary"
                size="lg"
                className="w-full"
                loading={pending === "allow"}
                disabled={!!pending || !grants.length || (restrict && !projectIds.length)}
                onClick={() => answer("allow")}
              >
                Allow
              </Button>
            </div>
            <div className="flex flex-col gap-1 text-center text-[12px] leading-relaxed text-faint">
              <p>
                The app named itself &ldquo;{appName}&rdquo;. Disconnect any time in{" "}
                <Link href="/ai-tools" className="text-muted underline-offset-2 hover:underline">
                  AI tools
                </Link>
                .
              </p>
              <p>
                Then you go back to <span className="font-mono text-[11.5px] text-muted [overflow-wrap:anywhere]">{returnTo}</span>
              </p>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
