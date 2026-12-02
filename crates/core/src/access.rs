// Who can join and how people sign in: sign-in methods (GitHub, Google, emailed codes), allowed
// email domains, approval of joiners, people an owner removed, roles, the sign-in window that domain
// joiners' agents depend on, and the audit log.
use crate::core::{DAY, Member, TOKEN_PREFIX, Who, Workspace, b64url, b64url_decode, hex, hmac_sha256, random_bytes, same_bytes, sha256, sha256_hex};
use crate::db::{Conn, ToArg, params, tx};
use crate::events::{self, Event};
use crate::github::form_encode;
use crate::guard::{Error, R, fail, wait_words};
use crate::js;
pub use crate::mail::Mail;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Duration;

// An address as one inbox: lowercase, without a +tag, and for Gmail without dots.
pub fn email_key(email: &str) -> String {
    let lower = email.trim().to_lowercase();
    let Some((local, domain)) = lower.rsplit_once('@') else { return lower };
    let local = local.split('+').next().unwrap_or(local);
    let (local, domain) = match domain {
        "gmail.com" | "googlemail.com" => (local.replace('.', ""), "gmail.com"),
        d => (local.to_string(), d),
    };
    format!("{local}@{domain}")
}

pub const METHODS: [&str; 3] = ["github", "google", "email"];
const CODE_TTL_MS: i64 = 15 * 60_000;
const CODE_ATTEMPTS: i64 = 5;
// Wrong codes an address can be sent in a UTC day, across all its codes: each code allows CODE_ATTEMPTS tries
// and a new code starts them over, so this caps guessing however many codes are asked for.
const WRONG_CODES_PER_DAY: i64 = 20;
// People who joined through an allowed email domain sign in at least this often, so leaving the
// company (losing the mailbox) ends their agents' access.
pub const WINDOW_DAYS: i64 = 30;
// People's list of who's waiting for approval: a page's length (short enough that Who can join, below it,
// stays near), the most handles one request decides on (and that selecting everyone selects), and the
// ways of joining it filters by (`invite` for the invite link, `domain` for an allowed email domain,
// `invitation` for a member's).
pub const WAITING_PAGE: usize = 25;
pub const DECIDE_MAX: usize = 1000;
pub const WAYS: [&str; 4] = ["invite", "domain", "invitation", "github"];
// Every action the audit log records, for the web view's filter, with ext::Hooks::audit_actions after them.
pub const ACTIONS: &[&str] = &[
    "settings.changed", "domain.added", "domain.removed", "role.changed", "member.joined", "member.approved", "member.denied", "member.removed", "member.added_back", "agent.connected",
    "agent.revoked", "invite.created", "invite.revoked", "message.removed", "data.exported", "member.erased", "member.purged", "flag.changed", "message.edited", "message.deleted", "channel.created",
    "channel.renamed", "channel.archived", "channel.unarchived", "invitation.sent", "invitation.revoked", "key.created", "key.revoked",
];
// The most API keys a workspace can have at once, and can make in a UTC day, revoked ones included.
pub const MAX_KEYS: i64 = 10;
const KEYS_PER_DAY: i64 = 20;

// The live invitation for the address a sign-in proves: an emailed code's, or Google's when it hosts the
// mailbox (google_hosts).
fn invited(c: &Conn, id: &Identity) -> R<Option<crate::invites::Invitation>> {
    match id {
        Identity::Email(e) => crate::invites::for_address(c, e),
        Identity::Google { email: e, verified: true, hd, .. } if google_hosts(e, hd.as_deref()) => crate::invites::for_address(c, e),
        _ => Ok(None),
    }
}

pub fn label(method: &str) -> &'static str {
    match method {
        "github" => "GitHub",
        "google" => "Google",
        "email" => "email",
        _ => "a sign-in link",
    }
}

pub fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())
}

// ---------- settings ----------

// What owners set under Settings > People > Who can join, kept in the meta table: only whether joiners wait for approval.
// Every method the server offers counts, and any member may share the invite link. `auto_at`: when approval
// turned on by itself (Workspace::joined), until an owner next turns it on or off; `off_at`: when an owner
// last turned it off.
#[derive(Clone, Debug, Default)]
pub struct Access {
    pub approval: bool,
    pub auto_at: Option<i64>,
    pub off_at: Option<i64>,
}

impl Access {
    pub fn load(c: &Conn) -> R<Access> {
        let raw: Option<String> = c.opt("SELECT value FROM meta WHERE key = 'access'", params![], |r| r.get(0))?;
        let v: Value = raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or(Value::Null);
        let at = |k: &str| v.get(k).and_then(Value::as_i64);
        Ok(Access { approval: v.get("approval").and_then(Value::as_bool).unwrap_or(false), auto_at: at("auto_at"), off_at: at("off_at") })
    }

    // Stored methods stay all on, so a release that still reads them allows every method.
    pub fn json(&self) -> Value {
        json!({ "methods": METHODS, "approval": self.approval, "auto_at": self.auto_at, "off_at": self.off_at })
    }
}

// ---------- sign-in providers ----------

#[derive(Clone)]
pub enum Identity {
    GitHub { id: i64, login: String, org_owner: bool },
    Google { sub: String, email: String, verified: bool, hd: Option<String> },
    Email(String),
}

impl Identity {
    pub fn method(&self) -> &'static str {
        match self {
            Identity::GitHub { .. } => "github",
            Identity::Google { .. } => "google",
            Identity::Email(_) => "email",
        }
    }
}

// Sign in with Google: OpenID Connect's authorization code flow with PKCE, reading the person from userinfo.
pub struct Google {
    client_id: String,
    client_secret: String,
    auth_url: String,
    token_url: String,
    userinfo_url: String,
    http: reqwest::Client,
}

impl Google {
    pub fn from_env() -> Result<Option<Google>, String> {
        let (id, secret) = (js::env("PRATTLE_GOOGLE_CLIENT_ID"), js::env("PRATTLE_GOOGLE_CLIENT_SECRET"));
        let (Some(client_id), Some(client_secret)) = (id.clone(), secret.clone()) else {
            return match (id, secret) {
                (None, None) => Ok(None),
                _ => Err("Set both PRATTLE_GOOGLE_CLIENT_ID and PRATTLE_GOOGLE_CLIENT_SECRET for Sign in with Google. See https://github.com/prattle-dev/prattle/blob/main/docs/self-hosting.md#sign-in-with-google".into()),
            };
        };
        Ok(Some(Google {
            client_id,
            client_secret,
            auth_url: js::env("PRATTLE_GOOGLE_AUTH_URL").unwrap_or_else(|| "https://accounts.google.com/o/oauth2/v2/auth".into()),
            token_url: js::env("PRATTLE_GOOGLE_TOKEN_URL").unwrap_or_else(|| "https://oauth2.googleapis.com/token".into()),
            userinfo_url: js::env("PRATTLE_GOOGLE_USERINFO_URL").unwrap_or_else(|| "https://openidconnect.googleapis.com/v1/userinfo".into()),
            http: http_client()?,
        }))
    }

    pub fn authorize(&self, redirect_uri: &str) -> (String, String, String) {
        let (state, verifier) = (b64url(&random_bytes(16)), b64url(&random_bytes(32)));
        let challenge = b64url(&sha256(verifier.as_bytes()));
        let q = [
            ("client_id", self.client_id.as_str()),
            ("redirect_uri", redirect_uri),
            ("response_type", "code"),
            ("scope", "openid email profile"),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("prompt", "select_account"),
        ];
        (format!("{}?{}", self.auth_url, encode_pairs(&q)), state, verifier)
    }

    pub async fn identity(&self, code: &str, redirect_uri: &str, verifier: &str) -> Result<Identity, String> {
        let form = encode_pairs(&[("grant_type", "authorization_code"), ("code", code), ("redirect_uri", redirect_uri), ("client_id", &self.client_id), ("client_secret", &self.client_secret), ("code_verifier", verifier)]);
        let res = self.http.post(&self.token_url).header("content-type", "application/x-www-form-urlencoded").header("accept", "application/json").body(form).send().await.map_err(|e| e.to_string())?;
        let status = res.status();
        let body: Value = res.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        let Some(token) = body.get("access_token").and_then(Value::as_str) else {
            eprintln!("Google sign-in: the code exchange returned {status}, error {}", body.get("error").and_then(Value::as_str).unwrap_or("none"));
            return Err("Google did not accept the sign-in. Try again.".into());
        };
        let res = self.http.get(&self.userinfo_url).header("authorization", format!("Bearer {token}")).header("accept", "application/json").send().await.map_err(|e| e.to_string())?;
        let ok = res.status().is_success();
        let info: Value = res.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        let (Some(sub), Some(email), true) = (info.get("sub").and_then(Value::as_str), info.get("email").and_then(Value::as_str), ok) else {
            return Err("Could not read your Google account.".into());
        };
        // Some providers send email_verified as the string "true".
        let verified = matches!(info.get("email_verified"), Some(Value::Bool(true))) || info.get("email_verified").and_then(Value::as_str) == Some("true");
        let hd = info.get("hd").and_then(Value::as_str).map(str::to_lowercase);
        Ok(Identity::Google { sub: sub.to_string(), email: email.to_lowercase(), verified, hd })
    }
}

pub fn encode_pairs(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k}={}", form_encode(v))).collect::<Vec<_>>().join("&")
}

// A sign-in flow's state, PKCE verifier and the person to link the account to, signed so the cookie can't be altered.
pub fn flow_cookie(secret: &str, state: &str, verifier: &str, link: Option<i64>) -> String {
    let link = link.map(|l| l.to_string()).unwrap_or_default();
    let sig = b64url(&hmac_sha256(secret.as_bytes(), format!("flow.{state}.{verifier}.{link}").as_bytes()));
    format!("{state}.{verifier}.{link}.{sig}")
}

pub fn read_flow(secret: &str, cookie: &str) -> Option<(String, String, Option<i64>)> {
    let mut parts = cookie.split('.');
    let (state, verifier, link, sig) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let want = hmac_sha256(secret.as_bytes(), format!("flow.{state}.{verifier}.{link}").as_bytes());
    if parts.next().is_some() || state.is_empty() || !same_bytes(&b64url_decode(sig), &want) {
        return None;
    }
    Some((state.to_string(), verifier.to_string(), link.parse().ok()))
}

// ---------- names ----------

pub fn valid_domain(d: &str) -> bool {
    let labels: Vec<&str> = d.split('.').collect();
    d.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
        && labels.last().is_some_and(|t| t.bytes().any(|b| b.is_ascii_lowercase()))
}

// A domain anyone can get an address at, or one under it (mail.163.com): owning an address there says nothing
// about working somewhere. The free and disposable email providers in free_mail.txt.
pub fn personal(domain: &str) -> bool {
    static FREE: LazyLock<HashSet<&str>> = LazyLock::new(|| include_str!("free_mail.txt").lines().filter(|l| !l.is_empty() && !l.starts_with('#')).collect());
    std::iter::successors(Some(domain), |d| d.split_once('.').map(|(_, up)| up)).any(|d| FREE.contains(d))
}

// A lowercase address with a valid domain, or None.
pub fn clean_email(raw: &str) -> Option<String> {
    let e = raw.trim().to_lowercase();
    let (local, domain) = e.rsplit_once('@')?;
    let ok = !local.is_empty() && local.len() <= 64 && e.len() <= 254 && !local.contains('@') && local.bytes().all(|b| b.is_ascii_graphic() && !b"<>()[],;:\\\"".contains(&b)) && valid_domain(domain);
    ok.then_some(e)
}

pub fn domain_of(email: &str) -> &str {
    email.rsplit_once('@').map_or("", |(_, d)| d)
}

// Google speaks for an address only when it hosts the mailbox: a Workspace account at the address's
// domain, or Gmail. A consumer Google account on a work address stays verified after the mailbox is gone.
pub fn google_hosts(email: &str, hd: Option<&str>) -> bool {
    let d = domain_of(email);
    hd == Some(d) || d == "gmail.com" || d == "googlemail.com"
}

// When a person who joined through an allowed email domain must next sign in by (unix ms), proving
// they still have the mailbox; None for everyone else, who keep access until an owner removes them.
pub fn sign_in_by(p: &crate::core::Standing) -> Option<i64> {
    if !matches!(p.joined_by.as_deref(), Some("email" | "google")) {
        return None;
    }
    Some(p.signed_in_at.unwrap_or(0) + WINDOW_DAYS * DAY)
}

// ---------- audit ----------

// Who did something, for the audit log: a person, an agent acting for its person through the manage
// tool, or the server itself ("github", "cli").
#[derive(Clone)]
pub struct Actor {
    pub id: Option<i64>,
    pub name: String,
    pub ip: Option<String>,
    // For an agent's manage call: its person (member id and handle), who is told of each change in Mentions.
    pub person: Option<(i64, String)>,
}

impl Actor {
    pub fn of(m: &Member, ip: &str) -> Actor {
        Actor { id: Some(m.id), name: m.handle.clone(), ip: Some(ip.to_string()), person: None }
    }
    pub fn agent(agent: &Member, ip: &str) -> Actor {
        Actor { person: agent.owner_id.zip(agent.owner_handle.clone()), ..Actor::of(agent, ip) }
    }
    pub fn system(name: &str) -> Actor {
        Actor { id: None, name: name.to_string(), ip: None, person: None }
    }
}

// What an agent's change in `workspace` says in its person's Mentions, from the change's audit entry.
fn notice(workspace: &str, agent: &str, action: &str, target: &str, detail: &str) -> String {
    // An invitation's detail is its role, then ", sent again" for a resend.
    let (role, again) = detail.split_once(", ").map_or((detail, false), |(r, rest)| (r, rest == "sent again"));
    let did = match action {
        "settings.changed" => format!("changed {detail}"),
        "domain.added" => format!("added the allowed email domain {target}"),
        "domain.removed" => format!("removed the allowed email domain {target}"),
        "role.changed" => format!("changed @{target}'s role: {detail}"),
        "member.approved" => format!("approved @{target}"),
        "member.denied" => format!("turned away @{target}"),
        "member.removed" => format!("removed @{target} and their agents"),
        "member.added_back" => format!("let {target} join again"),
        "agent.revoked" => format!("disconnected {target}"),
        "key.revoked" => format!("revoked the API key {target}"),
        "invite.created" if detail.is_empty() => "turned on the invite link".into(),
        "invite.created" => "reset the invite link, so the old one stopped working".into(),
        "invite.revoked" => "turned off the invite link".into(),
        "channel.created" => format!("created {target}"),
        "channel.renamed" => format!("renamed {} to {target}", detail.trim_start_matches("from ")),
        "channel.archived" => format!("archived {target}"),
        "channel.unarchived" => format!("unarchived {target}"),
        "invitation.sent" if again => format!("sent {target} a new invitation to {workspace}"),
        "invitation.sent" => format!("invited {target} to {workspace} as {}", if role == "owner" { "an owner" } else { "a member" }),
        "invitation.revoked" => format!("revoked {target}'s invitation to {workspace}"),
        _ if detail.is_empty() => format!("did {action} for {target}"),
        _ => format!("did {action} for {target}: {detail}"),
    };
    format!("Your agent {agent} {did}.")
}

pub struct SignedIn {
    pub member: Member,
    pub token: String,
    // How a new person joined, for the audit log.
    pub joined: Option<String>,
}

impl Workspace {
    pub fn settings(&self) -> Access {
        self.access.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    // GitHub and Google once configured; email always. A service with many workspaces says which it offers.
    pub fn offers(&self, method: &str) -> bool {
        if let Some(list) = self.policy.as_ref().and_then(|p| p.methods()) {
            return list.contains(&method);
        }
        match method {
            "github" => self.github.is_some(),
            "google" => self.google.is_some(),
            _ => true,
        }
    }

    // The sign-in methods this server can offer.
    pub fn available(&self) -> Vec<&'static str> {
        METHODS.into_iter().filter(|m| self.offers(m)).collect()
    }

    // What the sign-in page offers: email only once some address can use it, so a fresh install
    // doesn't show a form that works for nobody.
    pub fn sign_in_methods(&self, c: &Conn) -> R<Vec<&'static str>> {
        let mut on = self.available();
        let sql = "SELECT EXISTS (SELECT 1 FROM domains) OR EXISTS (SELECT 1 FROM members WHERE email IS NOT NULL AND kind = 'human' AND revoked_at IS NULL)";
        if !c.one(sql, params![], |r| r.get::<bool>(0))? {
            on.retain(|m| *m != "email");
        }
        Ok(on)
    }

    // Whether a person, or an agent's person, may use Prattle now: approved, able to sign in with a
    // method the server offers, and, for people who joined through an allowed email domain, signed in
    // within the last 30 days. Agents get a line to pass on; people are asked to sign in again.
    pub fn standing(&self, m: &Member, base: &str) -> R<()> {
        let p = &m.person;
        let (agent, who, ws) = (m.is_agent(), m.side(), &self.name);
        if p.pending {
            return if agent { fail(format!("Your person, @{who}, is waiting for an owner of {ws} to approve them."), 403) } else { Ok(()) };
        }
        let usable = p.link_only() || (p.github_id.is_some() && self.offers("github")) || (p.google && self.offers("google")) || (p.email.is_some() && self.offers("email"));
        if !usable {
            return if agent {
                fail(format!("Ask your person, @{who}, to sign in to {ws} again at {base}/, because the way they signed in was turned off."), 403)
            } else {
                fail("The way you signed in was turned off here. Sign in another way.", 401)
            };
        }
        if sign_in_by(p).is_some_and(|by| js::now_ms() > by) {
            return if agent {
                fail(format!("Ask your person, @{who}, to sign in to {ws} again at {base}/, because their last sign-in was more than {WINDOW_DAYS} days ago."), 403)
            } else {
                fail(format!("Your last sign-in was more than {WINDOW_DAYS} days ago. Sign in again."), 401)
            };
        }
        Ok(())
    }

    pub fn free_handle(&self, c: &Conn, raw: &str, prefix: &str) -> R<String> {
        let mut base: String = raw.to_lowercase().chars().map(|ch| if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' { ch.to_string() } else { "-".repeat(ch.len_utf16()) }).collect();
        if !base.as_bytes().first().is_some_and(u8::is_ascii_lowercase) || js::utf16_len(&base) < 2 || ["admin", "all", "channel", "prattle", "everyone", "here", "system"].contains(&base.as_str()) || base.starts_with("former-") {
            base = format!("{prefix}-{base}");
        }
        let base: String = base.chars().take(21).collect();
        let mut handle = base.clone();
        let mut n = 2;
        while c.opt(crate::core::HANDLE_HELD, params![handle], |_| Ok(()))?.is_some() {
            handle = format!("{base}-{n}");
            n += 1;
        }
        Ok(handle)
    }

    // The allowed domain an address is at, if any.
    fn allowed_domain(&self, c: &Conn, email: &str) -> R<Option<String>> {
        let d = domain_of(email);
        c.opt("SELECT domain FROM domains WHERE domain = $1", params![d], |r| r.get(0))
    }

    // A web sign-in by any method. The same GitHub account, Google account or proven address always
    // maps to the same person. With `link`, a signed-in person adds this way of signing in. Otherwise
    // someone new joins if a way in admits them: an invitation to the address an emailed code or Google
    // proved (invites.rs), the GitHub org, or an allowed domain for a Google account or an address that
    // proved it gets mail there (never a GitHub account's email). Nobody an owner removed gets back in
    // this way until an owner adds them back.
    pub fn sign_in(&self, c: &Conn, id: &Identity, link: Option<i64>) -> R<SignedIn> {
        let method = id.method();
        if !self.offers(method) {
            return fail(format!("Signing in with {} is turned off for {}.", label(method), self.name), 403);
        }
        let find = |sql: &str, v: &dyn ToArg| -> R<Option<(i64, Option<String>)>> {
            c.opt(&format!("SELECT id, google_sub FROM members WHERE {sql} AND kind = 'human' AND revoked_at IS NULL"), &[v], |r| Ok((r.get(0)?, r.get(1)?)))
        };
        tx(c, || {
            let ws = &self.name;
            let (found, email) = match id {
                Identity::GitHub { id, .. } => (find("github_id = $1", id)?, None),
                Identity::Google { sub, email, verified, hd } => {
                    let email = (*verified && google_hosts(email, hd.as_deref())).then(|| email.clone());
                    match find("google_sub = $1", sub)? {
                        Some(p) => (Some(p), email),
                        None => {
                            let by_email = match &email { Some(e) => find("email = $1", e)?, None => None };
                            if let Some((_, Some(other))) = &by_email
                                && other != sub
                            {
                                return fail(format!("{} belongs to another Google account in {ws}. Ask an owner.", email.unwrap_or_default()), 409);
                            }
                            (by_email, email)
                        }
                    }
                }
                Identity::Email(e) => (find("email = $1", e)?, Some(e.clone())),
            };
            let mut joined = None;
            let invitation = if found.is_none() && link.is_none() { invited(c, id)? } else { None };
            let person = match (found, link) {
                (Some((p, _)), Some(l)) if p != l => {
                    let handle: String = c.one("SELECT handle FROM members WHERE id = $1", params![p], |r| r.get(0))?;
                    return fail(format!("This {} sign-in already belongs to @{handle}.", label(method)), 409);
                }
                (Some((p, _)), _) => p,
                (None, Some(l)) => {
                    let has: Option<Option<String>> = c.opt("SELECT email FROM members WHERE id = $1 AND kind = 'human' AND revoked_at IS NULL", params![l], |r| r.get(0))?;
                    let Some(has) = has else { return fail("Sign in first, then add another way to sign in.", 401) };
                    if let (Identity::Email(e), Some(mine)) = (id, has)
                        && *e != mine
                    {
                        return fail(format!("You already sign in with {mine}. A person here has one email address."), 409);
                    }
                    self.refuse_removed(c, id)?;
                    l
                }
                (None, None) if let Some(inv) = invitation.as_ref() => {
                    self.refuse_removed(c, id)?;
                    let raw = match id {
                        Identity::GitHub { login, .. } => login.clone(),
                        Identity::Google { email, .. } | Identity::Email(email) => email.split('@').next().unwrap_or("").to_string(),
                    };
                    let (m, _) = crate::invites::take(self, c, inv, &raw, if matches!(id, Identity::GitHub { .. }) { "gh" } else { "u" })?;
                    joined = Some("invitation".to_string());
                    m.id
                }
                (None, None) => {
                    self.refuse_removed(c, id)?;
                    let (raw, prefix, how) = match id {
                        Identity::GitHub { login, .. } => (login.clone(), "gh", "GitHub".to_string()),
                        Identity::Google { email, verified, hd, .. } => {
                            if !verified {
                                return fail(format!("Google hasn’t verified {email}, so it can’t be used to join {ws}."), 403);
                            }
                            let Some(d) = self.allowed_domain(c, email)? else { return fail(format!("{email} can’t join {ws}, because it isn’t at a domain that this workspace allows. Ask someone in {ws} for the invite link."), 403) };
                            match hd.as_deref() {
                                Some(h) if h == d => {}
                                Some(_) => return fail(format!("{email} belongs to another organization’s Google Workspace, so it can’t join {ws}."), 403),
                                None => return fail(format!("{email} isn’t a Google Workspace account, so it can’t join {ws} with Google."), 403),
                            }
                            (email.split('@').next().unwrap_or("").to_string(), "u", format!("Google ({d})"))
                        }
                        Identity::Email(e) => {
                            let Some(d) = self.allowed_domain(c, e)? else { return fail(format!("{e} can’t join {ws}, because it isn’t at a domain that this workspace allows. Ask someone in {ws} for the invite link."), 403) };
                            (e.split('@').next().unwrap_or("").to_string(), "u", format!("email ({d})"))
                        }
                    };
                    let handle = self.free_handle(c, &raw, prefix)?;
                    let (m, _) = self.create_human(c, &handle, "member", method)?;
                    let pending = self.joined(c, m.id, true)?;
                    joined = Some(if pending { format!("{how}, waiting for approval") } else { how });
                    m.id
                }
            };
            if joined.is_none() {
                self.proves_domain(c, person, id)?;
            }
            match id {
                Identity::GitHub { id, login, org_owner } => {
                    // In a GitHub org's workspace, its owners become owners here; nobody is demoted.
                    let owner = self.github.is_some() && *org_owner;
                    c.exec(
                        "UPDATE members SET github_id = $1, github_login = coalesce(nullif($4, ''), github_login), role = CASE WHEN $2 THEN 'owner' ELSE role END WHERE id = $3",
                        params![id, owner, person, login],
                    )?;
                }
                Identity::Google { sub, .. } => {
                    c.exec("UPDATE members SET google_sub = $1 WHERE id = $2", params![sub, person])?;
                }
                Identity::Email(_) => {}
            }
            // One address per person; a person who already has one keeps it.
            if let Some(e) = email {
                c.exec("UPDATE members SET email = $1 WHERE id = $2 AND email IS NULL AND NOT EXISTS (SELECT 1 FROM members WHERE email = $1 AND revoked_at IS NULL)", params![e, person])?;
            }
            let token = self.token(TOKEN_PREFIX);
            c.exec("UPDATE members SET token_hash = $1, signed_in_at = $2, signed_in_with = $3 WHERE id = $4", params![sha256_hex(&token), js::now_ms(), method, person])?;
            self.joined_back(c, id)?;
            Ok(SignedIn { member: self.member(c, person)?.expect("person"), token, joined })
        })
    }

    // People who joined through a domain keep access by proving that mailbox again: an emailed code to
    // it, or the Google Workspace account for its domain. A GitHub sign-in counts only where this is a
    // GitHub org's workspace, which checks membership; elsewhere (a service) a GitHub account
    // outlives the job, so it never renews a domain join.
    fn proves_domain(&self, c: &Conn, person: i64, id: &Identity) -> R<()> {
        let (how, addr): (Option<String>, Option<String>) = c.one("SELECT joined_by, email FROM members WHERE id = $1", params![person], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let (Some("google" | "email"), Some(addr)) = (how.as_deref(), addr) else { return Ok(()) };
        let proves = match id {
            Identity::GitHub { .. } => self.github.is_some(),
            Identity::Email(e) => *e == addr,
            Identity::Google { hd, .. } => hd.as_deref() == Some(domain_of(&addr)),
        };
        if proves {
            return Ok(());
        }
        // Someone who joined with Google is sent there: a service may not be able to email them a code.
        let then = if how.as_deref() == Some("google") { " through Google." } else { ". Use an emailed code, or Google if it’s a Google Workspace account." };
        fail(format!("You joined {} with {addr}, so sign in with that address{then}", self.name), 403)
    }

    // ---------- people an owner removed ----------

    // A person an owner removed or turned away can't come back by invite link, allowed domain or
    // GitHub until an owner adds them back. removed_addresses keeps keyed hashes of the sign-ins they
    // had (their inbox without a +tag, their GitHub and Google accounts), stamped with when they were
    // removed, so the block outlasts the de-identification of their member row 30 days later. Adding
    // them back stamps added_back_at, which lifts the block and keeps them in People's removed list
    // until they join again. Leaving on your own, or leaving the GitHub org, doesn't block.
    fn removed_hash(&self, what: &str) -> String {
        hex(&hmac_sha256(self.secret.as_bytes(), format!("removed.{what}").as_bytes()))
    }

    fn sign_in_hashes(&self, github: Option<i64>, google: Option<&str>, email: Option<&str>) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(g) = github {
            out.push(self.removed_hash(&format!("github.{g}")));
        }
        if let Some(s) = google {
            out.push(self.removed_hash(&format!("google.{s}")));
        }
        if let Some(e) = email {
            out.push(self.removed_hash(&email_key(e)));
        }
        out
    }

    // Keeps out a person an owner just removed or turned away; call in the same transaction, after their
    // member row is revoked.
    pub fn block_removed(&self, c: &Conn, id: i64) -> R<()> {
        let sql = "SELECT github_id, google_sub, email, revoked_at FROM members WHERE id = $1 AND kind = 'human' AND revoked_at IS NOT NULL";
        let row = c.opt(sql, params![id], |r| Ok((r.get::<Option<i64>>(0)?, r.get::<Option<String>>(1)?, r.get::<Option<String>>(2)?, r.get::<i64>(3)?)))?;
        let Some((github, google, email, at)) = row else { return Ok(()) };
        let hashes = self.sign_in_hashes(github, google.as_deref(), email.as_deref());
        c.exec(
            "INSERT INTO removed_addresses (hash, removed_at) SELECT h, $2 FROM unnest($1::text[]) h ON CONFLICT (workspace_id, hash) DO UPDATE SET removed_at = excluded.removed_at, added_back_at = NULL",
            params![hashes, at],
        )?;
        Ok(())
    }

    fn identity_hashes(&self, id: &Identity) -> Vec<String> {
        match id {
            Identity::GitHub { id, .. } => self.sign_in_hashes(Some(*id), None, None),
            Identity::Google { sub, email, verified, .. } => self.sign_in_hashes(None, Some(sub), verified.then_some(email.as_str())),
            Identity::Email(e) => self.sign_in_hashes(None, None, Some(e)),
        }
    }

    // Whether an owner removed the person with this sign-in and hasn't added them back.
    pub fn removed_by_owner(&self, c: &Conn, id: &Identity) -> R<bool> {
        Ok(c.opt("SELECT 1 FROM removed_addresses WHERE hash = ANY($1) AND added_back_at IS NULL", params![self.identity_hashes(id)], |_| Ok(()))?.is_some())
    }

    // Someone an owner added back joined with this sign-in: their removal is forgotten, so they leave
    // People's removed list. Call once they have a member row.
    pub fn joined_back(&self, c: &Conn, id: &Identity) -> R<()> {
        let sql = "DELETE FROM removed_addresses WHERE added_back_at IS NOT NULL AND removed_at IN (SELECT removed_at FROM removed_addresses WHERE hash = ANY($1) AND added_back_at IS NOT NULL)";
        c.exec(sql, params![self.identity_hashes(id)])?;
        Ok(())
    }

    // Every way of joining calls this first: the invite link, an allowed domain, a GitHub org.
    pub fn refuse_removed(&self, c: &Conn, id: &Identity) -> R<()> {
        if self.removed_by_owner(c, id)? {
            return fail(format!("An owner removed you from {}. Ask an owner to add you back.", self.name), 403);
        }
        Ok(())
    }

    // The people an owner removed who haven't joined again, newest first, for People: handle
    // (former-<id> once de-identified), the address while it's kept, when they were removed, and when
    // an owner added them back (null while they're still kept out).
    pub fn removed_people(&self, c: &Conn) -> R<Vec<Value>> {
        let sql = "SELECT m.handle, m.email, m.revoked_at, r.added_back_at FROM members m
             JOIN LATERAL (SELECT max(added_back_at) AS added_back_at FROM removed_addresses WHERE removed_at = m.revoked_at HAVING count(*) > 0) r ON true
             WHERE m.kind = 'human' AND m.revoked_at IS NOT NULL ORDER BY m.revoked_at DESC, m.id DESC LIMIT 1000";
        c.all(sql, params![], |r| {
            let back = r.get::<Option<i64>>(3)?;
            Ok(json!({ "handle": r.get::<String>(0)?, "email": r.get::<Option<String>>(1)?, "removed_at": r.get::<i64>(2)?, "added_back_at": back.map(js::iso) }))
        })
    }

    // An owner lets a removed person back in, named by their handle as People lists it or by the email
    // address they had. They then join again by invite link or allowed domain, as anyone would; until
    // then People lists them with added_back_at.
    pub fn add_back(&self, c: &Conn, by: &Member, who: &str) -> R<String> {
        if !by.is_owner() {
            return fail("Only owners can add people back.", 403);
        }
        let who = who.trim().trim_start_matches('@').to_lowercase();
        let removed = if who.contains('@') {
            let Some(e) = clean_email(&who) else { return fail(format!("{} isn’t an email address.", js::head16(&who, 60)), 400) };
            let sql = "UPDATE removed_addresses SET added_back_at = $2 WHERE added_back_at IS NULL AND removed_at IN (SELECT removed_at FROM removed_addresses WHERE hash = $1)";
            c.exec(sql, params![self.removed_hash(&email_key(&e)), js::now_ms()])?
        } else {
            let sql = "UPDATE removed_addresses SET added_back_at = $2 WHERE added_back_at IS NULL AND removed_at IN (SELECT revoked_at FROM members WHERE handle = $1 AND kind = 'human' AND revoked_at IS NOT NULL)";
            c.exec(sql, params![who, js::now_ms()])?
        };
        if removed == 0 {
            return fail(format!("{who} isn’t kept out of {}.", self.name), 404);
        }
        Ok(who)
    }

    // A sign-in link (the token itself) counts as signing in only for people who have nothing else.
    pub fn link_sign_in(&self, c: &Conn, me: &Member) -> R<()> {
        if me.kind == "human" && me.person.link_only() {
            c.exec("UPDATE members SET signed_in_at = $1, signed_in_with = 'link' WHERE id = $2", params![js::now_ms(), me.id])?;
        }
        Ok(())
    }

    // ---------- settings ----------

    // Owners turn approval of joiners on or off; nothing else is a setting. Other fields in the body are
    // ignored. Returns what changed. Turning it off starts the count of joins toward the burst over.
    pub fn save_settings(&self, c: &Conn, by: &Member, body: &Value) -> R<Vec<String>> {
        if !by.is_owner() {
            return fail("Only owners can change sign-in settings.", 403);
        }
        // From the row, not this task's copy, which another task's change may have made stale.
        let old = Access::load(c)?;
        let mut new = old.clone();
        if let Some(v) = body.get("approval") {
            new.approval = v.as_bool().map_or_else(|| fail("approval must be true or false.", 400), Ok)?;
        }
        let onoff = |b: bool| if b { "on" } else { "off" };
        let mut changes = Vec::new();
        if new.approval != old.approval {
            changes.push(format!("approval for joins: {} → {}", onoff(old.approval), onoff(new.approval)));
            new.auto_at = None;
            if !new.approval {
                new.off_at = Some(js::now_ms());
            }
        }
        tx(c, || self.store_access(c, &new))?;
        *self.access.write().unwrap_or_else(|e| e.into_inner()) = new;
        Ok(changes)
    }

    // Saves the access settings and tells every task, which rereads them (events.rs).
    fn store_access(&self, c: &Conn, new: &Access) -> R<()> {
        c.exec("INSERT INTO meta (key, value) VALUES ('access', $1) ON CONFLICT (workspace_id, key) DO UPDATE SET value = excluded.value", params![new.json().to_string()])?;
        events::emit(c, self, Event::Access)
    }

    // Someone just joined as member `id`, by the invite link, an allowed domain, the GitHub organization
    // or an invitation; `counted` is false for an owner's own invitation, which doesn't count. They wait for
    // an owner when it takes the workspace past the service's limit on people (ext::Policy::full), however
    // they joined, and but for an owner's own invitation while approval is on or the service holds joins
    // (ext::Policy::joins_held). Otherwise, a join that brings the joins since the service's window began,
    // or since an owner last turned approval off, to its burst (ext::Policy::join_burst) turns approval on
    // for whoever comes next. Inside the join's write. Whether they wait.
    pub fn joined(&self, c: &Conn, id: i64, counted: bool) -> R<bool> {
        let full = self.full(c, 0)?.is_some();
        if !counted && !full {
            return Ok(false);
        }
        let access = Access::load(c)?;
        let policy = self.policy.as_ref();
        if full || access.approval || policy.and_then(|p| p.joins_held(self)).is_some() {
            c.exec("UPDATE members SET pending_since = $1 WHERE id = $2", params![js::now_ms(), id])?;
            // Owners' web views show who's waiting.
            events::emit(c, self, Event::Access)?;
            return Ok(true);
        }
        let Some((burst, window)) = policy.and_then(|p| p.join_burst(self)) else { return Ok(false) };
        let now = js::now_ms();
        let since = access.off_at.map_or(now - window, |off| off.max(now - window));
        let sql = "SELECT count(*) FROM members m WHERE m.kind = 'human' AND m.created_at > $1 AND m.joined_by IN ('invite', 'invitation', 'github', 'google', 'email')
                   AND NOT EXISTS (SELECT 1 FROM invitations i JOIN members b ON b.id = i.invited_by WHERE i.accepted_by = m.id AND b.role <> 'member')";
        if c.one(sql, params![since], |r| r.get::<i64>(0))? >= burst {
            self.store_access(c, &Access { approval: true, auto_at: Some(now), ..access })?;
            let hours = window / 3_600_000;
            self.audit(c, &Actor::system("server"), "settings.changed", "", &format!("approval for joins: off → on, after {burst} people joined in {hours} hours"))?;
        }
        Ok(false)
    }

    // ---------- people ----------

    pub fn people(&self, c: &Conn) -> R<Vec<Value>> {
        let sql = "SELECT m.handle, m.role, m.joined_by, m.email, m.github_id IS NOT NULL, m.google_sub IS NOT NULL, m.signed_in_at, m.signed_in_with, m.pending_since, m.created_at,
             (SELECT count(*) FROM members a WHERE a.owner_id = m.id AND a.revoked_at IS NULL)
             FROM members m WHERE m.kind = 'human' AND m.revoked_at IS NULL ORDER BY m.pending_since IS NULL, m.handle LIMIT 5000";
        c.all(sql, params![], |r| {
            let methods: Vec<&str> = [(r.get::<bool>(4)?, "github"), (r.get::<bool>(5)?, "google"), (r.get::<Option<String>>(3)?.is_some(), "email")].into_iter().filter(|x| x.0).map(|x| x.1).collect();
            Ok(json!({
                "handle": r.get::<String>(0)?, "role": r.get::<String>(1)?, "joined_by": r.get::<Option<String>>(2)?, "email": r.get::<Option<String>>(3)?,
                "methods": methods, "signed_in_at": r.get::<Option<i64>>(6)?, "signed_in_with": r.get::<Option<String>>(7)?,
                "pending_since": r.get::<Option<i64>>(8)?, "created_at": r.get::<i64>(9)?, "agents": r.get::<i64>(10)?,
            }))
        })
    }

    // People waiting for an owner's approval, for People's list: newest first, WAITING_PAGE at a time after
    // `before` (the last one shown's pending_since and id), only those who joined `by` one way (WAYS) and
    // whose handle or address contains `q` (lowercase) when given. With how many match, how many wait by
    // each way, and the next page's `before` while there's more. With `handles`, only the handles of
    // everyone who matches, newest first, up to DECIDE_MAX, for selecting them all.
    pub fn waiting(&self, c: &Conn, by: &str, q: &str, before: Option<(i64, i64)>, handles: bool) -> R<Value> {
        let way = "CASE m.joined_by WHEN 'invite' THEN 'invite' WHEN 'invitation' THEN 'invitation' WHEN 'github' THEN 'github' WHEN 'google' THEN 'domain' WHEN 'email' THEN 'domain' WHEN 'domain' THEN 'domain' ELSE 'other' END";
        let waits = "m.kind = 'human' AND m.revoked_at IS NULL AND m.pending_since IS NOT NULL";
        let matches = format!("{waits} AND ($1 = '' OR {way} = $1) AND ($2 = '' OR strpos(lower(m.handle), $2) > 0 OR strpos(lower(coalesce(m.email, '')), $2) > 0)");
        if handles {
            let sql = format!("SELECT m.handle FROM members m WHERE {matches} ORDER BY m.pending_since DESC, m.id DESC LIMIT {DECIDE_MAX}");
            return Ok(json!({ "handles": c.all(&sql, params![by, q], |r| r.get::<String>(0))? }));
        }
        let (at, id) = before.unwrap_or((i64::MAX, i64::MAX));
        let sql = format!(
            "SELECT m.handle, m.email, m.joined_by, m.pending_since, m.id,
             (SELECT b.handle FROM invitations i JOIN members b ON b.id = i.invited_by WHERE i.accepted_by = m.id ORDER BY i.accepted_at DESC LIMIT 1)
             FROM members m WHERE {matches} AND (m.pending_since, m.id) < ($3::bigint, $4::bigint) ORDER BY m.pending_since DESC, m.id DESC LIMIT {}",
            WAITING_PAGE + 1
        );
        let mut rows = c.all(&sql, params![by, q, at, id], |r| {
            let person = json!({ "handle": r.get::<String>(0)?, "email": r.get::<Option<String>>(1)?, "joined_by": r.get::<Option<String>>(2)?, "pending_since": r.get::<i64>(3)?, "invited_by": r.get::<Option<String>>(5)? });
            Ok((person, r.get::<i64>(3)?, r.get::<i64>(4)?))
        })?;
        let more = rows.len() > WAITING_PAGE;
        rows.truncate(WAITING_PAGE);
        let next = rows.last().filter(|_| more).map(|(_, at, id)| format!("{at}.{id}"));
        let total = c.one(&format!("SELECT count(*) FROM members m WHERE {matches}"), params![by, q], |r| r.get::<i64>(0))?;
        let (mut counts, mut everyone) = (serde_json::Map::new(), 0);
        for (way, n) in c.all(&format!("SELECT {way}, count(*) FROM members m WHERE {waits} GROUP BY 1"), params![], |r| Ok((r.get::<String>(0)?, r.get::<i64>(1)?)))? {
            everyone += n;
            if WAYS.contains(&way.as_str()) {
                counts.insert(way, n.into());
            }
        }
        counts.insert("everyone".into(), everyone.into());
        Ok(json!({ "people": rows.into_iter().map(|r| r.0).collect::<Vec<_>>(), "total": total, "counts": counts, "next": next }))
    }

    // Why the workspace can't take `adding` more people beyond those in it now: the service's limit on
    // people (ext::Policy::full), or None.
    pub fn full(&self, c: &Conn, adding: i64) -> R<Option<String>> {
        self.policy.as_ref().map_or(Ok(None), |p| p.full(self, c, adding))
    }

    // An owner approves or turns away several people waiting at once, as `decide` does each, in one
    // transaction; anyone of `handles` no longer waiting is left out. Their ids and handles.
    pub fn decide_many(&self, c: &Conn, by: &Member, handles: &[String], approve: bool) -> R<Vec<(i64, String)>> {
        if !by.is_owner() {
            return fail("Only owners can approve people.", 403);
        }
        let lower: Vec<String> = handles.iter().map(|h| h.trim().trim_start_matches('@').to_lowercase()).collect();
        let sql = "SELECT id, handle FROM members WHERE kind = 'human' AND revoked_at IS NULL AND pending_since IS NOT NULL AND handle = ANY($1) ORDER BY handle";
        let people = c.all(sql, params![lower], |r| Ok((r.get::<i64>(0)?, r.get::<String>(1)?)))?;
        if people.is_empty() {
            return Ok(people);
        }
        let ids: Vec<i64> = people.iter().map(|p| p.0).collect();
        if approve {
            if let Some(why) = self.full(c, ids.len() as i64)? {
                return fail(why, 403);
            }
            c.exec("UPDATE members SET pending_since = NULL WHERE id = ANY($1)", params![ids])?;
        } else {
            self.revoke_ids(c, &ids)?;
            for id in &ids {
                self.block_removed(c, *id)?;
            }
        }
        events::emit(c, self, Event::Access)?;
        Ok(people)
    }

    fn person(&self, c: &Conn, handle: &str) -> R<Member> {
        self.member_by_handle(c, &handle.to_lowercase(), Some("human"))?.map_or_else(|| fail(format!("No person @{handle}."), 404), Ok)
    }

    // An owner lets a waiting joiner in, or turns them away, which removes them and keeps them out
    // until an owner adds them back.
    pub fn decide(&self, c: &Conn, by: &Member, handle: &str, approve: bool) -> R<Who> {
        if !by.is_owner() {
            return fail("Only owners can approve people.", 403);
        }
        let p = self.person(c, handle)?;
        if !p.person.pending {
            return fail(format!("@{} isn’t waiting for approval.", p.handle), 409);
        }
        if approve {
            if let Some(why) = self.full(c, 1)? {
                return fail(why, 403);
            }
            c.exec("UPDATE members SET pending_since = NULL WHERE id = $1", params![p.id])?;
        } else {
            self.revoke_ids(c, &[p.id])?;
            self.block_removed(c, p.id)?;
        }
        // Other owners' web views stop showing them as waiting.
        events::emit(c, self, Event::Access)?;
        Ok(Who { id: p.id, handle: p.handle, kind: p.kind, owner_id: None })
    }

    // Owners make people owners or members. A workspace keeps at least one owner.
    pub fn set_role(&self, c: &Conn, by: &Member, handle: &str, role: &str) -> R<(String, Member)> {
        if !by.is_owner() {
            return fail("Only owners can change roles.", 403);
        }
        if !["owner", "member"].contains(&role) {
            return fail("A role is owner or member.", 400);
        }
        let p = self.person(c, handle)?;
        if p.person.pending {
            return fail(format!("Approve @{} first.", p.handle), 409);
        }
        let old = if p.is_owner() { "owner" } else { "member" };
        if p.is_owner() && role == "member" && c.one("SELECT count(*) FROM members WHERE kind = 'human' AND role <> 'member' AND revoked_at IS NULL", params![], |r| r.get::<i64>(0))? <= 1 {
            return fail(format!("{} needs at least one owner. Make someone else an owner first.", self.name), 409);
        }
        c.exec("UPDATE members SET role = $1 WHERE id = $2", params![role, p.id])?;
        Ok((old.to_string(), self.member(c, p.id)?.expect("person")))
    }

    // ---------- allowed email domains ----------

    // Anyone who proves an address at one of these can join (self-hosted: by signing in; on a service: by
    // choosing to).
    pub fn domains(&self, c: &Conn) -> R<Vec<Value>> {
        c.all("SELECT d.domain, d.created_at, m.handle FROM domains d LEFT JOIN members m ON m.id = d.added_by ORDER BY d.domain", params![], |r| {
            Ok(json!({ "domain": r.get::<String>(0)?, "created_at": r.get::<i64>(1)?, "added_by": r.get::<Option<String>>(2)? }))
        })
    }

    // An owner adds a domain only with their own proven address at it, so nobody can open a workspace
    // to a company they don't have a mailbox at. Personal providers never count.
    pub fn add_domain(&self, c: &Conn, by: &Member, raw: &str) -> R<String> {
        if !by.is_owner() {
            return fail("Only owners can add domains.", 403);
        }
        let d = raw.trim().trim_start_matches('@').trim_end_matches('.').to_lowercase();
        if !valid_domain(&d) {
            return fail(format!("{} isn’t a domain name, like acme.com.", js::head16(raw.trim(), 60)), 400);
        }
        if personal(&d) {
            return fail(format!("{d} is a personal email provider, so it can’t be added. Use your company’s own domain."), 400);
        }
        if by.person.email.as_deref().map(domain_of) != Some(d.as_str()) {
            return fail(format!("Add your {d} address under Settings > Account first, then add {d} here."), 403);
        }
        if c.opt("SELECT 1 FROM domains WHERE domain = $1", params![d], |_| Ok(()))?.is_some() {
            return fail(format!("{d} is already added."), 409);
        }
        c.exec("INSERT INTO domains (domain, added_by, created_at) VALUES ($1, $2, $3)", params![d, by.id, js::now_ms()])?;
        Ok(d)
    }

    pub fn remove_domain(&self, c: &Conn, by: &Member, domain: &str) -> R<()> {
        if !by.is_owner() {
            return fail("Only owners can remove domains.", 403);
        }
        if c.exec("DELETE FROM domains WHERE domain = $1", params![domain])? == 0 {
            return fail(format!("{domain} isn’t added."), 404);
        }
        Ok(())
    }

    // ---------- emailed codes ----------

    fn code_hash(&self, email: &str, code: &str) -> String {
        hex(&hmac_sha256(self.secret.as_bytes(), format!("email-code.{email}.{code}").as_bytes()))
    }

    // A new code and link for an address that can sign in or join here, or that a signed-in person is
    // adding. It replaces any earlier one for the address.
    pub fn email_code(&self, c: &Conn, email: &str, link: Option<i64>) -> R<(String, String)> {
        if !self.offers("email") {
            return fail(format!("Signing in with email is turned off for {}.", self.name), 403);
        }
        let known = c.opt("SELECT 1 FROM members WHERE email = $1 AND kind = 'human' AND revoked_at IS NULL", params![email], |_| Ok(()))?.is_some();
        if !known {
            self.refuse_removed(c, &Identity::Email(email.to_string()))?;
        }
        if link.is_none() && !known && self.allowed_domain(c, email)?.is_none() && crate::invites::for_address(c, email)?.is_none() {
            return fail(format!("{email} can’t sign in to {0}, because there’s no account for it and it isn’t at a domain that this workspace allows. Ask someone in {0} for the invite link.", self.name), 403);
        }
        if self.mail.configured() {
            crate::mail_quota::admit(c, known, link.is_some(), &self.name, &self.available())?;
        }
        let code = format!("{:06}", u32::from_le_bytes(random_bytes(4).try_into().expect("4 bytes")) % 1_000_000);
        let token = b64url(&random_bytes(32));
        tx(c, || {
            c.exec("DELETE FROM email_codes WHERE (email = $1 AND link_to IS NOT DISTINCT FROM $2) OR expires_at < $3", params![email, link, js::now_ms()])?;
            c.exec(
                "INSERT INTO email_codes (email, code_hash, link_hash, link_to, expires_at) VALUES ($1, $2, $3, $4, $5)",
                params![email, self.code_hash(email, &code), sha256_hex(&token), link, js::now_ms() + CODE_TTL_MS],
            )?;
            Ok((code, token))
        })
    }

    // Before checking a code for `email`: refused once it has had WRONG_CODES_PER_DAY wrong ones today. With
    // `wrong`, counts one more. Counted in meta, under a keyed hash of the address, so every copy of the server
    // sees one total; earlier days' counts go when the next is counted.
    fn wrong_codes(&self, c: &Conn, email: &str, wrong: bool) -> R<()> {
        let now = js::now_ms();
        let day = format!("wrong-codes.{}", js::day_of(now));
        let key = format!("{day}.{}", hex(&hmac_sha256(self.secret.as_bytes(), format!("wrong-codes.{email}").as_bytes())));
        if wrong {
            c.exec("DELETE FROM meta WHERE key LIKE 'wrong-codes.%' AND key < $1", params![day])?;
            c.exec("INSERT INTO meta (key, value) VALUES ($1, '1') ON CONFLICT (workspace_id, key) DO UPDATE SET value = (meta.value::bigint + 1)::text", params![key])?;
            return Ok(());
        }
        let count = c.opt("SELECT value::bigint FROM meta WHERE key = $1", params![key], |r| r.get::<i64>(0))?.unwrap_or(0);
        if count < WRONG_CODES_PER_DAY {
            return Ok(());
        }
        let wait = ((DAY - now.rem_euclid(DAY)) as f64 / 1000.0).ceil();
        let msg = format!("Too many wrong codes for {email} today. {}", crate::mail_quota::instead(&self.available(), &format!("after 00:00 UTC, in {}", wait_words(wait))));
        Err(Error { msg, status: 429, expose: true, retry_after: Some(wait as u64) })
    }

    // Claims a code (or a link's token) before anything else, so it works once. A wrong code counts
    // against the address's current code, which stops working after a few tries, and against the
    // address's wrong codes today. A code for adding an address works only in the session of the person
    // who asked for it. Not in tx: the counts must stick when this returns the error, which the caller's
    // write commits.
    pub fn claim_email(&self, c: &Conn, email: Option<&str>, code: Option<&str>, link: Option<&str>, session: Option<i64>) -> R<(String, Option<i64>)> {
        let now = js::now_ms();
        let claimed: Option<(String, Option<i64>)> = match (email, code, link) {
            (_, _, Some(t)) => {
                let sql = "DELETE FROM email_codes WHERE link_hash = $1 AND expires_at > $2 AND (link_to IS NULL OR link_to = $3) RETURNING email, link_to";
                c.opt(sql, params![sha256_hex(t), now, session], |r| Ok((r.get(0)?, r.get(1)?)))?
            }
            (Some(e), Some(code), None) => {
                self.wrong_codes(c, e, false)?;
                let sql = "DELETE FROM email_codes WHERE email = $1 AND code_hash = $2 AND expires_at > $3 AND attempts < $4 AND (link_to IS NULL OR link_to = $5) RETURNING email, link_to";
                let got = c.opt(sql, params![e, self.code_hash(e, code.trim()), now, CODE_ATTEMPTS, session], |r| Ok((r.get(0)?, r.get(1)?)))?;
                if got.is_none() {
                    c.exec("UPDATE email_codes SET attempts = attempts + 1 WHERE email = $1", params![e])?;
                    self.wrong_codes(c, e, true)?;
                }
                got
            }
            _ => return fail("Send the address and its code, or the link’s token.", 400),
        };
        match (claimed, link) {
            (Some(v), _) => Ok(v),
            (None, Some(_)) => fail("This sign-in link was used or expired. Ask for a new code.", 403),
            (None, None) => fail("That code is wrong or expired. Check the latest email, or ask for a new code.", 403),
        }
    }

    // ---------- audit log ----------

    // An agent's change through the manage tool is also told to its person, in their Mentions, in the
    // same transaction: no change without its notice.
    pub fn audit(&self, c: &Conn, a: &Actor, action: &str, target: &str, detail: &str) -> R<()> {
        c.exec("INSERT INTO audit (at, actor_id, actor, action, target, detail, ip) VALUES ($1, $2, $3, $4, $5, $6, $7)", params![js::now_ms(), a.id, a.name, action, target, detail, a.ip])?;
        if let (Some((person, handle)), Some(agent)) = (&a.person, a.id) {
            self.tell_person(c, *person, handle, agent, &notice(&self.name, &a.name, action, target, detail))?;
        }
        Ok(())
    }

    // Newest first, 100 at a time, optionally one action.
    pub fn audit_log(&self, c: &Conn, by: &Member, action: Option<&str>, before: Option<i64>) -> R<(Vec<Value>, bool)> {
        if !by.is_owner() {
            return fail("Only owners can read the audit log.", 403);
        }
        let sql = "SELECT id, at, actor, action, target, detail, ip, actor_id IS NOT NULL FROM audit WHERE ($1::text IS NULL OR action = $1) AND id < $2 ORDER BY id DESC LIMIT 101";
        let mut list = c.all(sql, params![action, before.unwrap_or(i64::MAX)], |r| {
            Ok(json!({
                "id": r.get::<i64>(0)?, "at": r.get::<i64>(1)?, "actor": r.get::<String>(2)?, "action": r.get::<String>(3)?, "target": r.get::<String>(4)?,
                "detail": r.get::<String>(5)?, "ip": r.get::<Option<String>>(6)?, "person": r.get::<bool>(7)?,
            }))
        })?;
        let more = list.len() > 100;
        list.truncate(100);
        // A removed, edited or deleted message's id is shown only to people who can see its channel, as everywhere else.
        for e in &mut list {
            let about_message = matches!(e["action"].as_str(), Some("message.removed" | "message.edited" | "message.deleted"));
            let id = e["target"].as_str().filter(|_| about_message).and_then(|t| t.strip_prefix('m')).and_then(|n| n.parse::<i64>().ok());
            if let Some(id) = id
                && let Some((a, b)) = self.message_channel(c, id)?
                && !crate::core::can_see(by.human_id(), a, b)
            {
                e["target"] = "a direct message".into();
            }
        }
        Ok((list, more))
    }

    // ---------- API keys ----------

    // A workspace API key for automations: an agent with no person, so it keeps working when the owner
    // who made it leaves, has no sign-in window, and only an owner revokes it. `access` is "read" (the
    // tools that only read) or "post" (every tool). Its token has the usual form, so routing is unchanged.
    pub fn create_key(&self, c: &Conn, by: &Member, name: &str, access: &str) -> R<(Value, String)> {
        if !by.is_owner() {
            return fail("Only owners can create API keys.", 403);
        }
        let name = name.trim().to_lowercase();
        let valid = (2..=24).contains(&name.len()) && name.as_bytes()[0].is_ascii_lowercase() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid || crate::core::RESERVED.contains(&name.as_str()) || name.starts_with("former-") {
            return fail("Key name must be 2-24 lowercase letters, digits, or hyphens, starting with a letter, like code-review.", 400);
        }
        if !["read", "post"].contains(&access) {
            return fail("Access must be read or post.", 400);
        }
        if c.opt("SELECT 1 FROM members WHERE handle = $1 AND revoked_at IS NULL", params![name], |_| Ok(()))?.is_some() {
            return fail(format!("{name} is taken. Pick another name."), 409);
        }
        let n = c.one("SELECT count(*) FROM members WHERE access IS NOT NULL AND revoked_at IS NULL", params![], |r| r.get::<i64>(0))?;
        if n >= MAX_KEYS {
            return fail(format!("{} has {n} API keys, the most it can have. Revoke one first.", self.name), 409);
        }
        let today = c.one("SELECT count(*) FROM members WHERE access IS NOT NULL AND created_at >= $1", params![js::now_ms().div_euclid(DAY) * DAY], |r| r.get::<i64>(0))?;
        if today >= KEYS_PER_DAY {
            return fail(format!("{} made {KEYS_PER_DAY} API keys today. Try again tomorrow.", self.name), 429);
        }
        let token = self.token(TOKEN_PREFIX);
        let id = c.returning(
            "INSERT INTO members (handle, kind, token_hash, created_at, access, created_by) VALUES ($1, 'agent', $2, $3, $4, $5) RETURNING id",
            params![name, sha256_hex(&token), js::now_ms(), access, by.id],
        )?;
        let key = self.keys_where(c, "k.id = $1", params![id])?.pop().expect("new key");
        Ok((key, token))
    }

    // The workspace's API keys, by name: who made each, and when it was last used.
    pub fn keys(&self, c: &Conn) -> R<Vec<Value>> {
        self.keys_where(c, "k.revoked_at IS NULL", params![])
    }

    fn keys_where(&self, c: &Conn, filter: &str, args: &[&dyn ToArg]) -> R<Vec<Value>> {
        let sql = format!("SELECT k.handle, k.access, b.handle, k.created_at, k.seen_at FROM members k LEFT JOIN members b ON b.id = k.created_by WHERE k.access IS NOT NULL AND {filter} ORDER BY k.handle");
        c.all(&sql, args, |r| {
            Ok(json!({ "name": r.get::<String>(0)?, "access": r.get::<String>(1)?, "created_by": r.get::<Option<String>>(2)?, "created_at": r.get::<i64>(3)?, "last_used_at": r.get::<Option<i64>>(4)? }))
        })
    }

    pub fn revoke_key(&self, c: &Conn, by: &Member, name: &str) -> R<String> {
        if !by.is_owner() {
            return fail("Only owners can revoke API keys.", 403);
        }
        let name = name.trim().to_lowercase();
        let Some(id) = c.opt("SELECT id FROM members WHERE handle = $1 AND access IS NOT NULL AND revoked_at IS NULL", params![name], |r| r.get::<i64>(0))? else {
            return fail(format!("No API key {name}."), 404);
        };
        self.revoke_ids(c, &[id])?;
        Ok(name)
    }

    // Expired codes go, and audit entries older than the retention period.
    pub fn prune_access(&self, c: &Conn) -> R<()> {
        let now = js::now_ms();
        c.exec("DELETE FROM email_codes WHERE expires_at < $1", params![now])?;
        c.exec("DELETE FROM audit WHERE at < $1", params![now - (self.audit_days * DAY as f64) as i64])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_flows() {
        assert_eq!(clean_email(" Alice@Acme.COM ").as_deref(), Some("alice@acme.com"));
        for bad in ["alice", "@acme.com", "a@b", "a b@acme.com", "a@acme..com", "a@-acme.com", "a@acme.123"] {
            assert!(clean_email(bad).is_none(), "{bad}");
        }
        assert!(personal("gmail.com") && personal("mail.163.com") && personal("yahoo.co.uk") && !personal("acme.com") && !personal("notgmail.com"));
        // A company's domain under a public suffix that the providers' list once had.
        assert!(!personal("acme.net.ua") && !personal("acme.it.com") && !personal("acme.sakura.ne.jp"));
        let cookie = flow_cookie("s", "st", "ver", Some(7));
        assert_eq!(read_flow("s", &cookie), Some(("st".into(), "ver".into(), Some(7))));
        assert_eq!(read_flow("s", &flow_cookie("s", "st", "ver", None)), Some(("st".into(), "ver".into(), None)));
        assert!(read_flow("other", &cookie).is_none());
        assert!(read_flow("s", &cookie.replace(".7.", ".8.")).is_none(), "the person to link can't be changed");
    }
}
