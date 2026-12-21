// The database: one shared Postgres database behind a synchronous API, Pool, Db, Service and Conn,
// whose rules every file relies on. The synchronous driver (the postgres
// crate) sits behind an r2d2 pool. Each connection drives its own I/O in the calling thread, so a
// transaction never waits on the server's async workers; that is why this isn't tokio-postgres on the
// shared runtime. LISTEN uses tokio-postgres directly, as an
// async task.
use crate::guard::{Error, R, internal};
use crate::js;
use bytes::{BufMut, BytesMut};
use postgres::SimpleQueryMessage;
use postgres::types::{FromSql, IsNull, ToSql, Type};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_postgres::AsyncMessage;
use tokio_postgres::config::SslMode;
use tokio_postgres_rustls::MakeRustlsConnect;

// A workspace's database handle: its rows in Postgres.
pub struct Db {
    pool: Pool,
    id: i64,
}

impl Db {
    // Runs f in the workspace's write transaction, one writer per workspace at a time. It commits
    // when f returns Ok or Err, and rolls back when f panics.
    pub fn write<T>(&self, f: impl FnOnce(&Conn) -> R<T>) -> R<T> {
        self.pool.run(How::Write(Some(self.id)), f)
    }

    // Runs f in one read-only transaction, so it sees one snapshot.
    pub fn read<T>(&self, f: impl FnOnce(&Conn) -> R<T>) -> R<T> {
        self.pool.run(How::Read(Some(self.id)), f)
    }

    // The workspace's id: workspace_id in its rows, and w/<id>/ in the files bucket.
    pub fn id(&self) -> i64 {
        self.id
    }

    // The service tables, on the same database.
    pub fn service(&self) -> Service {
        self.pool.service()
    }

    // A statement of the shared limits (rates.rs): Pool::counted.
    pub fn counted<T>(&self, sql: &str, args: &[&dyn ToArg], f: impl FnMut(&Row) -> R<T>) -> R<Vec<T>> {
        self.pool.counted(sql, args, f)
    }
}

// Runs f atomically: all of its writes or none. A savepoint inside the closure's transaction, rolled
// back to when f returns Err or a statement inside it failed, so the transaction carries on.
pub fn tx<T>(c: &Conn, f: impl FnOnce() -> R<T>) -> R<T> {
    c.0.savepoint(f)
}

// A connection inside one transaction: what `read`, `write` and `tx` closures get.
pub struct Conn(Tx);

// What a server or command says when no database is set. 16 or later: V1 grants its roles WITH INHERIT FALSE,
// SET TRUE, which PostgreSQL 16 added.
pub const NO_DATABASE: &str = "Set PRATTLE_DATABASE_URL to a PostgreSQL 16 or later database, like postgres://prattle:...@127.0.0.1:5432/prattle.";

// Where the database is: PRATTLE_DATABASE_URL, or else PRATTLE_DATABASE_HOST with _PORT (5432),
// _NAME (prattle), _USER and _PASSWORD.
pub enum DbConfig {
    Url(String),
    Parts { host: String, port: u16, name: String, user: String, password: String },
}

impl DbConfig {
    // None when neither PRATTLE_DATABASE_URL nor PRATTLE_DATABASE_HOST is set.
    pub fn from_env() -> R<Option<DbConfig>> {
        if let Some(url) = js::env("PRATTLE_DATABASE_URL") {
            if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
                return Err(internal("PRATTLE_DATABASE_URL must start with postgres://, like postgres://prattle@127.0.0.1:5432/prattle."));
            }
            return Ok(Some(DbConfig::Url(url)));
        }
        let Some(host) = js::env("PRATTLE_DATABASE_HOST") else { return Ok(None) };
        let port = match js::env("PRATTLE_DATABASE_PORT") {
            None => 5432,
            Some(p) => p.parse().ok().filter(|p| *p > 0).ok_or_else(|| internal(format!("PRATTLE_DATABASE_PORT must be a port number, not {p}.")))?,
        };
        let need = |k: &str| js::env(k).ok_or_else(|| internal(format!("PRATTLE_DATABASE_HOST is set, so {k} must be too.")));
        Ok(Some(DbConfig::Parts { host, port, name: js::env("PRATTLE_DATABASE_NAME").unwrap_or_else(|| "prattle".into()), user: need("PRATTLE_DATABASE_USER")?, password: need("PRATTLE_DATABASE_PASSWORD")? }))
    }

    // The settings above, which a server needs: it has no database of its own.
    pub fn required() -> R<DbConfig> {
        DbConfig::from_env()?.ok_or_else(|| internal(NO_DATABASE))
    }

    // The driver's settings. `app` names the connection in pg_stat_activity unless the URL does.
    fn driver(&self, app: &str) -> R<tokio_postgres::Config> {
        let mut c = match self {
            DbConfig::Url(url) => url.parse::<tokio_postgres::Config>().map_err(|e| internal(format!("PRATTLE_DATABASE_URL: {e}")))?,
            DbConfig::Parts { host, port, name, user, password } => {
                let mut c = tokio_postgres::Config::new();
                c.host(host).port(*port).dbname(name).user(user).password(password);
                c
            }
        };
        if c.get_application_name().is_none() {
            c.application_name(app);
        }
        if c.get_connect_timeout().is_none() {
            c.connect_timeout(Duration::from_secs(10));
        }
        // Notice a connection that died without a word (a restarted database, a dropped route) in
        // about a minute, not the system's two hours.
        c.keepalives_idle(Duration::from_secs(30)).keepalives_interval(Duration::from_secs(10)).keepalives_retries(3).tcp_user_timeout(Duration::from_secs(60));
        Ok(c)
    }
}

// The CA bundle to verify the database against; the image sets RDS's, which forces TLS.
fn root_from_env() -> Option<PathBuf> {
    std::env::var_os("PGSSLROOTCERT").filter(|v| !v.is_empty()).map(PathBuf::from)
}

// TLS verified against `root` (the server's name and chain), or plain TCP without one.
fn tls(c: &mut tokio_postgres::Config, root: Option<&Path>) -> R<Option<MakeRustlsConnect>> {
    let Some(root) = root else {
        if c.get_ssl_mode() == SslMode::Require {
            return Err(internal("The database URL asks for sslmode=require: set PGSSLROOTCERT to the CA bundle that signed the server's certificate."));
        }
        return Ok(None);
    };
    if c.get_ssl_mode() == SslMode::Disable {
        return Ok(None);
    }
    let bad = |e: &dyn std::fmt::Display| internal(format!("PGSSLROOTCERT {}: {e}", root.display()));
    let pem = std::fs::read(root).map_err(|e| bad(&e))?;
    let certs = CertificateDer::pem_slice_iter(&pem).collect::<Result<Vec<_>, _>>().map_err(|e| bad(&e))?;
    let mut roots = rustls::RootCertStore::empty();
    if roots.add_parsable_certificates(certs).0 == 0 {
        return Err(bad(&"no certificates"));
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(|e| bad(&e))?.with_root_certificates(roots).with_no_client_auth();
    c.ssl_mode(SslMode::Require);
    Ok(Some(MakeRustlsConnect::new(config)))
}

// Postgres's own message; otherwise the driver's, with its cause (a TLS failure's reason, a value
// that wouldn't bind).
fn message(e: &postgres::Error) -> String {
    match (e.as_db_error(), std::error::Error::source(e)) {
        (Some(d), _) => d.message().to_string(),
        (None, Some(cause)) => format!("{e}: {cause}"),
        (None, None) => e.to_string(),
    }
}

fn pg_error(e: &postgres::Error) -> Error {
    internal(message(e))
}

// Whether the connection is gone, rather than one statement failing.
fn dead(e: &postgres::Error, c: &postgres::Client) -> bool {
    if c.is_closed() || e.is_closed() {
        return true;
    }
    match e.as_db_error() {
        Some(d) => matches!(d.severity(), "FATAL" | "PANIC") || d.code().code().starts_with("08") || d.code().code().starts_with("57P"),
        None => std::error::Error::source(e).is_some_and(|s| s.is::<std::io::Error>()),
    }
}

// Runs f where it may block. On a multi-thread runtime's worker, tokio first hands the worker's other
// tasks to another thread. Database calls belong in http::blocking; this keeps one that isn't from
// panicking in the driver, whose connections each run their own runtime.
fn blocking<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

// A pooled connection and the statements it has prepared.
struct Session {
    c: postgres::Client,
    stmts: HashMap<String, postgres::Statement>,
    broken: bool,
}

impl Session {
    // Ends the open transaction before the connection goes back; one that can't is replaced.
    fn rollback(&mut self) {
        if self.c.batch_execute("ROLLBACK").is_err() {
            self.broken = true;
        }
    }
}

// Prepared statements kept per connection; past this many, the next transaction starts afresh.
const STATEMENTS: usize = 500;

struct Manager {
    cfg: postgres::Config,
    tls: Option<MakeRustlsConnect>,
    // Settings a connection takes for good when it opens, for statements run outside a transaction.
    setup: Option<&'static str>,
}

impl r2d2::ManageConnection for Manager {
    type Connection = Session;
    type Error = postgres::Error;

    fn connect(&self) -> Result<Session, postgres::Error> {
        let c = match &self.tls {
            Some(t) => self.cfg.connect(t.clone())?,
            None => self.cfg.connect(postgres::NoTls)?,
        };
        let mut c = c;
        if let Some(setup) = self.setup {
            c.batch_execute(setup)?;
        }
        Ok(Session { c, stmts: HashMap::new(), broken: false })
    }

    fn is_valid(&self, s: &mut Session) -> Result<(), postgres::Error> {
        s.c.batch_execute("")
    }

    fn has_broken(&self, s: &mut Session) -> bool {
        s.broken || s.c.is_closed()
    }
}

#[derive(Debug)]
struct LogErrors;

impl r2d2::HandleError<postgres::Error> for LogErrors {
    fn handle_error(&self, e: postgres::Error) {
        eprintln!("Could not connect to the database: {}", message(&e));
    }
}

// Connections per process when PRATTLE_DATABASE_POOL is unset, for a self-hosted server. Several server
// copies on one database each need a share of its connections, plus one LISTEN connection each.
const POOL_SIZE: u32 = 25;

// Connections of their own for the shared limits (rates.rs), which a request takes while it holds one of the
// pool's, so a busy pool never leaves its requests waiting on each other. A request holds one for a single
// short statement.
const COUNTS_SIZE: u32 = 2;

// Their role, taken once when each opens. Postgres keeps choosing their statements' plans: a plan made once
// for the limits' statement (plan_cache_mode = force_generic_plan) ran it at 0.26 ms a call, against 0.08.
const COUNTS_SETUP: &str = "SET ROLE prattle_app";

// The process's connections to the database, shared by every workspace and the service.
#[derive(Clone)]
pub struct Pool {
    pg: r2d2::Pool<Manager>,
    counts: r2d2::Pool<Manager>,
}

#[derive(Clone, Copy)]
enum How {
    // A workspace's id, or None for the service.
    Read(Option<i64>),
    Write(Option<i64>),
}

impl Pool {
    // Connects with PGSSLROOTCERT's TLS when it's set, and checks the database answers.
    pub fn connect(cfg: &DbConfig) -> R<Pool> {
        let size = match js::env("PRATTLE_DATABASE_POOL") {
            None => POOL_SIZE,
            Some(v) => v.parse().ok().filter(|n| (1..=1000).contains(n)).ok_or_else(|| internal(format!("PRATTLE_DATABASE_POOL must be a number of connections from 1 to 1000, not {v}.")))?,
        };
        Pool::build(cfg, root_from_env().as_deref(), size)
    }

    pub fn build(cfg: &DbConfig, root: Option<&Path>, size: u32) -> R<Pool> {
        let mut c = cfg.driver("prattle")?;
        // One runaway statement holds a connection and a database core until it ends, and a transaction
        // left open holds its locks, so the pool cuts both off. Jobs that read a whole workspace lift
        // these for their transaction (Conn::no_timeouts). Settings in the URL's own options come after,
        // so they win.
        let limits = "-c statement_timeout=10s -c idle_in_transaction_session_timeout=60s";
        let options = c.get_options().map_or(limits.to_string(), |o| format!("{limits} {o}"));
        c.options(&options);
        let tls = tls(&mut c, root)?;
        let cfg: postgres::Config = c.into();
        let manager = Manager { cfg: cfg.clone(), tls: tls.clone(), setup: None };
        // One connection first, so a wrong password or certificate says so at once.
        blocking(|| r2d2::ManageConnection::connect(&manager).map(drop)).map_err(|e| pg_error(&e))?;
        let pool = |manager: Manager, size: u32, idle: u32| {
            let pg = r2d2::Pool::builder()
                .max_size(size)
                .min_idle(Some(idle))
                .connection_timeout(Duration::from_secs(10))
                // A connection the server closed is found when its BEGIN fails, and replaced then.
                .test_on_check_out(false)
                .idle_timeout(Some(Duration::from_secs(300)))
                .max_lifetime(Some(Duration::from_secs(1800)))
                .error_handler(Box::new(LogErrors))
                .build_unchecked(manager);
            // Never drop the pool: each connection holds a runtime, which panics if dropped in async
            // code, as the last handle would be when a server's tasks end.
            std::mem::forget(pg.clone());
            pg
        };
        Ok(Pool { pg: pool(manager, size, 1), counts: pool(Manager { cfg, tls, setup: Some(COUNTS_SETUP) }, COUNTS_SIZE, 0) })
    }

    // A workspace's handle, bound to its workspaces.id; what Workspace.db holds.
    pub fn workspace(&self, id: i64) -> Db {
        Db { pool: self.clone(), id }
    }

    // The handle for the service tables (workspaces, flags, email_sends and a service's own), which
    // belong to no workspace. Tenant tables can't be read through it.
    pub fn service(&self) -> Service {
        Service { pool: self.clone() }
    }

    // Runs one statement on its own, outside a transaction, on the connections kept for the shared limits
    // (rates.rs), set up when they opened (COUNTS_SETUP): one round trip once the connection has prepared it,
    // and the rows it locks are held only while it runs.
    pub fn counted<T>(&self, sql: &str, args: &[&dyn ToArg], mut f: impl FnMut(&Row) -> R<T>) -> R<Vec<T>> {
        blocking(|| {
            let mut tries = 0;
            loop {
                let mut s = self.counts.get().map_err(|e| internal(format!("No database connection: {e}")))?;
                let s: &mut Session = &mut s;
                if s.stmts.len() > STATEMENTS {
                    s.stmts.clear();
                }
                let stmt = match s.stmts.get(sql) {
                    Some(st) => Ok(st.clone()),
                    None => s.c.prepare(sql).inspect(|st| {
                        s.stmts.insert(sql.to_string(), st.clone());
                    }),
                };
                let binds: Vec<Bind> = args.iter().map(|a| Bind(a.to_arg())).collect();
                let refs: Vec<&(dyn ToSql + Sync)> = binds.iter().map(|b| b as &(dyn ToSql + Sync)).collect();
                match stmt.and_then(|st| s.c.query(&st, &refs)) {
                    Ok(rows) => return rows.into_iter().map(|r| f(&Row(r))).collect(),
                    // One the server closed while it sat idle is replaced, and the statement tried on the next.
                    Err(e) if dead(&e, &s.c) && tries < self.counts.max_size() => {
                        s.broken = true;
                        tries += 1;
                    }
                    Err(e) => {
                        if dead(&e, &s.c) {
                            s.broken = true;
                        }
                        // Prepared again next time, in case the schema changed under it.
                        s.stmts.remove(sql);
                        return Err(pg_error(&e));
                    }
                }
            }
        })
    }

    // SELECT 1, for /healthz.
    pub fn ping(&self) -> R<()> {
        blocking(|| self.checkout("SELECT 1").map(|_| ()))
    }

    // The most connections it opens: PRATTLE_DATABASE_POOL, or 25.
    pub fn size(&self) -> usize {
        self.pg.max_size() as usize
    }

    // A connection with `first` run on it. One the server closed while it sat idle fails here, before
    // anything else ran, so it's dropped and the next one tried.
    fn checkout(&self, first: &str) -> R<(r2d2::PooledConnection<Manager>, Vec<SimpleQueryMessage>)> {
        let mut tries = 0;
        loop {
            let mut s = self.pg.get().map_err(|e| internal(format!("No database connection: {e}")))?;
            if s.stmts.len() > STATEMENTS {
                s.stmts.clear();
            }
            match s.c.simple_query(first) {
                Ok(m) => return Ok((s, m)),
                Err(e) if dead(&e, &s.c) => {
                    s.broken = true;
                    tries += 1;
                    if tries > self.pg.max_size() {
                        return Err(pg_error(&e));
                    }
                }
                Err(e) => {
                    // A statement failed (a role that doesn't exist yet, say): end the transaction it began.
                    s.rollback();
                    return Err(pg_error(&e));
                }
            }
        }
    }

    fn run<T>(&self, how: How, f: impl FnOnce(&Conn) -> R<T>) -> R<T> {
        blocking(|| {
            let c = Conn(Tx::begin(self, how)?);
            let out = f(&c);
            c.0.end(out)
        })
    }
}

// The service's handle: like a workspace's `read` and `write`, without a workspace.
pub struct Service {
    pool: Pool,
}

impl Service {
    pub fn read<T>(&self, f: impl FnOnce(&Conn) -> R<T>) -> R<T> {
        self.pool.run(How::Read(None), f)
    }

    pub fn write<T>(&self, f: impl FnOnce(&Conn) -> R<T>) -> R<T> {
        self.pool.run(How::Write(None), f)
    }
}

// An open transaction on a pooled connection.
struct Tx {
    s: RefCell<r2d2::PooledConnection<Manager>>,
    how: How,
    // The transaction's role, what as_search_role returns to.
    role: &'static str,
    savepoints: Cell<u32>,
    search: Cell<bool>,
    // The first statement that failed outside a savepoint since, which aborted the transaction.
    failed: RefCell<Option<String>>,
    open: Cell<bool>,
    // A workspace write's row as the statement that locks the workspace read it: the columns
    // ext::Hooks::lock_columns names.
    locked: Option<Vec<Option<String>>>,
}

impl Tx {
    fn begin(pool: &Pool, how: How) -> R<Tx> {
        let role = "prattle_app";
        let ws = |id: i64| {
            format!("; SET LOCAL ROLE {role}; SELECT set_config('app.workspace_id', '{id}', true)")
        };
        let sql = match how {
            How::Read(Some(id)) => format!("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY{}", ws(id)),
            How::Write(Some(id)) => format!("BEGIN{}; SELECT {} FROM workspaces WHERE id = {id} FOR NO KEY UPDATE", ws(id), crate::ext::hooks().lock_columns()),
            How::Read(None) => "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL ROLE prattle_app".into(),
            How::Write(None) => "BEGIN; SET LOCAL ROLE prattle_app".into(),
        };
        let (mut s, msgs) = pool.checkout(&sql)?;
        let mut row = None;
        if let How::Write(Some(id)) = how {
            let locked = msgs.iter().rev().find_map(|m| match m {
                SimpleQueryMessage::CommandComplete(n) => Some(*n),
                _ => None,
            });
            if locked != Some(1) {
                s.rollback();
                return Err(internal(format!("No workspace {id} in the database.")));
            }
            row = msgs.iter().rev().find_map(|m| match m {
                SimpleQueryMessage::Row(r) => Some((0..r.len()).map(|i| r.get(i).map(str::to_string)).collect()),
                _ => None,
            });
        }
        Ok(Tx { s: RefCell::new(s), how, role, savepoints: Cell::new(0), search: Cell::new(false), failed: RefCell::new(None), open: Cell::new(true), locked: row })
    }

    // A write commits whether f returned Ok or Err (a statement that failed aborted the transaction,
    // so its COMMIT rolls back). A read commits only on Ok. Either one that returns Ok after a
    // statement failed returns that failure instead: nothing after it ran.
    fn end<T>(&self, out: R<T>) -> R<T> {
        let failed = self.failed.borrow_mut().take();
        let commit = match self.how {
            How::Write(_) => true,
            How::Read(_) => out.is_ok() && failed.is_none(),
        };
        let done = {
            let mut s = self.s.borrow_mut();
            let r = s.c.batch_execute(if commit { "COMMIT" } else { "ROLLBACK" });
            if let Err(e) = &r
                && dead(e, &s.c)
            {
                s.broken = true;
            }
            r
        };
        self.open.set(false);
        match (out, failed, done) {
            (Err(e), _, _) => Err(e),
            (Ok(_), Some(first), _) => Err(internal(first)),
            (Ok(_), None, Err(e)) => Err(pg_error(&e)),
            (Ok(v), None, Ok(())) => Ok(v),
        }
    }

    fn fail(&self, s: &mut Session, e: &postgres::Error) -> Error {
        let gone = dead(e, &s.c);
        if gone {
            s.broken = true;
        }
        // An error from the server aborts the transaction; one from binding or reading doesn't.
        if gone || e.as_db_error().is_some() {
            self.failed.borrow_mut().get_or_insert_with(|| message(e));
        }
        pg_error(e)
    }

    fn check(&self) -> R<()> {
        match &*self.failed.borrow() {
            Some(first) => Err(internal(format!("An earlier statement in this transaction failed: {first}"))),
            None => Ok(()),
        }
    }

    // Runs sql's prepared statement with args.
    fn call<T>(&self, sql: &str, args: &[&dyn ToArg], run: impl FnOnce(&mut postgres::Client, &postgres::Statement, &[&(dyn ToSql + Sync)]) -> Result<T, postgres::Error>) -> R<T> {
        self.check()?;
        let mut guard = self.s.borrow_mut();
        let s: &mut Session = &mut guard;
        let stmt = match s.stmts.get(sql) {
            Some(st) => st.clone(),
            None => match s.c.prepare(sql) {
                Ok(st) => {
                    s.stmts.insert(sql.to_string(), st.clone());
                    st
                }
                Err(e) => return Err(self.fail(s, &e)),
            },
        };
        let binds: Vec<Bind> = args.iter().map(|a| Bind(a.to_arg())).collect();
        let refs: Vec<&(dyn ToSql + Sync)> = binds.iter().map(|b| b as &(dyn ToSql + Sync)).collect();
        run(&mut s.c, &stmt, &refs).map_err(|e| {
            // Prepared again next time, in case the schema changed under it.
            if e.as_db_error().is_some() {
                s.stmts.remove(sql);
            }
            self.fail(s, &e)
        })
    }

    // Statements of the facade's own: savepoints and roles.
    fn batch(&self, sql: &str) -> R<()> {
        self.check()?;
        let mut guard = self.s.borrow_mut();
        let s: &mut Session = &mut guard;
        s.c.batch_execute(sql).map_err(|e| self.fail(s, &e))
    }

    fn rows(&self, sql: &str, args: &[&dyn ToArg]) -> R<Vec<postgres::Row>> {
        self.call(sql, args, |c, s, p| c.query(s, p))
    }

    fn savepoint<T>(&self, f: impl FnOnce() -> R<T>) -> R<T> {
        let n = self.savepoints.get() + 1;
        self.batch(&format!("SAVEPOINT s{n}"))?;
        self.savepoints.set(n);
        let out = f();
        self.savepoints.set(n - 1);
        let failed = self.failed.borrow_mut().take();
        match (out, failed) {
            (Ok(v), None) => self.batch(&format!("RELEASE SAVEPOINT s{n}")).map(|_| v),
            (out, failed) => {
                self.batch(&format!("ROLLBACK TO SAVEPOINT s{n}; RELEASE SAVEPOINT s{n}"))?;
                match (out, failed) {
                    (Err(e), _) => Err(e),
                    (Ok(_), first) => Err(internal(first.unwrap_or_default())),
                }
            }
        }
    }
}

impl Drop for Tx {
    // A closure that panicked leaves its transaction open: roll it back before the connection goes back.
    fn drop(&mut self) {
        if self.open.get() {
            self.s.get_mut().rollback();
        }
    }
}

impl Conn {
    // In a workspace's write: column `i` of the row the workspace's lock read (ext::Hooks::lock_columns).
    pub fn locked(&self, i: usize) -> Option<&str> {
        self.0.locked.as_ref()?.get(i)?.as_deref()
    }

    // Lifts the pool's statement and idle-in-transaction timeouts for the rest of this transaction, for
    // jobs and commands whose statements read a whole workspace or every workspace, or that wait between
    // statements on purpose.
    pub fn no_timeouts(&self) -> R<()> {
        self.0.batch("SET LOCAL statement_timeout = 0; SET LOCAL idle_in_transaction_session_timeout = 0")
    }

    // Every row, each mapped by f.
    pub fn all<T>(&self, sql: &str, args: &[&dyn ToArg], mut f: impl FnMut(&Row) -> R<T>) -> R<Vec<T>> {
        self.0.rows(sql, args)?.into_iter().map(|r| f(&Row(r))).collect()
    }

    // The first row; an error when there is none.
    pub fn one<T>(&self, sql: &str, args: &[&dyn ToArg], f: impl FnOnce(&Row) -> R<T>) -> R<T> {
        self.opt(sql, args, f)?.ok_or_else(|| internal("Query returned no rows"))
    }

    // The first row, if any; further rows are ignored.
    pub fn opt<T>(&self, sql: &str, args: &[&dyn ToArg], f: impl FnOnce(&Row) -> R<T>) -> R<Option<T>> {
        self.0.rows(sql, args)?.into_iter().next().map(|r| f(&Row(r))).transpose()
    }

    // Runs a statement; returns the rows it changed.
    pub fn exec(&self, sql: &str, args: &[&dyn ToArg]) -> R<usize> {
        Ok(self.0.call(sql, args, |c, s, p| c.execute(s, p))? as usize)
    }

    // Runs a statement that returns one integer, like INSERT ... RETURNING id, and gives it back.
    pub fn returning(&self, sql: &str, args: &[&dyn ToArg]) -> R<i64> {
        self.one(sql, args, |r| r.get(0))
    }

    // Makes the rest of a service write workspace `id`'s, as its own write would be, with the service
    // tables still in reach. For a service's signup, which inserts a workspace's row, its first rows and
    // its owner's membership in one transaction, so no other transaction sees a workspace without them.
    pub fn enter(&self, id: i64) -> R<()> {
        let t = &self.0;
        if !matches!(t.how, How::Write(None)) {
            return Err(internal("enter runs only inside a service write."));
        }
        t.batch(&format!("SELECT set_config('app.workspace_id', '{id}', true)"))
    }

    // Runs f as prattle_search, which row-level security doesn't filter, so full-text and trigram
    // indexes are used; then back to the transaction's own role. Only in a workspace's `read`, whose READ ONLY
    // transaction stops the role writing. Every query in f must filter on workspace_id itself.
    pub fn as_search_role<T>(&self, f: impl FnOnce(&Conn) -> R<T>) -> R<T> {
        let t = &self.0;
        if !matches!(t.how, How::Read(Some(_))) {
            return Err(internal("as_search_role runs only inside a workspace's read: the search role bypasses row-level security, and only a read-only transaction keeps it from writing."));
        }
        if t.search.get() {
            return f(self);
        }
        t.batch("SET LOCAL ROLE prattle_search; SET LOCAL plan_cache_mode = force_custom_plan")?;
        t.search.set(true);
        let out = f(self);
        t.search.set(false);
        let back = t.batch(&format!("SET LOCAL ROLE {}; SET LOCAL plan_cache_mode = DEFAULT", t.role));
        let v = out?;
        back.map(|_| v)
    }
}

// A row of a result.
pub struct Row(postgres::Row);

impl Row {
    // Column i (from 0), as T.
    pub fn get<T: FromCol>(&self, i: usize) -> R<T> {
        let Raw(c) = self.0.try_get::<_, Raw>(i).map_err(|e| internal(format!("Column {i}: {e}")))?;
        T::from_col(c)
    }
}

type BoxError = Box<dyn std::error::Error + Sync + Send>;

// A column read raw, then turned into a Col by its type.
struct Raw<'a>(Col<'a>);

impl<'a> FromSql<'a> for Raw<'a> {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Raw<'a>, BoxError> {
        Ok(Raw(match *ty {
            Type::INT2 => Col::Int(i16::from_sql(ty, raw)?.into()),
            Type::INT4 => Col::Int(i32::from_sql(ty, raw)?.into()),
            Type::INT8 => Col::Int(i64::from_sql(ty, raw)?),
            Type::OID => Col::Int(u32::from_sql(ty, raw)?.into()),
            Type::FLOAT4 => Col::Float(f32::from_sql(ty, raw)?.into()),
            Type::FLOAT8 => Col::Float(f64::from_sql(ty, raw)?),
            Type::NUMERIC => numeric_col(raw)?,
            Type::BOOL => Col::Bool(bool::from_sql(ty, raw)?),
            Type::JSON => Col::Text(std::str::from_utf8(raw)?),
            Type::JSONB => Col::Text(std::str::from_utf8(raw.get(1..).unwrap_or_default())?),
            Type::VOID => Col::Null,
            _ if <&str as FromSql>::accepts(ty) => Col::Text(<&str as FromSql>::from_sql(ty, raw)?),
            _ => return Err(format!("can't read a column of type {ty}").into()),
        }))
    }

    fn from_sql_null(_: &Type) -> Result<Raw<'a>, BoxError> {
        Ok(Raw(Col::Null))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

// Postgres's binary numeric: digit count, weight (the power of 10000 of the first digit), sign and
// display scale, then the base-10000 digits. Whole and in range reads as Int, else Float.
fn numeric_col(raw: &[u8]) -> Result<Col<'static>, BoxError> {
    let word = |i: usize| raw.get(2 * i..2 * i + 2).map(|b| u16::from_be_bytes([b[0], b[1]])).ok_or("a numeric too short");
    let (n, weight, sign) = (word(0)? as usize, i32::from(word(1)? as i16), word(2)?);
    match sign {
        0xC000 => return Ok(Col::Float(f64::NAN)),
        0xD000 => return Ok(Col::Float(f64::INFINITY)),
        0xF000 => return Ok(Col::Float(f64::NEG_INFINITY)),
        _ => {}
    }
    let digits = (0..n).map(|i| word(4 + i)).collect::<Result<Vec<u16>, _>>()?;
    let digit = |p: i32| usize::try_from(weight - p).ok().and_then(|i| digits.get(i)).copied().unwrap_or(0);
    let int: String = (0..=weight.max(0)).rev().map(|p| format!("{:04}", digit(p))).collect();
    let frac: String = ((weight + 1 - n as i32).min(0)..0).rev().map(|p| format!("{:04}", digit(p))).collect();
    let neg = sign == 0x4000;
    if frac.bytes().all(|b| b == b'0')
        && let Ok(v) = int.parse::<i128>()
        && let Ok(v) = i64::try_from(if neg { -v } else { v })
    {
        return Ok(Col::Int(v));
    }
    Ok(Col::Float(format!("{}{int}.{frac}", if neg { "-" } else { "" }).parse()?))
}

// Writes a decimal (digits, an optional '-' and '.') as a binary numeric.
fn numeric_bytes(text: &str, out: &mut BytesMut) {
    let (neg, t) = text.strip_prefix('-').map_or((false, text), |t| (true, t));
    let (int, frac) = t.split_once('.').unwrap_or((t, ""));
    let (int, frac) = (int.trim_start_matches('0'), frac.trim_end_matches('0'));
    let pad = |s: String| -> Vec<u16> { s.as_bytes().chunks(4).map(|c| c.iter().fold(0, |n, d| n * 10 + u16::from(d - b'0'))).collect() };
    let mut groups = pad(format!("{}{int}", "0".repeat((4 - int.len() % 4) % 4)));
    let mut weight = groups.len() as i32 - 1;
    groups.extend(pad(format!("{frac}{}", "0".repeat((4 - frac.len() % 4) % 4))));
    let first = groups.iter().position(|&g| g != 0).unwrap_or(groups.len());
    let last = groups.iter().rposition(|&g| g != 0).map_or(first, |i| i + 1);
    weight -= first as i32;
    let groups = &groups[first..last];
    out.put_u16(groups.len() as u16);
    out.put_i16(if groups.is_empty() { 0 } else { weight as i16 });
    out.put_u16(if neg && !groups.is_empty() { 0x4000 } else { 0 });
    out.put_u16(frac.len() as u16);
    for g in groups {
        out.put_u16(*g);
    }
}

fn numeric_f64(f: f64, out: &mut BytesMut) {
    if f.is_finite() {
        // Display never uses an exponent, and gives the shortest digits that read back as f.
        return numeric_bytes(&f.to_string(), out);
    }
    out.put_u16(0);
    out.put_i16(0);
    out.put_u16(if f.is_nan() { 0xC000 } else if f > 0.0 { 0xD000 } else { 0xF000 });
    out.put_u16(0);
}

// An argument bound to the type Postgres inferred for its parameter.
#[derive(Debug)]
struct Bind<'a>(Arg<'a>);

fn bind_int(i: i64, ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxError> {
    match *ty {
        Type::INT8 => i.to_sql(ty, out),
        Type::INT4 => i32::try_from(i).map_err(|_| format!("{i} is out of range for an integer"))?.to_sql(ty, out),
        Type::INT2 => i16::try_from(i).map_err(|_| format!("{i} is out of range for a smallint"))?.to_sql(ty, out),
        Type::FLOAT8 => (i as f64).to_sql(ty, out),
        Type::FLOAT4 => (i as f32).to_sql(ty, out),
        Type::NUMERIC => {
            numeric_bytes(&i.to_string(), out);
            Ok(IsNull::No)
        }
        _ => Err(format!("can't bind an integer to a parameter of type {ty}").into()),
    }
}

impl ToSql for Bind<'_> {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxError> {
        let int = matches!(*ty, Type::INT2 | Type::INT4 | Type::INT8);
        match &self.0 {
            Arg::Null => Ok(IsNull::Yes),
            Arg::Int(i) => bind_int(*i, ty, out),
            Arg::Float(f) => match *ty {
                Type::FLOAT8 => f.to_sql(ty, out),
                Type::FLOAT4 => (*f as f32).to_sql(ty, out),
                Type::NUMERIC => {
                    numeric_f64(*f, out);
                    Ok(IsNull::No)
                }
                _ if int && f.fract() == 0.0 && f.abs() < 9.2e18 => bind_int(*f as i64, ty, out),
                _ if int => Err(format!("can't bind {f}, which isn't a whole number, to a parameter of type {ty}").into()),
                _ => Err(format!("can't bind a number to a parameter of type {ty}").into()),
            },
            Arg::Bool(b) if *ty == Type::BOOL => b.to_sql(ty, out),
            Arg::Bool(b) if int => bind_int(i64::from(*b), ty, out),
            Arg::Text(s) if *ty == Type::JSON => {
                out.put_slice(s.as_bytes());
                Ok(IsNull::No)
            }
            Arg::Text(s) if *ty == Type::JSONB => {
                out.put_u8(1);
                out.put_slice(s.as_bytes());
                Ok(IsNull::No)
            }
            Arg::Text(s) if <&str as ToSql>::accepts(ty) => s.to_sql(ty, out),
            Arg::Ints(v) if *ty == Type::INT8_ARRAY => v.to_sql(ty, out),
            Arg::Ints(v) if *ty == Type::INT4_ARRAY => v.iter().map(|&i| i32::try_from(i)).collect::<Result<Vec<i32>, _>>()?.to_sql(ty, out),
            Arg::Texts(v) if <Vec<&str> as ToSql>::accepts(ty) => v.to_sql(ty, out),
            other => Err(format!("can't bind {} to a parameter of type {ty}", other.kind()).into()),
        }
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn to_sql_checked(&self, ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxError> {
        self.to_sql(ty, out)
    }
}

// A notification from LISTEN. Ones with an empty channel say how the connection is: "listening" once
// it first listens, "lost" when it drops, and "reconnected" when it listens again, which tells
// listeners to resync: notifications sent meanwhile are lost.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub channel: String,
    pub payload: String,
}

// Listens on `channels` on a connection of its own, outside the pool, and returns at once: a task on
// the current tokio runtime connects, then reconnects with backoff whenever the connection drops,
// until the receiver is dropped. Errors only for bad settings.
pub fn listen(cfg: &DbConfig, channels: &[&str]) -> R<tokio::sync::mpsc::Receiver<Notice>> {
    listen_with(cfg, channels, root_from_env().as_deref())
}

fn listen_with(cfg: &DbConfig, channels: &[&str], root: Option<&Path>) -> R<tokio::sync::mpsc::Receiver<Notice>> {
    let mut c = cfg.driver("prattle-listen")?;
    let tls = tls(&mut c, root)?;
    let sql: String = channels.iter().map(|ch| format!("LISTEN \"{}\";", ch.replace('"', "\"\""))).collect();
    let (tx, rx) = tokio::sync::mpsc::channel(1024);
    tokio::spawn(async move {
        let first_wait = Duration::from_millis(250);
        let (mut wait, mut first) = (first_wait, true);
        loop {
            match Listener::start(&c, &tls, &sql, &tx).await {
                Ok(mut live) => {
                    // Anything sent before this connection listened is lost: listeners resync.
                    let state = if first { "listening" } else { "reconnected" };
                    if tx.send(Notice { channel: String::new(), payload: state.into() }).await.is_err() {
                        return;
                    }
                    (wait, first) = (first_wait, false);
                    tokio::select! {
                        _ = tx.closed() => return,
                        _ = &mut live.driver => {}
                    }
                    if tx.send(Notice { channel: String::new(), payload: "lost".into() }).await.is_err() {
                        return;
                    }
                }
                Err(e) => {
                    first = false;
                    eprintln!("Database listener: {}; retrying in {} s.", e.msg, wait.as_secs_f64());
                }
            }
            tokio::select! {
                _ = tx.closed() => return,
                _ = tokio::time::sleep(wait) => {}
            }
            wait = (wait * 2).min(Duration::from_secs(10));
        }
    });
    Ok(rx)
}

// A LISTEN connection: its client, and the task that reads its notifications.
struct Listener {
    client: tokio_postgres::Client,
    driver: tokio::task::JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

impl Listener {
    async fn start(c: &tokio_postgres::Config, tls: &Option<MakeRustlsConnect>, sql: &str, tx: &tokio::sync::mpsc::Sender<Notice>) -> R<Listener> {
        let (client, driver) = match tls {
            Some(t) => {
                let (client, conn) = c.connect(t.clone()).await.map_err(|e| pg_error(&e))?;
                (client, tokio::spawn(notices(conn, tx.clone())))
            }
            None => {
                let (client, conn) = c.connect(tokio_postgres::NoTls).await.map_err(|e| pg_error(&e))?;
                (client, tokio::spawn(notices(conn, tx.clone())))
            }
        };
        let live = Listener { client, driver };
        live.client.batch_execute(sql).await.map_err(|e| pg_error(&e))?;
        Ok(live)
    }
}

// Drives a LISTEN connection, sending each notification on, until it closes.
async fn notices<S, T>(mut conn: tokio_postgres::Connection<S, T>, tx: tokio::sync::mpsc::Sender<Notice>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    loop {
        match std::future::poll_fn(|cx| conn.poll_message(cx)).await {
            Some(Ok(AsyncMessage::Notification(n))) => {
                if tx.send(Notice { channel: n.channel().into(), payload: n.payload().into() }).await.is_err() {
                    return;
                }
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => {
                eprintln!("Database listener: {}", message(&e));
                return;
            }
            None => return,
        }
    }
}

// A set of numbered SQL files, oldest first, built into the binary.
pub type Files = &'static [(&'static str, &'static str)];

// Every file in crates/core/migrations. A new migration needs a line here; a test checks the list
// against the folder.
pub const FILES: Files = &[
    ("V1__init.sql", include_str!("../migrations/V1__init.sql")),
    ("V2__watchers.sql", include_str!("../migrations/V2__watchers.sql")),
    ("V3__closed_questions.sql", include_str!("../migrations/V3__closed_questions.sql")),
    ("V4__guided.sql", include_str!("../migrations/V4__guided.sql")),
    ("V5__asks.sql", include_str!("../migrations/V5__asks.sql")),
    ("V6__rate_counts.sql", include_str!("../migrations/V6__rate_counts.sql")),
    ("V7__post_client.sql", include_str!("../migrations/V7__post_client.sql")),
    ("V8__own_side_down.sql", include_str!("../migrations/V8__own_side_down.sql")),
    ("V9__command_token.sql", include_str!("../migrations/V9__command_token.sql")),
];

// One step of `prattle-server migrate`: `files` numbered `from` to `to`, recorded in `table`.
#[derive(Clone, Copy)]
pub struct Step {
    pub table: &'static str,
    pub files: Files,
    pub from: i64,
    pub to: i64,
}

// The steps `prattle-server migrate` takes: this crate's files, or the ones ext::Hooks::migrations names.
pub fn plan() -> Vec<Step> {
    crate::ext::hooks().migrations().unwrap_or_else(|| vec![Step { table: "schema_migrations", files: FILES, from: 1, to: i64::MAX }])
}

// Its number: V12__name.sql is 12.
pub fn migration_version(file: &str) -> Option<i64> {
    file.strip_prefix('V')?.split_once("__")?.0.parse().ok()
}

// Applies the migrations the plan's tables don't list, each in a transaction of its own, and returns
// their file names. An advisory lock makes two runs at once take turns.
pub fn migrate(cfg: &DbConfig) -> R<Vec<String>> {
    blocking(|| migrate_with(cfg, root_from_env().as_deref(), &plan()))
}

fn migrate_with(cfg: &DbConfig, root: Option<&Path>, plan: &[Step]) -> R<Vec<String>> {
    let mut c = cfg.driver("prattle-migrate")?;
    let tls = tls(&mut c, root)?;
    let c = postgres::Config::from(c);
    let mut db = match tls {
        Some(t) => c.connect(t),
        None => c.connect(postgres::NoTls),
    }
    .map_err(|e| pg_error(&e))?;
    let run = |db: &mut postgres::Client, sql: &str| db.batch_execute(sql).map_err(|e| pg_error(&e));
    // An ALTER TABLE waits for every transaction using its table, and every query on the table queues
    // behind it, so give up a lock after 5 seconds rather than stall a running server. A pg_dump, such
    // as a backup's, holds a lock on every table for its whole run, so a file that gave up waiting is tried
    // again 10 seconds later, up to 6 times in all.
    run(&mut db, "SELECT pg_advisory_lock(7340001); SET lock_timeout = '5s'")?;
    // Each table's applied files, read when a step first needs it. A table that doesn't exist yet lists
    // none, and is made only when one of its files runs.
    let mut tables: HashMap<&str, HashMap<i64, String>> = HashMap::new();
    let mut applied = vec![];
    for step in plan {
        if !tables.contains_key(step.table) {
            let exists: bool = db.query_one("SELECT to_regclass($1) IS NOT NULL", &[&step.table]).map_err(|e| pg_error(&e))?.get(0);
            let done = if exists { db.query(&format!("SELECT version, sha256 FROM {}", step.table), &[]).map_err(|e| pg_error(&e))?.iter().map(|r| (r.get(0), r.get(1))).collect() } else { HashMap::new() };
            tables.insert(step.table, done);
        }
        for (file, sql) in step.files {
            let version = migration_version(file).ok_or_else(|| internal(format!("{file} isn't named V<number>__<name>.sql.")))?;
            if version < step.from || version > step.to {
                continue;
            }
            let sha = crate::core::sha256_hex(sql);
            if let Some(had) = tables[step.table].get(&version) {
                if *had != sha {
                    eprintln!("Warning: {file} changed after it was applied here; put changes in a new migration.");
                }
                continue;
            }
            run(&mut db, &format!("CREATE TABLE IF NOT EXISTS {} (version bigint PRIMARY KEY, name text NOT NULL, sha256 text NOT NULL, applied_at bigint NOT NULL)", step.table))?;
            let mut attempt = 1;
            loop {
                let out = db
                    .batch_execute("BEGIN")
                    .and_then(|_| db.batch_execute(sql))
                    .and_then(|_| db.execute(&format!("INSERT INTO {} (version, name, sha256, applied_at) VALUES ($1, $2, $3, $4)", step.table), &[&version, file, &sha, &js::now_ms()]))
                    .and_then(|_| db.batch_execute("COMMIT"));
                let Err(e) = out else { break };
                let _ = run(&mut db, "ROLLBACK");
                if attempt == 6 || e.code() != Some(&postgres::error::SqlState::LOCK_NOT_AVAILABLE) {
                    return Err(internal(format!("{file}: {}", message(&e))));
                }
                attempt += 1;
                eprintln!("{file}: waited 5 s for a table lock; retrying in 10 s (attempt {attempt} of 6).");
                std::thread::sleep(Duration::from_secs(10));
            }
            tables.get_mut(step.table).expect("read above").insert(version, sha);
            applied.push(file.to_string());
        }
    }
    crate::ext::hooks().migrated(&mut |sql| run(&mut db, sql))?;
    // A backup made with pg_dump --role=prattle_owner must read these tables too.
    for table in tables.keys() {
        run(&mut db, &format!("DO $$ BEGIN IF to_regclass('{table}') IS NOT NULL THEN GRANT SELECT ON {table} TO prattle_owner; END IF; END $$"))?;
    }
    run(&mut db, "SELECT pg_advisory_unlock(7340001)")?;
    Ok(applied)
}

// A column's value as the database returned it: integers of any width, floats and numeric, booleans
// and text. Row::get turns it into the type asked for with FromCol.
pub enum Col<'a> {
    Null,
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(&'a str),
}

impl Col<'_> {
    fn kind(&self) -> &'static str {
        match self {
            Col::Null => "NULL",
            Col::Int(_) => "an integer",
            Col::Float(_) => "a float",
            Col::Bool(_) => "a boolean",
            Col::Text(_) => "text",
        }
    }
}

// A Rust type a column can be read as.
pub trait FromCol: Sized {
    fn from_col(c: Col<'_>) -> R<Self>;
}

fn mismatch<T>(want: &str, got: &Col) -> R<T> {
    Err(internal(format!("Expected {want} from the database, got {}.", got.kind())))
}

// Integers of any width; booleans as 0 and 1; whole floats and numerics, as sum() returns.
impl FromCol for i64 {
    fn from_col(c: Col<'_>) -> R<i64> {
        match c {
            Col::Int(i) => Ok(i),
            Col::Bool(b) => Ok(i64::from(b)),
            Col::Float(f) if f.fract() == 0.0 && f.abs() < 9.2e18 => Ok(f as i64),
            other => mismatch("an integer", &other),
        }
    }
}

impl FromCol for f64 {
    fn from_col(c: Col<'_>) -> R<f64> {
        match c {
            Col::Float(f) => Ok(f),
            Col::Int(i) => Ok(i as f64),
            other => mismatch("a number", &other),
        }
    }
}

// Booleans, and integer flags: anything but 0 is true.
impl FromCol for bool {
    fn from_col(c: Col<'_>) -> R<bool> {
        match c {
            Col::Bool(b) => Ok(b),
            Col::Int(i) => Ok(i != 0),
            other => mismatch("a boolean", &other),
        }
    }
}

impl FromCol for String {
    fn from_col(c: Col<'_>) -> R<String> {
        match c {
            Col::Text(s) => Ok(s.to_string()),
            other => mismatch("text", &other),
        }
    }
}

impl<T: FromCol> FromCol for Option<T> {
    fn from_col(c: Col<'_>) -> R<Option<T>> {
        match c {
            Col::Null => Ok(None),
            c => T::from_col(c).map(Some),
        }
    }
}

// A value bound to a $n parameter, converted to the type Postgres inferred there (Bind).
#[derive(Debug)]
pub enum Arg<'a> {
    Null,
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(&'a str),
    // For `= ANY($1)`, with $1 a bigint[] or text[].
    Ints(&'a [i64]),
    Texts(Vec<&'a str>),
}

impl Arg<'_> {
    fn kind(&self) -> &'static str {
        match self {
            Arg::Null => "NULL",
            Arg::Int(_) => "an integer",
            Arg::Float(_) => "a number",
            Arg::Bool(_) => "a boolean",
            Arg::Text(_) => "text",
            Arg::Ints(_) => "a list of integers",
            Arg::Texts(_) => "a list of text",
        }
    }
}

// A Rust value that can be bound to a parameter; params! takes any of them.
pub trait ToArg {
    fn to_arg(&self) -> Arg<'_>;
}

macro_rules! to_int {
    ($($t:ty),*) => {$(
        impl ToArg for $t {
            fn to_arg(&self) -> Arg<'_> {
                Arg::Int(i64::try_from(*self).unwrap_or(i64::MAX))
            }
        }
    )*};
}
to_int!(i64, i32, u32, u64, usize);

impl ToArg for f64 {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Float(*self)
    }
}

impl ToArg for bool {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Bool(*self)
    }
}

impl ToArg for str {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Text(self)
    }
}

impl ToArg for String {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Text(self)
    }
}

impl ToArg for [i64] {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Ints(self)
    }
}

impl ToArg for Vec<i64> {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Ints(self)
    }
}

impl ToArg for [String] {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Texts(self.iter().map(String::as_str).collect())
    }
}

impl ToArg for Vec<String> {
    fn to_arg(&self) -> Arg<'_> {
        self.as_slice().to_arg()
    }
}

impl ToArg for [&str] {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Texts(self.to_vec())
    }
}

impl ToArg for Vec<&str> {
    fn to_arg(&self) -> Arg<'_> {
        self.as_slice().to_arg()
    }
}

impl<T: ToArg> ToArg for Option<T> {
    fn to_arg(&self) -> Arg<'_> {
        self.as_ref().map_or(Arg::Null, ToArg::to_arg)
    }
}

impl<T: ToArg + ?Sized> ToArg for &T {
    fn to_arg(&self) -> Arg<'_> {
        (**self).to_arg()
    }
}

// The arguments for $1, $2, ... in order: c.exec("UPDATE files SET size = $1 WHERE id = $2", params![size, id]).
#[macro_export]
macro_rules! params {
    () => {
        &[] as &[&dyn $crate::db::ToArg]
    };
    ($($arg:expr),+ $(,)?) => {
        &[$(&$arg as &dyn $crate::db::ToArg),+] as &[&dyn $crate::db::ToArg]
    };
}
pub use crate::params;

// A test that needs Postgres says so when it skips itself, on stderr past the test harness's capture,
// so a plain cargo test shows what it didn't run.
pub fn skipped(needs: &str) {
    use std::io::Write;
    let name = std::thread::current().name().unwrap_or("a database test").to_string();
    // One write, so the test harness's output can't split it, on a line of its own: the harness may
    // have printed another test's name without the newline yet.
    let _ = std::io::stderr().write_all(format!("\nskipped {name}: set {needs} or run npm run test:unit\n").as_bytes());
}

// The facade against a scratch Postgres, skipped unless
// PRATTLE_TEST_DATABASE_URL is set, as npm run test:unit does. Each test makes its own workspaces there.
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    fn url() -> Option<String> {
        js::env("PRATTLE_TEST_DATABASE_URL")
    }

    // The shared pool, after migrating the database once.
    fn pool() -> Option<Pool> {
        static POOL: OnceLock<Pool> = OnceLock::new();
        let cfg = DbConfig::Url(url()?);
        Some(POOL.get_or_init(|| blocking(|| migrate_with(&cfg, None, &plan())).and_then(|_| Pool::build(&cfg, None, 8)).expect("pool")).clone())
    }

    // A pool of one connection, so a test sees what the last transaction left on it.
    fn single(app: &str) -> Pool {
        pool();
        let url = url().expect("url");
        Pool::build(&DbConfig::Url(format!("{url}{}application_name={app}", if url.contains('?') { '&' } else { '?' })), None, 1).expect("pool")
    }

    fn workspace(p: &Pool) -> Db {
        let key = crate::core::random_hex(6);
        p.workspace(p.service().write(|c| c.returning("INSERT INTO workspaces (public_id, slug, name, created_at) VALUES ($1, $1, 'test', 0) RETURNING id", params![key])).expect("workspace"))
    }

    fn keys(ws: &Db) -> Vec<String> {
        ws.read(|c| c.all("SELECT key FROM meta ORDER BY key", params![], |r| r.get(0))).expect("keys")
    }

    fn put(c: &Conn, key: &str) -> R<usize> {
        c.exec("INSERT INTO meta (key, value) VALUES ($1, 'v')", params![key])
    }

    // Kills the backends whose application_name is app, as a restarted database would.
    fn terminate(app: &str) {
        let mut raw = postgres::Client::connect(&url().expect("url"), postgres::NoTls).expect("raw");
        let n: i64 = raw.query_one("SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE application_name = $1", &[&app]).expect("terminate").get(0);
        assert!(n >= 1, "no backend named {app}");
        while raw.query_one("SELECT count(*) FROM pg_stat_activity WHERE application_name = $1", &[&app]).expect("count").get::<_, i64>(0) > 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn read_is_read_only_and_write_commits_on_err() {
        let Some(p) = pool() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        let ws = workspace(&p);
        let e = ws.read(|c| put(c, "a")).unwrap_err();
        assert!(e.msg.contains("read-only transaction"), "{}", e.msg);
        // access.rs counts a wrong code and returns the error from inside the closure; the count sticks.
        let e = ws.write(|c| put(c, "a").and_then(|_| Err::<(), _>(internal("wrong code")))).unwrap_err();
        assert_eq!(e.msg, "wrong code");
        assert_eq!(keys(&ws), ["a"]);
        // A failed statement aborts the transaction; a closure that swallows it gets it back, and
        // nothing it wrote is kept.
        let e = ws.write(|c| put(c, "b").map(|_| put(c, "a").is_err())).unwrap_err();
        assert!(e.msg.contains("duplicate key"), "{}", e.msg);
        assert_eq!(keys(&ws), ["a"]);
        assert!(p.workspace(i64::MAX).write(|_| Ok(())).unwrap_err().msg.contains("No workspace"));
    }

    // A pooled connection stops a statement after 10 s and an idle transaction after a minute, unless its
    // transaction lifts both; that ends with the transaction.
    #[test]
    fn pool_timeouts() {
        let Some(_) = url() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        let p = single("s1-timeouts");
        let show = |c: &Conn| Ok((c.one("SHOW statement_timeout", params![], |r| r.get::<String>(0))?, c.one("SHOW idle_in_transaction_session_timeout", params![], |r| r.get::<String>(0))?));
        let set = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(p.service().read(show).unwrap(), set("10s", "1min"));
        assert_eq!(p.service().read(|c| c.no_timeouts().and_then(|_| show(c))).unwrap(), set("0", "0"));
        assert_eq!(p.service().read(show).unwrap(), set("10s", "1min"));
    }

    #[test]
    fn write_rolls_back_on_panic() {
        let Some(_) = url() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        let p = single("s1-panic");
        let ws = workspace(&p);
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ws.write(|c| put(c, "a").map(|_| panic!("boom")))));
        assert!(out.is_err());
        // The pool's one connection came back out of that transaction.
        ws.write(|c| put(c, "b")).unwrap();
        assert_eq!(keys(&ws), ["b"]);
    }

    #[test]
    fn tx_rolls_back_to_its_savepoint() {
        let Some(p) = pool() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        let ws = workspace(&p);
        ws.write(|c| {
            put(c, "a")?;
            // A statement fails inside: the savepoint rolls back and the write carries on.
            let e = tx(c, || put(c, "b").and_then(|_| put(c, "a"))).unwrap_err();
            assert!(e.msg.contains("duplicate key"), "{}", e.msg);
            assert!(tx(c, || put(c, "c").and_then(|_| Err::<(), _>(internal("no")))).is_err());
            tx(c, || put(c, "d"))?;
            tx(c, || {
                put(c, "e")?;
                assert!(tx(c, || put(c, "e")).is_err());
                put(c, "f")
            })?;
            put(c, "g")
        })
        .unwrap();
        assert_eq!(keys(&ws), ["a", "d", "e", "f", "g"]);
    }

    #[test]
    fn one_and_opt_take_the_first_row() {
        let Some(p) = pool() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        let ws = workspace(&p);
        ws.write(|c| put(c, "a").and_then(|_| put(c, "b"))).unwrap();
        ws.read(|c| {
            let first = |r: &Row| r.get::<String>(0);
            assert_eq!(c.one("SELECT key FROM meta ORDER BY key", params![], first)?, "a");
            assert_eq!(c.opt("SELECT key FROM meta ORDER BY key DESC", params![], first)?.as_deref(), Some("b"));
            assert!(c.one("SELECT key FROM meta WHERE key = 'z'", params![], first).is_err());
            assert_eq!(c.opt("SELECT key FROM meta WHERE key = 'z'", params![], first)?, None);
            Ok(())
        })
        .unwrap();
        // Like claiming an emailed code: a DELETE that matches two rows removes both and returns one.
        let gone = ws.write(|c| c.opt("DELETE FROM meta WHERE key IN ('a', 'b') RETURNING key", params![], |r| r.get::<String>(0))).unwrap();
        assert!(gone.is_some());
        assert!(keys(&ws).is_empty());
    }

    #[test]
    fn row_level_security_and_the_search_role() {
        let Some(p) = pool() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        let (a, b) = (workspace(&p), workspace(&p));
        a.write(|c| put(c, "only-a")).unwrap();
        b.write(|c| put(c, "only-b")).unwrap();
        assert_eq!(keys(&b), ["only-b"]);
        assert!(b.write(|c| c.exec("INSERT INTO meta (workspace_id, key, value) VALUES ($1, 'x', 'y')", params![a.id()])).is_err());
        assert!(p.service().read(|c| c.all("SELECT key FROM meta", params![], |r| r.get::<String>(0))).is_err());
        let (both, after) = b
            .read(|c| {
                let both = c.as_search_role(|c| c.all("SELECT key FROM meta WHERE workspace_id = ANY($1) ORDER BY key", params![vec![a.id(), b.id()]], |r| r.get::<String>(0)))?;
                Ok((both, c.all("SELECT key FROM meta ORDER BY key", params![], |r| r.get::<String>(0))?))
            })
            .unwrap();
        assert_eq!(both, ["only-a", "only-b"]);
        assert_eq!(after, ["only-b"]);
        // One statement prepared as the search role, then run again as prattle_app on the same
        // connection: Postgres must plan it again with the policy, not reuse the unfiltered plan.
        let q = "SELECT key FROM meta WHERE key LIKE 'only-%' ORDER BY key";
        let (search, app) = b.read(|c| Ok((c.as_search_role(|c| c.all(q, params![], |r| r.get::<String>(0)))?, c.all(q, params![], |r| r.get::<String>(0))?))).unwrap();
        assert!(search.len() >= 2, "{search:?}");
        assert_eq!(app, ["only-b"]);
        let e = b.read(|c| c.as_search_role(|c| c.exec("DELETE FROM meta WHERE workspace_id = $1", params![a.id()]))).unwrap_err();
        assert!(e.msg.contains("read-only transaction"), "{}", e.msg);
        assert!(b.write(|c| c.as_search_role(|_| Ok(()))).is_err());
        assert!(p.service().read(|c| c.as_search_role(|_| Ok(()))).is_err());
        assert_eq!(keys(&a), ["only-a"]);
    }

    #[test]
    fn returning_and_void_columns() {
        let Some(p) = pool() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        let ws = workspace(&p);
        ws.write(|c| {
            assert_eq!(c.returning("INSERT INTO audit (at, actor, action) VALUES (1, 'cli', 'x') RETURNING id", params![])?, 1);
            // A void column, which exec never reads.
            assert_eq!(c.exec("SELECT pg_advisory_xact_lock($1)", params![ws.id()])?, 1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn binds_and_reads_each_type() {
        let Some(p) = pool() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        let text = "s";
        p.service()
            .read(|c| {
                let row = c.one(
                    "SELECT $1::bigint, $2::int, $3::bigint, $4::bigint, $5::bigint, $6::float8, $7::boolean, $8::text, $9::varchar, $10::bigint, $11::text",
                    params![-5i64, 7i32, 8u32, 9u64, 10usize, 1.5f64, true, text, String::from("t"), None::<i64>, Some("x")],
                    |r| Ok((r.get::<i64>(0)?, r.get::<i64>(1)?, r.get::<i64>(2)?, r.get::<i64>(3)?, r.get::<i64>(4)?, r.get::<f64>(5)?, r.get::<bool>(6)?, r.get::<String>(7)?, r.get::<String>(8)?, r.get::<Option<i64>>(9)?, r.get::<Option<String>>(10)?)),
                )?;
                assert_eq!(row, (-5, 7, 8, 9, 10, 1.5, true, "s".into(), "t".into(), None, Some("x".into())));
                // References, and lists for = ANY, as bigint[], int[] and text[].
                let ids = vec![1i64, 2, 3];
                let names = vec![String::from("a"), String::from("b")];
                let strs = vec!["c", "d"];
                let any = c.one(
                    "SELECT 2::bigint = ANY($1), 3::bigint = ANY($2), 2 = ANY($3), 'b'::text = ANY($4), 'a'::text = ANY($5), 'd'::text = ANY($6), 'c'::text = ANY($7), 5::bigint = ANY($8)",
                    params![ids, &ids[..], ids, names, &names[..], strs, &strs[..], &&ids],
                    |r| (0..8).map(|i| r.get::<bool>(i)).collect::<R<Vec<_>>>(),
                )?;
                assert_eq!(any, [true, true, true, true, true, true, true, false]);
                // Conversions to the parameter's type: a whole float to an integer, an integer to a
                // float or numeric, a boolean to an integer.
                let conv = c.one(
                    "SELECT $1::bigint, $2::float8, $3::bigint, $4::numeric, $5::numeric, $6::numeric, $7::int2",
                    params![3.0f64, 2i64, true, 12_345_678_901_234i64, 0.00005f64, -1234.5678f64, 12i64],
                    |r| Ok((r.get::<i64>(0)?, r.get::<f64>(1)?, r.get::<i64>(2)?, r.get::<i64>(3)?, r.get::<f64>(4)?, r.get::<f64>(5)?, r.get::<i64>(6)?)),
                )?;
                assert_eq!(conv, (3, 2.0, 1, 12_345_678_901_234, 0.00005, -1234.5678, 12));
                // A fraction into an integer, or an integer out of range, fails without aborting the transaction.
                assert!(c.one("SELECT $1::bigint", params![3.5f64], |r| r.get::<i64>(0)).unwrap_err().msg.contains("whole number"));
                assert!(c.one("SELECT $1::int", params![i64::MAX], |r| r.get::<i64>(0)).is_err());
                assert!(c.one("SELECT $1::bigint", params!["text"], |r| r.get::<i64>(0)).is_err());
                // What the code reads: SELECT 1 (integer), sum() (numeric), count(*), a comparison
                // (boolean), numeric fractions and big values, int2, float4, NULL.
                let reads = c.one(
                    "SELECT 1, sum(x), sum(x), count(*), 1 < 2, 1 < 2, 2.5::numeric, 100000000::numeric, -12345678901234567890123::numeric, 0.000123::numeric, 3::int2, 1.5::float4, NULL::bigint, 'NaN'::numeric FROM (VALUES (1::bigint), (2)) v(x)",
                    params![],
                    |r| Ok(((r.get::<i64>(0)?, r.get::<i64>(1)?, r.get::<f64>(2)?, r.get::<i64>(3)?, r.get::<bool>(4)?, r.get::<i64>(5)?, r.get::<f64>(6)?), (r.get::<i64>(7)?, r.get::<f64>(8)?, r.get::<f64>(9)?, r.get::<i64>(10)?, r.get::<f64>(11)?, r.get::<Option<i64>>(12)?, r.get::<f64>(13)?))),
                )?;
                assert_eq!(&format!("{reads:?}"), "((1, 3, 3.0, 2, true, 1, 2.5), (100000000, -1.2345678901234568e22, 0.000123, 3, 1.5, None, NaN))");
                assert!(c.one("SELECT 2.5::numeric", params![], |r| r.get::<i64>(0)).is_err());
                assert_eq!(c.one("SELECT pg_advisory_xact_lock(1)", params![], |r| r.get::<Option<i64>>(0))?, None);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn replaces_a_connection_the_server_closed() {
        let Some(_) = url() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        let p = single("s1-stale");
        let ws = workspace(&p);
        ws.write(|c| put(c, "a")).unwrap();
        terminate("s1-stale");
        assert_eq!(keys(&ws), ["a"]);
        terminate("s1-stale");
        p.ping().unwrap();
    }

    #[test]
    fn migrate_again_changes_nothing() {
        let Some(url) = url() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        pool();
        assert!(migrate_with(&DbConfig::Url(url), None, &plan()).unwrap().is_empty());
    }

    #[test]
    fn migrations_list_every_file_in_order() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let mut files: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|f| f.ends_with(".sql")).collect();
        files.sort_by_key(|f| migration_version(f).unwrap_or_else(|| panic!("{f} isn't named V<number>__<name>.sql")));
        assert_eq!(files, FILES.iter().map(|(f, _)| *f).collect::<Vec<_>>());
    }

    #[test]
    fn tls_verifies_the_server() {
        let (Some(url), Ok(root)) = (url(), std::env::var("PRATTLE_TEST_SSLROOTCERT")) else { return skipped("PRATTLE_TEST_DATABASE_URL and PRATTLE_TEST_SSLROOTCERT") };
        pool();
        // The test URL may say sslmode=disable for the plain-TCP tests; this one wants TLS.
        let url = url.replace("sslmode=disable", "sslmode=prefer");
        let p = Pool::build(&DbConfig::Url(url.clone()), Some(Path::new(&root)), 1).unwrap();
        let mut s = p.pg.get().unwrap();
        assert!(s.c.query_one("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()", &[]).unwrap().get::<_, bool>(0));
        drop(s);
        p.service().read(|c| c.one("SELECT 1", params![], |r| r.get::<i64>(0))).unwrap();
        if let Ok(other) = std::env::var("PRATTLE_TEST_OTHER_CA") {
            let e = Pool::build(&DbConfig::Url(url), Some(Path::new(&other)), 1).err().expect("a CA that didn't sign the server's certificate");
            assert!(e.msg.contains("certificate"), "{}", e.msg);
        }
    }

    // sslmode=require with no CA to check the server against is refused, never a plain connection.
    #[test]
    fn tls_without_a_root() {
        let config = |url: &str| url.parse::<tokio_postgres::Config>().unwrap();
        assert!(tls(&mut config("postgres://u@h/d?sslmode=require"), None).is_err_and(|e| e.msg.contains("PGSSLROOTCERT")));
        assert!(tls(&mut config("postgres://u@h/d"), None).is_ok_and(|t| t.is_none()));
        assert!(tls(&mut config("postgres://u@h/d?sslmode=disable"), Some(Path::new("/nonexistent"))).is_ok_and(|t| t.is_none()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn listen_gets_notifications_and_reconnects() {
        let Some(url) = url() else { return skipped("PRATTLE_TEST_DATABASE_URL") };
        let p = pool().unwrap();
        let channel = format!("s1-test-{}", crate::core::random_hex(4));
        let mut rx = listen_with(&DbConfig::Url(url.clone()), &[&channel], None).unwrap();
        let (raw, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(conn);
        let listening = format!("LISTEN \"{channel}\";");
        let backends = async || raw.query_one("SELECT count(*) FROM pg_stat_activity WHERE query = $1", &[&listening]).await.unwrap().get::<_, i64>(0);
        while backends().await == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let next = async |rx: &mut tokio::sync::mpsc::Receiver<Notice>| tokio::time::timeout(Duration::from_secs(15), rx.recv()).await.expect("a notice in time").expect("open");
        let state = |s: &str| Notice { channel: String::new(), payload: s.into() };
        assert_eq!(next(&mut rx).await, state("listening"));
        // As events.rs sends them: pg_notify through the facade, delivered when the write commits.
        p.service().write(|c| c.exec("SELECT pg_notify($1, $2)", params![channel, "hello"])).unwrap();
        assert_eq!(next(&mut rx).await, Notice { channel: channel.clone(), payload: "hello".into() });
        let killed: i64 = raw.query_one("SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE query = $1", &[&listening]).await.unwrap().get(0);
        assert_eq!(killed, 1);
        assert_eq!(next(&mut rx).await, state("lost"));
        assert_eq!(next(&mut rx).await, state("reconnected"));
        raw.execute("SELECT pg_notify($1, 'again')", &[&channel]).await.unwrap();
        assert_eq!(next(&mut rx).await, Notice { channel, payload: "again".into() });
    }
}
