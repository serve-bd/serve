//! Certificates. Certbot runs on the server that serves the certificate.

use std::{collections::HashMap, fmt::Write as _, time::Duration};

use anyhow::{Context, anyhow, bail};
use bollard::models::{ContainerCreateBody, HostConfig};
use chrono::{DateTime, TimeDelta, Utc};
use rand::RngCore;
use reqwest::{Method, StatusCode};
use rustls::sign::CertifiedKey;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::{Value, json};
use sqlx::FromRow;
use tokio::sync::{Mutex, mpsc};
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate, X509Name};

use crate::{
    App, Shared,
    common::{ids::new_id, net, settings},
    docker,
    domains::dns::{self, Client, Kind},
    instance::now_iso,
    machine::{LOCAL, Machine, sh},
    notify::{self, Event},
    proxy::{self, covers, paths},
    worker::queue::{self as jobs, Job},
};

const CERTBOT: &str = "certbot/certbot:v5.8.0@sha256:f70ad0adbb7e117f0fe42a63c553f28ea451edabc0148757b6efcd9735acaa20";
const CERTBOT_CLOUDFLARE: &str = "certbot/dns-cloudflare:v5.8.0@sha256:c45edb002b883da1a1235abb205dff474a7a1a459d878e8d5fdc7f9d83073aea";
/// How certbot shows Hetzner or DigitalOcean that a domain is ours.
const HOOK: &str = include_str!("dns_hook.py");

#[derive(Debug, Clone, FromRow)]
pub struct Certificate {
    pub id: String,
    pub organization_id: String,
    pub server_id: String,
    pub name: String,
    pub domains: Vec<String>,
    pub provider: String,
    pub status: String,
    pub cert_path: Option<String>,
    pub key_path: Option<String>,
    pub issuer: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub auto_renew: bool,
    pub cloudflare_account_id: Option<String>,
    pub last_error: Option<String>,
    pub logs: String,
}

const ROW: &str = "select id, organization_id, server_id, name, domains, provider, status, cert_path, key_path, issuer, expires_at, auto_renew, cloudflare_account_id, last_error, logs from certificate";

fn select(rest: &str) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(format!("{ROW} {rest}"))
}

impl Certificate {
    pub async fn find(app: &App, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(select("where id = $1")).bind(id).fetch_optional(&app.db).await
    }

    /// The same, when it is the organization's.
    pub async fn of(app: &App, id: &str, organization_id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(select("where id = $1 and organization_id = $2")).bind(id).bind(organization_id).fetch_optional(&app.db).await
    }

    fn needs_account(&self) -> bool {
        matches!(self.provider.as_str(), "cloudflare-origin" | "letsencrypt-cloudflare")
    }
}

/// Why a certificate cannot be issued without an account.
pub fn no_account(domains: &[String]) -> String {
    format!("The DNS account of this certificate was disconnected, and no connected account manages {}. Connect one in Integrations, then renew.", domains.join(", "))
}

/* What is in a file */

/// What a certificate says about itself.
#[derive(Debug, PartialEq)]
pub struct Read {
    pub names: Vec<String>,
    pub issuer: String,
    pub expires_at: DateTime<Utc>,
}

fn field(name: &X509Name<'_>, of: impl for<'a> Fn(&'a X509Name<'a>) -> Option<&'a str>) -> Option<String> {
    of(name).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned)
}

pub fn read(pem: &str) -> anyhow::Result<Read> {
    let der = CertificateDer::from_pem_slice(pem.as_bytes()).map_err(|_| anyhow!("No PEM certificate found."))?;
    let (_, c) = X509Certificate::from_der(&der).map_err(|_| anyhow!("The certificate cannot be read."))?;
    let common = |n: &X509Name<'_>| field(n, |n| n.iter_common_name().next()?.as_str().ok());
    let mut names: Vec<String> = c
        .subject_alternative_name()
        .ok()
        .flatten()
        .map(|s| &s.value.general_names)
        .into_iter()
        .flatten()
        .filter_map(|n| match n {
            GeneralName::DNSName(n) => Some((*n).to_owned()),
            _ => None,
        })
        .collect();
    if names.is_empty() {
        names.extend(common(c.subject()));
    }
    let issuer = field(c.issuer(), |n| n.iter_organization().next()?.as_str().ok()).or_else(|| common(c.issuer())).unwrap_or_else(|| "Unknown".into());
    let expires_at = DateTime::from_timestamp(c.validity().not_after.timestamp(), 0).context("The certificate cannot be read.")?;
    Ok(Read { names, issuer, expires_at })
}

/// Whether a private key belongs to a certificate.
fn check_pair(cert: &str, key: &str) -> anyhow::Result<()> {
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert.as_bytes()).collect::<Result<_, _>>().map_err(|_| anyhow!("No PEM certificate found."))?;
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).map_err(|_| anyhow!("No PEM private key without a password found."))?;
    match CertifiedKey::from_der(chain, key, &crate::common::net::crypto()) {
        Ok(_) => Ok(()),
        Err(rustls::Error::InconsistentKeys(_)) => bail!("The private key does not match the certificate."),
        Err(e) => bail!("The private key cannot be read: {e}"),
    }
}

/// Puts a certificate and its key on a server: their paths as the proxy sees them.
async fn store(m: &Machine, id: &str, cert: &str, key: &str) -> anyhow::Result<(String, String)> {
    let dir = m.path(&format!("certs/{id}"));
    m.write(&format!("{dir}/fullchain.pem"), format!("{}\n", cert.trim()), None).await?;
    m.write(&format!("{dir}/privkey.pem"), format!("{}\n", key.trim()), Some(0o600)).await?;
    Ok((format!("{}/{id}/fullchain.pem", paths::CERTS), format!("{}/{id}/privkey.pem", paths::CERTS)))
}

/// Saves a certificate someone uploaded on the server that will serve it.
pub async fn save_uploaded(app: &App, id: &str, cert: &str, key: &str, server_id: &str) -> anyhow::Result<(Read, (String, String))> {
    let read = read(cert)?;
    check_pair(cert, key)?;
    Ok((read, store(&*app.machine(server_id).await?, id, cert, key).await?))
}

fn certbot_body(m: &Machine, image: &str, binds: &[String], command: Vec<String>, entrypoint: Option<&str>) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(image.into()),
        entrypoint: entrypoint.map(|e| vec![e.to_owned()]),
        cmd: Some(command),
        host_config: Some(HostConfig {
            binds: Some(std::iter::once(format!("{}:/etc/letsencrypt", m.path("letsencrypt"))).chain(binds.iter().cloned()).collect()),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    }
}

/// A file certbot made. It is root's, which the person Serve signs in as may not be.
async fn read_letsencrypt(m: &Machine, rest: &str) -> anyhow::Result<String> {
    let body = certbot_body(m, CERTBOT, &[], vec![format!("/etc/letsencrypt/{rest}")], Some("cat"));
    let (code, text) = docker::run_once(&m.docker, body, |_| {}).await?;
    if code == 0 { Ok(text) } else { bail!("{}", text.trim()) }
}

/// The certificate with its chain and its private key.
pub async fn files(app: &App, c: &Certificate) -> anyhow::Result<(String, String)> {
    let (Some(cert), Some(key)) = (&c.cert_path, &c.key_path) else { bail!("This certificate has no files yet.") };
    let m = app.machine(&c.server_id).await?;
    let read = async |path: &str| match path.strip_prefix(&format!("{}/", paths::LETSENCRYPT)) {
        Some(rest) => read_letsencrypt(&m, rest).await,
        None => m.read_text(&m.path(&format!("certs/{}", path.strip_prefix(&format!("{}/", paths::CERTS)).context("The certificate's files are elsewhere.")?))).await,
    };
    let (cert, key) = tokio::try_join!(read(cert), read(key))?;
    Ok((cert.trim().to_owned(), key.trim().to_owned()))
}

/// The same certificate on another server: the proxy there only serves its own files. The copy renews there.
pub async fn copy_to(app: &App, c: &Certificate, server_id: &str) -> anyhow::Result<String> {
    let (cert, key) = files(app, c).await?;
    let id = new_id();
    let (cert_path, key_path) = store(&*app.machine(server_id).await?, &id, &cert, &key).await?;
    sqlx::query(
        "insert into certificate (id, organization_id, server_id, name, domains, provider, status, cert_path, key_path, issuer, expires_at, auto_renew, cloudflare_account_id, logs)
         values ($1, $2, $3, $4, $5, $6, 'active', $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(&id)
    .bind(&c.organization_id)
    .bind(server_id)
    .bind(&c.name)
    .bind(&c.domains)
    .bind(&c.provider)
    .bind(cert_path)
    .bind(key_path)
    .bind(&c.issuer)
    .bind(c.expires_at)
    .bind(c.auto_renew)
    .bind(&c.cloudflare_account_id)
    .bind(format!("Copied from the certificate on another server {}\n", now_iso()))
    .execute(&app.db)
    .await?;
    Ok(id)
}

/* Its log */

async fn append(app: &App, id: &str, text: &str) -> sqlx::Result<()> {
    sqlx::query("update certificate set logs = right(logs || $2 || E'\\n', 100000) where id = $1").bind(id).bind(text).execute(&app.db).await?;
    Ok(())
}

/// Lines on their way to a certificate's log: written once a second.
struct Log {
    lines: mpsc::UnboundedSender<String>,
    writer: tokio::task::JoinHandle<()>,
}

impl Log {
    fn begin(app: &App, id: &str) -> Self {
        let (lines, mut waiting) = mpsc::unbounded_channel::<String>();
        let (db, id) = (app.db.clone(), id.to_owned());
        let writer = tokio::spawn(async move {
            while let Some(first) = waiting.recv().await {
                let mut text = first;
                tokio::time::sleep(Duration::from_secs(1)).await;
                while let Ok(line) = waiting.try_recv() {
                    let _ = write!(text, "\n{line}");
                }
                let done = sqlx::query("update certificate set logs = right(logs || $2 || E'\\n', 100000) where id = $1").bind(&id).bind(text).execute(&db).await;
                if let Err(e) = done {
                    tracing::warn!("The log of certificate {id}: {e}");
                }
            }
        });
        Self { lines, writer }
    }

    fn say(&self, line: impl Into<String>) {
        let _ = self.lines.send(line.into());
    }

    async fn end(self) {
        drop(self.lines);
        let _ = self.writer.await;
    }
}

/* Issuing */

struct Issued {
    pem: String,
    cert_path: String,
    key_path: String,
}

/// Stops before asking Let's Encrypt what cannot work: failures there count against its limits.
async fn check_first(app: &App, m: &Machine, c: &Certificate, log: &Log) -> anyhow::Result<()> {
    let name = &m.row.name;
    let (port, _) = m.proxy_ports();
    if port == 0 {
        bail!(
            "The proxy on {name} takes no ports on the machine, so Let's Encrypt cannot reach it. Serve the domain through a Cloudflare Tunnel (it brings its own certificate), or connect the account that holds its DNS (Cloudflare, Hetzner or DigitalOcean) in Integrations."
        );
    }
    if port != 80 && !port_80_leads_here(app, m, c, log).await? {
        bail!(
            "The proxy on {name} listens on port {port}, but Let's Encrypt only checks port 80, and port 80 of {} does not reach the proxy. Pass port 80 on to port {port}, or connect the account that holds its DNS (Cloudflare, Hetzner or DigitalOcean) in Integrations.",
            c.domains[0]
        );
    }
    for domain in &c.domains {
        if domain.starts_with("*.") {
            bail!("Wildcard {domain} needs the DNS check. Connect the account that holds its DNS (Cloudflare, Hetzner or DigitalOcean) in Integrations.");
        }
        let records = dns::addresses_of(domain).await;
        if records.is_empty() {
            bail!("DNS problem: NXDOMAIN looking up A for {domain} - no A record points to this server yet.");
        }
        if records.iter().all(|r| dns::is_cloudflare(r)) {
            log.say(format!("{domain} is behind Cloudflare's proxy; the check reaches this server only if Cloudflare can connect to it on port 80."));
        } else if let Some(ip) = m.row.public_ip.as_ref().filter(|ip| !ip.is_empty() && !records.contains(ip)) {
            bail!("{domain} points to {}, not to {name} ({ip}). Update its A record and retry.", records.join(", "));
        }
    }
    Ok(())
}

fn random(bytes: usize) -> String {
    let mut out = vec![0; bytes];
    rand::rng().fill_bytes(&mut out);
    hex::encode(out)
}

/// Whether port 80 of every name leads to this server's proxy, though the proxy itself has another port.
async fn port_80_leads_here(app: &App, m: &Machine, c: &Certificate, log: &Log) -> anyhow::Result<bool> {
    let names: Vec<&String> = c.domains.iter().filter(|d| !d.starts_with("*.")).collect();
    if names.is_empty() {
        return Ok(false);
    }
    proxy::ensure(app, m).await?;
    let (name, secret) = (format!("serve-check-{}", random(12)), random(24));
    let file = m.path(&format!("acme/.well-known/acme-challenge/{name}"));
    m.write(&file, secret.clone(), None).await?;
    let mut all = true;
    for domain in &names {
        let url = format!("http://{domain}/.well-known/acme-challenge/{name}");
        let said = net::send(Method::GET, &url, reqwest::header::HeaderMap::new(), None, Duration::from_secs(10)).await;
        all = matches!(said, Ok((StatusCode::OK, body)) if body.trim() == secret);
        if !all {
            break;
        }
    }
    let _ = m.remove(&file).await;
    if all {
        log.say(format!("Port 80 of {} reaches the proxy on port {}.", names.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", "), m.proxy_ports().0));
    }
    Ok(all)
}

/// One run of certbot on a server at a time: they share its folder and lock.
async fn certbot_turn(server_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    static TURNS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>> = std::sync::LazyLock::new(Default::default);
    let turn = TURNS.lock().expect("nothing panics while it is held").entry(server_id.into()).or_default().clone();
    turn.lock_owned().await
}

async fn certbot(app: &App, c: &Certificate, log: &Log) -> anyhow::Result<Issued> {
    let m = app.machine(&c.server_id).await?;
    let _turn = certbot_turn(&c.server_id).await;
    let email = settings::text(&app.db, "acmeEmail").await?.context("Set a Let's Encrypt email in Settings → General first.")?;
    let by_dns = c.provider == "letsencrypt-cloudflare";
    if !by_dns {
        check_first(app, &m, c, log).await?;
    }
    let mut args: Vec<String> =
        ["certonly", "--non-interactive", "--agree-tos", "--email", &email, "--cert-name", &c.id, "--keep-until-expiring", "--expand"].map(str::to_owned).into();
    if settings::is_on(&app.db, "acmeStaging").await? {
        args.push("--staging".into());
    }
    // Another authority, for tests.
    if let Ok(server) = std::env::var("SERVE_ACME_SERVER") {
        args.extend(["--server".into(), server, "--no-verify-ssl".into()]);
    }
    let mut binds = vec![format!("{}:/var/www/acme", m.path("acme"))];
    let (mut image, mut method) = (CERTBOT, "webroot".to_owned());
    // The login is beside certbot's folder, not in it: certificates are mounted in the proxy.
    let dir = m.path("letsencrypt-creds");
    let mut secrets: Vec<String> = Vec::new();
    if by_dns {
        let account = c.cloudflare_account_id.as_ref().ok_or_else(|| anyhow!(no_account(&c.domains)))?;
        let client = Client::of_account(app, account).await.context("The DNS account for this certificate was removed.")?;
        let file = format!("{dir}/{}.ini", c.id);
        secrets.push(file.clone());
        method = match client.kind {
            Kind::Cloudflare => "dns-cloudflare",
            Kind::Hetzner => "dns-hetzner",
            Kind::DigitalOcean => "dns-digitalocean",
        }
        .into();
        if client.kind == Kind::Cloudflare {
            image = CERTBOT_CLOUDFLARE;
            m.write(&file, format!("dns_cloudflare_api_token = {}\n", client.token), Some(0o600)).await?;
            let creds = format!("/etc/serve-creds/{}.ini", c.id);
            args.extend(["--dns-cloudflare", "--dns-cloudflare-credentials", &creds, "--dns-cloudflare-propagation-seconds", "30"].map(str::to_owned));
        } else {
            let mut zones = json!({});
            for d in &c.domains {
                let d = d.trim_start_matches("*.");
                let zone = client.zone_of(d).await?.with_context(|| format!("{d} is not in the {} account of this certificate.", client.kind.label()))?;
                zones[d] = json!({ "id": zone.id, "name": zone.name });
            }
            let provider = if client.kind == Kind::Hetzner { "hetzner" } else { "digitalocean" };
            let config = json!({ "provider": provider, "api": client.kind.api(), "token": client.token, "zones": zones, "wait": 30 });
            let hook = format!("{dir}/{}.py", c.id);
            secrets.push(hook.clone());
            m.write(&file, config.to_string(), Some(0o600)).await?;
            m.write(&hook, HOOK, Some(0o600)).await?;
            let run = |action: &str| format!("python3 /etc/serve-creds/{0}.py {action} /etc/serve-creds/{0}.ini", c.id);
            args.extend(["--manual", "--preferred-challenges", "dns", "--manual-auth-hook", &run("auth"), "--manual-cleanup-hook", &run("cleanup")].map(str::to_owned));
        }
        binds.push(format!("{dir}:/etc/serve-creds:ro"));
    } else {
        proxy::ensure(app, &m).await?;
        args.extend(["--webroot", "-w", "/var/www/acme"].map(str::to_owned));
    }
    let names: String = c.domains.iter().map(|d| format!(" -d {d}")).collect();
    args.extend(c.domains.iter().flat_map(|d| ["-d".to_owned(), d.clone()]));
    log.say(format!("$ certbot certonly --{method}{names}{}", if m.is_local() { String::new() } else { format!("  (on {})", m.row.name) }));
    let ran = docker::run_once(&m.docker, certbot_body(&m, image, &binds, args, None), |line| log.say(line)).await;
    for file in secrets {
        if let Err(e) = m.remove(&file).await {
            tracing::error!("The login in {file} on {} was not removed: {e:#}", m.row.name);
        }
    }
    let (code, output) = ran?;
    if code != 0 {
        bail!(Output(output));
    }
    let live = |file: &str| format!("{}/live/{}/{file}", paths::LETSENCRYPT, c.id);
    Ok(Issued { pem: read_letsencrypt(&m, &format!("live/{}/fullchain.pem", c.id)).await?, cert_path: live("fullchain.pem"), key_path: live("privkey.pem") })
}

/// All that certbot wrote before it failed.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Output(String);

/// A certificate only Cloudflare trusts, for up to 15 years: between it and the server.
async fn origin(app: &App, c: &Certificate, log: &Log) -> anyhow::Result<Issued> {
    let account = c.cloudflare_account_id.as_ref().ok_or_else(|| anyhow!(no_account(&c.domains)))?;
    let client = Client::of_account(app, account).await?;
    log.say("Generating private key and CSR");
    let key = rcgen::KeyPair::generate()?;
    let mut about = rcgen::CertificateParams::new(c.domains.clone())?;
    about.distinguished_name = rcgen::DistinguishedName::new();
    about.distinguished_name.push(rcgen::DnType::CommonName, &c.domains[0]);
    let csr = about.serialize_request(&key)?.pem()?;
    log.say("Requesting Cloudflare Origin CA certificate");
    let body = json!({ "hostnames": c.domains, "csr": csr, "request_type": "origin-ecc", "requested_validity": 5475 });
    let answer = client.ask(Method::POST, "/certificates", Some(body)).await?;
    let pem = answer["certificate"].as_str().context("Cloudflare sent no certificate.")?.to_owned();
    let (cert_path, key_path) = store(&*app.machine(&c.server_id).await?, &c.id, &pem, &key.serialize_pem()).await?;
    Ok(Issued { pem, cert_path, key_path })
}

/// What went wrong in a few words, from all that certbot wrote.
fn hint(output: &str) -> String {
    let lower = output.to_lowercase();
    let detail = output.lines().find_map(|l| l.split_once("Detail: ").map(|(_, d)| d.trim()));
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if has(&["too many certificates", "ratelimited"]) {
        return "Let's Encrypt rate limit reached. Try again later or use staging.".into();
    }
    if has(&["nxdomain", "dns problem"]) {
        return format!("DNS problem: {}", detail.unwrap_or("the domain does not resolve yet."));
    }
    if has(&["connection refused", "timeout during connect", "unauthorized"]) {
        return format!(
            "Validation failed: {} Check that the domain points to this server and port 80 is open.",
            detail.unwrap_or("Let's Encrypt could not reach this server on port 80.")
        );
    }
    let last: Vec<&str> = output.trim().lines().rev().take(3).collect();
    detail.map_or_else(|| last.into_iter().rev().collect::<Vec<_>>().join(" "), str::to_owned).chars().take(1000).collect()
}

/// Gets a certificate, or a newer one, and loads it everywhere it is used.
pub async fn issue(app: &Shared, id: &str) -> anyhow::Result<()> {
    let Some(mut c) = Certificate::find(app, id).await?.filter(|c| c.provider != "custom") else { return Ok(()) };
    // A connected DNS account proves a name without a way to port 80.
    if c.provider == "letsencrypt-http"
        && let Some(account) = dns::account_for(app, &c.domains, &c.organization_id, None).await?
    {
        sqlx::query("update certificate set provider = 'letsencrypt-cloudflare', cloudflare_account_id = $2 where id = $1").bind(id).bind(&account).execute(&app.db).await?;
        (c.provider, c.cloudflare_account_id) = ("letsencrypt-cloudflare".into(), Some(account));
    }
    if c.needs_account() && c.cloudflare_account_id.is_none() {
        let only = (c.provider == "cloudflare-origin").then_some(Kind::Cloudflare);
        c.cloudflare_account_id = dns::account_for(app, &c.domains, &c.organization_id, only).await?;
        sqlx::query("update certificate set cloudflare_account_id = $2 where id = $1").bind(id).bind(&c.cloudflare_account_id).execute(&app.db).await?;
    }
    let renews = c.status == "active";
    sqlx::query("update certificate set status = 'issuing', last_error = null, logs = $2, updated_at = now() where id = $1")
        .bind(id)
        .bind(format!("Started {}\n", now_iso()))
        .execute(&app.db)
        .await?;
    let log = Log::begin(app, id);
    let made = async {
        let issued = if c.provider == "cloudflare-origin" { origin(app, &c, &log).await? } else { certbot(app, &c, &log).await? };
        let read = read(&issued.pem)?;
        anyhow::Ok((issued, read))
    }
    .await;
    match &made {
        Ok((_, read)) => log.say(format!("Certificate valid until {}", read.expires_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))),
        // Certbot's own lines are there already.
        Err(e) if e.is::<Output>() => log.say("Failed: certbot could not get the certificate."),
        Err(e) => log.say(format!("Failed: {e:#}")),
    }
    log.end().await;
    let names = c.domains.join(", ");
    let word = if renews { "renewed" } else { "issued" };
    let data = json!({ "certificateId": id, "domains": c.domains });
    let event = |title: String, body: String| Event {
        title,
        body,
        url: Some("/certificates".into()),
        dedup_key: Some(format!("certificate:{id}")),
        data: data.clone(),
        ..Event::default()
    };
    let (issued, read) = match made {
        Ok(made) => made,
        Err(e) => {
            let why = hint(&format!("{e:#}"));
            let status = if renews { "active" } else { "failed" };
            sqlx::query("update certificate set status = $2, last_error = $3, updated_at = now() where id = $1").bind(id).bind(status).bind(&why).execute(&app.db).await?;
            let body = format!("{names}: {}", why.chars().take(300).collect::<String>());
            let failed = Event { error: Some(why.clone()), ..event("Certificate request failed".into(), body) };
            notify::notify(app, &c.organization_id, "certificate.failed", failed, notify::To::Followers).await;
            bail!("{names}: {}", why.lines().next().unwrap_or_default().chars().take(500).collect::<String>());
        }
    };
    sqlx::query("update certificate set status = 'active', cert_path = $2, key_path = $3, issuer = $4, expires_at = $5, last_error = null, updated_at = now() where id = $1")
        .bind(id)
        .bind(&issued.cert_path)
        .bind(&issued.key_path)
        .bind(&read.issuer)
        .bind(read.expires_at)
        .execute(&app.db)
        .await?;
    if let Some(missed) = load_everywhere(app, &c).await? {
        let body = format!("{names}: {missed}");
        let failed = Event { error: Some(missed), dedup_key: Some(format!("certificate:{id}:apply")), ..event(format!("Certificate {word}, but not loaded everywhere"), body) };
        notify::notify(app, &c.organization_id, "certificate.failed", failed, notify::To::Followers).await;
    }
    let mut good = event(format!("Certificate {word}"), format!("{names} — valid until {}", read.expires_at.format("%a %b %d %Y")));
    (good.ok, good.status) = (true, Some((if renews { "renewed" } else { "issued" }).into()));
    good.data["expiresAt"] = json!(read.expires_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    notify::notify(app, &c.organization_id, "certificate.renewed", good, notify::To::Followers).await;
    Ok(())
}

/* Where it is used */

async fn status_domains(app: &App, organization_id: &str) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar("select domain from status_page where organization_id = $1 and domain is not null").bind(organization_id).fetch_all(&app.db).await
}

/// Makes every site that could use a certificate again. Returns, in a few words, what did not take it: that
/// goes on serving the old one. Everyone in the organization sees them, so they only count; the reasons can
/// name services someone may not see, and go to the log.
pub async fn load_everywhere(app: &Shared, c: &Certificate) -> anyhow::Result<Option<String>> {
    let (mut reasons, mut parts): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut sites = 0;
    for id in proxy::users_of_certificate(app, &c.organization_id, &c.server_id, &c.id, &c.domains).await? {
        if let Err(e) = proxy::sync_service(app, &id, None).await {
            let name: Option<String> = sqlx::query_scalar("select name from service where id = $1").bind(&id).fetch_optional(&app.db).await?;
            reasons.push(format!("{}: {}", name.unwrap_or(id), proxy::explain(&e)));
            sites += 1;
        }
    }
    match sites {
        0 => {}
        1 => parts.push("1 site".into()),
        n => parts.push(format!("{n} sites")),
    }
    let mut missed = |what: &str, done: anyhow::Result<()>| {
        if let Err(e) = done {
            reasons.push(format!("{what}: {}", proxy::explain(&e)));
            parts.push(what.to_lowercase());
        }
    };
    if c.server_id == LOCAL {
        if settings::text(&app.db, "dashboardDomain").await?.is_some_and(|d| covers(&c.domains, &d)) {
            missed("The dashboard", proxy::sync_own(app, false).await);
        }
        if status_domains(app, &c.organization_id).await?.iter().any(|d| covers(&c.domains, d)) {
            missed("Status pages", proxy::sync_own(app, true).await);
        }
    }
    missed("The proxy reload", proxy::reload_now(app, &c.server_id).await);
    missed("Databases on its domains", crate::databases::tls::refresh(app, &c.server_id, &c.domains, &c.organization_id).await);
    if reasons.is_empty() {
        return Ok(None);
    }
    let summary = format!("Not loaded everywhere yet: {}. The log says why.", parts.join(", "));
    let text: String = format!("Not loaded everywhere yet:\n{}", reasons.join("\n")).chars().take(20_000).collect();
    append(app, &c.id, &text).await?;
    sqlx::query("update certificate set last_error = $2 where id = $1").bind(&c.id).bind(&summary).execute(&app.db).await?;
    Ok(Some(summary))
}

/// Whether anything on its server still uses a certificate.
async fn is_used(app: &App, c: &Certificate) -> anyhow::Result<bool> {
    if !proxy::users_of_certificate(app, &c.organization_id, &c.server_id, &c.id, &c.domains).await?.is_empty() {
        return Ok(true);
    }
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "select s.server_id, s.database from service s join project p on p.id = s.project_id where p.organization_id = $1 and s.type = 'database' and s.database is not null",
    )
    .bind(&c.organization_id)
    .fetch_all(&app.db)
    .await?;
    let covered = |v: &Value| v.as_str().is_some_and(|d| !d.is_empty() && covers(&c.domains, d));
    let absent = |v: &Value| v.as_str().is_none_or(str::is_empty);
    for (server, cfg) in rows {
        let here = server == c.server_id;
        let pooler = &cfg["pooler"]["public"];
        if here && ((covered(&cfg["domain"]) && absent(&cfg["domainTunnelId"])) || (cfg["pooler"]["enabled"] == true && covered(&pooler["domain"]) && absent(&pooler["tunnelId"])))
        {
            return Ok(true);
        }
        let copies = cfg["replica"]["instances"].as_array().into_iter().flatten();
        let on_it = here || copies.filter_map(|r| r["serverId"].as_str()).any(|s| s == c.server_id);
        if on_it && covered(&cfg["replica"]["public"]["domain"]) {
            return Ok(true);
        }
    }
    if c.server_id != LOCAL {
        return Ok(false);
    }
    Ok(status_domains(app, &c.organization_id).await?.iter().any(|d| covers(&c.domains, d))
        || settings::text(&app.db, "dashboardDomain").await?.is_some_and(|d| covers(&c.domains, &d)))
}

/* Renewing and removing */

fn job(id: &str, attempts: i32) -> (Value, String, i32) {
    (json!({ "certificateId": id }), format!("cert:{id}"), attempts)
}

/// Asks the worker for a certificate.
pub async fn ask(app: &App, id: &str, attempts: i32) -> sqlx::Result<()> {
    let (payload, key, attempts) = job(id, attempts);
    jobs::enqueue(&app.db, Job { kind: "certificate.issue", payload, key: Some(&key), attempts, ..Job::default() }).await.map(drop)
}

/// Renews what ends within 30 days.
pub async fn renew_due(app: &App) -> sqlx::Result<()> {
    let due: Vec<String> =
        sqlx::query_scalar("select id from certificate where auto_renew and provider <> 'custom' and expires_at < now() + interval '30 days'").fetch_all(&app.db).await?;
    for id in due {
        ask(app, &id, 3).await?;
    }
    sqlx::query("update certificate set status = 'expired' where status = 'active' and expires_at < now()").execute(&app.db).await?;
    Ok(())
}

/// Tries failed ones again once they can work: their names lead to the server now. Checked before, so that a
/// name that is not ready never uses up Let's Encrypt's limit. One proven by DNS is tried every few hours.
pub async fn retry_failed(app: &App) -> anyhow::Result<()> {
    let failed: Vec<(String, String, Vec<String>, String, DateTime<Utc>, Option<String>)> = sqlx::query_as(
        "select c.id, c.provider, c.domains, c.organization_id, c.updated_at, v.public_ip from certificate c join server v on v.id = c.server_id
         where c.status = 'failed' and c.auto_renew and c.provider in ('letsencrypt-http', 'letsencrypt-cloudflare')",
    )
    .fetch_all(&app.db)
    .await?;
    for (id, provider, domains, organization, since, ip) in failed {
        let age = Utc::now() - since;
        if provider == "letsencrypt-cloudflare" {
            if age < TimeDelta::hours(6) {
                continue;
            }
        } else {
            let names: Vec<&String> = domains.iter().filter(|d| !d.starts_with("*.")).collect();
            let Some(ip) = ip.filter(|ip| age >= TimeDelta::minutes(15) && !ip.is_empty() && !names.is_empty()) else { continue };
            let expected = || dns::Expected { organization_id: Some(&organization), ..dns::Expected::default() };
            let ready = futures_util::future::join_all(names.iter().map(|d| dns::status(app, d, Some(&ip), expected())).collect::<Vec<_>>()).await;
            if ready.iter().any(|r| r["status"] != "ok") {
                continue;
            }
        }
        ask(app, &id, 1).await?;
    }
    Ok(())
}

/// The certificate of a domain, asked for when there is none. Before a service's first deploy one that is
/// there is used, but none is asked for: nothing serves the name yet, and it would count against the limits.
/// The first deploy asks with `now`.
pub async fn ensure_for(app: &App, domain_id: &str, organization_id: &str, now: bool) -> anyhow::Result<Option<String>> {
    #[derive(FromRow)]
    struct Domain {
        hostname: String,
        https: bool,
        certificate_id: Option<String>,
        cloudflare_account_id: Option<String>,
        server_id: String,
        current_deployment_id: Option<String>,
        proxy_kind: String,
    }
    let row: Option<Domain> = sqlx::query_as(
        "select d.hostname, d.https, d.certificate_id, d.cloudflare_account_id, s.server_id, s.current_deployment_id, v.proxy_kind from domain d join service s on s.id = d.service_id
         join server v on v.id = s.server_id where d.id = $1",
    )
    .bind(domain_id)
    .fetch_optional(&app.db)
    .await?;
    // Caddy and Traefik get their own.
    let Some(d) = row.filter(|d| d.https && d.proxy_kind == "nginx") else { return Ok(None) };
    let all: Vec<Certificate> =
        sqlx::query_as(select("where organization_id = $1 and server_id = $2 order by created_at, id")).bind(organization_id).bind(&d.server_id).fetch_all(&app.db).await?;
    if let Some(c) = all.iter().find(|c| d.certificate_id.as_ref() == Some(&c.id) || covers(&c.domains, &d.hostname)) {
        if c.status == "failed" && c.provider != "custom" {
            ask(app, &c.id, Job::default().attempts).await?;
        }
        return Ok(Some(c.id.clone()));
    }
    if (d.current_deployment_id.is_none() && !now) || settings::text(&app.db, "acmeEmail").await?.is_none() {
        return Ok(None);
    }
    let account = match d.cloudflare_account_id {
        Some(id) => Some(id),
        None => dns::account_for(app, std::slice::from_ref(&d.hostname), organization_id, None).await?,
    };
    let provider = if account.is_some() { "letsencrypt-cloudflare" } else { "letsencrypt-http" };
    let id = request(app, organization_id, &d.server_id, &d.hostname, std::slice::from_ref(&d.hostname), provider, account.as_deref(), 2).await?;
    Ok(Some(id))
}

/// Saves a wish for a certificate and asks the worker for it.
#[allow(clippy::too_many_arguments)]
pub async fn request(
    app: &App,
    organization_id: &str,
    server_id: &str,
    name: &str,
    domains: &[String],
    provider: &str,
    account_id: Option<&str>,
    attempts: i32,
) -> sqlx::Result<String> {
    let id = new_id();
    sqlx::query("insert into certificate (id, organization_id, server_id, name, domains, provider, cloudflare_account_id) values ($1, $2, $3, $4, $5, $6, $7)")
        .bind(&id)
        .bind(organization_id)
        .bind(server_id)
        .bind(name)
        .bind(domains)
        .bind(provider)
        .bind(account_id)
        .execute(&app.db)
        .await?;
    ask(app, &id, attempts).await?;
    Ok(id)
}

/// A name was given up: the certificate Serve got for that one name goes too, unless something uses it.
pub async fn retire_for(app: &App, hostname: &str, server_id: &str, organization_id: &str) -> sqlx::Result<()> {
    let all: Vec<String> = sqlx::query_scalar("select id from certificate where organization_id = $1 and server_id = $2 and name = $3")
        .bind(organization_id)
        .bind(server_id)
        .bind(hostname)
        .fetch_all(&app.db)
        .await?;
    for id in all {
        let (payload, key, _) = job(&id, 0);
        jobs::enqueue(&app.db, Job { kind: "certificate.retire", payload, key: Some(&key), ..Job::default() }).await?;
    }
    Ok(())
}

pub async fn retire(app: &App, id: &str) -> anyhow::Result<()> {
    let Some(c) = Certificate::find(app, id).await? else { return Ok(()) };
    // One that a person made stays.
    let ours = c.provider.starts_with("letsencrypt") && c.domains.len() == 1 && c.domains[0] == c.name;
    if !ours || is_used(app, &c).await? {
        return Ok(());
    }
    sqlx::query("delete from certificate where id = $1").bind(id).execute(&app.db).await?;
    delete_files(app, &c).await
}

pub async fn delete_files(app: &App, c: &Certificate) -> anyhow::Result<()> {
    // Its server may be gone, and the files with it.
    let Ok(m) = app.machine(&c.server_id).await else { return Ok(()) };
    m.run(&format!("rm -rf -- {}", sh(&m.path(&format!("certs/{}", c.id))))).await?.ok()?;
    if c.provider.starts_with("letsencrypt") {
        let command = ["delete", "--non-interactive", "--cert-name", &c.id].map(str::to_owned).into();
        docker::run_once(&m.docker, certbot_body(&m, CERTBOT, &[], command, None), |_| {}).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(names: &[&str]) -> (String, String) {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut about = rcgen::CertificateParams::new(names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>()).unwrap();
        about.distinguished_name = rcgen::DistinguishedName::new();
        about.distinguished_name.push(rcgen::DnType::OrganizationName, "Some, \"Org\"");
        about.not_after = rcgen::date_time_ymd(2030, 1, 2);
        (about.self_signed(&key).unwrap().pem(), key.serialize_pem())
    }

    #[test]
    fn reads_certificates() {
        let (pem, key) = made(&["a.test", "*.a.test"]);
        let read = read(&format!("some text\n{pem}")).unwrap();
        assert_eq!(read, Read { names: vec!["a.test".into(), "*.a.test".into()], issuer: "Some, \"Org\"".into(), expires_at: "2030-01-02T00:00:00Z".parse().unwrap() });
        check_pair(&pem, &key).unwrap();
        assert_eq!(check_pair(&pem, &made(&["a.test"]).1).unwrap_err().to_string(), "The private key does not match the certificate.");
        assert!(super::read("x").is_err() && check_pair(&pem, "x").is_err());
    }

    #[test]
    fn hints() {
        assert_eq!(
            hint("x\n  Detail: 1.2.3.4: Fetching http://a: Connection refused\n"),
            "Validation failed: 1.2.3.4: Fetching http://a: Connection refused Check that the domain points to this server and port 80 is open."
        );
        assert_eq!(hint("Detail: DNS problem: NXDOMAIN"), "DNS problem: DNS problem: NXDOMAIN");
        assert_eq!(hint("a\nb\nc\nd\n"), "b c d");
        assert!(hint("error: rateLimited").contains("rate limit"));
    }
}
