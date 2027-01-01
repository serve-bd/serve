import * as React from "react";
import { Navigate, type RouteObject } from "react-router";
import NothingHere from "@/screens/not-found";
import { Shell } from "./frames/shell";
import { type DataOf, type Early, reloadOnce } from "./lib/page/early";
import { deploymentsShown, environmentQuery } from "./lib/page/queries";
import { Broken, Loading } from "./lib/page/states";

/**
 * A page: its file, loaded when it opens, and the address of its data (what the file gives usePage or useData). With that
 * the data can be on its way before the file is here. tests/page-data.test.ts checks that the two are the same.
 */
function page(code: () => Promise<{ default: React.ComponentType }>, data?: DataOf) {
  let here: React.ComponentType | undefined;
  const get = async () => {
    const file = await code();
    here = file.default;
    return file;
  };
  const Later = React.lazy(() => get().catch(reloadOnce));
  // With its file here, the page is drawn at once: `lazy` would show grey boxes first, and React keeps those for 300 ms.
  const Page = () => React.createElement(React.useState(() => here ?? Later)[0]);
  const handle: Early = { code: get, data };
  return {
    element: (
      <React.Suspense fallback={<Loading />}>
        <Page />
      </React.Suspense>
    ),
    handle,
  };
}

const projectSettings: DataOf = (p, q) => `/api/app/projects/${p.projectId}/settings${environmentQuery(q)}`;

/** An old address of a page. */
const moved = (path: string, to: string): RouteObject[] => [{ path, element: React.createElement(Navigate, { to, replace: true }) }];

/** Those with the menu around them. */
const inside: RouteObject[] = [
  { path: "/", ...page(() => import("./pages/overview"), "/api/app/overview") },
  { path: "/projects", ...page(() => import("./pages/projects"), "/api/app/projects") },
  {
    ...page(() => import("./pages/project/layout")),
    children: [
      {
        path: "/projects/:projectId/new",
        ...page(
          () => import("./pages/service/new"),
          (p, q) => `/api/app/projects/${p.projectId}/new-service?env=${encodeURIComponent(q.get("env") ?? "")}`,
        ),
      },
      {
        path: "/projects/:projectId",
        ...page(
          () => import("./pages/project/overview"),
          (p, q) => `/api/app/projects/${p.projectId}/view${environmentQuery(q)}`,
        ),
      },
      { path: "/projects/:projectId/tasks", ...page(() => import("./pages/project/tasks"), "/api/app/projects/:projectId/widgets/tasks") },
      { path: "/projects/:projectId/backups", ...page(() => import("./pages/project/backups"), "/api/app/projects/:projectId/widgets/backups") },
      { path: "/projects/:projectId/usage", ...page(() => import("./pages/project/usage"), "/api/app/projects/:projectId/widgets/usage") },
      { path: "/projects/:projectId/activity", ...page(() => import("./pages/project/activity"), "/api/app/projects/:projectId/activity") },
      { path: "/projects/:projectId/domains", ...page(() => import("./pages/project/domains"), "/api/app/projects/:projectId/domains") },
      { path: "/projects/:projectId/uptime", ...page(() => import("./pages/project/uptime"), "/api/app/projects/:projectId/uptime") },
      {
        path: "/projects/:projectId/deployments",
        ...page(
          () => import("./pages/project/deployments"),
          (p, q) => `/api/app/projects/${p.projectId}/deployments?show=${deploymentsShown(q)}`,
        ),
      },
      {
        ...page(() => import("./pages/service/layout"), "/api/app/projects/:projectId/services/:serviceId/frame"),
        children: [
          { path: "/projects/:projectId/services/:serviceId", ...page(() => import("./pages/service/overview"), "/api/app/projects/:projectId/services/:serviceId/overview") },
          {
            path: "/projects/:projectId/services/:serviceId/security",
            ...page(() => import("./pages/service/security"), "/api/app/projects/:projectId/services/:serviceId/security"),
          },
          {
            path: "/projects/:projectId/services/:serviceId/branches",
            ...page(() => import("./pages/service/branches"), "/api/app/projects/:projectId/services/:serviceId/branches"),
          },
          {
            path: "/projects/:projectId/services/:serviceId/variables",
            ...page(() => import("./pages/service/variables"), "/api/app/projects/:projectId/services/:serviceId/variables"),
          },
          {
            path: "/projects/:projectId/services/:serviceId/backups",
            ...page(() => import("./pages/service/backups"), "/api/app/projects/:projectId/services/:serviceId/backups"),
          },
          {
            path: "/projects/:projectId/services/:serviceId/backups/import",
            ...page(() => import("./pages/service/backups"), "/api/app/projects/:projectId/services/:serviceId/backups"),
          },
          {
            path: "/projects/:projectId/services/:serviceId/backups/auto",
            ...page(() => import("./pages/service/backups"), "/api/app/projects/:projectId/services/:serviceId/backups"),
          },
          { path: "/projects/:projectId/services/:serviceId/users", ...page(() => import("./pages/service/users"), "/api/app/projects/:projectId/services/:serviceId/users") },
          { path: "/projects/:projectId/services/:serviceId/data", ...page(() => import("./pages/service/data"), "/api/app/projects/:projectId/services/:serviceId/data") },
          { path: "/projects/:projectId/services/:serviceId/deployments", ...page(() => import("./pages/service/deployments")) },
          {
            path: "/projects/:projectId/services/:serviceId/deployments/:deploymentId",
            ...page(() => import("./pages/service/deployment"), "/api/app/projects/:projectId/services/:serviceId/deployments/:deploymentId"),
          },
          { path: "/projects/:projectId/services/:serviceId/tasks", ...page(() => import("./pages/service/tasks")) },
          {
            path: "/projects/:projectId/services/:serviceId/previews",
            ...page(() => import("./pages/service/previews"), "/api/app/projects/:projectId/services/:serviceId/previews"),
          },
          {
            path: "/projects/:projectId/services/:serviceId/metrics",
            ...page(() => import("./pages/service/metrics"), "/api/app/projects/:projectId/services/:serviceId/metrics"),
          },
          { path: "/projects/:projectId/services/:serviceId/logs", ...page(() => import("./pages/service/logs"), "/api/app/projects/:projectId/services/:serviceId/logs") },
          { path: "/projects/:projectId/services/:serviceId/console", ...page(() => import("./pages/service/console")) },
          { path: "/projects/:projectId/services/:serviceId/files", ...page(() => import("./pages/service/files")) },
          {
            path: "/projects/:projectId/services/:serviceId/domains",
            ...page(() => import("./pages/service/domains"), "/api/app/projects/:projectId/services/:serviceId/domains"),
          },
          {
            path: "/projects/:projectId/services/:serviceId/settings/:section",
            ...page(() => import("./pages/service/settings"), "/api/app/projects/:projectId/services/:serviceId/settings/:section"),
          },
          { path: "/projects/:projectId/services/:serviceId/settings", ...page(() => import("./pages/service/settings-index")) },
        ],
      },
      {
        ...page(() => import("./pages/project/settings-layout")),
        children: [
          { path: "/projects/:projectId/settings", ...page(() => import("./pages/project/settings-general"), projectSettings) },
          { path: "/projects/:projectId/settings/variables", ...page(() => import("./pages/project/settings-variables"), projectSettings) },
          { path: "/projects/:projectId/settings/environments", ...page(() => import("./pages/project/settings-environments"), projectSettings) },
          { path: "/projects/:projectId/settings/danger", ...page(() => import("./pages/project/settings-danger"), projectSettings) },
          { path: "/projects/:projectId/settings/deploys", ...page(() => import("./pages/project/settings-deploys"), "/api/app/projects/:projectId/deploy-rules") },
        ],
      },
    ],
  },
  { path: "/projects/new", ...page(() => import("./pages/project/new")) },
  { path: "/servers", ...page(() => import("./pages/servers"), "/api/app/servers") },
  { path: "/servers/new", ...page(() => import("./pages/server/new"), "/api/app/servers/new") },
  {
    ...page(() => import("./pages/server/layout"), "/api/app/servers/:serverId/frame"),
    children: [
      { path: "/servers/:serverId", ...page(() => import("./pages/server/general"), "/api/app/servers/:serverId/general") },
      { path: "/servers/:serverId/services", ...page(() => import("./pages/server/services"), "/api/app/servers/:serverId/services") },
      { path: "/servers/:serverId/metrics", ...page(() => import("./pages/server/metrics"), "/api/app/servers/:serverId/metrics") },
      { path: "/servers/:serverId/domains", ...page(() => import("./pages/server/domains"), "/api/app/servers/:serverId/domains") },
      { path: "/servers/:serverId/network", ...page(() => import("./pages/server/network"), "/api/app/servers/:serverId/network") },
      { path: "/servers/:serverId/sharing", ...page(() => import("./pages/server/sharing"), "/api/app/servers/:serverId/sharing") },
      { path: "/servers/:serverId/proxy", ...page(() => import("./pages/server/proxy"), "/api/app/servers/:serverId/access") },
      { path: "/servers/:serverId/resources", ...page(() => import("./pages/server/resources"), "/api/app/servers/:serverId/access") },
      { path: "/servers/:serverId/builds", ...page(() => import("./pages/server/builds"), "/api/app/servers/:serverId/builds") },
      { path: "/servers/:serverId/terminal", ...page(() => import("./pages/server/terminal"), "/api/app/servers/:serverId/access") },
      { path: "/servers/:serverId/files", ...page(() => import("./pages/server/files"), "/api/app/servers/:serverId/access") },
      { path: "/servers/:serverId/cleanup", ...page(() => import("./pages/server/cleanup"), "/api/app/servers/:serverId/cleanup") },
      { path: "/servers/:serverId/updates", ...page(() => import("./pages/server/updates"), "/api/app/servers/:serverId/updates") },
      { path: "/servers/:serverId/security", ...page(() => import("./pages/server/security"), "/api/app/servers/:serverId/scans") },
      { path: "/servers/:serverId/alerts", ...page(() => import("./pages/server/alerts"), "/api/app/servers/:serverId/alerts") },
      { path: "/servers/:serverId/danger", ...page(() => import("./pages/server/danger"), "/api/app/servers/:serverId/danger") },
    ],
  },
  { path: "/templates", ...page(() => import("./pages/templates"), "/api/app/templates") },
  {
    path: "/templates/new",
    ...page(
      () => import("./pages/template"),
      (_, q) => `/api/app/templates/new?${q}`,
    ),
  },
  { path: "/templates/:templateId", ...page(() => import("./pages/template"), "/api/app/templates/:templateId") },
  {
    path: "/account",
    ...page(
      () => import("./pages/account"),
      (_, q) => `/api/app/page/account?${q}`,
    ),
  },
  { path: "/terminal", ...page(() => import("./pages/pick-target"), "/api/app/page/targets") },
  { path: "/files", ...page(() => import("./pages/pick-target"), "/api/app/page/targets") },
  { path: "/status-pages", ...page(() => import("./pages/status-pages"), "/api/app/page/status-pages") },
  { path: "/status-pages/:pageId", ...page(() => import("./pages/status-page"), "/api/app/page/status-page/:pageId") },
  { path: "/integrations/git", ...page(() => import("./pages/integrations/git"), "/api/app/page/git") },
  { path: "/integrations/dns", ...page(() => import("./pages/integrations/dns"), "/api/app/page/dns") },
  { path: "/integrations/secrets", ...page(() => import("./pages/integrations/secrets"), "/api/app/page/secrets") },
  { path: "/integrations/log-drains", ...page(() => import("./pages/integrations/log-drains"), "/api/app/page/log-drains") },
  { path: "/integrations/ai", ...page(() => import("./pages/integrations/ai"), "/api/app/page/ai") },
  { path: "/integrations/tailscale", ...page(() => import("./pages/integrations/tailscale"), "/api/app/page/tailscale") },
  { path: "/integrations/cloudflare", ...page(() => import("./pages/integrations/cloudflare"), "/api/app/page/cloudflare") },
  { path: "/integrations/cloudflare/:accountId", ...page(() => import("./pages/integrations/cloudflare"), "/api/app/page/cloudflare-account/:accountId") },
  { path: "/integrations/cloudflare/:accountId/:zoneId", ...page(() => import("./pages/integrations/cloudflare-zone"), "/api/app/page/cloudflare-zone/:accountId/:zoneId") },
  { path: "/integrations/notifications/new/:provider", ...page(() => import("./pages/integrations/channel"), "/api/app/page/new-channel/:provider") },
  { path: "/integrations/notifications/:channelId", ...page(() => import("./pages/integrations/channel"), "/api/app/page/channel/:channelId") },
  {
    path: "/agent",
    ...page(() => import("./pages/agent"), "/api/app/page/agent"),
    children: [{ path: ":chatId", element: null }],
  },
  // The pages of the one server there was, before there could be more.
  ...moved("/server", "/servers/local"),
  ...moved("/server/domains", "/servers/local/domains"),
  ...moved("/server/proxy", "/servers/local/proxy"),
  ...moved("/server/resources", "/servers/local/resources"),
  ...moved("/server/terminal", "/servers/local/terminal"),
  ...moved("/server/cleanup", "/servers/local/cleanup"),
  ...moved("/server/metrics", "/servers/local/metrics"),
  ...moved("/server/advanced", "/settings/advanced"),
  ...moved("/server/security", "/settings/security"),
  ...moved("/server/*", "/servers/local"),
  { path: "/monitoring", ...page(() => import("./pages/monitoring"), "/api/app/monitoring") },
  { path: "/activity", ...page(() => import("./pages/activity"), "/api/app/activity") },
  { path: "/tags", ...page(() => import("./pages/organization/tags"), "/api/app/tags") },
  { path: "/organization", ...page(() => import("./pages/organization/general"), "/api/app/organization") },
  { path: "/organization/members", ...page(() => import("./pages/organization/members"), "/api/app/members") },
  { path: "/organization/roles", ...page(() => import("./pages/organization/roles"), "/api/app/roles") },
  {
    ...page(() => import("./pages/settings/layout")),
    children: [
      { path: "/settings", ...page(() => import("./pages/settings/general"), "/api/app/settings/general") },
      ...moved("/settings/dashboard", "/settings"),
      { path: "/settings/security", ...page(() => import("./pages/settings/security"), "/api/app/page/security") },
      { path: "/settings/updates", ...page(() => import("./pages/settings/updates"), "/api/app/page/updates") },
      { path: "/settings/sign-in", ...page(() => import("./pages/settings/sign-in"), "/api/app/page/sign-in") },
      { path: "/settings/jobs", ...page(() => import("./pages/settings/jobs"), "/api/app/settings/jobs") },
      { path: "/settings/organizations/:orgId", ...page(() => import("./pages/settings/organization"), "/api/app/settings/organizations/:orgId") },
      { path: "/settings/branding", ...page(() => import("./pages/settings/branding"), "/api/app/settings/branding") },
      { path: "/settings/organizations", ...page(() => import("./pages/settings/organizations"), "/api/app/settings/organizations") },
      { path: "/settings/users", ...page(() => import("./pages/settings/users"), "/api/app/settings/users") },
      { path: "/settings/email", ...page(() => import("./pages/settings/email"), "/api/app/settings/email") },
      { path: "/settings/advanced", ...page(() => import("./pages/settings/advanced"), "/api/app/settings/advanced") },
      { path: "/settings/backups", ...page(() => import("./pages/settings/backups"), "/api/app/settings/backups") },
    ],
  },
  { path: "/integrations/registries", ...page(() => import("./pages/integrations/registries"), "/api/app/registries") },
  { path: "/integrations/storage", ...page(() => import("./pages/integrations/storage"), "/api/app/storage") },
  { path: "/integrations/notifications", ...page(() => import("./pages/integrations/notifications"), "/api/app/notifications") },
  { path: "/integrations/metrics", ...page(() => import("./pages/integrations/metrics-export"), "/api/app/metrics-export") },
  { path: "/ai-tools", ...page(() => import("./pages/ai-tools"), "/api/app/ai-tools") },
  { path: "/domains", ...page(() => import("./pages/domains"), "/api/app/domains") },
  { path: "/certificates", ...page(() => import("./pages/certificates"), "/api/app/certificates") },
  {
    path: "/shared-variables",
    ...page(
      () => import("./pages/organization/shared-variables"),
      (_, q) => `/api/app/shared-variables${q.size ? `?${q}` : ""}`,
    ),
  },
  { path: "/private-networks", ...page(() => import("./pages/private-networks"), "/api/app/private-networks") },
  ...moved("/keys", "/keys/api-tokens"),
  ...moved("/organization/tokens", "/keys/api-tokens"),
  ...moved("/settings/keys", "/keys/ssh"),
  {
    ...page(() => import("./pages/organization/keys-layout")),
    children: [
      { path: "/keys/api-tokens", ...page(() => import("./pages/organization/api-tokens"), "/api/app/api-tokens") },
      { path: "/keys/ssh", ...page(() => import("./pages/organization/ssh-keys"), "/api/app/ssh-keys") },
    ],
  },
  { path: "/organization/usage", ...page(() => import("./pages/organization/usage"), "/api/app/usage") },
  { path: "*", element: React.createElement(NothingHere) },
];

/** Keep in step with KNOWN in src/server/src/dashboard/pages.rs. */
export const routes: RouteObject[] = [
  { path: "/login", ...page(() => import("./pages/auth/login")) },
  { path: "/setup", ...page(() => import("./pages/auth/setup")) },
  { path: "/invite/:id", ...page(() => import("./pages/auth/invite")) },
  { path: "/forgot-password", ...page(() => import("./pages/auth/forgot-password")) },
  { path: "/reset-password", ...page(() => import("./pages/auth/reset-password")) },
  { path: "/cli/login", ...page(() => import("./pages/auth/cli-login")) },
  { path: "/gate", ...page(() => import("./pages/auth/gate")) },
  { path: "/oauth/authorize", ...page(() => import("./pages/auth/oauth-authorize")) },
  { path: "/onboarding", ...page(() => import("./pages/auth/onboarding")) },
  { path: "/no-organization", ...page(() => import("./pages/auth/no-organization")) },
  {
    element: <Shell />,
    children: [{ errorElement: <Broken />, children: inside }],
  },
].map((route) => ({ errorElement: <Broken />, ...route }));
