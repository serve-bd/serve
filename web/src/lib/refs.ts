/**
 * Name used in ${{name.VAR}} references: lowercase letters, digits and dashes.
 * "Postgresql SD" → "postgresql-sd".
 */
function referenceName(serviceName: string) {
  return (
    serviceName
      .toLowerCase()
      .normalize("NFKD")
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "") || "service"
  );
}

export function referenceOf(serviceName: string, key: string) {
  return `\${{${referenceName(serviceName)}.${key}}}`;
}

/** A reference in a variable value: ${{KEY}} or ${{service.KEY}}. */
/** The suffix of a compose service's own domain variables: SERVE_PUBLIC_URL_<SUFFIX>. */
export function composeVarSuffix(composeService: string) {
  return composeService.toUpperCase().replace(/[^A-Z0-9]+/g, "_");
}
