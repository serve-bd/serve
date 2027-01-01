//! DNS providers and the records of domains. Hetzner and DigitalOcean only keep records. Cloudflare can also stand in
//! front of a name (`proxied`).

use std::{net::IpAddr, time::Duration};

use anyhow::{anyhow, bail};
use reqwest::Method;
use serde_json::{Value, json};

use crate::{
    App,
    common::net::{self, component},
    instance,
};

const TTL: i64 = 300;

#[derive(Debug, Clone, PartialEq)]
pub struct Zone {
    pub id: String,
    pub name: String,
    /// Its nameservers lead to the provider. Anyone can add a zone that is not active: it proves nothing.
    pub active: bool,
    /// Cloudflare's account that has it: id and name.
    pub account: Option<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Record {
    pub id: String,
    pub kind: String,
    /// The whole name, with its zone.
    pub name: String,
    pub content: String,
    pub comment: Option<String>,
    /// Cloudflare answers for it and hides where it leads.
    pub proxied: bool,
}

/// An answer that is not a success.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Refused {
    pub status: u16,
    pub message: String,
}

pub fn status_of(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<Refused>().map(|r| r.status)
}

fn missing() -> anyhow::Error {
    Refused { status: 404, message: "The DNS record was not found.".into() }.into()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Cloudflare,
    Hetzner,
    DigitalOcean,
}

impl Kind {
    pub fn read(id: &str) -> Option<Self> {
        match id {
            "cloudflare" => Some(Self::Cloudflare),
            "hetzner" => Some(Self::Hetzner),
            "digitalocean" => Some(Self::DigitalOcean),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cloudflare => "Cloudflare",
            Self::Hetzner => "Hetzner",
            Self::DigitalOcean => "DigitalOcean",
        }
    }

    /// The API's address; another one for tests.
    pub fn api(self) -> String {
        let (variable, own) = match self {
            Self::Cloudflare => ("SERVE_CLOUDFLARE_API", "https://api.cloudflare.com/client/v4"),
            Self::Hetzner => ("SERVE_HETZNER_API", "https://api.hetzner.cloud/v1"),
            Self::DigitalOcean => ("SERVE_DIGITALOCEAN_API", "https://api.digitalocean.com/v2"),
        };
        std::env::var(variable).unwrap_or_else(|_| own.into())
    }
}

/// A record's name within its zone: "@" for the zone itself.
fn within(name: &str, zone: &str) -> anyhow::Result<String> {
    let name = name.to_lowercase();
    let name = name.strip_suffix('.').unwrap_or(&name);
    if name == zone {
        return Ok("@".into());
    }
    name.strip_suffix(zone).and_then(|n| n.strip_suffix('.')).map(str::to_owned).ok_or_else(|| Refused { status: 400, message: format!("{name} is not in {zone}.") }.into())
}

fn whole(name: &str, zone: &str) -> String {
    if matches!(name, "@" | "") { zone.into() } else { format!("{name}.{zone}") }
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

fn cloudflare_record(r: &Value) -> Record {
    Record {
        id: text(&r["id"]),
        kind: text(&r["type"]),
        name: text(&r["name"]),
        content: text(&r["content"]),
        comment: r["comment"].as_str().filter(|c| !c.is_empty()).map(str::to_owned),
        proxied: r["proxied"] == true,
    }
}

pub struct Client {
    pub kind: Kind,
    pub token: String,
    /// Cloudflare's old key for origin certificates.
    pub origin_key: Option<String>,
    /// Only the zones of this account of Cloudflare: one login can reach several, each a card of its own.
    pub scope: Option<String>,
}

/// Marks the records Serve made: only those are ever changed or removed.
pub const MARK: &str = "Managed by Serve";

/// What became of a name's records when it moved to another server.
#[derive(Debug, PartialEq)]
pub enum Moved {
    Changed(Option<Record>),
    Created(Record),
    /// Nothing led to the old server.
    Untouched,
}

fn taken(name: &str, r: &Record, rest: &str) -> anyhow::Error {
    Refused { status: 409, message: format!("{name} already has a {} record ({}). Remove it in {rest}", r.kind, r.content) }.into()
}

impl Client {
    pub fn new(kind: Kind, token: String) -> Self {
        Self { kind, token, origin_key: None, scope: None }
    }

    /// The provider of a connected account, with its login (renewed when it is about to end).
    pub async fn of_account(app: &App, id: &str) -> anyhow::Result<Self> {
        let row: Option<(String, String, Option<String>, i64)> = sqlx::query_as(
            "select a.provider, a.credential_id, a.cf_account_id, (select count(*) from cloudflare_account b where b.credential_id = a.credential_id) from cloudflare_account a where a.id = $1",
        )
        .bind(id)
        .fetch_optional(&app.db)
        .await?;
        let (provider, credential, account, shared) = row.ok_or_else(|| anyhow!("Cloudflare account not found"))?;
        let kind = Kind::read(&provider).ok_or_else(|| anyhow!("Unknown DNS provider"))?;
        let token = crate::cloudflare::token(app, &credential, false).await?;
        if kind != Kind::Cloudflare {
            return Ok(Self::new(kind, token));
        }
        let key: Option<String> = sqlx::query_scalar("select origin_ca_key from cloudflare_credential where id = $1").bind(&credential).fetch_one(&app.db).await?;
        Ok(Self { kind, token, origin_key: key.and_then(|k| app.cipher.decrypt(&k)), scope: account.filter(|_| shared > 1) })
    }

    pub async fn zone(&self, id: &str) -> anyhow::Result<Option<Zone>> {
        Ok(self.zones().await?.into_iter().find(|z| z.id == id))
    }

    /// The zone that has this name: the longest that fits.
    pub async fn zone_of(&self, name: &str) -> anyhow::Result<Option<Zone>> {
        let name = name.to_lowercase();
        let name = name.strip_prefix("*.").unwrap_or(&name).to_owned();
        let fits = |z: &Zone| name.strip_suffix(&z.name).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'));
        Ok(self.zones().await?.into_iter().filter(fits).max_by_key(|z| z.name.len()))
    }

    /// The records that say where a name leads.
    async fn leading(&self, zone: &Zone, name: &str) -> anyhow::Result<Vec<Record>> {
        Ok(self.records(zone, Some(name), None).await?.into_iter().filter(|r| matches!(r.kind.as_str(), "A" | "AAAA" | "CNAME")).collect())
    }

    /// Makes a name lead to an address, or changes the record Serve made before. One that someone else made is
    /// never touched: when it leads there already, None is returned (nothing of Serve's to remove later).
    pub async fn point(&self, zone: &Zone, name: &str, ip: &str, proxied: bool, mark: &str) -> anyhow::Result<Option<Record>> {
        let all = self.leading(zone, name).await?;
        let (own, other): (Vec<Record>, Vec<Record>) = all.into_iter().partition(|r| r.comment.as_deref() == Some(mark));
        if let Some(r) = other.iter().find(|r| r.kind != "A" || r.content != ip) {
            return Err(taken(name, r, &format!("{} or point it at this server yourself.", self.kind.label())));
        }
        if !other.is_empty() {
            return Ok(None);
        }
        let keep = own.iter().find(|r| r.kind == "A");
        for r in own.iter().filter(|r| Some(&r.id) != keep.map(|k| &k.id)) {
            self.delete(zone, &r.id).await?;
        }
        let next = Record { kind: "A".into(), name: name.into(), content: ip.into(), comment: Some(mark.into()), proxied, ..Record::default() };
        match keep {
            Some(k) => self.change_record(zone, k, &next).await.map(Some),
            None => self.create(zone, &next).await.map(Some),
        }
    }

    /// Makes a name lead to a Cloudflare tunnel.
    pub async fn point_at_tunnel(&self, zone: &Zone, name: &str, tunnel_id: &str, mark: &str) -> anyhow::Result<Record> {
        let target = format!("{tunnel_id}.cfargotunnel.com");
        let all = self.leading(zone, name).await?;
        if let Some(r) = all.iter().find(|r| r.comment.as_deref() != Some(mark) && (r.kind != "CNAME" || r.content != target)) {
            return Err(taken(name, r, &format!("{} first.", self.kind.label())));
        }
        let keep = all.iter().find(|r| r.kind == "CNAME");
        for r in all.iter().filter(|r| Some(&r.id) != keep.map(|k| &k.id)) {
            self.delete(zone, &r.id).await?;
        }
        let next = Record { kind: "CNAME".into(), name: name.into(), content: target, comment: Some(mark.into()), proxied: true, ..Record::default() };
        match keep {
            Some(k) => self.change_record(zone, k, &next).await,
            None => self.create(zone, &next).await,
        }
    }

    /// Makes a name lead to several servers. Serve's own records follow the list; others are never changed.
    pub async fn point_at_all(&self, zone: &Zone, name: &str, ips: &[String], mark: &str) -> anyhow::Result<()> {
        let all = self.leading(zone, name).await?;
        let wanted = |r: &Record| r.kind == "A" && ips.contains(&r.content);
        if let Some(r) = all.iter().find(|r| r.comment.as_deref() != Some(mark) && !wanted(r)) {
            return Err(taken(name, r, &format!("{} first.", self.kind.label())));
        }
        for r in all.iter().filter(|r| !wanted(r)) {
            self.delete(zone, &r.id).await?;
        }
        for ip in ips.iter().filter(|ip| !all.iter().any(|r| r.kind == "A" && r.content == **ip)) {
            self.create(zone, &Record { kind: "A".into(), name: name.into(), content: ip.clone(), comment: Some(mark.into()), ..Record::default() }).await?;
        }
        Ok(())
    }

    /// Moves a name from one server to another: its records that lead to `from` lead to `to`, whoever made
    /// them. A name without any gets one of Serve's.
    pub async fn move_to(&self, zone: &Zone, name: &str, from: &str, to: &str, mark: &str) -> anyhow::Result<Moved> {
        let all = self.leading(zone, name).await?;
        if all.is_empty() {
            let r = Record { kind: "A".into(), name: name.into(), content: to.into(), comment: Some(mark.into()), ..Record::default() };
            return self.create(zone, &r).await.map(Moved::Created);
        }
        let leads = |ip: &str| all.iter().filter(move |r| r.kind == "A" && r.content == ip).cloned().collect::<Vec<_>>();
        let (old, there) = (leads(from), !leads(to).is_empty());
        if old.is_empty() {
            return Ok(if there { Moved::Changed(None) } else { Moved::Untouched });
        }
        let mut last = None;
        for r in old {
            if there {
                self.delete(zone, &r.id).await?;
            } else {
                last = Some(self.update(zone, &r.id, Some(to), None).await?);
            }
        }
        Ok(Moved::Changed(last.filter(|r| r.comment.as_deref() == Some(mark))))
    }

    /// Removes a record Serve made. One that is gone already is fine.
    pub async fn remove(&self, zone: &Zone, id: &str) -> anyhow::Result<()> {
        match self.delete(zone, id).await {
            Err(e) if status_of(&e) == Some(404) => Ok(()),
            done => done,
        }
    }

    async fn change_record(&self, zone: &Zone, now: &Record, next: &Record) -> anyhow::Result<Record> {
        if self.kind == Kind::Cloudflare {
            let body = json!({ "content": next.content, "proxied": next.proxied, "comment": next.comment });
            let answer = self.call(Method::PATCH, &format!("/zones/{}/dns_records/{}", zone.id, now.id), Some(body)).await?;
            return Ok(cloudflare_record(&answer["result"]));
        }
        self.update(zone, &now.id, Some(&next.content), next.comment.as_deref()).await
    }

    /// Asks Cloudflare; its answer's `result`.
    pub async fn ask(&self, method: Method, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
        Ok(self.call(method, path, body).await?["result"].take())
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
        let ask = instance::http().request(method, format!("{}{path}", self.kind.api())).timeout(Duration::from_secs(20));
        let ask = match &self.origin_key {
            Some(key) if path == "/certificates" => ask.header("X-Auth-User-Service-Key", key),
            _ => ask.bearer_auth(&self.token),
        };
        let res = if let Some(body) = body { ask.json(&body) } else { ask }.send().await.map_err(|e| anyhow!(net::reason(&e)))?;
        let status = res.status();
        let bytes = res.bytes().await?;
        let answer: Option<Value> = if bytes.is_empty() { Some(json!({})) } else { serde_json::from_slice(&bytes).ok() };
        match answer {
            Some(answer) if status.is_success() && (self.kind != Kind::Cloudflare || answer["success"] == true) => Ok(answer),
            answer => {
                let answer = answer.unwrap_or_default();
                let all: Vec<&str> = answer["errors"].as_array().into_iter().flatten().filter_map(|e| e["message"].as_str()).collect();
                let said = Some(all.join("; ")).filter(|s| !s.is_empty()).or_else(|| answer["error"]["message"].as_str().or(answer["message"].as_str()).map(str::to_owned));
                Err(Refused { status: status.as_u16(), message: said.unwrap_or_else(|| format!("{} returned HTTP {}", self.kind.label(), status.as_u16())) }.into())
            }
        }
    }

    /// All that Cloudflare lists, as it says it.
    async fn listed(&self, path: &str, most: usize) -> anyhow::Result<Vec<Value>> {
        let mut all = Vec::new();
        for page in 1..most {
            let mut answer = self.call(Method::GET, &format!("{path}&page={page}"), None).await?;
            all.extend(answer["result"].as_array_mut().map(std::mem::take).unwrap_or_default());
            if answer["result_info"]["total_pages"].as_u64().is_none_or(|n| page as u64 >= n) {
                break;
            }
        }
        Ok(all)
    }

    /// The zones as the API of Serve shows them: all that Cloudflare says of its own.
    pub async fn shown_zones(&self) -> anyhow::Result<Vec<Value>> {
        if self.kind == Kind::Cloudflare {
            let scope = self.scope.as_ref().map(|s| format!("&account.id={}", component(s))).unwrap_or_default();
            return self.listed(&format!("/zones?per_page=50{scope}"), 50).await;
        }
        Ok(self.zones().await?.into_iter().map(|z| json!({ "id": z.id, "name": z.name, "status": if z.active { "active" } else { "pending" } })).collect())
    }

    /// The records of a zone in the same way.
    pub async fn shown_records(&self, zone: &Zone, name: Option<&str>, kind: Option<&str>) -> anyhow::Result<Vec<Value>> {
        let keys = ["id", "type", "name", "content", "proxied", "proxiable", "ttl", "priority", "comment"];
        if self.kind == Kind::Cloudflare {
            let filter = format!("{}{}", name.map(|n| format!("&name={}", component(n))).unwrap_or_default(), kind.map(|k| format!("&type={}", component(k))).unwrap_or_default());
            let all = self.listed(&format!("/zones/{}/dns_records?per_page=500{filter}", component(&zone.id)), 20).await?;
            return Ok(all.iter().map(|r| keys.iter().map(|k| ((*k).to_owned(), r[*k].clone())).collect::<serde_json::Map<_, _>>().into()).collect());
        }
        let all = self.records(zone, name, kind).await?;
        Ok(all.into_iter().map(|r| json!({ "id": r.id, "type": r.kind, "name": r.name, "content": r.content, "proxied": r.proxied, "proxiable": false, "ttl": null, "priority": null, "comment": r.comment })).collect())
    }

    pub async fn zones(&self) -> anyhow::Result<Vec<Zone>> {
        let mut all = Vec::new();
        for page in 1..100 {
            let more = match self.kind {
                Kind::Cloudflare => {
                    let scope = self.scope.as_ref().map(|s| format!("&account.id={}", component(s))).unwrap_or_default();
                    let answer = self.call(Method::GET, &format!("/zones?per_page=50&page={page}{scope}"), None).await?;
                    all.extend(answer["result"].as_array().into_iter().flatten().map(|z| Zone {
                        id: text(&z["id"]),
                        name: text(&z["name"]).to_lowercase(),
                        active: z["status"] == "active",
                        account: z["account"]["id"].as_str().map(|id| (id.to_owned(), z["account"]["name"].as_str().unwrap_or("Cloudflare").to_owned())),
                    }));
                    answer["result_info"]["total_pages"].as_i64().is_some_and(|n| page < n)
                }
                Kind::Hetzner => {
                    let answer = self.call(Method::GET, &format!("/zones?mode=primary&per_page=50&page={page}"), None).await?;
                    all.extend(answer["zones"].as_array().into_iter().flatten().map(|z| Zone {
                        id: text(&z["id"]),
                        name: text(&z["name"]),
                        active: !matches!(z["authoritative_nameservers"]["delegation_status"].as_str(), Some("invalid" | "lame" | "unregistered")),
                        account: None,
                    }));
                    !answer["meta"]["pagination"]["next_page"].is_null()
                }
                Kind::DigitalOcean => {
                    let answer = self.call(Method::GET, &format!("/domains?per_page=200&page={page}"), None).await?;
                    all.extend(answer["domains"].as_array().into_iter().flatten().map(|d| Zone { id: text(&d["name"]), name: text(&d["name"]), active: true, account: None }));
                    answer["links"]["pages"]["next"].is_string()
                }
            };
            if !more {
                break;
            }
        }
        Ok(all)
    }

    /// Whether the token may change records: asks to delete one that cannot exist, so nothing changes.
    pub async fn can_write(&self, zone: &Zone) -> bool {
        let path = match self.kind {
            // Its tokens are checked when an account is added.
            Kind::Cloudflare => return true,
            Kind::Hetzner => format!("/zones/{}/rrsets/_serve-write-check/TXT", zone.id),
            Kind::DigitalOcean => format!("/domains/{}/records/1", component(&zone.id)),
        };
        let refused = self.call(Method::DELETE, &path, None).await.err().and_then(|e| status_of(&e));
        !matches!(refused, Some(401 | 403))
    }

    /// The records of a zone, with a name or of a kind when given.
    pub async fn records(&self, zone: &Zone, name: Option<&str>, kind: Option<&str>) -> anyhow::Result<Vec<Record>> {
        if self.kind == Kind::Cloudflare {
            let filter = format!("{}{}", name.map(|n| format!("&name={}", component(n))).unwrap_or_default(), kind.map(|k| format!("&type={k}")).unwrap_or_default());
            let mut all = Vec::new();
            for page in 1..20 {
                let answer = self.call(Method::GET, &format!("/zones/{}/dns_records?per_page=500{filter}&page={page}", zone.id), None).await?;
                all.extend(answer["result"].as_array().into_iter().flatten().map(cloudflare_record));
                if answer["result_info"]["total_pages"].as_i64().is_none_or(|n| page >= n) {
                    break;
                }
            }
            return Ok(all);
        }
        let name = name.map(|n| within(n, &zone.name)).transpose()?;
        match self.kind {
            Kind::Cloudflare => unreachable!("answered above"),
            Kind::Hetzner => {
                let mut all = Vec::new();
                let filter = format!("{}{}", name.map(|n| format!("&name={}", component(&n))).unwrap_or_default(), kind.map(|k| format!("&type={k}")).unwrap_or_default());
                for page in 1..200 {
                    let answer = self.call(Method::GET, &format!("/zones/{}/rrsets?per_page=50{filter}&page={page}", zone.id), None).await?;
                    for set in answer["rrsets"].as_array().into_iter().flatten() {
                        let (name, kind) = (text(&set["name"]), text(&set["type"]));
                        all.extend(set["records"].as_array().into_iter().flatten().map(|r| Record {
                            // Records have no id there.
                            id: format!("{name}/{kind}/{}", text(&r["value"])),
                            name: whole(&name, &zone.name),
                            content: text(&r["value"]),
                            proxied: false,
                            comment: r["comment"].as_str().filter(|c| !c.is_empty()).map(str::to_owned),
                            kind: kind.clone(),
                        }));
                    }
                    if answer["meta"]["pagination"]["next_page"].is_null() {
                        break;
                    }
                }
                Ok(all)
            }
            Kind::DigitalOcean => {
                let records = self.all_ocean(zone).await?;
                let fits = |r: &&Value| name.as_ref().is_none_or(|n| r["name"] == n.as_str()) && kind.is_none_or(|k| r["type"] == k);
                Ok(records
                    .iter()
                    .filter(fits)
                    .map(|r| Record {
                        id: text(&r["id"]),
                        kind: text(&r["type"]),
                        name: whole(&text(&r["name"]), &zone.name),
                        content: text(&r["data"]),
                        proxied: false,
                        comment: mark_of(&records, &text(&r["id"])).map(|(_, comment)| comment),
                    })
                    .collect())
            }
        }
    }

    pub async fn create(&self, zone: &Zone, record: &Record) -> anyhow::Result<Record> {
        if self.kind == Kind::Cloudflare {
            let body = json!({ "ttl": 1, "type": record.kind, "name": record.name, "content": record.content, "proxied": record.proxied, "comment": record.comment });
            let answer = self.call(Method::POST, &format!("/zones/{}/dns_records", zone.id), Some(body)).await?;
            return Ok(cloudflare_record(&answer["result"]));
        }
        let name = within(&record.name, &zone.name)?;
        let made = |id: String| Record { id, name: whole(&name, &zone.name), proxied: false, ..record.clone() };
        match self.kind {
            Kind::Cloudflare => unreachable!("answered above"),
            Kind::Hetzner => {
                let others = self.records(zone, Some(&record.name), Some(&record.kind)).await?;
                let mut entry = json!({ "value": record.content });
                if let Some(comment) = &record.comment {
                    entry["comment"] = json!(comment);
                }
                let mut body = json!({ "records": [entry] });
                if others.is_empty() {
                    body["ttl"] = json!(TTL);
                }
                self.change(&format!("{}/actions/add_records", rrset(zone, &name, &record.kind)), body).await?;
                Ok(made(format!("{name}/{}/{}", record.kind, record.content)))
            }
            Kind::DigitalOcean => {
                let path = format!("/domains/{}/records", component(&zone.id));
                let answer = self.call(Method::POST, &path, Some(json!({ "type": record.kind, "name": name, "data": record.content, "ttl": TTL }))).await?;
                let id = text(&answer["domain_record"]["id"]);
                if let Some(comment) = &record.comment
                    && let Err(e) = self.mark(zone, &id, &name, comment).await
                {
                    // Without its mark it would count as someone else's: back to how it was.
                    let _ = self.call(Method::DELETE, &format!("{path}/{id}"), None).await;
                    return Err(e);
                }
                Ok(made(id))
            }
        }
    }

    /// Gives a record another content or comment; None keeps what it has.
    pub async fn update(&self, zone: &Zone, id: &str, content: Option<&str>, comment: Option<&str>) -> anyhow::Result<Record> {
        match self.kind {
            Kind::Cloudflare => {
                let mut body = json!({});
                for (key, value) in [("content", content), ("comment", comment)] {
                    if let Some(value) = value {
                        body[key] = json!(value);
                    }
                }
                let answer = self.call(Method::PATCH, &format!("/zones/{}/dns_records/{id}", zone.id), Some(body)).await?;
                Ok(cloudflare_record(&answer["result"]))
            }
            Kind::Hetzner => {
                let current = self.by_id(zone, id).await?;
                let next =
                    Record { content: content.unwrap_or(&current.content).into(), comment: comment.map(str::to_owned).or_else(|| current.comment.clone()), ..current.clone() };
                if next.content != current.content {
                    // The new value first: the name never answers with nothing.
                    let made = self.create(zone, &next).await?;
                    self.delete(zone, id).await?;
                    return Ok(made);
                }
                if next.comment != current.comment {
                    let body = json!({ "records": [{ "value": next.content, "comment": next.comment.as_deref().unwrap_or_default() }] });
                    self.change(&format!("{}/actions/update_records", rrset(zone, &within(&current.name, &zone.name)?, &current.kind)), body).await?;
                }
                Ok(next)
            }
            Kind::DigitalOcean => {
                let path = format!("/domains/{}/records", component(&zone.id));
                let all = self.all_ocean(zone).await?;
                let current = all.iter().find(|r| text(&r["id"]) == id).ok_or_else(missing)?;
                if let Some(content) = content.filter(|c| current["data"] != **c) {
                    let body = json!({ "type": current["type"], "name": current["name"], "data": content, "ttl": current["ttl"] });
                    self.call(Method::PUT, &format!("{path}/{id}"), Some(body)).await?;
                }
                let old = mark_of(&all, id);
                let name = text(&current["name"]);
                if let Some(comment) = comment.filter(|c| old.as_ref().is_none_or(|(_, was)| was != c)) {
                    self.mark(zone, id, &name, comment).await?;
                    if let Some((mark, _)) = &old {
                        self.call(Method::DELETE, &format!("{path}/{mark}"), None).await?;
                    }
                }
                Ok(Record {
                    id: id.into(),
                    kind: text(&current["type"]),
                    name: whole(&name, &zone.name),
                    content: content.map_or_else(|| text(&current["data"]), str::to_owned),
                    comment: comment.map(str::to_owned).or(old.map(|(_, c)| c)),
                    proxied: false,
                })
            }
        }
    }

    pub async fn delete(&self, zone: &Zone, id: &str) -> anyhow::Result<()> {
        match self.kind {
            Kind::Cloudflare => self.call(Method::DELETE, &format!("/zones/{}/dns_records/{id}", zone.id), None).await.map(drop),
            Kind::Hetzner => {
                let current = self.by_id(zone, id).await?;
                let set = rrset(zone, &within(&current.name, &zone.name)?, &current.kind);
                self.change(&format!("{set}/actions/remove_records"), json!({ "records": [{ "value": current.content }] })).await
            }
            Kind::DigitalOcean => {
                let path = format!("/domains/{}/records", component(&zone.id));
                let mark = mark_of(&self.all_ocean(zone).await?, id);
                let gone = self.call(Method::DELETE, &format!("{path}/{id}"), None).await;
                if (gone.is_ok() || gone.as_ref().err().and_then(status_of) == Some(404))
                    && let Some((mark, _)) = mark
                {
                    let _ = self.call(Method::DELETE, &format!("{path}/{mark}"), None).await;
                }
                gone.map(drop)
            }
        }
    }

    /* Hetzner */

    async fn by_id(&self, zone: &Zone, id: &str) -> anyhow::Result<Record> {
        let mut parts = id.splitn(3, '/');
        let (Some(name), Some(kind)) = (parts.next(), parts.next()) else { return Err(missing()) };
        self.records(zone, Some(&whole(name, &zone.name)), Some(kind)).await?.into_iter().find(|r| r.id == id).ok_or_else(missing)
    }

    /// Changes run in the background there: waits, so a failure is told and the next step sees the change.
    async fn change(&self, path: &str, body: Value) -> anyhow::Result<()> {
        let mut action = self.call(Method::POST, path, Some(body)).await?["action"].take();
        for i in 1..=40 {
            if action["status"] != "running" {
                break;
            }
            tokio::time::sleep(Duration::from_millis((100 * i).min(1000))).await;
            action = self.call(Method::GET, &format!("/zones/actions/{}", text(&action["id"])), None).await?["action"].take();
        }
        if action["status"] == "error" {
            bail!(action["error"]["message"].as_str().unwrap_or("Hetzner could not change the record.").to_owned());
        }
        Ok(())
    }

    /* DigitalOcean: a record has no comment, so the ones Serve made have a TXT record next to them that
    holds their id. */

    async fn all_ocean(&self, zone: &Zone) -> anyhow::Result<Vec<Value>> {
        let mut all = Vec::new();
        for page in 1..100 {
            let answer = self.call(Method::GET, &format!("/domains/{}/records?per_page=200&page={page}", component(&zone.id)), None).await?;
            all.extend(answer["domain_records"].as_array().cloned().unwrap_or_default());
            if !answer["links"]["pages"]["next"].is_string() {
                break;
            }
        }
        Ok(all)
    }

    async fn mark(&self, zone: &Zone, id: &str, name: &str, comment: &str) -> anyhow::Result<()> {
        // A name of its own, as a wildcard cannot have names below it.
        let at = match name.strip_prefix('*') {
            _ if name == "@" => "_serve".into(),
            Some(rest) => format!("_serve-wildcard{rest}"),
            None => format!("_serve.{name}"),
        };
        let body = json!({ "type": "TXT", "name": at, "data": format!("serve-managed {id} {comment}"), "ttl": TTL });
        self.call(Method::POST, &format!("/domains/{}/records", component(&zone.id)), Some(body)).await.map(drop)
    }
}

fn rrset(zone: &Zone, name: &str, kind: &str) -> String {
    format!("/zones/{}/rrsets/{}/{kind}", zone.id, component(name))
}

/// The mark of a DigitalOcean record: its own id and the comment in it.
fn mark_of(all: &[Value], id: &str) -> Option<(String, String)> {
    all.iter().filter(|r| r["type"] == "TXT").find_map(|r| {
        let (of, comment) = r["data"].as_str()?.trim_matches('"').strip_prefix("serve-managed ")?.split_once(' ')?;
        (of == id).then(|| (text(&r["id"]), comment.to_owned()))
    })
}

/* Where names lead */

/// The IPv4 addresses of a name, asked over HTTPS: no resolver on the way remembers an old answer.
pub async fn addresses_of(name: &str) -> Vec<String> {
    let base = std::env::var("SERVE_DNS_QUERY_URL").unwrap_or_else(|_| "https://cloudflare-dns.com/dns-query".into());
    let url = format!("{base}?name={}&type=A", component(name));
    let asked = instance::http().get(url).header("accept", "application/dns-json").timeout(Duration::from_secs(5)).send().await;
    let answer: Value = match asked {
        Ok(res) => res.json().await.unwrap_or_default(),
        Err(_) => Value::Null,
    };
    answer["Answer"].as_array().into_iter().flatten().filter(|a| a["type"] == 1).filter_map(|a| a["data"].as_str().map(str::to_owned)).collect()
}

pub fn is_cloudflare(ip: &str) -> bool {
    ip.parse::<IpAddr>().is_ok_and(|ip| crate::access::visitor::CLOUDFLARE.iter().any(|r| r.parse::<ipnet::IpNet>().is_ok_and(|r| r.contains(&ip))))
}

/// A connected account whose zones have all these names. `only`: of this provider.
pub async fn account_for(app: &App, names: &[String], organization_id: &str, only: Option<Kind>) -> sqlx::Result<Option<String>> {
    let accounts: Vec<(String, String)> =
        sqlx::query_as("select id, provider from cloudflare_account where organization_id = $1 order by created_at, id").bind(organization_id).fetch_all(&app.db).await?;
    'accounts: for (id, provider) in accounts {
        if only.is_some_and(|k| Kind::read(&provider) != Some(k)) {
            continue;
        }
        // An account that does not answer now is not the one.
        let Ok(client) = Client::of_account(app, &id).await else { continue };
        for name in names {
            if !matches!(client.zone_of(name).await, Ok(Some(_))) {
                continue 'accounts;
            }
        }
        return Ok(Some(id));
    }
    Ok(None)
}

/// Where Cloudflare sends the visitors of a name it stands in front of: its records, or those of the wildcard
/// over it. None when no account of the organization has its zone.
async fn behind_cloudflare(app: &App, name: &str, organization_id: &str) -> anyhow::Result<Option<Vec<String>>> {
    let Some(id) = account_for(app, &[name.to_owned()], organization_id, Some(Kind::Cloudflare)).await? else { return Ok(None) };
    let client = Client::of_account(app, &id).await?;
    let Some(zone) = client.zone_of(name).await? else { return Ok(None) };
    let targets = async |name: &str| {
        let all = client.records(&zone, Some(name), None).await?;
        anyhow::Ok(all.into_iter().filter(|r| matches!(r.kind.as_str(), "A" | "AAAA")).map(|r| r.content).collect::<Vec<_>>())
    };
    let own = targets(name).await?;
    if !own.is_empty() {
        return Ok(Some(own));
    }
    match name.split_once('.') {
        Some((_, parent)) if parent.contains('.') || parent == zone.name => targets(&format!("*.{parent}")).await.map(Some),
        _ => Ok(Some(own)),
    }
}

/// What is asked about a name beside the address it should lead to.
#[derive(Default)]
pub struct Expected<'a> {
    /// It goes through a tunnel, so Cloudflare's addresses are right.
    pub tunnel: bool,
    /// Whose accounts may tell what is behind Cloudflare.
    pub organization_id: Option<&'a str>,
    /// Other servers it may lead to: name and address.
    pub others: &'a [(String, String)],
}

/// Whether a name leads to a server: `{ status, records, origin?, server? }`. The status is ok, proxied (behind
/// Cloudflare, no telling where to), wrong, other (another server of the app), missing or unknown.
pub async fn status(app: &App, name: &str, ip: Option<&str>, expected: Expected<'_>) -> Value {
    if name.ends_with(".sslip.io") || name.ends_with(".nip.io") {
        return json!({ "status": "ok", "records": [] });
    }
    let records = addresses_of(name).await;
    let leads = |to: &[String]| ip.is_some_and(|ip| to.iter().any(|r| r == ip));
    let elsewhere = |to: &[String]| expected.others.iter().find(|(_, ip)| to.contains(ip)).map(|(name, _)| name);
    if records.is_empty() {
        return json!({ "status": "missing", "records": records });
    }
    let hidden = records.iter().all(|r| is_cloudflare(r));
    if leads(&records) || (expected.tunnel && hidden) {
        return json!({ "status": "ok", "records": records });
    }
    if hidden {
        let origin = match expected.organization_id {
            Some(id) => behind_cloudflare(app, name, id).await.ok().flatten(),
            None => None,
        };
        return match origin {
            Some(o) if leads(&o) => json!({ "status": "ok", "records": records, "origin": o }),
            Some(o) if !o.is_empty() && ip.is_some() => match elsewhere(&o) {
                Some(server) => json!({ "status": "other", "records": o, "origin": o, "server": server }),
                None => json!({ "status": "wrong", "records": o, "origin": o }),
            },
            Some(o) => json!({ "status": "proxied", "records": records, "origin": o }),
            None => json!({ "status": "proxied", "records": records }),
        };
    }
    if let Some(server) = elsewhere(&records) {
        return json!({ "status": "other", "records": records, "server": server });
    }
    json!({ "status": if ip.is_some() { "wrong" } else { "unknown" }, "records": records })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(within("A.Example.com.", "example.com").unwrap(), "a");
        assert_eq!(within("example.com", "example.com").unwrap(), "@");
        assert!(within("badexample.com", "example.com").is_err() && within("a.test", "example.com").is_err());
        assert_eq!((whole("@", "a.b"), whole("*.x", "a.b")), ("a.b".into(), "*.x.a.b".into()));
        let all = [json!({ "id": 7, "type": "TXT", "data": "\"serve-managed 12 made by Serve\"" }), json!({ "id": 12, "type": "A", "data": "1.1.1.1" })];
        assert_eq!(mark_of(&all, "12"), Some(("7".into(), "made by Serve".into())));
        assert_eq!(mark_of(&all, "1"), None);
    }
}
