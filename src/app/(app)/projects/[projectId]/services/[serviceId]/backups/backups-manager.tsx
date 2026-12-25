"use client";

import { ALL_DATABASES, readChoice } from "@/lib/backup-databases";
import * as React from "react";
import { usePathname, useRouter } from "next/navigation";
import useSWR from "swr";
import { ArchiveRestore, ChevronDown, Cloud, CloudOff, Download, HardDrive, MoreHorizontal, Play, Trash2, TriangleAlert, Lock, FlaskConical } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge, Card, CardHeader, EmptyState, TimeAgo, Copyable } from "@/components/ui/misc";
import { Led } from "@/components/ui/status";
import { Checkbox } from "@/components/ui/checkbox";
import { Menu, MenuContent, MenuItem, MenuLinkItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { useConfirm } from "@/components/ui/confirm";
import { useAction } from "@/hooks/use-action";
import { toast } from "@/components/ui/toast";
import { createBackup, deleteBackup, restoreFromBackup, testBackup } from "@/server/actions/services";
import { cn, formatBytes } from "@/lib/utils";
import { type Places, ScheduleCard, StoragePlaces } from "./schedule-card";
import { Field } from "@/components/ui/field";
import { SwitchRow } from "@/components/ui/switch";
import type { BackupChoice } from "@/server/queue";
import { RestoreDialog } from "./restore-dialog";
import { ImportCard, type Preparing } from "./import-card";
import { type DatabaseChoices, DatabasePicker, defaultDatabases } from "./database-picker";
import { Dialog, DialogBody, DialogContent, DialogFooter, DialogHeader } from "@/components/ui/dialog";

type Backup = {
  id: string;
  status: string;
  filename: string | null;
  size: number | null;
  destination: string;
  error: string | null;
  trigger: string;
  s3Status: "uploaded" | "failed" | "deleted" | null;
  restoreStatus: "running" | "success" | "failed" | null;
  restoredAt: string | null;
  log: string | null;
  /** The databases it holds; null for the main database (or a stack's dump). */
  databases: string[] | null;
  local: boolean;
  createdAt: string;
  finishedAt: string | null;
  /** Backup proof: restored into a throwaway database. */
  verifyStatus: "running" | "passed" | "failed" | null;
  verifiedAt: string | null;
  verifyDetail: string | null;
  verifyError: string | null;
  /** Encrypted with a passphrase. */
  encrypted: boolean;
  copies: { destinationId: string; status: "uploaded" | "failed" | "deleted" }[] | null;
};

const triggerLabel: Record<string, string> = { manual: "Manual", schedule: "Scheduled", import: "Imported", "pre-import": "Before restore", "pre-deploy": "Before deploy" };

/** Confirm body with a "back up first" checkbox (and for MongoDB a users one), read through refs when the dialog closes. */
function SafetyToggle({ valueRef, usersRef }: { valueRef: React.RefObject<boolean>; usersRef?: React.RefObject<boolean> }) {
  const [on, setOn] = React.useState(true);
  const [users, setUsers] = React.useState(false);
  return (
    <div className="flex flex-col gap-2">
      <label className="flex items-start gap-2 rounded-xl bg-surface-2 px-3 py-2.5 text-sm text-fg-2">
        <Checkbox
          checked={on}
          onCheckedChange={(c) => {
            setOn(!!c);
            valueRef.current = !!c;
          }}
          className="mt-0.5"
        />
        <span>
          Back up the current data first
          <span className="block text-xs text-muted-foreground">If that backup fails, nothing is restored.</span>
        </span>
      </label>
      {usersRef && (
        <label className="flex items-start gap-2 rounded-xl bg-surface-2 px-3 py-2.5 text-sm text-fg-2">
          <Checkbox
            checked={users}
            onCheckedChange={(c) => {
              setUsers(!!c);
              usersRef.current = !!c;
            }}
            className="mt-0.5"
          />
          <span>
            Also restore the dump&apos;s users and passwords
            <span className="mt-0.5 flex items-start gap-1 text-xs text-warn">
              <TriangleAlert className="mt-px size-3.5 flex-none" /> Only when moving a whole server. The old server&apos;s accounts come back with their passwords and rights, and
              anyone who had them can sign in to this database.
            </span>
            <span className="block text-xs text-muted-foreground">Serve&apos;s own accounts keep their passwords. Leave this off when you only want the data.</span>
          </span>
        </label>
      )}
    </div>
  );
}

function BackupRow({
  b,
  isAdmin,
  onRestore,
  onDelete,
  onTest,
}: {
  b: Backup;
  isAdmin: boolean;
  onRestore: (b: Backup) => void;
  onDelete: (b: Backup) => void;
  /** Database backups: restore into a throwaway database to prove it works. */
  onTest?: (b: Backup) => void;
}) {
  const busy = b.status === "running" || b.restoreStatus === "running";
  // The log opens by itself while something runs and when it failed, until it is closed by hand.
  const [choice, setChoice] = React.useState<boolean | null>(null);
  const open = choice ?? (busy || b.status === "failed" || b.restoreStatus === "failed");
  const logRef = React.useRef<HTMLPreElement>(null);
  React.useEffect(() => {
    if (open && busy && logRef.current && b.log) logRef.current.scrollTop = logRef.current.scrollHeight;
  }, [open, busy, b.log]);
  const available = b.local || b.destination !== "local";
  return (
    <div className="flex flex-col">
      <div className="flex items-center gap-3 px-5 py-3">
        <Led color={b.status === "success" ? "var(--ok)" : b.status === "failed" ? "var(--bad)" : "var(--info)"} pulse={busy} />
        <div className="flex min-w-0 flex-1 flex-col">
          <span className="truncate font-mono text-xs text-fg-2">{b.filename ?? (b.status === "running" ? "Backing up…" : "Failed backup")}</span>
          {b.databases && b.databases.length > 0 && (
            <span className="truncate text-xs text-muted-foreground" title={b.databases.join(", ")}>
              {b.databases.length === 1 ? "Database" : `${b.databases.length} databases`}: {b.databases.join(", ")}
            </span>
          )}
          <span className="flex flex-wrap items-center gap-x-2 text-xs text-muted-foreground">
            <TimeAgo date={b.createdAt} />
            {b.size !== null && <span>· {formatBytes(b.size)}</span>}
            <span>· {triggerLabel[b.trigger] ?? b.trigger}</span>
            {b.status === "running" && <span className="text-info">· {b.trigger === "import" ? "Importing" : "Running"}</span>}
            {b.status === "failed" && b.error && <span className="truncate text-bad">· {b.error}</span>}
            {b.restoreStatus === "running" && <span className="text-info">· Restoring…</span>}
            {b.restoreStatus === "success" && b.restoredAt && (
              <span className="text-ok">
                · Restored <TimeAgo date={b.restoredAt} />
              </span>
            )}
            {b.restoreStatus === "failed" && <span className="text-bad">· Restore failed</span>}
            {b.verifyStatus === "running" && <span className="text-info">· Testing…</span>}
            {b.verifyStatus === "passed" && b.verifiedAt && (
              <span className="text-ok" title={b.verifyDetail ?? undefined}>
                · Tested <TimeAgo date={b.verifiedAt} />
                {b.verifyDetail ? `: ${b.verifyDetail}` : ""}
              </span>
            )}
            {b.verifyStatus === "failed" && (
              <span className="truncate text-bad" title={b.verifyError ?? undefined}>
                · Test failed{b.verifyError ? `: ${b.verifyError}` : ""}
              </span>
            )}
          </span>
        </div>
        <div className="hidden flex-none items-center gap-1.5 sm:flex">
          {b.encrypted && (
            <Badge>
              <Lock /> Encrypted
            </Badge>
          )}
          {b.status === "success" && b.local && (
            <Badge>
              <HardDrive /> Local
            </Badge>
          )}
          {b.s3Status === "uploaded" && (
            <Badge tone="info">
              <Cloud /> Off-site{(b.copies ?? []).filter((c) => c.status === "uploaded").length ? ` ×${1 + (b.copies ?? []).filter((c) => c.status === "uploaded").length}` : ""}
            </Badge>
          )}
          {(b.copies ?? []).some((c) => c.status === "failed") && (
            <Badge tone="bad">
              <CloudOff /> Copy failed
            </Badge>
          )}
          {b.s3Status === "failed" && (
            <Badge tone="bad">
              <CloudOff /> Off-site failed
            </Badge>
          )}
        </div>
        {b.log && (
          <button
            type="button"
            onClick={() => setChoice(!open)}
            className="flex items-center gap-1 rounded-lg px-2 py-1.5 text-xs text-muted-foreground hover:bg-hover hover:text-fg"
            aria-expanded={open}
          >
            Log
            <ChevronDown className={cn("size-3.5 transition-transform", open && "rotate-180")} />
          </button>
        )}
        {!busy && (
          <Menu>
            <MenuTrigger className="rounded-lg p-1.5 text-muted-foreground hover:bg-hover hover:text-fg" aria-label="Backup actions">
              <MoreHorizontal className="size-4" />
            </MenuTrigger>
            <MenuContent>
              {b.status === "success" && available && (
                <>
                  <MenuLinkItem render={<a href={`/api/backups/${b.id}/download`} download />}>
                    <Download /> Download{!b.local ? " from the bucket" : ""}
                  </MenuLinkItem>
                  {isAdmin && (
                    <MenuItem onClick={() => onRestore(b)}>
                      <ArchiveRestore /> Restore
                    </MenuItem>
                  )}
                  {onTest && b.verifyStatus !== "running" && (
                    <MenuItem onClick={() => onTest(b)}>
                      <FlaskConical /> Test restore
                    </MenuItem>
                  )}
                  <MenuSeparator />
                </>
              )}
              <MenuItem danger onClick={() => onDelete(b)}>
                <Trash2 /> Delete
              </MenuItem>
            </MenuContent>
          </Menu>
        )}
      </div>
      {open && b.log && (
        <Copyable value={b.log.trim()} className="mx-5 mb-3">
          <pre ref={logRef} className="max-h-64 overflow-auto rounded-lg bg-sunken py-2 pr-9 pl-3 font-mono text-xs leading-relaxed whitespace-pre-wrap text-fg-2">
            {b.log.trim()}
          </pre>
        </Copyable>
      )}
    </div>
  );
}

export function BackupsManager(props: {
  serviceId: string;
  /** A compose stack's backup key (db:…, volume:…, dir:…). */
  target?: string | null;
  title?: string;
  description?: string;
  /** Shown in the restore question: what gets replaced. */
  restoreWhat?: string;
  /** Only one part: the backups, importing one, or the schedule. Left out: all three. */
  view?: "list" | "import" | "auto";
  /** Extra controls in the schedule column (like "Stop backing up"). */
  aside?: React.ReactNode;
  isAdmin: boolean;
  running: boolean;
  engineLabel: string;
  /** MongoDB: restores can bring back the dump's users. */
  restoresUsers?: boolean;
  extensions: string[];
  maxUpload: string | null;
  schedule: string | null;
  retention: number;
  retentionS3: number | null;
  keepLocal?: boolean;
  timeoutMinutes?: number | null;
  lowPriority?: boolean;
  /** Backups are encrypted with a passphrase. */
  encrypted?: boolean;
  verify?: boolean;
  users?: boolean;
  copyDestinationIds?: string[];
  s3DestinationId: string | null;
  destinations: { id: string; name: string; bucket: string }[];
  timezone: string;
  /** A database service whose backups can take several databases of its server. */
  databaseChoices?: DatabaseChoices | null;
}) {
  const confirm = useConfirm();
  const router = useRouter();
  const pathname = usePathname();
  const [picking, setPicking] = React.useState(false);
  const { data, mutate } = useSWR<{ backups: Backup[] }>(`/api/services/${props.serviceId}/backups${props.target ? `?target=${encodeURIComponent(props.target)}` : ""}`, {
    refreshInterval: (d) => (d?.backups.some((b) => b.status === "running" || b.restoreStatus === "running" || b.verifyStatus === "running") ? 1500 : 10000),
  });

  const run = useAction((databases?: string[], choice?: BackupChoice) => createBackup(props.serviceId, props.target ?? null, { databases, choice }), {
    onSuccess: () => {
      setPicking(false);
      void mutate();
    },
  });
  const choices = props.databaseChoices && props.databaseChoices.databases.length > 1 ? props.databaseChoices : null;
  const restore = useAction((id: string, backupFirst: boolean, users: boolean) => restoreFromBackup(id, { backupFirst, users }), {
    onSuccess: () => void mutate(),
  });
  const remove = useAction(deleteBackup, { onSuccess: () => void mutate() });
  const test = useAction(testBackup, { onSuccess: () => void mutate() });
  const backups = data?.backups ?? [];
  const safety = React.useRef(true);
  const users = React.useRef(false);
  // Database services get the full restore window; compose targets the plain confirmation.
  const [restoring, setRestoring] = React.useState<Backup | null>(null);
  // An import of a database service: its restore window opens once the file is in. Cancelled
  // there (or failed), the import is deleted, as if it had never been uploaded.
  const [awaiting, setAwaiting] = React.useState<string | null>(null);
  const [preparing, setPreparing] = React.useState<Preparing | null>(null);
  // Cancelled while the file was still on its way: that import (by id) is discarded once it is in.
  // `cancelled`: cancelled before the import had an id; the id that comes next is dropped.
  const dropped = React.useRef<string | null>(null);
  const cancelled = React.useRef(false);
  const unconfirmed = React.useRef<string | null>(null);
  const discard = (id: string) => void deleteBackup(id).then(() => mutate());
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs when the import or the list changes
  React.useEffect(() => {
    if (!awaiting) return;
    const b = backups.find((x) => x.id === awaiting);
    if (!b || b.status === "running") return;
    setAwaiting(null);
    setPreparing(null);
    if (dropped.current === b.id) {
      dropped.current = null;
      discard(b.id);
    } else if (b.status === "success") {
      unconfirmed.current = b.id;
      setRestoring(b);
    } else {
      // A toast: the window that showed the file coming in has just closed.
      toast.error("The import failed", b.error ?? undefined);
      discard(b.id);
    }
  }, [awaiting, backups]);
  const toList = () => router.push(pathname.replace(/\/import$/, ""));

  const list = (
    <>
      <Card className="overflow-hidden">
        <CardHeader
          title={props.title ?? "Backups"}
          description={props.description ?? "Consistent dumps taken with the database's own tools. Download, restore or import one."}
          actions={
            <Button
              size="sm"
              variant="primary"
              onClick={() => (props.target || (!choices && !props.isAdmin) ? run.run() : setPicking(true))}
              loading={run.pending && !picking}
              disabled={!props.running}
            >
              <Play /> Back up now
            </Button>
          }
        />
        {backups.length === 0 ? (
          <EmptyState
            icon={<HardDrive />}
            title="No backups yet"
            description={props.running ? "Take a backup now or set a schedule." : props.target ? "Start the stack to take a backup." : "Start the database to take a backup."}
          />
        ) : (
          <div className="divide-y divide-line">
            {backups.map((b) => (
              <BackupRow
                key={b.id}
                b={b}
                isAdmin={props.isAdmin}
                onRestore={async (x) => {
                  if (!props.target) return setRestoring(x);
                  safety.current = true;
                  users.current = false;
                  const ok = await confirm({
                    title: "Restore this backup?",
                    description: `${props.restoreWhat ?? `The current data in ${props.engineLabel}`} is replaced with ${x.filename}.`,
                    confirmLabel: "Restore",
                    danger: true,
                    children: <SafetyToggle valueRef={safety} usersRef={props.restoresUsers ? users : undefined} />,
                  });
                  if (ok) await restore.run(x.id, safety.current, users.current);
                }}
                onTest={props.target ? undefined : (x) => void test.run(x.id)}
                onDelete={async (x) => {
                  if (
                    await confirm({
                      title: "Delete this backup?",
                      description: `${x.filename ?? "The backup"} is removed from this server${x.destination !== "local" ? " and its bucket" : ""}.`,
                      confirmLabel: "Delete",
                      danger: true,
                    })
                  )
                    remove.run(x.id);
                }}
              />
            ))}
          </div>
        )}
      </Card>
    </>
  );
  const importCard = (
    <>
      {props.isAdmin && (
        <ImportCard
          target={props.target ?? null}
          serviceId={props.serviceId}
          running={props.running}
          engineLabel={props.engineLabel}
          restoresUsers={props.restoresUsers}
          extensions={props.extensions}
          maxUpload={props.maxUpload}
          destinations={props.destinations}
          onPreparing={(p) => {
            // A new import starts fresh.
            if (p && !preparing) cancelled.current = false;
            setPreparing(p);
          }}
          onStarted={(id) => {
            void mutate();
            // A database service chooses what to restore next, here; a stack's import restores at once.
            if (id && !props.target) {
              if (cancelled.current) {
                cancelled.current = false;
                dropped.current = id;
              }
              setAwaiting(id);
            } else if (props.view === "import") toList();
          }}
        />
      )}
    </>
  );
  const schedule = (
    <>
      <ScheduleCard
        // The saved settings in the key: after a save the card starts again from what was stored
        // (the server may adjust values), so Unsaved changes and Discard compare with it.
        key={`${props.target ?? "database"}:${JSON.stringify([props.schedule, props.retention, props.retentionS3, props.s3DestinationId, props.keepLocal, props.copyDestinationIds, props.timeoutMinutes, props.lowPriority, props.encrypted, props.verify, props.users, props.databaseChoices?.selected])}`}
        serviceId={props.serviceId}
        target={props.target}
        noun={props.target && !props.target.startsWith("db:") ? "copies" : "dumps"}
        schedule={props.schedule}
        retention={props.retention}
        retentionS3={props.retentionS3}
        keepLocal={props.keepLocal}
        timeoutMinutes={props.timeoutMinutes}
        lowPriority={props.lowPriority}
        encrypted={props.encrypted}
        verify={props.verify}
        users={props.users}
        copyDestinationIds={props.copyDestinationIds}
        s3DestinationId={props.s3DestinationId}
        destinations={props.destinations}
        timezone={props.timezone}
        canEdit={props.isAdmin}
        // The schedule offers the choice with one database too: Every database also takes the ones made later.
        databaseChoices={props.databaseChoices ?? null}
      />
      {props.aside}
    </>
  );
  const saved: Places = { bucket: props.s3DestinationId, local: !props.s3DestinationId || props.keepLocal !== false, copies: props.copyDestinationIds ?? [] };
  const dialogs = (
    <>
      <RestoreDialog
        backup={restoring}
        preparing={preparing}
        onClose={() => {
          setRestoring(null);
          if (unconfirmed.current) discard(unconfirmed.current);
          unconfirmed.current = null;
          // Still uploading: stop it. On its way in: drop it once it is (by id, or the next id).
          if (preparing?.progress != null && preparing.progress < 1) preparing.abort?.();
          else if (awaiting) dropped.current = awaiting;
          else if (preparing) cancelled.current = true;
          setPreparing(null);
        }}
        onStarted={() => {
          unconfirmed.current = null;
          void mutate();
          if (props.view === "import") toList();
        }}
        restoresUsers={props.restoresUsers}
      />
      {picking && (
        <BackupNowDialog
          choices={choices}
          destinations={props.destinations}
          saved={saved}
          users={props.users}
          encrypted={!!props.encrypted}
          canChoose={props.isAdmin}
          pending={run.pending}
          onClose={() => setPicking(false)}
          onRun={(dbs, choice) => void run.run(choices ? dbs : undefined, choice)}
        />
      )}
    </>
  );

  // One part per page (the database's Backups, Import backup and Auto backup pages), or all of them.
  if (props.view)
    return (
      <div className="flex min-w-0 flex-col gap-6">
        {props.view === "list" ? list : props.view === "import" ? importCard : schedule}
        {dialogs}
      </div>
    );
  return (
    <div className="grid grid-cols-1 items-start gap-6 @4xl/page:grid-cols-[minmax(0,1fr)_340px]">
      <div className="flex min-w-0 flex-col gap-6">
        {list}
        {importCard}
      </div>
      <div className="flex flex-col gap-4">{schedule}</div>
      {dialogs}
    </div>
  );
}

/**
 * Back up now: the databases this backup takes (a server with several), and where it goes, whether
 * it holds the users and whether it is encrypted, filled in from the saved settings, for this backup only.
 */
function BackupNowDialog(props: {
  choices: DatabaseChoices | null;
  destinations: { id: string; name: string; bucket: string }[];
  saved: Places;
  /** Left out: the engine has no users to include. */
  users?: boolean;
  encrypted: boolean;
  /** Settings other than the saved ones: admins only. */
  canChoose: boolean;
  pending: boolean;
  onClose: () => void;
  onRun: (databases: string[], choice?: BackupChoice) => void;
}) {
  const { choices } = props;
  const [picked, setPicked] = React.useState<string[]>(() => (choices ? (choices.selected?.length ? choices.selected : defaultDatabases(choices)) : []));
  const [places, setPlaces] = React.useState(props.saved);
  const [users, setUsers] = React.useState(!!props.users);
  const [encrypt, setEncrypt] = React.useState(props.encrypted);
  // Only what differs from the saved settings is sent.
  const choice: BackupChoice = {
    ...(JSON.stringify(places) !== JSON.stringify(props.saved) ? { s3DestinationId: places.bucket, copies: places.copies, local: places.local } : {}),
    ...(props.users !== undefined && users !== !!props.users ? { users } : {}),
    ...(encrypt !== props.encrypted ? { encrypt } : {}),
  };
  return (
    <Dialog open onOpenChange={(o) => !o && !props.pending && props.onClose()}>
      <DialogContent size="md">
        <DialogHeader
          title="Back up now"
          description={props.canChoose ? "Filled in from the backup settings. Changes here are for this backup only." : "Taken with the backup settings."}
        />
        <DialogBody className="flex flex-col gap-5">
          {choices && (
            <Field label="Databases">
              <DatabasePicker choices={choices} value={picked} onChange={setPicked} />
            </Field>
          )}
          {props.canChoose && (
            <Field label="Store in">
              <StoragePlaces destinations={props.destinations} value={places} onChange={setPlaces} />
            </Field>
          )}
          {props.canChoose && (props.users !== undefined || props.encrypted) && (
            <div className="flex flex-col gap-2">
              {props.users !== undefined && (
                <SwitchRow title="Include users and passwords" description="A restore brings them back only when you ask." checked={users} onCheckedChange={setUsers} />
              )}
              {props.encrypted && <SwitchRow title="Encrypt" description="With the backup passphrase." checked={encrypt} onCheckedChange={setEncrypt} />}
            </div>
          )}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={props.onClose} disabled={props.pending}>
            Cancel
          </Button>
          <Button
            variant="primary"
            onClick={() => props.onRun(picked, Object.keys(choice).length ? choice : undefined)}
            loading={props.pending}
            disabled={!!choices && !picked.length}
          >
            {!choices
              ? "Back up now"
              : picked.includes(ALL_DATABASES)
                ? readChoice(picked).skip.length
                  ? `Back up all but ${readChoice(picked).skip.length}`
                  : "Back up every database"
                : `Back up ${picked.length === 1 ? "1 database" : `${picked.length} databases`}`}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
