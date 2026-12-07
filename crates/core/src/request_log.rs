// The request log: one JSON line per HTTP request in $PRATTLE_DATA/logs/requests-YYYY-MM-DD.jsonl
// (UTC day), one log per process; on a service, on stdout instead, where the platform collects it.
// PRATTLE_REQUEST_LOG_DAYS (default 30) is how long a day's file is kept; 0 stops writing it, in
// either place. It never holds tokens, cookies, Authorization headers or customer content: query
// strings are dropped except for a few keys that carry neither, and anything shaped like a Prattle
// token in a path is masked. Requests a limit refused are logged at most once a minute per network,
// with a count of those left out (refused_line).
use crate::core::DAY;
use crate::http::Req;
use crate::js;
use regex::Regex;
use serde_json::json;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const DEFAULT_DAYS: f64 = 30.0;
// Query keys kept: paging, filters and where a visitor came from. Search text (q), OAuth codes and
// state, and download signatures are never among them.
const KEEP: [&str; 5] = ["ref", "before", "since", "limit", "status"];
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(prattle|swr|swc|inv|con|iv)_[A-Za-z0-9_.-]+").expect("token pattern"));

struct Settings {
    dir: PathBuf,
    // Days a file is kept: the setting, or the default when writing is off, so old files still go.
    days: f64,
    write: bool,
    // On a service: lines go to stdout, and a token in a path loses its prefix too, since a service
    // server's output must never show one.
    stdout: bool,
}

static SETTINGS: LazyLock<Settings> = LazyLock::new(|| {
    let raw = std::env::var("PRATTLE_REQUEST_LOG_DAYS").unwrap_or_default();
    let mut days = if raw.trim().is_empty() { DEFAULT_DAYS } else { js::parse_number(&raw) };
    if !days.is_finite() || days < 0.0 {
        eprintln!("PRATTLE_REQUEST_LOG_DAYS must be 0 (off) or a number of days; using {DEFAULT_DAYS}.");
        days = DEFAULT_DAYS;
    }
    let data = js::resolve(&std::env::var("PRATTLE_DATA").unwrap_or_else(|_| "prattle-data".into()));
    let stdout = crate::ext::hooks().log_to_stdout();
    Settings { dir: data.join("logs"), days: if days > 0.0 { days } else { DEFAULT_DAYS }, write: days > 0.0, stdout }
});

// Requests hand their line to a writer thread, so a request never waits on the disk. If the disk
// falls far behind, lines are dropped rather than slowing requests down.
static WRITER: LazyLock<Option<SyncSender<(i64, String)>>> = LazyLock::new(|| {
    if !SETTINGS.write {
        return None;
    }
    let (tx, rx) = sync_channel(1 << 16);
    std::thread::Builder::new().name("request-log".into()).spawn(move || write_lines(rx)).ok().map(|_| tx)
});

// Lines handed to the writer and not yet flushed to the file.
static QUEUED: AtomicUsize = AtomicUsize::new(0);

fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

// Records one request. `started` is when it arrived (its deadline less the request timeout); for a
// live stream, the time is until it opened. A request a limit `refused` has its line sampled per
// network (refused_line). An MCP tool call's line adds the tool and its outcome (mcp::outcome).
pub fn record(req: &Req, started: Instant, refused: bool, status: u16, call: Option<&crate::mcp::ToolCall>) {
    let Some(writer) = WRITER.as_ref() else { return };
    let now = js::now_ms();
    let dropped = if refused {
        match refused_line(&req.net(), status, now) {
            Some(dropped) => dropped,
            None => return,
        }
    } else {
        0
    };
    if SWEPT.load(Relaxed) + MINUTE <= now {
        sweep(now);
    }
    let header = |name: &str| req.headers.get(name).map(|v| clip(&String::from_utf8_lossy(v.as_bytes()), 256));
    let kept: Vec<(&str, String)> = req.query.iter().filter(|(k, _)| KEEP.contains(&k.as_str())).map(|(k, v)| (k.as_str(), clip(v, 64))).collect();
    let mut target = TOKEN.replace_all(&clip(&req.path, 512), if SETTINGS.stdout { "[token]" } else { "${1}_hidden" }).into_owned();
    if !kept.is_empty() {
        target.push('?');
        target.push_str(&url::form_urlencoded::Serializer::new(String::new()).extend_pairs(kept).finish());
    }
    let ms = (started.elapsed().as_secs_f64() * 10_000.0).round() / 10.0;
    let mut line = json!({ "time": js::iso(now), "ip": req.ip, "method": req.method.as_str(), "host": header("host"), "path": target, "status": status, "ms": ms, "user_agent": header("user-agent") });
    if let Some(call) = call {
        (line["tool"], line["outcome"]) = (json!(call.tool), json!(call.outcome));
    }
    if dropped > 0 {
        line["dropped"] = json!(dropped);
    }
    send(writer, now, line.to_string());
}

fn send(writer: &SyncSender<(i64, String)>, now: i64, line: String) {
    QUEUED.fetch_add(1, Relaxed);
    if writer.try_send((now, line)).is_err() {
        QUEUED.fetch_sub(1, Relaxed);
    }
}

// Refused requests are logged at most once a minute per network, so a flood from one network doesn't
// fill the log: each network's minute (its start, the refused requests left out of the log since its
// line, and the last one's status). Past MAX_NETWORKS networks at once, refused requests are all logged.
const MINUTE: i64 = 60_000;
const MAX_NETWORKS: usize = 100_000;
type Minutes = HashMap<String, (i64, u64, u16)>;
static REFUSED: LazyLock<Mutex<Minutes>> = LazyLock::new(Mutex::default);
static SWEPT: AtomicI64 = AtomicI64::new(0);

// Whether a refused request's line is written: Some(how many from its network were left out in the
// minute before), or None when its network's minute already has a line.
fn refused_line(net: &str, status: u16, now: i64) -> Option<u64> {
    let mut nets = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = nets.get_mut(net) {
        if now - e.0 < MINUTE {
            e.1 += 1;
            e.2 = status;
            return None;
        }
        return Some(std::mem::replace(e, (now, 0, status)).1);
    }
    if nets.len() < MAX_NETWORKS {
        nets.insert(net.to_string(), (now, 0, status));
    }
    Some(0)
}

// Once a minute: a line for each network whose minute ended with requests left out and no refused
// request since to carry the count, and its entry goes.
fn sweep(now: i64) {
    SWEPT.store(now, Relaxed);
    let mut ended = Vec::new();
    REFUSED.lock().unwrap_or_else(|e| e.into_inner()).retain(|net, (start, dropped, status)| {
        let live = now - *start < MINUTE;
        if !live && *dropped > 0 {
            ended.push(json!({ "time": js::iso(now), "network": net, "status": *status, "dropped": *dropped }).to_string());
        }
        live
    });
    if let Some(writer) = WRITER.as_ref() {
        for line in ended {
            send(writer, now, line);
        }
    }
}

// Waits, up to 2 seconds, for the lines already recorded to reach the file: for a server that's stopping.
pub fn flush() {
    let until = Instant::now() + Duration::from_secs(2);
    while QUEUED.load(Relaxed) > 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
}

// The writer thread: appends to the day's file, or stdout, flushing whenever the queue is empty.
fn write_lines(rx: Receiver<(i64, String)>) {
    if SETTINGS.stdout {
        while let Ok(first) = rx.recv() {
            let mut lines = 0;
            let mut out = std::io::stdout().lock();
            for (_, line) in std::iter::once(first).chain(rx.try_iter()) {
                lines += 1;
                let _ = writeln!(out, "{line}");
            }
            let _ = out.flush();
            drop(out);
            QUEUED.fetch_sub(lines, Relaxed);
        }
        return;
    }
    let mut day = String::new();
    let mut file: Option<BufWriter<File>> = None;
    while let Ok(first) = rx.recv() {
        let mut lines = 0;
        for (now, line) in std::iter::once(first).chain(rx.try_iter()) {
            lines += 1;
            let today = js::day_of(now);
            if today != day {
                file = open(&today);
                day = today;
                prune_at(now);
            }
            if let Some(f) = file.as_mut()
                && writeln!(f, "{line}").is_err()
            {
                file = None;
            }
        }
        if let Some(f) = file.as_mut()
            && f.flush().is_err()
        {
            file = None;
        }
        QUEUED.fetch_sub(lines, Relaxed);
    }
}

fn open(day: &str) -> Option<BufWriter<File>> {
    let path = SETTINGS.dir.join(format!("requests-{day}.jsonl"));
    let opened = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&SETTINGS.dir).and_then(|_| OpenOptions::new().create(true).append(true).mode(0o600).open(&path));
    match opened {
        Ok(f) => Some(BufWriter::new(f)),
        Err(e) => {
            eprintln!("Request log {}: {e}", path.display());
            None
        }
    }
}

// Deletes request logs older than the setting. Runs at each day's first request and from the
// periodic cleanup, so an idle server still deletes them.
pub fn prune() {
    prune_at(js::now_ms());
}

// A day's file goes once that day began more than `days` ago, so no entry is kept longer than that.
fn prune_at(now: i64) {
    let cutoff = js::day_of(now - (SETTINGS.days * DAY as f64) as i64);
    let today = js::day_of(now);
    let Ok(entries) = std::fs::read_dir(&SETTINGS.dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(day) = name.strip_prefix("requests-").and_then(|n| n.strip_suffix(".jsonl")) else { continue };
        if day.len() == 10 && day <= cutoff.as_str() && day != today {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A network's first refused request in a minute gets a line; the rest are counted, and the first
    // line after the minute carries the count.
    #[test]
    fn refused_lines_once_a_minute_per_network() {
        let (a, b) = ("test:refused-a", "test:refused-b");
        assert_eq!(refused_line(a, 429, 0), Some(0));
        assert_eq!([refused_line(a, 429, 1), refused_line(a, 503, MINUTE - 1)], [None, None]);
        assert_eq!(refused_line(b, 429, 1), Some(0), "each network has its own minute");
        assert_eq!(refused_line(a, 429, MINUTE), Some(2));
        assert_eq!(refused_line(a, 429, MINUTE + 1), None);
    }
}
