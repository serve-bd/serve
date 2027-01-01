/**
 * Preview URL templates: a host name with {pr} in its first label, like pr-{pr}.example.com or
 * {pr}.app.example.com. {pr} becomes the pull request number. One wildcard record (*.example.com)
 * covers every preview, which is why {pr} must sit in the first label.
 */
export function normalizePreviewTemplate(raw: string | null | undefined) {
  const t = (raw ?? "")
    .trim()
    .toLowerCase()
    .replace(/^https?:\/\//, "")
    .replace(/\/.*$/, "")
    .replace(/\.$/, "")
    // Other spellings people know from elsewhere.
    .replace(/\{\{\s*(pr|pr_id|pr_number|pull_request)\s*\}\}|\{(pr_id|pr_number)\}/g, "{pr}")
    // A plain wildcard domain: pr-<number> in front.
    .replace(/^\*\./, "pr-{pr}.");
  return t;
}
