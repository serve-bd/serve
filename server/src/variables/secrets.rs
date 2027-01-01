//! Secret managers. A variable names a secret as `${{secrets.<manager>.<path>}}` or
//! `${{secrets.<manager>.<path>:<FIELD>}}`; it is read when the service deploys.

use std::{collections::HashMap, time::Duration};

use anyhow::{anyhow, bail};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use reqwest::{
    Method,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use url::Url;

use crate::{
    common::{
        crypto::sha256_hex,
        net::{self, component},
    },
    instance,
};

pub const KINDS: [&str; 5] = ["vault", "infisical", "doppler", "aws-secrets", "aws-parameters"];
pub const CREDENTIALS: [&str; 6] = ["token", "clientId", "clientSecret", "accessKeyId", "secretAccessKey", "sessionToken"];

/// What must be filled in: (key, what people read).
pub fn needed(kind: &str) -> &'static [(&'static str, &'static str)] {
    match kind {
        "vault" => &[("url", "vault url"), ("token", "token")],
        "infisical" => &[("clientId", "machine identity client id"), ("clientSecret", "client secret"), ("projectId", "project id"), ("environment", "environment slug")],
        "doppler" => &[("token", "service token")],
        _ => &[("region", "region"), ("accessKeyId", "access key id"), ("secretAccessKey", "secret access key")],
    }
}

pub struct Client {
    pub kind: String,
    pub config: Map<String, Value>,
    pub credentials: Map<String, Value>,
    /// Root may reach a manager on its own network; other organizations only public ones.
    pub private: bool,
}

struct Answer {
    status: u16,
    body: Value,
}

/// A secret to read: its path and, for one with several values, the field.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Wanted {
    pub path: String,
    pub field: Option<String>,
}

type Kept<T> = tokio::sync::Mutex<HashMap<String, Result<T, String>>>;

fn headers(list: &[(&str, &str)]) -> anyhow::Result<HeaderMap> {
    list.iter()
        .map(|(k, v)| {
            let mut value = HeaderValue::from_str(v).map_err(|_| anyhow!("A credential has characters HTTP does not allow."))?;
            value.set_sensitive(true);
            Ok((HeaderName::from_bytes(k.as_bytes())?, value))
        })
        .collect()
}

/// A value as text: a string as it is, anything else as JSON.
fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

/// Picks a field of a secret with several values; without a name, the only one it has.
fn pick(data: &Map<String, Value>, field: Option<&str>, place: &str) -> anyhow::Result<String> {
    let names = data.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
    match field {
        Some(f) => data.get(f).map(text).ok_or_else(|| anyhow!("{place} has no field {f}. Fields: {}.", if names.is_empty() { "none" } else { &names })),
        None if data.len() == 1 => Ok(data.values().next().map(text).unwrap_or_default()),
        None => {
            let (last, first) = (place.rsplit(' ').next().unwrap_or(place), data.keys().next().map_or("FIELD", String::as_str));
            Err(anyhow!("{place} has several fields ({names}). Name one after a colon, like {last}:{first}."))
        }
    }
}

/// A short reason from an answer that is not a success; never the request or its credentials.
fn failure(service: &str, answer: &Answer, what: &str) -> anyhow::Error {
    let b = &answer.body;
    let kind = b["__type"].as_str().and_then(|t| t.rsplit('#').next());
    let said = b["errors"][0].as_str().or(b["message"].as_str()).or(b["Message"].as_str()).or(kind).unwrap_or_default();
    let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let said = said.split_once("occurred: ").filter(|(n, _)| n.ends_with("errors ") || n.ends_with("error ")).map_or(said.as_str(), |(_, rest)| rest);
    let said: String = said.chars().take(160).collect();
    let hint = match answer.status {
        401 | 403 => "the credentials were refused or cannot read it".to_owned(),
        404 => "it does not exist".into(),
        code => format!("HTTP {code}"),
    };
    anyhow!("{service}: {what}: {hint}{}", if said.is_empty() { said } else { format!(" ({said})") })
}

impl Client {
    fn set(&self, key: &str) -> &str {
        let from = if CREDENTIALS.contains(&key) { &self.credentials } else { &self.config };
        from.get(key).and_then(Value::as_str).unwrap_or_default().trim()
    }

    /// Redirects are never followed: a token must not go on to another host.
    async fn send(&self, method: Method, url: &str, list: &[(&str, &str)], body: Option<String>, private: bool) -> anyhow::Result<Answer> {
        const WAIT: Duration = Duration::from_secs(15);
        // An answer can list a whole configuration.
        const LIMIT: usize = 1024 * 1024;
        let sent = async {
            let headers = headers(list)?;
            if private {
                let ask = instance::http_direct().request(method, url).headers(headers).timeout(WAIT);
                let res = if let Some(body) = body { ask.body(body) } else { ask }.send().await.map_err(|e| anyhow!(net::reason(&e)))?;
                return anyhow::Ok((res.status().as_u16(), net::read(res, LIMIT).await?));
            }
            let (status, bytes) = net::send_limited(method, url, headers, body, WAIT, LIMIT).await?;
            Ok((status.as_u16(), bytes))
        };
        let host = Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        let (status, bytes) = sent.await.map_err(|e| anyhow!("Could not reach {host}: {e:#}"))?;
        Ok(Answer { status, body: serde_json::from_slice(&bytes).unwrap_or_default() })
    }

    fn base(&self, fallback: &str) -> String {
        let url = Some(self.set("url")).filter(|u| !u.is_empty()).unwrap_or(fallback);
        url.trim_end_matches('/').to_owned()
    }

    async fn vault(&self, path: &str) -> anyhow::Result<Answer> {
        let mut list = vec![("x-vault-token", self.set("token"))];
        if !self.set("namespace").is_empty() {
            list.push(("x-vault-namespace", self.set("namespace")));
        }
        self.send(Method::GET, &format!("{}/v1/{path}", self.base("")), &list, None, self.private).await
    }

    async fn vault_secret(&self, path: &str) -> anyhow::Result<Map<String, Value>> {
        let mount = Some(self.set("mount").trim_matches('/')).filter(|m| !m.is_empty()).unwrap_or("secret");
        let second = self.config.get("kvVersion").is_none_or(|v| *v == 2);
        let clean = path.trim_start_matches('/');
        let parts: Vec<String> = clean.split('/').map(component).collect();
        let answer = self.vault(&format!("{mount}/{}{}", if second { "data/" } else { "" }, parts.join("/"))).await?;
        if answer.status != 200 {
            return Err(failure("Vault", &answer, &format!("secret {clean}")));
        }
        let data = if second { &answer.body["data"]["data"] } else { &answer.body["data"] };
        data.as_object().cloned().ok_or_else(|| anyhow!("Vault: secret {clean} has no data. Is {mount} a KV version {} mount?", if second { 2 } else { 1 }))
    }

    async fn infisical_token(&self) -> anyhow::Result<String> {
        let body = json!({ "clientId": self.set("clientId"), "clientSecret": self.set("clientSecret") }).to_string();
        let url = format!("{}/api/v1/auth/universal-auth/login", self.base("https://app.infisical.com"));
        let answer = self.send(Method::POST, &url, &[("content-type", "application/json")], Some(body), self.private).await?;
        if answer.status != 200 {
            return Err(failure("Infisical", &answer, "sign in"));
        }
        answer.body["accessToken"].as_str().map(str::to_owned).ok_or_else(|| anyhow!("Infisical: sign in returned no access token."))
    }

    async fn infisical(&self, token: &str, folder: &str, name: &str) -> anyhow::Result<Answer> {
        let mut url =
            Url::parse(&format!("{}/api/v3/secrets/raw{}", self.base("https://app.infisical.com"), if name.is_empty() { String::new() } else { format!("/{}", component(name)) }))?;
        url.query_pairs_mut().append_pair("workspaceId", self.set("projectId")).append_pair("environment", self.set("environment")).append_pair("secretPath", folder);
        self.send(Method::GET, url.as_str(), &[("authorization", &format!("Bearer {token}"))], None, self.private).await
    }

    async fn doppler(&self) -> anyhow::Result<Map<String, Value>> {
        let mut url = Url::parse("https://api.doppler.com/v3/configs/config/secrets/download?format=json")?;
        for key in ["project", "config"] {
            if !self.set(key).is_empty() {
                url.query_pairs_mut().append_pair(key, self.set(key));
            }
        }
        let answer = self.send(Method::GET, url.as_str(), &[("authorization", &format!("Bearer {}", self.set("token")))], None, false).await?;
        match answer.body {
            Value::Object(all) if answer.status == 200 => Ok(all),
            body => Err(failure("Doppler", &Answer { status: answer.status, body }, "secrets")),
        }
    }

    async fn aws(&self, service: &str, target: &str, payload: Value) -> anyhow::Result<Answer> {
        let region = Some(self.set("region")).filter(|r| !r.is_empty()).unwrap_or("us-east-1");
        let parts: Vec<&str> = region.split('-').collect();
        let word = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase());
        let is_region = parts.len() >= 3 && parts[0].len() == 2 && parts[..parts.len() - 1].iter().all(word) && parts[parts.len() - 1].len() == 1;
        if !is_region || !region.ends_with(|c: char| c.is_ascii_digit()) {
            bail!("AWS: \"{region}\" is not a region name.");
        }
        let host = format!("{service}.{region}.amazonaws.com");
        let body = payload.to_string();
        let key = AwsKey { id: self.set("accessKeyId"), secret: self.set("secretAccessKey"), session: Some(self.set("sessionToken")).filter(|s| !s.is_empty()) };
        let own = [("content-type", "application/x-amz-json-1.1"), ("x-amz-target", target)];
        let signed = sign_v4(&key, region, service, "POST", &host, "/", &own, &body, Utc::now());
        let list: Vec<(&str, &str)> = signed.iter().map(|(k, v)| (k.as_str(), v.as_str())).filter(|(k, _)| *k != "host").collect();
        self.send(Method::POST, &format!("https://{host}/"), &list, Some(body), false).await
    }

    /// Reads one secret. `kept` holds what was fetched before, so a secret with many fields is read once.
    async fn read(&self, r: &Wanted, kept: &Kept<Map<String, Value>>, all: &Kept<String>) -> anyhow::Result<String> {
        let path = r.path.as_str();
        match self.kind.as_str() {
            "vault" => pick(&once(kept, path, || self.vault_secret(path)).await?, r.field.as_deref(), &format!("Vault secret {path}")),
            "infisical" => {
                let token = once(all, "", || self.infisical_token()).await?;
                let (folder, name) = path.trim_start_matches('/').rsplit_once('/').unwrap_or(("", path.trim_start_matches('/')));
                let answer = self.infisical(&token, &format!("/{folder}"), name).await?;
                if answer.status != 200 {
                    return Err(failure("Infisical", &answer, &format!("secret {path}")));
                }
                answer.body["secret"]["secretValue"].as_str().map(str::to_owned).ok_or_else(|| anyhow!("Infisical: secret {path} has no value."))
            }
            "doppler" => {
                let secrets = once(kept, "", || self.doppler()).await?;
                secrets.get(path).map(text).ok_or_else(|| anyhow!("Doppler: there is no secret {path} in this config."))
            }
            "aws-secrets" => {
                let read = || async {
                    let answer = self.aws("secretsmanager", "secretsmanager.GetSecretValue", json!({ "SecretId": path })).await?;
                    if answer.status != 200 {
                        return Err(failure("AWS Secrets Manager", &answer, &format!("secret {path}")));
                    }
                    answer.body["SecretString"].as_str().map(str::to_owned).ok_or_else(|| anyhow!("AWS Secrets Manager: secret {path} is binary; only text secrets can be used."))
                };
                let value = once(all, path, read).await?;
                let Some(field) = &r.field else { return Ok(value) };
                match serde_json::from_str::<Value>(&value) {
                    Ok(Value::Object(data)) if !data.is_empty() => pick(&data, Some(field), &format!("AWS secret {path}")),
                    _ => bail!("AWS Secrets Manager: secret {path} is not JSON, so it has no field {field}."),
                }
            }
            _ => {
                if let Some(field) = &r.field {
                    bail!("AWS Parameter Store: parameters have no fields. Use {path} without :{field}.");
                }
                let answer = self.aws("ssm", "AmazonSSM.GetParameter", json!({ "Name": path, "WithDecryption": true })).await?;
                if answer.status != 200 {
                    return Err(failure("AWS Parameter Store", &answer, &format!("parameter {path}")));
                }
                answer.body["Parameter"]["Value"].as_str().map(str::to_owned).ok_or_else(|| anyhow!("AWS Parameter Store: parameter {path} has no value."))
            }
        }
    }

    /// Reads several, one after another: a service with many must not trip the manager's rate limit.
    pub async fn fetch(&self, wanted: &[Wanted]) -> Vec<(Wanted, Result<String, String>)> {
        let (kept, all) = (Kept::default(), Kept::default());
        let mut out = Vec::new();
        for r in wanted {
            out.push((r.clone(), self.read(r, &kept, &all).await.map_err(|e| format!("{e:#}"))));
        }
        out
    }

    /// Checks the address and credentials without reading a particular secret.
    pub async fn test(&self) -> anyhow::Result<String> {
        let count = |n: usize| format!("{n} secret{}", if n == 1 { "" } else { "s" });
        Ok(match self.kind.as_str() {
            "vault" => {
                let answer = self.vault("auth/token/lookup-self").await?;
                if answer.status != 200 {
                    return Err(failure("Vault", &answer, "token"));
                }
                match answer.body["data"]["ttl"].as_f64().filter(|t| *t != 0.0) {
                    Some(ttl) => format!("Connected. The token expires in {} hours; renew it before then.", (ttl / 3600.0).round()),
                    None => "Connected. The token does not expire.".into(),
                }
            }
            "infisical" => {
                let answer = self.infisical(&self.infisical_token().await?, "/", "").await?;
                if answer.status != 200 {
                    return Err(failure("Infisical", &answer, "project secrets"));
                }
                format!("Connected. {} in the root folder.", count(answer.body["secrets"].as_array().map_or(0, Vec::len)))
            }
            "doppler" => format!("Connected. {} in this config.", count(self.doppler().await?.len())),
            kind => {
                let (service, target, label) = if kind == "aws-secrets" {
                    ("secretsmanager", "secretsmanager.ListSecrets", "AWS Secrets Manager")
                } else {
                    ("ssm", "AmazonSSM.DescribeParameters", "AWS Parameter Store")
                };
                let answer = self.aws(service, target, json!({ "MaxResults": 1 })).await?;
                if answer.status == 200 {
                    "Connected.".into()
                } else if answer.body["__type"].as_str().is_some_and(|t| t.ends_with("AccessDeniedException")) {
                    // The keys were accepted; reading without listing is the least a key can have.
                    "Connected. The key may not list secrets, which is fine: it only needs to read the ones you reference.".into()
                } else {
                    return Err(failure(label, &answer, "sign in"));
                }
            }
        })
    }
}

/// Fetches something the first time it is asked for, also when that fails.
async fn once<T: Clone, F: Future<Output = anyhow::Result<T>>>(kept: &Kept<T>, key: &str, fetch: impl FnOnce() -> F) -> anyhow::Result<T> {
    let mut kept = kept.lock().await;
    if !kept.contains_key(key) {
        let got = fetch().await.map_err(|e| format!("{e:#}"));
        kept.insert(key.into(), got);
    }
    kept[key].clone().map_err(|e| anyhow!(e))
}

pub struct AwsKey<'a> {
    pub id: &'a str,
    pub secret: &'a str,
    pub session: Option<&'a str>,
}

/// The headers of a request to AWS, signed (Signature Version 4).
#[allow(clippy::too_many_arguments)]
pub fn sign_v4(key: &AwsKey, region: &str, service: &str, method: &str, host: &str, path: &str, own: &[(&str, &str)], body: &str, at: DateTime<Utc>) -> Vec<(String, String)> {
    let hmac = |key: &[u8], text: &str| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("a key of any length is fine");
        mac.update(text.as_bytes());
        mac.finalize().into_bytes().to_vec()
    };
    let (day, time) = (at.format("%Y%m%d").to_string(), at.format("%Y%m%dT%H%M%SZ").to_string());
    let mut all: Vec<(String, String)> = own.iter().copied().chain([("host", host), ("x-amz-date", &time)]).map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
    all.extend(key.session.map(|s| ("x-amz-security-token".to_owned(), s.to_owned())));
    all.sort();
    let names = all.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    let lines: String = all.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let canonical = [method, path, "", &lines, &names, &sha256_hex(body)].join("\n");
    let scope = format!("{day}/{region}/{service}/aws4_request");
    let to_sign = ["AWS4-HMAC-SHA256", &time, &scope, &sha256_hex(&canonical)].join("\n");
    let secret = [day.as_str(), region, service, "aws4_request"].iter().fold(format!("AWS4{}", key.secret).into_bytes(), |k, part| hmac(&k, part));
    let signature = hex::encode(hmac(&secret, &to_sign));
    all.push(("authorization".into(), format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}", key.id)));
    all
}

/// The word before the first dot of a reference to a secret.
pub const SCOPE: &str = "secrets";

#[derive(Default)]
pub struct Looked {
    /// By "<manager>.<path>[:<FIELD>]".
    pub found: HashMap<String, String>,
    /// A reference and why it could not be read.
    pub failed: Vec<(String, String)>,
}

/// `<manager>.<path>[:<FIELD>]`. A path is a name under the manager's folder: no part of it may leave it.
fn parse(rest: &str) -> Option<(String, Wanted)> {
    let (manager, tail) = rest.split_once('.').filter(|(m, _)| !m.is_empty())?;
    let (path, field) = tail.rsplit_once(':').map_or((tail, None), |(path, field)| (path, Some(field)));
    // AWS parameters start with a slash.
    let inside = path.strip_prefix('/').unwrap_or(path).split('/').all(|part| !matches!(part, "" | "." | ".."));
    (inside && field != Some("")).then(|| (manager.to_lowercase(), Wanted { path: path.into(), field: field.map(str::to_owned) }))
}

/// Whether a manager may be used in this project and environment. `environments`: the project of each it lists.
fn allows(access: &Value, project: &str, environment: &str, environments: &HashMap<String, String>) -> bool {
    let list = |key: &str| access[key].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>();
    let projects = list("projectIds");
    let here: Vec<&str> = list("environmentIds").into_iter().filter(|e| environments.get(*e).is_some_and(|p| p == project)).collect();
    (projects.is_empty() || projects.contains(&project)) && (here.is_empty() || here.contains(&environment))
}

/// Reads every `${{secrets.<manager>.<path>}}` these values use, for a service of this project and environment.
/// Nothing is kept.
pub async fn lookup(app: &crate::App, organization_id: &str, project_id: &str, environment_id: &str, values: &[&str]) -> anyhow::Result<Looked> {
    let mut out = Looked::default();
    let mut wanted: HashMap<String, HashMap<String, Wanted>> = HashMap::new();
    for name in values.iter().flat_map(|v| crate::variables::refs::names(v)) {
        let Some((scope, rest)) = name.split_once('.').filter(|(scope, _)| scope.eq_ignore_ascii_case(SCOPE)) else { continue };
        match parse(rest) {
            Some((manager, w)) => drop(wanted.entry(manager).or_default().insert(rest.into(), w)),
            None => out.failed.push((format!("{scope}.{rest}"), "write it as secrets.<provider>.<path> or secrets.<provider>.<path>:<FIELD>".into())),
        }
    }
    if wanted.is_empty() {
        return Ok(out);
    }
    let names: Vec<&String> = wanted.keys().collect();
    let rows: Vec<(String, String, Value, String, Value)> =
        sqlx::query_as("select name, kind, config, credentials, access from secret_provider where organization_id = $1 and name = any($2)")
            .bind(organization_id)
            .bind(names)
            .fetch_all(&app.db)
            .await?;
    let listed: Vec<&str> = rows.iter().filter_map(|r| r.4["environmentIds"].as_array()).flatten().filter_map(Value::as_str).collect();
    let environments: Vec<(String, String)> = sqlx::query_as("select id, project_id from environment where id = any($1)").bind(listed).fetch_all(&app.db).await?;
    let environments = environments.into_iter().collect();
    let private = crate::common::settings::root_organization(&app.db).await?.as_deref() == Some(organization_id);
    for (manager, refs) in wanted {
        let row = rows.iter().find(|r| r.0 == manager);
        let refused = match row {
            None => Some(format!("there is no secret manager named {manager}")),
            Some(r) if !allows(&r.4, project_id, environment_id, &environments) => {
                Some(format!("{manager} may not be used in this project or environment (see its Access settings)"))
            }
            Some(_) => None,
        };
        let (Some((_, kind, config, credentials, _)), None) = (row, &refused) else {
            let why = refused.unwrap_or_default();
            out.failed.extend(refs.into_keys().map(|r| (format!("{SCOPE}.{r}"), why.clone())));
            continue;
        };
        let object = |v: Value| if let Value::Object(o) = v { o } else { Map::new() };
        let credentials = app.cipher.decrypt(credentials).and_then(|c| serde_json::from_str(&c).ok()).map(object).unwrap_or_default();
        let client = Client { kind: kind.clone(), config: object(config.clone()), credentials, private };
        let list: Vec<Wanted> = refs.values().cloned().collect();
        let answers: HashMap<Wanted, Result<String, String>> = client.fetch(&list).await.into_iter().collect();
        for (rest, w) in refs {
            match answers.get(&w) {
                Some(Ok(value)) => drop(out.found.insert(rest, value.clone())),
                Some(Err(why)) => out.failed.push((format!("{SCOPE}.{rest}"), why.clone())),
                None => out.failed.push((format!("{SCOPE}.{rest}"), "not read".into())),
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_as_aws_does() {
        // "post-vanilla" of AWS's own test suite.
        let key = AwsKey { id: "AKIDEXAMPLE", secret: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", session: None };
        let got = sign_v4(&key, "us-east-1", "service", "POST", "example.amazonaws.com", "/", &[], "", "2015-08-30T12:36:00Z".parse().unwrap());
        let signature = &got.iter().find(|(k, _)| k == "authorization").unwrap().1;
        assert!(signature.ends_with("SignedHeaders=host;x-amz-date, Signature=5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b"), "{signature}");
    }

    #[test]
    fn fields() {
        let data = |v: Value| v.as_object().unwrap().clone();
        assert_eq!(pick(&data(json!({ "a": 1 })), None, "Vault secret x").unwrap(), "1");
        let two = data(json!({ "a": "1", "b": "2" }));
        assert_eq!(pick(&two, Some("b"), "Vault secret x").unwrap(), "2");
        assert!(pick(&two, None, "Vault secret x").unwrap_err().to_string().ends_with("like x:a."));
        assert!(pick(&two, Some("c"), "Vault secret x").unwrap_err().to_string().ends_with("Fields: a, b."));
        let answer = Answer { status: 403, body: json!({ "errors": ["1 error occurred: \n* permission   denied"] }) };
        assert_eq!(failure("Vault", &answer, "token").to_string(), "Vault: token: the credentials were refused or cannot read it (* permission denied)");
    }
}
