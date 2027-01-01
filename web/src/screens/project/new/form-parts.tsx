import * as React from "react";
import { ArrowLeft, Boxes, ChevronRight, Container, Database, FileCode, Globe, KeyRound, Layers, Plus, Server, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input, Textarea } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Card, CardBody, CardFooter, CardHeader, Badge } from "@/components/ui/misc";
import type { PickerRegistry } from "@/components/image-picker";
import { cn } from "@/lib/utils";
import { parseEnv } from "@/lib/env";
import { GithubMark } from "@/components/github-mark";
import type { DbEngine } from "@/lib/service-types";
import { type VolumeRow, volumeName } from "./volume-rows";
import type { Kind } from "./catalog";

/** How a Git repository is reached: by URL, with an SSH deploy key, or through a connected account. */
export type GitAccess = "public" | "key" | "account";

export type CatalogTemplate = {
  id: string;
  name: string;
  description: string;
  category: string;
  website: string | null;
  popular: boolean;
  hostAccess: boolean;
  custom: boolean;
  iconUrl: string | null;
  note: string | null;
  vars: { key: string; generate?: string; value?: string; publicUrl?: boolean; publicHost?: boolean; serviceUrl?: string; serviceHost?: string; label?: string }[];
};

type ServerOption = { id: string; name: string; host: string; status: string; isLocal: boolean; isDefault?: boolean };

export const gitProviderNames: Record<string, string> = { github: "GitHub", gitlab: "GitLab", gitea: "Gitea", bitbucket: "Bitbucket", "bitbucket-dc": "Bitbucket" };

export type Props = {
  projectId: string;
  environmentId: string;
  /** Servers the organization may deploy to (local first). */
  servers: ServerOption[];
  /** Chosen server; set by the wizard. */
  serverId?: string;
  environmentName: string;
  credentials: { id: string; name: string; provider: string; oauth?: boolean }[];
  /** Saved container registries: the Docker image form lists their images and pulls with their login. */
  registries: PickerRegistry[];
  nixpacks: boolean;
  initialType: string | null;
  /** Server picked in "Deploy to" when the page opens, e.g. the server of the app a link came from. */
  initialServerId?: string | null;
  initialTemplate: string | null;
  /** Git form filled in from a link (an existing app's "deploy its compose file"). */
  initialGit?: { repository: string; branch: string; credentialId: string | null; builder: string | null; rootDir?: string | null } | null;
  templates: CatalogTemplate[];
  /** Data of databases deleted with their volume kept: a new database can start on it. */
  kept?: { id: string; name: string; engine: DbEngine; version: string; serverId: string; serverName: string; createdAt: string }[];
  /** Kept data chosen when the page opens: the database form starts on it. */
  initialKept?: string | null;
  /** Organization admins can manage templates. */
  canManageTemplates: boolean;
  engines: {
    engine: DbEngine;
    label: string;
    versions: string[];
    defaultVersion: string;
    hasUser: boolean;
    hasDatabase: boolean;
    defaultUser: string;
    defaultDatabase: string;
    /** Source of a case-insensitive pattern matching the engine's images (see EngineInfo.imagePattern). */
    imagePattern: string;
  }[];
};

export const starts: { id: Kind; key: string; access?: GitAccess; title: string; body: string; icon: React.ReactNode }[] = [
  { id: "git", key: "git-account", access: "account", title: "Git provider", body: "GitHub, GitLab, Gitea or Bitbucket. Deploys on every push.", icon: <GithubMark /> },
  { id: "git", key: "git-public", access: "public", title: "Public repository", body: "Any public Git URL. No credentials needed.", icon: <Globe /> },
  { id: "git", key: "git-key", access: "key", title: "Private repository", body: "Over SSH with a deploy key. You set the URL and branch.", icon: <KeyRound /> },
  { id: "image", key: "image", title: "Docker image", body: "A ready-made image from Docker Hub or any registry.", icon: <Container /> },
  { id: "dockerfile", key: "dockerfile", title: "Dockerfile", body: "Paste a Dockerfile and Serve builds it; no repository needed.", icon: <FileCode /> },
  { id: "compose", key: "compose", title: "Docker Compose", body: "A multi-container stack from a compose file.", icon: <Layers /> },
  { id: "database", key: "database", title: "Database", body: "PostgreSQL, MySQL, Redis and more, with backups.", icon: <Database /> },
  { id: "stack", key: "stack", title: "Stack", body: "Many services from one serve-compose.yml, deployed in order.", icon: <Boxes /> },
];

/** Right-hand guide shown next to every create form. */
export function NextSteps() {
  const steps = [
    ["Create", "The service is saved. Nothing runs yet."],
    ["Configure", "Add variables, domains, ports and storage if you need them."],
    ["Deploy", "Start it from the service page when you are ready."],
  ];
  return (
    <aside className="flex flex-col gap-3 lg:sticky lg:top-[4.5rem]">
      <Card>
        <CardHeader title="What happens next" />
        <ol className="flex flex-col gap-4 px-5 py-4">
          {steps.map(([title, body], i) => (
            <li key={title} className="flex gap-3">
              <span className="flex size-6 flex-none items-center justify-center rounded-full bg-primary-soft text-xs font-medium text-primary">{i + 1}</span>
              <div className="flex flex-col">
                <span className="text-sm font-medium text-fg">{title}</span>
                <span className="text-xs leading-relaxed text-muted-foreground">{body}</span>
              </div>
            </li>
          ))}
        </ol>
      </Card>
    </aside>
  );
}

export const stepGrid = "grid grid-cols-1 items-start gap-6 lg:grid-cols-[minmax(0,1fr)_300px] animate-rise";

export function FormShell({
  title,
  description,
  onBack,
  children,
  footer,
  onSubmit,
}: {
  title: string;
  description: React.ReactNode;
  onBack: () => void;
  children: React.ReactNode;
  footer: React.ReactNode;
  onSubmit: () => void;
}) {
  return (
    <form
      method="post"
      onSubmit={(e) => {
        e.preventDefault();
        onSubmit();
      }}
    >
      <BackRow onBack={onBack} />
      <div className={stepGrid}>
        <Card>
          <CardHeader title={title} description={description} />
          <CardBody className="flex flex-col gap-5 py-5">{children}</CardBody>
          <CardFooter className="justify-end">{footer}</CardFooter>
        </Card>
        <NextSteps />
      </div>
    </form>
  );
}

export function EnvTextarea({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  const count = parseEnv(value).length;
  return (
    <Field
      label="Environment variables"
      optional
      description={count ? `${count} variable${count === 1 ? "" : "s"} detected. Paste a .env file here.` : "Paste the contents of a .env file. You can edit variables later."}
    >
      <Textarea
        value={value}
        onChange={(e) => onChange(e.target.value)}
        rows={4}
        placeholder={"DATABASE_URL=${{postgres.DATABASE_URL}}\nNODE_ENV=production"}
        className="font-mono text-xs"
        spellCheck={false}
      />
    </Field>
  );
}

/** Persistent storage rows of the create forms: named volumes at container paths. */
export function StorageFields({
  open,
  onOpenChange,
  volumes,
  onChange,
  issue,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  volumes: VolumeRow[];
  onChange: React.Dispatch<React.SetStateAction<VolumeRow[]>>;
  issue: string | null;
}) {
  const setVolume = (i: number, patch: Partial<VolumeRow>) => onChange((all) => all.map((v, j) => (j === i ? { ...v, ...patch } : v)));
  return (
    <>
      <button type="button" onClick={() => onOpenChange(!open)} className="flex w-fit items-center gap-1 text-sm font-medium text-primary" aria-expanded={open}>
        <ChevronRight className={cn("size-3.5 transition-transform", open && "rotate-90")} /> Persistent storage
      </button>
      {open && (
        <div className="flex animate-rise flex-col gap-3">
          <p className="text-xs text-muted-foreground">Paths the image stores data in are kept automatically.</p>
          {volumes.map((v, i) => (
            <div key={i} className="flex items-end gap-2">
              <div className="grid min-w-0 flex-1 grid-cols-1 gap-2 sm:grid-cols-2">
                <Field label={i === 0 ? "Container path" : undefined}>
                  <Input
                    value={v.mountPath}
                    onChange={(e) => setVolume(i, { mountPath: e.target.value })}
                    placeholder="/data"
                    aria-label="Container path"
                    className="font-mono text-sm"
                  />
                </Field>
                <Field label={i === 0 ? "Volume name" : undefined} optional={i === 0}>
                  <Input
                    value={v.name}
                    onChange={(e) => setVolume(i, { name: e.target.value })}
                    placeholder={v.mountPath.trim() ? volumeName(v.mountPath.trim()) : "data"}
                    aria-label="Volume name"
                    className="font-mono text-sm"
                  />
                </Field>
              </div>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-9 flex-none"
                aria-label="Remove"
                onClick={() => onChange((all) => (all.length > 1 ? all.filter((_, j) => j !== i) : [{ mountPath: "", name: "" }]))}
              >
                <Trash2 />
              </Button>
            </div>
          ))}
          <div className="flex flex-wrap items-center gap-3">
            <Button type="button" size="sm" onClick={() => onChange((all) => [...all, { mountPath: "", name: "" }])}>
              <Plus /> Add path
            </Button>
            {issue && <span className="text-xs text-bad">{issue}</span>}
          </div>
        </div>
      )}
    </>
  );
}

export function SectionTitle({ title, description }: { title: string; description: string }) {
  return (
    <div>
      <h2 className="text-base font-medium text-fg">{title}</h2>
      <p className="text-sm text-muted-foreground">{description}</p>
    </div>
  );
}

export const ServerBarContext = React.createContext<React.ReactNode>(null);

/** "All services" on the left, the server picker on the right. */
export function BackRow({ onBack }: { onBack: () => void }) {
  const serverBar = React.useContext(ServerBarContext);
  return (
    // Same columns as the form below, so the picker lines up with the form's right edge.
    <div className={cn(stepGrid, "mb-4")}>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <button type="button" onClick={onBack} className="inline-flex items-center gap-1.5 text-sm text-muted-foreground hover:text-fg">
          <ArrowLeft className="size-3.5" /> All services
        </button>
        {serverBar}
      </div>
    </div>
  );
}

export function ServerBar({ servers, value, onChange }: { servers: Props["servers"]; value: string; onChange: (id: string) => void }) {
  const current = servers.find((s) => s.id === value);
  return (
    <div className="flex items-center gap-2">
      {current && current.status !== "ready" && !current.isLocal && <Badge tone="warn">{current.status === "unreachable" ? "Unreachable" : "Not ready"}</Badge>}
      <span className="hidden items-center gap-1.5 text-sm text-muted-foreground sm:inline-flex">
        <Server className="size-3.5" /> Deploy to
      </span>
      <Select
        size="sm"
        value={value}
        onValueChange={onChange}
        className="w-56"
        options={servers.map((s) => ({
          value: s.id,
          label: s.isLocal ? `${s.name} (this server)` : s.name,
          description: [s.isDefault ? "Default" : null, s.isLocal ? "Where this dashboard runs" : s.host].filter(Boolean).join(" · "),
          disabled: !s.isLocal && s.status !== "ready" && s.status !== "unreachable",
        }))}
      />
    </div>
  );
}
