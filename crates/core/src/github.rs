// Sign in with GitHub, limited to members of one organization, through a GitHub App the org
// installs. People who leave the org lose access, along with their agents, when GitHub sends
// organization.member_removed and on a periodic sweep of the member list, since GitHub doesn't
// retry failed webhook deliveries.
use crate::access::encode_pairs;
use crate::core::{Workspace, b64url, hmac_sha256, random_bytes, same_bytes, sha256};
use crate::js;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::sync::Mutex;

pub struct GitHubOrg {
    pub org: String,
    client_id: String,
    client_secret: String,
    app_id: String,
    key: aws_lc_rs::signature::RsaKeyPair,
    pub webhook_secret: Option<String>,
    web: String,
    api: String,
    http: reqwest::Client,
    follow: reqwest::Client,
    // The installation token and when it expires (unix ms; 0 when GitHub didn't say, so it's fetched again).
    installation: Mutex<Option<(String, i64)>>,
    // Definite membership answers by GitHub user id, with when they were checked.
    checked: std::sync::Mutex<HashMap<i64, (bool, i64)>>,
}

const CHECK_MS: i64 = 10 * 60_000;

pub type Fallible<T> = Result<T, String>;

struct Call {
    status: u16,
    data: Value,
    link: String,
}

// A PEM private key as DER: PKCS#8 ("PRIVATE KEY", what OpenSSL writes) or PKCS#1 ("RSA PRIVATE KEY", what GitHub hands out).
fn read_key(pem: &str) -> Fallible<aws_lc_rs::signature::RsaKeyPair> {
    use base64::Engine;
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect::<Vec<_>>().concat();
    let der = base64::engine::general_purpose::STANDARD.decode(body.trim()).map_err(|e| format!("The GitHub App private key is not valid PEM: {e}"))?;
    let key = if pem.contains("BEGIN RSA PRIVATE KEY") { aws_lc_rs::signature::RsaKeyPair::from_der(&der) } else { aws_lc_rs::signature::RsaKeyPair::from_pkcs8(&der) };
    key.map_err(|e| format!("The GitHub App private key could not be read: {e}"))
}

impl GitHubOrg {
    pub fn from_env() -> Fallible<Option<GitHubOrg>> {
        let Some(org) = js::env("PRATTLE_GITHUB_ORG") else { return Ok(None) };
        let need = ["PRATTLE_GITHUB_CLIENT_ID", "PRATTLE_GITHUB_CLIENT_SECRET", "PRATTLE_GITHUB_APP_ID", "PRATTLE_GITHUB_PRIVATE_KEY_FILE"];
        let missing: Vec<&str> = need.iter().copied().filter(|k| js::env(k).is_none()).collect();
        if !missing.is_empty() {
            return Err(format!("PRATTLE_GITHUB_ORG is set, so also set {}. See https://github.com/prattle-dev/prattle/blob/main/docs/self-hosting.md#sign-in-with-a-github-org", missing.join(", ")));
        }
        let var = |k: &str| js::env(k).unwrap_or_default();
        let key_file = var("PRATTLE_GITHUB_PRIVATE_KEY_FILE");
        let pem = std::fs::read_to_string(&key_file).map_err(|e| format!("{e}: {key_file}"))?;
        let trim = |s: String| s.strip_suffix('/').map(str::to_string).unwrap_or(s);
        Ok(Some(GitHubOrg {
            org: org.to_lowercase(),
            client_id: var("PRATTLE_GITHUB_CLIENT_ID"),
            client_secret: var("PRATTLE_GITHUB_CLIENT_SECRET"),
            app_id: var("PRATTLE_GITHUB_APP_ID"),
            key: read_key(&pem)?,
            webhook_secret: js::env("PRATTLE_GITHUB_WEBHOOK_SECRET"),
            web: trim(js::env("PRATTLE_GITHUB_WEB_URL").unwrap_or_else(|| "https://github.com".into())),
            api: trim(js::env("PRATTLE_GITHUB_API_URL").unwrap_or_else(|| "https://api.github.com".into())),
            http: crate::access::http_client()?,
            follow: following()?,
            installation: Mutex::new(None),
            checked: std::sync::Mutex::default(),
        }))
    }

    async fn call(&self, path: &str, token: &str, post: bool) -> Fallible<Call> {
        let url = format!("{}{path}", self.api);
        let req = if post { self.http.post(url) } else { self.http.get(url) };
        let res = req.header("accept", "application/vnd.github+json").header("user-agent", "prattle").header("authorization", format!("Bearer {token}")).send().await.map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        let link = res.headers().get("link").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let data = if status == 204 || status == 302 { Value::Null } else { res.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null) };
        Ok(Call { status, data, link })
    }

    // PKCE and state go in a short-lived cookie; the caller checks them on the callback.
    pub fn authorize(&self, redirect_uri: &str) -> (String, String, String) {
        let state = b64url(&random_bytes(16));
        let verifier = b64url(&random_bytes(32));
        let challenge = b64url(&sha256(verifier.as_bytes()));
        let q = encode_pairs(&[("client_id", self.client_id.as_str()), ("redirect_uri", redirect_uri), ("state", &state), ("code_challenge", &challenge), ("code_challenge_method", "S256"), ("allow_signup", "false")]);
        (format!("{}/login/oauth/authorize?{q}", self.web), state, verifier)
    }

    // (id, login, whether they own the org) for an active member of the org, or a reason to show.
    pub async fn sign_in(&self, code: Option<&str>, redirect_uri: &str, verifier: &str) -> Fallible<(i64, String, bool)> {
        let body = json!({ "client_id": self.client_id, "client_secret": self.client_secret, "code": code, "redirect_uri": redirect_uri, "code_verifier": verifier });
        let token = access_token(&self.follow, &self.web, &body).await?;
        let user = self.call("/user", &token, false).await?;
        if user.status != 200 {
            return Err("Could not read your GitHub account.".into());
        }
        let m = self.call(&format!("/user/memberships/orgs/{}", self.org), &token, false).await?;
        let state = m.data.get("state").and_then(Value::as_str);
        if m.status != 200 || state != Some("active") {
            let pending = if state == Some("pending") { ", or accept your pending invitation first" } else { "" };
            return Err(format!("This Prattle workspace is for members of the {} GitHub organization. If you are one, ask an org owner to install the Prattle app{pending}.", self.org));
        }
        let id = user.data.get("id").and_then(Value::as_i64).ok_or("Could not read your GitHub account.")?;
        let login = js::string(user.data.get("login"));
        Ok((id, login, m.data.get("role").and_then(Value::as_str) == Some("admin")))
    }

    fn jwt(&self) -> Fallible<String> {
        let now = js::now_ms() / 1000;
        let part = |v: Value| b64url(v.to_string().as_bytes());
        let unsigned = format!("{}.{}", part(json!({ "alg": "RS256", "typ": "JWT" })), part(json!({ "iat": now - 60, "exp": now + 540, "iss": self.app_id })));
        let mut sig = vec![0u8; self.key.public_modulus_len()];
        self.key.sign(&aws_lc_rs::signature::RSA_PKCS1_SHA256, &aws_lc_rs::rand::SystemRandom::new(), unsigned.as_bytes(), &mut sig).map_err(|e| e.to_string())?;
        Ok(format!("{unsigned}.{}", b64url(&sig)))
    }

    async fn installation_token(&self) -> Fallible<String> {
        let mut cached = self.installation.lock().await;
        if let Some((token, expires)) = cached.as_ref()
            && *expires > js::now_ms() + 5 * 60_000
        {
            return Ok(token.clone());
        }
        let jwt = self.jwt()?;
        let inst = self.call(&format!("/orgs/{}/installation", self.org), &jwt, false).await?;
        if inst.status != 200 {
            return Err(format!("The Prattle GitHub App is not installed on {} (HTTP {}).", self.org, inst.status));
        }
        let t = self.call(&format!("/app/installations/{}/access_tokens", js::string(inst.data.get("id"))), &jwt, true).await?;
        if t.status != 201 {
            return Err(format!("Could not get an installation token (HTTP {}).", t.status));
        }
        let token = js::string(t.data.get("token"));
        let expires = t.data.get("expires_at").and_then(Value::as_str).and_then(js::parse_iso).unwrap_or(0);
        *cached = Some((token.clone(), expires));
        Ok(token)
    }

    // Every member's GitHub user id. Fails rather than return a partial list.
    async fn member_ids(&self) -> Fallible<HashSet<i64>> {
        let token = self.installation_token().await?;
        let mut ids = HashSet::new();
        for page in 1..=1000 {
            let r = self.call(&format!("/orgs/{}/members?role=all&per_page=100&page={page}", self.org), &token, false).await?;
            let Some(list) = r.data.as_array().filter(|_| r.status == 200) else {
                return Err(format!("Listing {} members failed (HTTP {}).", self.org, r.status));
            };
            ids.extend(list.iter().filter_map(|u| u.get("id").and_then(Value::as_i64)));
            if !r.link.contains("rel=\"next\"") {
                return Ok(ids);
            }
        }
        Err("Too many member pages.".into())
    }

    // A user's membership checked on its own: "member", "owner", "gone" (a definite no), or None when
    // GitHub's answer is anything else. The member list can leave people out, for example members who
    // keep their membership private, so nobody is removed on the list alone.
    async fn membership(&self, github_id: i64) -> Fallible<Option<&'static str>> {
        let token = self.installation_token().await?;
        let user = self.call(&format!("/user/{github_id}"), &token, false).await?;
        if user.status == 404 {
            return Ok(Some("gone"));
        }
        let Some(login) = user.data.get("login").filter(|_| user.status == 200).filter(|l| js::truthy(Some(l))) else { return Ok(None) };
        let m = self.call(&format!("/orgs/{}/memberships/{}", self.org, js::string(Some(login))), &token, false).await?;
        if m.status == 404 {
            return Ok(Some("gone"));
        }
        if m.status != 200 {
            return Ok(None);
        }
        if m.data.get("state").and_then(Value::as_str) != Some("active") {
            return Ok(Some("gone"));
        }
        Ok(Some(if m.data.get("role").and_then(Value::as_str) == Some("admin") { "owner" } else { "member" }))
    }

    // Whether a person is still in the org, as GitHub last said within 10 minutes; None when GitHub
    // can't say, which never takes access away.
    pub async fn still_member(&self, github_id: i64) -> Option<bool> {
        let now = js::now_ms();
        if let Some(&(member, at)) = self.checked.lock().unwrap_or_else(|e| e.into_inner()).get(&github_id)
            && now - at < CHECK_MS
        {
            return Some(member);
        }
        let member = self.membership(github_id).await.ok().flatten()? != "gone";
        let mut checked = self.checked.lock().unwrap_or_else(|e| e.into_inner());
        checked.retain(|_, (_, at)| now - *at < CHECK_MS);
        checked.insert(github_id, (member, now));
        Some(member)
    }

    pub fn forget(&self, github_id: i64) {
        self.checked.lock().unwrap_or_else(|e| e.into_inner()).remove(&github_id);
    }

    pub fn verify_webhook(&self, raw: &str, signature: Option<&str>) -> bool {
        let (Some(secret), Some(sig)) = (&self.webhook_secret, signature) else { return false };
        if sig.is_empty() {
            return false;
        }
        let want = format!("sha256={}", crate::core::hex(&hmac_sha256(secret.as_bytes(), raw.as_bytes())));
        same_bytes(sig.as_bytes(), want.as_bytes())
    }
}

// Sign in with GitHub as oneself, with no organization behind it: how a service's accounts
// use GitHub. The same GitHub App or OAuth App credentials, without an org.
pub struct GitHubUser {
    client_id: String,
    client_secret: String,
    web: String,
    api: String,
    follow: reqwest::Client,
}

impl GitHubUser {
    pub fn from_env() -> Fallible<Option<GitHubUser>> {
        let (id, secret) = (js::env("PRATTLE_GITHUB_CLIENT_ID"), js::env("PRATTLE_GITHUB_CLIENT_SECRET"));
        let (Some(client_id), Some(client_secret)) = (id.clone(), secret.clone()) else {
            return match (id, secret) {
                (None, None) => Ok(None),
                _ => Err("Set both PRATTLE_GITHUB_CLIENT_ID and PRATTLE_GITHUB_CLIENT_SECRET for Sign in with GitHub.".into()),
            };
        };
        let trim = |s: String| s.strip_suffix('/').map(str::to_string).unwrap_or(s);
        Ok(Some(GitHubUser {
            client_id,
            client_secret,
            web: trim(js::env("PRATTLE_GITHUB_WEB_URL").unwrap_or_else(|| "https://github.com".into())),
            api: trim(js::env("PRATTLE_GITHUB_API_URL").unwrap_or_else(|| "https://api.github.com".into())),
            follow: following()?,
        }))
    }

    pub fn authorize(&self, redirect_uri: &str) -> (String, String, String) {
        let state = b64url(&random_bytes(16));
        let verifier = b64url(&random_bytes(32));
        let challenge = b64url(&sha256(verifier.as_bytes()));
        // user:email lets an OAuth App read the verified primary address; a GitHub App needs the
        // "Email addresses" permission instead and ignores the scope.
        let q = encode_pairs(&[("client_id", self.client_id.as_str()), ("redirect_uri", redirect_uri), ("state", &state), ("code_challenge", &challenge), ("code_challenge_method", "S256"), ("scope", "user:email")]);
        (format!("{}/login/oauth/authorize?{q}", self.web), state, verifier)
    }

    // The GitHub user's id, login, verified primary address and every verified address (primary first) when
    // GitHub shares them, or a reason to show.
    pub async fn sign_in(&self, code: &str, redirect_uri: &str, verifier: &str) -> Fallible<(i64, String, Option<String>, Vec<String>)> {
        let body = json!({ "client_id": self.client_id, "client_secret": self.client_secret, "code": code, "redirect_uri": redirect_uri, "code_verifier": verifier });
        let token = access_token(&self.follow, &self.web, &body).await?;
        let res = self.get("/user", &token).send().await.map_err(|e| e.to_string())?;
        let ok = res.status().is_success();
        let user: Value = res.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        match (ok, user.get("id").and_then(Value::as_i64), user.get("login").and_then(Value::as_str)) {
            (true, Some(id), Some(login)) => {
                let (primary, verified) = self.emails(&token).await.unwrap_or_default();
                Ok((id, login.to_string(), primary, verified))
            }
            _ => Err("Could not read your GitHub account.".into()),
        }
    }

    // From /user/emails: the primary address if GitHub verified it, and every address it verified, primary
    // first. None when GitHub won't say.
    async fn emails(&self, token: &str) -> Option<(Option<String>, Vec<String>)> {
        let res = self.get("/user/emails", token).send().await.ok().filter(|r| r.status().is_success())?;
        let list: Value = serde_json::from_slice(&res.bytes().await.ok()?).ok()?;
        let verified: Vec<&Value> = list.as_array()?.iter().filter(|e| e.get("verified") == Some(&Value::Bool(true))).collect();
        let clean = |e: &&Value| crate::access::clean_email(e.get("email")?.as_str()?);
        let primary = verified.iter().find(|e| e.get("primary") == Some(&Value::Bool(true))).and_then(clean);
        let mut all: Vec<String> = primary.iter().cloned().collect();
        for e in verified.iter().filter_map(clean) {
            if !all.contains(&e) {
                all.push(e);
            }
        }
        Some((primary, all))
    }

    fn get(&self, path: &str, token: &str) -> reqwest::RequestBuilder {
        self.follow.get(format!("{}{path}", self.api)).header("accept", "application/vnd.github+json").header("user-agent", "prattle").header("authorization", format!("Bearer {token}"))
    }
}

// The HTTP client for the code exchange, which follows redirects.
fn following() -> Fallible<reqwest::Client> {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::limited(20)).timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())
}

// Trades a sign-in's code for the person's GitHub token, or a reason to show.
async fn access_token(follow: &reqwest::Client, web: &str, body: &Value) -> Fallible<String> {
    let res = follow.post(format!("{web}/login/oauth/access_token")).header("accept", "application/json").header("content-type", "application/json").body(body.to_string()).send().await.map_err(|e| e.to_string())?;
    let status = res.status();
    let body: Value = res.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    let Some(token) = body.get("access_token").filter(|t| js::truthy(Some(t))).map(|t| js::string(Some(t))) else {
        eprintln!("GitHub sign-in: the code exchange returned {status}, error {}", body.get("error").and_then(Value::as_str).unwrap_or("none"));
        return Err("GitHub did not accept the sign-in. Try again.".into());
    };
    Ok(token)
}

// URLSearchParams serialization (application/x-www-form-urlencoded).
pub fn form_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => (b as char).to_string(),
            b' ' => "+".into(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

// Revokes GitHub-linked people (and their agents) who are no longer in the org. Anyone the member list
// doesn't show is checked on their own before they're removed. Roles don't change here: org owners
// become workspace owners when they sign in, and losing org ownership demotes nobody. Any failure
// leaves things as they were.
pub async fn sweep(ws: std::sync::Arc<Workspace>, gh: std::sync::Arc<GitHubOrg>) {
    let members = match gh.member_ids().await {
        Ok(m) if !m.is_empty() => m,
        Ok(_) => return println!("GitHub membership check failed: GitHub returned no members; not removing anyone."),
        Err(e) => return println!("GitHub membership check failed: {e}"),
    };
    let w = ws.clone();
    let people = match tokio::task::spawn_blocking(move || w.db.read(|c| w.github_people(c))).await {
        Ok(Ok(p)) => p,
        _ => return println!("GitHub membership check failed: could not read members"),
    };
    let mut gone = HashSet::new();
    for (_, handle, _, gh_id) in people {
        if members.contains(&gh_id) {
            continue;
        }
        match gh.membership(gh_id).await.unwrap_or(None) {
            Some("gone") => {
                gone.insert(gh_id);
            }
            Some(_) => {}
            None => println!("Could not confirm @{handle}'s {} membership; leaving them as they are.", gh.org),
        }
    }
    for id in &gone {
        gh.forget(*id);
    }
    let org = gh.org.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let by = crate::access::Actor::system("github");
        let removed = ws.db.write(|c| ws.remove_github_users(c, |id| gone.contains(&id)))?;
        if !removed.is_empty() {
            println!("Removed {}: no longer in the {org} GitHub organization.", removed.iter().map(|h| format!("@{h}")).collect::<Vec<_>>().join(", "));
        }
        ws.db.write(|c| {
            for h in &removed {
                ws.audit(c, &by, "member.removed", h, &format!("no longer in the {org} GitHub organization"))?;
            }
            Ok(())
        })
    })
    .await;
}
