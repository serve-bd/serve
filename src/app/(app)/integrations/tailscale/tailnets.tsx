"use client";

import * as React from "react";
import Link from "next/link";
import { AlertTriangle, ChevronRight, MoreHorizontal, Network, Pencil, Plus, Server, Trash2, Zap } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, EmptyState, TimeAgo } from "@/components/ui/misc";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { useConfirm } from "@/components/ui/confirm";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { TailscaleSetupSteps } from "@/components/tailscale-setup";
import { useAction } from "@/hooks/use-action";
import { connectTailnet, connectThroughTailscale, removeTailnet, testTailnet, updateTailnet } from "@/server/actions/tailscale";
import { cn } from "@/lib/utils";

export type TailnetItem = {
  id: string;
  name: string;
  tailnet: string;
  authType: "oauth" | "apikey";
  clientId: string | null;
  tag: string;
  dnsSuffix: string | null;
  error: string | null;
  checkedAt: string | null;
  createdAt: string;
  servers: { id: string; name: string; address: string | null; online: boolean | null; fallback: boolean }[];
};

type Local = { id: string; name: string; tailnetId: string | null; address: string | null; dnsName: string | null; error: string | null };

function Mark() {
  return (
    <span className="flex size-10 flex-none items-center justify-center rounded-xl bg-[#242424] text-white" aria-hidden>
      <Network className="size-[18px]" />
    </span>
  );
}

export function Tailnets({ tailnets, local, root }: { tailnets: TailnetItem[]; local: Local | null; root: boolean }) {
  const [editing, setEditing] = React.useState<TailnetItem | "new" | null>(null);
  const connect = (
    <Button size="sm" variant="primary" onClick={() => setEditing("new")}>
      <Plus /> Connect tailnet
    </Button>
  );
  return (
    <>
      <PageHeader
        title="Tailscale"
        description="Reach servers through your tailnet: servers behind NAT need no open port and no tunnel, and the private network runs over it between them."
        actions={tailnets.length > 0 && connect}
      />
      <PageBody>
        {tailnets.length === 0 ? (
          <Card>
            <EmptyState
              icon={<Network />}
              title="No tailnet connected"
              description="Serve adds servers to the tailnet with single-use keys, finds them there and connects to their Tailscale address. Set up the tag and an OAuth client first; the dialog shows how."
              action={connect}
            />
          </Card>
        ) : (
          <div className="flex flex-col gap-4">
            {tailnets.map((t) => (
              <TailnetCard key={t.id} tailnet={t} local={local} root={root} onEdit={() => setEditing(t)} />
            ))}
          </div>
        )}
      </PageBody>
      {editing && <TailnetDialog key={editing === "new" ? "new" : editing.id} tailnet={editing === "new" ? null : editing} onClose={() => setEditing(null)} />}
    </>
  );
}

function TailnetCard({ tailnet: t, local, root, onEdit }: { tailnet: TailnetItem; local: Local | null; root: boolean; onEdit: () => void }) {
  const confirm = useConfirm();
  const [testing, setTesting] = React.useState(false);
  const test = useAction(testTailnet, { result: (message) => message });
  const remove = useAction(removeTailnet);
  return (
    <Card className="flex flex-col">
      <div className="flex items-start gap-3.5 p-5">
        <Mark />
        <div className="min-w-0 flex-1">
          <h3 className="truncate text-base font-medium text-fg">{t.name}</h3>
          <p className="mt-0.5 truncate text-xs text-muted-foreground">
            {[t.dnsSuffix, t.authType === "oauth" ? "OAuth client" : "API access key", t.tag].filter(Boolean).join(" · ")}
            {" · checked "}
            {t.checkedAt ? <TimeAgo date={t.checkedAt} /> : "never"}
          </p>
        </div>
        <div className="flex flex-none items-center gap-1">
          <Button
            size="sm"
            variant="ghost"
            title="Call the Tailscale API now"
            loading={testing}
            onClick={async () => {
              setTesting(true);
              await test.run(t.id);
              setTesting(false);
            }}
          >
            <Zap /> <span className="hidden sm:inline">Test</span>
          </Button>
          <Menu>
            <MenuTrigger render={<Button size="icon-sm" variant="ghost" aria-label="More actions" />}>
              <MoreHorizontal />
            </MenuTrigger>
            <MenuContent>
              <MenuItem onClick={onEdit}>
                <Pencil /> Edit
              </MenuItem>
              <MenuSeparator />
              <MenuItem
                danger
                onClick={async () => {
                  const back = t.servers.filter((s) => s.fallback);
                  const lost = t.servers.filter((s) => !s.fallback);
                  if (
                    await confirm({
                      title: `Disconnect ${t.name}?`,
                      description: (
                        <span className="flex flex-col gap-2">
                          <span>Serve forgets the credentials. Devices stay in the tailnet and servers keep running.</span>
                          {back.length > 0 && (
                            <span>
                              {back.map((s) => s.name).join(", ")} {back.length === 1 ? "goes" : "go"} back to {back.length === 1 ? "its" : "their"} own address or tunnel.
                            </span>
                          )}
                          {lost.length > 0 && (
                            <span className="text-bad">
                              {lost.map((s) => s.name).join(", ")} {lost.length === 1 ? "was" : "were"} added through Tailscale and become{lost.length === 1 ? "s" : ""} unreachable
                              until you connect the tailnet again.
                            </span>
                          )}
                          {local?.tailnetId === t.id && <span>This server stays in the tailnet; Serve only stops using it.</span>}
                        </span>
                      ),
                      confirmLabel: "Disconnect",
                      danger: true,
                    })
                  )
                    remove.run(t.id);
                }}
              >
                <Trash2 /> Disconnect
              </MenuItem>
            </MenuContent>
          </Menu>
        </div>
      </div>
      {t.error && (
        <p className="mx-5 mb-4 flex items-start gap-2 rounded-xl border border-bad/25 bg-bad-soft px-3.5 py-3 text-xs leading-relaxed break-words text-bad">
          <AlertTriangle className="mt-0.5 size-4 flex-none" />
          <span>{t.error}</span>
        </p>
      )}
      <div className="border-t border-line">
        <div className="flex items-center justify-between gap-3 px-5 pt-3.5 pb-1.5">
          <span className="text-xs font-medium text-faint">Machines</span>
          {root && (
            <Link href="/servers/new" className="text-xs text-primary hover:underline">
              Add a server
            </Link>
          )}
        </div>
        <div className="divide-y divide-line">
          <LocalRow tailnet={t} local={local} />
          {t.servers.map((s) => (
            <MachineRow
              key={s.id}
              href={`/servers/${s.id}`}
              name={s.name}
              detail={s.address ? <span className="font-mono">{s.address}</span> : "Waiting for its join command"}
              state={s.online ? "ok" : s.address ? "bad" : "warn"}
              label={s.online ? "Online" : s.address ? "Offline" : "Not joined"}
            />
          ))}
          {t.servers.length === 0 && (
            <p className="px-5 py-3 text-xs text-muted-foreground">No other servers yet. Add one through Tailscale, or connect an existing server on its page.</p>
          )}
        </div>
      </div>
    </Card>
  );
}

/** Whether the dashboard's own machine is in this tailnet: without it, 100.x addresses are out of reach. */
function LocalRow({ tailnet: t, local }: { tailnet: TailnetItem; local: Local | null }) {
  const confirm = useConfirm();
  const add = useAction((force: boolean) => connectThroughTailscale(local?.id ?? "", t.id, force), {
    onSuccess: async (data) => {
      if (!data.moveNeeded) return;
      if (
        await confirm({
          title: "Move this server to the tailnet?",
          description: `${data.message ?? "This machine is in another tailnet."} Moving it takes it out of that tailnet.`,
          confirmLabel: "Move it",
          danger: true,
        })
      )
        await add.run(true);
    },
  });
  if (!local) return null;
  const here = local.tailnetId === t.id && !!local.address;
  const elsewhere = !!local.tailnetId && local.tailnetId !== t.id;
  const left = local.tailnetId === t.id && !!local.error;
  return (
    <MachineRow
      name={local.name}
      badge="This server"
      detail={
        here ? (
          <span className="font-mono">{local.address}</span>
        ) : elsewhere ? (
          "In another connected tailnet"
        ) : (
          // Why it matters, only while it is missing: everything else in this tailnet depends on it.
          "Serve reaches the other machines through this one. Adding it installs Tailscale on the host."
        )
      }
      state={here ? "ok" : left ? "bad" : "warn"}
      label={here ? "Online" : left ? "Left the tailnet" : elsewhere ? "Other tailnet" : "Not in the tailnet"}
      action={
        !here &&
        !elsewhere && (
          <Button size="xs" loading={add.pending} onClick={() => void add.run(false)}>
            <Plus /> Add to tailnet
          </Button>
        )
      }
    />
  );
}

/** One machine of the tailnet: name, address (or what is missing), its state and what to do. */
function MachineRow({
  name,
  badge,
  href,
  detail,
  state,
  label,
  action,
}: {
  name: string;
  badge?: string;
  href?: string;
  detail: React.ReactNode;
  state: "ok" | "warn" | "bad";
  label: string;
  action?: React.ReactNode;
}) {
  const body = (
    <>
      <Server className="size-4 flex-none text-muted-foreground" />
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="flex min-w-0 items-center gap-2 text-sm">
          <span className="truncate font-medium text-fg">{name}</span>
          {badge && <span className="flex-none text-xs text-faint">{badge}</span>}
        </span>
        <span className="truncate text-xs text-muted-foreground">{detail}</span>
      </span>
      <span className={cn("inline-flex flex-none items-center gap-1.5 text-xs", state === "ok" ? "text-fg-2" : state === "warn" ? "text-warn" : "text-bad")}>
        <span className={cn("size-1.5 rounded-full", state === "ok" ? "bg-ok" : state === "warn" ? "bg-warn" : "bg-bad")} />
        {label}
      </span>
    </>
  );
  return href ? (
    <Link href={href} className="flex items-center gap-3 px-5 py-3 transition-colors hover:bg-hover/40">
      {body}
      <ChevronRight className="size-4 flex-none text-faint" />
    </Link>
  ) : (
    <div className="flex items-center gap-3 px-5 py-3">
      {body}
      {action}
    </div>
  );
}

function TailnetDialog({ tailnet, onClose }: { tailnet: TailnetItem | null; onClose: () => void }) {
  const [form, setForm] = React.useState({
    authType: tailnet?.authType ?? ("oauth" as "oauth" | "apikey"),
    clientId: tailnet?.clientId ?? "",
    secret: "",
    tailnet: tailnet?.tailnet ?? "-",
    tag: tailnet?.tag ?? "tag:serve",
    name: tailnet?.name ?? "",
  });
  const set = (k: keyof typeof form) => (e: React.ChangeEvent<HTMLInputElement>) => setForm((f) => ({ ...f, [k]: e.target.value }));
  // Tailnet and tag sit under "More options"; an emptied one falls back to its default instead of
  // blocking the submit on a field the user cannot see.
  const save = useAction(
    () => {
      const sent = { ...form, tailnet: form.tailnet.trim() || "-", tag: form.tag.trim() || "tag:serve" };
      return tailnet ? updateTailnet(tailnet.id, sent) : connectTailnet(sent);
    },
    { onSuccess: onClose },
  );
  const keepSecret = !!tailnet && tailnet.authType === form.authType;
  // Editing a tailnet set up with other than the defaults opens the options, so they are not hidden.
  const [moreOpen] = React.useState(!!tailnet && (tailnet.authType !== "oauth" || tailnet.tailnet !== "-" || tailnet.tag !== "tag:serve"));

  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="sm:max-w-2xl">
        <form
          method="post"
          onSubmit={(e) => {
            e.preventDefault();
            void save.run();
          }}
        >
          <DialogHeader
            title={tailnet ? `Edit ${tailnet.name}` : "Connect a tailnet"}
            description={
              tailnet
                ? "Checked before saving: Serve lists the tailnet's devices and makes (then removes) a test key with the tag."
                : `Do these 3 things in Tailscale, then paste the ${form.authType === "oauth" ? "client" : "key"} here.`
            }
          />
          <DialogBody>
            {!tailnet && <TailscaleSetupSteps tag={form.tag.trim() || "tag:serve"} authType={form.authType} />}
            {form.authType === "oauth" ? (
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <Field label="Client id">
                  <Input value={form.clientId} onChange={set("clientId")} required autoComplete="off" spellCheck={false} className="font-mono text-sm" />
                </Field>
                <Field label="Client secret" description={keepSecret ? "Leave empty to keep the stored one." : undefined}>
                  <Input
                    type="password"
                    value={form.secret}
                    onChange={set("secret")}
                    required={!keepSecret}
                    autoComplete="new-password"
                    placeholder="tskey-client-…"
                    className="font-mono text-sm"
                  />
                </Field>
              </div>
            ) : (
              <Field label="API access key" description={keepSecret ? "Leave empty to keep the stored one." : undefined}>
                <Input
                  type="password"
                  value={form.secret}
                  onChange={set("secret")}
                  required={!keepSecret}
                  autoComplete="new-password"
                  placeholder="tskey-api-…"
                  className="font-mono text-sm"
                />
              </Field>
            )}
            <Field label="Name" optional description="Defaults to the tailnet's name.">
              <Input value={form.name} onChange={set("name")} placeholder="Home lab" />
            </Field>
            <details className="group text-sm" open={moreOpen}>
              <summary className="flex cursor-pointer list-none items-center gap-1.5 text-muted-foreground select-none hover:text-fg [&::-webkit-details-marker]:hidden">
                <ChevronRight className="size-3.5 transition-transform group-open:rotate-90" /> More options: tailnet, tag, API key instead
              </summary>
              <div className="mt-4 flex flex-col gap-4">
                <div className="flex flex-col gap-2">
                  <span className="text-sm font-medium text-fg-2">Credentials</span>
                  <div className="flex w-fit rounded-full border border-line-strong p-0.5" role="radiogroup" aria-label="Credentials">
                    {(
                      [
                        ["oauth", "OAuth client"],
                        ["apikey", "API access key"],
                      ] as const
                    ).map(([value, label]) => (
                      <button
                        key={value}
                        type="button"
                        role="radio"
                        aria-checked={form.authType === value}
                        onClick={() => setForm((f) => ({ ...f, authType: value }))}
                        className={cn(
                          "rounded-full px-3 py-1 text-xs transition-colors",
                          form.authType === value ? "bg-surface-2 text-fg ring-1 ring-line-strong" : "text-muted-foreground hover:text-fg",
                        )}
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                </div>
                <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                  <Field label="Tailnet" description="Its name from Settings, General. Leave - for the tailnet the credentials belong to.">
                    <Input value={form.tailnet} onChange={set("tailnet")} placeholder="-" spellCheck={false} className="font-mono text-sm" />
                  </Field>
                  <Field label="Tag" description="Every server Serve adds gets it. Its owner must be in the policy.">
                    <Input value={form.tag} onChange={set("tag")} placeholder="tag:serve" spellCheck={false} className="font-mono text-sm" />
                  </Field>
                </div>
              </div>
            </details>
          </DialogBody>
          <DialogFooter>
            <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>
            <Button type="submit" variant="primary" size="sm" loading={save.pending}>
              {tailnet ? "Save changes" : "Connect tailnet"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
