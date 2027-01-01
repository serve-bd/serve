import { RefreshCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { DatabaseSettingsProps } from "./database-save";
import { DetailsSection } from "./database-details";
import { CredentialsSection } from "./database-credentials";
import { InitializationSection } from "./database-initialization";
import { ConfigurationSection, NetworkSection, TlsSection, HealthSection } from "./database-network";
import { PoolingSection, ReplicaSection } from "./database-addons";

export function DatabaseSections({ section, ...props }: DatabaseSettingsProps & { section: string }) {
  switch (section) {
    case "details":
      return <DetailsSection {...props} />;
    case "credentials":
      return <CredentialsSection {...props} />;
    case "initialization":
      return <InitializationSection {...props} />;
    case "configuration":
      return <ConfigurationSection {...props} />;
    case "network":
      return <NetworkSection {...props} />;
    case "tls":
      return <TlsSection {...props} />;
    case "health":
      return <HealthSection {...props} />;
    case "pooling":
      return <PoolingSection {...props} />;
    case "replica":
      return <ReplicaSection {...props} />;
    default:
      return null;
  }
}

/** Sticky bar shown after saving settings that need the database container recreated. */
export function ApplyBar({ pending, running, onApply, applying }: { pending: string[]; running: boolean; onApply: () => void; applying: boolean }) {
  if (!pending.length) return null;
  return (
    <div className="sticky top-15 z-20 flex flex-col gap-2 rounded-xl border border-primary/30 bg-surface/95 px-4 py-3 shadow-md backdrop-blur-xl sm:flex-row sm:items-center sm:justify-between">
      <div className="flex min-w-0 flex-col">
        <span className="text-sm font-medium text-fg">Restart to apply</span>
        <span className="truncate text-xs text-muted-foreground">
          {pending.join(", ")} changed.{" "}
          {running
            ? pending.includes("Version")
              ? "The database is offline until the change is done."
              : "The database restarts with a short downtime."
            : "Applies on the next start."}
        </span>
      </div>
      {running && (
        <Button size="sm" variant="primary" loading={applying} onClick={onApply}>
          <RefreshCw /> Apply and restart
        </Button>
      )}
    </div>
  );
}
