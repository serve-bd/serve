"use client";

import * as React from "react";
import { ExternalLink, Globe, MoreHorizontal, Pencil, Plus, Trash2, Zap } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge, Card, EmptyState } from "@/components/ui/misc";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { useConfirm } from "@/components/ui/confirm";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { useAction } from "@/hooks/use-action";
import { dnsProviders, plainDnsProviders, type PlainDnsProvider } from "@/lib/dns-providers";
import { addDnsAccount, deleteDnsAccount, testDnsAccount, updateDnsAccount } from "@/server/actions/dns-accounts";

export type DnsAccountItem = {
  id: string;
  name: string;
  provider: PlainDnsProvider;
  zones: { name: string; active: boolean }[];
  error: string | null;
  used: number;
  createdAt: string;
};

export function DnsAccounts({ accounts }: { accounts: DnsAccountItem[] }) {
  const confirm = useConfirm();
  const [editing, setEditing] = React.useState<DnsAccountItem | "new" | null>(null);
  const [testing, setTesting] = React.useState<string | null>(null);
  const test = useAction(testDnsAccount, { result: "The token works", refresh: false });
  const remove = useAction(deleteDnsAccount);
  const add = (
    <Button size="sm" variant="primary" onClick={() => setEditing("new")}>
      <Plus /> Connect provider
    </Button>
  );

  return (
    <>
      <PageHeader title="DNS providers" actions={accounts.length > 0 && add} />
      <PageBody>
        {accounts.length === 0 ? (
          <Card>
            <EmptyState
              icon={<Globe />}
              title="No DNS provider yet"
              description="Connect Hetzner or DigitalOcean. Serve then makes the DNS record of each domain you add, and gets wildcard certificates. Cloudflare has its own page."
              action={add}
            />
          </Card>
        ) : (
          <Card className="divide-y divide-line">
            {accounts.map((a) => (
              <div key={a.id} className="flex items-start gap-3 px-5 py-4">
                <div className="min-w-0 flex-1">
                  <div className="flex min-w-0 flex-wrap items-center gap-2">
                    <span className="truncate font-medium text-fg">{a.name}</span>
                    {a.name !== dnsProviders[a.provider].label && <span className="text-xs text-muted-foreground">{dnsProviders[a.provider].label}</span>}
                  </div>
                  {a.error ? (
                    <p className="mt-1 text-sm text-bad">
                      {dnsProviders[a.provider].label} refused: {a.error}. Edit it and paste a new token.
                    </p>
                  ) : (
                    <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-sm text-muted-foreground">
                      {a.zones.length === 0 && "No domains in this account."}
                      {a.zones.slice(0, 12).map((z) => (
                        <Badge key={z.name} tone={z.active ? "neutral" : "warn"} title={z.active ? undefined : "The nameservers of this domain do not point to Hetzner yet."}>
                          {z.name}
                          {!z.active && ": nameservers not set"}
                        </Badge>
                      ))}
                      {a.zones.length > 12 && `and ${a.zones.length - 12} more`}
                    </div>
                  )}
                </div>
                <div className="flex flex-none items-center gap-1">
                  <Button
                    size="sm"
                    variant="ghost"
                    title="Test the token"
                    loading={testing === a.id}
                    onClick={async () => {
                      setTesting(a.id);
                      await test.run(a.id);
                      setTesting(null);
                    }}
                  >
                    <Zap /> <span className="hidden sm:inline">Test</span>
                  </Button>
                  <Menu>
                    <MenuTrigger render={<Button size="icon-sm" variant="ghost" aria-label={`More actions for ${a.name}`} />}>
                      <MoreHorizontal />
                    </MenuTrigger>
                    <MenuContent>
                      <MenuItem onClick={() => setEditing(a)}>
                        <Pencil /> Edit
                      </MenuItem>
                      <MenuSeparator />
                      <MenuItem
                        danger
                        onClick={async () => {
                          if (
                            await confirm({
                              title: `Disconnect ${a.name}?`,
                              description: `The DNS records stay, so ${a.used ? `the ${a.used} domain${a.used === 1 ? "" : "s"} that use${a.used === 1 ? "s" : ""} it keep${a.used === 1 ? "s" : ""} working` : "nothing goes offline"}. Serve can no longer change them, and wildcard certificates from this account stop renewing.`,
                              confirmLabel: "Disconnect",
                              danger: true,
                            })
                          )
                            remove.run(a.id);
                        }}
                      >
                        <Trash2 /> Disconnect
                      </MenuItem>
                    </MenuContent>
                  </Menu>
                </div>
              </div>
            ))}
          </Card>
        )}
      </PageBody>
      {editing && <AccountDialog key={editing === "new" ? "new" : editing.id} account={editing === "new" ? null : editing} onClose={() => setEditing(null)} />}
    </>
  );
}

function AccountDialog({ account, onClose }: { account: DnsAccountItem | null; onClose: () => void }) {
  const [provider, setProvider] = React.useState<PlainDnsProvider>(account?.provider ?? "hetzner");
  const [name, setName] = React.useState(account?.name ?? "");
  const [token, setToken] = React.useState("");
  const save = useAction(() => (account ? updateDnsAccount(account.id, { name, token }) : addDnsAccount({ provider, name, token })), { onSuccess: onClose });
  const info = dnsProviders[provider];
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void save.run();
          }}
        >
          <DialogHeader title={account ? `Edit ${account.name}` : "Connect a DNS provider"} />
          <DialogBody>
            {!account && (
              <Field label="Provider">
                <Select
                  value={provider}
                  onValueChange={(v) => setProvider(v as PlainDnsProvider)}
                  options={plainDnsProviders.map((p) => ({ value: p, label: dnsProviders[p].label }))}
                />
              </Field>
            )}
            <Field
              label="API token"
              description={
                <>
                  {info.tokenHelp}{" "}
                  <a href={info.tokenUrl} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 text-primary hover:underline">
                    Open {info.label} <ExternalLink className="size-3" />
                  </a>
                </>
              }
            >
              <Input
                type="password"
                autoComplete="off"
                value={token}
                onChange={(e) => setToken(e.target.value)}
                placeholder={account ? "Leave empty to keep the saved token" : "Paste the token"}
                required={!account}
              />
            </Field>
            <Field label="Name" optional>
              <Input value={name} onChange={(e) => setName(e.target.value)} placeholder={info.label} maxLength={80} />
            </Field>
          </DialogBody>
          <DialogFooter>
            <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>
            <Button type="submit" variant="primary" size="sm" loading={save.pending}>
              {account ? "Save" : "Connect"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
