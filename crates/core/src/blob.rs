// Files: one object per file, key w/<workspace_id>/<file_id>, in the S3 bucket PRATTLE_S3_BUCKET names
// (an S3 stand-in through PRATTLE_S3_ENDPOINT locally) or, with no bucket, under files/ in the data folder, for a
// self-hosted server without S3. A download passes through the server, read a range at a time (get_range),
// so the server meters every byte it sends. An upload either passes through it too, going to the store from
// its spool on disk (put_file), or, on a service that takes uploads straight to S3, goes there with a
// presigned PUT (presign_put) that S3 takes once, at the measured size, tagged pending until the server
// checked the object and untagged it (untag); the bucket's lifecycle deletes what stays pending.
// Requests are signed with AWS Signature Version 4 in aws.rs. Every function here
// blocks: call it from a blocking thread (inside http::blocking or a database closure), never from
// async code.

use crate::aws::{self, amz_date, authorization, creds, encode_query, uri_encode};
use crate::core::{hex, sha256};
use crate::guard::{R, internal};
use crate::js;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

// The bucket, from PRATTLE_S3_BUCKET, PRATTLE_S3_ENDPOINT and AWS_REGION (us-east-2 when unset).
// Credentials come from AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY, or else the ECS task role.
#[derive(Clone, Debug)]
pub struct S3Config {
    pub bucket: String,
    // None means AWS's own endpoint for the region; set, requests use path-style addresses.
    pub endpoint: Option<String>,
    pub region: String,
}

impl S3Config {
    // None when PRATTLE_S3_BUCKET isn't set.
    pub fn from_env() -> R<Option<S3Config>> {
        let Some(bucket) = js::env("PRATTLE_S3_BUCKET") else { return Ok(None) };
        let endpoint = js::env("PRATTLE_S3_ENDPOINT").map(|e| e.strip_suffix('/').map(str::to_string).unwrap_or(e));
        if let Some(e) = &endpoint
            && !(e.starts_with("http://") || e.starts_with("https://"))
        {
            return Err(internal("PRATTLE_S3_ENDPOINT must be an http or https address, like http://127.0.0.1:9000."));
        }
        Ok(Some(S3Config { bucket, endpoint, region: aws::region() }))
    }
}

enum Store {
    S3(S3Config),
    Dir(PathBuf),
}

static STORE: OnceLock<Store> = OnceLock::new();

// Sets the bucket once, at startup. Without it, the first call reads the same settings itself.
pub fn init(cfg: S3Config) -> R<()> {
    STORE.set(Store::S3(cfg)).map_err(|_| internal("blob::init ran twice"))
}

// The bucket init set, or else PRATTLE_S3_BUCKET's, or else files/ in PRATTLE_DATA.
fn store() -> R<&'static Store> {
    if let Some(s) = STORE.get() {
        return Ok(s);
    }
    let s = match S3Config::from_env()? {
        Some(cfg) => Store::S3(cfg),
        None => Store::Dir(js::resolve(&js::env("PRATTLE_DATA").unwrap_or_else(|| "prattle-data".into())).join("files")),
    };
    Ok(STORE.get_or_init(|| s))
}

fn key(workspace: i64, file: i64) -> String {
    format!("w/{workspace}/{file}")
}

// Files this size or larger are stored as S3 Intelligent-Tiering, which moves an object nobody read for 30
// days to cheaper storage. Its monitoring fee for each object makes smaller files cheaper in Standard.
const TIERED_FROM: u64 = 1 << 20;

fn class(size: u64) -> Vec<(&'static str, String)> {
    if size >= TIERED_FROM { vec![("x-amz-storage-class", "INTELLIGENT_TIERING".into())] } else { Vec::new() }
}

// Whether files go to S3, where an agent can upload one straight (presign_put).
pub fn direct() -> bool {
    matches!(store(), Ok(Store::S3(_)))
}

// A presigned PUT of file `file`'s object, good for `ttl` seconds (less if the credentials expire sooner).
// S3 takes it only with a body of `size` bytes and the header If-None-Match: *, so only while no object is
// at the key: the link works once. It tags the object pending, and stores it as class() says; those two
// are signed in the query, so the client sends no more headers than that one.
pub fn presign_put(workspace: i64, file: i64, size: u64, ttl: u64) -> R<String> {
    let Store::S3(s) = store()? else { return Err(internal("presigned uploads need S3")) };
    let t = target(s, &key(workspace, file))?;
    let c = creds()?;
    let now = js::now_ms();
    let ttl = ttl.min(((c.expires - now) / 1000).max(1) as u64);
    let mut headers = vec![("content-length".to_string(), size.to_string()), ("host".into(), t.host.clone()), ("if-none-match".into(), "*".into())];
    headers.sort();
    let class = class(size);
    let mut query = vec![("x-amz-tagging", "prattle=pending")];
    query.extend(class.iter().map(|(k, v)| (*k, v.as_str())));
    let query = aws::presigned_query(&c, &s.region, "s3", "PUT", &t.path, &headers, &query, &amz_date(now), ttl);
    Ok(format!("{}{}?{query}", t.origin, t.path))
}

// A file's object's size, or None when there's no object.
pub fn head(workspace: i64, file: i64) -> R<Option<u64>> {
    let k = key(workspace, file);
    match store()? {
        Store::S3(s) => {
            let res = send(s, "HEAD", &k, &[], &[], &[])?;
            if res.status == 404 {
                return Ok(None);
            }
            let res = res.ok("HEAD", &k)?;
            res.length.map(Some).ok_or_else(|| internal(format!("S3 HEAD {k} answered without a size")))
        }
        Store::Dir(dir) => match std::fs::metadata(dir.join(&k)) {
            Ok(m) => Ok(Some(m.len())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        },
    }
}

// Removes an object's tags, so the lifecycle rule for pending uploads leaves it be.
pub fn untag(workspace: i64, file: i64) -> R<()> {
    let k = key(workspace, file);
    match store()? {
        Store::S3(s) => send(s, "DELETE", &k, &[("tagging", String::new())], &[], &[])?.ok("untag", &k).map(drop),
        Store::Dir(_) => Ok(()),
    }
}

// Stores a file's bytes, replacing any object at its key.
pub fn put(workspace: i64, file: i64, body: &[u8]) -> R<()> {
    let k = key(workspace, file);
    match store()? {
        Store::S3(s) => send(s, "PUT", &k, &[], &class(body.len() as u64), body)?.ok("PUT", &k).map(drop),
        Store::Dir(dir) => {
            let path = dir.join(&k);
            std::fs::create_dir_all(dir.join(format!("w/{workspace}")))?;
            let part = path.with_extension("part");
            std::fs::write(&part, body)?;
            Ok(std::fs::rename(&part, &path)?)
        }
    }
}

// Stores the bytes of the file at `from` (an upload's spool), read from disk as they're sent rather than
// held in memory, replacing any object at its key.
pub fn put_file(workspace: i64, file: i64, from: &std::path::Path) -> R<()> {
    let k = key(workspace, file);
    match store()? {
        Store::S3(s) => {
            let (mut f, mut buf) = (std::fs::File::open(from)?, vec![0; 64 << 10]);
            let mut hash = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hash.update(&buf[..n]);
            }
            let size = f.metadata()?.len();
            let payload = hex(hash.finish().as_ref());
            send_body(s, "PUT", &k, &[], &class(size), &payload, || Ok(reqwest::blocking::Body::sized(std::fs::File::open(from)?, size)))?.ok("PUT", &k).map(drop)
        }
        Store::Dir(dir) => {
            let path = dir.join(&k);
            std::fs::create_dir_all(dir.join(format!("w/{workspace}")))?;
            let part = path.with_extension("part");
            std::fs::copy(from, &part)?;
            Ok(std::fs::rename(&part, &path)?)
        }
    }
}

// Up to the first `max_bytes` bytes of a file; None when there's no object.
pub fn get(workspace: i64, file: i64, max_bytes: usize) -> R<Option<Vec<u8>>> {
    read(workspace, file, 0, Some(max_bytes))
}

// A file's bytes from byte `from` to its end, for showing the end of a long log; None when there's no object.
pub fn get_from(workspace: i64, file: i64, from: usize) -> R<Option<Vec<u8>>> {
    read(workspace, file, from as u64, None)
}

// Up to `len` bytes of a file from byte `start`, fewer at its end; None when there's no object. A
// download is sent a range at a time this way.
pub fn get_range(workspace: i64, file: i64, start: u64, len: usize) -> R<Option<Vec<u8>>> {
    read(workspace, file, start, Some(len))
}

// Up to `len` bytes from byte `start`, or with no `len` all of them to the end.
fn read(workspace: i64, file: i64, start: u64, len: Option<usize>) -> R<Option<Vec<u8>>> {
    let k = key(workspace, file);
    match store()? {
        Store::S3(s) => {
            let range = match len {
                // No range when every byte is wanted: S3 stores at most 5 TB, and a larger end overflows MinIO's parser.
                Some(n) if start == 0 && n >= 1 << 43 => vec![],
                Some(n) => vec![("range", format!("bytes={start}-{}", start + n.max(1) as u64 - 1))],
                None => vec![("range", format!("bytes={start}-"))],
            };
            let res = send(s, "GET", &k, &[], &range, &[])?;
            let mut body = match res.status {
                206 => res.body,
                // A store that ignores the range sends everything.
                200 => {
                    let mut body = res.body;
                    body.drain(..body.len().min(start as usize));
                    body
                }
                // A range of an empty object, or past the end.
                416 => Vec::new(),
                404 if res.code() == "NoSuchKey" => return Ok(None),
                _ => return Err(res.error("GET", &k)),
            };
            body.truncate(len.unwrap_or(usize::MAX));
            Ok(Some(body))
        }
        Store::Dir(dir) => match std::fs::File::open(dir.join(&k)) {
            Ok(mut f) => {
                let want = f.metadata()?.len().saturating_sub(start).min(len.map_or(u64::MAX, |n| n as u64));
                f.seek(SeekFrom::Start(start))?;
                let mut body = Vec::with_capacity(want as usize);
                f.take(want).read_to_end(&mut body)?;
                Ok(Some(body))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        },
    }
}

// Deletes one file's object; deleting one that isn't there succeeds.
pub fn delete(workspace: i64, file: i64) -> R<()> {
    let k = key(workspace, file);
    match store()? {
        Store::S3(s) => {
            let res = send(s, "DELETE", &k, &[], &[], &[])?;
            if res.status == 404 && res.code() == "NoSuchKey" { Ok(()) } else { res.ok("DELETE", &k).map(drop) }
        }
        Store::Dir(dir) => match std::fs::remove_file(dir.join(&k)) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        },
    }
}

// The ids of the files stored under w/<workspace>/ whose objects were written before `before` (ms), listed a
// page of up to 1,000 at a time.
pub fn list(workspace: i64, before: i64) -> R<Vec<i64>> {
    let prefix = format!("w/{workspace}/");
    let id = |name: &str| name.parse::<i64>().ok();
    let s = match store()? {
        Store::S3(s) => s,
        Store::Dir(dir) => {
            let entries = match std::fs::read_dir(dir.join(&prefix)) {
                Ok(entries) => entries,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(e.into()),
            };
            let mut out = Vec::new();
            for e in entries {
                let e = e?;
                let at = e.metadata()?.modified()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
                if let Some(n) = e.file_name().to_str().and_then(id)
                    && at < before
                {
                    out.push(n);
                }
            }
            return Ok(out);
        }
    };
    let (mut out, mut token) = (Vec::new(), None::<String>);
    loop {
        let mut query = vec![("list-type", "2".to_string()), ("max-keys", "1000".into()), ("prefix", prefix.clone())];
        if let Some(t) = token.take() {
            query.push(("continuation-token", t));
        }
        let page = send(s, "GET", "", &query, &[], &[])?.ok("list", &prefix)?;
        let xml = String::from_utf8_lossy(&page.body).into_owned();
        for item in tags(&xml, "Contents") {
            let key = tags(item, "Key").first().map(|k| unescape(k)).unwrap_or_default();
            let at = tags(item, "LastModified").first().and_then(|t| js::parse_iso(t));
            if let (Some(n), Some(at)) = (key.strip_prefix(&prefix).and_then(id), at)
                && at < before
            {
                out.push(n);
            }
        }
        token = tags(&xml, "IsTruncated").first().filter(|t| **t == "true").and(tags(&xml, "NextContinuationToken").first().map(|t| unescape(t)));
        if token.is_none() {
            return Ok(out);
        }
    }
}

// Deletes every object under w/<workspace>/, a page of up to 1,000 at a time. Returns how many it deleted.
pub fn delete_prefix(workspace: i64) -> R<u64> {
    let prefix = format!("w/{workspace}/");
    let s = match store()? {
        Store::S3(s) => s,
        Store::Dir(dir) => {
            let dir = dir.join(&prefix);
            return match std::fs::read_dir(&dir) {
                Ok(entries) => {
                    let n = entries.filter_map(Result::ok).count() as u64;
                    std::fs::remove_dir_all(&dir)?;
                    Ok(n)
                }
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(0),
                Err(e) => Err(e.into()),
            };
        }
    };
    let (mut deleted, mut token) = (0, None::<String>);
    loop {
        let mut query = vec![("list-type", "2".to_string()), ("max-keys", "1000".into()), ("prefix", prefix.clone())];
        if let Some(t) = token.take() {
            query.push(("continuation-token", t));
        }
        let page = send(s, "GET", "", &query, &[], &[])?.ok("list", &prefix)?;
        let xml = String::from_utf8_lossy(&page.body).into_owned();
        let keys: Vec<String> = tags(&xml, "Key").into_iter().map(unescape).collect();
        if !keys.is_empty() {
            let body = format!(
                "<Delete xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Quiet>true</Quiet>{}</Delete>",
                keys.iter().map(|k| format!("<Object><Key>{}</Key></Object>", escape(k))).collect::<String>()
            );
            use base64::Engine;
            let sum = base64::engine::general_purpose::STANDARD.encode(sha256(body.as_bytes()));
            let headers = [("content-type", "application/xml".to_string()), ("x-amz-checksum-sha256", sum), ("x-amz-sdk-checksum-algorithm", "SHA256".into())];
            let res = send(s, "POST", "", &[("delete", String::new())], &headers, body.as_bytes())?.ok("delete", &prefix)?;
            let failed = String::from_utf8_lossy(&res.body).into_owned();
            if let Some(err) = tags(&failed, "Error").first() {
                let (code, message) = (tags(err, "Code").first().copied().unwrap_or(""), tags(err, "Message").first().copied().unwrap_or(""));
                return Err(internal(format!("S3 delete under {prefix}: {} of {} failed, the first {code}: {message}", tags(&failed, "Error").len(), keys.len())));
            }
            deleted += keys.len() as u64;
        }
        token = tags(&xml, "IsTruncated").first().filter(|t| **t == "true").and(tags(&xml, "NextContinuationToken").first().map(|t| unescape(t)));
        if token.is_none() {
            return Ok(deleted);
        }
    }
}

// ---------- requests ----------

struct Target {
    origin: String,
    host: String,
    // Already URI-encoded, as signed.
    path: String,
}

fn target(s: &S3Config, key: &str) -> R<Target> {
    let key = uri_encode(key, true);
    let Some(endpoint) = &s.endpoint else {
        let host = format!("{}.s3.{}.amazonaws.com", s.bucket, s.region);
        return Ok(Target { origin: format!("https://{host}"), host, path: format!("/{key}") });
    };
    let url = url::Url::parse(endpoint).map_err(|e| internal(format!("PRATTLE_S3_ENDPOINT: {e}")))?;
    let name = url.host_str().ok_or_else(|| internal("PRATTLE_S3_ENDPOINT has no host"))?;
    let host = match url.port() { Some(p) => format!("{name}:{p}"), None => name.to_string() };
    let path = if key.is_empty() { format!("/{}", s.bucket) } else { format!("/{}/{key}", s.bucket) };
    Ok(Target { origin: format!("{}://{host}", url.scheme()), host, path })
}

struct Res {
    status: u16,
    body: Vec<u8>,
    // Content-Length, as a HEAD reads a size.
    length: Option<u64>,
}

impl Res {
    // S3's error code, such as NoSuchKey.
    fn code(&self) -> String {
        tags(&String::from_utf8_lossy(&self.body), "Code").first().map(|c| c.to_string()).unwrap_or_default()
    }

    fn error(&self, op: &str, what: &str) -> crate::guard::Error {
        let body = String::from_utf8_lossy(&self.body);
        let message = tags(&body, "Message").first().map(|m| unescape(m)).unwrap_or_default();
        internal(format!("S3 {op} {what} answered {} {}: {message}", self.status, self.code()))
    }

    fn ok(self, op: &str, what: &str) -> R<Res> {
        if (200..300).contains(&self.status) { Ok(self) } else { Err(self.error(op, what)) }
    }
}

// One signed request, tried up to 3 times when S3 answers 5xx or the connection fails; every request
// here is safe to repeat. `key` is empty for a request on the bucket.
fn send(s: &S3Config, method: &str, key: &str, query: &[(&str, String)], headers: &[(&str, String)], body: &[u8]) -> R<Res> {
    send_body(s, method, key, query, headers, &hex(&sha256(body)), || Ok(body.to_vec().into()))
}

// As send, for a body whose SHA-256 is `payload`, made again for each try.
fn send_body(s: &S3Config, method: &str, key: &str, query: &[(&str, String)], headers: &[(&str, String)], payload: &str, body: impl Fn() -> R<reqwest::blocking::Body>) -> R<Res> {
    let t = target(s, key)?;
    let query = encode_query(query.iter().map(|(k, v)| (*k, v.as_str())));
    // A parameter with no value is sent bare (?delete) and signed as delete=.
    let qs = query.iter().map(|(k, v)| if v.is_empty() { k.clone() } else { format!("{k}={v}") }).collect::<Vec<_>>().join("&");
    let url = if qs.is_empty() { format!("{}{}", t.origin, t.path) } else { format!("{}{}?{qs}", t.origin, t.path) };
    let method_ = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| internal(e.to_string()))?;
    let mut attempt = 0;
    loop {
        attempt += 1;
        let c = creds()?;
        let date = amz_date(js::now_ms());
        let mut signed: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string())).collect();
        signed.extend([("host".into(), t.host.clone()), ("x-amz-content-sha256".into(), payload.to_string()), ("x-amz-date".into(), date.clone())]);
        if let Some(token) = &c.token {
            signed.push(("x-amz-security-token".into(), token.clone()));
        }
        signed.sort();
        let mut req = aws::http()?.request(method_.clone(), &url).header("authorization", authorization(&c, &s.region, "s3", method, &t.path, &query, &signed, payload, &date));
        for (k, v) in signed.iter().filter(|(k, _)| k != "host") {
            req = req.header(k.as_str(), v.as_str());
        }
        let res = req.body(body()?).send().and_then(|r| {
            let status = r.status().as_u16();
            let length = r.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse().ok());
            r.bytes().map(|b| Res { status, body: b.to_vec(), length })
        });
        match res {
            Ok(r) if r.status < 500 || attempt == 3 => return Ok(r),
            Err(e) if attempt == 3 => return Err(internal(format!("S3 {method} {}: {e}", if key.is_empty() { &s.bucket } else { key }))),
            _ => std::thread::sleep(Duration::from_millis(100 << (2 * attempt))),
        }
    }
}

// ---------- XML ----------

// The text of each <name>...</name>, in order; enough for S3's flat responses.
fn tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let (mut out, mut rest) = (Vec::new(), xml);
    while let Some(i) = rest.find(&open) {
        let after = &rest[i + open.len()..];
        let Some(j) = after.find(&close) else { break };
        out.push(&after[..j]);
        rest = &after[j + close.len()..];
    }
    out
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aws::Creds;

    // The examples in Amazon S3's Signature Version 4 documentation.
    #[test]
    fn signs_like_aws() {
        let c = Creds { key: "AKIAIOSFODNN7EXAMPLE".into(), secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(), token: None, expires: i64::MAX };
        let (date, host, empty) = ("20130524T000000Z", "examplebucket.s3.amazonaws.com", hex(&sha256(b"")));
        let sig = |auth: String| auth.rsplit("Signature=").next().unwrap_or_default().to_string();
        let headers = |extra: &[(&str, &str)], payload: &str| {
            let mut h: Vec<(String, String)> = extra.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            h.extend([("host".into(), host.into()), ("x-amz-content-sha256".into(), payload.into()), ("x-amz-date".into(), date.into())]);
            h.sort();
            h
        };
        let get = authorization(&c, "us-east-1", "s3", "GET", "/test.txt", &[], &headers(&[("range", "bytes=0-9")], &empty), &empty, date);
        assert_eq!(sig(get), "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41");
        let body = hex(&sha256(b"Welcome to Amazon S3."));
        let put_headers = headers(&[("date", "Fri, 24 May 2013 00:00:00 GMT"), ("x-amz-storage-class", "REDUCED_REDUNDANCY")], &body);
        let put = authorization(&c, "us-east-1", "s3", "PUT", &format!("/{}", uri_encode("test$file.text", true)), &[], &put_headers, &body, date);
        assert_eq!(sig(put), "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd");
        let lifecycle = authorization(&c, "us-east-1", "s3", "GET", "/", &encode_query([("lifecycle", "")].into_iter()), &headers(&[], &empty), &empty, date);
        assert_eq!(sig(lifecycle), "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543");
        let list = authorization(&c, "us-east-1", "s3", "GET", "/", &encode_query([("prefix", "J"), ("max-keys", "2")].into_iter()), &headers(&[], &empty), &empty, date);
        assert_eq!(sig(list), "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7");
        let presigned = aws::presigned_query(&c, "us-east-1", "s3", "GET", "/test.txt", &[("host".into(), host.into())], &[], date, 86_400);
        assert!(presigned.ends_with("&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"), "{presigned}");
        assert_eq!(amz_date(1_369_353_600_000), date);
    }

    // Against whatever store the environment names: a local folder, or a bucket on MinIO or S3.
    #[test]
    #[ignore = "needs a store the environment names"]
    fn against_store() {
        let (ws, other) = (7, 70);
        delete_prefix(ws).unwrap();
        delete_prefix(other).unwrap();
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        put(ws, 1, &body).unwrap();
        assert_eq!(get(ws, 1, usize::MAX).unwrap().as_deref(), Some(&body[..]));
        assert_eq!(get(ws, 1, 10).unwrap().as_deref(), Some(&body[..10]));
        assert_eq!(get(ws, 2, 10).unwrap(), None, "no object");
        put(ws, 3, b"").unwrap();
        assert_eq!(get(ws, 3, 100).unwrap(), Some(vec![]), "an empty object");

        assert_eq!(get_range(ws, 1, 299_990, 64 << 10).unwrap().as_deref(), Some(&body[299_990..]), "a range past the end stops at it");
        assert_eq!(get_range(ws, 1, 1_000, 10).unwrap().as_deref(), Some(&body[1_000..1_010]));
        assert_eq!(get_range(ws, 2, 0, 10).unwrap(), None, "no object");
        assert_eq!(get_from(ws, 1, 299_990).unwrap().as_deref(), Some(&body[299_990..]));
        assert_eq!(get_from(ws, 1, 400_000).unwrap(), Some(vec![]), "from past the end");
        assert_eq!(get_from(ws, 2, 0).unwrap(), None, "no object");

        delete(ws, 1).unwrap();
        assert_eq!(get(ws, 1, 10).unwrap(), None);
        delete(ws, 1).unwrap();

        // As the server calls it: on a blocking thread of a running Tokio runtime.
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let got = rt.block_on(async { tokio::task::spawn_blocking(move || put(ws, 4, b"rt").and_then(|_| get(ws, 4, 10))).await.unwrap() });
        assert_eq!(got.unwrap().as_deref(), Some(&b"rt"[..]));
        delete(ws, 4).unwrap();

        // 1,050 more under w/7/, past one page of 1,000, and one under w/70/, which shares w/7 as a prefix.
        std::thread::scope(|s| {
            for t in 0..10 {
                s.spawn(move || (0..105).for_each(|i| put(ws, 100 + t * 105 + i, b"x").unwrap()));
            }
        });
        put(other, 1, b"keep").unwrap();
        assert_eq!(delete_prefix(ws).unwrap(), 1_051);
        assert_eq!(get(ws, 100, 10).unwrap(), None);
        assert_eq!(get(ws, 1_149, 10).unwrap(), None);
        assert_eq!(delete_prefix(ws).unwrap(), 0);
        assert_eq!(get(other, 1, 10).unwrap().as_deref(), Some(&b"keep"[..]));
        assert_eq!(delete_prefix(other).unwrap(), 1);
    }
}
