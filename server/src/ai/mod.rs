//! The AI agent. People bring their own key. The agent works through the API with the rights of the
//! person that it works for, and each change waits for their click.

pub mod chats;
pub mod http;
pub mod hub;
pub mod policy;
pub mod providers;
mod readable;
mod run;
mod tools;

use std::{collections::HashMap, sync::LazyLock};

use chrono::{DateTime, Datelike, TimeZone, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::{App, access::session::Member, common::ids::new_id};

/* Shapes that the page, the tables and the providers share */

/// Reached at an address that the admin types. The key is optional there.
pub fn own_address(kind: &str) -> bool {
    matches!(kind, "ollama" | "compatible")
}

/// Dollars per million tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rates {
    pub input: f64,
    pub cached: f64,
    pub cache_write: f64,
    pub output: f64,
}

/// Other rates once a request reads more than `over` tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Long {
    #[serde(flatten)]
    pub rates: Rates,
    pub over: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Price {
    #[serde(flatten)]
    pub rates: Rates,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long: Option<Long>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Model {
    pub id: String,
    pub label: String,
    /// Tokens that the model can read at once.
    pub context: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output: Option<u64>,
    /// None: not known, so its cost is not either.
    pub price: Option<Price>,
    /// What the provider's model list says it accepts (Anthropic).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adaptive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<bool>,
    /// Whether it can look at pictures, when the provider or an admin says so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    /// A picture that the person added; its data is stored apart.
    Image {
        id: String,
    },
    Text {
        text: String,
    },
    /// What the AI says between steps.
    Note {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

/// `input` counts only tokens that were not read from or written to the cache.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub cached: u64,
    pub cache_write: u64,
    pub output: u64,
}

/* What Serve knows: made from the lists of the Node server */

/// List prices, as the providers published them in December 2026. An admin can change them on the AI page.
static KNOWN: LazyLock<HashMap<String, HashMap<String, Model>>> = LazyLock::new(|| {
    let mut all: HashMap<String, HashMap<String, Value>> = serde_json::from_str(include_str!("../../data/ai/models.json")).expect("the file is JSON");
    all.iter_mut().map(|(kind, models)| (kind.clone(), models.drain().map(|(id, m)| (id, serde_json::from_value(m).expect("a model"))).collect())).collect()
});

#[derive(Deserialize)]
pub struct Prompt {
    pub system: String,
    /// Asks for a summary that replaces a long chat.
    pub summary: String,
    /// The instructions that name a chat.
    pub title: String,
    pub tools: Vec<Tool>,
}

pub fn prompt() -> &'static Prompt {
    static ALL: LazyLock<Prompt> = LazyLock::new(|| serde_json::from_str(include_str!("../../data/ai/prompt.json")).expect("the file is JSON"));
    &ALL
}

/// Fills in what Serve knows about a model that the provider listed. Dated ids (…-20260401) are the same model.
pub fn describe(kind: &str, mut m: Model) -> Model {
    static DATED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-(\d{8}|\d{4}-\d{2}-\d{2})$").expect("the pattern is valid"));
    if kind == "ollama" {
        // It runs on their own machine. Ollama does not say how much it reads at once: this is what its guide advises for agents.
        m.context = if m.context == 0 { 64_000 } else { m.context };
        m.price = Some(Price { rates: Rates { input: 0.0, cached: 0.0, cache_write: 0.0, output: 0.0 }, long: None });
    } else {
        let known = KNOWN.get(kind).and_then(|k| k.get(&m.id).or_else(|| k.get(DATED.replace(&m.id, "").as_ref())));
        if let Some(k) = known {
            if m.label.is_empty() {
                m.label.clone_from(&k.label);
            }
            m.context = if m.context == 0 { k.context } else { m.context };
            m.max_output = m.max_output.or(k.max_output);
            m.price = m.price.or_else(|| k.price.clone());
        }
        m.context = if m.context == 0 { 128_000 } else { m.context };
    }
    if m.label.is_empty() {
        m.label.clone_from(&m.id);
    }
    m
}

/// What a new connection starts with.
pub fn first_models(kind: &str, listed: &[Model]) -> Vec<Model> {
    let best: &[&str] = match kind {
        "anthropic" => &["claude-opus-5-6", "claude-sonnet-5-6", "claude-haiku-5-5"],
        "openai" => &["gpt-6.2-sol", "gpt-6.3-astra", "gpt-6.1-terra", "gpt-6-luna"],
        "deepseek" => &["deepseek-v4-pro", "deepseek-flash"],
        _ => &[],
    };
    let first: Vec<Model> = best.iter().filter_map(|id| listed.iter().find(|m| m.id == *id).cloned()).collect();
    if first.is_empty() { listed.iter().take(5).cloned().collect() } else { first }
}

/// Whether a model can look at pictures: what its provider says, else what is known by its name.
pub fn sees_pictures(kind: &str, m: &Model) -> bool {
    m.images.unwrap_or_else(|| match kind {
        "anthropic" => true,
        "openai" => {
            let id = m.id.as_str();
            let gpt = id.strip_prefix("gpt-").is_some_and(|v| v.starts_with(|c: char| ('5'..='9').contains(&c)) || ["4o", "4.1", "4-turbo"].iter().any(|n| v.starts_with(n)));
            let o = id.strip_prefix('o').is_some_and(|v| v.starts_with(|c: char| ('4'..='9').contains(&c)) || (v.starts_with('3') && !v.starts_with("3-mini")));
            gpt || o
        }
        "deepseek" => m.id == "deepseek-flash" || m.id.contains("vision"),
        _ => false,
    })
}

/* What it costs */

/// Tokens into dollars; None without a price.
pub fn cost(price: Option<&Price>, t: Tokens) -> Option<f64> {
    let p = price?;
    let r = p.long.as_ref().filter(|l| t.input + t.cached + t.cache_write > l.over).map_or(&p.rates, |l| &l.rates);
    #[expect(clippy::cast_precision_loss, reason = "no request has that many tokens")]
    let of = |n: u64, rate: f64| n as f64 * rate;
    Some((of(t.input, r.input) + of(t.cached, r.cached) + of(t.cache_write, r.cache_write) + of(t.output, r.output)) / 1_000_000.0)
}

pub fn month_start(now: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0).single().unwrap_or(now)
}

async fn spent_this_month(db: &PgPool, organization_id: &str) -> sqlx::Result<f64> {
    sqlx::query_scalar("select coalesce(sum(cost), 0)::float8 from ai_usage where organization_id = $1 and created_at >= $2")
        .bind(organization_id)
        .bind(month_start(Utc::now()))
        .fetch_one(db)
        .await
}

/// Why the organization's limit stops the next request.
fn limit_reason(limit: Option<f64>, spent: f64, m: &Model) -> Option<String> {
    let limit = limit?;
    if m.price.is_none() {
        return Some(format!("{} has no price, so Serve cannot hold it to your organization's monthly limit. Pick another model, or ask an admin to enter its price.", m.label));
    }
    // ponytail: checked before each request, so the last one can go a little over.
    (spent >= limit).then(|| format!("Your organization reached its limit of ${limit:.2} for this month. An admin can raise it in Integrations → AI providers."))
}

/// Whether the limit lets a request go: the reason when it does not.
async fn over_limit(db: &PgPool, organization_id: &str, m: &Model) -> sqlx::Result<Option<String>> {
    let limit = chats::Settings::of(db, organization_id).await?.monthly_limit;
    if limit.is_none() {
        return Ok(None);
    }
    Ok(limit_reason(limit, spent_this_month(db, organization_id).await?, m))
}

async fn record_usage(db: &PgPool, chat: &chats::Chat, provider: &str, m: &Model, t: Tokens) -> sqlx::Result<()> {
    let n = |v: u64| i32::try_from(v).unwrap_or(i32::MAX);
    sqlx::query(
        "insert into ai_usage (id, organization_id, user_id, chat_id, provider, model, input_tokens, cached_tokens, cache_write_tokens, output_tokens, cost)
         values ($1, $2, $3, (select id from ai_chat where id = $4), $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(new_id())
    .bind(&chat.organization_id)
    .bind(&chat.user_id)
    .bind(&chat.id)
    .bind(provider)
    .bind(&m.id)
    .bind(n(t.input))
    .bind(n(t.cached))
    .bind(n(t.cache_write))
    .bind(n(t.output))
    .bind(cost(m.price.as_ref(), t))
    .execute(db)
    .await
    .map(|_| ())
}

/// What the AI page shows. Keys never leave the server.
pub async fn settings_page(app: &App, me: &Member) -> sqlx::Result<Value> {
    let db = &app.db;
    let providers: Vec<Value> = chats::Provider::all(db, &me.org.id)
        .await?
        .into_iter()
        .map(|p| {
            json!({
                "id": p.id, "kind": p.kind, "name": p.name, "baseUrl": p.base_url, "allowPrivate": p.allow_private, "enabled": p.enabled,
                "models": p.models, "createdAt": p.created_at, "updatedAt": p.updated_at, "hasKey": p.api_key.is_some(),
            })
        })
        .collect();
    let people: Value = sqlx::query_scalar(
        "select coalesce(json_agg(t), '[]') from (
           select a.user_id as \"userId\", u.name, sum(a.input_tokens::bigint + a.cached_tokens + a.cache_write_tokens + a.output_tokens)::float8 as tokens,
             coalesce(sum(a.cost), 0) as cost, count(*) filter (where a.cost is null) as unpriced
           from ai_usage a left join \"user\" u on u.id = a.user_id where a.organization_id = $1 and a.created_at >= $2
           group by a.user_id, u.name order by coalesce(sum(a.cost), 0) desc) t",
    )
    .bind(&me.org.id)
    .bind(month_start(Utc::now()))
    .fetch_one(db)
    .await?;
    Ok(json!({ "providers": providers, "settings": chats::Settings::of(db, &me.org.id).await?, "people": people, "isInstanceAdmin": me.is_instance_admin }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(id: &str) -> Model {
        Model { id: id.into(), ..Model::default() }
    }

    #[test]
    fn models_are_known() {
        let m = describe("anthropic", named("claude-opus-5-6-20261101"));
        assert_eq!((m.label.as_str(), m.context, m.price.unwrap().rates.output), ("Claude Opus 5.6", 1_000_000, 20.0));
        let m = describe("compatible", named("x/y"));
        assert_eq!((m.label.as_str(), m.context, m.price), ("x/y", 128_000, None));
        assert_eq!(describe("ollama", named("qwen")).context, 64_000);
        assert_eq!(first_models("openai", &[named("a"), named("gpt-6-luna")])[0].id, "gpt-6-luna");
        for (id, sees) in [("gpt-4o", true), ("gpt-4", false), ("gpt-6-sol", true), ("o3", true), ("o3-mini", false), ("o4-mini", true)] {
            assert_eq!(sees_pictures("openai", &named(id)), sees, "{id}");
        }
    }

    #[test]
    fn costs() {
        let haiku = describe("anthropic", named("claude-haiku-5-5"));
        let t = Tokens { input: 100_000, output: 1_000_000, ..Tokens::default() };
        assert!((cost(haiku.price.as_ref(), t).unwrap() - 0.51).abs() < 1e-9);
        assert!((cost(haiku.price.as_ref(), Tokens { cached: 1, ..t }).unwrap() - 2.55).abs() < 1e-6);
        assert!(
            limit_reason(Some(5.0), 5.0, &haiku).unwrap().contains("$5.00") && limit_reason(None, 9.0, &haiku).is_none() && limit_reason(Some(1.0), 0.0, &named("a")).is_some()
        );
        // As it is stored: an unknown price is null, unknown abilities are left out.
        assert_eq!(serde_json::json!(describe("compatible", named("a"))), serde_json::json!({ "id": "a", "label": "a", "context": 128_000, "price": null }));
    }
}
