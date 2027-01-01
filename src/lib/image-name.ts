export const DOCKER_HUB = new Set(["docker.io", "index.docker.io", "registry-1.docker.io"]);

/** host, repository and tag of an image reference ("nginx" is docker.io/library/nginx). */
export function splitImage(image: string): { host: string; repo: string; tag: string | null } {
  let rest = image.trim().replace(/@sha256:[a-f0-9]+$/i, "");
  let tag: string | null = null;
  const colon = rest.lastIndexOf(":");
  if (colon > rest.lastIndexOf("/")) {
    tag = rest.slice(colon + 1);
    rest = rest.slice(0, colon);
  }
  const first = rest.split("/")[0];
  let host = "docker.io";
  if (rest.includes("/") && (first.includes(".") || first.includes(":") || first === "localhost")) {
    host = first.toLowerCase();
    rest = rest.slice(first.length + 1);
  }
  if (DOCKER_HUB.has(host)) host = "docker.io";
  if (host === "docker.io" && !rest.includes("/")) rest = `library/${rest}`;
  return { host, repo: rest.toLowerCase(), tag };
}
