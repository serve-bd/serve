"use client";

import { showError } from "@/hooks/use-action";
import * as React from "react";
import { createPortal } from "react-dom";
import { useRouter } from "@/hooks/use-router";
import { Check, Loader2, Plus, Settings } from "lucide-react";
import { MenuItem, MenuLabel } from "@/components/ui/menu";
import { Dialog, DialogBody, DialogContent, DialogFooter, DialogHeader, DialogClose } from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/misc";
import { createOrg, switchOrganization } from "@/server/actions/org";

export type OrgItem = { id: string; name: string; logo: string | null; role: string; isRoot: boolean };

/** The organizations in the account menu. `dialogs` goes outside the menu: it stays when the menu closes. */
export function useOrgSwitch({ current, orgs, canCreate }: { current: OrgItem; orgs: OrgItem[]; canCreate: boolean }) {
  const router = useRouter();
  const [createOpen, setCreateOpen] = React.useState(false);
  const [pending, setPending] = React.useState(false);
  // The org being opened. The overlay stays until the shell shows it, so nothing is clicked in the old one meanwhile.
  const [switching, setSwitching] = React.useState<OrgItem | null>(null);
  const [navigating, startNavigation] = React.useTransition();
  const busy = !!switching && (navigating || switching.id !== current.id);
  // Set once the navigation to the other organization has begun.
  const navStarted = React.useRef(false);

  // The switch ends when the shell shows the new organization: the next switch can start. If the
  // navigation finished but the shell still shows the old one, a full load shows the right one.
  React.useEffect(() => {
    if (!switching || navigating || !navStarted.current) return;
    navStarted.current = false;
    if (switching.id === current.id) setSwitching(null);
    else window.location.assign("/");
  }, [switching, navigating, current.id]);

  async function switchTo(org: OrgItem) {
    if (org.id === current.id || switching) return;
    setSwitching(org);
    const res = await switchOrganization(org.id);
    if (!res.ok) {
      setSwitching(null);
      return showError(res.error);
    }
    navStarted.current = true;
    startNavigation(() => {
      router.push("/");
      router.refresh();
    });
  }

  const items = (
    <>
      <MenuLabel>Organizations</MenuLabel>
      <div className="scrollbar-thin max-h-52 overflow-y-auto">
        {orgs.map((o) => (
          <MenuItem key={o.id} onClick={() => switchTo(o)}>
            <span className="flex-1 truncate">{o.name}</span>
            {o.isRoot && <Badge tone="accent">Root</Badge>}
            {o.id === current.id && <Check className="!text-primary" />}
          </MenuItem>
        ))}
      </div>
      <MenuItem onClick={() => router.push("/organization")}>
        <Settings /> Organization settings
      </MenuItem>
      {canCreate && (
        <MenuItem onClick={() => setCreateOpen(true)}>
          <Plus /> Create organization
        </MenuItem>
      )}
    </>
  );

  const dialogs = (
    <>
      {busy && switching && <SwitchingOverlay name={switching.name} />}

      <Dialog open={createOpen} onOpenChange={setCreateOpen}>
        <DialogContent size="sm">
          <form
            onSubmit={async (e) => {
              e.preventDefault();
              const name = String(new FormData(e.currentTarget).get("name"));
              setPending(true);
              const res = await createOrg(name).finally(() => setPending(false));
              if (!res.ok) return showError(res.error);
              setCreateOpen(false);
              router.push("/");
              router.refresh();
            }}
          >
            <DialogHeader title="Create organization" description="Organizations keep projects, integrations and members separate. You will be the owner." />
            <DialogBody>
              <Field label="Name">
                <Input name="name" required minLength={2} autoFocus placeholder="Acme Inc." />
              </Field>
            </DialogBody>
            <DialogFooter>
              <DialogClose render={<Button variant="ghost" size="sm" />}>Cancel</DialogClose>
              <Button type="submit" variant="primary" size="sm" loading={pending}>
                Create organization
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
    </>
  );

  return { items, dialogs };
}

/** Covers the app while another organization opens. It fades in late, so a quick switch does not flash. */
function SwitchingOverlay({ name }: { name: string }) {
  return createPortal(
    <div
      role="status"
      aria-live="polite"
      aria-busy
      className="fixed inset-0 z-[100] flex animate-[fade-in_200ms_ease-out_120ms_both] items-center justify-center bg-bg/70 backdrop-blur-[3px]"
    >
      <div className="flex items-center gap-3 rounded-xl border border-line bg-surface px-4 py-3 shadow-lg">
        <Loader2 className="size-4 animate-spin text-primary" />
        <span className="text-sm text-fg-2">
          Switching to <span className="font-medium text-fg">{name}</span>
        </span>
      </div>
    </div>,
    document.body,
  );
}
