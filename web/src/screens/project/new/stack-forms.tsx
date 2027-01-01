import * as React from "react";
import { typedServiceName } from "@/lib/service-name";
import { useRouter } from "@/lib/navigation";
import { TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input, Textarea } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Badge } from "@/components/ui/misc";
import { CodeEditor } from "@/components/code-editor";
import { useAction } from "@/hooks/use-action";
import { createComposeService } from "@/actions/services";
import { planStackAction, upStack } from "@/actions/stacks";
import type { StackPlan } from "@/lib/api-types";
import { parseEnvFile } from "@/lib/env-file";
import { cn } from "@/lib/utils";
import { type Props, FormShell } from "./form-parts";
import { repoName } from "./git-form";

const sampleCompose = `services:
  web:
    image: nginx:alpine
    volumes:
      - web-data:/usr/share/nginx/html
volumes:
  web-data:
`;

const sampleStack = `name: my-stack
services:
  db:
    database: postgres:18
  web:
    image: nginx:alpine
    port: 80
    env:
      DATABASE_URL: \${{ db.DATABASE_URL }}
`;

/**
 * A serve-compose.yml pasted in: checked against the environment (what each service would get),
 * then applied and deployed in order. Files it names (env_file, compose) are pasted below it.
 */
export function StackForm({ props, onBack }: { props: Props; onBack: () => void }) {
  const router = useRouter();
  const [text, setText] = React.useState(sampleStack);
  const [dotenv, setDotenv] = React.useState("");
  const [files, setFiles] = React.useState<Record<string, string>>({});
  const [plan, setPlan] = React.useState<StackPlan | null>(null);
  const parsed = parseEnvFile(dotenv);
  const input = () => ({ text, values: "values" in parsed ? parsed.values : {}, files, folder: "stack" });
  const check = useAction(planStackAction, { refresh: false, onSuccess: (p) => setPlan(p) });
  const apply = useAction(upStack, {
    refresh: false,
    onSuccess: () => router.push(`/projects/${props.projectId}?env=${encodeURIComponent(props.environmentName)}`),
  });
  // A changed file needs a new check before it is applied.
  const edit = (f: (v: string) => void) => (v: string) => {
    f(v);
    setPlan(null);
  };
  const wanted = plan?.needs.files ?? [];
  const missing = (plan?.needs.variables ?? []).filter((v) => !("values" in parsed && v in parsed.values) && !new RegExp(`\\$\\{${v}:?-`).test(text));
  return (
    <FormShell
      title="Add a stack"
      description="Services, databases and how they connect, from one serve-compose.yml. The serve compose up command of the CLI reads the same file."
      onBack={onBack}
      onSubmit={() => (plan?.ready ? apply.run(props.environmentId, input(), { dashboard: true }) : check.run(props.environmentId, input(), { dashboard: true }))}
      footer={
        plan?.ready ? (
          <Button type="submit" variant="primary" size="sm" loading={apply.pending}>
            Create and deploy
          </Button>
        ) : (
          <Button type="submit" variant="primary" size="sm" loading={check.pending}>
            Check
          </Button>
        )
      }
    >
      <Field label="serve-compose.yml">
        <CodeEditor value={text} onChange={edit(setText)} minRows={14} aria-label="serve-compose.yml" />
      </Field>
      <Field label="Values for ${VAR}" description="KEY=value lines, like a .env file next to serve-compose.yml." error={"error" in parsed ? parsed.error : null} optional>
        <Textarea value={dotenv} onChange={(e) => edit(setDotenv)(e.target.value)} rows={3} placeholder="API_SECRET=..." className="font-mono text-sm" />
      </Field>
      {wanted.map((path) => (
        <Field key={path} label={path} description="The file names it: paste its content.">
          <CodeEditor value={files[path] ?? ""} onChange={edit((v) => setFiles((f) => ({ ...f, [path]: v })))} minRows={4} aria-label={path} />
        </Field>
      ))}
      {plan && <StackPlanView plan={plan} missing={missing} />}
    </FormShell>
  );
}

function StackPlanView({ plan, missing }: { plan: StackPlan; missing: string[] }) {
  return (
    <div className="flex flex-col gap-2 rounded-xl border border-line p-3 text-sm">
      {plan.errors.map((e) => (
        <p key={e} className="flex gap-2 text-bad">
          <TriangleAlert className="mt-0.5 size-3.5 flex-none" />
          {e}
        </p>
      ))}
      {!!missing.length && <p className="text-muted-foreground">Give a value for {missing.join(", ")} above.</p>}
      {plan.services.map((s) => (
        <div key={s.key} className="flex flex-wrap items-baseline gap-x-2">
          <span className="font-medium text-fg">{s.name}</span>
          <Badge>{s.action === "create" ? "new" : s.action}</Badge>
          <span className="text-faint">
            {s.kind}, deploys in step {s.wave + 1}
            {s.needs.length ? ` after ${s.needs.map((n) => n.on).join(", ")}` : ""}
          </span>
          {!!s.changes.length && <span className="basis-full text-muted-foreground">{s.changes.join("; ")}</span>}
        </div>
      ))}
      {plan.warnings.map((w) => (
        <p key={w} className="text-warn">
          {w}
        </p>
      ))}
    </div>
  );
}

export function ComposeForm({ props, onBack }: { props: Props; onBack: () => void }) {
  const router = useRouter();
  const [mode, setMode] = React.useState<"inline" | "git">("inline");
  const [name, setName] = React.useState("");
  const [content, setContent] = React.useState(sampleCompose);
  const [repository, setRepository] = React.useState("");
  const [branch, setBranch] = React.useState("main");
  const [path, setPath] = React.useState("docker-compose.yml");
  const [credentialId, setCredentialId] = React.useState("public");
  const { run, pending } = useAction(createComposeService, {
    refresh: false,
    onSuccess: (d) => router.push(`/projects/${props.projectId}/services/${d.id}`),
  });
  return (
    <FormShell
      title="Add a Compose stack"
      description="Every compose service joins the private network. Add domains after the first deploy."
      onBack={onBack}
      onSubmit={() =>
        run({
          projectId: props.projectId,
          environmentId: props.environmentId,
          serverId: props.serverId,
          name: name || (mode === "git" ? repoName(repository) : "stack") || "stack",
          mode,
          content,
          path,
          source: mode === "git" ? { repository, branch, credentialId: credentialId === "public" ? null : credentialId } : undefined,
        })
      }
      footer={
        <Button type="submit" variant="primary" size="sm" loading={pending}>
          Create stack
        </Button>
      }
    >
      <div className="grid grid-cols-2 gap-1 rounded-xl bg-sunken p-1">
        {(["inline", "git"] as const).map((m) => (
          <button
            key={m}
            type="button"
            onClick={() => setMode(m)}
            className={cn("h-8 rounded-lg text-sm font-medium transition-all", mode === m ? "bg-surface text-fg" : "text-muted-foreground hover:text-fg")}
          >
            {m === "inline" ? "Paste compose file" : "From Git repository"}
          </button>
        ))}
      </div>
      <Field label="Name">
        <Input value={name} onChange={(e) => setName(typedServiceName(e.target.value))} placeholder="stack" />
      </Field>
      {mode === "inline" ? (
        <Field label="docker-compose.yml">
          <CodeEditor value={content} onChange={setContent} minRows={14} aria-label="docker-compose.yml" />
        </Field>
      ) : (
        <>
          <Field label="Access">
            <Select
              value={credentialId}
              onValueChange={setCredentialId}
              options={[{ value: "public", label: "Public repository" }, ...props.credentials.map((c) => ({ value: c.id, label: c.name }))]}
            />
          </Field>
          <Field label="Repository URL">
            <Input value={repository} onChange={(e) => setRepository(e.target.value)} placeholder="https://github.com/owner/stack" required className="font-mono text-sm" />
          </Field>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field label="Branch">
              <Input value={branch} onChange={(e) => setBranch(e.target.value)} className="font-mono text-sm" />
            </Field>
            <Field label="Compose file path">
              <Input value={path} onChange={(e) => setPath(e.target.value)} className="font-mono text-sm" />
            </Field>
          </div>
        </>
      )}
    </FormShell>
  );
}
