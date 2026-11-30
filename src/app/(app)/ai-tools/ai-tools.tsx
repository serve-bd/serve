"use client";

import * as React from "react";
import Link from "next/link";
import { AlertTriangle, BookOpen, Bot, Unplug } from "lucide-react";
import { Button, buttonVariants } from "@/components/ui/button";
import { Badge, Card, CardHeader, CopyButton, CopyField, EmptyState, TimeAgo } from "@/components/ui/misc";
import { useConfirm } from "@/components/ui/confirm";
import { PageBody, PageHeader } from "@/components/shell/page-header";
import { useAction } from "@/hooks/use-action";
import { revokeApiToken } from "@/server/actions/org";
import { TOKEN_PRESETS } from "@/lib/api-scopes";
import { cn } from "@/lib/utils";

type App = {
  id: string;
  name: string;
  scopes: string[];
  projectIds: string[] | null;
  expiresAt: string | null;
  lastUsedAt: string | null;
  createdAt: string;
  userName: string;
};

type Client = { id: string; label: string; steps: React.ReactNode[]; command?: string; commandLabel?: string };

/** Setup per AI tool: every one signs in with the Allow page, none needs a pasted token. */
function clients(url: string): Client[] {
  return [
    {
      id: "claude-code",
      label: "Claude Code",
      command: `claude mcp add --transport http serve ${url}`,
      commandLabel: "Terminal",
      steps: [
        "Run this in a terminal.",
        <>
          In Claude Code, run <code className="font-mono text-fg-2">/mcp</code>, pick serve and choose Authenticate.
        </>,
      ],
    },
    {
      id: "claude",
      label: "Claude",
      steps: [
        "In Claude (web or desktop), open Settings → Connectors and add a custom connector.",
        "Name it Serve and paste the address above.",
        "Choose Connect, then Allow on the page Serve opens.",
      ],
    },
    {
      id: "chatgpt",
      label: "ChatGPT",
      steps: [
        "In ChatGPT, open Settings → Apps & Connectors, turn on developer mode under Advanced, and create a connector.",
        "Paste the address above and pick OAuth as the authentication.",
        "Connect, then Allow on the page Serve opens.",
      ],
    },
    {
      id: "cursor",
      label: "Cursor",
      command: JSON.stringify({ mcpServers: { serve: { url } } }, null, 2),
      commandLabel: "~/.cursor/mcp.json",
      steps: [
        <>
          Add this to <code className="font-mono text-fg-2">~/.cursor/mcp.json</code>, or under Settings → MCP.
        </>,
        "Cursor shows serve as needing login: choose it, then Allow on the page Serve opens.",
      ],
    },
    {
      id: "vscode",
      label: "VS Code",
      command: `code --add-mcp '${JSON.stringify({ name: "serve", type: "http", url })}'`,
      commandLabel: "Terminal",
      steps: ["Run this in a terminal, or use the MCP: Add Server command with the address above.", "Start the server in VS Code, then Allow on the page Serve opens."],
    },
  ];
}

/** "Deploy", "Admin" or a count, for an app's permissions. */
function accessLabel(scopes: string[]) {
  const preset = TOKEN_PRESETS.find((p) => p.grants.length === scopes.length && p.grants.every((g) => scopes.includes(g)));
  return preset?.label ?? `${scopes.length} permission${scopes.length === 1 ? "" : "s"}`;
}

export function AiTools({ mcpUrl, apiEnabled, apps }: { mcpUrl: string; apiEnabled: boolean; apps: App[] }) {
  const list = clients(mcpUrl);
  const [tab, setTab] = React.useState(list[0].id);
  const client = list.find((c) => c.id === tab) ?? list[0];
  const confirm = useConfirm();
  const revoke = useAction((id: string) => revokeApiToken(id));
  const local = /^http:\/\/(localhost|127\.|\[::1\])/.test(mcpUrl) || mcpUrl.startsWith("http://");

  return (
    <>
      <PageHeader
        title="AI tools"
        description="Let Claude, ChatGPT, Cursor and other AI tools run Serve for you: deploy, read logs, add databases and more, with only the access you allow."
        actions={
          <a href="https://serve.bd/docs/ai-tools/" target="_blank" rel="noreferrer" className={buttonVariants({ variant: "secondary", size: "sm" })}>
            <BookOpen /> Docs
          </a>
        }
      />
      <PageBody className="flex flex-col gap-6">
        {!apiEnabled && (
          <p className="flex items-start gap-2 rounded-xl border border-warn/20 bg-warn-soft px-4 py-3 text-[13px] text-warn">
            <AlertTriangle className="mt-0.5 size-4 flex-none" /> The API is turned off, so AI tools cannot connect. An admin of this Serve instance can turn it on in Settings →
            Security.
          </p>
        )}

        <Card className="overflow-hidden">
          <CardHeader title="Connect an AI tool" description="Add Serve to the tool with this address. The tool opens Serve, where you choose what it may do." />
          <div className="flex flex-col gap-5 px-5 pb-5">
            <CopyField value={mcpUrl} />
            {local && (
              <p className="text-[12.5px] text-muted">
                Claude and ChatGPT on the web reach Serve from the internet: they need a dashboard domain with HTTPS. Tools on your computer (Claude Code, Cursor, VS Code) work
                with this address.
              </p>
            )}
            <div className="flex flex-wrap gap-1" role="tablist">
              {list.map((c) => (
                <button
                  key={c.id}
                  type="button"
                  role="tab"
                  aria-selected={tab === c.id}
                  onClick={() => setTab(c.id)}
                  className={cn(
                    "rounded-full border px-3 py-1 text-[12.5px] transition-colors",
                    tab === c.id ? "border-accent bg-accent-soft/60 text-fg" : "border-line text-muted hover:bg-hover hover:text-fg",
                  )}
                >
                  {c.label}
                </button>
              ))}
            </div>
            <div className="flex flex-col gap-3" role="tabpanel">
              {client.command && (
                <div className="flex flex-col gap-2">
                  <div className="flex items-center justify-between">
                    <span className="text-xs font-medium text-muted">{client.commandLabel}</span>
                    <CopyButton value={client.command} />
                  </div>
                  <pre className="scrollbar-thin overflow-x-auto rounded-xl bg-log-bg p-3.5 font-mono text-[12px] leading-relaxed text-log-fg">{client.command}</pre>
                </div>
              )}
              <ol className="flex list-decimal flex-col gap-1.5 pl-5 text-[13px] text-fg-2">
                {client.steps.map((s, i) => (
                  <li key={i}>{s}</li>
                ))}
              </ol>
            </div>
            <p className="text-[12.5px] text-muted">
              A tool without sign-in support uses an API token instead: make one in{" "}
              <Link href="/keys/api-tokens" className="text-fg-2 underline-offset-2 hover:underline">
                Keys & tokens
              </Link>{" "}
              and send it as <code className="font-mono">Authorization: Bearer srv_…</code>.
            </p>
          </div>
        </Card>

        <Card className="overflow-hidden">
          <CardHeader title="Connected apps" description="AI tools you allowed. Each one works with only the access chosen when it connected." />
          {apps.length === 0 ? (
            <EmptyState icon={<Bot />} title="No apps connected" description="Connect an AI tool above. It shows here once you allow it." />
          ) : (
            <div className="divide-y divide-line border-t border-line">
              {apps.map((a) => (
                <div key={a.id} className="flex flex-col gap-3 px-5 py-4 sm:flex-row sm:items-center sm:gap-4">
                  <div className="flex min-w-0 flex-1 flex-col gap-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="truncate text-[14px] font-medium text-fg">{a.name}</span>
                      <Badge tone="accent">{accessLabel(a.scopes)}</Badge>
                      <Badge>{a.projectIds?.length ? `${a.projectIds.length} project${a.projectIds.length === 1 ? "" : "s"}` : "All projects"}</Badge>
                    </div>
                    <span className="text-xs text-muted">
                      Allowed by {a.userName} <TimeAgo date={a.createdAt} />
                      {" · "}
                      {a.lastUsedAt ? (
                        <>
                          last used <TimeAgo date={a.lastUsedAt} />
                        </>
                      ) : (
                        "not used yet"
                      )}
                      {" · "}
                      {a.expiresAt ? (
                        <>
                          access ends <TimeAgo date={a.expiresAt} />
                        </>
                      ) : (
                        "no end date"
                      )}
                    </span>
                  </div>
                  <Button
                    variant="ghost"
                    size="sm"
                    onClick={async () => {
                      if (
                        await confirm({
                          title: `Disconnect ${a.name}?`,
                          description: "It stops working with Serve right away. Connect it again to bring it back.",
                          confirmLabel: "Disconnect",
                          danger: true,
                        })
                      )
                        await revoke.run(a.id);
                    }}
                  >
                    <Unplug /> Disconnect
                  </Button>
                </div>
              ))}
            </div>
          )}
        </Card>
      </PageBody>
    </>
  );
}
