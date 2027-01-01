//! Newer images. For what a service runs from a registry: whether there is another build of the same tag (security
//! fixes: an update pulls it), and whether a higher version is out. Images that Serve builds are not looked at.

use std::collections::{BTreeMap, HashSet};

use bollard::{Docker, auth::DockerCredentials};
use chrono::Utc;
use futures_util::future::join_all;
use serde_json::{Value, json};

use super::{build_note, is_moving, newer, newest, numbers, replace, small_update, split};
use crate::{
    Shared,
    dashboard::Service,
    databases::{engines::engine, plan},
    deploy::{Run, image::pull_login},
    docker,
    docker::registries::{self, Registry},
    notify::{Event, notify_later},
};

struct Image {
    reference: String,
    /// Which part of a stack runs it.
    part: Option<String>,
    login: Option<DockerCredentials>,
    /// Databases: the versions Serve offers.
    versions: Option<Vec<String>>,
}

async fn images_of(app: &Shared, s: &Service) -> anyhow::Result<Vec<Image>> {
    let one = |reference: String| Image { reference, part: None, login: None, versions: None };
    match s.r#type.as_str() {
        "database" => {
            let cfg = s.database();
            let own = cfg["image"].as_str().is_some_and(|i| !i.trim().is_empty());
            let versions = engine(cfg["engine"].as_str().unwrap_or_default()).filter(|_| !own).map(|e| e.versions.clone());
            Ok(vec![Image { versions, ..one(plan::image(cfg)) }])
        }
        "app" if s.source()["type"] == "image" => {
            let image = s.source()["image"].as_str().unwrap_or_default();
            let full = if image.contains(':') || image.contains('@') { image.to_owned() } else { format!("{image}:latest") };
            Ok(vec![Image { login: pull_login(&Run::quiet(app), &s.organization_id, s.source()).await?, ..one(full) }])
        }
        "compose" => {
            // Those the last deployment pulled.
            let last: Option<Value> = sqlx::query_scalar(
                "select compose_snapshot from deployment where service_id = $1 and status = 'success' and compose_snapshot is not null order by created_at desc limit 1",
            )
            .bind(&s.id)
            .fetch_optional(&app.db)
            .await?;
            let all = last.as_ref().and_then(|l| l["images"].as_object());
            let pulled = all.into_iter().flatten().filter(|(_, i)| i["digest"].as_str().is_some_and(|d| !d.is_empty()));
            Ok(pulled.map(|(name, i)| Image { part: Some(name.clone()), ..one(i["ref"].as_str().unwrap_or_default().into()) }).collect())
        }
        _ => Ok(Vec::new()),
    }
}

/// The builds that run, by part of the stack.
async fn running(d: &Docker, s: &Service) -> anyhow::Result<BTreeMap<Option<String>, HashSet<String>>> {
    let mut out: BTreeMap<Option<String>, HashSet<String>> = BTreeMap::new();
    for c in docker::of_service(d, &s.id, false).await? {
        let part = c.labels.filter(|_| s.r#type == "compose").and_then(|mut l| l.remove("com.docker.compose.service"));
        let digests = out.entry(part).or_default();
        if let Ok(i) = d.inspect_image(&c.image_id.unwrap_or_default()).await {
            digests.extend(i.repo_digests.unwrap_or_default().iter().filter_map(|r| r.split_once('@')).map(|(_, d)| d.to_owned()));
        }
    }
    Ok(out)
}

/// The build a registry has for a tag now.
async fn digest(d: &Docker, reference: &str, login: Option<&DockerCredentials>) -> anyhow::Result<String> {
    let found = d.inspect_registry_image(reference, login.cloned()).await.map_err(|e| anyhow::anyhow!(docker::reason(&e)))?;
    found.descriptor.digest.ok_or_else(|| anyhow::anyhow!("it has no digest"))
}

fn without_suffix(tag: &str) -> &str {
    tag.strip_suffix(super::suffix(tag)).unwrap_or(tag)
}

/// The small update that is safe without a question: never one above what the project calls latest, which is often
/// a test release. True: the image is on that, or gets there with it, so anything higher is not out yet.
async fn safe<F: Future<Output = Option<String>>>(image: &str, current: &str, tags: &[String], digest_of: impl Fn(String) -> F) -> (Option<String>, bool) {
    let latest = if tags.iter().any(|t| t == "latest") { digest_of("latest".into()).await } else { None };
    let highest = small_update(image, current, tags);
    let Some(latest) = latest else { return (highest, false) };
    let mut left = tags.to_vec();
    let mut tag = highest.clone();
    // Test releases are rarely more than some versions ahead.
    for _ in 0..8 {
        let Some(t) = tag else { break };
        if digest_of(without_suffix(&t).into()).await.as_ref() == Some(&latest) {
            return (Some(t), true);
        }
        left.retain(|x| *x != t);
        tag = small_update(image, current, &left);
    }
    if digest_of(without_suffix(current).into()).await == Some(latest) {
        return (None, true);
    }
    // Latest is on another line: the end of this one is out. Else nobody can tell.
    let above = newer(current, tags);
    (highest.filter(|h| above.is_some_and(|a| a != *h)), false)
}

fn owner(image: &str) -> &str {
    image.rsplit_once('/').map_or(image, |(o, _)| o)
}

/// Looks at one service, keeps what was found, and tells about what was not told before.
pub async fn check(app: &Shared, id: &str) -> anyhow::Result<()> {
    let Some(s) = Service::load(&app.db, id).await?.filter(|s| s.parent_service_id.is_none()) else { return Ok(()) };
    let images = images_of(app, &s).await?;
    if images.is_empty() {
        sqlx::query("update service set image_check = null where id = $1 and image_check is not null").bind(id).execute(&app.db).await?;
        return Ok(());
    }
    let m = app.machine(&s.server_id).await?;
    let d = &m.docker;
    let running = running(d, &s).await?;
    let saved = match s.source()["registryId"].as_str().filter(|r| !r.is_empty() && s.source()["type"] == "image") {
        Some(id) => Registry::find(&app.db, &s.organization_id, id).await?,
        None => None,
    };
    let is_root = crate::common::settings::root_organization(&app.db).await?.as_ref() == Some(&s.organization_id);
    let mut found: Vec<Value> = Vec::new();
    let mut tags_of: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for i in &images {
        let (name, tag) = split(&i.reference);
        // One with a digest never changes.
        let pinned = i.reference.contains('@');
        let runs = running.get(&i.part).cloned().unwrap_or_default();
        let (mut now, mut error, mut version) = (None, None, None);
        if !pinned && !runs.is_empty() {
            match digest(d, &i.reference, i.login.as_ref()).await {
                Ok(d) => now = Some(d),
                Err(e) => error = Some(format!("The registry did not answer for {}: {}", i.reference, format!("{e:#}").lines().next().unwrap_or_default())),
            }
        }
        // Tags cannot be listed everywhere: then there is no higher version to tell of.
        if !pinned && let Ok(tags) = registries::tags(app, saved.as_ref().filter(|_| i.login.is_some()), &i.reference, is_root).await {
            let tags: Vec<String> = tags.into_iter().map(|t| t.name).collect();
            let offered: Vec<String> = tags.iter().filter(|t| i.versions.as_ref().is_none_or(|v| v.contains(t))).cloned().collect();
            version = newer(tag, &offered);
            tags_of.insert(i.reference.clone(), tags);
        }
        let newer_build = now.as_ref().is_some_and(|d| !runs.contains(d));
        let mut one = json!({ "ref": i.reference, "composeService": i.part, "newerBuild": newer_build, "digest": now, "newerVersion": version, "error": error });
        if newer_build && is_moving(tag) {
            // Which version it was, and which it is now: the versions with the same builds.
            let all = newest(tag, tags_of.get(&i.reference).map_or(&[][..], Vec::as_slice), 12);
            let refs: Vec<String> = all.iter().map(|t| format!("{name}:{t}")).collect();
            let digests = join_all(refs.iter().map(|r| digest(d, r, i.login.as_ref())).collect::<Vec<_>>()).await;
            let digests: Vec<Option<String>> = digests.into_iter().map(Result::ok).collect();
            let with = |fits: &dyn Fn(&String) -> bool| {
                let mut same: Vec<&String> = all.iter().zip(&digests).filter(|(_, d)| d.as_ref().is_some_and(fits)).map(|(t, _)| t).collect();
                // As exact as the tags say it.
                same.sort_by(|a, b| numbers(b).len().cmp(&numbers(a).len()).then(a.len().cmp(&b.len())));
                same.first().map(|t| (*t).clone())
            };
            one["from"] = json!(with(&|d| runs.contains(d)));
            one["to"] = json!(with(&|d| Some(d) == now.as_ref()));
        }
        found.push(one);
    }
    small_updates(d, &s, &mut found, &tags_of).await;

    let known: Vec<String> = found
        .iter()
        .filter(|i| i["newerBuild"] == true || i["newerVersion"].is_string())
        .map(|i| {
            let build = i["digest"].as_str().filter(|_| i["newerBuild"] == true).unwrap_or_default();
            format!("{}|{build}|{}", i["ref"].as_str().unwrap_or_default(), i["newerVersion"].as_str().unwrap_or_default())
        })
        .collect();
    let known = known.join(",");
    let before = s.image_check.as_ref().and_then(|c| c["notified"].as_str()).map(str::to_owned);
    let mut saved = json!({ "checkedAt": crate::instance::now_iso(), "images": found });
    if let Some(told) = Some(&known).filter(|k| !k.is_empty()).or(before.as_ref()) {
        saved["notified"] = json!(told);
    }
    sqlx::query("update service set image_check = $2 where id = $1").bind(id).bind(&saved).execute(&app.db).await?;
    if !known.is_empty() && Some(&known) != before.as_ref() {
        let e = Event {
            ok: true,
            title: format!("Image updates for {}", s.name),
            body: found.iter().flat_map(news).collect::<Vec<_>>().join("\n"),
            url: Some(s.href()),
            service_id: Some(s.id.clone()),
            ..Event::default()
        };
        notify_later(app, s.organization_id.clone(), "service.image-update", e);
    }
    Ok(())
}

/// Versions that Serve can write into a stack's file. Parts of one app (server and worker) go together or not.
async fn small_updates(d: &Docker, s: &Service, found: &mut [Value], tags_of: &BTreeMap<String, Vec<String>>) {
    let content = s.compose.as_ref().filter(|c| s.r#type == "compose" && c["mode"] != "git").and_then(|c| c["content"].as_str()).unwrap_or_default();
    let refs: Vec<String> = found.iter().map(|i| i["ref"].as_str().unwrap_or_default().to_owned()).collect();
    let together = |a: &str, b: &str| split(a).1 == split(b).1 && owner(split(a).0) == owner(split(b).0);
    for (at, reference) in refs.iter().enumerate() {
        if reference.contains('@') || !found[at]["newerVersion"].is_string() || replace(content, reference, "x") == content {
            continue;
        }
        let (name, tag) = split(reference);
        let parts: Vec<&String> = refs.iter().filter(|r| together(r, reference)).collect();
        let shared: Vec<String> =
            tags_of.get(reference).into_iter().flatten().filter(|t| parts.iter().all(|p| tags_of.get(*p).is_some_and(|all| all.contains(t)))).cloned().collect();
        let (small, is_newest) = safe(name, tag, &shared, |t| async move { digest(d, &format!("{name}:{t}"), None).await.ok() }).await;
        if is_newest {
            found[at]["newerVersion"] = json!(small);
        }
        found[at]["smallUpdate"] = json!(small);
    }
    let alone: Vec<usize> =
        (0..refs.len()).filter(|&at| (0..refs.len()).any(|other| together(&refs[other], &refs[at]) && found[other]["smallUpdate"] != found[at]["smallUpdate"])).collect();
    for at in alone {
        found[at]["smallUpdate"] = Value::Null;
    }
}

fn news(i: &Value) -> Vec<String> {
    let reference = i["ref"].as_str().unwrap_or_default();
    let name = i["composeService"].as_str().map_or_else(|| reference.to_owned(), |s| format!("{s} ({reference})"));
    let small = i["smallUpdate"].as_str();
    let mut out = Vec::new();
    if i["newerBuild"] == true {
        out.push(format!("A newer build of {name} ({}): Update image pulls it.", build_note(i)));
    }
    if let Some(v) = small {
        out.push(format!("Version {v} of {name} is out: Update image installs it."));
    }
    if let Some(v) = i["newerVersion"].as_str().filter(|v| Some(*v) != small) {
        out.push(format!("Version {v} of {name} is out."));
    }
    out
}

/// Services nobody looked at for a day, a few at a time: registries count requests.
pub async fn check_due(app: &Shared) -> anyhow::Result<()> {
    let ids: Vec<String> = sqlx::query_scalar(
        "select id from service where parent_service_id is null and (type <> 'app' or source->>'type' = 'image')
           and (image_check is null or (image_check->>'checkedAt')::timestamptz <= $1) order by image_check->>'checkedAt' nulls first limit 25",
    )
    .bind(Utc::now() - chrono::TimeDelta::days(1))
    .fetch_all(&app.db)
    .await?;
    let mut failed = Vec::new();
    for id in ids {
        if let Err(e) = check(app, &id).await {
            failed.push(format!("{id}: {e:#}"));
        }
    }
    if failed.is_empty() { Ok(()) } else { anyhow::bail!(failed.join("; ")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(all: &str) -> Vec<String> {
        all.split(' ').map(str::to_owned).collect()
    }

    #[tokio::test]
    async fn updates_that_are_safe() {
        let of = |pairs: &'static [(&'static str, &'static str)]| move |t: String| async move { pairs.iter().find(|(n, _)| *n == t).map(|(_, d)| (*d).to_owned()) };
        // 1.6 is a test release: latest is 1.5.
        let all = tags("1.4 1.5 1.6 latest");
        assert_eq!(safe("a", "1.4", &all, of(&[("latest", "x"), ("1.5", "x"), ("1.6", "y")])).await, (Some("1.5".into()), true));
        assert_eq!(safe("a", "1.5", &all, of(&[("latest", "x"), ("1.5", "x"), ("1.6", "y")])).await, (None, true));
        assert_eq!(safe("a", "1.4", &tags("1.4 1.5"), of(&[])).await, (Some("1.5".into()), false));
        // Latest is a new main version: this line is out.
        assert_eq!(safe("a", "1.4", &tags("1.4 1.5 2.0 latest"), of(&[("latest", "z")])).await, (Some("1.5".into()), false));
        assert_eq!(safe("a", "1.4", &tags("1.4 1.5 latest"), of(&[("latest", "z")])).await, (None, false));
    }
}
