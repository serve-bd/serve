"use client";

import * as React from "react";
import { CheckCircle2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Select } from "@/components/ui/select";
import { TokenAccess } from "@/components/token-access";
import { EXPIRY_OPTIONS, TOKEN_PRESETS, type TokenGrant } from "@/lib/api-scopes";
import { approveOAuth, denyOAuth } from "@/server/actions/oauth";
import { AuthError } from "../../_components/auth-card";

type Organization = { id: string; name: string; allowed: TokenGrant[]; limitedToProjects: boolean; projects: { id: string; name: string }[] };

/** The deploy preset when the role allows it, else what it allows of reading. */
const startingGrants = (allowed: TokenGrant[]) => {
  const deploy = TOKEN_PRESETS.find((p) => p.id === "deploy")!.grants;
  return deploy.every((g) => allowed.includes(g)) ? deploy : deploy.filter((g) => allowed.includes(g));
};

export function OAuthApproval({
  request,
  organizations,
  defaultOrganization,
  apiEnabled,
}: {
  request: { clientId: string; redirectUri: string; state: string | null; codeChallenge: string };
  organizations: Organization[];
  defaultOrganization: string | null;
  apiEnabled: boolean;
}) {
  const [organizationId, setOrganizationId] = React.useState(defaultOrganization);
  const org = organizations.find((o) => o.id === organizationId) ?? null;
  const [grants, setGrants] = React.useState<TokenGrant[]>(() => startingGrants(org?.allowed ?? []));
  const [restrict, setRestrict] = React.useState(!!org?.limitedToProjects);
  const [projectIds, setProjectIds] = React.useState<string[]>([]);
  const [expiry, setExpiry] = React.useState("90");
  const [pending, setPending] = React.useState<"allow" | "deny" | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [leaving, setLeaving] = React.useState(false);

  const pickOrganization = (id: string) => {
    const next = organizations.find((o) => o.id === id);
    setOrganizationId(id);
    setGrants(startingGrants(next?.allowed ?? []));
    setRestrict(!!next?.limitedToProjects);
    setProjectIds([]);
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

  if (leaving)
    return (
      <div className="flex items-start gap-3 rounded-xl border border-line bg-surface-2 px-4 py-3.5">
        <CheckCircle2 className="mt-0.5 size-5 flex-none text-ok" />
        <p className="text-[13px] leading-relaxed text-muted">Going back to the app. You can close this tab once it has connected.</p>
      </div>
    );

  return (
    <div className="flex flex-col gap-5">
      {organizations.length > 1 && (
        <Field label="Organization" description="The app works in this organization, never with more than your role there allows.">
          <Select value={organizationId} onValueChange={pickOrganization} options={organizations.map((o) => ({ value: o.id, label: o.name }))} />
        </Field>
      )}
      {!organizations.length && <AuthError>You are not a member of any organization, so the app would have nothing to work on.</AuthError>}
      {org && (
        <TokenAccess
          key={org.id}
          allowed={org.allowed}
          grants={grants}
          onGrants={setGrants}
          projects={org.projects}
          limitedToProjects={org.limitedToProjects}
          restrict={restrict}
          onRestrict={setRestrict}
          projectIds={projectIds}
          onProjectIds={setProjectIds}
        />
      )}
      <Field label="Access ends after" description="Then connect the app again. Revoke it any time in Keys & tokens.">
        <Select value={expiry} onValueChange={setExpiry} options={EXPIRY_OPTIONS.map((o) => ({ value: o.value, label: o.label }))} />
      </Field>
      {!apiEnabled && <AuthError>The API is turned off, so the app cannot do anything yet. An admin of this Serve instance can turn it on in Settings → Security.</AuthError>}
      <AuthError>{error}</AuthError>
      <div className="flex flex-col gap-2">
        <Button
          variant="primary"
          size="lg"
          className="w-full"
          loading={pending === "allow"}
          disabled={!!pending || !org || !grants.length || (restrict && !projectIds.length)}
          onClick={() => answer("allow")}
        >
          Allow
        </Button>
        <Button variant="ghost" size="lg" className="w-full" loading={pending === "deny"} disabled={!!pending} onClick={() => answer("deny")}>
          Deny
        </Button>
      </div>
    </div>
  );
}
