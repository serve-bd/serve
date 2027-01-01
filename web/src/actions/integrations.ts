import { type ActionResult, callAction } from "@/lib/call-action";
import type { CfDnsRecord, CfSslMode, GitProviderType, RemoteRepo, S3Input, TunnelDetails, TunnelStatus } from "@/lib/api-types";
import type { RepoWebhook } from "@/lib/service-types";
import type { DnsProvider } from "@/lib/dns-providers";

export const connectCloudflare = (input: { name: string; apiToken: string; originCaKey?: string }) =>
  callAction<
    ActionResult<{
      accounts: number;
    }>
  >("integrations/connectCloudflare", [input]);

/**
 * Start "Connect with Cloudflare". Returns the address to open. With `accountId`, the sign-in renews
 * that account's access (after it was revoked or expired) and keeps its tunnels.
 */
export const startCloudflareOauth = (accountId?: string) => callAction<ActionResult<string>>("integrations/startCloudflareOauth", [accountId]);

/** What stops working when an account is disconnected: its tunnels and the domains they carry. */
export const cloudflareDisconnectImpact = (accountId: string) =>
  callAction<
    ActionResult<
      {
        domains: string[];
        id: string;
        name: string;
        serverName: string;
      }[]
    >
  >("integrations/cloudflareDisconnectImpact", [accountId]);

/**
 * Disconnect an account. Its tunnels are stopped and deleted first (containers, Cloudflare
 * tunnel, the DNS records Serve made for them), so no connector keeps serving traffic.
 */
export const disconnectCloudflare = (accountId: string) => callAction<ActionResult>("integrations/disconnectCloudflare", [accountId]);

export const upsertDnsRecord = (
  accountId: string,
  zoneId: string,
  recordId: string | null,
  input: {
    type: "A" | "AAAA" | "CNAME" | "TXT" | "MX" | "NS" | "CAA" | "SRV";
    name: string;
    content: string;
    proxied?: boolean;
    ttl?: number;
    priority?: number;
    comment?: string;
  },
) => callAction<ActionResult<CfDnsRecord>>("integrations/upsertDnsRecord", [accountId, zoneId, recordId, input]);

export const deleteDnsRecord = (accountId: string, zoneId: string, recordId: string) => callAction<ActionResult>("integrations/deleteDnsRecord", [accountId, zoneId, recordId]);

export const setZoneSsl = (accountId: string, zoneId: string, mode: CfSslMode) => callAction<ActionResult>("integrations/setZoneSsl", [accountId, zoneId, mode]);

export const setZoneAlwaysHttps = (accountId: string, zoneId: string, on: boolean) => callAction<ActionResult>("integrations/setZoneAlwaysHttps", [accountId, zoneId, on]);

export const purgeZoneCache = (accountId: string, zoneId: string) => callAction<ActionResult>("integrations/purgeZoneCache", [accountId, zoneId]);

export const addGitToken = (input: { provider: GitProviderType; name: string; token: string; baseUrl?: string }) =>
  callAction<
    ActionResult<{
      id: string;
      login: string;
      warning: string | null;
    }>
  >("integrations/addGitToken", [input]);

export const createGitOAuthApp = (input: {
  provider: "gitlab" | "gitea" | "bitbucket";
  name: string;
  clientId: string;
  clientSecret: string;
  baseUrl?: string;
  groupPath?: string;
}) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("integrations/createGitOAuthApp", [input]);

/** Deletes the app and its connection (services using it can no longer pull). */
export const deleteGitOAuthApp = (id: string) => callAction<ActionResult>("integrations/deleteGitOAuthApp", [id]);

/** URL of the provider's consent page for an OAuth app. */
export const startGitOAuth = (id: string) => callAction<ActionResult<string>>("integrations/startGitOAuth", [id]);

export const registerServiceWebhook = (serviceId: string) => callAction<ActionResult<RepoWebhook>>("integrations/registerServiceWebhook", [serviceId]);

export const removeServiceWebhook = (serviceId: string) => callAction<ActionResult>("integrations/removeServiceWebhook", [serviceId]);

export const createDeployKey = (name: string) =>
  callAction<
    ActionResult<{
      id: string;
      publicKey: string;
    }>
  >("integrations/createDeployKey", [name]);

export const deleteGitCredential = (id: string) =>
  callAction<
    ActionResult<{
      warning: string;
    } | null>
  >("integrations/deleteGitCredential", [id]);

export const fetchRepositories = (credentialId: string) => callAction<ActionResult<RemoteRepo[]>>("integrations/fetchRepositories", [credentialId]);

export const fetchBranches = (repository: string, credentialId: string | null) => callAction<ActionResult<string[]>>("integrations/fetchBranches", [repository, credentialId]);

export const addS3Destination = (input: S3Input) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("integrations/addS3Destination", [input]);

/** Edit a destination. Access is checked before saving. */
export const updateS3Destination = (
  id: string,
  input:
    | {
        name: string;
        pathPrefix?: string;
        kind?: "s3";
        region?: string;
        endpoint: string;
        bucket: string;
        accessKeyId?: string;
        secretAccessKey?: string;
      }
    | {
        name: string;
        kind: "sftp" | "ftps" | "webdav";
        endpoint: string;
        bucket: string;
        /** SFTP: accept the host key it shows now. FTPS and WebDAV: accept its own certificate. */
        trust?: boolean;
        accessKeyId?: string;
        secretAccessKey?: string;
      },
) => callAction<ActionResult>("integrations/updateS3Destination", [id, input]);

export const deleteS3Destination = (id: string) => callAction<ActionResult>("integrations/deleteS3Destination", [id]);

export const testS3Destination = (id: string) => callAction<ActionResult>("integrations/testS3Destination", [id]);

/** Find the DNS zone (across connected accounts of every provider) that owns a hostname. */
export const findCloudflareZone = (hostname: string) =>
  callAction<
    ActionResult<{
      accountId: string;
      accountName: string;
      provider: DnsProvider;
      zoneId: string;
      zoneName: string;
    } | null>
  >("integrations/findCloudflareZone", [hostname]);

/** Prepare the GitHub App manifest form. The browser posts it to GitHub. */
export const startGithubApp = (input: { organization?: string }) =>
  callAction<
    ActionResult<{
      action: string;
      manifest: string;
    }>
  >("integrations/startGithubApp", [input]);

/** Link to manage which repositories the app can access. */
export const githubAppInstallUrl = (credentialId: string) => callAction<ActionResult<string>>("integrations/githubAppInstallUrl", [credentialId]);

/** Create a tunnel from a server to a connected Cloudflare account. */
export const enableTunnel = (cloudflareAccountId: string, serverId: string) =>
  callAction<
    ActionResult<{
      tunnel: {
        id: string;
        accountId: string;
        serverId: string;
        name: string;
        cfTunnelId: string;
        status: TunnelStatus;
        statusMessage: string | null;
        createdAt: string;
        updatedAt: string;
        domains: never[];
      };
      reconnected: string[];
      failed: {
        hostname: string;
        error: string;
      }[];
    }>
  >("integrations/enableTunnel", [cloudflareAccountId, serverId]);

export const disableTunnel = (tunnelId: string) => callAction<ActionResult>("integrations/disableTunnel", [tunnelId]);

/** Domains (and the dashboard) that stop working when a tunnel is removed. */
export const tunnelImpact = (tunnelId: string) => callAction<ActionResult<string[]>>("integrations/tunnelImpact", [tunnelId]);

/** Live connections and connector state of one tunnel (shown when its row is opened). */
export const tunnelDetails = (tunnelId: string) => callAction<ActionResult<TunnelDetails>>("integrations/tunnelDetails", [tunnelId]);

export const restartTunnelConnector = (tunnelId: string) => callAction<ActionResult>("integrations/restartTunnelConnector", [tunnelId]);

/** Update the connector to the newest image without dropping traffic. */
export const updateTunnelConnector = (tunnelId: string) => callAction<ActionResult>("integrations/updateTunnelConnector", [tunnelId]);

/** Refresh the status of this organization's tunnels that are still starting or down. */
export const refreshTunnels = () => callAction<ActionResult>("integrations/refreshTunnels", []);
