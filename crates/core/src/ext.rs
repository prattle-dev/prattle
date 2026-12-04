// Where a build that runs Prattle as a service for many workspaces plugs in. This crate's own server
// runs one workspace; such a build installs its Hooks once at start (install), gives each workspace it
// opens a Policy (Workspace::policy), and answers requests through its Service (http::App::Many). Each
// default is what a server for one workspace does.
use crate::core::{Later, Member, Workspace};
use crate::db::{Conn, DbConfig, Pool};
use crate::guard::R;
use crate::http::{Cidr, Req, Server};
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use serde_json::Value;
use std::any::Any;
use std::convert::Infallible;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use tower::util::BoxCloneSyncService;

pub type Routes = BoxCloneSyncService<Request<Body>, Response, Infallible>;
pub type Pending<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

// What the service adds around every workspace. Each default is a server for one workspace.
pub trait Hooks: Send + Sync {
    // The database a server, a command or `migrate` uses: None for the one PRATTLE_DATABASE_URL names.
    fn database(&self, _data_dir: &Path) -> Option<R<DbConfig>> {
        None
    }
    // The migrations `prattle-server migrate` applies, in order; None for this crate's own.
    fn migrations(&self) -> Option<Vec<crate::db::Step>> {
        None
    }
    // The workspaces columns the statement that locks a workspace for a write reads (db::Conn::locked).
    fn lock_columns(&self) -> &'static str {
        "id"
    }
    // After the migrations, on the migrating connection: `run` executes SQL.
    fn migrated(&self, _run: &mut dyn FnMut(&str) -> R<()>) -> R<()> {
        Ok(())
    }
    // A command on one of the service's workspaces (--workspace <slug>): the workspace's handle and how
    // it's named, or None when the command names none.
    fn command_workspace(&self, _pool: &Pool, _data_dir: &Path, _config: &Value, _slug: &str) -> R<Option<Opened>> {
        Ok(None)
    }
    // The service's own email sender, when its settings choose one (mail::Mail::with); None for SMTP or none.
    fn mail(&self) -> Option<Result<crate::mail::Mail, String>> {
        None
    }
    // The command's name in help and usage lines.
    fn bin(&self) -> &'static str {
        "prattle-server"
    }
    // The service's section of help, after the server's commands.
    fn help(&self) -> String {
        String::new()
    }
    // Whether commands need --workspace <slug>: a service with many workspaces.
    fn many(&self) -> bool {
        false
    }
    // The service's own commands, before the server's: true when `cmd` was one.
    fn command(&self, _cmd: &str, _args: &[String]) -> bool {
        false
    }
    // The service's part of a workspace's periodic cleanup (retention::sweep), in its transaction.
    fn sweep(&self, _ws: &Workspace, _c: &Conn) -> R<()> {
        Ok(())
    }
    // In `prattle-server erase`'s transaction: the person's account, which other workspaces may share. How many
    // other workspaces it belongs to, or None for a member with no account.
    fn erase_account(&self, _ws: &Workspace, _c: &Conn, _member: i64) -> R<Option<i64>> {
        Ok(None)
    }
    // After `prattle-server erase` in a workspace: the person's copies elsewhere.
    fn erased(&self, _ws: &Workspace, _member: i64, _messages: bool) -> R<()> {
        Ok(())
    }
    // In retention::deidentify's transaction: the service's rows about member `id` and their agents.
    fn deidentify(&self, _c: &Conn, _id: i64) -> R<()> {
        Ok(())
    }
    // `prattle-server stats` from the service's tables; None reads the one workspace.
    fn stats(&self, _pool: &Pool, _dir: &Path, _day: &str, _zone: chrono_tz::Tz, _now: i64) -> Option<R<Value>> {
        None
    }
    // `prattle-server flag`: None runs the server's own.
    fn flag_command(&self, _args: &[String]) -> Option<R<String>> {
        None
    }
    // In an export's read of the workspace: the service's own lists.
    fn export_lists(&self, _ws: &Workspace, _c: &Conn, _out: &mut dyn crate::export::Out) -> R<()> {
        Ok(())
    }
    // The export README's sections for the service.
    fn export_readme(&self, _ws: &Workspace) -> String {
        String::new()
    }
    // The tool descriptions agents get, as the service changes them.
    fn tool_definitions(&self, _tools: &mut Value) {}
    // Whether read who=<asked>, answered with `answer`, is worth recording for the person.
    fn missed_lookup(&self, _ws: &Workspace, _answer: &str, _asked: &str) -> bool {
        false
    }
    // Records one in the workspace's transaction.
    fn record_missed(&self, _c: &Conn, _agent: i64, _asked: &str) -> R<()> {
        Ok(())
    }
    // An invitation to `email` from `ws`, asked for from network address `ip`, or resent: why it can't go,
    // or None.
    fn invite_refusal<'a>(&'a self, _ws: &'a Workspace, _ip: Option<&'a str>, _email: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async { None })
    }
    // In an invitation's transaction, the service's record of invited inbox `inbox` in workspace `wid`:
    // until `expires`, or with None, no longer.
    fn inbox(&self, _c: &Conn, _wid: i64, _inbox: &str, _expires: Option<i64>) -> R<()> {
        Ok(())
    }
    // A `manage` action the service answers itself, before the server's own; None for the server's.
    fn manage<'a>(&'a self, _call: &'a crate::manage::Call<'a>) -> Pending<'a, Option<R<String>>> {
        Box::pin(async { None })
    }
    // The actions and `set` targets the service adds, and their lines in `manage help`; the targets and the
    // `set` line are workspace `ws`'s.
    fn manage_actions(&self) -> &'static [&'static str] {
        &[]
    }
    fn manage_settings(&self, _ws: &Workspace) -> &'static [&'static str] {
        &[]
    }
    fn manage_set_line(&self, _ws: &Workspace) -> Option<&'static str> {
        None
    }
    fn manage_help(&self) -> &'static [&'static str] {
        &[]
    }
    // Lines `manage settings` adds for `person`: an owner's (`owner`), or everyone's at the end.
    fn manage_lines<'a>(&'a self, _s: &'a Arc<Server>, _person: &'a Member, _owner: bool) -> Pending<'a, R<Vec<String>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    // After `manage` changed who's in the workspace or a role.
    fn manage_synced<'a>(&'a self, _s: &'a Arc<Server>) -> Pending<'a, R<()>> {
        Box::pin(async { Ok(()) })
    }
    // The web view's API with the service's own routes added, which take the same deadline.
    fn api_routes(&self, api: axum::Router) -> axum::Router {
        api
    }
    // Audit actions the service records, after access::ACTIONS.
    fn audit_actions(&self) -> &'static [&'static str] {
        &[]
    }
    // Whether the request log goes to stdout instead of its files, where the service's log collector reads it.
    fn log_to_stdout(&self) -> bool {
        false
    }
    // The origins the pages may ask for payment from, in a permissions-policy allowlist; none by default.
    fn payment_origins(&self) -> &'static str {
        ""
    }
    // How many server copies have reported since `since`, when the build counts them: each enforces its
    // share of a limit (guard::share). None: this server runs alone.
    fn tasks(&self, _c: &Conn, _since: i64) -> R<Option<i64>> {
        Ok(None)
    }
    // More of read who='s lookup: SQL that adds to its `hit` member ids, given $1 an address.
    fn who_also(&self) -> &'static str {
        ""
    }
    // Headers `frame` drops from every request that didn't come through `edge`.
    fn edge_headers(&self) -> &'static [&'static str] {
        &[]
    }
    // Whether an agent uploads a file straight to the S3 bucket, with a link the server signs, rather than
    // through the server: a service's, whose bucket every agent reaches. A server for one workspace takes
    // the bytes itself, since its store may be a folder or a bucket only it reaches.
    fn direct_uploads(&self) -> bool {
        false
    }
}

struct One;
impl Hooks for One {}

static HOOKS: OnceLock<Box<dyn Hooks>> = OnceLock::new();

// Before anything reads a hook.
pub fn install(hooks: Box<dyn Hooks>) {
    if HOOKS.set(hooks).is_err() {
        panic!("ext::install runs once, before any hook is read");
    }
}

pub fn hooks() -> &'static dyn Hooks {
    HOOKS.get_or_init(|| Box::new(One)).as_ref()
}

// A workspace a command opened on the service: its handle, name, public id, addresses and policy.
pub struct Opened {
    pub db: crate::db::Db,
    pub name: String,
    pub public_id: String,
    pub base_url: String,
    pub app_url: String,
    pub policy: Option<Arc<dyn Policy>>,
}

// What the service decides for one workspace. Workspace::policy holds it; None is a server for one
// workspace, where none of this applies.
pub trait Policy: Send + Sync + Any {
    fn as_any(&self) -> &dyn Any;
    // Every tool call: why the workspace answers none (and its status), or None.
    fn admit(&self, _ws: &Workspace) -> R<()> {
        Ok(())
    }
    // What the web view shows across the top: why the workspace is paused or read-only.
    fn notice(&self, _ws: &Workspace) -> Option<String> {
        None
    }
    // Why posts, reactions and file shares stop for `me`, if they do.
    fn read_only_for(&self, _ws: &Workspace, _me: &Member) -> Option<String> {
        None
    }
    // Why the workspace is read-only for everyone, or None.
    fn read_only(&self, _ws: &Workspace) -> Option<String> {
        None
    }
    // Why no new agent connects here, or None.
    fn no_connect(&self, _ws: &Workspace) -> Option<String> {
        None
    }
    // Live streams the workspace may hold open at once, in place of the server's 1,000.
    fn streams(&self, _ws: &Workspace) -> Option<f64> {
        None
    }
    // Why invitations stop, or None.
    fn paused(&self, _ws: &Workspace) -> Option<String> {
        None
    }
    // Why people who join now wait for an owner even with approval off.
    fn joins_held(&self, _ws: &Workspace) -> Option<String> {
        None
    }
    // How many joins within how long (ms) turn approval on by themselves (Workspace::joined).
    fn join_burst(&self, _ws: &Workspace) -> Option<(i64, i64)> {
        None
    }
    // Why the workspace can't take `adding` more people beyond those in it now (people waiting for an owner
    // aren't in it), when the service limits how many it has: what an owner letting them in hears. Past it,
    // whoever joins waits, however they joined (Workspace::joined).
    fn full(&self, _ws: &Workspace, _c: &Conn, _adding: i64) -> R<Option<String>> {
        Ok(None)
    }
    // What a person waiting to join is told in place of "An owner of <workspace> needs to approve you", when
    // the service holds them for a reason of its own.
    fn waiting_note(&self, _ws: &Workspace, _c: &Conn) -> R<Option<String>> {
        Ok(None)
    }
    // A write's check in its transaction, once the server's own checks passed.
    fn writable_at(&self, _ws: &Workspace, _c: &Conn, _me: &Member) -> R<()> {
        Ok(())
    }
    // The limits an agent's request counts against (rates.rs), in place of the per-agent and per-person minute
    // limits when it returns Some.
    fn agent_limits<'a>(&self, _ws: &'a Workspace, _me: &Member) -> Option<Vec<crate::rates::Limit<'a>>> {
        None
    }
    // After an agent's request passed the minute limits.
    fn agent_counted(&self, _ws: &Workspace) -> R<()> {
        Ok(())
    }
    // A daily allowance of `field` (a usage column: posts, reactions, files, bytes) as `me` has it.
    fn daily(&self, _ws: &Workspace, _me: &Member, _field: &str, max: f64) -> f64 {
        max
    }
    // The largest file the workspace takes, in place of the server's maxFileBytes when smaller.
    fn max_file_bytes(&self, _ws: &Workspace) -> Option<f64> {
        None
    }
    // Whether the workspace's own allowances replace each person's daily caps and minutes together.
    fn uncapped(&self, _ws: &Workspace) -> bool {
        false
    }
    // Whether the service pools allowances across everyone in the workspace, which a post can use up.
    fn pooled(&self, _ws: &Workspace) -> bool {
        false
    }
    // Room for `adding` bytes of storage, past the server's own limit.
    fn storage(&self, _ws: &Workspace, _c: &Conn, _adding: f64) -> R<()> {
        Ok(())
    }
    // Room for `adding` bytes of files beside the `stored` ones, uploads not landed yet included, once the
    // server's own limit (storageBytes) allowed them.
    fn files(&self, _ws: &Workspace, _stored: f64, _adding: f64) -> R<()> {
        Ok(())
    }
    // Room for `adding` bytes of uploads today, once the person's own count went up.
    fn uploads(&self, _ws: &Workspace, _c: &Conn, _adding: f64) -> R<()> {
        Ok(())
    }
    // The most messages the workspace's members may post today together, when the service caps them: the
    // post's statement writes nothing past it.
    fn posts_cap(&self, _ws: &Workspace) -> Option<f64> {
        None
    }
    // The refusal for a post the cap stopped, with `today` the workspace's posts today counting it.
    fn posted(&self, _ws: &Workspace, _today: f64) -> R<()> {
        Ok(())
    }
    // Sign-in methods offered, in place of the server's own settings.
    fn methods(&self) -> Option<Vec<&'static str>> {
        None
    }
    // An agent's successful tool call, with the writes it owes left in `later`; reads on `c` when given.
    fn mark_active(&self, _ws: &Workspace, _c: Option<&Conn>, _me: &Member, _later: &mut Later) {}
    // In the writes a read owes.
    fn settle(&self, _ws: &Workspace, _c: &Conn, _later: &Later) -> R<()> {
        Ok(())
    }
    // A line for the person about the workspace's use, to add to a tool call's result.
    fn usage_line(&self, _ws: &Workspace, _member: i64, _human: Option<i64>) -> Option<String> {
        None
    }
    // Whether such a line is waiting for `member`, so its pending answer can't come from memory.
    fn usage_line_due(&self, _ws: &Workspace, _member: i64) -> bool {
        false
    }
}

// The service around a request's workspace, and the listener's routes for it.
pub trait Service: Send + Sync + 'static {
    // The routes for every request, which pick a workspace by Host and path.
    fn routes(self: Arc<Self>) -> Routes;
    fn trusted_proxies(&self) -> Vec<Cidr>;
    // The edge's networks, whose requests keep the headers Hooks::edge_headers names.
    fn edge_proxies(&self) -> Vec<Cidr>;
    // The sign-in methods pages offer, of `methods`.
    fn shown(&self, methods: Vec<&'static str>) -> Vec<&'static str> {
        methods
    }
    // Whether email reaches any address.
    fn email_reaches_anyone(&self) -> bool {
        true
    }
    // After workspace `wid` allows a domain, or stops allowing one.
    fn allow_domain(&self, wid: i64, raw: &str) -> R<()>;
    fn release_domain(&self, wid: i64, raw: &str) -> R<()>;
    // The account session a request carries, and the member in workspace `wid` it maps to.
    fn session_token(&self, req: &Req) -> Option<String>;
    fn session_member(&self, wid: i64, token: &str) -> Option<i64>;
    // The line a person pastes to their agent to connect it to workspace `slug`.
    fn connect_line(&self, slug: &str) -> String;
    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}

// What a workspace's request carries about the service around it (http::Server::scope).
#[derive(Clone)]
pub struct Scope {
    // The app and MCP hosts: the only Host and Origin values accepted.
    pub hosts: Vec<String>,
    pub mcp_url: String,
    pub oauth_secret: String,
    // /<slug>: where this workspace's cookies live.
    pub path: String,
    // The signed-in person's member in this workspace, from their account session.
    pub member: Option<i64>,
    // The workspace's id in the service's tables.
    pub wid: i64,
    pub service: Arc<dyn Service>,
}

impl Scope {
    pub fn allow_domain(&self, raw: &str) -> R<()> {
        self.service.allow_domain(self.wid, raw)
    }

    pub fn release_domain(&self, raw: &str) -> R<()> {
        self.service.release_domain(self.wid, raw)
    }

    pub fn session_token(&self, req: &Req) -> Option<String> {
        self.service.session_token(req)
    }

    pub fn session_member(&self, token: &str) -> Option<i64> {
        self.service.session_member(self.wid, token)
    }
}

// The line a person pastes to their agent to connect it to a server by its URL.
pub fn server_line(base_url: &str) -> String {
    format!("Set up Prattle for me and connect to the server at {base_url}. Follow https://prattle.dev/install.md")
}

