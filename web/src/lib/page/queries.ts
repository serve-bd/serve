/** Parts of a data address that come from the query of the page. */

/** The environment in the address; none: the project's first. */
export function environmentQuery(query: URLSearchParams) {
  const env = query.get("env");
  return env ? `?env=${encodeURIComponent(env)}` : "";
}

/** How many deployments to list. */
export function deploymentsShown(query: URLSearchParams) {
  const asked = Number(query.get("show"));
  return Number.isInteger(asked) && asked > 0 ? Math.min(asked, 1000) : 50;
}
