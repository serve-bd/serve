/** Short human labels for deployment triggers. */
const triggerShort: Record<string, string> = {
  create: "Initial deploy",
  manual: "Manual",
  redeploy: "Redeploy",
  rollback: "Rollback",
  webhook: "Git push",
  "deploy-hook": "Deploy hook",
  api: "API",
  cli: "CLI upload",
};

export const triggerText = (t: string) => triggerShort[t] ?? t;
