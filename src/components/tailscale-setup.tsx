"use client";

import * as React from "react";
import { ArrowUpRight, Check, Copy } from "lucide-react";
import { copyText } from "@/components/ui/clipboard";
import { toast } from "@/components/ui/toast";

/** The policy lines that let Serve tag devices; the owner may be any admin group of the tailnet. */
export const tagOwnersSnippet = (tag: string) => `"tagOwners": {
  "${tag}": ["autogroup:admin"]
}`;

/** Only needed when the policy does not allow all traffic: servers (and the dashboard's machine) reach each other. */
export const grantsSnippet = (tag: string) => `"grants": [
  { "src": ["${tag}"], "dst": ["${tag}"], "ip": ["*"] }
]`;

const adminUrl = "https://console.tailscale.com/admin";

const linkClass = "inline-flex items-center gap-1 text-primary hover:underline";
const chip = "rounded-md border border-line bg-surface-2 px-1.5 py-px font-mono text-xs text-fg";

function CopyLink({ value, children }: { value: string; children: React.ReactNode }) {
  const [copied, setCopied] = React.useState(false);
  return (
    <button
      type="button"
      className={linkClass}
      onClick={async () => {
        if (!(await copyText(value))) {
          toast.error("Could not copy. Select the text and copy it by hand.");
          return;
        }
        setCopied(true);
        setTimeout(() => setCopied(false), 1500);
      }}
    >
      {copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
      {copied ? "Copied" : children}
    </button>
  );
}

function Open({ path, children }: { path: string; children: React.ReactNode }) {
  return (
    <a href={`${adminUrl}/${path}`} target="_blank" rel="noreferrer" className={linkClass}>
      {children} <ArrowUpRight className="size-3.5" />
    </a>
  );
}

function Step({ n, title, children }: { n: number; title: string; children?: React.ReactNode }) {
  return (
    <li className="flex gap-3 px-3.5 py-3">
      <span className="mt-px flex size-5 flex-none items-center justify-center rounded-full border border-line-strong text-xs text-muted-foreground tabular-nums">{n}</span>
      <div className="flex min-w-0 flex-col gap-1.5">
        <span className="font-medium text-fg">{title}</span>
        {children}
      </div>
    </li>
  );
}

/** What to set up in the Tailscale admin console before connecting, as a short checklist. */
export function TailscaleSetupSteps({ tag = "tag:serve", authType = "oauth" }: { tag?: string; authType?: "oauth" | "apikey" }) {
  return (
    <ol className="flex flex-col divide-y divide-line rounded-xl border border-line text-sm leading-relaxed text-fg-2">
      <Step n={1} title="Add the tag to your policy">
        <span className="flex flex-wrap gap-x-4 gap-y-1">
          <CopyLink value={`${tagOwnersSnippet(tag)},\n${grantsSnippet(tag)}`}>Copy policy lines</CopyLink>
          <Open path="acls">Open Access controls</Open>
        </span>
        <span className="text-xs text-muted-foreground">
          Merge them into your <span className={chip}>tagOwners</span> and <span className={chip}>grants</span>. The grants line lets servers reach each other; skip it if your
          policy allows all traffic.
        </span>
      </Step>
      {authType === "oauth" ? (
        <Step n={2} title="Create an OAuth client">
          <Open path="settings/trust-credentials">Open Trust credentials</Open>
          <span className="text-xs text-muted-foreground">
            Scopes <span className={chip}>auth_keys</span> and <span className={chip}>devices:core</span>, both write, both with the tag <span className={chip}>{tag}</span>.
          </span>
        </Step>
      ) : (
        <Step n={2} title="Generate an API access key">
          <Open path="settings/keys">Open Keys</Open>
          <span className="text-xs text-muted-foreground">It expires after at most 90 days. Serve then shows an error here, and you paste a new key.</span>
        </Step>
      )}
      <Step n={3} title={authType === "oauth" ? "Paste the client id and secret below" : "Paste the key below"} />
    </ol>
  );
}
