use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::types::Json;
use url::Url;

use super::{Call, Done, Result, sized, told};
use crate::{
    access::{permissions::Permission, session::Member},
    ai::{
        Long, Model, Price, Rates,
        chats::{self, Chat, Provider, Settings},
        first_models, hub, own_address,
        providers::Connection,
    },
    common::{activity::Entry, ids::new_id, net},
};

/// Keys and the bill are the whole organization's.
async fn admin(call: &Call) -> Result<Member> {
    let me = call.admin().await?;
    if me.project_ids.is_some() { Err(told("Only admins with access to every project manage AI connections.")) } else { Ok(me) }
}

async fn own_provider(call: &Call, me: &Member, id: &str) -> Result<Provider> {
    Provider::find(call.db(), &me.org.id, id).await?.ok_or_else(|| told("This connection no longer exists."))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fields {
    kind: String,
    name: String,
    base_url: String,
    /// Empty keeps the stored key.
    api_key: String,
}

impl Fields {
    fn read(call: &Call, i: usize) -> Result<Self> {
        let mut f: Self = call.arg(i)?;
        if !matches!(f.kind.as_str(), "anthropic" | "openai" | "deepseek" | "ollama" | "compatible") {
            return Err(told("kind: Choose a provider"));
        }
        f.name = sized(&f.name, "name", 1, 60, "Enter a name.")?;
        f.base_url = sized(&f.base_url, "baseUrl", 0, 500, "")?;
        f.api_key = sized(&f.api_key, "apiKey", 0, 1000, "")?;
        Ok(f)
    }

    /// Checks the address, then asks for the model list: that proves the key and costs nothing.
    async fn check(&self, call: &Call, me: &Member, stored: Option<&Provider>) -> Result<(Connection, Vec<Model>)> {
        let (mut base_url, mut allow_private) = (None, false);
        if own_address(&self.kind) {
            let is_ollama = self.kind == "ollama";
            let url = Url::parse(&self.base_url).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none());
            let url =
                url.ok_or_else(|| told(if is_ollama { "Enter an address like http://192.168.1.20:11434." } else { "Enter an address like https://openrouter.ai/api/v1." }))?;
            let mut base = self.base_url.trim_end_matches('/').to_owned();
            // Ollama's own address, as people know it: its OpenAI API is below it.
            if is_ollama && !base.ends_with("/v1") {
                base.push_str("/v1");
            }
            base_url = Some(base);
            allow_private = net::host_is_private(url.host_str().unwrap_or_default().trim_matches(['[', ']'])).await;
            if allow_private && !me.is_instance_admin {
                return Err(told("This address does not resolve, or is inside the private network. Only Root admins may add one there."));
            }
        }
        // A stored key goes only to the address that it was saved for: another one could be anybody's.
        if let Some(s) = stored
            && self.api_key.is_empty()
            && s.api_key.is_some()
            && s.base_url != base_url
        {
            return Err(told("The address changed: enter the key again."));
        }
        let api_key = if self.api_key.is_empty() { stored.and_then(|s| s.connection(&call.app.cipher).api_key) } else { Some(self.api_key.clone()) };
        if api_key.is_none() && !own_address(&self.kind) {
            return Err(told("Enter the API key."));
        }
        let connection = Connection { kind: self.kind.clone(), api_key, base_url, allow_private };
        let listed = models_of(&connection, &self.name).await?;
        Ok((connection, listed))
    }
}

async fn models_of(c: &Connection, name: &str) -> Result<Vec<Model>> {
    let mut listed = c.models().await.map_err(|e| told(e.explain(name)))?;
    if listed.is_empty() {
        return Err(told(format!("{name} lists no models for this key.")));
    }
    listed.truncate(2000);
    Ok(listed)
}

async fn note(call: &Call, me: &Member, action: &str, message: String) {
    call.log(me, Entry { action, message, ..Entry::default() }).await;
}

pub async fn add(call: &Call) -> Done {
    let me = admin(call).await?;
    let f = Fields::read(call, 0)?;
    let (c, listed) = f.check(call, &me, None).await?;
    let id = new_id();
    sqlx::query("insert into ai_provider (id, organization_id, kind, name, base_url, allow_private, api_key, models) values ($1, $2, $3, $4, $5, $6, $7, $8)")
        .bind(&id)
        .bind(&me.org.id)
        .bind(&f.kind)
        .bind(&f.name)
        .bind(c.base_url)
        .bind(c.allow_private)
        .bind(c.api_key.map(|k| call.app.cipher.encrypt(&k)))
        .bind(Json(first_models(&f.kind, &listed)))
        .execute(call.db())
        .await?;
    note(call, &me, "ai.provider.create", format!("Connected {} for the AI agent", f.name)).await;
    Ok(json!({ "id": id }))
}

pub async fn update(call: &Call) -> Done {
    let me = admin(call).await?;
    let stored = own_provider(call, &me, &call.text(0)?).await?;
    let f = Fields { kind: stored.kind.clone(), ..Fields::read(call, 1)? };
    let (c, _) = f.check(call, &me, Some(&stored)).await?;
    sqlx::query("update ai_provider set name = $2, base_url = $3, allow_private = $4, api_key = $5, updated_at = now() where id = $1")
        .bind(&stored.id)
        .bind(&f.name)
        .bind(c.base_url)
        .bind(c.allow_private)
        .bind(c.api_key.map(|k| call.app.cipher.encrypt(&k)))
        .execute(call.db())
        .await?;
    note(call, &me, "ai.provider.update", format!("Changed the AI connection {}", f.name)).await;
    Ok(Value::Null)
}

pub async fn set_enabled(call: &Call) -> Done {
    let me = admin(call).await?;
    let p = own_provider(call, &me, &call.text(0)?).await?;
    let enabled: bool = call.arg(1)?;
    sqlx::query("update ai_provider set enabled = $2, updated_at = now() where id = $1").bind(&p.id).bind(enabled).execute(call.db()).await?;
    note(call, &me, "ai.provider.update", format!("{} the AI connection {}", if enabled { "Resumed" } else { "Paused" }, p.name)).await;
    Ok(Value::Null)
}

pub async fn delete(call: &Call) -> Done {
    let me = admin(call).await?;
    let p = own_provider(call, &me, &call.text(0)?).await?;
    sqlx::query("delete from ai_provider where id = $1").bind(&p.id).execute(call.db()).await?;
    note(call, &me, "ai.provider.delete", format!("Removed the AI connection {}", p.name)).await;
    Ok(Value::Null)
}

/// Every model that the key can use, for the picker.
pub async fn available(call: &Call) -> Done {
    let me = admin(call).await?;
    let p = own_provider(call, &me, &call.text(0)?).await?;
    Ok(json!(models_of(&p.connection(&call.app.cipher), &p.name).await?))
}

fn is_good(r: &Rates) -> bool {
    [r.input, r.cached, r.cache_write, r.output].iter().all(|v| (0.0..=100_000.0).contains(v))
}

pub async fn set_models(call: &Call) -> Done {
    let me = admin(call).await?;
    let p = own_provider(call, &me, &call.text(0)?).await?;
    let mut models: Vec<Model> = call.arg(1)?;
    if models.is_empty() {
        return Err(told("Pick at least one model."));
    }
    if models.len() > 200 {
        return Err(told("Use at most 200 models."));
    }
    for m in &mut models {
        m.id = sized(&m.id, "id", 1, 200, "Enter a model.")?;
        m.label = sized(&m.label, "label", 1, 200, "Enter a name.")?;
        if !(1000..=100_000_000).contains(&m.context) || m.max_output.is_some_and(|o| !(1..=100_000_000).contains(&o)) {
            return Err(told(format!("{}: Use a context from 1,000 to 100,000,000 tokens.", m.label)));
        }
        let bad = |p: &Price| !is_good(&p.rates) || p.long.as_ref().is_some_and(|Long { rates, over }| !is_good(rates) || *over == 0);
        if m.price.as_ref().is_some_and(bad) {
            return Err(told(format!("{}: Use prices from 0 to 100,000 dollars.", m.label)));
        }
    }
    sqlx::query("update ai_provider set models = $2, updated_at = now() where id = $1").bind(&p.id).bind(Json(models)).execute(call.db()).await?;
    Ok(Value::Null)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wanted {
    provider_id: Option<String>,
    model: Option<String>,
    monthly_limit: Option<f64>,
}

pub async fn save_settings(call: &Call) -> Done {
    let me = admin(call).await?;
    let s: Wanted = call.arg(0)?;
    if s.monthly_limit.is_some_and(|l| !(0.0..=1_000_000.0).contains(&l)) {
        return Err(told("monthlyLimit: Use an amount from 0 to 1,000,000."));
    }
    if let Some(id) = &s.provider_id {
        own_provider(call, &me, id).await?;
    }
    let was = Settings::of(call.db(), &me.org.id).await?.monthly_limit;
    sqlx::query(
        "insert into ai_settings (organization_id, provider_id, model, monthly_limit) values ($1, $2, $3, $4)
         on conflict (organization_id) do update set provider_id = excluded.provider_id, model = excluded.model, monthly_limit = excluded.monthly_limit, updated_at = now()",
    )
    .bind(&me.org.id)
    .bind(&s.provider_id)
    .bind(&s.model)
    .bind(s.monthly_limit)
    .execute(call.db())
    .await?;
    if was != s.monthly_limit {
        let message = s.monthly_limit.map_or_else(|| "Removed the monthly limit of the AI agent".into(), |l| format!("Set the monthly limit of the AI agent to ${l}"));
        note(call, &me, "ai.limit", message).await;
    }
    Ok(Value::Null)
}

pub async fn my_chats(call: &Call) -> Done {
    let me = call.member_who_can(Permission::AgentUse).await?;
    Ok(chats::list(call.db(), &me.org.id, &me.user.id).await?)
}

async fn mine(call: &Call) -> Result<Chat> {
    let me = call.member_who_can(Permission::AgentUse).await?;
    chats::own(call.db(), &call.text(0)?, &me.org.id, &me.user.id).await?.ok_or_else(|| told("This chat no longer exists."))
}

pub async fn rename_chat(call: &Call) -> Done {
    let chat = mine(call).await?;
    let title = sized(&call.text(1)?, "", 1, 100, "Enter a name.")?;
    sqlx::query("update ai_chat set title = $2 where id = $1").bind(&chat.id).bind(&title).execute(call.db()).await?;
    hub::emit(&chat.id, json!({ "type": "title", "title": title }));
    Ok(Value::Null)
}

pub async fn delete_chat(call: &Call) -> Done {
    let chat = mine(call).await?;
    hub::stop(&chat.id);
    sqlx::query("delete from ai_chat where id = $1").bind(&chat.id).execute(call.db()).await?;
    Ok(Value::Null)
}
