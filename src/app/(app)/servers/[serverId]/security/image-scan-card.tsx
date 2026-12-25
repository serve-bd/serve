"use client";

import { SettingsCard } from "@/app/(app)/settings/_components/settings-card";
import { SwitchRow } from "@/components/ui/switch";
import { updateServer } from "@/server/actions/servers";

/** Turns image scans on or off for a server; says what it costs, since the list of holes is big. */
export function ImageScanCard({ serverId, enabled }: { serverId: string; enabled: boolean }) {
  return (
    <SettingsCard title="Image scans" initial={{ enabled }} onSave={(v) => updateServer(serverId, { imageScan: v.enabled })}>
      {(v, set) => (
        <SwitchRow
          title="Look for known security holes"
          description={
            enabled && !v.enabled
              ? "Scans stop, and the results and the downloaded list are deleted."
              : "Scans the images of each service after a deploy and once a week. Results are on the service's Security page. Uses about 4 GB of disk on this server, 9 GB for a moment while it updates, and downloads up to 250 MB a day."
          }
          checked={v.enabled}
          onCheckedChange={set("enabled")}
        />
      )}
    </SettingsCard>
  );
}
