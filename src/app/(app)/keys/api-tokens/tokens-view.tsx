"use client";

import * as React from "react";
import { BookOpen, KeyRound, MoreHorizontal, Pause, Play, Plus, RefreshCw, Trash2 } from "lucide-react";
import { Button, buttonVariants } from "@/components/ui/button";
import { Badge, Card, CardHeader, CopyButton, CopyField, EmptyState, TimeAgo } from "@/components/ui/misc";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { Tooltip } from "@/components/ui/tooltip";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { useNow } from "@/hooks/use-client";
import { createApiToken, revokeApiToken, rotateApiToken, setApiTokenPaused } from "@/server/actions/org";
import { ADMIN_GRANT_INFO, EXPIRY_OPTIONS, normalizeGrants, tokenGrants, type TokenGrant } from "@/lib/api-scopes";
import { PERMISSION_INFO, PERMISSIONS } from "@/lib/permissions";
import { cn } from "@/lib/utils";
import { CiTrusts, type CiTrustRow } from "./ci-trusts";
import { SENSITIVE, TokenAccess } from "@/components/token-access";

type Token = {
  id: string;
  name: string;
  prefix: string;
  scopes: string[];
  projectIds: string[] | null;
  /** Made by connecting an app with OAuth. */
  oauthClientId: string | null;
  expiresAt: string | null;
  pausedAt: string | null;
  /** Paused by someone else who manages members: its owner cannot turn it on. */
  pausedByOther: boolean;
  /** Until when the secret before the last change still works. */
  previousUntil: string | null;
  lastUsedAt: string | null;
  lastUsedIp: string | null;
  createdAt: string;
  userName: string;
  userId: string;
};
export type Project = { id: string; name: string };

const DAY = 86_400_000;

function expiryState(expiresAt: string | null, now: number | null) {
  if (!expiresAt || now === null) return null;
  const days = Math.ceil((new Date(expiresAt).getTime() - now) / DAY);
  if (days <= 0) return { tone: "bad" as const, label: "Expired" };
  return { tone: days <= 7 ? ("warn" as const) : ("neutral" as const), label: `Expires in ${days} day${days === 1 ? "" : "s"}` };
}

export function GrantBadges({ scopes }: { scopes: string[] }) {
  const { permissions, admin } = tokenGrants(scopes);
  if (admin)
    return (
      <span className="flex">
        <Badge tone="bad">{ADMIN_GRANT_INFO.label}</Badge>
      </span>
    );
  const list = PERMISSIONS.filter((p) => permissions.has(p));
  return (
    <span className="flex flex-wrap gap-1">
      {list.map((p) => (
        <Badge key={p} tone={SENSITIVE.includes(p) ? "warn" : p === "services.deploy" ? "accent" : "neutral"}>
          {PERMISSION_INFO[p].label}
        </Badge>
      ))}
    </span>
  );
}

/** A command to copy: the full token is copied, a shortened one shown. */
function Snippet({ label, copy, shown, hint }: { label: string; copy: string; shown: string; hint?: string }) {
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center justify-between">
        <span className="text-xs font-medium text-muted-foreground">{label}</span>
        <CopyButton value={copy} />
      </div>
      <pre className="scrollbar-thin overflow-x-auto rounded-xl bg-log-bg p-3.5 font-mono text-xs leading-relaxed text-log-fg">{shown}</pre>
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    </div>
  );
}

function TokenRow({
  token: t,
  projects,
  canRevoke,
  canResume,
  mine,
  onRevoke,
  onPause,
  onRotate,
}: {
  token: Token;
  projects: Project[];
  canRevoke: boolean;
  canResume: boolean;
  mine: boolean;
  onRevoke: () => void;
  onPause: () => void;
  onRotate: () => void;
}) {
  const now = useNow();
  const expiry = expiryState(t.expiresAt, now);
  const expired = expiry?.tone === "bad";
  const projectNames = t.projectIds?.length ? t.projectIds.map((id) => projects.find((p) => p.id === id)?.name ?? "Deleted project") : null;

  return (
    <div className={cn("flex flex-col gap-3 px-5 py-4 sm:flex-row sm:items-center sm:gap-4", expired && "bg-bad-soft/30")}>
      <div className="flex min-w-0 flex-1 items-start gap-3.5">
        <span
          className={cn(
            "mt-0.5 flex size-9 flex-none items-center justify-center rounded-lg border",
            expired ? "border-bad/20 bg-bad-soft text-bad" : "border-line bg-surface-2 text-fg-2",
          )}
        >
          <KeyRound className="size-4" />
        </span>
        <div className="flex min-w-0 flex-1 flex-col gap-1.5">
          <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
            <span className="truncate text-sm font-medium text-fg">{t.name}</span>
            {t.oauthClientId && <Badge tone="accent">Connected app</Badge>}
            {expiry && <Badge tone={expiry.tone}>{expiry.label}</Badge>}
            {t.pausedAt && <Badge tone="warn">Paused</Badge>}
            {t.previousUntil && now !== null && new Date(t.previousUntil).getTime() > now && (
              <Badge>
                Old secret stops <TimeAgo date={t.previousUntil} />
              </Badge>
            )}
            {!t.expiresAt && <span className="text-xs text-faint">No expiry</span>}
          </div>
          <GrantBadges scopes={t.scopes} />
          <div className="flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-0.5 text-xs text-muted-foreground">
            <code className="font-mono text-xs text-fg-2">{t.prefix}…</code>
            <span className="text-faint">·</span>
            <span className="truncate">{projectNames ? projectNames.join(", ") : "All projects"}</span>
          </div>
          <span className="text-xs text-faint">
            Created by {t.userName} <TimeAgo date={t.createdAt} />
          </span>
        </div>
      </div>
      <div className="flex flex-none items-center justify-between gap-3 pl-[50px] sm:justify-end sm:pl-0">
        <span className="text-xs text-muted-foreground">
          {t.lastUsedAt ? (
            <Tooltip content={t.lastUsedIp ? `From ${t.lastUsedIp}` : "Last request"}>
              <span>
                Used <TimeAgo date={t.lastUsedAt} />
              </span>
            </Tooltip>
          ) : (
            "Never used"
          )}
        </span>
        {canRevoke && (
          <Menu>
            <MenuTrigger render={<Button size="icon-sm" variant="ghost" aria-label={`More actions for ${t.name}`} />}>
              <MoreHorizontal />
            </MenuTrigger>
            <MenuContent>
              {mine && !t.oauthClientId && (
                <MenuItem onClick={onRotate}>
                  <RefreshCw /> Change secret
                </MenuItem>
              )}
              {(!t.pausedAt || canResume) && (
                <MenuItem onClick={onPause}>
                  {t.pausedAt ? <Play /> : <Pause />} {t.pausedAt ? "Turn on" : "Pause"}
                </MenuItem>
              )}
              <MenuSeparator />
              <MenuItem danger onClick={onRevoke}>
                <Trash2 /> Revoke
              </MenuItem>
            </MenuContent>
          </Menu>
        )}
      </div>
    </div>
  );
}

function CreateTokenDialog({
  open,
  onOpenChange,
  projects,
  baseUrl,
  allowed,
  limitedToProjects,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  projects: Project[];
  baseUrl: string;
  allowed: TokenGrant[];
  limitedToProjects: boolean;
}) {
  const [name, setName] = React.useState("");
  const [expiry, setExpiry] = React.useState("90");
  const [grants, setGrants] = React.useState<TokenGrant[]>(() => (["projects.view", "logs.view", "services.deploy"] as TokenGrant[]).filter((s) => allowed.includes(s)));
  // Members limited to some projects always pick projects.
  const [restrict, setRestrict] = React.useState(limitedToProjects);
  const [projectIds, setProjectIds] = React.useState<string[]>([]);
  const [created, setCreated] = React.useState<string | null>(null);
  const create = useAction(
    () =>
      createApiToken({
        name,
        scopes: normalizeGrants(grants),
        expiresInDays: expiry === "never" ? null : Number(expiry),
        projectIds: restrict ? projectIds : null,
      }),
    { onSuccess: (d) => setCreated(d.token) },
  );
  const canCreate = name.trim() && grants.length && (!restrict || projectIds.length);

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent size="lg">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (created) onOpenChange(false);
            else if (canCreate) void create.run();
          }}
        >
          <DialogHeader
            title={created ? "Copy your token" : "Create API token"}
            description={created ? "Store it somewhere safe. You won't see it again." : "Give the token only the permissions it needs."}
          />
          <DialogBody className="flex flex-col gap-5">
            {created ? (
              <>
                <CopyField value={created} />
                <Snippet
                  label="Try it"
                  copy={`curl -H "Authorization: Bearer ${created}" ${baseUrl}/api/v1/services`}
                  shown={`curl -H "Authorization: Bearer ${created.slice(0, 10)}…" \\\n  ${baseUrl}/api/v1/services`}
                />
                {/* The MCP server: AI tools run Serve with this token. */}
                <Snippet
                  label="Use it in Claude Code"
                  copy={`claude mcp add --transport http serve ${baseUrl}/api/mcp --header "Authorization: Bearer ${created}"`}
                  shown={`claude mcp add --transport http serve ${baseUrl}/api/mcp \\\n  --header "Authorization: Bearer ${created.slice(0, 10)}…"`}
                  hint={`Other AI tools (Cursor, Claude Desktop, VS Code): add an HTTP MCP server at ${baseUrl}/api/mcp with this token as a Bearer Authorization header.`}
                />
              </>
            ) : (
              <>
                <div className="grid grid-cols-1 gap-4 sm:grid-cols-[minmax(0,1fr)_180px]">
                  <Field label="Name">
                    <Input value={name} onChange={(e) => setName(e.target.value)} required autoFocus placeholder="GitHub Actions deploy" maxLength={60} />
                  </Field>
                  <Field label="Expires in">
                    <Select value={expiry} onValueChange={setExpiry} options={EXPIRY_OPTIONS.map((o) => ({ value: o.value, label: o.label }))} />
                  </Field>
                </div>

                <TokenAccess
                  allowed={allowed}
                  grants={grants}
                  onGrants={setGrants}
                  projects={projects}
                  limitedToProjects={limitedToProjects}
                  restrict={restrict}
                  onRestrict={setRestrict}
                  projectIds={projectIds}
                  onProjectIds={setProjectIds}
                />
              </>
            )}
          </DialogBody>
          <DialogFooter>
            {!created && <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>}
            <Button type="submit" variant="primary" size="sm" loading={create.pending} disabled={!created && !canCreate}>
              {created ? "Done" : "Create token"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

const KEEP_OLD = [
  { value: "0", label: "Right away" },
  { value: "1", label: "In 1 hour" },
  { value: "24", label: "In 1 day" },
  { value: "168", label: "In 7 days" },
];

/** A new secret for a token: everything else about it stays. */
function RotateDialog({ token: t, onClose }: { token: Token; onClose: () => void }) {
  const now = useNow();
  const expired = expiryState(t.expiresAt, now)?.tone === "bad";
  const [keep, setKeep] = React.useState("0");
  const [picked, setExpiry] = React.useState<string | null>(null);
  const expiry = picked ?? (expired ? "90" : "same");
  const [created, setCreated] = React.useState<string | null>(null);
  const rotate = useAction(() => rotateApiToken(t.id, { keepOldHours: Number(keep), expiresInDays: expiry === "same" ? undefined : expiry === "never" ? null : Number(expiry) }), {
    onSuccess: (d) => setCreated(d.token),
  });
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (created) onClose();
            else void rotate.run();
          }}
        >
          <DialogHeader
            title={created ? "Copy the new secret" : `Change the secret of ${t.name}`}
            description={created ? "Store it somewhere safe. You won't see it again." : "Its name, permissions and projects stay."}
          />
          <DialogBody>
            {created ? (
              <CopyField value={created} />
            ) : (
              <>
                {!expired && (
                  <Field
                    label="Old secret stops"
                    description={keep === "0" ? "Anything that uses the old secret fails until you give it the new one." : "Both secrets work until then."}
                  >
                    <Select value={keep} onValueChange={setKeep} options={KEEP_OLD} />
                  </Field>
                )}
                <Field label="Expires in">
                  <Select
                    value={expiry}
                    onValueChange={setExpiry}
                    options={[
                      ...(expired ? [] : [{ value: "same", label: t.expiresAt ? "Same date as now" : "Never, as now" }]),
                      ...EXPIRY_OPTIONS.filter((o) => t.expiresAt || o.value !== "never").map((o) => ({ value: o.value, label: o.label })),
                    ]}
                  />
                </Field>
              </>
            )}
          </DialogBody>
          <DialogFooter>
            {!created && <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>}
            <Button type="submit" variant="primary" size="sm" loading={rotate.pending}>
              {created ? "Done" : "Change secret"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

export function TokensView({
  tokens,
  trusts,
  projects,
  canManage,
  me,
  allowed,
  limitedToProjects,
  baseUrl,
}: {
  tokens: Token[];
  trusts: CiTrustRow[];
  projects: Project[];
  /** Sees and revokes every token of the organization. */
  canManage: boolean;
  me: string;
  /** Permissions the member's role allows; a token cannot have more. */
  allowed: TokenGrant[];
  limitedToProjects: boolean;
  baseUrl: string;
}) {
  const confirm = useConfirm();
  const [dialog, setDialog] = React.useState(0);
  const [open, setOpen] = React.useState(false);
  const revoke = useAction(revokeApiToken);
  const pause = useAction(setApiTokenPaused);
  const [rotating, setRotating] = React.useState<Token | null>(null);

  return (
    <div className="flex flex-col gap-6">
      <Card className="overflow-hidden">
        <CardHeader
          title="Tokens"
          description={`${tokens.length} token${tokens.length === 1 ? "" : "s"} for this organization`}
          actions={
            <div className="flex items-center gap-2">
              <a href="https://serve.bd/docs/api" target="_blank" rel="noreferrer" className={buttonVariants({ variant: "ghost", size: "sm" })}>
                <BookOpen /> API docs
              </a>
              <Button
                size="sm"
                variant="primary"
                onClick={() => {
                  setDialog((d) => d + 1);
                  setOpen(true);
                }}
              >
                <Plus /> Create token
              </Button>
            </div>
          }
        />
        {tokens.length === 0 ? (
          <EmptyState icon={<KeyRound />} title="No API tokens" description="Create a token to deploy from CI, scripts or other tools." />
        ) : (
          <div className="divide-y divide-line">
            {tokens.map((t) => (
              <TokenRow
                key={t.id}
                token={t}
                projects={projects}
                canRevoke={canManage || t.userId === me}
                canResume={canManage || !t.pausedByOther}
                mine={t.userId === me}
                onRotate={() => setRotating(t)}
                onPause={async () => {
                  if (
                    t.pausedAt ||
                    (await confirm({ title: `Pause ${t.name}?`, description: "Anything using this token is refused until you turn it on again.", confirmLabel: "Pause token" }))
                  )
                    pause.run(t.id, !t.pausedAt);
                }}
                onRevoke={async () => {
                  if (await confirm({ title: `Revoke ${t.name}?`, description: "Anything using this token stops working right away.", confirmLabel: "Revoke token", danger: true }))
                    revoke.run(t.id);
                }}
              />
            ))}
          </div>
        )}
      </Card>

      <CiTrusts trusts={trusts} projects={projects} allowed={allowed} limitedToProjects={limitedToProjects} baseUrl={baseUrl} />

      {rotating && <RotateDialog token={rotating} onClose={() => setRotating(null)} />}
      <CreateTokenDialog key={dialog} open={open} onOpenChange={setOpen} projects={projects} baseUrl={baseUrl} allowed={allowed} limitedToProjects={limitedToProjects} />
    </div>
  );
}
