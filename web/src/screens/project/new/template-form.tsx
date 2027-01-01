import * as React from "react";
import useSWR from "swr";
import { typedServiceName } from "@/lib/service-name";
import { composeVarSuffix } from "@/lib/refs";
import { useRouter } from "@/lib/navigation";
import { ArrowUpRight, ChevronRight, Plus, ShieldAlert, TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Combobox } from "@/components/ui/combobox";
import { Card, CardBody, CardFooter, Badge } from "@/components/ui/misc";
import { TemplateLogo } from "@/components/template-logo";
import { useAction } from "@/hooks/use-action";
import { createComposeService } from "@/actions/services";
import { templateVersions } from "@/actions/registries";
import { cn } from "@/lib/utils";
import { type CatalogTemplate, type Props, BackRow, stepGrid, NextSteps } from "./form-parts";

/** Filled in by Serve: generated, or a domain reference. */
const isAutomatic = (v: CatalogTemplate["vars"][number]) => !!(v.generate || v.publicUrl || v.publicHost || v.serviceUrl || v.serviceHost);

function varHint(v: CatalogTemplate["vars"][number]) {
  if (v.publicUrl) return "Follows the service's domain (https://…)";
  if (v.publicHost) return "Follows the service's domain";
  if (v.serviceUrl || v.serviceHost) return `Follows the domain of ${v.serviceUrl ?? v.serviceHost}`;
  if (v.generate === "password" || v.generate === "strongPassword") return "Strong password generated for you";
  if (v.generate) return "Random secret generated for you";
  return null;
}

export function TemplateConfigure({ props, template, onBack }: { props: Props; template: CatalogTemplate; onBack: () => void }) {
  const router = useRouter();
  const [name, setName] = React.useState(template.name);
  const [values, setValues] = React.useState<Record<string, string>>(() => Object.fromEntries(template.vars.filter((v) => !isAutomatic(v)).map((v) => [v.key, v.value ?? ""])));
  const [custom, setCustom] = React.useState<Record<string, string>>({});
  const [showGenerated, setShowGenerated] = React.useState(false);
  const [version, setVersion] = React.useState<string | null>(null);
  const choices = useSWR(
    ["template-versions", template.id],
    async () => {
      const res = await templateVersions(template.id);
      return res.ok ? res.data : null;
    },
    { revalidateOnFocus: false },
  );
  const versions = choices.data?.versions ?? [];
  const editable = template.vars.filter((v) => !isAutomatic(v));
  const automatic = template.vars.filter(isAutomatic);
  const { run, pending } = useAction(createComposeService, {
    refresh: false,
    onSuccess: (d) => router.push(`/projects/${props.projectId}/services/${d.id}`),
  });
  const overrides = { ...values, ...Object.fromEntries(Object.entries(custom).filter(([, v]) => v.trim())) };

  return (
    <form
      method="post"
      onSubmit={(e) => {
        e.preventDefault();
        void run({
          projectId: props.projectId,
          environmentId: props.environmentId,
          serverId: props.serverId,
          name: name.trim() || template.name,
          mode: "inline",
          template: template.id,
          version: version ?? undefined,
          vars: overrides,
        });
      }}
    >
      <BackRow onBack={onBack} />
      <div className={stepGrid}>
        <Card>
          <div className="flex items-start gap-4 border-b border-line px-5 py-5">
            <TemplateLogo id={template.id} name={template.name} iconUrl={template.iconUrl} custom={template.custom} size="lg" />
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-2">
                <h2 className="text-base font-medium text-fg">{template.name}</h2>
                <Badge>{template.custom ? "Custom template" : template.category}</Badge>
              </div>
              <p className="mt-0.5 text-sm leading-relaxed text-muted-foreground">{template.description}</p>
              {template.website && (
                <a href={template.website} target="_blank" rel="noreferrer" className="mt-1.5 inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-primary">
                  {template.website.replace(/^https?:\/\//, "").replace(/\/$/, "")} <ArrowUpRight className="size-3" />
                </a>
              )}
            </div>
          </div>
          <CardBody className="flex flex-col gap-5 py-5">
            {template.hostAccess && (
              <div className="flex gap-2.5 rounded-xl border border-warn/30 bg-warn-soft px-3.5 py-3 text-sm text-fg-2">
                <ShieldAlert className="mt-0.5 size-4 flex-none text-warn" />
                <span>This service gets access to the server (Docker socket). Only admins of the Root organization can create it.</span>
              </div>
            )}
            {template.note && (
              <div className="flex gap-2.5 rounded-xl bg-surface-2 px-3.5 py-3 text-sm leading-relaxed text-fg-2">
                <TriangleAlert className="mt-0.5 size-4 flex-none text-muted-foreground" />
                <span>{template.note}</span>
              </div>
            )}
            <Field label="Service name">
              <Input value={name} onChange={(e) => setName(typedServiceName(e.target.value))} placeholder={template.name} autoFocus />
            </Field>
            {(choices.isLoading || versions.length > 1) && (
              <Field label="Version">
                <Combobox
                  key={versions.length ? "ready" : "loading"}
                  value={version ?? versions[0] ?? null}
                  onValueChange={setVersion}
                  disabled={!versions.length}
                  placeholder={choices.isLoading ? "Loading versions…" : "Search versions"}
                  emptyText="No such version"
                  options={versions.map((v, i) => ({ value: v, label: i === 0 ? `${v} (recommended)` : v }))}
                />
              </Field>
            )}
            {editable.map((v) => (
              <Field key={v.key} label={v.label ?? v.key} description={v.label ? v.key : undefined}>
                <Input value={values[v.key] ?? ""} onChange={(e) => setValues((s) => ({ ...s, [v.key]: e.target.value }))} className="font-mono text-sm" />
              </Field>
            ))}
            {automatic.length > 0 && (
              <div className="flex flex-col gap-2">
                <button type="button" onClick={() => setShowGenerated((s) => !s)} className="flex w-fit items-center gap-1 text-sm font-medium text-primary">
                  <ChevronRight className={cn("size-3.5 transition-transform", showGenerated && "rotate-90")} />
                  {automatic.length} value{automatic.length === 1 ? "" : "s"} set automatically
                </button>
                {showGenerated && (
                  <div className="flex animate-rise flex-col divide-y divide-line overflow-hidden rounded-xl border border-line">
                    {automatic.map((v) => (
                      <div key={v.key} className="grid grid-cols-1 gap-2 px-3.5 py-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,1fr)] sm:items-center">
                        <span className="flex min-w-0 flex-col">
                          <span className="truncate font-mono text-xs text-fg">{v.key}</span>
                          <span className="text-xs text-muted-foreground">{varHint(v)}</span>
                        </span>
                        {v.generate ? (
                          <Input
                            value={custom[v.key] ?? ""}
                            onChange={(e) => setCustom((s) => ({ ...s, [v.key]: e.target.value }))}
                            placeholder="Generate"
                            className="font-mono text-xs"
                            aria-label={`${v.key} value`}
                          />
                        ) : (
                          <span className="truncate font-mono text-xs text-faint">
                            {v.publicUrl
                              ? "${{SERVE_PUBLIC_URL}}"
                              : v.serviceUrl
                                ? `\${{SERVE_PUBLIC_URL_${composeVarSuffix(v.serviceUrl)}}}`
                                : v.serviceHost
                                  ? `\${{SERVE_PUBLIC_DOMAIN_${composeVarSuffix(v.serviceHost)}}}`
                                  : "${{SERVE_PUBLIC_DOMAIN}}"}
                          </span>
                        )}
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
          </CardBody>
          <CardFooter className="justify-between gap-3">
            <span className="hidden text-xs text-muted-foreground sm:inline">Nothing runs until you deploy.</span>
            <Button type="submit" variant="primary" size="sm" loading={pending}>
              <Plus /> Create service
            </Button>
          </CardFooter>
        </Card>
        <NextSteps />
      </div>
    </form>
  );
}
