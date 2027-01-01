import Link from "@/components/link";
import { CodeEditor } from "@/components/code-editor";
import { LayoutTemplate } from "lucide-react";
import { buttonVariants } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { SwitchRow } from "@/components/ui/switch";
import { useCan } from "@/components/permissions";
import { Section } from "./section";
import type { Props } from "./service-settings";
import type { SaveService } from "./section-save";

export function ComposeNetworkSection({ props, save }: { props: Props; save: SaveService }) {
  const { service } = props;
  const _can = useCan();
  if (!service.compose) return null;
  return (
    <Section
      id="networking"
      title="Network"
      description="Who the services of this stack can reach on the private network."
      initial={{ reach: !service.compose.isolated }}
      onSave={(v) => save.run({ compose: { isolated: !v.reach } })}
      footerNote="Applies on the next deploy."
    >
      {(v, set) => (
        <>
          <SwitchRow
            title="Reach other services in this environment"
            description={
              v.reach
                ? "The stack's services can connect to databases and apps of this environment, and they can connect to it."
                : "The stack keeps to itself: its services reach only each other. Domains still work; the proxy joins the stack's own network."
            }
            checked={v.reach}
            onCheckedChange={(c) => set({ reach: c })}
          />
          {!v.reach && (
            <p className="rounded-xl border border-warn/25 bg-warn-soft px-3.5 py-2.5 text-xs leading-relaxed text-fg-2">
              References like <span className="font-mono">{"${{postgres.DATABASE_URL}}"}</span> still resolve, but the address is not reachable from this stack. Add the database to
              the compose file instead.
            </p>
          )}
        </>
      )}
    </Section>
  );
}

export function ComposeFileSection({ props, save }: { props: Props; save: SaveService }) {
  const { service } = props;
  const can = useCan();
  if (!service.compose) return null;
  return (
    <Section
      id="compose"
      title="Compose file"
      description={service.compose.mode === "git" ? "Read from the repository on every deploy." : "Edit the stack and deploy to apply."}
      initial={{ content: service.compose.content, path: service.compose.path }}
      onSave={(v) => save.run({ compose: service.compose?.mode === "git" ? { path: v.path } : { content: v.content } })}
      footerAction={() =>
        service.compose?.mode === "inline" &&
        can("integrations.manage") && (
          <Link href={`/templates/new?service=${service.id}`} className={buttonVariants({ variant: "ghost", size: "sm" })}>
            <LayoutTemplate /> Save as template
          </Link>
        )
      }
    >
      {(v, set) =>
        service.compose?.mode === "git" ? (
          <Field label="Compose file path">
            <Input value={v.path} onChange={(e) => set({ path: e.target.value })} className="font-mono text-sm" />
          </Field>
        ) : (
          <CodeEditor value={v.content} onChange={(content) => set({ content })} minRows={14} maxHeight="40rem" aria-label="docker-compose.yml" />
        )
      }
    </Section>
  );
}
