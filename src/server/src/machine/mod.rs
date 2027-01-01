//! The servers Serve works on. This one and those reached over SSH have the same shape, so nothing that deploys,
//! proxies or backs up has to know where it runs.

mod files;
pub mod process;
mod ssh;

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use bollard::Docker;
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use tokio::sync::Mutex;

pub use self::{
    process::{Input, Options, Output, Process, Reader, Writer, spawn},
    ssh::{KEY_CHANGED, Pool, Target},
};
use crate::{App, access::session::Member, common::net, instance::data_dir};

pub const LOCAL: &str = "local";

/// Quotes a value for a shell.
pub fn sh(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

#[derive(Debug, Clone, FromRow, PartialEq)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub is_local: bool,
    pub host: String,
    pub port: i32,
    pub username: String,
    pub private_key_id: Option<String>,
    pub host_key: Option<String>,
    pub status: String,
    pub data_dir: String,
    /// Images of a service kept for rollbacks.
    pub image_retention: i32,
    pub proxy_kind: String,
    pub proxy_config: Value,
    pub proxy_http_port: i32,
    pub proxy_https_port: i32,
    pub proxy_ports_customized: bool,
    pub public_ip: Option<String>,
    pub wildcard_domain: Option<String>,
    pub sslip_fallback: bool,
    pub owner_organization_id: Option<String>,
    pub organization_ids: Option<Vec<String>>,
    pub mesh_index: Option<i32>,
    pub mesh: Option<Value>,
    pub tunnel: Option<Value>,
    pub tailscale: Option<Value>,
    pub trusted_proxies: Option<Value>,
}

const ROW: &str =
    "select id, name, is_local, host, port, username, private_key_id, host_key, status, data_dir, image_retention, proxy_kind, proxy_config, proxy_http_port, proxy_https_port,
  proxy_ports_customized, public_ip, wildcard_domain, sslip_fallback, owner_organization_id, organization_ids, mesh_index, mesh, tunnel, tailscale, trusted_proxies from server";

impl Row {
    pub async fn find(db: &PgPool, id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{ROW} where id = $1"))).bind(id).fetch_optional(db).await
    }

    /// The servers that use an SSH key.
    pub async fn of_key(db: &PgPool, key_id: &str) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{ROW} where private_key_id = $1"))).bind(key_id).fetch_all(db).await
    }

    pub async fn load(db: &PgPool, id: &str) -> anyhow::Result<Self> {
        Self::find(db, id).await?.context("Server not found.")
    }

    /// Who may change it: Root's admins, and the admins of the organization that brought it.
    pub fn managed_by(&self, me: &Member) -> bool {
        me.is_instance_admin || (me.is_admin && self.owner_organization_id.as_ref() == Some(&me.org.id))
    }

    /// The owner deploys to it, others when it is shared with them (null: with every organization).
    pub fn allows(&self, organization_id: &str) -> bool {
        self.owner_organization_id.as_deref() == Some(organization_id) || self.organization_ids.as_ref().is_none_or(|ids| ids.iter().any(|id| id == organization_id))
    }
}

/// One server, ready to work on.
pub struct Machine {
    pub row: Row,
    pub docker: Docker,
    ssh: Option<Arc<Pool>>,
}

impl Machine {
    pub fn is_local(&self) -> bool {
        self.ssh.is_none()
    }

    pub fn ssh(&self) -> Option<&Target> {
        self.ssh.as_ref().map(|s| s.target())
    }

    /// Where Serve keeps its files there.
    pub fn dir(&self) -> String {
        if self.is_local() { data_dir().to_string_lossy().into_owned() } else { self.row.data_dir.clone() }
    }

    pub fn path(&self, rest: &str) -> String {
        format!("{}/{rest}", self.dir().trim_end_matches('/'))
    }

    /// The network every container of Serve is in.
    pub fn network(&self) -> String {
        own_name(self.is_local(), "SERVE_NETWORK", "serve")
    }

    pub fn proxy_container(&self) -> String {
        own_name(self.is_local(), "SERVE_PROXY_CONTAINER", "serve-proxy")
    }

    /// The ports of its proxy, HTTP and HTTPS.
    pub fn proxy_ports(&self) -> (u16, u16) {
        let saved = (u16::try_from(self.row.proxy_http_port).unwrap_or(80), u16::try_from(self.row.proxy_https_port).unwrap_or(443));
        if !self.is_local() || self.row.proxy_ports_customized {
            return saved;
        }
        let port = |name: &str, default: u16| std::env::var(name).ok().and_then(|p| p.parse().ok()).unwrap_or(default);
        (port("SERVE_PROXY_HTTP_PORT", 80), port("SERVE_PROXY_HTTPS_PORT", 443))
    }

    /// Starts a shell command there. It is stopped when the result is dropped.
    pub async fn spawn(&self, command: &str) -> anyhow::Result<Process> {
        match &self.ssh {
            Some(ssh) => ssh.spawn(Some(command), None).await,
            None => process::spawn(tokio::process::Command::new("sh").arg("-c").arg(command)),
        }
    }

    /// Runs one to its end. An error is a broken connection; a command that fails has a code.
    pub async fn run(&self, command: &str) -> anyhow::Result<Output> {
        self.run_with(command, Options { limit: Some(Duration::from_secs(120)), ..Options::default() }).await
    }

    pub async fn run_with(&self, command: &str, options: Options) -> anyhow::Result<Output> {
        Ok(self.spawn(command).await?.run(options).await)
    }

    /// A command with a terminal, on another server.
    pub async fn terminal(&self, command: Option<&str>, columns: u16, rows: u16) -> anyhow::Result<Process> {
        self.ssh.as_ref().context("This server has no SSH.")?.spawn(command, Some((columns, rows))).await
    }

    /// The docker program for this server, for a shell there.
    pub fn docker_command(&self) -> String {
        match std::env::var("DOCKER_SOCKET") {
            Ok(socket) if self.is_local() && !socket.is_empty() => format!("DOCKER_HOST={} docker", sh(&format!("unix://{socket}"))),
            _ => "docker".into(),
        }
    }

    /// A login shell with a terminal, on another server.
    pub async fn shell(&self, columns: u16, rows: u16) -> anyhow::Result<Process> {
        self.ssh.as_ref().context("This server has no SSH.")?.spawn(None, Some((columns, rows))).await
    }
}

/// The Docker of another server behind a socket of this machine, for programs that talk to one themselves.
/// Dropping it closes it.
pub struct Socket {
    path: std::path::PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Socket {
    /// For `DOCKER_HOST`.
    pub fn address(&self) -> String {
        format!("unix://{}", self.path.display())
    }
}

impl Machine {
    /// Something Docker's API has that the library cannot ask for.
    pub async fn ask_docker(&self, path: &str) -> anyhow::Result<Value> {
        let over = self.socket()?;
        let own = || std::env::var("DOCKER_SOCKET").unwrap_or_else(|_| "/var/run/docker.sock".into()).into();
        let socket = over.as_ref().map_or_else(own, |s| s.path.clone());
        let client = reqwest::Client::builder().unix_socket(socket).build()?;
        Ok(client.get(format!("http://docker{path}")).send().await?.error_for_status()?.json().await?)
    }

    /// The size of each volume, and how many containers use it. Docker counts every file: that takes a while on a
    /// full disk.
    pub async fn volume_sizes(&self) -> anyhow::Result<Vec<bollard::models::Volume>> {
        let said = self.ask_docker("/system/df?type=volume").await?;
        // Docker's old and new way to say it.
        let all = [&said["Volumes"], &said["VolumeUsage"]["Items"], &said["VolumesDiskUsage"]["Items"]].into_iter().find(|l| l.is_array());
        Ok(all.cloned().map(serde_json::from_value).transpose()?.unwrap_or_default())
    }

    /// None for this server: its Docker is there already.
    pub fn socket(&self) -> anyhow::Result<Option<Socket>> {
        let Some(ssh) = self.ssh.clone() else { return Ok(None) };
        let path = std::env::temp_dir().join(format!("serve-docker-{}.sock", crate::common::ids::new_id()));
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        let task = tokio::spawn(async move {
            while let Ok((mut here, _)) = listener.accept().await {
                let ssh = ssh.clone();
                tokio::spawn(async move {
                    if let Ok(mut there) = ssh.stream("docker system dial-stdio").await {
                        let _ = tokio::io::copy_bidirectional(&mut here, &mut there).await;
                    }
                });
            }
        });
        Ok(Some(Socket { path, task }))
    }
}

/// This server's names can be set, for a second Serve on one machine.
fn own_name(local: bool, variable: &str, default: &str) -> String {
    let own = if local { std::env::var(variable).ok().filter(|v| !v.is_empty()) } else { None };
    own.unwrap_or_else(|| default.into())
}

/// The Docker API of another server: each request has a channel of its own.
fn docker_over(ssh: Arc<Pool>) -> anyhow::Result<Docker> {
    let send = move |request: bollard::BollardRequest| {
        let ssh = ssh.clone();
        Box::pin(async move {
            let failed = |e: anyhow::Error| bollard::errors::Error::IOError { err: std::io::Error::other(format!("{e:#}")) };
            let stream = ssh.stream("docker system dial-stdio").await.map_err(failed)?;
            let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
            // Terminals and `exec` take the connection over.
            tokio::spawn(connection.with_upgrades());
            let (mut head, body) = request.into_parts();
            head.headers.insert("host", hyper::header::HeaderValue::from_static("docker"));
            // Only the path: the address in it is made up.
            head.uri = head.uri.path_and_query().map_or("/", |p| p.as_str()).parse().map_err(|e| failed(anyhow::Error::from(e)))?;
            Ok(sender.send_request(hyper::Request::from_parts(head, body.boxed_unsync())).await?)
        }) as std::pin::Pin<Box<dyn Future<Output = Result<hyper::Response<hyper::body::Incoming>, bollard::errors::Error>> + Send>>
    };
    Ok(Docker::connect_with_custom_transport(send, Some("http://docker"), 120, bollard::API_DEFAULT_VERSION)?)
}

/// How to reach a server. `before`: the address used until now, kept while the name still has it.
pub async fn target(app: &App, row: &Row, before: Option<&str>) -> anyhow::Result<Target> {
    let key_id = row.private_key_id.as_ref().with_context(|| format!("Server {} has no SSH key.", row.name))?;
    let key: Option<String> = sqlx::query_scalar("select private_key from private_key where id = $1").bind(key_id).fetch_optional(&app.db).await?;
    let key = key.with_context(|| format!("The SSH key of {} was deleted.", row.name))?;
    let private_key = app.cipher.decrypt(&key).with_context(|| format!("The SSH key of {} was saved with another encryption key.", row.name))?;
    let port = u16::try_from(row.port).unwrap_or(22);
    let (host, port) = if let Some(address) = tailnet_address(row)? {
        (address, port)
    } else if let Some(tunnel) = &row.tunnel {
        (relay_host(), tunnel["relayPort"].as_u64().and_then(|p| u16::try_from(p).ok()).context("The server has no relay port.")?)
    } else {
        let host = row.host.trim_start_matches('[').trim_end_matches(']').to_owned();
        // An organization's own server may only be on the internet, and stays at the address that was checked.
        if row.owner_organization_id.is_some() {
            let found = net::addresses(&host).await.unwrap_or_default();
            if found.is_empty() || found.iter().any(|a| net::is_private(*a)) {
                bail!("{} is a private address or does not resolve. Use a public address, or add the server as one that connects out.", row.host);
            }
            let same = found.iter().find(|a| before == Some(a.to_string().as_str()));
            let address = same.or_else(|| found.iter().find(|a| a.is_ipv4())).unwrap_or(&found[0]);
            (address.to_string(), port)
        } else {
            (host, port)
        }
    };
    Ok(Target { host, port, username: row.username.clone(), private_key, host_key: row.host_key.clone() })
}

/// The address in the tailnet of a server that is in one.
fn tailnet_address(row: &Row) -> anyhow::Result<Option<String>> {
    let Some(ts) = row.tailscale.as_ref().filter(|t| !t.is_null()) else { return Ok(None) };
    let text = |key: &str| ts[key].as_str().filter(|v| !v.is_empty());
    match (text("tailnetId"), text("address")) {
        (Some(_), Some(address)) => Ok(Some(address.into())),
        _ if ts["only"] != true => Ok(None),
        (None, _) => bail!(
            "{} is reached only through Tailscale, and the Tailscale integration was removed. Connect the tailnet again in Integrations, Tailscale, and choose this server.",
            row.name
        ),
        _ => bail!("{} has not joined the tailnet yet. Run its join command on the machine.", row.name),
    }
}

/// Whether Serve runs as the containers of install.sh.
pub fn in_compose() -> bool {
    std::env::var_os("SERVE_ROLE").is_some_and(|r| !r.is_empty())
}

/// Where servers that connect out are reached.
pub fn relay_host() -> String {
    std::env::var("SERVE_RELAY_HOST").unwrap_or_else(|_| if in_compose() { "serve-worker" } else { "127.0.0.1" }.into())
}

struct Kept {
    machine: Arc<Machine>,
    at: Instant,
}

/// The servers in use. One is made again when its row changed.
#[derive(Default)]
pub struct Machines(Mutex<HashMap<String, Kept>>);

/// How long the checked address of an organization's server is used before its name is looked up again.
const ADDRESS_LIFE: Duration = Duration::from_secs(600);

impl Machines {
    pub async fn get(&self, app: &App, id: &str) -> anyhow::Result<Arc<Machine>> {
        let row = Row::load(&app.db, id).await?;
        let mut all = self.0.lock().await;
        let kept = all.get(id);
        if row.is_local {
            if let Some(kept) = kept.filter(|k| k.machine.row == row) {
                return Ok(kept.machine.clone());
            }
            let machine = Arc::new(Machine { docker: app.docker.get()?.clone(), ssh: None, row });
            all.insert(id.into(), Kept { machine: machine.clone(), at: Instant::now() });
            return Ok(machine);
        }
        let settled = row.owner_organization_id.is_none() || kept.is_some_and(|k| k.at.elapsed() < ADDRESS_LIFE);
        if let Some(kept) = kept.filter(|k| settled && k.machine.row == row) {
            return Ok(kept.machine.clone());
        }
        let before = kept.and_then(|k| k.machine.ssh());
        let next = target(app, &row, before.map(|t| t.host.as_str())).await?;
        // Same way there: the open connections go on being used.
        let ssh = match kept.and_then(|k| k.machine.ssh.clone()).filter(|_| before == Some(&next)) {
            Some(ssh) => ssh,
            None => Pool::new(next),
        };
        let machine = Arc::new(Machine { docker: docker_over(ssh.clone())?, ssh: Some(ssh), row });
        // What still runs over the old connections ends on its own.
        all.insert(id.into(), Kept { machine: machine.clone(), at: Instant::now() });
        Ok(machine)
    }

    /// Closes the connections to a server that was removed or gets another key.
    pub async fn forget(&self, id: &str) {
        if let Some(Kept { machine, .. }) = self.0.lock().await.remove(id)
            && let Some(ssh) = &machine.ssh
        {
            ssh.close().await;
        }
    }
}

impl App {
    /// A server by its id.
    pub async fn machine(&self, id: &str) -> anyhow::Result<Arc<Machine>> {
        self.machines.get(self, id).await
    }
}

#[cfg(test)]
mod tests {
    use bollard::{
        exec::{CreateExecOptions, StartExecResults},
        query_parameters::{CreateContainerOptionsBuilder, CreateImageOptionsBuilder, LogsOptionsBuilder},
    };
    use futures_util::{StreamExt, TryStreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    fn row() -> Row {
        let row = json!({});
        Row {
            id: "t".into(),
            name: "test".into(),
            is_local: false,
            host: "h".into(),
            port: 22,
            username: "root".into(),
            private_key_id: None,
            host_key: None,
            status: "ready".into(),
            data_dir: "/data/serve".into(),
            image_retention: 3,
            proxy_kind: "nginx".into(),
            proxy_config: row.clone(),
            proxy_http_port: 80,
            proxy_https_port: 443,
            proxy_ports_customized: false,
            public_ip: None,
            wildcard_domain: None,
            sslip_fallback: true,
            owner_organization_id: None,
            organization_ids: None,
            mesh_index: None,
            mesh: None,
            tunnel: None,
            tailscale: None,
            trusted_proxies: None,
        }
    }

    use serde_json::json;

    #[test]
    fn who_may_deploy() {
        let of = |owner: Option<&str>, shared: Option<Vec<&str>>| Row {
            owner_organization_id: owner.map(str::to_owned),
            organization_ids: shared.map(|s| s.into_iter().map(str::to_owned).collect()),
            ..row()
        };
        assert!(of(None, None).allows("a") && of(Some("a"), Some(vec![])).allows("a") && of(None, Some(vec!["a"])).allows("a"));
        assert!(!of(Some("b"), Some(vec![])).allows("a"));
        assert_eq!(sh("it's"), r"'it'\''s'");
    }

    #[test]
    fn a_tailnet_address_wins() {
        let of = |t: Value| tailnet_address(&Row { tailscale: Some(t), ..row() });
        assert_eq!(of(json!({ "tailnetId": "t", "address": "100.1.1.1" })).unwrap().as_deref(), Some("100.1.1.1"));
        assert!(of(json!({ "only": false })).unwrap().is_none() && of(json!({ "only": true })).is_err() && of(json!({ "only": true, "tailnetId": "t" })).is_err());
    }

    async fn files(m: &Machine, dir: &str) {
        let file = format!("{dir}/a b/ü'x.conf");
        assert!(m.write(&file, "one\n", None).await.unwrap() && !m.write(&file, "one\n", None).await.unwrap() && m.write(&file, "two", Some(0o600)).await.unwrap());
        assert!(!m.write(&file, "two", Some(0o600)).await.unwrap());
        assert_eq!(m.run(&format!("stat -c %a {}", sh(&file))).await.unwrap().stdout.trim(), "600");
        assert_eq!((m.read_text(&file).await.unwrap().as_str(), m.read_from(&file, 1, 1).await.unwrap()), ("two", b"w".to_vec()));
        let binary: Vec<u8> = (0..=255).cycle().take(300_000).collect();
        m.write(&format!("{dir}/bin"), binary.clone(), None).await.unwrap();
        assert_eq!(m.read(&format!("{dir}/bin")).await.unwrap(), binary);
        let stat = m.stat(&format!("{dir}/bin")).await.unwrap().unwrap();
        assert!(stat.size == 300_000 && !stat.is_dir && m.stat(dir).await.unwrap().unwrap().is_dir && m.stat(&format!("{dir}/no")).await.unwrap().is_none());
        m.make_dir(&format!("{dir}/.h/i")).await.unwrap();
        let mut names = m.list(dir).await.unwrap();
        names.sort();
        assert_eq!(names, [".h", "a b", "bin"]);
        assert!(m.list(&format!("{dir}/no")).await.unwrap().is_empty() && m.exists(&file).await.unwrap() && !m.exists(&format!("{dir}/no")).await.unwrap());
        // A link that leads outside is not followed.
        m.run(&format!("mkdir -p {dir}/in {dir}/out && touch {dir}/in/x {dir}/out/y && ln -s {dir}/out {dir}/in/link", dir = sh(dir))).await.unwrap().ok().unwrap();
        m.remove_inside(&format!("{dir}/in"), &["x".into(), "link/y".into(), "../out/y".into()]).await.unwrap();
        assert!(!m.exists(&format!("{dir}/in/x")).await.unwrap() && m.exists(&format!("{dir}/out/y")).await.unwrap());
        m.remove(dir).await.unwrap();
        assert!(!m.exists(dir).await.unwrap());
        for bad in ["/", "/data", "x/y", "/a/../b"] {
            assert!(m.remove(bad).await.is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn local_files() {
        let docker = docker_over(Pool::new(Target { host: "127.0.0.1".into(), port: 1, username: String::new(), private_key: String::new(), host_key: None })).unwrap();
        let dir = std::env::temp_dir().join(format!("serve-test-{}", crate::common::ids::new_id()));
        files(&Machine { row: row(), docker, ssh: None }, dir.to_str().unwrap()).await;
    }

    /// Needs a server: SERVE_TEST_SSH=user@host:port and SERVE_TEST_KEY=<key file>. See src/server/tests/host.sh.
    #[tokio::test]
    #[ignore = "needs a server to sign in to"]
    async fn another_server() {
        let place = std::env::var("SERVE_TEST_SSH").unwrap();
        let (username, address) = place.split_once('@').unwrap();
        let (host, port) = address.rsplit_once(':').unwrap();
        let private_key = std::fs::read_to_string(std::env::var("SERVE_TEST_KEY").unwrap()).unwrap();
        let open = Target { host: host.into(), port: port.parse().unwrap(), username: username.into(), private_key, host_key: None };
        let key = Pool::check(&open).await.unwrap();
        assert!(key.starts_with("ssh-") || key.starts_with("ecdsa-"), "{key}");
        let other = Pool::check(&Target { host_key: Some(format!("{key}x")), ..open.clone() }).await.unwrap_err();
        assert_eq!(other.to_string(), KEY_CHANGED);
        assert!(Pool::check(&Target { username: "nobody".into(), ..open.clone() }).await.unwrap_err().to_string().starts_with("SSH rejected the key"));
        assert!(Pool::check(&Target { port: 1, ..open.clone() }).await.unwrap_err().to_string().starts_with("Connection refused"));

        let ssh = Pool::new(Target { host_key: Some(key), ..open });
        let m = Arc::new(Machine { row: row(), docker: docker_over(ssh.clone()).unwrap(), ssh: Some(ssh) });
        files(&m, "/tmp/serve-test").await;
        let out = m.run_with("cat; echo no >&2; exit 3", Options { input: Input::Text("ü\n".into()), ..Options::default() }).await.unwrap();
        assert_eq!((out.code, out.stdout.as_str(), out.stderr.as_str()), (3, "ü\n", "no\n"));
        assert_eq!(m.run_with("sleep 9", Options { limit: Some(Duration::from_millis(300)), ..Options::default() }).await.unwrap().code, 124);
        // More at once than one connection has room for.
        let many = futures_util::future::join_all((0..60).map(|i| {
            let m = m.clone();
            async move { m.run(&format!("sleep 0.1; echo {i}")).await.unwrap().stdout.trim().parse::<i32>().unwrap() }
        }));
        assert_eq!(many.await, (0..60).collect::<Vec<_>>());
        // A megabyte each way.
        let big = vec![b'x'; 1 << 20];
        assert_eq!(m.run_with("wc -c", Options { input: Input::Text(big), ..Options::default() }).await.unwrap().stdout.trim(), "1048576");
        assert_eq!(m.run("head -c 1048576 /dev/zero | tr '\\0' y").await.unwrap().stdout.len(), 1 << 20);

        // A terminal.
        let mut shell = m.shell(80, 24).await.unwrap();
        shell.resize.as_ref().unwrap().send((100, 30)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        shell.stdin.as_mut().unwrap().write_all(b"stty size; exit 5\n").await.unwrap();
        let mut said = String::new();
        shell.stdout.read_to_string(&mut said).await.unwrap();
        assert!(said.contains("30 100"), "{said}");
        assert_eq!(shell.wait().await, 5);

        // Docker on it.
        let d = &m.docker;
        assert!(d.version().await.unwrap().version.is_some());
        let image = CreateImageOptionsBuilder::default().from_image("alpine").tag("3").build();
        d.create_image(Some(image), None, None).try_collect::<Vec<_>>().await.unwrap();
        let config = bollard::models::ContainerCreateBody {
            image: Some("alpine:3".into()),
            cmd: Some(["sh", "-c", "echo hello; sleep 60"].map(str::to_owned).into()),
            ..Default::default()
        };
        let name = format!("t-{}", crate::common::ids::new_id());
        d.create_container(Some(CreateContainerOptionsBuilder::default().name(&name).build()), config).await.unwrap();
        d.start_container(&name, None).await.unwrap();
        let exec = CreateExecOptions { attach_stdin: Some(true), attach_stdout: Some(true), cmd: Some(vec!["cat"]), ..Default::default() };
        let exec = d.create_exec(&name, exec).await.unwrap().id;
        let StartExecResults::Attached { mut output, mut input } = d.start_exec(&exec, None).await.unwrap() else { panic!("not attached") };
        input.write_all(b"through\n").await.unwrap();
        input.shutdown().await.unwrap();
        assert_eq!(output.next().await.unwrap().unwrap().to_string(), "through\n");
        let logs: Vec<String> = d.logs(&name, Some(LogsOptionsBuilder::default().stdout(true).build())).map(|l| l.unwrap().to_string()).collect().await;
        assert_eq!(logs, ["hello\n"]);
        // Many requests at once.
        futures_util::future::join_all((0..40).map(|_| d.inspect_container(&name, None))).await.into_iter().for_each(|r| assert!(r.is_ok(), "{r:?}"));
        d.remove_container(&name, Some(bollard::query_parameters::RemoveContainerOptionsBuilder::default().force(true).build())).await.unwrap();
    }
}
