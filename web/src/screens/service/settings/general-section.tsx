import type { SaveService } from "./section-save";
import { typedServiceName } from "@/lib/service-name";
import { CopyField } from "@/components/ui/misc";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Section } from "./section";
import type { Props } from "./service-settings";

export function GeneralSection({ props, save }: { props: Props; save: SaveService }) {
  const { service } = props;
  return (
    <Section
      id="general"
      title="General"
      // The name it answers to is shown as is: its own slug until another one is chosen.
      initial={{ name: service.name, hostname: service.hostname ?? service.slug }}
      onSave={(v) => save.run({ name: v.name, ...(service.type !== "compose" ? { hostname: v.hostname.trim() || null } : {}) })}
      footerNote={service.type !== "compose" ? "A new hostname applies after redeploying this service and the services that reference it." : undefined}
    >
      {(v, set) => (
        <>
          <Field label="Service name" description="Letters, numbers and hyphens. Other services reference it as ${{name.KEY}}, so it is unique in the environment.">
            <Input value={v.name} onChange={(e) => set({ name: typedServiceName(e.target.value) })} required />
          </Field>
          {service.type === "compose" ? (
            <Field label="Private hostname" description="Other services in this environment reach this one at this hostname.">
              <CopyField value={service.slug} />
            </Field>
          ) : (
            <Field
              label="Private hostname"
              description={
                v.hostname.trim() && v.hostname.trim() !== service.slug
                  ? `Other services in this environment reach this one at this name. ${service.slug} keeps working as well.`
                  : "Other services in this environment reach this one at this name."
              }
            >
              <Input value={v.hostname} onChange={(e) => set({ hostname: e.target.value.toLowerCase().replace(/[^a-z0-9-]/g, "") })} maxLength={63} className="font-mono text-sm" />
            </Field>
          )}
        </>
      )}
    </Section>
  );
}
