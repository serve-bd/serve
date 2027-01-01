import { useAction } from "@/hooks/use-action";
import { updateDatabaseSettings } from "@/actions/databases";
import type { RestartPolicy } from "@/lib/service-types";

export type DatabaseSettingsProps = {
  serviceId: string;
  running: boolean;
  isAdmin: boolean;
  /** Choosing the main database needs services.manage, like on Overview. */
  canManage: boolean;
  config: {
    engine: string;
    version: string;
    username: string;
    database: string;
    description: string | null;
    image: string | null;
    initdbArgs: string | null;
    hostAuthMethod: "scram-sha-256" | "md5" | "trust" | null;
    charset: string | null;
    collation: string | null;
    initScripts: { name: string; content: string }[];
    customConfig: string | null;
    extraArgs: string | null;
    tls: { enabled: boolean; mode?: "prefer" | "require" } | null;
    healthcheck: { interval?: number | null; timeout?: number | null; retries?: number | null; startPeriod?: number | null } | null;
    publicPort: number | null;
    publicBind: "0.0.0.0" | "127.0.0.1";
    pooler: { enabled: boolean; mode: "transaction" | "session"; poolSize: number; maxClients: number } | null;
    replica: { enabled: boolean; instances: { id: string; serverId: string }[]; primed?: boolean } | null;
  };
  /** Servers a replica can run on: the database's own and those linked to it privately. */
  replicaServers: { id: string; name: string; home: boolean; linked: boolean }[];
  password: string;
  /** InfluxDB: what apps sign in with, and the organization of its data. */
  token: { value: string; organization: string } | null;
  /** The role cannot see secret values: the password arrives masked. */
  hideSecrets?: boolean;
  engine: {
    label: string;
    image: string;
    versions: string[];
    port: number;
    hasUser: boolean;
    hasDatabase: boolean;
    initScripts: boolean;
    config: { kind: "pg-args" | "file"; placeholder: string; path: string | null };
    tls: boolean;
    healthcheck: string;
  };
  internalUrl: string;
  /** Connection URLs through the pooler (PostgreSQL) and to the read replicas. */
  poolerUrl: string;
  replicaUrl: string;
  /** The name other services use in references: ${{<refName>.DATABASE_URL}}. */
  refName: string;
  restartPolicy: RestartPolicy;
  stopTimeout: number | null;
  /** Called after a save that needs the container recreated. */
  onNeedsRestart: (what: string) => void;
};

export function useDbSave(props: DatabaseSettingsProps, what: string) {
  const save = useAction((patch: Parameters<typeof updateDatabaseSettings>[1]) => updateDatabaseSettings(props.serviceId, patch));
  return async (patch: Parameters<typeof updateDatabaseSettings>[1]) => {
    const r = await save.run(patch);
    if (r?.restart) props.onNeedsRestart(what);
    return r;
  };
}
