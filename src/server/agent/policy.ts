import type { ApiRoute, Method } from "@/server/api/router";

/*
 * What the AI agent may do with each API operation. The AI reads logs, commit messages and pages
 * written by strangers, who can try to give it orders, so this does not depend on the AI:
 * - read: runs at once.
 * - ask: runs after the person allows that exact call. Every operation that is not a GET.
 * - deny: never, whatever the person or the AI says.
 * A GET that is not sorted here is denied, and tests/agent-policy.test.ts fails until it is.
 */
export type Policy = "read" | "ask" | "deny";

/** GET operations that only show how things are set up and doing. */
export const READS = new Set([
  "/permissions",
  "/organization",
  "/members",
  "/roles",
  "/activity",
  "/projects",
  "/projects/{projectId}",
  "/projects/{projectId}/variables",
  "/projects/{projectId}/deploy-rules",
  "/projects/{projectId}/environments",
  "/environments/{environmentId}",
  "/environments/{environmentId}/variables",
  "/environments/{environmentId}/kept-data",
  "/environments/{environmentId}/stacks",
  "/environments/{environmentId}/stacks/export",
  "/stack-runs/{runId}",
  "/variables",
  "/servers/{serverId}/variables",
  "/deployments",
  "/deployments/{deploymentId}",
  "/deployments/{deploymentId}/logs",
  "/services",
  "/services/{serviceId}",
  "/services/{serviceId}/serve-json",
  "/services/{serviceId}/proxy",
  "/services/{serviceId}/approval",
  "/services/{serviceId}/compose",
  "/services/{serviceId}/compose/mounts",
  "/services/{serviceId}/pull-requests",
  "/services/{serviceId}/deployments",
  "/services/{serviceId}/variables",
  "/services/{serviceId}/domains",
  "/services/{serviceId}/backups",
  "/services/{serviceId}/backups/settings",
  "/services/{serviceId}/compose-backups",
  "/services/{serviceId}/request-log",
  "/services/{serviceId}/request-log/settings",
  "/services/{serviceId}/scan",
  "/services/{serviceId}/logs",
  "/services/{serviceId}/logs/removed",
  "/services/{serviceId}/containers",
  "/services/{serviceId}/exec",
  "/services/{serviceId}/connection",
  "/services/{serviceId}/database/dependents",
  "/services/{serviceId}/database/replicas",
  "/services/{serviceId}/database/main",
  "/services/{serviceId}/branches",
  "/services/{serviceId}/users",
  "/services/{serviceId}/data",
  "/services/{serviceId}/data/structure",
  "/services/{serviceId}/tasks",
  "/tasks/{taskId}/runs",
  "/services/{serviceId}/monitor",
  "/services/{serviceId}/files",
  "/servers/{serverId}/files",
  "/backups/{backupId}/contents",
  "/tags",
  "/servers",
  "/servers/{serverId}",
  "/servers/{serverId}/os-updates",
  "/servers/{serverId}/proxy/files",
  "/servers/{serverId}/proxy/history",
  "/servers/{serverId}/proxy/logs",
  "/servers/{serverId}/tailscale",
  "/proxy/custom-config",
  "/ssh-keys",
  "/certificates",
  "/certificates/{certificateId}/logs",
  "/registries",
  "/s3-destinations",
  "/notification-channels",
  "/notification-channels/types",
  "/secret-providers",
  "/cloudflare/accounts",
  "/cloudflare/accounts/{accountId}/zones",
  "/cloudflare/accounts/{accountId}/zones/{zoneId}/dns",
  "/cloudflare/accounts/{accountId}/tunnels",
  "/git/credentials",
  "/git/credentials/{credentialId}/repositories",
  "/git/branches",
  "/templates",
  "/templates/{templateId}",
  "/instance/updates",
  "/instance/backups",
  "/log-drains",
  "/tailscale/tailnets",
  "/private-networks",
  "/status-pages",
  "/status-pages/{pageId}",
  "/status-pages/{pageId}/components",
  "/status-pages/{pageId}/incidents",
]);

/** GETs that show what the users of an app stored, or people outside the organization: only when allowed. */
export const ASK_FIRST = new Set(["/services/{serviceId}/data/keys", "/services/{serviceId}/data/key", "/status-pages/{pageId}/subscribers", "/invitations"]);

/** Never: secrets, whole files, live shells, and what would let the agent act without the person. */
export const DENIED = new Set([
  "GET /me",
  "GET /metrics",
  "GET /tokens",
  "POST /tokens",
  "PATCH /tokens/{tokenId}",
  "POST /tokens/{tokenId}/rotate",
  "DELETE /tokens/{tokenId}",
  "GET /services/{serviceId}/env",
  "GET /services/{serviceId}/users/{username}/connection",
  "POST /services/{serviceId}/users",
  "POST /services/{serviceId}/users/{username}/password",
  "GET /backups/{backupId}/download",
  "POST /servers/{serverId}/tailscale/join-command",
]);

export function policyOf(route: ApiRoute): Policy {
  if (DENIED.has(`${route.method} ${route.path}`) || route.path.includes("/terminal")) return "deny";
  // The agent never has this right, whatever the person's role.
  if (route.needs.includes("variables.view-secrets")) return "deny";
  // A file as the body or the answer: nothing the AI can carry, and its content may hold anything.
  if (route.consumes || (route.produces && !/^text\/plain/.test(route.produces))) return "deny";
  if (route.method !== "GET") return "ask";
  return READS.has(route.path) ? "read" : ASK_FIRST.has(route.path) ? "ask" : "deny";
}

/** Operations the dashboard asks the account's password for: the agent is no way around it. */
const PASSWORD = new Set([
  "/services/{serviceId}",
  "/projects/{projectId}",
  "/environments/{environmentId}",
  "/servers/{serverId}",
  "/kept-data/{kind}/{keptId}",
  "/environments/{environmentId}/stacks/{name}",
]);
export const needsPassword = (route: { method: Method; path: string }) => route.method === "DELETE" && PASSWORD.has(route.path);

/** Something is lost for good: the card is red. */
export function isDangerous(route: { method: Method; path: string }, body: unknown) {
  if (route.method === "DELETE") return true;
  if (/\/(restore|reset|import|cleanup|changes|promote)$/.test(route.path)) return true;
  return (body as { op?: unknown } | null)?.op === "delete";
}
