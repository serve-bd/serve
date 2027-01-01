/** Region of an AWS CloudWatch Logs address; null for another address (LocalStack, a VPC endpoint). */
export function cloudwatchRegion(url: string) {
  return /^https:\/\/logs\.([a-z0-9-]+)\.amazonaws\.com(\.cn)?\/?$/.exec(url)?.[1] ?? null;
}
