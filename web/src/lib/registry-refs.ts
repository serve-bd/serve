import type { RegistryKind } from "@/lib/api-types";

/** Presets for the registry dialog. The host of "generic" (and self-hosted GitLab) is typed by the user. */
export const registryPresets: Record<RegistryKind, { label: string; host: string; hint: string }> = {
  dockerhub: { label: "Docker Hub", host: "docker.io", hint: "Account settings → Personal access tokens, with Read & Write access." },
  ghcr: { label: "GitHub Container Registry", host: "ghcr.io", hint: "A personal access token (classic) with write:packages and read:packages." },
  gitlab: { label: "GitLab Container Registry", host: "registry.gitlab.com", hint: "A deploy token or access token with read_registry and write_registry." },
  generic: { label: "Other registry", host: "", hint: "Any registry that speaks the Docker Registry HTTP API v2." },
};

/** Repository suggested for a service when none is set yet. */
export function defaultRepository(registry: { namespace: string | null; username: string }, slug: string) {
  const ns = (registry.namespace || registry.username).toLowerCase().replace(/[^a-z0-9._/-]/g, "-");
  return `${ns}/${slug}`.replace(/\/+/g, "/");
}

export const DEFAULT_TAG = "{short}-{deployment}";

/** Fill a tag pattern and make it a valid Docker tag (max 128 chars, [A-Za-z0-9_.-]). */
export function renderTag(pattern: string | null | undefined, vars: { commit?: string | null; deployment: string; branch?: string | null; service: string; now?: Date }) {
  const now = vars.now ?? new Date();
  const commit = vars.commit ?? "";
  const values: Record<string, string> = {
    commit,
    short: commit.slice(0, 7),
    deployment: vars.deployment.slice(0, 8),
    branch: vars.branch ?? "",
    service: vars.service,
    date: now.toISOString().slice(0, 10).replace(/-/g, ""),
  };
  let tag = (pattern?.trim() || DEFAULT_TAG).replace(/\{(\w+)\}/g, (_, key: string) => values[key] ?? "");
  tag = tag
    .replace(/[^A-Za-z0-9_.-]+/g, "-")
    .replace(/-{2,}/g, "-")
    .replace(/^[.-]+|[-.]+$/g, "");
  // A commitless image (no git metadata) still needs a unique, valid tag.
  if (!tag) tag = values.deployment;
  return tag.slice(0, 128);
}
