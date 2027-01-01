import * as React from "react";
import { KeyRound, RefreshCw, TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardBody, CardHeader, CopyField } from "@/components/ui/misc";
import { SecretField } from "@/components/ui/secret-field";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select } from "@/components/ui/select";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogBody } from "@/components/ui/dialog";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { changeDatabasePassword, mainDatabaseChoices, setMainDatabase, redeployServices } from "@/actions/databases";
import type { DatabaseSettingsProps } from "./database-save";

export function CredentialsSection(props: DatabaseSettingsProps) {
  const confirm = useConfirm();
  const [open, setOpen] = React.useState(false);
  const [password, setPassword] = React.useState("");
  const [dependents, setDependents] = React.useState<{ id: string; name: string }[] | null>(null);
  const change = useAction((pw: string) => changeDatabasePassword(props.serviceId, pw || undefined), {
    onSuccess: (r) => {
      setOpen(false);
      setPassword("");
      setDependents(r.dependents);
    },
  });
  const redeploy = useAction((ids: string[]) => redeployServices(ids), { onSuccess: () => setDependents(null) });
  const { engine, config } = props;
  // The main database: the one the connection URL names. Another one on the server can take its place.
  const [picking, setPicking] = React.useState<string[] | null>(null);
  const [main, setMain] = React.useState(config.database);
  const loadChoices = useAction(() => mainDatabaseChoices(props.serviceId), {
    onSuccess: (r) => {
      setMain(r.main ?? config.database);
      setPicking(r.databases);
    },
  });
  const changeMain = useAction((name: string) => setMainDatabase(props.serviceId, name), {
    onSuccess: (r) => {
      setPicking(null);
      setDependents(r.dependents);
    },
  });
  const canPickMain = props.canManage && props.running && ["postgres", "mysql", "mariadb"].includes(config.engine);
  return (
    <Card id="credentials" className="scroll-mt-6">
      <CardHeader
        title="Credentials"
        description="Services in this environment get these through ${{name.PASSWORD}} and ${{name.DATABASE_URL}} references."
        actions={
          props.isAdmin && (
            <Button size="sm" onClick={() => setOpen(true)}>
              <KeyRound /> Change password
            </Button>
          )
        }
      />
      <CardBody className="flex flex-col gap-4 py-5">
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          {engine.hasUser && (
            <Field label="Username">
              <CopyField value={config.username} />
            </Field>
          )}
          <Field label="Password">
            <SecretField value={props.password} hidden={props.hideSecrets} />
          </Field>
          {props.token && (
            <>
              <Field label="API token" description="Apps sign in with this. It stays the same when the password changes.">
                <SecretField value={props.token.value} hidden={props.hideSecrets} />
              </Field>
              <Field label="Organization">
                <CopyField value={props.token.organization} />
              </Field>
            </>
          )}
          {engine.hasDatabase && (
            <Field
              label={props.token ? "Bucket" : "Database"}
              description={
                canPickMain ? (
                  <>
                    The one the connection URL names.{" "}
                    <button type="button" className="text-primary hover:underline" onClick={() => loadChoices.run()} disabled={loadChoices.pending}>
                      Use another
                    </button>
                  </>
                ) : (
                  "Created on the first start."
                )
              }
            >
              <CopyField value={config.database} />
            </Field>
          )}
        </div>
        {dependents && dependents.length > 0 && (
          <div className="flex flex-col gap-2 rounded-xl bg-warn-soft px-3.5 py-3 text-sm text-fg-2 sm:flex-row sm:items-center sm:justify-between">
            <span>
              {dependents.map((d) => d.name).join(", ")} {dependents.length === 1 ? "connects" : "connect"} with these credentials. Redeploy so{" "}
              {dependents.length === 1 ? "it picks" : "they pick"} them up.
            </span>
            <Button size="sm" variant="primary" loading={redeploy.pending} onClick={() => redeploy.run(dependents.map((d) => d.id))}>
              <RefreshCw /> Redeploy {dependents.length}
            </Button>
          </div>
        )}
      </CardBody>
      <Dialog open={!!picking} onOpenChange={(o) => !o && setPicking(null)}>
        <DialogContent size="sm">
          <DialogHeader
            title="Main database"
            description="The connection URL and ${{name.DATABASE_URL}} name this database. Apps that use them pick it up when they are redeployed."
          />
          <DialogBody>
            <Field label="Database">
              <Select value={main} onValueChange={setMain} options={(picking ?? []).map((d) => ({ value: d, label: d }))} />
            </Field>
          </DialogBody>
          <DialogFooter>
            <Button variant="ghost" size="sm" onClick={() => setPicking(null)}>
              Cancel
            </Button>
            <Button variant="primary" size="sm" loading={changeMain.pending} disabled={main === config.database} onClick={() => changeMain.run(main)}>
              Use {main}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent size="sm">
          <DialogHeader title="Change password" description={`The password is changed inside the running ${engine.label} and saved, then the database restarts.`} />
          <DialogBody>
            {/* Choosing a password needs secret access; without it a strong one is generated. */}
            {!props.hideSecrets && (
              <Field label="New password" optional description="Leave empty to generate a strong one. 12 to 128 letters, numbers, dots, dashes, underscores or tildes.">
                <Input type="password" value={password} onChange={(e) => setPassword(e.target.value)} placeholder="Generate" className="font-mono" />
              </Field>
            )}
            {!props.running && engine.label !== "ClickHouse" && (
              <p className="flex items-start gap-1.5 text-xs text-warn">
                <TriangleAlert className="mt-px size-3.5 flex-none" /> Start the database first.
              </p>
            )}
            <p className="text-xs leading-relaxed text-muted-foreground">
              Apps that connect with the old password lose access until they are redeployed. They are listed afterwards.
            </p>
          </DialogBody>
          <DialogFooter>
            <Button variant="ghost" size="sm" onClick={() => setOpen(false)}>
              Cancel
            </Button>
            <Button
              variant="primary"
              size="sm"
              loading={change.pending}
              onClick={async () => {
                if (
                  await confirm({
                    title: "Change the database password?",
                    description: "Connected apps keep working only after they are redeployed.",
                    confirmLabel: "Change password",
                  })
                )
                  change.run(password);
              }}
            >
              Change password
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </Card>
  );
}
