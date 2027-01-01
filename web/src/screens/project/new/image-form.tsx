import * as React from "react";
import { typedServiceName } from "@/lib/service-name";
import { useRouter } from "@/lib/navigation";
import { Database } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { ServiceIcon } from "@/components/service-icon";
import { ImagePicker, type RegistryChoice } from "@/components/image-picker";
import { useAction } from "@/hooks/use-action";
import { createAppService } from "@/actions/services";
import { parseEnv } from "@/lib/env";
import type { DbEngine } from "@/lib/service-types";
import { toVolumes, type VolumeRow, volumeRowsIssue } from "./volume-rows";
import { type Props, FormShell, StorageFields, EnvTextarea } from "./form-parts";

export function ImageForm({ props, onBack, onDatabase }: { props: Props; onBack: () => void; onDatabase: (engine: DbEngine) => void }) {
  const router = useRouter();
  const [image, setImage] = React.useState("");
  const [name, setName] = React.useState("");
  const [port, setPort] = React.useState("");
  const [env, setEnv] = React.useState("");
  const [registry, setRegistry] = React.useState<RegistryChoice>("");
  const priv = registry === "manual";
  const savedRegistry = props.registries.some((r) => r.id === registry) ? registry : null;
  const [user, setUser] = React.useState("");
  const [pass, setPass] = React.useState("");
  const [storage, setStorage] = React.useState(false);
  const [volumes, setVolumes] = React.useState<VolumeRow[]>([{ mountPath: "", name: "" }]);
  const volumesIssue = storage ? volumeRowsIssue(volumes) : null;
  const { run, pending } = useAction(createAppService, {
    refresh: false,
    onSuccess: (d) => router.push(`/projects/${props.projectId}/services/${d.id}`),
  });
  const guessName = image.split("/").pop()?.split(":")[0] ?? "";
  // A database image: the Database type runs the same engine with backups, credentials and upgrades.
  const dbEngine = image.trim() ? props.engines.find((e) => new RegExp(e.imagePattern, "i").test(image.trim())) : undefined;
  return (
    <FormShell
      title="Add a Docker image"
      description={<>The server pulls the image and runs it. Redeploy to pull the newest version of a tag.</>}
      onBack={onBack}
      onSubmit={() =>
        run({
          projectId: props.projectId,
          environmentId: props.environmentId,
          serverId: props.serverId,
          name: name || guessName || "app",
          source: { type: "image", image: image.trim(), registryId: savedRegistry, registryUsername: priv ? user : null, registryPassword: priv ? pass : null },
          port: port ? Number(port) : null,
          envVars: parseEnv(env),
          volumes: storage ? toVolumes(volumes) : [],
        })
      }
      footer={
        <Button type="submit" variant="primary" size="sm" loading={pending} disabled={!image.trim() || !!volumesIssue}>
          Create service
        </Button>
      }
    >
      <ImagePicker
        registries={props.registries}
        registry={registry}
        image={image}
        onChange={(r, i) => {
          setRegistry(r);
          setImage(i);
        }}
        autoFocus
      />
      {dbEngine && (
        <div className="flex animate-rise flex-col gap-3 rounded-xl border border-primary/40 bg-primary-soft/30 px-3.5 py-3 sm:flex-row sm:items-center">
          <div className="flex min-w-0 flex-1 items-center gap-3">
            <ServiceIcon type="database" engine={dbEngine.engine} size="sm" />
            <p className="min-w-0 text-sm text-fg-2">For databases, the Database type adds backups, credentials and upgrades.</p>
          </div>
          <Button type="button" size="sm" className="w-full flex-none sm:w-auto" onClick={() => onDatabase(dbEngine.engine)}>
            <Database /> Use {dbEngine.label}
          </Button>
        </div>
      )}
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        <Field label="Service name">
          <Input value={name} onChange={(e) => setName(typedServiceName(e.target.value))} placeholder={guessName || "web"} />
        </Field>
        <Field label="Port" optional description="Uses the image's exposed port when empty.">
          <Input value={port} onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))} placeholder="80" inputMode="numeric" />
        </Field>
      </div>
      {priv && (
        <div className="grid grid-cols-1 animate-rise gap-4 sm:grid-cols-2">
          <Field label="Username">
            <Input value={user} onChange={(e) => setUser(e.target.value)} autoComplete="off" />
          </Field>
          <Field label="Password or token">
            <Input type="password" value={pass} onChange={(e) => setPass(e.target.value)} />
          </Field>
        </div>
      )}
      <StorageFields open={storage} onOpenChange={setStorage} volumes={volumes} onChange={setVolumes} issue={volumesIssue} />
      <EnvTextarea value={env} onChange={setEnv} />
    </FormShell>
  );
}
