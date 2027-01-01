import { useParams } from "react-router";
import { statusText } from "@/components/ui/status";
import type { ServerFrameData } from "@/app/(app)/servers/[serverId]/server-frame";

/** GET /api/app/servers/{id}/frame */
export type ServerFrameAnswer = Omit<ServerFrameData, "issues" | "warn"> & {
  warn: Pick<ServerFrameData["warn"], "mesh" | "updates" | "alerts">;
  statusMessage: string | null;
  asksHealth: boolean;
  cleanupDiskThreshold: number;
};
/** What the running server says; null when it does not answer in time. */
export type ServerHealth = { issues: string[]; proxy: boolean; diskPercent: number } | null;

/** The frame's data. `health` is undefined until the server answered: what the last check saw counts. */
export function serverFrame({ statusMessage, asksHealth, cleanupDiskThreshold, warn, ...frame }: ServerFrameAnswer, health: ServerHealth | undefined): ServerFrameData {
  const issues = () => {
    if (!asksHealth) return [statusMessage ?? statusText(frame.server.status, "server")];
    if (health === undefined) return [];
    if (health) return health.issues;
    return frame.server.status === "ready" ? ["The server did not answer in time"] : [statusMessage ?? statusText(frame.server.status, "server")];
  };
  return { ...frame, warn: { ...warn, proxy: !!health && !health.proxy, disk: !!health && health.diskPercent >= cleanupDiskThreshold }, issues: issues() };
}

/** The addresses of a server's data, from the address of the page: its own, and what the running server says. */
export function useServerApi() {
  const id = encodeURIComponent(useParams().serverId ?? "");
  return { page: (part: string) => `/api/app/servers/${id}/${part}`, live: (part: string) => `/api/app/server/${id}/${part}` };
}
