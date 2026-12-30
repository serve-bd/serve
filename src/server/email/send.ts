import nodemailer from "nodemailer";
import { Resend } from "resend";
import { decryptOrNull } from "@/server/crypto";
import { getSetting } from "@/server/settings";
import { EMAIL_PROVIDERS, type EmailSettings, fromHeader } from "./config";

/** `headers`: extra mail headers, like List-Unsubscribe (sent where the provider takes them). */
export type OutgoingEmail = { to: string; subject: string; text: string; html?: string; headers?: Record<string, string> };

export class EmailNotConfiguredError extends Error {
  constructor() {
    super("Email is not set up. Configure it in Settings → Email.");
  }
}

/** Send with explicit settings (the "Send test email" button uses the unsaved form too). */
export async function sendWith(settings: EmailSettings, mail: OutgoingEmail) {
  const from = fromHeader(settings);
  if (settings.provider === "smtp") {
    const smtp = settings.smtp;
    if (!smtp) throw new EmailNotConfiguredError();
    const transport = nodemailer.createTransport({
      host: smtp.host,
      port: smtp.port,
      secure: smtp.security === "tls",
      requireTLS: smtp.security === "starttls",
      ignoreTLS: smtp.security === "none",
      auth: smtp.username ? { user: smtp.username, pass: decryptOrNull(smtp.password ?? null) ?? "" } : undefined,
      connectionTimeout: 15_000,
      greetingTimeout: 15_000,
      socketTimeout: 30_000,
    });
    await transport.sendMail({ from, to: mail.to, subject: mail.subject, text: mail.text, html: mail.html, headers: mail.headers });
    return;
  }
  const key = decryptOrNull(settings.apiKey ?? null);
  if (!key) throw new EmailNotConfiguredError();
  if (settings.provider === "resend") {
    const { error } = await new Resend(key).emails.send({ from, to: [mail.to], subject: mail.subject, text: mail.text, html: mail.html, headers: mail.headers });
    if (error) throw new Error(`Resend refused the message: ${error.message}`);
    return;
  }
  const res = await fetch("https://api.postmarkapp.com/email", {
    method: "POST",
    headers: { "x-postmark-server-token": key, accept: "application/json", "content-type": "application/json" },
    body: JSON.stringify({
      From: from,
      To: mail.to,
      Subject: mail.subject,
      TextBody: mail.text,
      HtmlBody: mail.html,
      MessageStream: "outbound",
      ...(mail.headers ? { Headers: Object.entries(mail.headers).map(([Name, Value]) => ({ Name, Value })) } : {}),
    }),
    signal: AbortSignal.timeout(20_000),
  });
  if (!res.ok) {
    const body = await res.text().catch(() => "");
    throw new Error(`The email provider refused the message (HTTP ${res.status})${body ? `: ${body.slice(0, 200)}` : ""}`);
  }
}

/** The saved settings. A provider this version does not know counts as not set up: its key must not go to another one. */
export async function emailSettings(): Promise<EmailSettings | null> {
  const saved = await getSetting("email");
  return saved && EMAIL_PROVIDERS.includes(saved.provider) ? saved : null;
}

export async function isEmailConfigured() {
  return !!(await emailSettings());
}

/** Send with the saved instance settings. */
export async function sendEmail(mail: OutgoingEmail) {
  const settings = await emailSettings();
  if (!settings) throw new EmailNotConfiguredError();
  await sendWith(settings, mail);
}
