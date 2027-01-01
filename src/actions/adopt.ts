import { type ActionResult, callAction } from "@/lib/call-action";
import type { GitProviderType } from "@/lib/api-types";
import type { DbEngine, OutsideNetwork, VolumeMount } from "@/lib/service-types";

/** What moving a container would make, and where it can go. Secrets stay on the server. */
export const adoptionPreview = (raw: { serverId: string; containerId: string }) =>
  callAction<
    ActionResult<{
      name: string;
      running: boolean;
      image: string;
      envKeys: string[];
      volumes: {
        source: string;
        mountPath: string;
        kind: "volume" | "file" | "bind";
      }[];
      ports: string[];
      networks: OutsideNetwork[];
      hostname: string | null;
      notes: string[];
      blockers: string[];
      database: {
        passwordFound: boolean;
        loginWorks: boolean;
        database: string;
        username: string;
        engine: DbEngine;
        version: string;
        dataMountPath: string;
        pgdata: string | null;
        /** Mounts other than the data. */
        volumes: VolumeMount[];
        /** Volume name or host path holding the data, and where it is mounted. */
        dataVolume: string;
        extraArgs: string | null;
        publicPort: number | null;
        publicBind: "0.0.0.0" | "127.0.0.1" | undefined;
        /** Variables a database service of Serve does not keep. */
        droppedEnv: string[];
      } | null;
      databaseProblems: string[];
      git: {
        repository: string | null;
        branch: string | null;
        revision: string | null;
      };
      credentials: {
        id: string;
        name: string;
        provider: GitProviderType;
      }[];
      projects: {
        environments: {
          id: string;
          name: string;
        }[];
        id: string;
        name: string;
      }[];
    }>
  >("adopt/adoptionPreview", [raw]);

/** Moves a container into a project (a service takes its place on the same data, ports and names), or copies it. */
export const moveContainerIntoProject = (raw: {
  serverId: string;
  containerId: string;
  projectId: string;
  environmentId: string;
  as: "database" | "container";
  name?: string;
  mode?: "move" | "copy";
  password?: string;
  /** Containers: deploy from this repository after the move. */
  git?: {
    repository: string;
    branch?: string;
    credentialId?: string | null;
  } | null;
}) =>
  callAction<
    ActionResult<{
      id: string;
      projectId: string;
      deploymentId: string;
    }>
  >("adopt/moveContainerIntoProject", [raw]);
