// AWS credentials and Signature Version 4, for S3 (blob.rs) and other AWS APIs a service calls. Requests are signed
// here rather than with the AWS SDK, which would add its own HTTP stack and async runtime. creds() blocks: call it
// from a blocking thread, never from async code.

use crate::core::{hex, hmac_sha256, sha256};
use crate::guard::{R, internal};
use crate::js;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

// AWS_REGION, else us-east-2.
pub fn region() -> String {
    js::env("AWS_REGION").unwrap_or_else(|| "us-east-2".into())
}

// The blocking client for S3 and the credentials endpoint.
pub fn http() -> R<&'static reqwest::blocking::Client> {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let c = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| internal(format!("AWS client: {e}")))?;
    Ok(CLIENT.get_or_init(|| c))
}

// ---------- credentials ----------

#[derive(Clone)]
pub struct Creds {
    pub key: String,
    pub secret: String,
    pub token: Option<String>,
    // Unix ms; i64::MAX for keys from the environment.
    pub expires: i64,
}

static TASK_CREDS: Mutex<Option<Creds>> = Mutex::new(None);

// AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY (and AWS_SESSION_TOKEN) when set; otherwise the task role's
// from the ECS container credentials endpoint, reused until 15 minutes before they expire.
pub fn creds() -> R<Creds> {
    if let (Some(key), Some(secret)) = (js::env("AWS_ACCESS_KEY_ID"), js::env("AWS_SECRET_ACCESS_KEY")) {
        return Ok(Creds { key, secret, token: js::env("AWS_SESSION_TOKEN"), expires: i64::MAX });
    }
    let mut cached = TASK_CREDS.lock().unwrap_or_else(|e| e.into_inner());
    let now = js::now_ms();
    if let Some(c) = cached.as_ref().filter(|c| c.expires - now > 15 * 60_000) {
        return Ok(c.clone());
    }
    let (url, auth) = if let Some(path) = js::env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI") {
        (format!("http://169.254.170.2{path}"), None)
    } else if let Some(url) = js::env("AWS_CONTAINER_CREDENTIALS_FULL_URI") {
        let auth = match js::env("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE") {
            Some(f) => Some(std::fs::read_to_string(f)?.trim().to_string()),
            None => js::env("AWS_CONTAINER_AUTHORIZATION_TOKEN"),
        };
        (url, auth)
    } else {
        return Err(internal("No AWS credentials: set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY, or run on ECS with a task role."));
    };
    let fetched = (|| {
        let mut req = http()?.get(&url).timeout(Duration::from_secs(5));
        if let Some(a) = auth {
            req = req.header("authorization", a);
        }
        let res = req.send().map_err(|e| internal(format!("ECS credentials: {e}")))?;
        let status = res.status();
        let v: serde_json::Value = serde_json::from_slice(&res.bytes().map_err(|e| internal(format!("ECS credentials: {e}")))?).unwrap_or_default();
        let field = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        match (field("AccessKeyId"), field("SecretAccessKey")) {
            (Some(key), Some(secret)) if status.is_success() => Ok(Creds {
                key,
                secret,
                token: field("Token"),
                expires: field("Expiration").and_then(|e| js::parse_iso(&e)).unwrap_or(now + 20 * 60_000),
            }),
            _ => Err(internal(format!("ECS credentials endpoint answered {status} without keys"))),
        }
    })();
    match fetched {
        Ok(c) => {
            *cached = Some(c.clone());
            Ok(c)
        }
        // Keys good for another 5 minutes beat none while the endpoint is down.
        Err(e) => cached.as_ref().filter(|c| c.expires - now > 5 * 60_000).cloned().ok_or(e),
    }
}

// ---------- Signature Version 4 ----------

// 20130524T000000Z
pub fn amz_date(ms: i64) -> String {
    let iso = js::iso(ms);
    format!("{}{}{}T{}{}{}Z", &iso[0..4], &iso[5..7], &iso[8..10], &iso[11..13], &iso[14..16], &iso[17..19])
}

// Every byte but A-Z, a-z, 0-9, '-', '.', '_' and '~' as %XX; '/' too unless `keep_slash`, for an object key.
pub fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') || (keep_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// Encoded and sorted, as the canonical query string lists them.
pub fn encode_query<'a>(q: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = q.map(|(k, v)| (uri_encode(k, false), uri_encode(v, false))).collect();
    out.sort();
    out
}

// The signature of a canonical request for `service` (s3, ses) in `region`.
fn signature(secret: &str, region: &str, service: &str, date: &str, canonical_request: &str) -> String {
    let scope = format!("{}/{region}/{service}/aws4_request", &date[..8]);
    let to_sign = format!("AWS4-HMAC-SHA256\n{date}\n{scope}\n{}", hex(&sha256(canonical_request.as_bytes())));
    let key = [&date.as_bytes()[..8], region.as_bytes(), service.as_bytes(), b"aws4_request"].iter().fold(format!("AWS4{secret}").into_bytes(), |k, part| hmac_sha256(&k, part));
    hex(&hmac_sha256(&key, to_sign.as_bytes()))
}

// The query string of a presigned request, good for `expires` seconds from `date`, to `path` on the host
// in `headers` (lowercase, trimmed, sorted and including host), which the client sends as signed, with
// `query` signed in it too, as S3 takes headers such as x-amz-tagging. The body isn't signed.
#[allow(clippy::too_many_arguments)]
pub fn presigned_query(c: &Creds, region: &str, service: &str, method: &str, path: &str, headers: &[(String, String)], query: &[(&str, &str)], date: &str, expires: u64) -> String {
    let names = headers.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    let credential = format!("{}/{}/{region}/{service}/aws4_request", c.key, &date[..8]);
    let expires = expires.to_string();
    let mut params = vec![("X-Amz-Algorithm", "AWS4-HMAC-SHA256"), ("X-Amz-Credential", credential.as_str()), ("X-Amz-Date", date), ("X-Amz-Expires", &expires), ("X-Amz-SignedHeaders", &names)];
    if let Some(token) = &c.token {
        params.push(("X-Amz-Security-Token", token));
    }
    params.extend(query);
    let query = encode_query(params.into_iter());
    let lines: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let qs = query.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
    let canonical = format!("{method}\n{path}\n{qs}\n{lines}\n{names}\nUNSIGNED-PAYLOAD");
    format!("{qs}&X-Amz-Signature={}", signature(&c.secret, region, service, date, &canonical))
}

// The Authorization header for a request whose `headers` are lowercase, trimmed, sorted and include host.
#[allow(clippy::too_many_arguments)]
pub fn authorization(c: &Creds, region: &str, service: &str, method: &str, path: &str, query: &[(String, String)], headers: &[(String, String)], payload: &str, date: &str) -> String {
    let names = headers.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    let lines: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let query = query.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
    let canonical = format!("{method}\n{path}\n{query}\n{lines}\n{names}\n{payload}");
    format!("AWS4-HMAC-SHA256 Credential={}/{}/{region}/{service}/aws4_request,SignedHeaders={names},Signature={}", c.key, &date[..8], signature(&c.secret, region, service, date, &canonical))
}
