import * as React from "react";
import { useRouter } from "@/lib/navigation";
import { ArrowRightLeft, Check, RefreshCw, Server as ServerIcon, TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardBody, CardHeader, TimeAgo } from "@/components/ui/misc";
import { Field } from "@/components/ui/field";
import { Select } from "@/components/ui/select";
import { SwitchRow } from "@/components/ui/switch";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { moveService } from "@/actions/services";
import { cn } from "@/lib/utils";
import type { RepoWebhook } from "@/lib/service-types";
import { registerServiceWebhook, removeServiceWebhook } from "@/actions/integrations";
import type { Props } from "./service-settings";

export type Source =
  | { type: "git"; repository: string; branch: string; credentialId?: string | null; webhook?: RepoWebhook | null; commitStatuses?: boolean; githubDeployments?: boolean }
  | { type: "image"; image: string; registryId: string | null; registryUsername: string | null; hasPassword: boolean }
  | { type: "dockerfile"; content: string }
  | { type: "upload" };

export function ServerCard({ service, server, servers }: { service: Props["service"]; server: Props["server"]; servers: Props["servers"] }) {
  const router = useRouter();
  const confirm = useConfirm();
  const others = servers.filter((s) => s.id !== server.id);
  const [target, setTarget] = React.useState<string | null>(null);
  const move = useAction((force: boolean) => moveService(service.id, target!, { force }), {
    onSuccess: () => {
      setTarget(null);
      router.refresh();
    },
  });
  const to = servers.find((s) => s.id === target);
  return (
    <Card id="server" className="scroll-mt-6">
      <CardHeader title="Server" description="The machine this service runs on." />
      <CardBody className="flex flex-col gap-4 py-5">
        <div className="flex items-center gap-3">
          <span className={cn("flex size-9 flex-none items-center justify-center rounded-lg", server.isLocal ? "bg-fg text-bg" : "bg-surface-2 text-fg-2 ring-1 ring-line")}>
            <ServerIcon className="size-4" />
          </span>
          <div className="flex min-w-0 flex-col">
            <span className="truncate text-sm font-medium text-fg">{server.name}</span>
            <span className="truncate font-mono text-xs text-muted-foreground">{server.isLocal ? "The server this dashboard runs on" : server.host}</span>
          </div>
        </div>
        {!service.isPreview && others.length > 0 && (
          <div className="flex flex-col gap-2 border-t border-line pt-4 sm:flex-row sm:items-end">
            <Field label="Move to" className="min-w-0 flex-1">
              <Select
                value={target}
                onValueChange={setTarget}
                placeholder="Choose a server"
                options={others.map((s) => ({
                  value: s.id,
                  label: s.isLocal ? `${s.name} (this server)` : s.name,
                  description: s.isLocal ? "Where this dashboard runs" : s.host,
                  disabled: !s.isLocal && s.status !== "ready",
                }))}
              />
            </Field>
            <Button
              disabled={!target}
              loading={move.pending}
              onClick={async () => {
                if (!to) return;
                const isDb = service.type === "database";
                const ok = await confirm({
                  title: `Move ${service.name} to ${to.name}?`,
                  description: isDb
                    ? `The database starts empty on ${to.name}. Its data stays in a volume on ${server.name}. Back it up first and restore the backup after the move.`
                    : `The containers on ${server.name} stop and deploy again on ${to.name}. Expect a short downtime. Volumes are not copied, and domains pointing at ${server.name} must be pointed at ${to.name}.`,
                  confirmLabel: isDb ? "Move without data" : "Move service",
                  danger: isDb,
                });
                if (ok) await move.run(isDb);
              }}
            >
              <ArrowRightLeft /> Move
            </Button>
          </div>
        )}
      </CardBody>
    </Card>
  );
}

const PROVIDER_NAMES: Record<string, string> = {
  github: "GitHub",
  "github-app": "GitHub",
  gitlab: "GitLab",
  gitea: "Gitea or Forgejo",
  bitbucket: "Bitbucket",
  "bitbucket-dc": "Bitbucket",
};

/** Report deployments on their commits: needs a git connection that can write commit statuses. */
export function CommitStatusRow({
  credentialId,
  credentials,
  checked,
  onChange,
}: {
  credentialId: string;
  credentials: Props["credentials"];
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  const provider = credentials.find((c) => c.id === credentialId)?.provider;
  const name = provider ? PROVIDER_NAMES[provider] : undefined;
  const description =
    credentialId === "public"
      ? "Needs a git connection under Access: a public repository gives no token to report with."
      : !name
        ? "A deploy key cannot report to the provider. Use a token, an OAuth connection or the GitHub App."
        : `Each deployment shows as a check on its commit and pull request in ${name}: building, deployed or failed, with a link to the deployment.`;
  return <SwitchRow title="Report deployments on commits" description={description} checked={checked && !!name} disabled={!name} onCheckedChange={onChange} />;
}

export function GitProblem({ text }: { text?: string | null }) {
  if (!text) return null;
  return (
    <p className="flex gap-2 rounded-xl border border-warn/25 bg-warn-soft px-3.5 py-2.5 text-xs leading-relaxed text-fg-2">
      <TriangleAlert className="mt-px size-3.5 flex-none text-warn" />
      <span>{text} Serve tries again with a later deployment.</span>
    </p>
  );
}

const hookProviderNames: Record<string, string> = { github: "GitHub", gitlab: "GitLab", gitea: "Gitea", bitbucket: "Bitbucket", "bitbucket-dc": "Bitbucket" };

/** Status of the repository webhook Serve manages through the provider API. */
export function RepoWebhookStatus({ serviceId, webhook }: { serviceId: string; webhook: RepoWebhook | null }) {
  const register = useAction(() => registerServiceWebhook(serviceId));
  const remove = useAction(() => removeServiceWebhook(serviceId));
  const name = webhook ? hookProviderNames[webhook.provider] : "the provider";
  if (webhook?.id) {
    return (
      <div className="flex flex-wrap items-center gap-3 rounded-xl bg-ok-soft px-3.5 py-3 text-sm text-fg-2">
        <Check className="size-4 shrink-0 text-ok" />
        <span className="min-w-0 flex-1">
          Registered on {name} · hook <span className="font-mono">#{webhook.id.replace(/[{}]/g, "").slice(0, 12)}</span> · <TimeAgo date={webhook.createdAt} />
        </span>
        <Button size="sm" variant="ghost" onClick={() => register.run()} loading={register.pending}>
          <RefreshCw /> Re-register
        </Button>
        <Button size="sm" variant="ghost" onClick={() => remove.run()} loading={remove.pending}>
          Remove
        </Button>
      </div>
    );
  }
  return (
    <div className="flex flex-wrap items-center gap-3 rounded-xl bg-warn-soft px-3.5 py-3 text-sm text-fg-2">
      <TriangleAlert className="size-4 shrink-0 text-warn" />
      <span className="min-w-0 flex-1">
        {webhook?.error ? (
          <>
            Could not add the webhook on {name}: {webhook.error}
          </>
        ) : (
          "Deploy on push is not set up on the repository yet."
        )}
      </span>
      <Button size="sm" onClick={() => register.run()} loading={register.pending}>
        <RefreshCw /> {webhook?.error ? "Retry" : "Register webhook"}
      </Button>
    </div>
  );
}
