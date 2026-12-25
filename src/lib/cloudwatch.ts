/** An AWS region like eu-west-1 or us-gov-east-1. */
export const AWS_REGION = /^[a-z]{2}(-[a-z]+)+-\d$/;
/** What a CloudWatch log group may be called. */
export const LOG_GROUP = /^[A-Za-z0-9._/#-]{1,512}$/;

export const cloudwatchUrl = (region: string) => `https://logs.${region}.amazonaws.com${region.startsWith("cn-") ? ".cn" : ""}`;

/** Region of an AWS CloudWatch Logs address; null for another address (LocalStack, a VPC endpoint). */
export function cloudwatchRegion(url: string) {
  return /^https:\/\/logs\.([a-z0-9-]+)\.amazonaws\.com(\.cn)?\/?$/.exec(url)?.[1] ?? null;
}

/** The region a request is signed for. A VPC endpoint has it in its name; anything else takes the default. */
export const signingRegion = (url: string) => cloudwatchRegion(url) ?? /\.logs\.([a-z0-9-]+)\.vpce\.amazonaws\.com/.exec(url)?.[1] ?? "us-east-1";
