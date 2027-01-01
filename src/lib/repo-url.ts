/** The web page of a commit, for the address styles of the git servers Serve knows. */
export function commitUrl(repository: string, sha: string): string | null {
  const web = repository
    .replace(/^git@([^:]+):/, "https://$1/")
    .replace(/\.git$/, "")
    .replace(/\/$/, "");
  if (!/^https?:\/\//.test(web)) return null;
  // Bitbucket Data Center clones from /scm/project/repo.
  const dc = /^(.+)\/scm\/([^/]+)\/([^/]+)$/.exec(web);
  if (dc) return `${dc[1]}/projects/${dc[2]}/repos/${dc[3]}/commits/${sha}`;
  if (/^https:\/\/bitbucket\.org\//.test(web)) return `${web}/commits/${sha}`;
  return web.includes("gitlab") ? `${web}/-/commit/${sha}` : `${web}/commit/${sha}`;
}
