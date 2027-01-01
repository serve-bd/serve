import { type ActionResult, callAction } from "@/lib/call-action";

/** Save outgoing email settings. Empty password / API key fields keep the stored secret. */
export const saveEmailSettings = (input: {
  provider: "resend" | "smtp" | "postmark";
  fromAddress: string;
  fromName?: string;
  smtpHost?: string;
  smtpPort?: number;
  smtpSecurity?: "none" | "tls" | "starttls";
  smtpUsername?: string;
  smtpPassword?: string;
  apiKey?: string;
}) => callAction<ActionResult>("email/saveEmailSettings", [input]);

export const removeEmailSettings = () => callAction<ActionResult>("email/removeEmailSettings", []);

/** Send a test message to the signed-in admin with the saved settings. */
export const sendTestEmail = () =>
  callAction<
    ActionResult<{
      to: string;
    }>
  >("email/sendTestEmail", []);

/**
 * One-time password reset link for a user, for instances without email. Root admins only:
 * a user can belong to several organizations, so an org admin must not reset them.
 */
export const createPasswordResetLink = (userId: string) =>
  callAction<
    ActionResult<{
      url: string;
    }>
  >("email/createPasswordResetLink", [userId]);
