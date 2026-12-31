import type Docker from "dockerode";
import type { DeploymentTrigger } from "@/server/db/schema";
import { pullImage, type RegistryAuth } from "@/server/docker/client";
import { sleep } from "./containers";

/** These often run seconds after something pushed the image. */
const AFTER_PUSH: DeploymentTrigger[] = ["deploy-hook", "webhook", "api", "cli"];
export const runsAfterPush = (trigger: DeploymentTrigger) => AFTER_PUSH.includes(trigger);

const WAITS_MS = [5_000, 10_000, 15_000, 30_000];

/** Why another try can help, or null. Words only: a number can be part of an image's name. */
export function retryReason(message: string, justPushed: boolean): string | null {
  if (/denied|unauthorized|no matching manifest/i.test(message)) return null;
  if (/: not found|manifest unknown/i.test(message)) return justPushed ? "the registry may not show a new push yet" : null;
  if (
    /too many requests|bad gateway|service unavailable|gateway time-?out|i\/o timeout|handshake timeout|connection (reset|refused)|unexpected EOF|Client\.Timeout|deadline exceeded/i.test(
      message,
    )
  )
    return "the registry had a problem that can pass";
  return null;
}

/**
 * Pulls the image a deployment runs, and tries again for about a minute when that can help: a
 * registry can answer "not found" for some seconds after a push moved the tag.
 */
export async function pullForDeploy(
  image: string,
  opts: { justPushed: boolean; log: (line: string) => void; auth: RegistryAuth | null; docker: Docker; platform?: string | null; signal?: AbortSignal },
) {
  for (let i = 0; ; i++) {
    try {
      return await pullImage(image, opts.log, opts.auth, opts.docker, opts.platform);
    } catch (e) {
      const message = (e as Error).message;
      const why = i < WAITS_MS.length ? retryReason(message, opts.justPushed) : null;
      if (!why) throw e;
      opts.log(message.split("\n")[0]);
      opts.log(`Trying again in ${WAITS_MS[i] / 1000} seconds: ${why}.`);
      await sleep(WAITS_MS[i], opts.signal);
    }
  }
}
