import { ACCOUNT_TABLE_NAMES } from "@/server/backups/sql-filter";
import type { DbEngine } from "@/server/services/types";
import { INFLUX_ORG, influxBackup, influxEnv, influxRestore } from "./influx";

export type EngineInfo = {
  engine: DbEngine;
  label: string;
  image: string;
  versions: string[];
  defaultVersion: string;
  port: number;
  dataPath: string;
  defaultUser: string;
  defaultDatabase: string;
  /** Whether the engine has a configurable user/database. */
  hasUser: boolean;
  hasDatabase: boolean;
  env: (c: EngineCreds) => Record<string, string>;
  command?: (c: EngineCreds) => string[] | undefined;
  healthcheck: (c: EngineCreds) => string[];
  url: (c: EngineCreds & { host: string; port: number }) => string;
  /** Shell command run inside the container that writes a dump to stdout. */
  backupCommand: (c: EngineCreds) => string;
  /** Shell command run inside the container that restores a dump from stdin. */
  restoreCommand: (c: EngineCreds) => string;
  /** MongoDB: restores only the users and roles of a dump from stdin, keeping Serve's account. */
  restoreUsersCommand?: (c: EngineCreds) => string;
  /** The same for a backup of several databases (a packed folder of dumps). */
  restoreFolderUsersCommand?: (c: EngineCreds) => string;
  backupExtension: string;
  /**
   * A backup of several databases of the server (each restored as a database of its own), and its
   * file's extension. Without it, backups take the main database (MongoDB: every database).
   */
  backupDatabasesCommand?: (c: EngineCreds, databases: string[], users?: boolean) => { command: string; extension: string };
  /** MongoDB: restores that backup (a packed folder of dumps) from stdin. */
  restoreFolderCommand?: (c: EngineCreds) => string;

  /** Server process argv when Serve passes arguments (image default otherwise). */
  server?: string[];
  /** User the server runs as inside the container (owns TLS keys). */
  runAs: string;
  /** The image's entrypoint script, used when Serve wraps the start command. */
  entrypoint: string;
  /** Image repositories of the same engine family (for custom images). */
  imagePattern: RegExp;
  /** Runs files in /docker-entrypoint-initdb.d on an empty data directory. */
  initScripts: boolean;
  /** How a custom configuration is applied. */
  config: EngineConfig;
  /** Server arguments that turn on TLS with files in `dir`. Undefined: not supported. */
  tlsArgs?: (dir: string, mode: "prefer" | "require") => string[];
  /** Port in the container that takes TLS connections, when it is not `port` (published as the public port). */
  tlsPort?: (mode: "prefer" | "require") => number;
  /** A configuration file that turns on TLS, for engines configured by file rather than arguments. */
  tlsFile?: (dir: string) => { path: string; file: string; content: string };
};

export type EngineConfig = { kind: "pg-args"; placeholder: string } | { kind: "file"; path: string; args?: (path: string) => string[]; placeholder: string; file: string };

export type EngineCreds = {
  username: string;
  password: string;
  database: string;
  /** TLS is on and required: in-container clients must use it too. */
  tlsRequired?: boolean;
  /** InfluxDB: the token that may do everything, and the organization the data is in. */
  token?: string;
  org?: string;
};

const sh = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;

/**
 * A libpq connection string naming only the database, for psql, pg_dump and pg_restore -d: a plain
 * name with = in it (like "host=x") would be read as connection options.
 */
export const pgDbname = (database: string) => `dbname='${database.replace(/[\\']/g, "\\$&")}'`;
/** psql's \connect to a database by name, keeping the user and host (a name alone may be read as options too). */
export const pgConnectLine = (database: string) => `\\connect -reuse-previous=on "${pgDbname(database).replace(/"/g, '""')}"`;

// The password in the environment: an argument shows in the host's process list.
/**
 * MySQL's account tables (users, passwords, rights) as a dump of its mysql database, after the
 * databases: a restore takes them only when asked for, and never Serve's own account.
 */
const myAccountsDump = (client: string, dump: string) =>
  `T=$(${client} -uroot -N -B -e ${sh(`SELECT table_name FROM information_schema.tables WHERE table_schema = 'mysql' AND table_type = 'BASE TABLE' AND table_name IN (${ACCOUNT_TABLE_NAMES.map((t) => `'${t}'`).join(", ")})`)}) && [ -n "$T" ] && printf '%s\\n' '' '-- Current Database: \`mysql\`' '' 'USE \`mysql\`;' && ${dump} -uroot --single-transaction --skip-triggers mysql $T`;

/** clickhouse-client as the given login, its password in the environment (not an argument, visible in ps). */
export const chClient = (c: EngineCreds) => `CLICKHOUSE_PASSWORD=${sh(c.password)} clickhouse-client -u ${sh(c.username)} -d ${sh(c.database)}`;
/** A name as a ClickHouse identifier in a statement: backslashes escaped first, then backticks. */
export const chIdent = (name: string) => `\`${name.replaceAll("\\", "\\\\").replaceAll("`", "\\`")}\``;
/** A table name as a ClickHouse identifier: `name`, with ` and \ escaped. */
const chQuoted = "concat('`', replaceAll(replaceAll(name, '\\\\', '\\\\\\\\'), '`', '\\\\`'), '`')";
/**
 * ClickHouse dump as SQL: drops, then each table's CREATE and its rows as INSERT statements, then
 * views and dictionaries (created last, so restoring rows does not feed old materialized views twice).
 * Rows are dumped for tables that store them; other engines (Kafka, URL, Distributed…) keep only their schema.
 */
function clickhouseBackup(c: EngineCreds) {
  const where = "database = currentDatabase() AND NOT is_temporary AND name NOT LIKE '.inner%'";
  const late = "(engine = 'Dictionary' OR engine LIKE '%View')";
  const stores = "(engine LIKE '%MergeTree' OR engine IN ('Log', 'TinyLog', 'StripeLog', 'Memory'))";
  return [
    "set -e",
    `ch() { ${chClient(c)} "$@"; }`,
    `ch -q ${sh(`SELECT concat('DROP ', if(engine = 'Dictionary', 'DICTIONARY', 'TABLE'), ' IF EXISTS ', ${chQuoted}, ';') FROM system.tables WHERE ${where} ORDER BY ${late} DESC, name FORMAT TSVRaw`)}`,
    `list=$(ch -q ${sh(`SELECT name, ${chQuoted}, ${stores} AND NOT ${late} FROM system.tables WHERE ${where} ORDER BY ${late}, name FORMAT TSVRaw`)})`,
    `printf '%s\\n' "$list" | while IFS="$(printf '\\t')" read -r name quoted rows; do`,
    `  [ -n "$name" ] || continue`,
    `  ch -q ${sh(`SELECT create_table_query FROM system.tables WHERE database = currentDatabase() AND name = {n:String} FORMAT TSVRaw`)} --param_n="$name" </dev/null`,
    `  echo ";"`,
    `  if [ "$rows" = 1 ]; then ch -q ${sh("SELECT * FROM {n:Identifier} FORMAT SQLInsert")} --param_n="$name" --output_format_sql_insert_table_name="$quoted" </dev/null; fi`,
    "done",
  ].join("\n");
}

/**
 * Restores a ClickHouse SQL file. clickhouse-client reads all of stdin before it runs a multi-query
 * script, so the file is fed to it in parts of about 16 MB, each ending at a line that ends a statement.
 */
function clickhouseRestore(c: EngineCreds) {
  // A dump of several databases switches with USE: each part starts in the database the last USE named.
  const awk = [
    'BEGIN { cmd = ENVIRON["SERVE_CH"] }',
    "/^USE / { use = $0 }",
    '{ if (n == 0 && use != "" && $0 !~ /^USE /) print use | cmd; print | cmd; n += length($0) + 1 }',
    "/;[ \\t\\r]*$/ && n >= 16777216 { if (close(cmd)) { failed = 1; exit 1 } n = 0 }",
    "END { if (failed) exit 1; if (n && close(cmd)) exit 1 }",
  ].join("\n");
  return `SERVE_CH=${sh(`${chClient(c)} --multiquery`)} awk ${sh(awk)}`;
}

/**
 * Listing and removing the databases of a server, for a restore that leaves it holding exactly the
 * backup. `system`: the engine's own databases, never touched. `clear` empties a database in place
 * where it cannot be removed (ClickHouse's default). Null: the engine has no databases to list.
 */
export function serverDatabases(engine: string, c: EngineCreds) {
  const pg = (sql: string) => `PGPASSWORD=${sh(c.password)} psql -X -At -v ON_ERROR_STOP=1 -U ${sh(c.username)} -d postgres -c ${sh(sql)}`;
  const my = (client: string, sql: string) => `MYSQL_PWD=${sh(c.password)} ${client} -uroot -N -B -e ${sh(sql)}`;
  const mongo = (js: string) => `mongosh --quiet${mongoTls(c)} -u ${sh(c.username)} -p ${sh(c.password)} --authenticationDatabase admin --eval ${sh(js)}`;
  const ch = (sql: string) => `${chClient({ ...c, database: "default" })} --multiquery -q ${sh(sql)}`;
  const pgIdent = (n: string) => `"${n.replaceAll('"', '""')}"`;
  const myIdent = (n: string) => `\`${n.replaceAll("`", "``")}\``;
  switch (engine) {
    case "postgres":
      return {
        system: ["postgres", "template0", "template1"],
        list: pg("SELECT datname FROM pg_database WHERE NOT datistemplate"),
        // Its connections closed first, then removed: works on every version (WITH (FORCE) needs 13).
        drop: (n: string) =>
          `PGPASSWORD=${sh(c.password)} psql -X -At -v ON_ERROR_STOP=1 -U ${sh(c.username)} -d postgres -c ${sh(`SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '${n.replaceAll("'", "''")}' AND pid <> pg_backend_pid()`)} -c ${sh(`DROP DATABASE IF EXISTS ${pgIdent(n)}`)}`,
      };
    case "mysql":
    case "mariadb":
      return {
        system: ["mysql", "sys", "information_schema", "performance_schema"],
        list: my(engine, "SHOW DATABASES"),
        drop: (n: string) => my(engine, `DROP DATABASE IF EXISTS ${myIdent(n)}`),
      };
    case "mongodb":
      return {
        system: ["admin", "local", "config"],
        list: mongo("db.adminCommand({ listDatabases: 1, nameOnly: true }).databases.forEach((d) => print(d.name))"),
        drop: (n: string) => mongo(`db.getSiblingDB(${JSON.stringify(n)}).dropDatabase()`),
      };
    case "clickhouse":
      return {
        system: ["system", "INFORMATION_SCHEMA", "information_schema"],
        list: ch("SHOW DATABASES"),
        // default cannot be removed: its tables are.
        create: (n: string) => ch(`CREATE DATABASE IF NOT EXISTS ${chIdent(n)}`),
        drop: (n: string) =>
          n === "default"
            ? // Nothing to drop is no query at all (clickhouse-client refuses an empty one).
              `Q="$(${ch(`SELECT concat('DROP TABLE IF EXISTS \`default\`.', ${chQuoted}, ';') FROM system.tables WHERE database = 'default' FORMAT TSVRaw`)})" && { [ -z "$Q" ] || ${chClient({ ...c, database: "default" })} --multiquery -q "$Q"; }`
            : ch(`DROP DATABASE IF EXISTS ${chIdent(n)}`),
      };
    default:
      return null;
  }
}

/** redis-cli / valkey-cli with auth, over TLS when the server only speaks TLS. */
/** The client with its password in the environment, not on its command line (visible in ps). */
export const rcli = (bin: string, c: EngineCreds) =>
  `REDISCLI_AUTH=${sh(c.password)} VALKEYCLI_AUTH=${sh(c.password)} ${bin} --no-auth-warning${c.tlsRequired ? " --tls --insecure" : ""}`;
export const mongoTls = (c: EngineCreds) => (c.tlsRequired ? " --tls --tlsAllowInvalidCertificates" : "");
/** mongodump / mongorestore spell the TLS options differently from mongosh. */
export const mongoToolsTls = (c: EngineCreds) => (c.tlsRequired ? " --ssl --sslAllowInvalidCertificates --sslAllowInvalidHostnames" : "");
/**
 * Restores the users and roles of a dump (from stdin) without losing Serve's own account: a
 * temporary admin restores them (merged, nothing is dropped), then sets Serve's account back to
 * its password and root role, and removes itself. A dump user with Serve's name is replaced too.
 */
const mongoRestoreUsers = (c: EngineCreds, folder = false) => {
  const shell = (user: string, pass: string) => `mongosh --quiet${mongoTls(c)} -u ${user} -p ${pass} --authenticationDatabase admin`;
  const reset = [
    'const a = db.getSiblingDB("admin");',
    'const roles = [{ role: "root", db: "admin" }];',
    "if (a.getUser(process.env.SU)) a.updateUser(process.env.SU, { pwd: process.env.SP, roles });",
    "else a.createUser({ user: process.env.SU, pwd: process.env.SP, roles });",
    "a.dropUser(process.env.T);",
  ].join(" ");
  return [
    // A backup of several databases is a packed folder of dumps, its users in admin's.
    ...(folder ? ["D=$(mktemp -d)", "trap 'rm -rf \"$D\"' EXIT", 'tar -xzf - -C "$D" || exit 1'] : []),
    `export SU=${sh(c.username)} SP=${sh(c.password)}`,
    "export T=serve-restore-$(head -c 8 /dev/urandom | od -An -tx1 | tr -d ' \n') TP=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')",
    `${shell('"$SU"', '"$SP"')} --eval 'db.getSiblingDB("admin").createUser({ user: process.env.T, pwd: process.env.TP, roles: ["root"] })' >/dev/null || exit 1`,
    `mongorestore${mongoToolsTls(c)} ${folder ? '--archive="$D/serve-users.archive.gz" --gzip' : "--archive --gzip"} --nsInclude='admin.system.users' --nsInclude='admin.system.roles' --nsInclude='admin.system.version' -u "$T" -p "$TP" --authenticationDatabase admin; rc=$?`,
    `${shell('"$T"', '"$TP"')} --eval ${sh(reset)} >/dev/null || rc=1`,
    "exit $rc",
  ].join("\n");
};

/** Restores an RDB dump into a server that persists with (multi-part) AOF, then restarts. */
const aofRestore = (cli: string, user: string) =>
  [
    // Stop persisting so the shutdown before the restart cannot overwrite the restored data.
    `${cli} CONFIG SET appendonly no >/dev/null`,
    `${cli} CONFIG SET save "" >/dev/null`,
    "rm -rf /data/appendonlydir.serve && mkdir -p /data/appendonlydir.serve",
    "cat > /data/appendonlydir.serve/appendonly.aof.1.base.rdb",
    "printf 'file appendonly.aof.1.base.rdb seq 1 type b\\n' > /data/appendonlydir.serve/appendonly.aof.manifest",
    "cp /data/appendonlydir.serve/appendonly.aof.1.base.rdb /data/dump.rdb",
    "rm -rf /data/appendonlydir /data/appendonly.aof && mv /data/appendonlydir.serve /data/appendonlydir",
    `chown -R ${user} /data 2>/dev/null; echo "Restored the dump. The database restarts to load it."`,
  ].join(" && ");
/** TLS only, on 6379: Redis has no optional TLS on one port. */
const redisTls = (dir: string) => [
  "--port",
  "0",
  "--tls-port",
  "6379",
  "--tls-cert-file",
  `${dir}/server.crt`,
  "--tls-key-file",
  `${dir}/server.key`,
  "--tls-ca-cert-file",
  `${dir}/ca.crt`,
  "--tls-auth-clients",
  "no",
];
const mysqlTls = (dir: string, mode: "prefer" | "require") => [
  `--ssl-ca=${dir}/ca.crt`,
  `--ssl-cert=${dir}/server.crt`,
  `--ssl-key=${dir}/server.key`,
  ...(mode === "require" ? ["--require-secure-transport=ON"] : []),
];

export const engines: Record<DbEngine, EngineInfo> = {
  postgres: {
    engine: "postgres",
    label: "PostgreSQL",
    image: "postgres",
    versions: ["19-alpine", "18-alpine", "17-alpine", "16-alpine", "15-alpine"],
    defaultVersion: "18-alpine",
    port: 5432,
    dataPath: "/var/lib/postgresql/data",
    defaultUser: "postgres",
    defaultDatabase: "app",
    hasUser: true,
    hasDatabase: true,
    env: (c) => ({
      POSTGRES_USER: c.username,
      POSTGRES_PASSWORD: c.password,
      POSTGRES_DB: c.database,
      PGDATA: "/var/lib/postgresql/data/pgdata",
    }),
    healthcheck: (c) => ["CMD-SHELL", `pg_isready -U ${sh(c.username)} -d ${sh(c.database)}`],
    url: (c) => `postgresql://${encodeURIComponent(c.username)}:${encodeURIComponent(c.password)}@${c.host}:${c.port}/${encodeURIComponent(c.database)}`,
    backupCommand: (c) => `PGPASSWORD=${sh(c.password)} pg_dump -U ${sh(c.username)} -d ${sh(pgDbname(c.database))} -Fc`,
    // Plain SQL, a \connect before each database: the restore keeps them apart and creates the missing ones.
    // users: the server's roles and their passwords first (restored only when asked for).
    backupDatabasesCommand: (c, databases, users) => ({
      command: [
        "set -e",
        "(set -o pipefail) 2>/dev/null && set -o pipefail",
        `export PGPASSWORD=${sh(c.password)}`,
        `{ ${users ? `pg_dumpall -U ${sh(c.username)} -l ${sh(c.database)} --roles-only; ` : ""}${databases
          .map(
            (d) =>
              `printf '%s\\n' ${sh(pgConnectLine(d))}; pg_dump -U ${sh(c.username)} -d ${sh(pgDbname(d))} --clean --if-exists --no-owner${users ? "" : " --no-privileges"} -Fp`,
          )
          .join("; ")}; } | gzip -c`,
      ].join("\n"),
      extension: "sql.gz",
    }),
    restoreCommand: (c) => `PGPASSWORD=${sh(c.password)} pg_restore -U ${sh(c.username)} -d ${sh(pgDbname(c.database))} --clean --if-exists --no-owner --no-privileges`,
    backupExtension: "dump",
    server: ["postgres"],
    runAs: "postgres",
    entrypoint: "docker-entrypoint.sh",
    imagePattern: /(^|\/)(postgres|postgis|pgvector|timescaledb[\w-]*|paradedb|pgvecto-rs|supabase-postgres|postgresql)(:|$)/i,
    initScripts: true,
    config: { kind: "pg-args", placeholder: "max_connections = 200\nshared_buffers = 256MB\nwork_mem = 16MB\nlog_min_duration_statement = 500" },
    tlsArgs: (dir, mode) => [
      "-c",
      "ssl=on",
      "-c",
      `ssl_cert_file=${dir}/server.crt`,
      "-c",
      `ssl_key_file=${dir}/server.key`,
      "-c",
      `ssl_ca_file=${dir}/ca.crt`,
      // Require: the start step writes this file: no plain TCP from outside the container's networks.
      ...(mode === "require" ? ["-c", `hba_file=${dir}/pg_hba.conf`] : []),
    ],
  },
  mysql: {
    engine: "mysql",
    label: "MySQL",
    image: "mysql",
    versions: ["26", "9.7", "8.4", "8.0"],
    defaultVersion: "9.7",
    port: 3306,
    dataPath: "/var/lib/mysql",
    defaultUser: "app",
    defaultDatabase: "app",
    hasUser: true,
    hasDatabase: true,
    env: (c) => ({
      MYSQL_ROOT_PASSWORD: c.password,
      MYSQL_DATABASE: c.database,
      ...(c.username !== "root" ? { MYSQL_USER: c.username, MYSQL_PASSWORD: c.password } : {}),
    }),
    healthcheck: (c) => ["CMD-SHELL", `MYSQL_PWD=${sh(c.password)} mysqladmin ping -h 127.0.0.1 -uroot --silent`],
    url: (c) => `mysql://${encodeURIComponent(c.username)}:${encodeURIComponent(c.password)}@${c.host}:${c.port}/${encodeURIComponent(c.database)}`,
    // No GTID set in the dump: MySQL 9 keeps one by default, and a server refuses a dump that would
    // set its executed transactions (a restore over itself, or into another server).
    backupCommand: (c) => `MYSQL_PWD=${sh(c.password)} mysqldump -uroot --single-transaction --set-gtid-purged=OFF --routines --triggers --databases ${sh(c.database)}`,
    backupDatabasesCommand: (c, databases, users) => ({
      command: `export MYSQL_PWD=${sh(c.password)}; mysqldump -uroot --single-transaction --set-gtid-purged=OFF --routines --triggers --databases ${databases.map(sh).join(" ")}${users ? ` && ${myAccountsDump("mysql", "mysqldump --set-gtid-purged=OFF")}` : ""}`,
      extension: "sql.gz",
    }),
    restoreCommand: (c) => `MYSQL_PWD=${sh(c.password)} mysql -uroot ${sh(c.database)}`,
    backupExtension: "sql.gz",
    server: ["mysqld"],
    runAs: "mysql",
    entrypoint: "docker-entrypoint.sh",
    imagePattern: /(^|\/)(mysql|mysql-server|percona|percona-server)(:|$)/i,
    initScripts: true,
    config: {
      kind: "file",
      path: "/etc/mysql/conf.d/serve.cnf",
      file: "my.cnf",
      placeholder: "[mysqld]\nmax_connections = 300\ninnodb_buffer_pool_size = 512M\nslow_query_log = 1",
    },
    tlsArgs: mysqlTls,
  },
  mariadb: {
    engine: "mariadb",
    label: "MariaDB",
    image: "mariadb",
    versions: ["13", "12", "11", "10.11"],
    defaultVersion: "12",
    port: 3306,
    dataPath: "/var/lib/mysql",
    defaultUser: "app",
    defaultDatabase: "app",
    hasUser: true,
    hasDatabase: true,
    env: (c) => ({
      MARIADB_ROOT_PASSWORD: c.password,
      MARIADB_DATABASE: c.database,
      ...(c.username !== "root" ? { MARIADB_USER: c.username, MARIADB_PASSWORD: c.password } : {}),
    }),
    healthcheck: () => ["CMD", "healthcheck.sh", "--connect", "--innodb_initialized"],
    url: (c) => `mysql://${encodeURIComponent(c.username)}:${encodeURIComponent(c.password)}@${c.host}:${c.port}/${encodeURIComponent(c.database)}`,
    backupCommand: (c) => `MYSQL_PWD=${sh(c.password)} mariadb-dump -uroot --single-transaction --routines --triggers --databases ${sh(c.database)}`,
    backupDatabasesCommand: (c, databases, users) => ({
      command: `export MYSQL_PWD=${sh(c.password)}; mariadb-dump -uroot --single-transaction --routines --triggers --databases ${databases.map(sh).join(" ")}${users ? ` && ${myAccountsDump("mariadb", "mariadb-dump")}` : ""}`,
      extension: "sql.gz",
    }),
    restoreCommand: (c) => `MYSQL_PWD=${sh(c.password)} mariadb -uroot ${sh(c.database)}`,
    backupExtension: "sql.gz",
    server: ["mariadbd"],
    runAs: "mysql",
    entrypoint: "docker-entrypoint.sh",
    imagePattern: /(^|\/)mariadb(:|$)/i,
    initScripts: true,
    config: { kind: "file", path: "/etc/mysql/conf.d/serve.cnf", file: "my.cnf", placeholder: "[mariadbd]\nmax_connections = 300\ninnodb_buffer_pool_size = 512M" },
    tlsArgs: mysqlTls,
  },
  mongodb: {
    engine: "mongodb",
    label: "MongoDB",
    image: "mongo",
    versions: ["9", "8", "7"],
    defaultVersion: "9",
    port: 27017,
    dataPath: "/data/db",
    defaultUser: "root",
    defaultDatabase: "app",
    hasUser: true,
    hasDatabase: true,
    env: (c) => ({
      MONGO_INITDB_ROOT_USERNAME: c.username,
      MONGO_INITDB_ROOT_PASSWORD: c.password,
      MONGO_INITDB_DATABASE: c.database,
    }),
    healthcheck: (c) => ["CMD-SHELL", `mongosh --quiet${mongoTls(c)} --eval "db.adminCommand('ping').ok" | grep -q 1`],
    url: (c) => `mongodb://${encodeURIComponent(c.username)}:${encodeURIComponent(c.password)}@${c.host}:${c.port}/${encodeURIComponent(c.database)}?authSource=admin`,
    backupCommand: (c) => `mongodump --quiet${mongoToolsTls(c)} --archive --gzip -u ${sh(c.username)} -p ${sh(c.password)} --authenticationDatabase admin`,
    // mongodump takes one --db at a time (and no filter): each goes into a folder, packed into one file.
    backupDatabasesCommand: (c, databases) => ({
      command: [
        "set -e",
        "D=$(mktemp -d)",
        "trap 'rm -rf \"$D\"' EXIT",
        ...databases.map((d) => `mongodump --quiet${mongoToolsTls(c)} -u ${sh(c.username)} -p ${sh(c.password)} --authenticationDatabase admin --db ${sh(d)} --out "$D" >&2`),
        // The users and roles too (they live in admin, with the auth schema mongorestore needs for them):
        // restored only when asked for.
        // As an archive: a dump folder of admin lacks the auth schema mongorestore needs for users.
        `mongodump --quiet${mongoToolsTls(c)} -u ${sh(c.username)} -p ${sh(c.password)} --authenticationDatabase admin --db admin --archive="$D/serve-users.archive.gz" --gzip >&2 || true`,
        'tar -C "$D" -czf - .',
      ].join("\n"),
      extension: "dir.tar.gz",
    }),
    /** Restores a backup of several databases (a packed dump folder) from stdin. */
    restoreFolderCommand: (c) =>
      [
        "D=$(mktemp -d)",
        "trap 'rm -rf \"$D\"' EXIT",
        'tar -xzf - -C "$D" || exit 1',
        `mongorestore${mongoToolsTls(c)} --drop --nsExclude='admin.system.*' -u ${sh(c.username)} -p ${sh(c.password)} --authenticationDatabase admin --dir "$D"`,
      ].join("\n"),
    // Not quiet: its progress goes to the restore log. Users and roles of the dump stay out: a dump
    // of all databases from another install would replace the account Serve connects with.
    restoreCommand: (c) =>
      `mongorestore${mongoToolsTls(c)} --archive --gzip --drop --nsExclude='admin.system.*' -u ${sh(c.username)} -p ${sh(c.password)} --authenticationDatabase admin`,
    restoreUsersCommand: mongoRestoreUsers,
    restoreFolderUsersCommand: (c) => mongoRestoreUsers(c, true),
    backupExtension: "archive.gz",
    server: ["mongod"],
    runAs: "mongodb",
    entrypoint: "docker-entrypoint.sh",
    imagePattern: /(^|\/)(mongo|mongodb-community-server|percona-server-mongodb)(:|$)/i,
    initScripts: true,
    config: {
      kind: "file",
      path: "/etc/serve/mongod.conf",
      file: "mongod.conf",
      args: (p) => ["--config", p],
      placeholder: "operationProfiling:\n  slowOpThresholdMs: 200\nstorage:\n  wiredTiger:\n    engineConfig:\n      cacheSizeGB: 1",
    },
    tlsArgs: (dir, mode) => [
      "--tlsMode",
      mode === "require" ? "requireTLS" : "preferTLS",
      "--tlsCertificateKeyFile",
      `${dir}/server.pem`,
      "--tlsCAFile",
      `${dir}/ca.crt`,
      "--tlsAllowConnectionsWithoutCertificates",
    ],
  },
  redis: {
    engine: "redis",
    label: "Redis",
    image: "redis",
    versions: ["8-alpine", "7-alpine"],
    defaultVersion: "8-alpine",
    port: 6379,
    dataPath: "/data",
    defaultUser: "default",
    defaultDatabase: "0",
    hasUser: false,
    hasDatabase: false,
    env: () => ({}),
    command: (c) => ["redis-server", "--requirepass", c.password, "--appendonly", "yes"],
    healthcheck: (c) => ["CMD-SHELL", `${rcli("redis-cli", c)} ping | grep -q PONG`],
    url: (c) => `redis://default:${encodeURIComponent(c.password)}@${c.host}:${c.port}`,
    backupCommand: (c) => `${rcli("redis-cli", c)} --rdb /tmp/serve-backup.rdb >/dev/null && cat /tmp/serve-backup.rdb && rm -f /tmp/serve-backup.rdb`,
    // With appendonly on, startup loads the AOF only: install the dump as the AOF base file.
    restoreCommand: (c) => aofRestore(rcli("redis-cli", c), "redis"),
    backupExtension: "rdb",
    runAs: "redis",
    entrypoint: "docker-entrypoint.sh",
    imagePattern: /(^|\/)(redis|redis-stack-server|keydb)(:|$)/i,
    initScripts: false,
    config: { kind: "file", path: "/etc/serve/redis.conf", file: "redis.conf", placeholder: "maxmemory 256mb\nmaxmemory-policy allkeys-lru\nsave 900 1" },
    tlsArgs: redisTls,
  },
  valkey: {
    engine: "valkey",
    label: "Valkey",
    image: "valkey/valkey",
    versions: ["9-alpine", "8-alpine"],
    defaultVersion: "9-alpine",
    port: 6379,
    dataPath: "/data",
    defaultUser: "default",
    defaultDatabase: "0",
    hasUser: false,
    hasDatabase: false,
    env: () => ({}),
    command: (c) => ["valkey-server", "--requirepass", c.password, "--appendonly", "yes"],
    healthcheck: (c) => ["CMD-SHELL", `${rcli("valkey-cli", c)} ping | grep -q PONG`],
    url: (c) => `redis://default:${encodeURIComponent(c.password)}@${c.host}:${c.port}`,
    backupCommand: (c) => `${rcli("valkey-cli", c)} --rdb /tmp/serve-backup.rdb >/dev/null && cat /tmp/serve-backup.rdb && rm -f /tmp/serve-backup.rdb`,
    // With appendonly on, startup loads the AOF only: install the dump as the AOF base file.
    restoreCommand: (c) => aofRestore(rcli("valkey-cli", c), "valkey"),
    backupExtension: "rdb",
    runAs: "valkey",
    entrypoint: "docker-entrypoint.sh",
    imagePattern: /(^|\/)valkey(:|$)/i,
    initScripts: false,
    config: { kind: "file", path: "/etc/serve/valkey.conf", file: "valkey.conf", placeholder: "maxmemory 256mb\nmaxmemory-policy allkeys-lru\nsave 900 1" },
    tlsArgs: redisTls,
  },
  influxdb: {
    engine: "influxdb",
    label: "InfluxDB",
    image: "influxdb",
    // Version 2 only: 1 and 3 have other data formats, logins and backup tools.
    versions: ["2.10-alpine", "2.9-alpine", "2.8-alpine", "2.7-alpine"],
    defaultVersion: "2.10-alpine",
    port: 8086,
    dataPath: "/var/lib/influxdb2",
    defaultUser: "admin",
    defaultDatabase: "app",
    hasUser: true,
    hasDatabase: true,
    env: (c) => ({
      DOCKER_INFLUXDB_INIT_MODE: "setup",
      DOCKER_INFLUXDB_INIT_USERNAME: c.username,
      DOCKER_INFLUXDB_INIT_PASSWORD: c.password,
      DOCKER_INFLUXDB_INIT_ORG: INFLUX_ORG,
      DOCKER_INFLUXDB_INIT_BUCKET: c.database,
      ...(c.token ? { DOCKER_INFLUXDB_INIT_ADMIN_TOKEN: c.token } : {}),
    }),
    healthcheck: (c) => ["CMD-SHELL", `${influxEnv({ ...c, token: "" })} influx ping`],
    // Clients take the address, token, organization and bucket each on their own.
    url: (c) => `http://${c.host}:${c.port}`,
    backupCommand: influxBackup,
    restoreCommand: influxRestore,
    backupExtension: "influx.tar",
    server: ["influxd"],
    runAs: "influxdb",
    entrypoint: "/entrypoint.sh",
    imagePattern: /(^|\/)influxdb(:|$)/i,
    initScripts: true,
    config: {
      kind: "file",
      path: "/etc/influxdb2/config.toml",
      file: "influxdb.toml",
      placeholder: 'query-concurrency = 10\nstorage-cache-max-memory-size = 1073741824\nlog-level = "warn"',
    },
    tlsArgs: (dir) => ["--tls-cert", `${dir}/server.crt`, "--tls-key", `${dir}/server.key`],
  },
  clickhouse: {
    engine: "clickhouse",
    label: "ClickHouse",
    image: "clickhouse/clickhouse-server",
    versions: ["26.8-alpine", "26.3-alpine", "25.8-alpine", "latest"],
    defaultVersion: "26.8-alpine",
    port: 8123,
    dataPath: "/var/lib/clickhouse",
    defaultUser: "default",
    defaultDatabase: "default",
    hasUser: true,
    hasDatabase: true,
    env: (c) => ({
      CLICKHOUSE_USER: c.username,
      CLICKHOUSE_PASSWORD: c.password,
      CLICKHOUSE_DB: c.database,
      CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT: "1",
    }),
    healthcheck: () => ["CMD-SHELL", "wget -qO- http://127.0.0.1:8123/ping | grep -q Ok"],
    url: (c) => `clickhouse://${encodeURIComponent(c.username)}:${encodeURIComponent(c.password)}@${c.host}:${c.port}/${encodeURIComponent(c.database)}`,
    backupCommand: clickhouseBackup,
    // Several databases: each is created and switched to with USE, then dumped like the main one.
    backupDatabasesCommand: (c, databases) => ({
      command: [
        "set -e",
        ...databases.flatMap((d) => [
          `printf '%s\\n' ${sh(`CREATE DATABASE IF NOT EXISTS ${chIdent(d)};`)} ${sh(`USE ${chIdent(d)};`)}`,
          `( ${clickhouseBackup({ ...c, database: d })} )`,
        ]),
      ].join("\n"),
      extension: "sql.gz",
    }),
    restoreCommand: clickhouseRestore,
    backupExtension: "sql.gz",
    runAs: "clickhouse",
    entrypoint: "/entrypoint.sh",
    imagePattern: /(^|\/)clickhouse-server(:|$)/i,
    initScripts: true,
    config: {
      kind: "file",
      path: "/etc/clickhouse-server/config.d/serve.xml",
      file: "serve.xml",
      placeholder: "<clickhouse>\n  <max_concurrent_queries>200</max_concurrent_queries>\n</clickhouse>",
    },
    // TLS on its own ports (HTTPS 8443, native 9440); 8123 and 9000 stay plain for the private network,
    // so TLS cannot be required.
    tlsArgs: () => [],
    tlsPort: () => 8443,
    tlsFile: (dir) => ({
      path: "/etc/clickhouse-server/config.d/serve-tls.xml",
      file: "serve-tls.xml",
      content: `<clickhouse>
  <https_port>8443</https_port>
  <tcp_port_secure>9440</tcp_port_secure>
  <openSSL>
    <server>
      <certificateFile>${dir}/server.crt</certificateFile>
      <privateKeyFile>${dir}/server.key</privateKeyFile>
      <verificationMode>none</verificationMode>
      <loadDefaultCAFile>true</loadDefaultCAFile>
      <cacheSessions>true</cacheSessions>
      <disableProtocols>sslv2,sslv3,tlsv1,tlsv1_1</disableProtocols>
      <preferServerCiphers>true</preferServerCiphers>
    </server>
  </openSSL>
</clickhouse>
`,
    }),
  },
};

export const engineList = Object.values(engines);

export function engineImage(engine: DbEngine, version: string, override?: string | null) {
  return override?.trim() || `${engines[engine].image}:${version}`;
}
