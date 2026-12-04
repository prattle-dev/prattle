// Files: the upload link (a PUT through this server, or a presigned upload straight to the store and its
// confirmation), the signed download and the viewer's JSON. The bytes are in blob.rs's store.
use crate::blob;
use crate::core::{FileRow, Member, Workspace};
use crate::db::{params, tx};
use crate::guard::{R, fail, internal};
use crate::http::{Req, Server, authenticate, blocking, json_res, response, touch};
use crate::js;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method};
use axum::response::Response;
use http_body::Frame;
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll};

// How much more of a refused upload's body is read and dropped, so a client still sending gets the 413
// rather than a reset.
const DRAIN_BYTES: usize = 1 << 20;

// At most 4 text uploads a task checks for secrets at once. Each reads its file a piece at a time (check_text),
// holding a few MB whatever its size, so the rest wait their turn, and give up after a minute. A binary
// file isn't read and doesn't wait. PRATTLE_UPLOADS_AT_ONCE and PRATTLE_UPLOAD_WAIT_SECONDS are for tests.
static STORING: LazyLock<(tokio::sync::Semaphore, std::time::Duration)> = LazyLock::new(|| {
    let n = crate::js::env_number("PRATTLE_UPLOADS_AT_ONCE", 4.0) as usize;
    (tokio::sync::Semaphore::new(n), std::time::Duration::from_secs_f64(crate::js::env_number("PRATTLE_UPLOAD_WAIT_SECONDS", 60.0)))
});
const BUSY: &str = "Prattle is busy storing other files. Try again in a minute.";

// PRATTLE_FILE_LINK_BASE: the address agents' download links use in place of this server's own, such as
// a CDN in front of the app, so downloads leave through it. Unset, links use the server's address.
static LINK_BASE: LazyLock<Option<(String, String)>> = LazyLock::new(|| {
    let raw = std::env::var("PRATTLE_FILE_LINK_BASE").ok().filter(|v| !v.is_empty())?;
    let url = raw.trim_end_matches('/').to_string();
    let host = crate::http::url_host(&url).filter(|_| url.starts_with("http://") || url.starts_with("https://"))?;
    Some((url, host.to_ascii_lowercase()))
});

// `base` (this server's address for a workspace, like https://prattle.dev/acme) at PRATTLE_FILE_LINK_BASE:
// https://files.example.com/acme.
pub fn link_base(base: &str) -> String {
    let Some((url, _)) = &*LINK_BASE else { return base.to_string() };
    let path = base.split_once("://").and_then(|(_, rest)| rest.find('/').map(|i| &rest[i..])).unwrap_or("");
    format!("{url}{path}")
}

// PRATTLE_FILE_LINK_BASE's host, which a service answers as the app's.
pub fn link_host() -> Option<String> {
    LINK_BASE.as_ref().map(|(_, host)| host.clone())
}

// "File too large (max 25 MB)." for a cap of `max` bytes, in GB from 1 GB.
pub fn too_large_message(max: f64) -> String {
    let (n, unit) = if max >= 1_073_741_824.0 { (max / 1_073_741_824.0, "GB") } else { (max / 1_048_576.0, "MB") };
    format!("File too large (max {} {unit}).", js::fmt_num(if n >= 0.01 { (n * 100.0).round() / 100.0 } else { n }))
}

const INVALID_LINK: &str = "Upload link is invalid or expired. Call share_file again.";
// For a download or view another site started (http::from_another_site).
const OPEN_IN_PRATTLE: &str = "Open the file from Prattle.";

// Reads and drops up to DRAIN_BYTES more of a refused upload's body, within its deadline.
async fn drain(req: &mut Req) {
    let mut dropped = 0;
    while dropped <= DRAIN_BYTES {
        match req.next_chunk(req.deadline).await {
            Ok(Some(chunk)) => dropped += chunk.len(),
            _ => return,
        }
    }
}

// Refuses an upload whose Content-Length is over `max`, before anything is claimed or stored. A body
// small enough to drain is read first so the 413 arrives; a client waiting on Expect: 100-continue is
// answered without being asked for the body.
pub async fn refuse_declared(req: &mut Req, max: f64) -> R<()> {
    let declared = js::parse_number(&req.header("content-length").unwrap_or_else(|| "x".into()));
    if declared.is_nan() || declared <= max {
        return Ok(());
    }
    if declared <= DRAIN_BYTES as f64 && !req.header("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
        drain(req).await;
    }
    fail(too_large_message(max), 413)
}

// An upload's temporary file, deleted however the upload ends.
struct Spool(std::path::PathBuf);

impl Drop for Spool {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// Whether a request carries a valid upload link for file `id`. A service meters by the same
// check, so a link that works always counts against its workspace.
pub fn upload_signed(ws: &Workspace, req: &Req, id: i64) -> bool {
    ws.verify("up", &id.to_string(), req.param_last("exp").as_deref(), req.param_last("sig").as_deref())
}

// The member a valid download link for file `id` names, as the download reads it.
pub fn download_holder(ws: &Workspace, req: &Req, id: i64) -> Option<f64> {
    let holder = match req.param("m") { Some(m) => js::parse_number(&m), None => 0.0 };
    ws.verify("dl", &format!("{id}.{}", js::fmt_num(holder)), req.param("exp").as_deref(), req.param("sig").as_deref()).then_some(holder)
}

pub async fn upload(s: &Arc<Server>, req: &mut Req, id: i64) -> R<FileRow> {
    let ws = s.ws.clone();
    if !upload_signed(&ws, req, id) {
        return fail(INVALID_LINK, 403);
    }
    if ws.direct() {
        return fail("This link takes no file itself: run the whole command share_file returned, which sends the file to storage.", 405);
    }
    refuse_declared(req, ws.max_file_bytes()).await?;
    // Claim the link in the database before reading the body, so two PUTs to one link can't both
    // pass, whichever task each reaches.
    let w = ws.clone();
    let claimed = blocking(move || w.db.write(|c| c.opt("UPDATE files SET claimed = 1 WHERE id = $1 AND claimed = 0 AND ready = 0 AND deleted = 0 RETURNING id", params![id], |r| r.get::<i64>(0)))).await?;
    if claimed.is_none() {
        return fail("This upload link was already used.", 409);
    }
    // Runs in its own task so cleanup happens even if the client goes away mid-upload.
    let mut body = Req { method: Method::PUT, path: String::new(), query: vec![], headers: HeaderMap::new(), ip: String::new(), body: std::sync::Mutex::new(req.body.lock().unwrap_or_else(|e| e.into_inner()).take()), place: Default::default(), deadline: req.deadline };
    let task = tokio::spawn(async move {
        let max = ws.max_file_bytes();
        // The body goes to disk as it arrives, so a slow client holds no memory, and goes to the store from
        // there; a text file is read back a piece at a time to check it for secrets and index its start.
        // The process id keeps it apart from another server's on the machine, which shares the temp folder
        // and can have the same workspace and file ids.
        let spool = Spool(std::env::temp_dir().join(format!("prattle-upload-{}-{}-{id}.part", std::process::id(), ws.db.id())));
        let result: R<FileRow> = async {
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&spool.0).await?;
            let mut size = 0usize;
            let mut head: Vec<u8> = Vec::new();
            while let Some(chunk) = body.next_chunk(body.deadline).await? {
                size += chunk.len();
                if size as f64 > max {
                    drain(&mut body).await;
                    return fail(too_large_message(max), 413);
                }
                if head.len() < 8192 {
                    head.extend_from_slice(&chunk[..chunk.len().min(8192 - head.len())]);
                }
                file.write_all(&chunk).await?;
            }
            file.flush().await?;
            drop(file);
            let kind = if head.contains(&0) { "binary" } else { "text" };
            let _storing = match kind {
                "text" => match tokio::time::timeout(STORING.1, STORING.0.acquire()).await {
                    Ok(Ok(permit)) => Some(permit),
                    _ => return fail(BUSY, 503),
                },
                _ => None,
            };
            let (w, path) = (ws.clone(), spool.0.clone());
            blocking(move || {
                // A binary file is never text by the viewer's rules (its first 8 KB has a NUL), so only
                // text is read back.
                let start = if kind == "text" {
                    let mut f = std::fs::File::open(&path)?;
                    check_text(|| {
                        let mut piece = Vec::new();
                        std::io::Read::read_to_end(&mut std::io::Read::take(&mut f, READ as u64), &mut piece)?;
                        Ok((!piece.is_empty()).then_some(piece))
                    })?
                } else {
                    Vec::new()
                };
                blob::put_file(w.db.id(), id, &path)?;
                let done = w.db.write(|c| land(&w, c, id, size as i64, kind, &start));
                if done.is_err() {
                    let _ = blob::delete(w.db.id(), id);
                }
                done
            })
            .await
        }
        .await;
        drop(spool);
        // Refused only for being busy, the link works again.
        if result.as_ref().is_err_and(|e| e.msg == BUSY) {
            let w = ws.clone();
            let _ = blocking(move || w.db.write(|c| c.exec("UPDATE files SET claimed = 0 WHERE id = $1", params![id]))).await;
        } else if result.is_err() {
            let w = ws.clone();
            let _ = blocking(move || {
                w.db.write(|c| {
                    c.exec("UPDATE files SET deleted = 1, claimed = 0 WHERE id = $1", params![id])?;
                    crate::search::forget_file(c, id)
                })
            })
            .await;
        }
        result
    });
    task.await.unwrap_or_else(|e| Err(internal(format!("upload task failed: {e}"))))
}

// The file landed: visible and counted from now (Workspace::landed), and a text file's first 1 MB
// (`start`, read up to a byte past it) searchable, by the viewer's rules. A failure indexing rolls back
// only the indexing, not the upload.
fn land(ws: &Workspace, c: &crate::db::Conn, id: i64, size: i64, kind: &str, start: &[u8]) -> R<FileRow> {
    let f = ws.landed(c, id, size, kind)?;
    if kind == "text"
        && kind_of(&f.name, kind) == Kind::Text
        && let Some(text) = as_text(&start[..start.len().min(VIEW_TEXT_BYTES)], start.len() > VIEW_TEXT_BYTES)
        && let Err(e) = tx(c, || crate::search::index_file(c, id, &text))
    {
        eprintln!("index_file f{id}: {e}");
    }
    Ok(f)
}

// How much of a file one read takes while it's checked for secrets.
const READ: usize = 4 << 20;
// A line longer than this is checked in pieces cut at a space or tab, or anywhere if it has none.
const LONG_LINE: usize = 8 << 20;
// The whole lines among the last this many bytes checked are checked again with the next piece, for the
// rules that span lines, such as a password on the line after its name or a whole private key.
const OVERLAP: usize = 16 << 10;

// Checks text a piece at a time, as `next` reads it (None at the end), for secrets, and returns its
// first VIEW_TEXT_BYTES and one byte more, for search and to tell a longer file. Each piece ends at a line
// break and starts with the lines before it, up to OVERLAP bytes, so the check finds what it would in the
// whole text unless a match spans more than that; only a line longer than LONG_LINE is cut elsewhere. It
// holds at most about LONG_LINE + READ bytes, whatever the size.
pub(crate) fn check_text(mut next: impl FnMut() -> R<Option<Vec<u8>>>) -> R<Vec<u8>> {
    // `rest` starts with the `checked` bytes kept from the last piece.
    let (mut start, mut rest, mut checked) = (Vec::new(), Vec::new(), 0);
    loop {
        let piece = next()?;
        let end = piece.is_none();
        if let Some(p) = piece {
            start.extend_from_slice(&p[..p.len().min((VIEW_TEXT_BYTES + 1).saturating_sub(start.len()))]);
            rest.extend_from_slice(&p);
        }
        let new = &rest[checked..];
        let cut = checked
            + match new.iter().rposition(|b| *b == b'\n') {
                _ if end => new.len(),
                Some(i) => i + 1,
                None if new.len() > LONG_LINE => new.iter().rposition(|b| *b == b' ' || *b == b'\t').map_or(new.len(), |i| i + 1),
                None => continue,
            };
        crate::guard::assert_no_secrets(&String::from_utf8_lossy(&rest[..cut]))?;
        if end {
            return Ok(start);
        }
        let from = cut.saturating_sub(OVERLAP);
        let keep = if from == 0 { 0 } else { rest[from..cut].iter().position(|b| *b == b'\n').map_or(cut, |i| from + i + 1) };
        rest.drain(..keep);
        checked = cut - keep;
    }
}

// GET /api/upload/<id>?size=<bytes> on a server that takes uploads straight to the store
// (Workspace::direct), from the command share_file returned, with the size it measured, which counts
// against the day and the stored files as far as it's larger than the file counts already
// (Workspace::sized). The answer is a presigned PUT of the file's object for exactly that size, good for
// 15 minutes, which the command sends the file to. Asking again gives a fresh one until the file lands.
pub async fn upload_link(s: &Arc<Server>, req: &Req, id: i64) -> R<String> {
    let ws = s.ws.clone();
    if !upload_signed(&ws, req, id) {
        return fail(INVALID_LINK, 403);
    }
    if !ws.direct() {
        return fail("Method not allowed.", 405);
    }
    let raw = req.param_last("size").unwrap_or_default();
    let Some(size) = raw.parse::<u64>().ok().filter(|_| raw.bytes().all(|b| b.is_ascii_digit())) else {
        return fail("The upload needs the file's size in bytes, which the command measures with wc -c. Check the file's name and that it's there.", 400);
    };
    blocking(move || {
        ws.db.write(|c| ws.sized(c, id, size as f64))?;
        blob::presign_put(ws.db.id(), id, size, 15 * 60)
    })
    .await
}

const USED: &str = "This upload link was already used. Call share_file again for a new one.";

// How long a confirmation waits for its file's check before answering that it's still running: under the
// 60 seconds a load balancer or CDN in front gives a response. PRATTLE_UPLOAD_CHECK_SECONDS is for tests.
static CHECK_WAIT: LazyLock<std::time::Duration> = LazyLock::new(|| std::time::Duration::from_secs_f64(crate::js::env_number("PRATTLE_UPLOAD_CHECK_SECONDS", 40.0)));

// POST /api/upload/<id>, after the command share_file returned sent the file to the store: the file lands at
// the object's size once it's there, no larger than the file counts, and, for text, passed the secrets
// check (check_text, read from the store a piece at a time). Claimed first, so two confirmations can't both
// land it; one that finds no object yet, or fails on the store, gives the claim back to try again, and any
// other refusal removes the file. The file, and whether it landed: false when the check is still running
// after CHECK_WAIT, which lands it as soon as it's done.
pub async fn confirm(s: &Arc<Server>, req: &Req, id: i64) -> R<(FileRow, bool)> {
    let ws = s.ws.clone();
    if !upload_signed(&ws, req, id) {
        return fail(INVALID_LINK, 403);
    }
    if !ws.direct() {
        return fail("Method not allowed.", 405);
    }
    let w = ws.clone();
    let claimed = blocking(move || w.db.write(|c| c.opt("UPDATE files SET claimed = 1 WHERE id = $1 AND claimed = 0 AND ready = 0 AND deleted = 0 RETURNING size", params![id], |r| r.get::<i64>(0)))).await?;
    let Some(reserved) = claimed else {
        let w = ws.clone();
        let landed = blocking(move || w.db.read(|c| w.file(c, id))).await?.is_some_and(|f| f.ready && !f.deleted);
        return fail(if landed { "This file is already uploaded." } else { USED }, 409);
    };
    let w = ws.clone();
    let (size, kind) = blocking(move || settle(&w, id, || {
        match blob::head(w.db.id(), id)? {
            Some(n) if n <= reserved.max(0) as u64 => {
                let head = blob::get(w.db.id(), id, 8192)?.unwrap_or_default();
                Ok((n, if head.contains(&0) { "binary" } else { "text" }))
            }
            None => fail("The file hasn't reached storage. Run the whole upload command again.", 409),
            Some(_) => fail("The file in storage is larger than its upload link allowed. Call share_file again.", 400),
        }
    }))
    .await?;
    let permit = match kind {
        "text" => match tokio::time::timeout(STORING.1, STORING.0.acquire()).await {
            Ok(Ok(permit)) => Some(permit),
            _ => {
                let w = ws.clone();
                let _ = blocking(move || w.db.write(|c| c.exec("UPDATE files SET claimed = 0 WHERE id = $1", params![id]))).await;
                return fail(BUSY, 503);
            }
        },
        _ => None,
    };
    let w = ws.clone();
    let checked = blocking(move || {
        let _permit = permit;
        settle(&w, id, || {
            let wid = w.db.id();
            // A thread reads the next pieces from the store while the check reads this one.
            let start = if kind == "text" {
                let (tx, rx) = std::sync::mpsc::sync_channel::<R<Vec<u8>>>(2);
                std::thread::scope(|scope| {
                    scope.spawn(move || {
                        let mut at = 0;
                        while at < size {
                            let piece = blob::get_range(wid, id, at, READ.min((size - at) as usize))
                                .and_then(|p| p.filter(|p| !p.is_empty()).ok_or_else(|| internal(format!("f{id}'s object ended before its size"))));
                            let failed = piece.is_err();
                            at += piece.as_ref().map_or(0, |p| p.len() as u64);
                            if tx.send(piece).is_err() || failed {
                                return;
                            }
                        }
                    });
                    check_text(|| rx.recv().ok().transpose())
                })?
            } else {
                Vec::new()
            };
            blob::untag(w.db.id(), id)?;
            w.db.write(|c| land(&w, c, id, size as i64, kind, &start))
        })
    });
    match tokio::time::timeout(*CHECK_WAIT, checked).await {
        Ok(done) => done.map(|f| (f, true)),
        Err(_) => {
            let w = ws.clone();
            let f = blocking(move || w.db.read(|c| w.file(c, id))).await?.ok_or_else(|| internal(format!("File f{id} is missing.")))?;
            Ok((f, false))
        }
    }
}

// Runs a step of a direct upload's confirmation: a failure on the store or the database (an internal
// error), or the object not there yet (409), gives back the claim, so the command can run again; any
// other refusal removes the file and its object.
fn settle<T>(ws: &Workspace, id: i64, step: impl FnOnce() -> R<T>) -> R<T> {
    let out = step();
    if let Err(e) = &out {
        let again = !e.expose || e.status == 409;
        let gone = ws.db.write(|c| {
            if again {
                return c.exec("UPDATE files SET claimed = 0 WHERE id = $1", params![id]).map(drop);
            }
            c.exec("UPDATE files SET deleted = 1, claimed = 0 WHERE id = $1", params![id])?;
            crate::search::forget_file(c, id)
        });
        if !again && gone.is_ok() {
            let _ = blob::delete(ws.db.id(), id);
        }
    }
    out
}

// How much of a file one read from the store fetches. A download holds at most two in memory, the one
// being sent and the next, whatever the file's size.
const CHUNK: usize = 256 << 10;

// A download's bytes up to `end` of file `file`, read from the store a chunk at a time as the client
// takes them, so a slow client holds no more memory or threads than a fast one. The download is charged
// for all of them before it starts; if the body is dropped early (the client went away, or a HEAD
// request never read it), `refund` gets back the bytes never sent.
struct Streamed {
    workspace: i64,
    file: i64,
    // Already read: the next chunk to send.
    ready: Option<Bytes>,
    fetching: Option<tokio::task::JoinHandle<R<Option<Vec<u8>>>>>,
    // The next byte to read, the byte after the last one, and how many have been sent and charged.
    next: u64,
    end: u64,
    sent: u64,
    charged: u64,
    refund: Option<Box<dyn FnOnce(u64) + Send>>,
}

impl Streamed {
    // Starts reading the next chunk, on a blocking thread of the runtime that polls the body.
    fn fetch(&mut self) {
        if self.fetching.is_some() || self.next >= self.end {
            return;
        }
        let (workspace, file, start, len) = (self.workspace, self.file, self.next, CHUNK.min((self.end - self.next) as usize));
        self.fetching = Some(tokio::task::spawn_blocking(move || blob::get_range(workspace, file, start, len)));
    }
}

impl http_body::Body for Streamed {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        let this = &mut *self;
        if this.ready.is_none() {
            this.fetch();
            let Some(fetching) = this.fetching.as_mut() else { return Poll::Ready(None) };
            let read = match Pin::new(fetching).poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(read) => read,
            };
            this.fetching = None;
            match read {
                Ok(Ok(Some(bytes))) if !bytes.is_empty() => {
                    this.next += bytes.len() as u64;
                    this.ready = Some(Bytes::from(bytes));
                }
                Ok(Ok(_)) => return Poll::Ready(Some(Err(std::io::Error::other(format!("file {} ended before its size", this.file))))),
                Ok(Err(e)) => return Poll::Ready(Some(Err(std::io::Error::other(e.msg)))),
                Err(e) => return Poll::Ready(Some(Err(std::io::Error::other(e)))),
            }
        }
        let chunk = this.ready.take().unwrap_or_default();
        this.sent += chunk.len() as u64;
        // The next chunk is read while this one goes out.
        this.fetch();
        Poll::Ready(Some(Ok(Frame::data(chunk))))
    }
    fn is_end_stream(&self) -> bool {
        self.ready.is_none() && self.fetching.is_none() && self.next >= self.end
    }
    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.charged - self.sent)
    }
}

impl Drop for Streamed {
    fn drop(&mut self) {
        if self.sent < self.charged
            && let Some(refund) = self.refund.take()
        {
            refund(self.charged - self.sent);
        }
    }
}

// The bytes a Range header asks for in a file of `size` bytes, as (first, last + 1): Some(None) when none
// of them are in the file (416), None when the header is missing, malformed or asks for several ranges,
// which gets the whole file.
fn byte_range(header: Option<&str>, size: u64) -> Option<Option<(u64, u64)>> {
    let spec = header?.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || size == 0 {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    let num = |t: &str| t.bytes().all(|c| c.is_ascii_digit()).then(|| t.parse::<u64>().ok()).flatten();
    if a.is_empty() {
        // The last n bytes.
        let n = num(b)?;
        return Some((n > 0).then(|| (size.saturating_sub(n), size)));
    }
    let first = num(a)?;
    let last = if b.is_empty() { u64::MAX } else { num(b)? };
    if last < first {
        return None;
    }
    Some((first < size).then(|| (first, last.min(size - 1) + 1)))
}

// GET /api/files/<id>: the file's bytes, sent through this server from the store, so every byte counts
// against the person's daily download allowance (charged before the first byte; what a client that goes
// away never got is given back) and, on a service, the workspace's transfer. One Range of bytes
// is honored (206), and charged alone. With ?inline=1, an image or PDF is sent to show rather than save:
// the web view's images and PDFs, for a signed-in request only, never a signed link, which works for
// anyone it reaches.
pub async fn download(s: &Arc<Server>, req: &Req, id: i64) -> R<Response> {
    let ws = s.ws.clone();
    let holder = download_holder(&ws, req, id);
    let signed = holder.is_some();
    if !signed && crate::http::from_another_site(req) {
        return fail(OPEN_IN_PRATTLE, 403);
    }
    let me = if let Some(holder) = holder {
        let w = ws.clone();
        blocking(move || w.db.read(|c| w.member(c, holder as i64))).await?
    } else {
        authenticate(s, req, true).await?
    };
    let Some(me) = me.filter(|m| m.revoked_at.is_none()) else { return fail("Not signed in or token revoked.", 401) };
    s.ws.standing(&me, &s.base_url(req))?;
    if me.person.pending {
        return fail(format!("An owner of {} needs to approve you first.", s.ws.name), 403);
    }
    touch(s, &me, None).await?;
    let (inline, range, w) = (!signed && req.param("inline").as_deref() == Some("1"), req.header("range").filter(|_| req.header("if-range").is_none()), ws.clone());
    let who = me.clone();
    let (file, sending) = blocking(move || {
        let found = ws.db.read(|c| ws.file(c, id))?.filter(|f| f.ready && !f.deleted);
        let Some(file) = found else { return fail("File not found, or it was removed.", 404) };
        if !signed && !ws.db.read(|c| ws.can_read_file(c, &me, &file))? {
            return fail("File not found, or it was removed.", 404);
        }
        let size = file.size.max(0) as u64;
        let (from, to, partial) = match byte_range(range.as_deref(), size) {
            None => (0, size, false),
            Some(Some((from, to))) => (from, to, true),
            Some(None) => return Ok((file, None)),
        };
        // The first chunk before anything is charged, so a missing object is a 404 that costs nothing.
        let Some(first) = blob::get_range(ws.db.id(), id, from, CHUNK.min((to - from) as usize))? else { return fail("File not found, or it was removed.", 404) };
        ws.db.write(|c| tx(c, || ws.charge_download(c, &me, (to - from) as i64)))?;
        Ok((file, Some((first, from, to, partial))))
    })
    .await?;
    let Some((first, from, to, partial)) = sending else {
        let headers = [("content-range", format!("bytes */{}", file.size)), ("content-length", "0".into())];
        return Ok(response(416, &headers, Body::empty()));
    };
    let shown = if inline { inline_type(&file) } else { None };
    let body = Streamed {
        workspace: w.db.id(),
        file: id,
        next: from + first.len() as u64,
        ready: (!first.is_empty()).then(|| Bytes::from(first)),
        fetching: None,
        end: to,
        sent: 0,
        charged: to - from,
        refund: Some(refunder(&w, who)),
    };
    let name: String = file.name.chars().map(|c| if c == ' ' || (c.is_ascii_graphic() && c != '"' && c != '\\') { c } else { '_' }).collect();
    let disposition = format!("{}; filename=\"{name}\"", if shown.is_some() { "inline" } else { "attachment" });
    let mut headers = vec![
        ("content-type", shown.unwrap_or(content_type(&file)).to_string()),
        ("content-disposition", disposition),
        ("content-length", (to - from).to_string()),
        ("accept-ranges", "bytes".into()),
        // Files never change, so a browser keeps an image it showed rather than fetching it again.
        ("cache-control", if shown.is_some() { "private, max-age=86400".into() } else { "no-store".into() }),
    ];
    // An inline PDF goes without the sandbox: Safari shows a sandboxed PDF as a blank page, and Chrome 158
    // shows it without applying the sandbox (the document keeps this origin). Only the web view asks for one,
    // and X-Frame-Options keeps other sites from framing it. Inline views from a separate cookieless domain
    // would cover PDFs too.
    if shown != Some("application/pdf") {
        headers.push(("content-security-policy", "sandbox".into()));
    }
    if partial {
        headers.push(("content-range", format!("bytes {from}-{}/{}", to - 1, file.size)));
    }
    Ok(response(if partial { 206 } else { 200 }, &headers, Body::new(body)))
}

// Gives back a download's unsent bytes, on a blocking thread.
fn refunder(ws: &Arc<Workspace>, me: Member) -> Box<dyn FnOnce(u64) + Send> {
    let (ws, day) = (ws.clone(), js::day_of(js::now_ms()));
    Box::new(move |unsent| {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        rt.spawn_blocking(move || {
            let done = ws.db.write(|c| ws.refund_download(c, &me, &day, unsent as i64));
            if let Err(e) = done {
                eprintln!("Giving back {unsent} unsent download bytes failed: {}", e.msg);
            }
        });
    })
}

// The type an image or PDF shows inline under; None for anything else, which is only ever an attachment.
fn inline_type(f: &FileRow) -> Option<&'static str> {
    match kind_of(&f.name, &f.kind) {
        Kind::Image(ct) | Kind::Pdf(ct) => Some(ct),
        _ => None,
    }
}

fn content_type(f: &FileRow) -> &'static str {
    if f.kind == "text" { "text/plain; charset=utf-8" } else { "application/octet-stream" }
}

// How much of a text file the viewer gets whole; a longer one shows its first and last lines, read from
// this much at each end.
const VIEW_TEXT_BYTES: usize = 1 << 20;
const VIEW_END_BYTES: usize = 256 << 10;

// GET /api/files/<id>/view: what the web view needs to show a file. Images and PDFs get a link to the
// download that displays inline, which the web view's session fetches and the download charges, text
// files up to 1 MB whole and longer ones their first and last lines (gap names the line that marks
// what's left out), anything else nothing (the web view downloads it).
// For signed-in members and tokens only, with the download's checks; text handed out counts against the
// daily download allowance and, through the body, the transfer meter.
pub async fn view(s: &Arc<Server>, req: &Req, id: i64) -> R<Response> {
    if crate::http::from_another_site(req) {
        return fail(OPEN_IN_PRATTLE, 403);
    }
    let me = authenticate(s, req, true).await?.expect("required");
    s.ws.standing(&me, &s.base_url(req))?;
    if me.person.pending {
        return fail(format!("An owner of {} needs to approve you first.", s.ws.name), 403);
    }
    touch(s, &me, None).await?;
    let (ws, download) = (s.ws.clone(), format!("{}/api/files/{id}?inline=1", s.base_url(req)));
    let body = blocking(move || {
        let found = ws.db.read(|c| ws.file(c, id))?.filter(|f| f.ready && !f.deleted);
        let Some(file) = found else { return fail("File not found, or it was removed.", 404) };
        if !ws.db.read(|c| ws.can_read_file(c, &me, &file))? {
            return fail("File not found, or it was removed.", 404);
        }
        let (mut url, mut text, mut truncated, mut charged, mut gap) = (None, None, false, 0, Value::Null);
        let mut kind = kind_of(&file.name, &file.kind);
        match kind {
            Kind::Image(_) | Kind::Pdf(_) => url = Some(download),
            Kind::Text if file.size as usize > VIEW_TEXT_BYTES => {
                let size = file.size as usize;
                let (Some(start), Some(end)) = (blob::get(ws.db.id(), id, VIEW_END_BYTES)?, blob::get_from(ws.db.id(), id, size - VIEW_END_BYTES)?) else {
                    return fail("File not found, or it was removed.", 404);
                };
                let (end, from) = crate::core::whole_lines(&end, size - VIEW_END_BYTES);
                match (as_text(&start, true), as_text(end, false)) {
                    (Some(head), Some(tail)) => {
                        let (t, line, bytes) = crate::core::head_and_tail(&head, &tail, from, size, VIEW_END_BYTES);
                        charged = t.len() as i64;
                        gap = json!({ "line": line, "bytes": bytes });
                        (text, truncated) = (Some(t), true);
                    }
                    _ => kind = Kind::Other,
                }
            }
            Kind::Text => {
                let Some(bytes) = blob::get(ws.db.id(), id, VIEW_TEXT_BYTES)? else { return fail("File not found, or it was removed.", 404) };
                match as_text(&bytes, false) {
                    Some(t) => {
                        charged = bytes.len() as i64;
                        text = Some(t);
                    }
                    None => kind = Kind::Other,
                }
            }
            Kind::Other => {}
        }
        if charged > 0 {
            ws.db.write(|c| ws.charge_download(c, &me, charged))?;
        }
        let language = if matches!(kind, Kind::Text) { language(&file.name) } else { None };
        Ok(json!({ "name": file.name, "size": file.size, "kind": kind.name(), "url": url, "text": text, "truncated": truncated, "gap": gap, "language": language }))
    })
    .await?;
    Ok(json_res(200, &body, &[]))
}

#[derive(Debug, PartialEq)]
enum Kind {
    // With the content type to show it under.
    Image(&'static str),
    Pdf(&'static str),
    Text,
    Other,
}

impl Kind {
    fn name(&self) -> &'static str {
        match self {
            Kind::Image(_) => "image",
            Kind::Pdf(_) => "pdf",
            Kind::Text => "text",
            Kind::Other => "other",
        }
    }
}

// The extension in lowercase, or for a name without one, the whole name (Dockerfile, Makefile).
fn extension(name: &str) -> String {
    name.rsplit_once('.').map_or(name, |(_, e)| e).to_ascii_lowercase()
}

// By the file's name; a name the rules don't know is text if its upload had no NUL bytes (stored type
// "text"). Text still has to pass as_text. SVG and HTML are text: shown as source, never rendered.
fn kind_of(name: &str, stored: &str) -> Kind {
    match extension(name).as_str() {
        "png" => Kind::Image("image/png"),
        "jpg" | "jpeg" => Kind::Image("image/jpeg"),
        "gif" => Kind::Image("image/gif"),
        "webp" => Kind::Image("image/webp"),
        "pdf" => Kind::Pdf("application/pdf"),
        "txt" | "text" | "log" | "out" | "csv" | "tsv" => Kind::Text,
        _ if language(name).is_some() || stored == "text" => Kind::Text,
        _ => Kind::Other,
    }
}

// The language to color a text file as, by its name, in the names common syntax highlighters share.
// None for plain text.
fn language(name: &str) -> Option<&'static str> {
    Some(match extension(name).as_str() {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "jsx",
        "py" => "python",
        "rb" => "ruby",
        "go" => "go",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "cs" => "csharp",
        "php" => "php",
        "lua" => "lua",
        "sh" | "bash" | "zsh" => "bash",
        "ps1" => "powershell",
        "sql" => "sql",
        "tf" | "hcl" => "hcl",
        "json" | "jsonl" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "ini" | "cfg" | "conf" => "ini",
        "xml" | "svg" => "xml",
        "html" | "htm" => "html",
        "css" => "css",
        "scss" => "scss",
        "md" | "markdown" => "markdown",
        "diff" | "patch" => "diff",
        "dockerfile" => "dockerfile",
        "makefile" => "makefile",
        _ => return None,
    })
}

// The bytes as text: valid UTF-8 without NUL, allowing for a character cut off at the end of a read
// that stopped early.
fn as_text(bytes: &[u8], cut: bool) -> Option<String> {
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) if cut && e.error_len().is_none() => std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    (!text.contains('\0')).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_kinds() {
        assert_eq!(kind_of("chart.PNG", "binary"), Kind::Image("image/png"));
        assert_eq!(kind_of("a.gif", "text"), Kind::Image("image/gif"), "the name wins over the stored type");
        assert_eq!(kind_of("spec.pdf", "binary"), Kind::Pdf("application/pdf"));
        assert_eq!(kind_of("logo.svg", "text"), Kind::Text, "SVG is shown as source");
        assert_eq!(kind_of("page.html", "text"), Kind::Text);
        assert_eq!(kind_of("run.log", "binary"), Kind::Text, "as_text decides");
        assert_eq!(kind_of("Dockerfile", "text"), Kind::Text);
        assert_eq!(kind_of("notes", "text"), Kind::Text, "an unknown name whose upload had no NUL");
        assert_eq!(kind_of("trace.bin", "binary"), Kind::Other);
        assert_eq!(
            ["App.TSX", "Dockerfile", "Makefile", "notes.txt", "notes"].map(language),
            [Some("tsx"), Some("dockerfile"), Some("makefile"), None, None],
            "by the lowercase extension, or the whole name without one"
        );

        assert_eq!(as_text("héllo".as_bytes(), false).as_deref(), Some("héllo"));
        assert_eq!(as_text(&"héllo".as_bytes()[..2], true).as_deref(), Some("h"), "a character cut by the 1 MB limit is dropped");
        assert_eq!(as_text(&"héllo".as_bytes()[..2], false), None, "but not in a whole file");
        assert_eq!(as_text(b"a\0b", false), None);
        assert_eq!(as_text(&[0x66, 0xff, 0x66], true), None);
    }

    #[test]
    fn checks_text_in_pieces() {
        // `text` read `size` bytes at a time.
        let check = |text: &[u8], size: usize| {
            let mut at = 0;
            check_text(|| {
                let piece = text[at..(at + size).min(text.len())].to_vec();
                at += piece.len();
                Ok((!piece.is_empty()).then_some(piece))
            })
        };
        let key = format!("AKIA{}", "Z7QH2M4KXB6TN3VD");
        let lines = "ok\n".repeat(2 << 20);
        assert!(check(format!("{lines}key {key}\nok\n").as_bytes(), 1000).is_err(), "a key split across reads");
        assert!(check(format!("{}{key}", "a ".repeat(5 << 20)).as_bytes(), 1 << 20).is_err(), "at the end of a line past LONG_LINE");
        let name = format!("{lines}db_password:\n");
        assert!(check(format!("{name}  k7Vq2mX9pL4wR8tN\nok\n").as_bytes(), name.len()).is_err(), "a password on the line after its name, in the next read");
        let start = check(lines.as_bytes(), READ).expect("no secret");
        assert_eq!(start.len(), VIEW_TEXT_BYTES + 1, "the first 1 MB and one byte more");
        assert_eq!(check(b"short", 2).expect("no secret"), b"short");
        assert!(check(format!("x{key}x").as_bytes(), 3).is_ok(), "no word boundary, as in the whole text");
    }

    #[test]
    fn byte_ranges() {
        let r = |h: &str| byte_range(Some(h), 100);
        assert_eq!(r("bytes=10-19"), Some(Some((10, 20))));
        assert_eq!(r("bytes=90-"), Some(Some((90, 100))));
        assert_eq!(r("bytes=90-500"), Some(Some((90, 100))), "an end past the file stops at it");
        assert_eq!(r("bytes=-10"), Some(Some((90, 100))), "the last 10 bytes");
        assert_eq!(r("bytes=-500"), Some(Some((0, 100))));
        assert_eq!(r("bytes=100-"), Some(None), "nothing in the file: 416");
        assert_eq!(r("bytes=-0"), Some(None));
        for whole in ["bytes=0-1,5-9", "bytes=9-1", "bytes=+1-2", "bytes=a-", "bytes=-", "bytes=1", "items=0-1"] {
            assert_eq!(r(whole), None, "{whole} gets the whole file");
        }
        assert_eq!(byte_range(None, 100), None);
        assert_eq!(byte_range(Some("bytes=0-1"), 0), None, "an empty file is sent whole");
    }
}
