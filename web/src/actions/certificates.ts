import { type ActionResult, callAction } from "@/lib/call-action";
import type { CertificateStatus } from "@/lib/api-types";

export const requestCertificate = (input: {
  provider: "letsencrypt-http" | "letsencrypt-cloudflare" | "cloudflare-origin";
  domains: string[];
  cloudflareAccountId?: string | null;
  name?: string;
  /** Server whose proxy will serve the certificate. Defaults to the local server. */
  serverId?: string;
}) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("certificates/requestCertificate", [input]);

export const uploadCertificate = (input: { name: string; certificate: string; privateKey: string; serverId?: string }) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("certificates/uploadCertificate", [input]);

/** Writes new files over an uploaded certificate. Its paths stay the same, so custom configs keep working. */
export const replaceCertificate = (
  id: string,
  input: {
    certificate: string;
    privateKey: string;
  },
) => callAction<ActionResult>("certificates/replaceCertificate", [id, input]);

export const renewCertificate = (id: string) => callAction<ActionResult>("certificates/renewCertificate", [id]);

export const setCertificateAutoRenew = (id: string, autoRenew: boolean) => callAction<ActionResult>("certificates/setCertificateAutoRenew", [id, autoRenew]);

export const deleteCertificate = (id: string) => callAction<ActionResult>("certificates/deleteCertificate", [id]);

/** The certificate and private key files, to copy elsewhere. The key is a secret: admins only. */
export const certificateFiles = (id: string) =>
  callAction<
    ActionResult<{
      certificate: string;
      privateKey: string;
    }>
  >("certificates/certificateFiles", [id]);

export const certificateLogs = (id: string) =>
  callAction<
    ActionResult<{
      logs: string;
      status: CertificateStatus;
      error: string | null;
    }>
  >("certificates/certificateLogs", [id]);
