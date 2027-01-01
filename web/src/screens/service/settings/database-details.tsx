import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { useAction } from "@/hooks/use-action";
import { updateService } from "@/actions/services";
import { Section } from "./section";
import { type DatabaseSettingsProps, useDbSave } from "./database-save";

/** What a change of version does to the data. `versions`: newest first. */
function versionNote(engine: string, label: string, versions: string[], from: string, to: string) {
  if (!["postgres", "mysql", "mariadb", "mongodb"].includes(engine)) return "A new major version may need a manual upgrade. Back up first.";
  const [a, b] = [Number.parseFloat(from), Number.parseFloat(to)];
  if (b < a) return `${label} ${b} cannot open data from ${label} ${a}. The database stays on ${a}.`;
  // MySQL and MongoDB go one version at a time.
  const [i, j] = [versions.indexOf(from), versions.indexOf(to)];
  if ((engine === "mysql" || engine === "mongodb") && i - j > 1) return `Upgrade to ${versions[i - 1]} first. ${label} cannot skip a version.`;
  if (b > a) return `Serve copies the data to ${label} ${b}, checks the copy, then switches. The database is offline until then. The old data is kept.`;
  return undefined;
}

export function DetailsSection(props: DatabaseSettingsProps) {
  const saveDb = useDbSave(props, "Image");
  const saveVersion = useAction((version: string) => updateService(props.serviceId, { database: { version } }), {});
  const { config, engine } = props;
  return (
    <Section
      id="details"
      title="Details"
      description={`The ${engine.label} image and a note for your team.`}
      initial={{ description: config.description ?? "", mode: config.image ? "custom" : "official", version: config.version, image: config.image ?? "" }}
      onSave={async (v) => {
        if (v.mode === "official" && v.version !== config.version) {
          if ((await saveVersion.run(v.version)) === undefined) return undefined;
          if (!config.image) props.onNeedsRestart("Version");
        }
        return saveDb({ description: v.description, image: v.mode === "custom" ? v.image : null });
      }}
    >
      {(v, set) => (
        <>
          <Field label="Description" optional>
            <Input value={v.description} onChange={(e) => set({ description: e.target.value })} placeholder="Primary database for the API" />
          </Field>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-[200px_minmax(0,1fr)]">
            <Field label="Image">
              <Select
                value={v.mode}
                onValueChange={(m) => set({ mode: m as "official" | "custom" })}
                options={[
                  { value: "official", label: `Official ${engine.label}`, description: engine.image },
                  { value: "custom", label: "Custom image", description: "Extensions, forks or a pinned digest" },
                ]}
              />
            </Field>
            {v.mode === "official" ? (
              <Field label="Version" description={versionNote(config.engine, engine.label, engine.versions, config.version, v.version)}>
                <Select value={v.version} onValueChange={(x) => set({ version: x })} options={engine.versions.map((x) => ({ value: x, label: `${engine.image}:${x}` }))} />
              </Field>
            ) : (
              <Field
                label="Image reference"
                description={`Must be a ${engine.label} image, like ${engine.image === "postgres" ? "pgvector/pgvector:pg17 or timescale/timescaledb:latest-pg17" : `${engine.image}:latest`}.`}
              >
                <Input value={v.image} onChange={(e) => set({ image: e.target.value })} placeholder={`${engine.image}:${config.version}`} className="font-mono text-sm" />
              </Field>
            )}
          </div>
        </>
      )}
    </Section>
  );
}
