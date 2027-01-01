import * as React from "react";
import useSWR from "swr";
import { typedServiceName } from "@/lib/service-name";
import { useRouter } from "@/lib/navigation";
import { ChevronRight, GitBranch, KeyRound, Lock, Search } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input, InputGroup } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Badge } from "@/components/ui/misc";
import { useAction, showError } from "@/hooks/use-action";
import { createAppService, createComposeService } from "@/actions/services";
import { fetchBranches, fetchRepositories } from "@/actions/integrations";
import { cn } from "@/lib/utils";
import { parseEnv } from "@/lib/env";
import { GithubMark } from "@/components/github-mark";
import { NixpacksHint } from "@/components/nixpacks-hint";
import { type Props, type GitAccess, FormShell, gitProviderNames, EnvTextarea } from "./form-parts";

export function repoName(url: string) {
  return (
    url
      .replace(/\.git$/, "")
      .split(/[/:]/)
      .filter(Boolean)
      .pop() ?? ""
  );
}

export function GitForm({ props, onBack, access }: { props: Props; onBack: () => void; access?: GitAccess }) {
  const router = useRouter();
  // The kind of access picked on the first page narrows the accounts offered; a link from an app keeps them all.
  const usable = props.credentials.filter((c) => (access === "key" ? c.provider === "ssh" : access === "account" ? c.provider !== "ssh" : !access));
  const preferred = usable.find((c) => c.provider === "github-app") ?? usable[0];
  const initial = props.initialGit;
  const [credentialId, setCredentialId] = React.useState<string>(
    initial
      ? initial.credentialId && props.credentials.some((c) => c.id === initial.credentialId)
        ? initial.credentialId
        : "public"
      : access === "public"
        ? "public"
        : access
          ? (preferred?.id ?? "")
          : (preferred?.id ?? "public"),
  );
  const missing = access === "key" || access === "account" ? !usable.length : false;
  // No login of that kind yet: the server looks for one with access, else clones it as public.
  const sentLogin = missing ? undefined : credentialId === "public" ? null : credentialId;
  const [query, setQuery] = React.useState("");
  const [repository, setRepository] = React.useState(initial?.repository ?? "");
  const [branch, setBranch] = React.useState(initial?.branch ?? "main");
  const [branches, setBranches] = React.useState<string[]>([]);
  const [name, setName] = React.useState("");
  const [builder, setBuilder] = React.useState(initial?.builder === "compose" ? "compose" : "auto");
  /** "compose": the repository's compose file, deployed as a stack instead of one built image. */
  const compose = builder === "compose";
  // From an app in a folder of the repository: its compose file is likely next to it.
  const [composePath, setComposePath] = React.useState(() => {
    const dir = (initial?.rootDir ?? "").replace(/^\/+|\/+$/g, "");
    return dir && !dir.split("/").includes("..") ? `${dir}/docker-compose.yml` : "docker-compose.yml";
  });
  const [rootDir, setRootDir] = React.useState("/");
  const [port, setPort] = React.useState("");
  const [env, setEnv] = React.useState("");
  const [advanced, setAdvanced] = React.useState(false);
  const [buildCommand, setBuildCommand] = React.useState("");
  const [startCommand, setStartCommand] = React.useState("");
  const cred = props.credentials.find((c) => c.id === credentialId);
  const canList = cred && cred.provider !== "ssh";

  const { data: repoData } = useSWR(canList ? ["repos", credentialId] : null, async () => {
    const res = await fetchRepositories(credentialId);
    if (!res.ok) {
      showError(res.error);
      return [];
    }
    return res.data;
  });
  const repos = canList ? (repoData ?? null) : null;

  const loadBranches = React.useCallback(
    // `preferred`: the branch just picked with the repository; `branch` is still the old one here.
    async (repo: string, preferred = branch) => {
      if (!repo.trim()) return;
      const res = await fetchBranches(repo, credentialId === "public" ? null : credentialId);
      if (res.ok) {
        setBranches(res.data);
        if (res.data.length && !res.data.includes(preferred)) setBranch(res.data.includes("main") ? "main" : res.data.includes("master") ? "master" : res.data[0]);
      }
    },
    [credentialId, branch],
  );

  const { run, pending } = useAction(createAppService, {
    refresh: false,
    onSuccess: (d) => router.push(`/projects/${props.projectId}/services/${d.id}`),
  });
  const stack = useAction(createComposeService, {
    refresh: false,
    onSuccess: (d) => router.push(`/projects/${props.projectId}/services/${d.id}`),
  });

  const filtered = (repos ?? []).filter((r) => r.fullName.toLowerCase().includes(query.toLowerCase())).slice(0, 8);
  const listed = repos?.find((r) => r.cloneUrl === repository) ?? null;
  // A repository from a link stays chosen even when the list is loading or does not include it.
  const selectedRepo =
    listed ??
    (repository && repository === initial?.repository
      ? { fullName: repository.replace(/^https?:\/\/[^/]+\//, "").replace(/\.git$/, ""), private: false, defaultBranch: null as string | null }
      : null);

  return (
    <FormShell
      title={
        access === "public"
          ? "Add a public repository"
          : access === "key"
            ? "Add a private repository"
            : access === "account"
              ? "Add a repository from your account"
              : "Add a Git repository"
      }
      description={<>The server clones the repository, {compose ? "then runs every service of its compose file." : "builds an image and deploys it with zero downtime."}</>}
      onBack={onBack}
      onSubmit={() =>
        compose
          ? stack.run({
              projectId: props.projectId,
              environmentId: props.environmentId,
              serverId: props.serverId,
              name: name || repoName(repository) || "stack",
              mode: "git",
              path: composePath.trim().replace(/^\/+/, "") || "docker-compose.yml",
              source: { repository, branch, credentialId: sentLogin },
              envVars: parseEnv(env),
            })
          : run({
              projectId: props.projectId,
              environmentId: props.environmentId,
              serverId: props.serverId,
              name: name || repoName(repository) || "app",
              source: { type: "git", repository, branch, credentialId: sentLogin },
              build: { builder: builder as "auto", rootDir, buildCommand: buildCommand || null, startCommand: startCommand || null },
              port: port ? Number(port) : null,
              envVars: parseEnv(env),
            })
      }
      footer={
        <Button type="submit" variant="primary" size="sm" loading={pending || stack.pending} disabled={!repository.trim() || (!missing && !credentialId)}>
          {compose ? "Create stack" : "Create service"}
        </Button>
      }
    >
      {access !== "public" && !missing && (
        <Field label={access === "key" ? "Deploy key" : access === "account" ? "Account" : "Access"}>
          <Select
            value={credentialId}
            onValueChange={setCredentialId}
            options={[
              ...(access ? [] : [{ value: "public", label: "Public repository", description: "No credentials needed" }]),
              ...usable.map((c) => ({
                value: c.id,
                label: c.name,
                description:
                  c.provider === "github-app"
                    ? "GitHub App · deploys on push"
                    : c.provider === "ssh"
                      ? "SSH deploy key"
                      : `${gitProviderNames[c.provider] ?? c.provider} ${c.oauth ? "OAuth" : "token"} · deploys on push`,
              })),
            ]}
          />
        </Field>
      )}
      {missing && (
        <a href="/integrations/git" className="flex items-center gap-3 rounded-xl border border-line bg-surface-2 px-3.5 py-3 text-sm transition-colors hover:border-line-strong">
          <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-fg text-bg">
            {access === "key" ? <KeyRound className="size-4" /> : <GithubMark className="size-4" />}
          </span>
          <span className="flex flex-1 flex-col">
            <span className="font-medium text-fg">{access === "key" ? "Add a deploy key first" : "Connect a Git account first"}</span>
            <span className="text-xs text-muted-foreground">
              {access === "key"
                ? "In Git providers, create an SSH key and add its public key to the repository as a deploy key."
                : "A public repository works without one. Connect GitHub, GitLab, Gitea or Bitbucket for private repositories and deploys on push."}
            </span>
          </span>
          <ChevronRight className="size-4 text-faint" />
        </a>
      )}
      {!access && !props.credentials.some((c) => c.provider === "github-app") && (
        <a
          href="/integrations/git"
          className="-mt-2 flex items-center gap-3 rounded-xl border border-line bg-surface-2 px-3.5 py-3 text-sm transition-colors hover:border-line-strong"
        >
          <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-fg text-bg">
            <GithubMark className="size-4" />
          </span>
          <span className="flex flex-1 flex-col">
            <span className="font-medium text-fg">Connect GitHub</span>
            <span className="text-xs text-muted-foreground">Browse private repositories and deploy automatically on every push.</span>
          </span>
          <ChevronRight className="size-4 text-faint" />
        </a>
      )}

      {canList && (
        <Field label="Repository">
          {selectedRepo ? (
            <div className="flex items-center gap-3 rounded-xl border border-primary/40 bg-primary-soft/30 px-3.5 py-3">
              <span className="flex size-9 flex-none items-center justify-center rounded-lg bg-surface ring-1 ring-line">
                <GitBranch className="size-4 text-muted-foreground" />
              </span>
              <div className="flex min-w-0 flex-1 flex-col">
                <span className="flex items-center gap-1.5 text-sm font-medium text-fg">
                  <span className="truncate">{selectedRepo.fullName}</span>
                  {selectedRepo.private && <Lock className="size-3 flex-none text-faint" />}
                </span>
                {selectedRepo.defaultBranch && <span className="text-xs text-muted-foreground">Default branch {selectedRepo.defaultBranch}</span>}
              </div>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={() => {
                  // Forget the choice, and the fields filled from it.
                  setName((n) => (n === repoName(selectedRepo.fullName) ? "" : n));
                  setRepository("");
                  setBranch("main");
                  setBranches([]);
                  setQuery("");
                }}
              >
                Change
              </Button>
            </div>
          ) : (
            <div className="overflow-hidden rounded-xl border border-line">
              <div className="flex items-center gap-2 border-b border-line bg-surface-2 px-3 focus-within:ring-2 focus-within:ring-[var(--ring)] focus-within:ring-inset">
                <Search className="size-3.5 text-faint" />
                <input
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  aria-label="Search repositories"
                  placeholder="Search repositories"
                  className="h-9 flex-1 bg-transparent text-sm outline-none placeholder:text-faint"
                />
              </div>
              <div className="max-h-64 divide-y divide-line overflow-y-auto scrollbar-thin">
                {repos === null && <div className="px-3 py-3 text-sm text-muted-foreground">Loading repositories…</div>}
                {repos?.length === 0 && <div className="px-3 py-3 text-sm text-muted-foreground">No repositories found.</div>}
                {filtered.map((r) => (
                  <button
                    key={r.fullName}
                    type="button"
                    onClick={() => {
                      setRepository(r.cloneUrl);
                      setBranch(r.defaultBranch);
                      setName((n) => n || repoName(r.fullName));
                      void loadBranches(r.cloneUrl, r.defaultBranch);
                    }}
                    className={cn(
                      "flex w-full items-center gap-2.5 px-3 py-2.5 text-left text-sm transition-colors hover:bg-hover",
                      repository === r.cloneUrl && "bg-primary-soft",
                    )}
                  >
                    <GitBranch className="size-3.5 text-faint" />
                    <span className="flex-1 truncate text-fg-2">{r.fullName}</span>
                    {r.private && <Lock className="size-3 text-faint" />}
                    {repository === r.cloneUrl && <Badge tone="info">Selected</Badge>}
                  </button>
                ))}
              </div>
            </div>
          )}
        </Field>
      )}

      {!canList && (
        <Field label="Repository URL" description="HTTPS or SSH URL, or owner/repo for GitHub.">
          <Input
            value={repository}
            onChange={(e) => setRepository(e.target.value)}
            onBlur={() => {
              setName((n) => n || repoName(repository));
              void loadBranches(repository);
            }}
            placeholder={access === "key" ? "git@github.com:owner/repo.git" : "https://github.com/vercel/next.js"}
            required
            className="font-mono text-sm"
          />
        </Field>
      )}

      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        <Field label="Branch">
          {branches.length ? (
            <Select value={branch} onValueChange={setBranch} options={branches.map((b) => ({ value: b, label: b }))} />
          ) : (
            <Input value={branch} onChange={(e) => setBranch(e.target.value)} required className="font-mono text-sm" />
          )}
        </Field>
        <Field label="Service name">
          <Input value={name} onChange={(e) => setName(typedServiceName(e.target.value))} placeholder={repoName(repository) || "web"} />
        </Field>
      </div>

      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        <Field label="Builder" description={builder === "nixpacks" && !props.nixpacks ? <NixpacksHint /> : undefined}>
          <Select
            value={builder}
            onValueChange={setBuilder}
            options={[
              { value: "auto", label: "Automatic", description: "Dockerfile if present, otherwise detect" },
              { value: "dockerfile", label: "Dockerfile" },
              { value: "compose", label: "Docker Compose", description: "Run the repository's compose file" },
              { value: "nixpacks", label: "Nixpacks", description: props.nixpacks ? "Installed" : "Not installed yet" },
              { value: "railpack", label: "Railpack", description: "Detects the language and builds with BuildKit" },
              { value: "buildpacks", label: "Cloud Native Buildpacks", description: "Builds with heroku/builder:24" },
              { value: "static", label: "Static site", description: "Served by nginx" },
            ]}
          />
        </Field>
        {compose ? (
          <Field label="Compose file" description="Path in the repository. compose.yaml and similar names are found too.">
            <Input value={composePath} onChange={(e) => setComposePath(e.target.value)} placeholder="docker-compose.yml" className="font-mono text-sm" />
          </Field>
        ) : (
          <Field label="Port" optional description="Detected automatically when empty.">
            <Input value={port} onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))} placeholder="3000" inputMode="numeric" />
          </Field>
        )}
      </div>
      {compose && (
        <p className="-mt-2 text-xs text-muted-foreground">
          Every service in the file runs as its own container, and each one is shown on the service page. Add domains after the first deploy.
        </p>
      )}

      {!compose && (
        <button type="button" onClick={() => setAdvanced((a) => !a)} className="flex w-fit items-center gap-1 text-sm font-medium text-primary">
          <ChevronRight className={cn("size-3.5 transition-transform", advanced && "rotate-90")} /> Build options
        </button>
      )}
      {advanced && !compose && (
        <div className="grid grid-cols-1 animate-rise gap-4 sm:grid-cols-2">
          <Field label="Root directory">
            <InputGroup prefix="/">
              <Input value={rootDir.replace(/^\//, "")} onChange={(e) => setRootDir(`/${e.target.value.replace(/^\//, "")}`)} placeholder="apps/web" />
            </InputGroup>
          </Field>
          <Field label="Build command" optional>
            <Input value={buildCommand} onChange={(e) => setBuildCommand(e.target.value)} placeholder="npm run build" className="font-mono text-sm" />
          </Field>
          <Field label="Start command" optional className="sm:col-span-2">
            <Input value={startCommand} onChange={(e) => setStartCommand(e.target.value)} placeholder="npm start" className="font-mono text-sm" />
          </Field>
        </div>
      )}

      <EnvTextarea value={env} onChange={setEnv} />
    </FormShell>
  );
}
