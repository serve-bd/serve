//! Emails. Plain and readable: one heading, a few paragraphs, an optional button.

use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Tokio1Executor,
    message::{Mailbox, MultiPart, header::HeaderName, header::HeaderValue},
    transport::smtp::{
        authentication::Credentials,
        client::{Tls, TlsParameters},
    },
};
use serde_json::{Value, json};

use crate::{App, common::settings, instance};

#[derive(Default)]
pub struct Content<'a> {
    pub brand: &'a str,
    pub heading: &'a str,
    pub paragraphs: Vec<String>,
    /// Label and value rows under the paragraphs.
    pub details: Vec<(String, String)>,
    /// Preformatted text, like the end of an error.
    pub code: Option<&'a str>,
    /// A button: its label and address.
    pub action: Option<(&'a str, &'a str)>,
    /// Small print under the button.
    pub note: Option<&'a str>,
    /// A link after the small print, like Unsubscribe.
    pub note_link: Option<(&'a str, &'a str)>,
    /// A picture over the brand's name.
    pub logo: Option<&'a str>,
    /// A coloured line under the heading: its text and colour.
    pub badge: Option<(&'a str, &'a str)>,
    /// The button's colour.
    pub accent: Option<&'a str>,
}

/// Text made safe for HTML.
pub fn escaped(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

impl Content<'_> {
    pub fn html(&self) -> String {
        let esc = escaped;
        let is_color = |c: &&str| c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit());
        let accent = self.accent.filter(is_color).unwrap_or("#0a84ff");
        let brand = esc(self.brand);
        let head = match self.logo {
            Some(logo) => format!(r#"<img src="{}" alt="{brand}" height="28" style="display:block;height:28px;max-width:200px;margin:0 0 18px;border:0">"#, esc(logo)),
            None => format!(r#"<p style="margin:0 0 18px;font-size:13px;font-weight:600;color:#8e8e93">{brand}</p>"#),
        };
        let badge = self.badge.map_or_else(String::new, |(text, color)| {
            let color = esc(color);
            format!(
                r#"<p style="margin:0 0 16px;font-size:13px;font-weight:600;color:{color}"><span style="display:inline-block;width:8px;height:8px;border-radius:50%;background:{color};margin-right:6px;vertical-align:middle"></span>{}</p>"#,
                esc(text)
            )
        });
        let paragraphs: String = self.paragraphs.iter().map(|p| format!(r#"<p style="margin:0 0 14px;font-size:15px;line-height:1.55;color:#3a3a3c">{}</p>"#, esc(p))).collect();
        let rows: String = self
            .details
            .iter()
            .map(|(label, value)| {
                format!(
                    r#"<tr><td style="padding:7px 12px 7px 0;border-bottom:1px solid #e5e5ea;font-size:13px;color:#8e8e93;white-space:nowrap;vertical-align:top">{}</td><td style="padding:7px 0;border-bottom:1px solid #e5e5ea;font-size:13px;color:#1c1c1e;word-break:break-word">{}</td></tr>"#,
                    esc(label),
                    esc(value)
                )
            })
            .collect();
        let details = if rows.is_empty() {
            rows
        } else {
            format!(r#"<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="margin:4px 0 14px;border-top:1px solid #e5e5ea">{rows}</table>"#)
        };
        let code = self.code.map_or_else(String::new, |c| {
            format!(
                r#"<pre style="margin:0 0 14px;padding:12px;background:#f5f5f7;border-radius:10px;font-size:12px;line-height:1.5;color:#1c1c1e;white-space:pre-wrap;word-break:break-word">{}</pre>"#,
                esc(c)
            )
        });
        let button = self.action.map_or_else(String::new, |(label, url)| {
            let (label, url) = (esc(label), esc(url));
            format!(
                r#"<p style="margin:22px 0"><a href="{url}" style="display:inline-block;background:{accent};color:#ffffff;text-decoration:none;font-weight:600;font-size:14px;padding:11px 18px;border-radius:10px">{label}</a></p><p style="margin:0 0 14px;font-size:12px;line-height:1.5;color:#8e8e93">Or open this link: <a href="{url}" style="color:#0a84ff;word-break:break-all">{url}</a></p>"#
            )
        });
        let link = self.note_link.map_or_else(String::new, |(label, url)| format!(r#" <a href="{}" style="color:#8e8e93;text-decoration:underline">{}</a>"#, esc(url), esc(label)));
        let note = if self.note.is_some() || !link.is_empty() {
            format!(r#"<p style="margin:0 0 14px;font-size:12px;line-height:1.5;color:#8e8e93">{}{link}</p>"#, esc(self.note.unwrap_or_default()))
        } else {
            String::new()
        };
        let gap = if self.badge.is_some() { 8 } else { 16 };
        [
            r#"<!doctype html><html><body style="margin:0;background:#f5f5f7;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Inter,Helvetica,Arial,sans-serif">"#
                .to_owned(),
            r#"<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="background:#f5f5f7;padding:32px 12px"><tr><td align="center">"#.to_owned(),
            r#"<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="max-width:520px;background:#ffffff;border-radius:16px;border:1px solid #e5e5ea">"#
                .to_owned(),
            format!(r#"<tr><td style="padding:28px 28px 8px">{head}"#),
            format!(
                r#"<h1 style="margin:0 0 {gap}px;font-size:20px;line-height:1.3;color:#1c1c1e">{}</h1>{badge}{paragraphs}{details}{code}{button}{note}</td></tr>"#,
                esc(self.heading)
            ),
            format!(r#"</table><p style="margin:16px 0 0;font-size:11px;color:#aeaeb2">Sent by {brand}</p>"#),
            "</td></tr></table></body></html>".to_owned(),
        ]
        .join("\n")
    }

    pub fn text(&self) -> String {
        let mut lines = vec![self.heading.to_owned()];
        lines.extend(self.badge.map(|(text, _)| text.to_owned()));
        lines.push(String::new());
        for p in &self.paragraphs {
            lines.extend([p.clone(), String::new()]);
        }
        if !self.details.is_empty() {
            lines.extend(self.details.iter().map(|(label, value)| format!("{label}: {value}")));
            lines.push(String::new());
        }
        let blocks = [self.code.map(str::to_owned), self.action.map(|(label, url)| format!("{label}: {url}")), self.note.map(str::to_owned)];
        for block in blocks.into_iter().flatten() {
            lines.extend([block, String::new()]);
        }
        lines.push(format!("— {}", self.brand));
        lines.extend(self.note_link.map(|(label, url)| format!("{label}: {url}\n")));
        lines.join("\n")
    }
}

/// Sends one with the saved settings. `headers`: extra ones, like List-Unsubscribe.
pub async fn send(app: &App, to: &str, subject: &str, content: &Content<'_>, headers: &[(&str, String)]) -> anyhow::Result<()> {
    // A provider this version does not know counts as not set up: its key must not go to another one.
    let saved = settings::get(&app.db, "email").await?.filter(settings::is_email).context("Email is not set up. Configure it in Settings → Email.")?;
    send_with(app, &saved, to, subject, content, headers).await
}

/// The same with settings that are not saved yet (the "Send test email" button).
pub async fn send_with(app: &App, s: &Value, to: &str, subject: &str, content: &Content<'_>, headers: &[(&str, String)]) -> anyhow::Result<()> {
    let name: String = s["fromName"].as_str().unwrap_or_default().chars().filter(|c| !matches!(c, '"' | '\r' | '\n' | '<' | '>')).collect();
    let address = s["fromAddress"].as_str().unwrap_or_default();
    let name = Some(name.trim().to_owned()).filter(|n| !n.is_empty());
    let from = name.as_ref().map_or_else(|| address.to_owned(), |n| format!("\"{n}\" <{address}>"));
    let (html, text) = (content.html(), content.text());
    let secret = |v: &Value| v.as_str().and_then(|v| app.cipher.decrypt(v)).unwrap_or_default();
    if s["provider"] == "smtp" {
        let smtp = &s["smtp"];
        let host = smtp["host"].as_str().filter(|h| !h.is_empty()).context("Email is not set up. Configure it in Settings → Email.")?;
        let tls = || TlsParameters::new(host.to_owned());
        let mut transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
            .port(smtp["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(587))
            .timeout(Some(Duration::from_secs(20)))
            .tls(match smtp["security"].as_str() {
                Some("tls") => Tls::Wrapper(tls()?),
                Some("none") => Tls::None,
                _ => Tls::Required(tls()?),
            });
        if let Some(user) = smtp["username"].as_str().filter(|u| !u.is_empty()) {
            transport = transport.credentials(Credentials::new(user.to_owned(), secret(&smtp["password"])));
        }
        let mut message = lettre::Message::builder().from(Mailbox::new(name, address.parse().context("The sender's address is not valid")?)).to(to.parse()?).subject(subject);
        for (key, value) in headers {
            message = message.raw_header(HeaderValue::new(HeaderName::new_from_ascii((*key).to_owned())?, value.clone()));
        }
        transport.build().send(message.multipart(MultiPart::alternative_plain_html(text, html))?).await?;
        return Ok(());
    }
    let key = secret(&s["apiKey"]);
    if key.is_empty() {
        bail!("Email is not set up. Configure it in Settings → Email.");
    }
    let http = instance::http();
    let request = if s["provider"] == "resend" {
        let extra: serde_json::Map<String, Value> = headers.iter().map(|(k, v)| ((*k).to_owned(), json!(v))).collect();
        http.post("https://api.resend.com/emails").bearer_auth(key).json(&json!({ "from": from, "to": [to], "subject": subject, "text": text, "html": html, "headers": extra }))
    } else {
        let extra: Vec<Value> = headers.iter().map(|(name, value)| json!({ "Name": name, "Value": value })).collect();
        http.post("https://api.postmarkapp.com/email")
            .header("x-postmark-server-token", key)
            .json(&json!({ "From": from, "To": to, "Subject": subject, "TextBody": text, "HtmlBody": html, "MessageStream": "outbound", "Headers": extra }))
    };
    let answer = request.header("accept", "application/json").timeout(Duration::from_secs(20)).send().await?;
    let status = answer.status();
    if !status.is_success() {
        let body: String = answer.text().await.unwrap_or_default().chars().take(200).collect();
        return Err(anyhow!("The email provider refused the message (HTTP {}){}", status.as_u16(), if body.is_empty() { body } else { format!(": {body}") }));
    }
    Ok(())
}

/// The name people know this instance by.
pub async fn brand(app: &App) -> String {
    let name = settings::get(&app.db, "instanceName").await.ok().flatten();
    name.as_ref().and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).unwrap_or("Serve").to_owned()
}

pub async fn password_reset(app: &App, to: &str, name: &str, url: &str) -> anyhow::Result<()> {
    let brand = brand(app).await;
    let hello = if name.is_empty() { "Hi".to_owned() } else { format!("Hi {name}") };
    let content = Content {
        brand: &brand,
        heading: "Reset your password",
        paragraphs: vec![format!("{hello}, someone asked to reset the password of your {brand} account."), "If it was you, choose a new password with the button below.".into()],
        action: Some(("Choose a new password", url)),
        note: Some("The link expires in 1 hour. If you did not ask for this, ignore this email; your password stays the same."),
        ..Content::default()
    };
    send(app, to, &format!("Reset your {brand} password"), &content, &[]).await
}
