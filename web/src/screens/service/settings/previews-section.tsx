import Link from "@/components/link";
import { TriangleAlert } from "lucide-react";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { SwitchRow } from "@/components/ui/switch";
import { Section } from "./section";
import { normalizePreviewTemplate } from "@/lib/preview-url";
import type { Props } from "./service-settings";
import type { SaveService } from "./section-save";

export function PreviewsSection({ props, save }: { props: Props; save: SaveService }) {
  const { service } = props;
  return (
    <Section
      id="previews"
      title="Preview deployments"
      description={
        service.source?.type === "image" ? (
          <>Run other tags of this image as previews, each with its own address. Start them on the Previews tab.</>
        ) : (
          <>Every pull request runs as its own preview with its own address. It is removed when the pull request closes.</>
        )
      }
      initial={{ previewsEnabled: service.previewsEnabled, previewDomain: service.previewDomain ?? "" }}
      onSave={(v) => save.run({ previewsEnabled: v.previewsEnabled, previewDomain: v.previewDomain.trim() || null })}
    >
      {(v, set) => {
        const template = normalizePreviewTemplate(v.previewDomain);
        return (
          <>
            <SwitchRow
              title={service.source?.type === "image" ? "Allow previews" : "Deploy pull requests"}
              description={
                service.source?.type === "image"
                  ? "Previews of an image app are started by hand, or through the API, with the tag to run."
                  : "Pull request events arrive through the same webhook as pushes. Pull requests from forks are never deployed."
              }
              checked={v.previewsEnabled}
              onCheckedChange={(c) => set({ previewsEnabled: c })}
            />
            <Field
              label="URL template"
              optional
              description={
                <>
                  Where each preview is reached. <code className="font-mono">{"{pr}"}</code> becomes the pull request number. Empty: a generated address.
                </>
              }
            >
              <Input
                value={v.previewDomain}
                onChange={(e) => set({ previewDomain: e.target.value })}
                placeholder="pr-{pr}.example.com"
                className="font-mono"
                autoComplete="off"
                spellCheck={false}
              />
            </Field>
            {template && (
              <div className="flex flex-col gap-1.5 rounded-xl border border-line bg-surface-2 px-3.5 py-3 text-xs">
                <span className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
                  <span className="text-muted-foreground">Pull request #12</span>
                  <span className="min-w-0 truncate font-mono text-fg">{template.replace("{pr}", "12")}</span>
                </span>
                <span className="leading-relaxed text-muted-foreground">
                  Through a Cloudflare Tunnel, or with its DNS in a connected Cloudflare account, each preview gets its own DNS record. Otherwise point a wildcard record{" "}
                  <code className="font-mono text-fg-2">*.{template.slice(template.indexOf(".") + 1)}</code> at this server.
                </span>
              </div>
            )}
            {v.previewsEnabled && props.previewDatabase && !props.previewDatabase.config && (
              <p className="flex gap-2 rounded-xl border border-warn/25 bg-warn-soft px-3.5 py-2.5 text-xs leading-relaxed text-fg-2">
                <TriangleAlert className="mt-px size-3.5 flex-none text-warn" />
                <span>
                  Previews get this app&apos;s variables, so they use its production database
                  {props.previewDatabase.previewVars.length ? ` unless one of your preview variables (${props.previewDatabase.previewVars.join(", ")}) replaces it` : ""}. Turn on
                  &quot;Copy a database for each preview&quot; below, or set{" "}
                  {service.previewsEnabled ? (
                    <Link href={`/projects/${props.projectId}/services/${service.id}/variables?tab=previews`} className="text-primary hover:underline">
                      preview variables
                    </Link>
                  ) : (
                    "preview variables on the Variables tab after you save"
                  )}
                  .
                </span>
              </p>
            )}
          </>
        );
      }}
    </Section>
  );
}
