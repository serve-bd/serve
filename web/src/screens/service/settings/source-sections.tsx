import { ImagePicker } from "@/components/image-picker";
import { BranchField } from "@/components/branch-field";
import { CodeEditor } from "@/components/code-editor";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { SwitchRow } from "@/components/ui/switch";
import { Section } from "./section";
import { BuildSection } from "./build-section";
import { CommitStatusRow, GitProblem } from "./source-parts";
import type { Props } from "./service-settings";
import type { SaveService } from "./section-save";

export function GitSourceSection({ props, save }: { props: Props; save: SaveService }) {
  const { service } = props;
  if (service.source?.type !== "git") return null;
  const savedCredential = service.source.credentialId;
  return (
    <Section
      id="source"
      title="Source"
      description={<>The repository and branch to build from.</>}
      initial={{
        repository: service.source.repository,
        branch: service.source.branch,
        credentialId: service.source.credentialId ?? "public",
        autoDeploy: service.autoDeploy,
        commitStatuses: service.source.commitStatuses !== false,
        githubDeployments: service.source.githubDeployments === true,
      }}
      onSave={(v) =>
        save.run({
          source: {
            type: "git",
            repository: v.repository,
            branch: v.branch,
            credentialId: v.credentialId === "public" ? null : v.credentialId,
            // A preview follows its app's choice.
            ...(service.isPreview ? {} : { commitStatuses: v.commitStatuses, githubDeployments: v.githubDeployments }),
          },
          autoDeploy: v.autoDeploy,
        })
      }
    >
      {(v, set) => (
        <>
          <Field label="Repository">
            <Input value={v.repository} onChange={(e) => set({ repository: e.target.value })} className="font-mono text-sm" />
          </Field>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field label="Branch">
              <BranchField repository={v.repository} credentialId={v.credentialId === "public" ? null : v.credentialId} value={v.branch} onChange={(branch) => set({ branch })} />
            </Field>
            <Field label="Access">
              <Select
                value={v.credentialId}
                onValueChange={(c) => set({ credentialId: c })}
                options={[{ value: "public", label: "Public repository" }, ...props.credentials.map((c) => ({ value: c.id, label: c.name }))]}
              />
            </Field>
          </div>
          <SwitchRow
            title="Deploy on push"
            description="Pushes to this branch trigger a deployment through the webhook below."
            checked={v.autoDeploy}
            onCheckedChange={(c) => set({ autoDeploy: c })}
          />
          {!service.isPreview && (
            <CommitStatusRow credentialId={v.credentialId} credentials={props.credentials} checked={v.commitStatuses} onChange={(c) => set({ commitStatuses: c })} />
          )}
          {!service.isPreview && v.commitStatuses && v.credentialId === savedCredential && <GitProblem text={props.commitStatusProblem} />}
          {!service.isPreview && /^github/.test(props.credentials.find((c) => c.id === v.credentialId)?.provider ?? "") && (
            <>
              <SwitchRow
                title="GitHub Deployments"
                description="Also lists each deployment under Deployments in the repository, with a button on the pull request that opens the app."
                checked={v.githubDeployments}
                onCheckedChange={(c) => set({ githubDeployments: c })}
              />
              {v.githubDeployments && v.credentialId === savedCredential && <GitProblem text={props.githubDeploymentsProblem} />}
            </>
          )}
        </>
      )}
    </Section>
  );
}

export function ImageSourceSection({ props, save }: { props: Props; save: SaveService }) {
  const { service } = props;
  if (service.source?.type !== "image") return null;
  return (
    <Section
      id="source"
      title="Image"
      initial={{
        image: service.source.image,
        registry: service.source.registryId ?? (service.source.registryUsername ? "manual" : ""),
        registryUsername: service.source.registryUsername ?? "",
        registryPassword: "",
      }}
      onSave={(v) => {
        const saved = props.imageRegistries.some((r) => r.id === v.registry) ? v.registry : null;
        const manual = v.registry === "manual";
        return save.run({
          source: {
            type: "image",
            image: v.image.trim(),
            registryId: saved,
            registryUsername: manual ? v.registryUsername || null : null,
            registryPassword: !manual ? null : v.registryPassword ? v.registryPassword : v.registryUsername ? undefined : null,
          },
        });
      }}
    >
      {(v, set) => (
        <>
          <ImagePicker registries={props.imageRegistries} registry={v.registry} image={v.image} onChange={(registry, image) => set({ registry, image })} />
          {v.registry === "manual" && (
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Field label="Registry username" optional>
                <Input value={v.registryUsername} onChange={(e) => set({ registryUsername: e.target.value })} autoComplete="off" />
              </Field>
              <Field
                label="Registry password"
                optional
                description={service.source?.type === "image" && service.source.hasPassword ? "Leave empty to keep the saved password." : undefined}
              >
                <Input type="password" value={v.registryPassword} onChange={(e) => set({ registryPassword: e.target.value })} autoComplete="new-password" />
              </Field>
            </div>
          )}
        </>
      )}
    </Section>
  );
}

export function DockerfileSourceSection({ props, save }: { props: Props; save: SaveService }) {
  const { service } = props;
  if (service.source?.type !== "dockerfile") return null;
  return (
    <Section
      id="source"
      title="Dockerfile"
      description="Built on every deploy. The build has no other files: COPY and ADD of local files fail. Build-time variables are passed as build arguments."
      footerNote="Applies on the next deploy"
      initial={{ content: service.source.content }}
      onSave={(v) => save.run({ source: { type: "dockerfile", content: v.content } })}
    >
      {(v, set) => <CodeEditor value={v.content} onChange={(content) => set({ content })} minRows={12} maxHeight="40rem" aria-label="Dockerfile" />}
    </Section>
  );
}

export function BuildSettings({ props, save }: { props: Props; save: SaveService }) {
  const { service } = props;
  if (!service.build) return null;
  return (
    <BuildSection
      serviceId={service.id}
      build={service.build}
      nixpacks={props.nixpacks}
      save={save.run}
      composeHref={
        service.source?.type === "git" && !service.isPreview
          ? `/projects/${props.projectId}/new?${new URLSearchParams({
              env: props.environmentName,
              type: "git",
              builder: "compose",
              repo: service.source.repository,
              branch: service.source.branch,
              server: props.server.id,
              ...(service.build?.rootDir && service.build.rootDir !== "/" ? { root: service.build.rootDir } : {}),
              ...(service.source.credentialId ? { credential: service.source.credentialId } : {}),
            })}`
          : undefined
      }
    />
  );
}
