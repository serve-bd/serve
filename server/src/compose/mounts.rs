//! The storage of a stack's services, read from and written back to its compose file, which stays the source of
//! truth. Only the lines that change are written; comments and all else stay as they are.

use std::collections::HashSet;

use anyhow::{anyhow, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use yamlpatch::{Op, Patch, apply_yaml_patches};
use yamlpath::{Document, Route};

use super::{short_parts, yaml};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum Mount {
    /// A named volume of the stack: data:/var/lib/app.
    Volume {
        source: String,
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read_only: Option<bool>,
    },
    /// A path on the server.
    Bind {
        source: String,
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read_only: Option<bool>,
        /// "file": one that exists, written so that Docker makes no folder in its place.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_type: Option<String>,
    },
    /// A file whose text is in the compose file, under `configs`.
    File { name: String, target: String, content: String },
    /// Anything else. It is kept as written, and named by its place.
    Other { from: String, index: usize, target: String, label: String },
}

/// Compose fills in variables in the text of a config: a $ that is one is written $$.
fn escaped(text: &str) -> String {
    text.replace('$', "$$")
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

fn short(raw: &str, index: usize) -> Mount {
    let parts = short_parts(raw);
    let other = |target: &str, label: String| Mount::Other { from: "volumes".into(), index, target: target.into(), label };
    let [source, target, rest @ ..] = parts.as_slice() else { return other(raw, "Anonymous volume".into()) };
    let mode = rest.first().copied().unwrap_or_default();
    let modes: Vec<&str> = mode.split(',').filter(|m| !m.is_empty()).collect();
    if source.contains('$') {
        return other(target, format!("Path from a variable ({source})"));
    }
    if modes.iter().any(|m| !matches!(*m, "ro" | "rw")) {
        return other(target, format!("{source} with options ({mode})"));
    }
    let (source, target, read_only) = ((*source).to_owned(), (*target).to_owned(), modes.contains(&"ro").then_some(true));
    if source.starts_with(['/', '.', '~']) { Mount::Bind { source, target, read_only, host_type: None } } else { Mount::Volume { source, target, read_only } }
}

fn long(v: &Map<String, Value>, index: usize) -> Mount {
    let get = |k: &str| v.get(k).unwrap_or(&Value::Null);
    let (target, source) = (text_of(get("target")), get("source").as_str().unwrap_or_default().to_owned());
    let read_only = (get("read_only") == true).then_some(true);
    let kind = get("type").as_str().unwrap_or_default();
    // How a file of the server is written here.
    let is_file = *get("bind") == json!({ "create_host_path": false });
    let has_more = v.keys().any(|k| !matches!(k.as_str(), "type" | "source" | "target" | "read_only") && !(k == "bind" && is_file));
    if !has_more && !source.is_empty() && !source.contains('$') {
        match kind {
            "volume" if get("bind").is_null() => return Mount::Volume { source, target, read_only },
            "bind" => return Mount::Bind { source, target, read_only, host_type: is_file.then(|| "file".to_owned()) },
            _ => {}
        }
    }
    let label = if kind == "tmpfs" { "Temporary (tmpfs)".into() } else { format!("{} mount", if kind.is_empty() { "mount" } else { kind }) };
    Mount::Other { from: "volumes".into(), index, target, label }
}

fn config(c: &Value, index: usize, all: &Value) -> Mount {
    let name = c.as_str().map_or_else(|| text_of(&c["source"]), str::to_owned);
    let target = c["target"].as_str().map_or_else(|| format!("/{name}"), str::to_owned);
    let is_plain = c.as_object().is_none_or(|o| o.keys().all(|k| k == "source" || k == "target"));
    let own = &all[&name];
    match own["content"].as_str() {
        Some(content) if is_plain => Mount::File { name, target, content: content.replace("$$", "$") },
        _ => {
            let label = if own["file"].is_null() { "Config".into() } else { format!("Config file ({})", text_of(&own["file"])) };
            Mount::Other { from: "configs".into(), index, target, label }
        }
    }
}

fn list<'a>(service: &'a Value, key: &str) -> &'a [Value] {
    service[key].as_array().map_or(&[], Vec::as_slice)
}

fn mounts_of(service: &Value, configs: &Value) -> Vec<Mount> {
    let volumes = list(service, "volumes").iter().enumerate().filter_map(|(i, v)| match v {
        Value::String(s) => Some(short(s, i)),
        Value::Object(o) => Some(long(o, i)),
        _ => None,
    });
    volumes.chain(list(service, "configs").iter().enumerate().map(|(i, c)| config(c, i, configs))).collect()
}

fn parsed(content: &str) -> anyhow::Result<Value> {
    if let Some(why) = yaml::problem(content) {
        bail!(why);
    }
    Ok(yaml::parse_any(content)?.into())
}

/// The storage of every service of a file: [{ service, mounts }].
pub fn read(content: &str) -> anyhow::Result<Value> {
    let file = parsed(content)?;
    Ok(file["services"].as_object().into_iter().flatten().map(|(name, s)| json!({ "service": name, "mounts": mounts_of(s, &file["configs"]) })).collect())
}

/// What is wrong with some, before they are written.
pub fn problems(mounts: &[Mount]) -> Vec<String> {
    let name = Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,62}$").expect("the pattern is valid");
    let (mut out, mut targets, mut names) = (Vec::new(), HashSet::new(), HashSet::new());
    for m in mounts {
        let (Mount::Volume { target, .. } | Mount::Bind { target, .. } | Mount::File { target, .. } | Mount::Other { target, .. }) = m;
        if !target.starts_with('/') {
            out.push(format!("\"{}\" is not an absolute path in the container", if target.is_empty() { "(empty)" } else { target }));
        } else if !targets.insert(target) {
            out.push(format!("{target} is mounted twice"));
        }
        match m {
            Mount::Volume { source, .. } if !name.is_match(source) => out.push(format!("\"{source}\" is not a valid volume name (letters, digits, . _ -)")),
            Mount::Bind { source, .. } if !["/", "./", "../", "~"].iter().any(|p| source.starts_with(p)) => {
                out.push(format!("\"{source}\" must be an absolute path on the server"))
            }
            Mount::File { name: n, .. } if !name.is_match(n) => out.push(format!("\"{n}\" is not a valid file name (letters, digits, . _ -)")),
            Mount::File { name: n, .. } if !names.insert(n) => out.push(format!("The file name {n} is used twice")),
            _ => {}
        }
    }
    out
}

/* Writing */

/// A file that is changed in places, and what it has to say in the end.
struct Edit {
    doc: Document,
    /// The same changes made to its values. The text is good when it reads as this.
    wanted: Value,
}

const HOLDER: &str = "x-serve-place";
const HARD: &str = "The storage of this file cannot be changed here. Edit the compose file itself.";

fn route<'a>(path: &[&'a str]) -> Route<'a> {
    Route::default().with_keys(path.iter().map(|k| (*k).into()))
}

impl Edit {
    fn patch(&mut self, route: Route<'_>, operation: Op<'_>) -> anyhow::Result<()> {
        self.doc = apply_yaml_patches(&self.doc, &[Patch { route, operation }]).map_err(|e| anyhow!(e))?;
        Ok(())
    }

    fn has(&self, path: &[&str]) -> bool {
        self.doc.query_exists(&route(path))
    }

    fn at(&mut self, path: &[&str]) -> &mut Value {
        path.iter().fold(&mut self.wanted, |v, k| &mut v[*k])
    }

    /// Writes one word in the place of a text. The library leaves the end of some texts behind when it removes them.
    fn blank(&mut self, config: &str, word: &str) -> anyhow::Result<bool> {
        let path = ["configs", config, "content"];
        let Ok(Some(feature)) = self.doc.query_exact(&route(&path)) else { return Ok(false) };
        let (from, to) = feature.location.byte_span;
        let mut text = self.doc.source().to_owned();
        text.replace_range(from..to, word);
        self.doc = Document::new(text)?;
        self.at(&path[..2])["content"] = word.into();
        Ok(true)
    }

    fn remove(&mut self, path: &[&str]) -> anyhow::Result<()> {
        if path.first() == Some(&"configs") {
            let all: Vec<String> = self.wanted["configs"].as_object().into_iter().flatten().map(|(k, _)| k.clone()).collect();
            for name in all.iter().filter(|n| path.get(1).is_none_or(|p| p == n)) {
                self.blank(name, "x")?;
            }
        }
        if self.has(path) {
            self.patch(route(path), Op::Remove)?;
        }
        let (last, above) = path.split_last().ok_or_else(|| anyhow!(HARD))?;
        if let Some(o) = self.at(above).as_object_mut() {
            o.shift_remove(*last);
        }
        Ok(())
    }

    fn set(&mut self, path: &[&str], value: &Value) -> anyhow::Result<()> {
        let (last, above) = path.split_last().ok_or_else(|| anyhow!(HARD))?;
        let add = |key: &str, value: &Value| anyhow::Ok(Op::Add { key: key.to_owned(), value: yaml_serde::to_value(value)? });
        // One that is alone in its mapping cannot go first, as nothing would be left to add to: another holds the place.
        let holds = self.has(path) && self.at(above).as_object().is_some_and(|o| o.len() == 1);
        if holds {
            self.patch(route(above), add(HOLDER, &Value::Null)?)?;
        }
        self.remove(path)?;
        self.patch(route(above), add(last, value)?)?;
        if holds {
            self.patch(route(above).with_key(HOLDER), Op::Remove)?;
        }
        self.at(above)[*last] = value.clone();
        Ok(())
    }

    /// Makes a list of `kept` of its entries, by their place, and `new` ones behind them.
    fn list(&mut self, path: &[&str], kept: &HashSet<usize>, new: &[Value]) -> anyhow::Result<()> {
        let old = self.at(path).as_array().cloned().unwrap_or_default();
        let all: Vec<Value> = old.iter().enumerate().filter(|(i, _)| kept.contains(i)).map(|(_, v)| v.clone()).chain(new.iter().cloned()).collect();
        if all.is_empty() {
            return self.remove(path);
        }
        if all == old {
            return Ok(());
        }
        // Entry by entry, so that comments stay. A list on one line, or one of an anchor, is written anew.
        let before = self.doc.clone();
        let mut in_place = || -> anyhow::Result<()> {
            anyhow::ensure!(!kept.is_empty(), "nothing stays");
            for v in new {
                self.patch(route(path), Op::Append { value: yaml_serde::to_value(v)? })?;
            }
            for i in (0..old.len()).rev().filter(|i| !kept.contains(i)) {
                self.patch(route(path).with_key(i), Op::Remove)?;
            }
            let is = path.iter().fold(&Value::from(yaml::parse_any(self.doc.source())?), |v, k| &v[*k]) == &json!(all);
            anyhow::ensure!(is, "it reads in another way");
            Ok(())
        };
        if in_place().is_err() {
            self.doc = before;
            return self.set(path, &json!(all));
        }
        *self.at(path) = json!(all);
        Ok(())
    }
}

/// Puts a text where `place` stands: as a block, which people can read, or in quotes where a block cannot have it. (The
/// library drops the empty lines of a text.)
fn put(source: &str, place: &str, text: &str) -> String {
    let is_block = !text.trim().is_empty() && !text.starts_with([' ', '\n', '\t']) && !text.ends_with("\n\n") && !text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t'));
    let quoted = || json!(text).to_string();
    let mut out = String::with_capacity(source.len() + text.len());
    for line in source.split_inclusive('\n') {
        let alone = line.trim_end().strip_suffix(place).filter(|l| l.ends_with(": ") && !l.contains(['{', '[']));
        match alone {
            Some(before) if is_block => {
                let indent = " ".repeat(before.len() - before.trim_start().len() + 2);
                out += &format!("{before}{}\n", if text.ends_with('\n') { "|" } else { "|-" });
                text.lines().for_each(|l| out += &if l.is_empty() { "\n".to_owned() } else { format!("{indent}{l}\n") });
            }
            _ => out += &line.replace(&format!("\"{place}\""), &quoted()).replace(place, &quoted()),
        }
    }
    out
}

/// Replaces one service's storage. New volumes and files get an entry at the top of the file; those that nothing uses any
/// more go, unless they have settings.
pub fn write(content: &str, service: &str, mounts: &[Mount]) -> anyhow::Result<String> {
    let wrong = problems(mounts);
    if !wrong.is_empty() {
        bail!(wrong.join("; "));
    }
    let file = parsed(content)?;
    if !file["services"].is_object() {
        bail!("The compose file has no services.");
    }
    let own = &file["services"][service];
    if !own.is_object() {
        bail!("The compose file has no service {service}.");
    }
    let (mut volumes, mut configs) = ((HashSet::new(), Vec::new()), (HashSet::new(), Vec::new()));
    for m in mounts {
        match m {
            Mount::Bind { source, target, read_only, host_type } if host_type.as_deref() == Some("file") => {
                let mut v = json!({ "type": "bind", "source": source, "target": target });
                if *read_only == Some(true) {
                    v["read_only"] = true.into();
                }
                v["bind"] = json!({ "create_host_path": false });
                match list(own, "volumes").iter().enumerate().find(|(i, o)| **o == v && !volumes.0.contains(i)) {
                    Some((i, _)) => drop(volumes.0.insert(i)),
                    None => volumes.1.push(v),
                }
            }
            Mount::Volume { source, target, read_only } | Mount::Bind { source, target, read_only, .. } => {
                let text = json!(format!("{source}:{target}{}", if *read_only == Some(true) { ":ro" } else { "" }));
                match list(own, "volumes").iter().enumerate().find(|(i, o)| **o == text && !volumes.0.contains(i)) {
                    Some((i, _)) => drop(volumes.0.insert(i)),
                    None => volumes.1.push(text),
                }
            }
            Mount::File { name, target, .. } => {
                let v = json!({ "source": name, "target": target });
                match list(own, "configs").iter().enumerate().find(|(i, o)| **o == v && !configs.0.contains(i)) {
                    Some((i, _)) => drop(configs.0.insert(i)),
                    None => configs.1.push(v),
                }
            }
            Mount::Other { from, index, .. } => {
                let (key, kept) = if from == "configs" { ("configs", &mut configs.0) } else { ("volumes", &mut volumes.0) };
                if *index < list(own, key).len() {
                    kept.insert(*index);
                }
            }
        }
    }
    let hard = |e: anyhow::Error| {
        tracing::debug!("A compose file could not be changed in place: {e:#}");
        anyhow!(HARD)
    };
    let mut e = Edit { doc: Document::new(content).map_err(|e| hard(e.into()))?, wanted: file.clone() };
    e.list(&["services", service, "volumes"], &volumes.0, &volumes.1).map_err(hard)?;
    e.list(&["services", service, "configs"], &configs.0, &configs.1).map_err(hard)?;

    let mut texts = Vec::new();
    for m in mounts {
        let Mount::File { name, content, .. } = m else { continue };
        let was = &file["configs"][name];
        if !was["file"].is_null() {
            bail!("A config called {name} already reads a file. Choose another name.");
        }
        // Text that stays is not written again: that would make plain text of a ${VAR} that someone wrote.
        if was["content"].as_str().is_some_and(|t| t.replace("$$", "$") == *content) {
            continue;
        }
        let place = format!("servetext{}", texts.len());
        let value = json!({ "content": place });
        let in_place = was["content"].is_string() && was.as_object().is_some_and(|o| o.len() == 1) && e.blank(name, &place).map_err(hard)?;
        if in_place {
            // The entry stays, with another text.
        } else if e.wanted["configs"].is_object() {
            e.set(&["configs", name], &value).map_err(hard)?;
        } else {
            e.set(&["configs"], &json!({ name: value })).map_err(hard)?;
        }
        texts.push((name, place, escaped(content)));
    }
    for m in mounts {
        let Mount::Volume { source, .. } = m else { continue };
        let top = e.wanted["volumes"].as_object();
        if top.is_some_and(|t| t.contains_key(source)) {
            continue;
        }
        if top.is_some() { e.set(&["volumes", source], &json!({})) } else { e.set(&["volumes"], &json!({ source: {} })) }.map_err(hard)?;
    }

    let services: Vec<Value> = e.wanted["services"].as_object().into_iter().flatten().map(|(_, s)| s.clone()).collect();
    let used_configs: HashSet<String> = services.iter().flat_map(|s| list(s, "configs")).map(|c| c.as_str().map_or_else(|| text_of(&c["source"]), str::to_owned)).collect();
    let used_volumes: HashSet<String> = services
        .iter()
        .flat_map(|s| list(s, "volumes"))
        .filter_map(|v| match v {
            Value::String(s) => Some(short_parts(s)).filter(|p| p.len() > 1).map(|p| p[0].to_owned()),
            v if v["type"] == "volume" => v["source"].as_str().map(str::to_owned),
            _ => None,
        })
        .collect();
    let is_inline = |v: &Value| v.as_object().is_some_and(|o| o.len() == 1 && o.contains_key("content"));
    let is_bare = |v: &Value| v.is_null() || v.as_object().is_some_and(Map::is_empty);
    for (key, used, goes) in [("configs", used_configs, &is_inline as &dyn Fn(&Value) -> bool), ("volumes", used_volumes, &is_bare)] {
        let Some(all) = e.wanted[key].as_object().cloned() else { continue };
        let old: Vec<&String> = all.iter().filter(|(name, v)| goes(v) && !used.contains(*name)).map(|(name, _)| name).collect();
        if old.len() == all.len() {
            e.remove(&[key]).map_err(hard)?;
        } else {
            old.into_iter().try_for_each(|name| e.remove(&[key, name])).map_err(hard)?;
        }
    }
    let mut out = e.doc.source().to_owned();
    for (name, place, text) in texts {
        out = put(&out, &place, &text);
        e.wanted["configs"][name]["content"] = text.into();
    }
    if Value::from(yaml::parse_any(&out)?) != e.wanted {
        bail!(HARD);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# Mattermost\nservices:\n  app:\n    image: mattermost/mattermost-team-edition\n    volumes:\n      - config:/mattermost/config # settings\n      - /srv/plugins:/mattermost/plugins:ro\n      - type: tmpfs\n        target: /tmp\n      - ${DATA_DIR}:/data\n  db:\n    image: postgres:17\n    volumes:\n      - pgdata:/var/lib/postgresql/data\nvolumes:\n  config:\n  pgdata:\n    driver: local\n";

    fn of(content: &str, service: &str) -> Vec<Mount> {
        let all = read(content).unwrap();
        serde_json::from_value(all.as_array().unwrap().iter().find(|s| s["service"] == service).unwrap()["mounts"].clone()).unwrap()
    }

    fn values(content: &str) -> Value {
        yaml::parse_any(content).unwrap().into()
    }

    fn file(name: &str, content: &str) -> Mount {
        Mount::File { name: name.into(), target: format!("/etc/{name}"), content: content.into() }
    }

    #[test]
    fn reads_and_adds() {
        let app = of(FILE, "app");
        assert_eq!(
            json!(app),
            json!([
                { "kind": "volume", "source": "config", "target": "/mattermost/config" },
                { "kind": "bind", "source": "/srv/plugins", "target": "/mattermost/plugins", "readOnly": true },
                { "kind": "other", "from": "volumes", "index": 2, "target": "/tmp", "label": "Temporary (tmpfs)" },
                { "kind": "other", "from": "volumes", "index": 3, "target": "/data", "label": "Path from a variable (${DATA_DIR})" },
            ])
        );
        let mut all = app.clone();
        all.push(Mount::Volume { source: "data".into(), target: "/mattermost/data".into(), read_only: None });
        all.push(file("app.env", "PRICE=$5\n"));
        let next = write(FILE, "app", &all).unwrap();
        assert!(next.starts_with("# Mattermost\n") && next.contains("config:/mattermost/config # settings"), "{next}");
        let v = values(&next);
        assert_eq!(
            v["services"]["app"]["volumes"],
            json!(["config:/mattermost/config", "/srv/plugins:/mattermost/plugins:ro", { "type": "tmpfs", "target": "/tmp" }, "${DATA_DIR}:/data", "data:/mattermost/data"])
        );
        assert_eq!((&v["services"]["app"]["configs"], &v["configs"]["app.env"]["content"]), (&json!([{ "source": "app.env", "target": "/etc/app.env" }]), &json!("PRICE=$$5\n")));
        assert_eq!(v["volumes"], json!({ "config": null, "pgdata": { "driver": "local" }, "data": {} }));
        assert_eq!(of(&next, "app").last(), Some(&file("app.env", "PRICE=$5\n")));
        // The same again changes nothing, and a new text changes that only.
        assert_eq!(write(&next, "app", &of(&next, "app")).unwrap(), next);
        let mut all = of(&next, "app");
        *all.last_mut().unwrap() = file("app.env", "a: 1\n\n# b\n");
        let next = write(&next, "app", &all).unwrap();
        assert_eq!(of(&next, "app"), all);
        assert!(next.contains("    content: |\n      a: 1\n\n      # b\n"), "{next}");
        for text in ["", " a\n", "\n\nx", "a\r\nb", "a\n\n\n", "a: {b}\n\tc", "\"quoted\"", "- x\n#"] {
            *all.last_mut().unwrap() = file("app.env", text);
            assert_eq!(of(&write(&next, "app", &all).unwrap(), "app"), all, "{text:?}");
        }
    }

    #[test]
    fn removes() {
        let next = write(FILE, "app", &[file("a.conf", "x")]).unwrap();
        assert_eq!(values(&next)["volumes"], json!({ "pgdata": { "driver": "local" } }));
        let v = values(&write(&next, "app", &[]).unwrap());
        assert!(v["services"]["app"] == json!({ "image": "mattermost/mattermost-team-edition" }) && v["configs"].is_null(), "{v}");
        // One of several goes, and the comment of another stays.
        let next = write(FILE, "app", &[of(FILE, "app")[0].clone(), of(FILE, "app")[3].clone()]).unwrap();
        assert_eq!(values(&next)["services"]["app"]["volumes"], json!(["config:/mattermost/config", "${DATA_DIR}:/data"]));
        assert!(next.contains("# settings"));
    }

    #[test]
    fn refuses_and_writes_files() {
        let volume = |source: &str, target: &str| Mount::Volume { source: source.into(), target: target.into(), read_only: None };
        assert_eq!(problems(&[volume("bad name", "rel")]).len(), 2);
        assert_eq!(problems(&[volume("a", "/x"), volume("b", "/x")]), ["/x is mounted twice"]);
        assert!(write(FILE, "nope", &[]).unwrap_err().to_string().contains("no service nope"));
        let m = Mount::Bind { source: "/etc/ca.pem".into(), target: "/ca.pem".into(), read_only: Some(true), host_type: Some("file".into()) };
        for file in ["services:\n  a:\n    image: x\n", "services: { a: { image: x } }\n", "services:\n  a: { image: x, volumes: [] }\n"] {
            let out = write(file, "a", std::slice::from_ref(&m)).unwrap();
            assert_eq!(
                values(&out)["services"]["a"]["volumes"],
                json!([{ "type": "bind", "source": "/etc/ca.pem", "target": "/ca.pem", "read_only": true, "bind": { "create_host_path": false } }])
            );
            assert_eq!(of(&out, "a"), std::slice::from_ref(&m));
        }
    }

    #[test]
    fn keeps_what_it_does_not_know() {
        let src = "services:\n  app:\n    image: x\n    volumes:\n      - ${DATA_DIR:-./data}:/data\n      - data:/d:z\n      - type: volume\n        source: keep\n        target: /k\n        volume:\n          nocopy: true\n    configs:\n      - source: c\n        target: /c\nconfigs:\n  c:\n    content: host=${DOMAIN}\nvolumes:\n  data:\n  keep:\n";
        let app = of(src, "app");
        assert!(app[..3].iter().all(|m| matches!(m, Mount::Other { .. })));
        assert_eq!(write(src, "app", &app).unwrap(), src);
        // A list on one line, and one that an anchor gives.
        let flow = "x-a: &a\n  volumes: [one:/one]\nservices:\n  a:\n    <<: *a\n    image: x\n  b:\n    volumes: [two:/two, '/c:/c:z']\nvolumes: { one: , two: }\n";
        let mut all = of(flow, "a");
        all.push(Mount::Volume { source: "new".into(), target: "/n".into(), read_only: Some(true) });
        assert_eq!(of(&write(flow, "a", &all).unwrap(), "a"), all);
        let mut all = of(flow, "b");
        all.push(Mount::Volume { source: "new".into(), target: "/n".into(), read_only: None });
        let v = values(&write(flow, "b", &all).unwrap());
        assert_eq!(v["services"]["b"]["volumes"], json!(["two:/two", "/c:/c:z", "new:/n"]));
    }
}
