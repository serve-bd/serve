import * as React from "react";
import { PageBody, PageHeader, type Crumb } from "@/components/shell/page-header";
import type { DbEngine } from "@/lib/service-types";
import { type Props, ServerBarContext, ServerBar, type GitAccess, starts } from "./form-parts";
import { type Kind, Catalog } from "./catalog";
import { TemplateConfigure } from "./template-form";
import { GitForm } from "./git-form";
import { ImageForm } from "./image-form";
import { DockerfileForm } from "./dockerfile-form";
import { DatabaseForm } from "./database-form";
import { StackForm, ComposeForm } from "./stack-forms";

/** Renders the page header too, so the server picker can sit in its actions. */
export function NewServiceWizard({ header, ...props }: Props & { header: { title?: string; description?: string; breadcrumbs: Crumb[] } }) {
  const [serverId, setServerId] = React.useState(props.initialServerId ?? props.servers[0]?.id ?? "local");
  const [step, setStep] = React.useState<Step>(() => initialStep(props));
  const p = { ...props, serverId };
  return (
    <>
      <PageHeader {...header} />
      <PageBody>
        {/* Where it deploys only matters once a kind of service is chosen: it sits next to the way back. */}
        <ServerBarContext.Provider value={props.servers.length > 1 ? <ServerBar servers={props.servers} value={serverId} onChange={setServerId} /> : null}>
          <WizardSteps props={p} step={step} setStep={setStep} />
        </ServerBarContext.Provider>
      </PageBody>
    </>
  );
}

type Step = { kind: Kind; engine?: DbEngine; access?: GitAccess } | { template: string } | null;

function initialStep(props: Props): Step {
  if (props.initialKept && props.kept?.some((k) => k.id === props.initialKept)) return { kind: "database" };
  return props.initialType && starts.some((k) => k.id === props.initialType)
    ? { kind: props.initialType as Kind }
    : props.initialTemplate && props.templates.some((t) => t.id === props.initialTemplate)
      ? { template: props.initialTemplate }
      : null;
}

function WizardSteps({ props, step, setStep }: { props: Props; step: Step; setStep: (s: Step) => void }) {
  const back = () => setStep(null);
  if (!step) return <Catalog props={props} onStart={(kind, engine, access) => setStep({ kind, engine, access })} onTemplate={(id) => setStep({ template: id })} />;
  if ("template" in step) return <TemplateConfigure props={props} template={props.templates.find((t) => t.id === step.template)!} onBack={back} />;
  if (step.kind === "git") return <GitForm props={props} onBack={back} access={step.access} />;
  if (step.kind === "image") return <ImageForm props={props} onBack={back} onDatabase={(engine) => setStep({ kind: "database", engine })} />;
  if (step.kind === "dockerfile") return <DockerfileForm props={props} onBack={back} />;
  if (step.kind === "database") return <DatabaseForm props={props} onBack={back} initialEngine={step.engine} />;
  if (step.kind === "stack") return <StackForm props={props} onBack={back} />;
  return <ComposeForm props={props} onBack={back} />;
}
