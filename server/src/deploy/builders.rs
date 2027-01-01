//! Turning a checkout into an image.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde_json::{Value, json};
use tokio::fs;

use super::{
    Failed, Program, Run, args,
    files::{declare_args, is_name, scope_caches},
    network::{self, Network},
    volumes::list,
};
use crate::{
    common::{crypto::sha256_hex_of, ids::new_id},
    instance::data_dir,
    machine::{self, Input, Machine, Options, sh},
    variables::vars::Vars,
};

pub struct Build<'a> {
    pub run: &'a Run,
    /// The server the build runs on.
    pub machine: &'a Machine,
    /// The folder that is built, on this machine.
    pub dir: &'a Path,
    pub image: &'a str,
    pub settings: &'a Value,
    pub env: &'a Vars,
    pub labels: Vec<(String, String)>,
    /// What the organization's caches start with.
    pub scope: &'a str,
    /// None: the server's own.
    pub platform: Option<&'a str>,
    /// The environment's network, for builds that need its services.
    pub network: Option<&'a Network>,
    pub commit: Option<&'a str>,
}

struct Detected {
    kind: &'static str,
    port: i64,
    dockerfile: String,
}

const STATIC_CONF: &str = r#"server {
    listen 80;
    root /usr/share/nginx/html;
    index index.html;
    location / {
        try_files $uri $uri.html $uri/ /index.html;
    }
    location ~* \.(?:js|css|woff2?|png|jpe?g|gif|svg|ico|webp|avif)$ {
        expires 30d;
        add_header Cache-Control "public, immutable";
        try_files $uri =404;
    }
}
"#;

fn has(dir: &Path, name: &str) -> bool {
    dir.join(name).exists()
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

/// The project's package.json; None when it has none.
fn package(dir: &Path) -> Option<Value> {
    serde_json::from_str(&read(dir, "package.json")).ok().filter(Value::is_object)
}

fn manager(dir: &Path, pkg: &Value) -> &'static str {
    let named = pkg["packageManager"].as_str().unwrap_or_default();
    if named.starts_with("pnpm") || has(dir, "pnpm-lock.yaml") {
        "pnpm"
    } else if named.starts_with("yarn") || has(dir, "yarn.lock") {
        "yarn"
    } else if has(dir, "bun.lockb") || has(dir, "bun.lock") {
        "bun"
    } else {
        "npm"
    }
}

fn uses(pkg: &Value, name: &str) -> bool {
    ["dependencies", "devDependencies"].iter().any(|k| pkg[*k][name].is_string())
}

/// The first two digits in a row of `engines.node`, when an image of it exists.
fn node_major(pkg: &Value) -> u32 {
    let spec = pkg["engines"]["node"].as_str().unwrap_or_default().as_bytes();
    let two = spec.windows(2).find(|w| w.iter().all(u8::is_ascii_digit)).and_then(|w| std::str::from_utf8(w).ok()?.parse().ok());
    two.filter(|m| [18, 20, 22, 24].contains(m)).unwrap_or(22)
}

/// The end of a static site's Dockerfile: its files in nginx.
fn static_stage(from: &str, publish: &str) -> String {
    let dir = publish.trim_matches('/');
    let dir = if dir == "." { "" } else { dir };
    format!("FROM nginx:stable-alpine\nCOPY .serve.nginx.conf /etc/nginx/conf.d/default.conf\nCOPY --from={from} /app/{dir} /usr/share/nginx/html\nEXPOSE 80\n")
}

/// Writes a Dockerfile for the languages Serve knows.
fn detect(dir: &Path, settings: &Value, env: &Vars) -> anyhow::Result<Detected> {
    let of = |key: &str| settings[key].as_str().filter(|v| !v.is_empty());
    let run = |command: Option<&str>| command.map(|c| format!("RUN {c}\n")).unwrap_or_default();
    let shell = |command: &str| json!(["sh", "-c", command]).to_string();
    let arguments: String = env.keys().filter(|k| is_name(k)).map(|k| format!("ARG {k}\n")).collect();
    let publish = of("publishDir").unwrap_or(".");
    let plain = || Detected { kind: "static", port: 80, dockerfile: format!("FROM alpine AS source\nWORKDIR /app\nCOPY . .\n{}", static_stage("source", publish)) };
    let is_static = settings["builder"] == "static";
    let Some(pkg) = package(dir) else {
        if is_static {
            return Ok(plain());
        }
        if ["requirements.txt", "pyproject.toml", "Pipfile"].iter().any(|f| has(dir, f)) {
            let start = python_start(dir, of("startCommand"))?;
            let install = of("installCommand").unwrap_or(
                "if [ -f requirements.txt ]; then pip install --no-cache-dir -r requirements.txt; elif [ -f pyproject.toml ]; then pip install --no-cache-dir .; fi && pip install --no-cache-dir gunicorn uvicorn",
            );
            let dockerfile = format!(
                "FROM python:3.13-slim\nWORKDIR /app\n{arguments}ENV PYTHONUNBUFFERED=1 PIP_DISABLE_PIP_VERSION_CHECK=1 PORT=8000\nCOPY . .\nRUN {install}\n{}EXPOSE 8000\nCMD {}\n",
                run(of("buildCommand")),
                shell(&start)
            );
            return Ok(Detected { kind: "python", port: 8000, dockerfile });
        }
        let start = shell(of("startCommand").unwrap_or("/app/app"));
        if has(dir, "go.mod") {
            let build = of("buildCommand").unwrap_or("go mod download && CGO_ENABLED=0 go build -ldflags='-s -w' -o /out/app .");
            let dockerfile = format!(
                "FROM golang:1.25-alpine AS build\nWORKDIR /src\n{arguments}COPY . .\nRUN {build}\nFROM alpine:3\nRUN apk add --no-cache ca-certificates tzdata\nCOPY --from=build /out/app /app/app\nWORKDIR /app\nENV PORT=8080\nEXPOSE 8080\nCMD {start}\n"
            );
            return Ok(Detected { kind: "go", port: 8080, dockerfile });
        }
        if has(dir, "Cargo.toml") {
            let build = of("buildCommand").unwrap_or("cargo build --release && mkdir -p /out && find target/release -maxdepth 1 -type f -executable -exec cp {} /out/app \\;");
            let dockerfile = format!(
                "FROM rust:1-slim AS build\nWORKDIR /src\n{arguments}COPY . .\nRUN {build}\nFROM debian:stable-slim\nRUN apt-get update -qq && apt-get install -y -qq ca-certificates && rm -rf /var/lib/apt/lists/*\nCOPY --from=build /out/app /app/app\nENV PORT=8080\nEXPOSE 8080\nCMD {start}\n"
            );
            return Ok(Detected { kind: "rust", port: 8080, dockerfile });
        }
        if has(dir, "composer.json") || has(dir, "index.php") {
            let composer = "COPY --from=composer:2 /usr/bin/composer /usr/bin/composer\nRUN apt-get update -qq && apt-get install -y -qq unzip && composer install --no-dev --optimize-autoloader\n";
            let public = "ENV APACHE_DOCUMENT_ROOT=/var/www/html/public\nRUN sed -ri -e 's!/var/www/html!${APACHE_DOCUMENT_ROOT}!g' /etc/apache2/sites-available/*.conf\n";
            let dockerfile = format!(
                "FROM php:8.4-apache\nRUN a2enmod rewrite\nWORKDIR /var/www/html\nCOPY . .\n{}{}EXPOSE 80\n",
                if has(dir, "composer.json") { composer } else { "" },
                if has(dir, "public") { public } else { "" }
            );
            return Ok(Detected { kind: "php", port: 80, dockerfile });
        }
        if dir.join(publish.trim_start_matches('/')).join("index.html").exists() {
            return Ok(plain());
        }
        bail!("Could not detect the language of this repository. Add a Dockerfile, or pick a builder in the build settings.");
    };
    let pm = manager(dir, &pkg);
    let script = |name: &str| pkg["scripts"][name].as_str().filter(|s| !s.is_empty()).map(|_| format!("{pm} run {name}"));
    let install = of("installCommand").unwrap_or(match pm {
        "pnpm" => "corepack enable && pnpm install --frozen-lockfile || pnpm install",
        "yarn" => "corepack enable && (yarn install --frozen-lockfile || yarn install)",
        "bun" => "bun install",
        _ => "if [ -f package-lock.json ]; then npm ci; else npm install; fi",
    });
    let build = of("buildCommand").map(str::to_owned).or_else(|| script("build"));
    let base = if pm == "bun" { "oven/bun:1".to_owned() } else { format!("node:{}-slim", node_major(&pkg)) };
    let framework = ["vite", "react-scripts", "astro", "@angular/core", "parcel"].iter().any(|d| uses(&pkg, d));
    if is_static || (script("start").is_none() && of("startCommand").is_none() && framework) {
        let made = if uses(&pkg, "react-scripts") {
            "build"
        } else if uses(&pkg, "@angular/core") {
            "dist/browser"
        } else {
            "dist"
        };
        let dockerfile = format!(
            "FROM {base} AS build\nWORKDIR /app\n{arguments}ENV CI=true\nCOPY . .\nRUN {install}\nRUN {}\n{}",
            build.as_deref().unwrap_or("true"),
            static_stage("build", of("publishDir").unwrap_or(made))
        );
        return Ok(Detected { kind: "static", port: 80, dockerfile });
    }
    let start = of("startCommand").map(str::to_owned).or_else(|| script("start"));
    let start = start.unwrap_or_else(|| if pm == "bun" { "bun run index.ts" } else { "node index.js" }.into());
    let certificates = "RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates openssl && rm -rf /var/lib/apt/lists/*\n";
    let dockerfile = format!(
        "FROM {base}\nWORKDIR /app\n{arguments}ENV CI=true NEXT_TELEMETRY_DISABLED=1\n{}COPY . .\nRUN {install}\n{}ENV NODE_ENV=production PORT=3000 HOSTNAME=0.0.0.0\nEXPOSE 3000\nCMD {}\n",
        if pm == "bun" { "" } else { certificates },
        run(build.as_deref()),
        shell(&start)
    );
    Ok(Detected {
        kind: if uses(&pkg, "next") {
            "nextjs"
        } else if pm == "bun" {
            "bun"
        } else {
            "node"
        },
        port: 3000,
        dockerfile,
    })
}

fn python_start(dir: &Path, own: Option<&str>) -> anyhow::Result<String> {
    if let Some(own) = own {
        return Ok(own.into());
    }
    if let Some(web) = read(dir, "Procfile").lines().find_map(|l| l.strip_prefix("web:")).map(str::trim).filter(|w| !w.is_empty()) {
        return Ok(web.into());
    }
    if has(dir, "manage.py") {
        let folders = std::fs::read_dir(dir)?.flatten().filter(|e| e.path().join("wsgi.py").exists());
        let project = folders.last().map_or_else(|| "app".into(), |e| e.file_name().to_string_lossy().into_owned());
        return Ok(format!("python manage.py migrate --noinput; gunicorn {project}.wsgi --bind 0.0.0.0:$PORT"));
    }
    if has(dir, "main.py") {
        return Ok("uvicorn main:app --host 0.0.0.0 --port $PORT".into());
    }
    if has(dir, "app.py") {
        return Ok("gunicorn app:app --bind 0.0.0.0:$PORT".into());
    }
    bail!("Could not detect how to start this Python app. Set a start command in the build settings.")
}

/// A build file a BuildKit frontend reads (Railpack's plan), used as it is: its variables come as secrets.
struct Frontend {
    image: String,
    secrets: Vars,
}

/// A folder that goes with the build.
struct Temp(PathBuf);

impl Temp {
    fn new() -> anyhow::Result<Self> {
        let path = std::env::temp_dir().join(format!("serve-build-{}", new_id()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Build<'_> {
    fn text(&self, key: &str) -> Option<&str> {
        self.settings[key].as_str().map(str::trim).filter(|v| !v.is_empty())
    }

    fn fresh(&self) -> bool {
        self.settings["noCache"] == true
    }

    /// Arguments someone set, with a name.
    fn own_args(&self) -> Vec<(String, String)> {
        let pair = |a: &Value| (a["key"].as_str().unwrap_or_default().trim().to_owned(), a["value"].as_str().unwrap_or_default().to_owned());
        list(self.settings, "buildArgs").iter().map(pair).filter(|(k, _)| is_name(k)).collect()
    }

    /// Build variables and arguments: both reach Railpack and Buildpacks as plain variables.
    fn variables(&self) -> Vars {
        self.env.clone().into_iter().chain(self.own_args()).collect()
    }

    /// Runs docker where the build runs. On another server the files go there first, as one archive: Docker's own
    /// way sends many small messages, which is very slow over a long SSH path.
    async fn docker(&self, list: Vec<String>, env: Vec<(String, String)>) -> anyhow::Result<()> {
        if self.machine.is_local() {
            let env = [("DOCKER_BUILDKIT".to_owned(), "1".to_owned())].into_iter().chain(env).collect();
            return self.run.docker(self.machine, Program { args: list, env, ..Program::default() }).await.map(drop);
        }
        let (m, local) = (self.machine, self.dir.to_string_lossy());
        let builds = m.path("builds");
        let there = format!("{builds}/context-{}", new_id());
        let moved = |a: String| {
            let rest = a.strip_prefix(&*local).filter(|r| r.is_empty() || r.starts_with(['/', ':'])).map(|rest| format!("{there}{rest}"));
            rest.unwrap_or(a)
        };
        let list: Vec<String> = list.into_iter().map(moved).collect();
        self.send(&builds, &there).await?;
        let env = [("DOCKER_BUILDKIT".to_owned(), "1".to_owned())].into_iter().chain(env).collect();
        let done = self.run.docker(m, Program { args: list, env, dir: Some(Path::new(&there)), ..Program::default() }).await;
        if self.run.cancel.is_cancelled() {
            // The connection's end does not end the build.
            let _ = m.run(&format!("pkill -f {} || true", sh(&format!("docker build.*{there}")))).await;
        }
        let _ = m.run(&format!("rm -rf {}", sh(&there))).await;
        done.map(drop)
    }

    async fn send(&self, builds: &str, there: &str) -> anyhow::Result<()> {
        let (m, log) = (self.machine, &self.run.log);
        // Files of builds that were cut off.
        let _ = m.run(&format!("find {} -maxdepth 1 -name 'context-*' -mmin +60 -exec rm -rf {{}} + 2>/dev/null || true", sh(builds))).await;
        let started = std::time::Instant::now();
        for again in [true, false] {
            let mut tar = machine::spawn(tokio::process::Command::new("tar").args(["-czf", "-", "-C"]).arg(self.dir).arg("."))?;
            let files = std::mem::replace(&mut tar.stdout, Box::new(tokio::io::empty()));
            let unpack = format!("rm -rf {d} && mkdir -p {d} && tar -xzf - -C {d}", d = sh(there));
            let sent = self.run.cancel.or(m.run_with(&unpack, Options { input: Input::From(files), ..Options::default() })).await;
            self.run.cancel.check()?;
            let why = match sent {
                Ok(out) if out.code == 0 => {
                    log.line(format!("Sent the build files to the server in {:.1}s", started.elapsed().as_secs_f64()));
                    return Ok(());
                }
                Ok(out) => out.stderr.trim().to_owned(),
                Err(_) => String::new(),
            };
            let _ = m.run(&format!("rm -rf {}", sh(there))).await;
            if again && why.is_empty() {
                log.line("The connection to the server dropped while sending the build files; trying again");
                continue;
            }
            let why = if why.is_empty() { "the connection dropped. Check that the server is online and try again." } else { &why };
            bail!("Could not copy the build files to the server: {why}");
        }
        Ok(())
    }

    /// `file`: a Dockerfile's place in the folder, or its content.
    async fn dockerfile(&self, file: Result<&str, String>, frontend: Option<Frontend>) -> anyhow::Result<()> {
        let mut list = args(["build", "--progress=plain", "-t", self.image]);
        if let Some(p) = self.platform {
            list.extend(args(["--platform", p]));
        }
        let keys: Vec<&str> = self.env.keys().map(String::as_str).collect();
        let content = match (&file, &frontend) {
            (Err(content), _) => Some(content.clone()),
            (Ok(_), Some(_)) => None,
            // Cache mounts and arguments: a changed copy. The build says it when the file cannot be read.
            (Ok(place), None) => {
                let text = fs::read_to_string(self.dir.join(place)).await.ok().filter(|t| t.contains("type=cache") || !keys.is_empty());
                let ignore = self.dir.join(format!("{place}.dockerignore"));
                if text.is_some() && ignore.exists() {
                    fs::copy(&ignore, self.dir.join(".serve.Dockerfile.dockerignore")).await?;
                }
                text
            }
        };
        let own = self.dir.join(".serve.Dockerfile");
        let used = match (&content, &file) {
            (Some(content), _) => {
                super::files::write(&own, declare_args(&scope_caches(content, self.scope), &keys), 0o644).await?;
                if content.contains(".serve.nginx.conf") {
                    super::files::write(&self.dir.join(".serve.nginx.conf"), STATIC_CONF, 0o644).await?;
                }
                own.clone()
            }
            (None, Ok(place)) => self.dir.join(place),
            (None, Err(_)) => unreachable!("content is there when it was given"),
        };
        list.extend(["-f".into(), used.to_string_lossy().into_owned()]);
        let mut secrets = Vec::new();
        if let Some(f) = frontend {
            list.extend(["--build-arg".into(), format!("BUILDKIT_SYNTAX={}", f.image)]);
            list.extend(f.secrets.keys().flat_map(|k| ["--secret".to_owned(), format!("id={k},env={k}")]));
            secrets = f.secrets.into_iter().collect();
        } else {
            let mut set: Vec<(String, String)> = self.env.clone().into_iter().collect();
            if let Some(c) = self.commit.filter(|_| !self.env.contains_key("SOURCE_COMMIT")) {
                set.push(("SOURCE_COMMIT".into(), c.into()));
            }
            let own = self.own_args();
            if !own.is_empty() {
                self.run.log.line(format!("Build arguments: {}", own.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", ")));
            }
            set.extend(own);
            list.extend(set.into_iter().flat_map(|(k, v)| ["--build-arg".to_owned(), format!("{k}={v}")]));
            if let Some(target) = self.text("target") {
                list.extend(args(["--target", target]));
            }
        }
        list.extend(self.labels.iter().flat_map(|(k, v)| ["--label".to_owned(), format!("{k}={v}")]));
        if self.fresh() {
            list.extend(args(["--no-cache", "--pull"]));
        }
        let folder = self.dir.to_string_lossy().into_owned();
        let build = |flags: Vec<String>| self.docker([list, flags, vec![folder]].concat(), secrets);
        let done = match self.network.filter(|n| network::is_used(self.env, &n.hosts)) {
            Some(n) => {
                network::using(self.machine, &n.name, async {
                    let flags = network::flags(self.run, self.machine, n).await.unwrap_or_default();
                    build(flags).await
                })
                .await
            }
            None => build(Vec::new()).await,
        };
        if content.is_some() {
            let _ = fs::remove_file(own).await;
        }
        done
    }

    /// Adds the labels Serve finds its images by, and any other lines, on top of a built image.
    async fn relabel(&self, more: &str) -> anyhow::Result<()> {
        let dir = Temp::new()?;
        let quiet = Run { log: super::log::Log::nowhere(), ..self.run.clone() };
        let plain = Build { run: &quiet, dir: &dir.0, settings: &Value::Null, env: &Vars::new(), labels: self.labels.clone(), network: None, commit: None, ..*self };
        plain.dockerfile(Err(format!("FROM {}\n{more}", self.image)), None).await
    }

    async fn railpack(&self) -> anyhow::Result<()> {
        let log = &self.run.log;
        let bin = self.run.cancel.or(railpack_bin(self.run)).await?;
        let vars = self.variables();
        let (dir, plan_name) = (self.dir.to_string_lossy(), ".serve-railpack-plan.json");
        let plan = self.dir.join(plan_name);
        let mut list = args(["prepare", &dir, "--plan-out", &plan.to_string_lossy(), "--hide-pretty-plan"]);
        list.extend(vars.iter().flat_map(|(k, v)| ["--env".to_owned(), format!("{k}={v}")]));
        if let Some(install) = self.text("installCommand") {
            list.extend(["--env".into(), format!("RAILPACK_INSTALL_CMD={install}")]);
        }
        if let Some(build) = self.text("buildCommand") {
            list.extend(args(["--build-cmd", build]));
        }
        let found = if self.text("startCommand").is_none() { railpack_start(self.dir) } else { None };
        if let Some(start) = self.text("startCommand").or(found.as_deref()) {
            list.extend(args(["--start-cmd", start]));
        }
        if let Some(start) = &found {
            log.line(format!("Start command: {start}"));
        }
        log.line(format!("Building with Railpack {RAILPACK}"));
        self.run.program(&bin.to_string_lossy(), Program { args: list, dir: Some(self.dir), ..Program::default() }).await?;
        // The plan names the secrets its steps read.
        let planned: Value = serde_json::from_str(&fs::read_to_string(&plan).await?)?;
        let secrets = list_of(&planned["secrets"]).filter_map(|k| Some((k.to_owned(), vars.get(k)?.clone()))).collect();
        let image = format!("ghcr.io/railwayapp/railpack-frontend:v{RAILPACK}");
        let done = self.dockerfile(Ok(plan_name), Some(Frontend { image, secrets })).await;
        let _ = fs::remove_file(&plan).await;
        done?;
        self.relabel("").await
    }

    /// `docker` with its output, without lines in the log.
    async fn ask(&self, list: Vec<String>) -> anyhow::Result<String> {
        let done = self.run.docker(self.machine, Program { args: list, quiet: true, ..Program::default() }).await;
        done.map_err(|e| match e.downcast::<Failed>() {
            Ok(f) if !f.output.trim().is_empty() => anyhow::anyhow!(f.output.trim().to_owned()),
            Ok(f) => f.into(),
            Err(e) => e,
        })
    }

    async fn need(&self, image: &str) -> anyhow::Result<()> {
        if self.fresh() || self.ask(args(["image", "inspect", "--format", "{{.Id}}", image])).await.is_err() {
            self.run.log.line(format!("Pulling {image}"));
            self.ask(args(["pull", "-q", image])).await?;
        }
        Ok(())
    }

    /// The base of the app's image has to be in Docker before: the lifecycle reads it there and does not pull it.
    async fn run_image(&self, builder: &str) -> anyhow::Result<String> {
        self.need(builder).await?;
        let label = self.ask(args(["image", "inspect", "--format", r#"{{index .Config.Labels "io.buildpacks.builder.metadata"}}"#, builder])).await?;
        let meta: Value = serde_json::from_str(label.trim()).ok().with_context(|| format!("{builder} is not a Cloud Native Buildpacks builder image."))?;
        let image = meta["images"][0]["image"].as_str().or_else(|| meta["stack"]["runImage"]["image"].as_str()).with_context(|| format!("{builder} names no run image."))?;
        self.need(image).await?;
        // Built again by Docker: one pulled for several platforms has layers the lifecycle cannot read.
        let local = format!("serve-cnb-run:{}", &sha256_hex_of(image.as_bytes())[..12]);
        if self.fresh() || self.ask(args(["image", "inspect", "--format", "{{.Id}}", &local])).await.is_err() {
            let build = format!("printf 'FROM %s\\n' {} | docker build -q -t {} -", sh(image), sh(&local));
            self.run.cancel.or(self.machine.run_with(&build, Options::default())).await?.ok().context("Could not prepare the run image")?;
        }
        Ok(local)
    }

    /// Cloud Native Buildpacks: the builder image's own lifecycle runs next to Docker and saves the image there.
    async fn buildpacks(&self) -> anyhow::Result<()> {
        let builder = self.text("buildpacksBuilder").unwrap_or("heroku/builder:24");
        self.run.log.line(format!("Building with Cloud Native Buildpacks ({builder})"));
        let base = self.run_image(builder).await?;
        let name = format!("serve-cnb-{}", new_id());
        let vars: Vec<(String, String)> = self.variables().into_iter().filter(|(k, _)| is_name(k)).collect();
        let names = vars.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(" ");
        let script = format!(
            "set -e\nmkdir -p /platform/env\nfor n in $SERVE_ENV_NAMES; do printf %s \"$(printenv \"SERVE_ENV_$n\")\" > \"/platform/env/$n\"; done\nexec /cnb/lifecycle/creator -app=/workspace -cache-dir=/cache -daemon -run-image={base} {}\"$0\"",
            if self.fresh() { "-skip-restore " } else { "" }
        );
        let mut list = args(["run", "--rm", "--name", &name, "--user", "root", "-e", "CNB_PLATFORM_API=0.13", "-e", &format!("SERVE_ENV_NAMES={names}")]);
        list.extend(vars.iter().flat_map(|(k, _)| ["-e".to_owned(), format!("SERVE_ENV_{k}")]));
        let (workspace, cache) = (format!("{}:/workspace", self.dir.display()), format!("serve-cnb-cache-{}:/cache", self.scope));
        let docker = "/var/run/docker.sock:/var/run/docker.sock";
        list.extend(args(["-v", docker, "-v", &workspace, "-v", &cache, "--entrypoint", "sh", builder, "-c", &script, self.image]));
        let _ = self.ask(args(["image", "rm", "-f", self.image])).await;
        let done = self.docker(list, vars.into_iter().map(|(k, v)| (format!("SERVE_ENV_{k}"), v)).collect()).await;
        if self.run.cancel.is_cancelled() {
            let _ = crate::docker::remove_now(&self.machine.docker, &name).await;
        }
        done?;
        let start = self.text("startCommand").map(|s| format!("ENTRYPOINT [\"/cnb/lifecycle/launcher\"]\nCMD {}\n", json!([s])));
        self.relabel(&start.unwrap_or_default()).await
    }

    async fn nixpacks(&self) -> anyhow::Result<()> {
        if !is_installed("nixpacks") {
            bail!("Nixpacks is not installed on this server.");
        }
        let log = &self.run.log;
        log.line("Building with Nixpacks");
        let mut list = args(["build", &self.dir.to_string_lossy(), "--name", self.image, "--cache-key", self.scope]);
        for (flag, value) in
            [("--platform", self.platform), ("--install-cmd", self.text("installCommand")), ("--build-cmd", self.text("buildCommand")), ("--start-cmd", self.text("startCommand"))]
        {
            if let Some(value) = value {
                list.extend(args([flag, value]));
            }
        }
        let vars = self.variables();
        list.extend(vars.iter().flat_map(|(k, v)| ["--env".to_owned(), format!("{k}={v}")]));
        list.extend(self.labels.iter().flat_map(|(k, v)| ["--label".to_owned(), format!("{k}={v}")]));
        if self.fresh() {
            list.push("--no-cache".into());
        }
        if let Some(node) = nixpacks_node(self.dir, &vars) {
            list.extend(["--env".into(), format!("NIXPACKS_NODE_VERSION={node}")]);
            log.line(format!("The project names no Node version: using Node {node}. Set engines.node in package.json, a .nvmrc file or NIXPACKS_NODE_VERSION to choose one."));
        }
        let socket = self.machine.socket()?;
        let env = socket.iter().map(|s| ("DOCKER_HOST".to_owned(), s.address())).collect();
        self.run.program("nixpacks", Program { args: list, env, ..Program::default() }).await.map(drop)
    }

    /// Builds the image. The port of the app, when the builder knows it.
    pub async fn build(&self) -> anyhow::Result<Option<i64>> {
        let log = &self.run.log;
        let file = self.text("dockerfile").unwrap_or("Dockerfile");
        let has_file = self.dir.join(file.trim_start_matches('/')).exists();
        let builder = match self.text("builder").unwrap_or("auto") {
            "auto" if has_file => "dockerfile",
            "auto" if self.settings["autoBuilder"] == "nixpacks" && is_installed("nixpacks") => {
                log.line("No Dockerfile: building with Nixpacks, as this app did before. Pick Railpack in Settings → Build to switch.");
                "nixpacks"
            }
            "auto" => {
                log.line("No Dockerfile: Railpack detects the framework and builds it.");
                "railpack"
            }
            own => own,
        };
        match builder {
            "dockerfile" => {
                if !has_file {
                    bail!("No Dockerfile found at {file}.");
                }
                log.line(format!("Building with Dockerfile ({file})"));
                self.dockerfile(Ok(file.trim_start_matches('/')), None).await?;
            }
            "railpack" => self.railpack().await?,
            "buildpacks" => self.buildpacks().await?,
            "nixpacks" => self.nixpacks().await?,
            _ => {
                let found = detect(self.dir, self.settings, self.env)?;
                log.line(format!("Detected {} project, generating a Dockerfile", found.kind));
                self.dockerfile(Err(found.dockerfile), None).await?;
                return Ok(Some(found.port));
            }
        }
        Ok(None)
    }
}

fn list_of(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str)
}

pub fn is_installed(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// Start commands Railpack does not find: SvelteKit's Node adapter, and a start script for production next to
/// one for development.
fn railpack_start(dir: &Path) -> Option<String> {
    let pkg = package(dir)?;
    let script = |name: &str| pkg["scripts"][name].is_string();
    if script("start:prod") {
        return Some(format!("{} run start:prod", manager(dir, &pkg)));
    }
    (uses(&pkg, "@sveltejs/kit") && uses(&pkg, "@sveltejs/adapter-node") && !script("start")).then(|| "node build".into())
}

/// The Node version for a project that names none: the one Nixpacks takes itself (18) no longer installs.
fn nixpacks_node(dir: &Path, vars: &Vars) -> Option<u32> {
    let pkg = package(dir)?;
    let named = vars.contains_key("NIXPACKS_NODE_VERSION")
        || pkg["engines"]["node"].is_string()
        || has(dir, ".nvmrc")
        || has(dir, ".node-version")
        || read(dir, ".tool-versions").lines().any(|l| l.trim_start().starts_with("nodejs "));
    (!named).then_some(22)
}

const RAILPACK: &str = "0.40.1";
/// The checksum of each release, so a changed download never runs.
const RAILPACK_FILES: [(&str, &str, &str); 2] = [
    ("x86_64", "x86_64-unknown-linux-musl", "2842de93e68713af9037e0bc0a398d7da78f3b96aa4804303a638db2bc69bd30"),
    ("aarch64", "arm64-unknown-linux-musl", "c24a064b586b8f4f8c2fab44dd5ef19253e4c6cc4e1df793b3ae19cd87f7a5d4"),
];

/// Railpack, downloaded once.
async fn railpack_bin(run: &Run) -> anyhow::Result<PathBuf> {
    let tools = data_dir().join("tools");
    let bin = tools.join(format!("railpack-{RAILPACK}"));
    if bin.exists() {
        return Ok(bin);
    }
    let arch = std::env::consts::ARCH;
    let (_, file, sum) = RAILPACK_FILES.iter().find(|f| f.0 == arch).with_context(|| format!("Railpack does not run on {arch}."))?;
    run.log.line(format!("Downloading Railpack {RAILPACK}"));
    let url = format!("https://github.com/railwayapp/railpack/releases/download/v{RAILPACK}/railpack-v{RAILPACK}-{file}.tar.gz");
    let answer = crate::common::net::get(&url, reqwest::header::HeaderMap::new(), 5, std::time::Duration::from_secs(120)).await.context("Could not download Railpack")?;
    if !answer.status().is_success() {
        bail!("Could not download Railpack: HTTP {}", answer.status().as_u16());
    }
    let packed = crate::common::net::read(answer, 200 * 1024 * 1024).await?;
    if sha256_hex_of(&packed) != *sum {
        bail!("The Railpack download did not match its checksum.");
    }
    let program = tokio::task::spawn_blocking(move || {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(packed.as_slice()));
        for entry in archive.entries()? {
            let mut entry = entry?;
            if entry.path()?.file_name().is_some_and(|n| n == "railpack") {
                let mut out = Vec::new();
                std::io::Read::read_to_end(&mut entry, &mut out)?;
                return anyhow::Ok(out);
            }
        }
        bail!("The Railpack download holds no program.")
    })
    .await??;
    fs::create_dir_all(&tools).await?;
    super::files::write(&bin, program, 0o755).await?;
    Ok(bin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> Temp {
        let dir = Temp::new().unwrap();
        for (name, text) in files {
            let path = dir.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    #[test]
    fn languages() {
        let get = |files: &[(&str, &str)], settings: Value| {
            let dir = project(files);
            detect(&dir.0, &settings, &Vars::from_iter([("A".to_owned(), String::new())])).map(|d| (d.kind, d.port, d.dockerfile))
        };
        let (kind, port, file) =
            get(&[("package.json", r#"{"scripts":{"build":"x","start":"y"},"dependencies":{"next":"1"},"engines":{"node":">=20.1"}}"#), ("pnpm-lock.yaml", "")], json!({}))
                .unwrap();
        assert_eq!((kind, port), ("nextjs", 3000));
        assert!(
            file.starts_with("FROM node:20-slim\nWORKDIR /app\nARG A\n") && file.contains("RUN pnpm run build\n") && file.ends_with("CMD [\"sh\",\"-c\",\"pnpm run start\"]\n")
        );
        let (kind, _, file) = get(&[("package.json", r#"{"devDependencies":{"vite":"1"}}"#)], json!({})).unwrap();
        assert!(kind == "static" && file.contains("COPY --from=build /app/dist /usr"));
        assert_eq!(get(&[("requirements.txt", ""), ("Procfile", "worker: a\nweb: gunicorn x\n")], json!({})).unwrap().2.lines().last(), Some("CMD [\"sh\",\"-c\",\"gunicorn x\"]"));
        assert!(get(&[("pyproject.toml", ""), ("manage.py", ""), ("shop/wsgi.py", "")], json!({})).unwrap().2.contains("gunicorn shop.wsgi"));
        assert_eq!(get(&[("go.mod", "")], json!({})).unwrap().0, "go");
        assert_eq!(get(&[("public/index.html", "")], json!({ "publishDir": "/public" })).unwrap().0, "static");
        assert!(get(&[("x", "")], json!({})).is_err());
    }

    #[test]
    fn node_for_nixpacks() {
        let get = |files: &[(&str, &str)]| nixpacks_node(&project(files).0, &Vars::new());
        assert_eq!(get(&[("package.json", "{}")]), Some(22));
        assert_eq!(get(&[("package.json", "{}"), (".tool-versions", "nodejs 20\n")]), None);
        assert_eq!(get(&[("go.mod", "")]), None);
    }
}
