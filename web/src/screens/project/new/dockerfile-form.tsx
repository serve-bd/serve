import * as React from "react";
import { typedServiceName } from "@/lib/service-name";
import { useRouter } from "@/lib/navigation";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { CodeEditor } from "@/components/code-editor";
import { useAction } from "@/hooks/use-action";
import { createAppService } from "@/actions/services";
import { parseEnv } from "@/lib/env";
import { toVolumes, type VolumeRow, volumeRowsIssue } from "./volume-rows";
import { type Props, FormShell, StorageFields, EnvTextarea } from "./form-parts";

export function DockerfileForm({ props, onBack }: { props: Props; onBack: () => void }) {
  const router = useRouter();
  const [content, setContent] = React.useState(sampleDockerfile);
  const [name, setName] = React.useState("");
  const [port, setPort] = React.useState("");
  const [env, setEnv] = React.useState("");
  const [storage, setStorage] = React.useState(false);
  const [volumes, setVolumes] = React.useState<VolumeRow[]>([{ mountPath: "", name: "" }]);
  const volumesIssue = storage ? volumeRowsIssue(volumes) : null;
  const { run, pending } = useAction(createAppService, {
    refresh: false,
    onSuccess: (d) => router.push(`/projects/${props.projectId}/services/${d.id}`),
  });
  return (
    <FormShell
      title="Build a Dockerfile"
      description={<>The server builds the Dockerfile on every deploy and runs the image. Build-time variables are passed as build arguments.</>}
      onBack={onBack}
      onSubmit={() =>
        run({
          projectId: props.projectId,
          environmentId: props.environmentId,
          serverId: props.serverId,
          name: name || "app",
          source: { type: "dockerfile", content },
          port: port ? Number(port) : null,
          envVars: parseEnv(env),
          volumes: storage ? toVolumes(volumes) : [],
        })
      }
      footer={
        <Button type="submit" variant="primary" size="sm" loading={pending} disabled={!content.trim() || !!volumesIssue}>
          Create service
        </Button>
      }
    >
      <Field label="Dockerfile" description="The build has no other files: COPY and ADD of local files fail. Fetch what you need with RUN, or use a repository instead.">
        <CodeEditor value={content} onChange={setContent} minRows={12} aria-label="Dockerfile" />
      </Field>
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        <Field label="Service name">
          <Input value={name} onChange={(e) => setName(typedServiceName(e.target.value))} placeholder="app" />
        </Field>
        <Field label="Port" optional description="Uses the port the image exposes when empty.">
          <Input value={port} onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))} placeholder="8080" inputMode="numeric" />
        </Field>
      </div>
      <StorageFields open={storage} onOpenChange={setStorage} volumes={volumes} onChange={setVolumes} issue={volumesIssue} />
      <EnvTextarea value={env} onChange={setEnv} />
    </FormShell>
  );
}

const sampleDockerfile = `FROM nginx:alpine
RUN echo '<h1>Hello from Serve</h1>' > /usr/share/nginx/html/index.html
EXPOSE 80
`;
