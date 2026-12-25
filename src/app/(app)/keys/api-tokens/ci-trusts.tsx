"use client";

import * as React from "react";
import { FileCode, GitBranch, Plus, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge, Card, CardHeader, CopyButton, EmptyState, TimeAgo } from "@/components/ui/misc";
import { Dialog, DialogBody, DialogClose, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { useConfirm } from "@/components/ui/confirm";
import { TokenAccess } from "@/components/token-access";
import { useAction } from "@/hooks/use-action";
import { normalizeGrants, type TokenGrant } from "@/lib/api-scopes";
import { CI_PROVIDERS, type CiProvider, ciRepository, ciWorkflow } from "@/lib/ci-login";
import { createCiTrust, deleteCiTrust } from "@/server/actions/org";
import { GrantBadges, type Project } from "./tokens-view";

export type CiTrustRow = {
  id: string;
  provider: CiProvider;
  host: string | null;
  repository: string;
  branch: string | null;
  environment: string | null;
  scopes: string[];
  projectIds: string[] | null;
  userName: string;
  lastUsedAt: string | null;
  createdAt: string;
};

type WorkflowOf = Pick<CiTrustRow, "id" | "provider" | "branch" | "environment">;

const FILE: Record<CiProvider, string> = { github: ".github/workflows/deploy.yml", gitlab: ".gitlab-ci.yml" };

/** Repositories whose CI signs in by itself: a token for an hour, nothing saved in the repository. */
export function CiTrusts({
  trusts,
  projects,
  allowed,
  limitedToProjects,
  baseUrl,
}: {
  trusts: CiTrustRow[];
  projects: Project[];
  allowed: TokenGrant[];
  limitedToProjects: boolean;
  baseUrl: string;
}) {
  const confirm = useConfirm();
  const remove = useAction(deleteCiTrust);
  // The dialog stays filled while it closes; a new key starts it fresh.
  const [dialog, setDialog] = React.useState<{ key: number; open: boolean; shown: WorkflowOf | null }>({ key: 0, open: false, shown: null });
  const show = (shown: WorkflowOf | null) => setDialog((d) => ({ key: d.key + 1, open: true, shown }));

  return (
    <Card className="overflow-hidden">
      <CardHeader
        title="CI sign-in"
        description="GitHub Actions and GitLab CI sign in by themselves, with no token saved in the repository."
        actions={
          <Button size="sm" onClick={() => show(null)}>
            <Plus /> Add repository
          </Button>
        }
      />
      {trusts.length === 0 ? (
        <EmptyState icon={<GitBranch />} title="No repositories" description="Each job of a repository you add gets its own token for one hour." />
      ) : (
        <div className="divide-y divide-line">
          {trusts.map((t) => {
            const names = t.projectIds?.length ? t.projectIds.map((id) => projects.find((p) => p.id === id)?.name ?? "Deleted project").join(", ") : "All projects";
            return (
              <div key={t.id} className="flex flex-col gap-3 px-5 py-4 @2xl/page:flex-row @2xl/page:items-center @2xl/page:gap-4">
                <div className="flex min-w-0 flex-1 flex-col gap-1.5">
                  <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
                    <span className="min-w-0 text-sm font-medium break-all text-fg">{t.repository}</span>
                    <span className="text-xs text-muted-foreground">{t.host ? `${CI_PROVIDERS[t.provider].label} on ${t.host}` : CI_PROVIDERS[t.provider].label}</span>
                  </div>
                  <GrantBadges scopes={t.scopes} />
                  <span className="text-xs break-words text-muted-foreground">
                    {t.branch ? `Only ${t.branch}` : "Any branch or tag"}
                    {t.environment && ` · environment ${t.environment}`} · {names}
                  </span>
                  <span className="text-xs text-faint">
                    Added by {t.userName} <TimeAgo date={t.createdAt} />
                  </span>
                </div>
                <div className="flex flex-none items-center gap-1">
                  <span className="mr-auto pr-2 text-xs text-muted-foreground">
                    {t.lastUsedAt ? (
                      <>
                        Used <TimeAgo date={t.lastUsedAt} />
                      </>
                    ) : (
                      <Badge>Never used</Badge>
                    )}
                  </span>
                  <Button size="sm" variant="ghost" onClick={() => show(t)}>
                    <FileCode /> Workflow
                  </Button>
                  <Button
                    size="icon-sm"
                    variant="ghost"
                    aria-label={`Remove ${t.repository}`}
                    onClick={async () => {
                      if (
                        await confirm({
                          title: `Remove ${t.repository}?`,
                          description: "Its CI jobs can no longer sign in. Tokens of jobs that run now stop working right away.",
                          confirmLabel: "Remove",
                          danger: true,
                        })
                      )
                        remove.run(t.id);
                    }}
                  >
                    <Trash2 />
                  </Button>
                </div>
              </div>
            );
          })}
        </div>
      )}
      <CiDialog
        key={dialog.key}
        open={dialog.open}
        shown={dialog.shown}
        onOpenChange={(open) => setDialog((d) => ({ ...d, open }))}
        projects={projects}
        allowed={allowed}
        limitedToProjects={limitedToProjects}
        baseUrl={baseUrl}
      />
    </Card>
  );
}

function CiDialog({
  open,
  shown,
  onOpenChange,
  projects,
  allowed,
  limitedToProjects,
  baseUrl,
}: {
  open: boolean;
  /** Show this one's workflow instead of the form. */
  shown: WorkflowOf | null;
  onOpenChange: (open: boolean) => void;
  projects: Project[];
  allowed: TokenGrant[];
  limitedToProjects: boolean;
  baseUrl: string;
}) {
  const [provider, setProvider] = React.useState<CiProvider>("github");
  const [host, setHost] = React.useState("");
  const [repository, setRepository] = React.useState("");
  const [branch, setBranch] = React.useState("main");
  const [environment, setEnvironment] = React.useState("");
  const [grants, setGrants] = React.useState<TokenGrant[]>(() => (["projects.view", "logs.view", "services.deploy"] as TokenGrant[]).filter((s) => allowed.includes(s)));
  const [restrict, setRestrict] = React.useState(limitedToProjects);
  const [projectIds, setProjectIds] = React.useState<string[]>([]);
  const [made, setMade] = React.useState<WorkflowOf | null>(shown);
  const create = useAction(
    () =>
      createCiTrust({
        provider,
        host: host || null,
        repository,
        branch: branch || null,
        environment: environment || null,
        scopes: normalizeGrants(grants),
        projectIds: restrict ? projectIds : null,
      }),
    { onSuccess: (d) => setMade({ id: d.id, provider, branch: branch.trim() || null, environment: environment.trim() || null }) },
  );
  const canCreate = ciRepository(repository).includes("/") && grants.length > 0 && (!restrict || projectIds.length > 0);
  const workflow = made && ciWorkflow(made, baseUrl);

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent size="lg">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (made) onOpenChange(false);
            else if (canCreate) void create.run();
          }}
        >
          <DialogHeader
            title={made ? "Add this to the repository" : "Add repository"}
            description={made ? `Put it in ${FILE[made.provider]} and change my-app to your service.` : "Its CI jobs get a token for one hour, with these permissions."}
          />
          <DialogBody className="flex flex-col gap-5">
            {workflow ? (
              <div className="relative">
                <pre className="scrollbar-thin max-h-[55vh] overflow-auto rounded-xl bg-log-bg p-3.5 pr-12 font-mono text-xs leading-relaxed text-log-fg">{workflow}</pre>
                <CopyButton value={workflow} className="absolute top-2 right-2" />
              </div>
            ) : (
              <>
                <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                  <Field label="CI">
                    <Select
                      value={provider}
                      onValueChange={(v) => setProvider(v as CiProvider)}
                      options={(Object.keys(CI_PROVIDERS) as CiProvider[]).map((p) => ({ value: p, label: CI_PROVIDERS[p].label }))}
                    />
                  </Field>
                  <Field label="Own server" optional>
                    <Input value={host} onChange={(e) => setHost(e.target.value)} placeholder={CI_PROVIDERS[provider].host} maxLength={253} />
                  </Field>
                </div>
                <Field label="Repository">
                  <Input value={repository} onChange={(e) => setRepository(e.target.value)} required autoFocus placeholder="acme/web" maxLength={500} />
                </Field>
                <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                  <Field label="Branch" description="Empty: any branch or tag. release/* and refs/tags/v* work too.">
                    <Input value={branch} onChange={(e) => setBranch(e.target.value)} placeholder="Any" maxLength={255} />
                  </Field>
                  <Field label="Environment" optional description={`Only jobs in this ${provider === "github" ? "GitHub" : "GitLab"} environment.`}>
                    <Input value={environment} onChange={(e) => setEnvironment(e.target.value)} placeholder="Any" maxLength={255} />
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
            {!made && <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>}
            <Button type="submit" variant="primary" size="sm" loading={create.pending} disabled={!made && !canCreate}>
              {made ? "Done" : "Add repository"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
