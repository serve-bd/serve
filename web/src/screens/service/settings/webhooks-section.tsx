import { Check, RefreshCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardBody, CardHeader, CopyField } from "@/components/ui/misc";
import { SecretField } from "@/components/ui/secret-field";
import { Field } from "@/components/ui/field";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { regenerateWebhookSecret } from "@/actions/services";
import { RepoWebhookStatus } from "./source-parts";
import type { Props } from "./service-settings";

export function WebhooksSection({ props }: { props: Props }) {
  const { service } = props;
  const confirm = useConfirm();
  const regen = useAction(() => regenerateWebhookSecret(service.id));
  return (
    <Card id="webhooks" className="scroll-mt-6">
      <CardHeader
        title="Webhooks"
        description={
          service.source?.type === "upload"
            ? "Trigger deployments from CI. Git webhooks do not apply: this app is deployed from the CLI."
            : "Trigger deployments from your Git provider or CI."
        }
      />
      <CardBody className="flex flex-col gap-4 py-5">
        {service.source?.type === "upload" ? null : props.viaGithubApp ? (
          <>
            <p className="flex items-start gap-2 rounded-xl bg-ok-soft px-3.5 py-3 text-sm leading-relaxed text-fg-2">
              <Check className="mt-0.5 size-4 shrink-0 text-ok" />
              Push and pull request events arrive automatically through the GitHub App. No webhook setup is needed.
            </p>
            <details className="group text-sm">
              <summary className="cursor-pointer text-muted-foreground select-none hover:text-fg">Git webhook URL, for a webhook of your own</summary>
              <div className="mt-3">
                <Field
                  label="Git webhook URL"
                  description="Not needed with the GitHub App: a webhook added as well deploys every push twice. Use the secret below. Content type: application/json."
                >
                  <CopyField value={props.webhookUrl} />
                </Field>
              </div>
            </details>
          </>
        ) : (
          <>
            {props.managedWebhook && service.source?.type === "git" && <RepoWebhookStatus serviceId={service.id} webhook={service.source.webhook ?? null} />}
            <Field
              label="Git webhook URL"
              description={
                props.managedWebhook
                  ? "This is added to the repository for you. Add it yourself only if automatic setup is not possible."
                  : "Add to GitHub, GitLab, Gitea or Bitbucket as a push webhook. Use the secret below. Content type: application/json."
              }
            >
              <CopyField value={props.webhookUrl} />
            </Field>
          </>
        )}
        <Field label="Webhook secret">
          <div className="flex gap-2">
            <SecretField value={props.webhookSecret} hidden={props.hideSecrets} className="flex-1" />
            <Button
              onClick={async () => {
                if (
                  await confirm({
                    title: "Generate a new secret?",
                    description: "Existing webhooks and deploy hooks stop working until you update them.",
                    confirmLabel: "Generate",
                  })
                )
                  regen.run();
              }}
              loading={regen.pending}
            >
              <RefreshCw /> Rotate
            </Button>
          </div>
        </Field>
        <Field
          label="Deploy hook"
          description={service.source?.type === "upload" ? "POST to this URL to build the newest upload again." : "POST to this URL from CI to deploy the latest commit."}
        >
          <SecretField value={props.deployHookUrl} hidden={props.hideSecrets} shape={props.deployHookUrl} />
        </Field>
      </CardBody>
    </Card>
  );
}
