//! Settings of the whole instance.

use std::sync::LazyLock;

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::TimeDelta;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Call, Done, Result, account::is_email, is_cron, members::is_root_owner, sized, told, whole};
use crate::{
    access::{auth::is_instance_admin, session::Member},
    common::{activity::Entry, crypto::sha256_hex_of, settings},
    dashboard::{connection, prefer_https},
    instance::{self, backups, updates},
    notify::email::{self, Content},
    proxy,
    sign_in::kept,
    worker::queue::{Job, enqueue},
};

/* Email */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Email {
    provider: String,
    #[serde(default)]
    from_name: String,
    from_address: String,
    smtp_host: Option<String>,
    smtp_port: Option<i64>,
    smtp_security: Option<String>,
    smtp_username: Option<String>,
    smtp_password: Option<String>,
    api_key: Option<String>,
}

impl Email {
    /// What is saved. A password or key left empty stays as it was, for the same server only: a
    /// changed address must not get the old one.
    fn checked(self, call: &Call, before: &Value) -> Result<Value> {
        let name = sized(&self.from_name, "Name", 0, 80, "")?;
        if !is_email(&self.from_address) {
            return Err(told("Enter the address emails come from"));
        }
        let filled = |v: &Option<String>| v.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        let sealed = |v: &str| json!(call.app.cipher.encrypt(v));
        let mut out = json!({ "provider": self.provider, "fromName": name, "fromAddress": self.from_address, "smtp": null, "apiKey": null });
        match self.provider.as_str() {
            "smtp" => {
                let host = filled(&self.smtp_host).ok_or_else(|| told("Enter the SMTP host"))?;
                if !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')) {
                    return Err(told("Enter a hostname like smtp.example.com"));
                }
                let port = self.smtp_port.filter(|p| (1..=65535).contains(p)).ok_or_else(|| told("Enter the SMTP port"))?;
                let security = self.smtp_security.unwrap_or_else(|| "starttls".into());
                if !matches!(security.as_str(), "none" | "starttls" | "tls") {
                    return Err(told("Choose how the connection is secured"));
                }
                let username = filled(&self.smtp_username);
                let old = &before["smtp"];
                let password = match self.smtp_password.filter(|p| !p.is_empty()) {
                    Some(p) => sealed(&p),
                    None if username.is_some() && old["host"] == json!(host) => old["password"].clone(),
                    None => Value::Null,
                };
                if username.is_some() && password.is_null() && old["password"].is_string() {
                    return Err(told("Enter the password again: the server changed."));
                }
                out["smtp"] = json!({ "host": host, "port": port, "security": security, "username": username, "password": password });
            }
            "resend" | "postmark" => {
                out["apiKey"] = match filled(&self.api_key) {
                    Some(key) => sealed(&key),
                    None if before["provider"] == out["provider"] => before["apiKey"].clone(),
                    None => Value::Null,
                };
                if out["apiKey"].is_null() {
                    return Err(told("Enter the API key."));
                }
            }
            _ => return Err(told("Choose how to send email")),
        }
        Ok(out)
    }
}

pub async fn save_email(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let before = settings::get(call.db(), "email").await?.unwrap_or_default();
    let next = call.arg::<Email>(0)?.checked(call, &before)?;
    settings::save(call.db(), "email", Some(&next)).await?;
    call.log(&me, Entry { action: "email.update", message: "Updated email settings".into(), ..Entry::default() }).await;
    Ok(Value::Null)
}

pub async fn remove_email(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    settings::save(call.db(), "email", None).await?;
    call.log(&me, Entry { action: "email.update", message: "Turned off email".into(), ..Entry::default() }).await;
    Ok(Value::Null)
}

pub async fn test_email(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let brand = email::brand(&call.app).await;
    let content = Content {
        brand: &brand,
        heading: "Email works",
        paragraphs: vec![format!("This is a test email from {brand}. Password resets, invitations and notifications will be sent the same way.")],
        ..Content::default()
    };
    email::send(&call.app, &me.user.email, &format!("Test email from {brand}"), &content, &[]).await.map_err(|e| told(format!("Sending failed: {e:#}")))?;
    Ok(json!({ "to": me.user.email }))
}

/// A link that sets a new password, to hand over where email is not set up.
pub async fn reset_link(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let user: Option<(String, String)> = sqlx::query_as("select id, email from \"user\" where id = $1").bind(call.text(0)?).fetch_optional(call.db()).await?;
    let (id, address) = user.ok_or_else(|| told("User not found."))?;
    if id != me.user.id && is_instance_admin(call.db(), &id).await? && !is_root_owner(call, &me.user.id).await? {
        return Err(told("Only owners of the Root organization can create a reset link for a Root admin."));
    }
    let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>());
    kept::put(call.db(), &format!("reset-password:{token}"), &id, TimeDelta::hours(1)).await?;
    call.log(&me, Entry { action: "member.reset_link", message: format!("Created a password reset link for {address}"), ..Entry::default() }).await;
    let base = prefer_https(settings::public_base_url(call.db()).await?).await;
    Ok(json!({ "url": format!("{base}/reset-password?token={token}") }))
}

/* Branding */

/// The images: (kind, what people read).
const IMAGES: [(&str, &str); 3] = [("logo", "logo"), ("logoDark", "dark mode logo"), ("favicon", "favicon")];
const MAX_IMAGE: usize = 512 * 1024;

async fn branding(call: &Call) -> Result<Value> {
    let mut all = json!({ "showName": true, "accent": null, "logo": null, "logoDark": null, "favicon": null });
    if let Some(Value::Object(saved)) = settings::get(call.db(), "branding").await? {
        all.as_object_mut().expect("it is an object").extend(saved);
    }
    Ok(all)
}

/// Notes the change; the proxy's error pages show the brand too.
async fn rebranded(call: &Call, me: &Member, message: String) -> Done {
    call.log(me, Entry { action: "branding.update", message, ..Entry::default() }).await;
    enqueue(call.db(), Job { kind: "proxy.sync", payload: json!({}), key: Some("proxy"), ..Job::default() }).await?;
    Ok(Value::Null)
}

/// #rrggbb from what someone typed.
pub(super) fn hex_color(value: &str) -> Option<String> {
    let value = value.trim().to_lowercase();
    let digits = value.strip_prefix('#').unwrap_or(&value);
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match digits.len() {
        3 => Some(format!("#{}", digits.chars().flat_map(|c| [c, c]).collect::<String>())),
        6 => Some(format!("#{digits}")),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Branding {
    name: String,
    show_name: bool,
    accent: Option<String>,
}

pub async fn save_branding(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let input: Branding = call.arg(0)?;
    if input.name.encode_utf16().count() > 80 {
        return Err(told("name: Use at most 80 characters"));
    }
    let name = input.name.replace(['<', '>'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = name.chars().take(40).collect();
    let accent = input.accent.filter(|a| !a.trim().is_empty()).map(|a| hex_color(&a).ok_or_else(|| told("Enter the accent colour as a hex value, like #0a84ff."))).transpose()?;
    let mut config = branding(call).await?;
    config["showName"] = json!(input.show_name);
    config["accent"] = json!(accent);
    settings::save_all(call.db(), &[("instanceName", json!(name)), ("branding", config)]).await?;
    rebranded(call, &me, if name.is_empty() { "Updated branding".into() } else { format!("Updated branding ({name})") }).await
}

/// A file in the arguments of an action in web/ sends it so.
#[derive(Deserialize)]
pub(super) struct Upload {
    file: UploadedFile,
}

#[derive(Deserialize)]
struct UploadedFile {
    data: String,
}

impl Upload {
    pub(super) fn bytes(&self) -> Result<Vec<u8>> {
        STANDARD.decode(&self.file.data).map_err(|_| told("The file did not arrive whole. Try again."))
    }
}

/// The real type of an image from its first bytes; the file name and the browser's claim are ignored.
fn image_type(bytes: &[u8]) -> Option<&'static str> {
    static SVG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)^\s*(<\?xml[^>]*\?>\s*)?(<!--.*?-->\s*)*<svg[\s>]").expect("the pattern is valid"));
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.starts_with(b"\0\0\x01\0") && bytes.len() > 6 {
        Some("image/x-icon")
    } else {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
        SVG.is_match(head.trim_start_matches('\u{feff}')).then_some("image/svg+xml")
    }
}

/// Why an SVG is refused. It is only shown as an image, under a strict policy, so nothing in it could
/// run anyway; this keeps active content out of the database.
fn unsafe_svg(svg: &str) -> Option<&'static str> {
    static WHY: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        [
            (r"<!doctype|<!entity", "SVG files with a DOCTYPE or entities are not allowed."),
            (r"<script\b", "SVG files with scripts are not allowed."),
            (r"<foreignobject\b", "SVG files with embedded HTML are not allowed."),
            (r"\son[a-z]+\s*=", "SVG files with event handlers are not allowed."),
            (r"javascript:", "SVG files with javascript: links are not allowed."),
            (r#"(?:href|src)\s*=\s*["']\s*(?:https?:)?//|url\(\s*["']?\s*(?:https?:)?//|@import"#, "SVG files that load other files are not allowed."),
        ]
        .map(|(pattern, why)| (Regex::new(pattern).expect("the pattern is valid"), why))
        .into()
    });
    let svg = svg.to_lowercase();
    WHY.iter().find(|(pattern, _)| pattern.is_match(&svg)).map(|(_, why)| *why)
}

/// The type of an uploaded picture, when it is one that is allowed for this place.
pub(super) fn checked_image(kind: &str, bytes: &[u8]) -> Result<&'static str> {
    if bytes.is_empty() {
        return Err(told("The file is empty."));
    }
    if bytes.len() > MAX_IMAGE {
        return Err(told(format!("The file is {} KB. The limit is 512 KB.", bytes.len().div_ceil(1024))));
    }
    let icon = kind == "favicon";
    let good = |t: &&str| if icon { matches!(*t, "image/png" | "image/svg+xml" | "image/x-icon") } else { *t != "image/x-icon" };
    let mime = image_type(bytes).filter(good).ok_or_else(|| told(if icon { "Use a PNG, SVG or ICO file." } else { "Use a PNG, JPEG, WebP or SVG file." }))?;
    match unsafe_svg(&String::from_utf8_lossy(bytes)).filter(|_| mime == "image/svg+xml") {
        Some(why) => Err(told(why)),
        None => Ok(mime),
    }
}

fn image_kind(call: &Call) -> Result<(&'static str, &'static str)> {
    let kind = call.text(0)?;
    IMAGES.into_iter().find(|(k, _)| *k == kind).ok_or_else(|| told("Unknown image."))
}

pub async fn upload_brand_image(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let (kind, label) = image_kind(call)?;
    let bytes = call.arg::<Upload>(1).map_err(|_| told("Choose a file."))?.bytes()?;
    let mime = checked_image(kind, &bytes)?;
    let hash = &sha256_hex_of(&bytes)[..16];
    let mut config = branding(call).await?;
    config[kind] = json!({ "hash": hash, "mime": mime });
    let image = json!({ "mime": mime, "data": STANDARD.encode(&bytes), "hash": hash });
    settings::save_all(call.db(), &[(&format!("brandAsset:{kind}"), image), ("branding", config)]).await?;
    rebranded(call, &me, format!("Uploaded a new {label}")).await?;
    Ok(json!({ "hash": hash }))
}

pub async fn remove_brand_image(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let (kind, label) = image_kind(call)?;
    let mut config = branding(call).await?;
    config[kind] = Value::Null;
    settings::save_all(call.db(), &[(&format!("brandAsset:{kind}"), Value::Null), ("branding", config)]).await?;
    rebranded(call, &me, format!("Removed the {label}")).await
}

pub async fn reset_branding(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let gone = ["branding", "instanceName", "brandAsset:logo", "brandAsset:logoDark", "brandAsset:favicon"].map(|k| (k, Value::Null));
    settings::save_all(call.db(), &gone).await?;
    rebranded(call, &me, "Reset branding to the defaults".into()).await
}

/* Backups of the instance */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupSettings {
    schedule: Option<String>,
    retention: i64,
    s3_destination_id: Option<String>,
}

pub async fn save_backup_settings(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let input: BackupSettings = call.arg(0)?;
    let schedule = input.schedule.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let keep = whole(input.retention, "retention", 1, 100)?;
    if schedule.as_deref().is_some_and(|s| s.len() > 100 || !is_cron(s, 5..=6)) {
        return Err(told("That schedule is not a valid cron expression."));
    }
    let storage = input.s3_destination_id.filter(|id| !id.is_empty());
    if let Some(id) = &storage {
        let root = settings::root_organization(call.db()).await?;
        let known = sqlx::query("select from s3_destination where id = $1 and organization_id = $2").bind(id).bind(root).fetch_optional(call.db()).await?;
        known.ok_or_else(|| told("Choose storage of the Root organization."))?;
    }
    settings::save_all(call.db(), &[("instanceBackupSchedule", json!(schedule)), ("instanceBackupRetention", json!(keep)), ("instanceBackupS3DestinationId", json!(storage))])
        .await?;
    call.log(&me, Entry { action: "instance.backup-settings", message: "Updated instance backup settings".into(), ..Entry::default() }).await;
    Ok(Value::Null)
}

pub async fn start_backup(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let id = backups::note(&call.app, "manual", true).await?.ok_or_else(|| told("A backup is already running."))?;
    enqueue(call.db(), Job { kind: "instance.backup", payload: json!({ "backupId": id }), key: Some("instance-backup"), ..Job::default() }).await?;
    call.log(&me, Entry { action: "instance.backup", message: "Started a backup of this instance".into(), ..Entry::default() }).await;
    Ok(json!({ "backupId": id }))
}

pub async fn remove_backup(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let id = call.text(0)?;
    let b = backups::find(&call.app, &id).await?.ok_or_else(|| told("Backup not found."))?;
    if b["status"] == "running" {
        return Err(told("Wait until the backup finishes."));
    }
    backups::delete(&call.app, &b).await?;
    let message = format!("Deleted instance backup {}", b["filename"].as_str().unwrap_or(&id));
    call.log(&me, Entry { action: "instance.backup-delete", message, ..Entry::default() }).await;
    Ok(Value::Null)
}

/// While an update runs: how far it is, and what its container says.
pub async fn update_status(call: &Call) -> Done {
    call.instance_admin().await?;
    let run = settings::get(call.db(), "updateRun").await?;
    let live = if run.as_ref().is_some_and(|r| r["state"] == "running") { updates::output(&call.app).await } else { None };
    Ok(json!({ "run": run, "live": live }))
}

/* The dashboard's own name */

/// Walks the whole way of a request to the dashboard.
pub async fn check_connection(call: &Call) -> Done {
    call.instance_admin().await?;
    Ok(connection::report(&call.app).await?)
}

pub async fn fix_connection(call: &Call) -> Done {
    call.instance_admin().await?;
    let what = call.text(0)?;
    if !matches!(what.as_str(), "dns" | "ingress" | "proxy") {
        return Err(told("Unknown fix."));
    }
    connection::mend(&call.app, &what).await.map_err(|e| told(if what == "proxy" { proxy::explain(&e) } else { format!("{e:#}") }))?;
    Ok(Value::Null)
}

/// The key that opens everything saved encrypted: needed to restore a backup elsewhere.
pub async fn reveal_key(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    call.log(&me, Entry { action: "instance.reveal-key", message: "Revealed the encryption key".into(), ..Entry::default() }).await;
    let own = std::env::var("SERVE_ENCRYPTION_KEY").ok().filter(|k| !k.is_empty());
    let variable = if own.is_some() { "SERVE_ENCRYPTION_KEY" } else { "BETTER_AUTH_SECRET" };
    Ok(json!({ "key": own.unwrap_or_else(|| call.app.auth_secret.clone()), "variable": variable }))
}

/* Updates */

pub async fn check_updates(call: &Call) -> Done {
    call.instance_admin().await?;
    let check = instance::check_for_updates(call.db()).await?;
    match check["error"].as_str() {
        Some(e) => Err(told(format!("Could not check for updates: {e}"))),
        None => Ok(check),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Updates {
    check_enabled: bool,
    check_schedule: String,
    auto_update: bool,
    auto_schedule: String,
    channel: String,
}

pub async fn save_updates(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    let mut input: Updates = call.arg(0)?;
    for (schedule, field, what) in [(&mut input.check_schedule, "checkSchedule", "check"), (&mut input.auto_schedule, "autoSchedule", "update")] {
        *schedule = schedule.trim().to_owned();
        if schedule.len() > 100 || !is_cron(schedule, 5..=5) {
            return Err(told(format!("{field}: The {what} schedule is not a valid cron expression (five fields, like 0 3 * * *).")));
        }
    }
    if !matches!(input.channel.as_str(), "stable" | "beta") {
        return Err(told("channel: Choose stable or beta"));
    }
    if input.auto_update && !instance::is_compose_install() {
        return Err(told("Automatic updates work on servers installed with install.sh. This copy runs from source code and is updated by hand."));
    }
    let before = settings::many(call.db(), &["updateChannel", "autoUpdateEnabled", "autoUpdateSchedule"].map(str::to_owned)).await?;
    let was = |key: &str, default: Value| before.get(key).cloned().unwrap_or(default);
    let (channel, auto, schedule) = (json!(input.channel), json!(input.auto_update), json!(input.auto_schedule));
    settings::save_all(
        call.db(),
        &[
            ("updateCheckEnabled", json!(input.check_enabled)),
            ("updateCheckSchedule", json!(input.check_schedule)),
            ("autoUpdateEnabled", auto.clone()),
            ("autoUpdateSchedule", schedule.clone()),
            ("updateChannel", channel.clone()),
        ],
    )
    .await?;
    if was("updateChannel", json!("stable")) != channel {
        let message = if input.channel == "beta" { "Turned on beta versions" } else { "Turned off beta versions" };
        call.log(&me, Entry { action: "instance.update-channel", message: message.into(), ..Entry::default() }).await;
        instance::check_for_updates(call.db()).await?;
    }
    if was("autoUpdateEnabled", json!(false)) != auto || was("autoUpdateSchedule", json!("0 3 * * *")) != schedule {
        let message = if input.auto_update { format!("Turned on automatic updates ({})", input.auto_schedule) } else { "Turned off automatic updates".into() };
        call.log(&me, Entry { action: "instance.auto-update", message, ..Entry::default() }).await;
    }
    Ok(Value::Null)
}

pub async fn start_update(call: &Call) -> Done {
    let me = call.instance_admin().await?;
    if !instance::is_compose_install() {
        return Err(told("This installation is not managed by Docker Compose. Update it by hand (see the steps on this page)."));
    }
    let check = settings::get(call.db(), "updateCheck").await?.unwrap_or_default();
    let to = check["latest"].as_str().filter(|_| updates::is_available(&check)).ok_or_else(|| told("No newer version is available."))?;
    let run = updates::begin(&call.app, to).await?.ok_or_else(|| told("An update is already running."))?;
    updates::queue(&call.app, to).await?;
    let from = run["from"].as_str().unwrap_or_default();
    call.log(&me, Entry { action: "instance.update", message: format!("Started the update from {from} to {to}"), ..Entry::default() }).await;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(hex_color(" #0AF ").as_deref(), Some("#00aaff"));
        assert_eq!(hex_color("0a84ff").as_deref(), Some("#0a84ff"));
        assert!(["", "#12", "#gggggg", "red", "#1234567", "é1"].iter().all(|c| hex_color(c).is_none()));
    }

    #[test]
    fn pictures_are_what_their_bytes_say() {
        let svg = |inner: &str| format!("<?xml version=\"1.0\"?>\n<!-- a --><svg xmlns=\"http://www.w3.org/2000/svg\">{inner}</svg>");
        assert_eq!(checked_image("logo", svg("<path d=\"M0 0\"/>").as_bytes()).unwrap(), "image/svg+xml");
        for bad in ["<script>1</script>", "<a onload = \"x\"/>", "<image href=\"//x.test/a\"/>", "<style>@import 'a'</style>", "<a href=\"JavaScript:x\"/>"] {
            assert!(checked_image("logo", svg(bad).as_bytes()).is_err(), "{bad}");
        }
        assert_eq!(checked_image("favicon", b"\0\0\x01\0\x01\0\x10").unwrap(), "image/x-icon");
        assert!(checked_image("logo", b"\0\0\x01\0\x01\0\x10").is_err() && checked_image("logo", b"<html><svg>").is_err() && checked_image("logo", b"").is_err());
        assert!(checked_image("logo", &vec![0x89; MAX_IMAGE + 1]).is_err());
    }
}
