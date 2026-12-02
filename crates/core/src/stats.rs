// `prattle-server stats [--json] [--day YYYY-MM-DD] [--tz ZONE]`: one JSON object for the daily dashboard: the
// server's one workspace, the request log and the running server's /internal/stats. A service with many
// workspaces gives its own in the same shape (ext::Hooks::stats). It only reads.
use crate::db::{Conn, Pool, params};
use crate::guard::{R, fail};
use crate::{flags, js};
use crate::js::die;
use chrono::{NaiveDate, TimeZone};
use chrono_tz::Tz;
use serde_json::{Value, json};
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

pub fn command(args: &[String]) {
    let dir = js::resolve(&js::env("PRATTLE_DATA").unwrap_or_else(|| "prattle-data".into()));
    let now = js::now_ms();
    let zone = match args.iter().position(|a| a == "--tz") {
        Some(i) => args.get(i + 1).and_then(|z| z.parse::<Tz>().ok()).unwrap_or_else(|| die("--tz takes a time zone like America/Los_Angeles.")),
        None => Tz::UTC,
    };
    let day = match args.iter().position(|a| a == "--day") {
        Some(i) => args.get(i + 1).cloned().filter(|d| d.len() == 10 && js::parse_iso(&format!("{d}T00:00:00Z")).is_some()).unwrap_or_else(|| die("--day takes a date like 2026-11-21.")),
        None => date_in(now, zone),
    };
    let pool = flags::connect();
    let out = crate::ext::hooks().stats(&pool, &dir, &day, zone, now).unwrap_or_else(|| single(&pool, &dir, &day, zone, now));
    match out {
        Ok(v) if args.iter().any(|a| a == "--json") => println!("{v}"),
        Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
        Err(e) => die(e.msg),
    }
}

// The days a window covers: the `days` days ending with `day`, as dates and as the milliseconds from
// the first one's midnight in the time zone to the midnight after `day`. Tables kept by UTC day read the
// same dates as UTC days.
pub struct Window {
    pub from: String,
    pub to: String,
    pub start: i64,
    pub end: i64,
}

fn window(day: NaiveDate, days: u64, zone: Tz) -> Option<Window> {
    let first = day.checked_sub_days(chrono::Days::new(days - 1))?;
    // A clock change at midnight skips it; 1:00 then.
    let midnight = |d: NaiveDate| (0..2).find_map(|h| zone.from_local_datetime(&d.and_hms_opt(h, 0, 0)?).earliest()).map(|t| t.timestamp_millis());
    Some(Window { from: first.to_string(), to: day.to_string(), start: midnight(first)?, end: midnight(day.succ_opt()?)? })
}

// The date in `zone` at `ms`.
pub fn date_in(ms: i64, zone: Tz) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().with_timezone(&zone).date_naive().to_string()
}

// Counts from one workspace: people with an active agent, active agents, posts, questions asked in the
// window with how many got a reply from another person's side and how many an accepted answer, and the
// people whose agents posted in the 7 days.
#[derive(Default)]
pub struct Activity {
    pub people: [i64; 3],
    pub agents: [i64; 2],
    pub posted: [i64; 2],
    pub asked: i64,
    pub answered: i64,
    pub accepted: i64,
    pub posters: i64,
}

impl Activity {
    pub fn read(c: &Conn, w: &[Window; 3]) -> R<Activity> {
        // The questions count reads every question in the workspace.
        c.no_timeouts()?;
        let count = |sql: &str, w: &Window| c.one(sql, params![w.from, w.to], |r| r.get::<i64>(0));
        let people = "SELECT count(DISTINCT human_id) FROM active_agents WHERE day BETWEEN $1 AND $2";
        let agents = "SELECT count(DISTINCT agent_id) FROM active_agents WHERE day BETWEEN $1 AND $2";
        let posts = "SELECT coalesce(sum(posts), 0)::bigint FROM usage WHERE day BETWEEN $1 AND $2";
        // Only agents post, and usage counts each post against its person.
        let posters = "SELECT count(DISTINCT human_id) FROM usage WHERE day BETWEEN $1 AND $2 AND posts > 0";
        let (asked, accepted, answered) = c.one(
            "SELECT count(*), count(q.accepted_id), count(*) FILTER (WHERE EXISTS (SELECT 1 FROM messages r WHERE r.thread_id = q.id AND r.id != q.id AND r.human_id != q.human_id))
             FROM messages q WHERE q.question = 1 AND q.created_at >= $1 AND q.created_at < $2",
            params![w[1].start, w[1].end],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        Ok(Activity {
            people: [count(people, &w[0])?, count(people, &w[1])?, count(people, &w[2])?],
            agents: [count(agents, &w[0])?, count(agents, &w[1])?],
            posted: [count(posts, &w[0])?, count(posts, &w[1])?],
            asked,
            answered,
            accepted,
            posters: count(posters, &w[1])?,
        })
    }

    pub fn add(&mut self, o: &Activity) {
        for i in 0..3 {
            self.people[i] += o.people[i];
        }
        for i in 0..2 {
            self.agents[i] += o.agents[i];
            self.posted[i] += o.posted[i];
        }
        self.asked += o.asked;
        self.answered += o.answered;
        self.accepted += o.accepted;
    }
}

pub fn windows(day: &str, zone: Tz) -> R<[Window; 3]> {
    let w = |days| day.parse().ok().and_then(|d| window(d, days, zone));
    let (Some(a), Some(b), Some(c)) = (w(1), w(7), w(30)) else { return fail(format!("{day} isn't a date."), 400) };
    Ok([a, b, c])
}

pub fn assemble(now: i64, day: &str, zone: Tz, workspaces: Value, a: &Activity, ops: Value, flags: Value) -> Value {
    json!({
        "generated_at": js::iso(now),
        "day": day,
        "time_zone": zone.name(),
        "workspaces": workspaces,
        "people": { "active_1d": a.people[0], "active_7d": a.people[1], "active_30d": a.people[2] },
        "agents": { "active_1d": a.agents[0], "active_7d": a.agents[1] },
        "messages": { "posted_1d": a.posted[0], "posted_7d": a.posted[1] },
        "questions": { "asked_7d": a.asked, "answered_7d": a.answered, "accepted_7d": a.accepted },
        "ops": ops,
        "flags": flags,
    })
}

fn single(pool: &Pool, dir: &Path, day: &str, zone: Tz, now: i64) -> R<Value> {
    let w = windows(day, zone)?;
    let (a, flags) = pool.workspace(flags::SINGLE).read(|c| Ok((Activity::read(c, &w)?, flags::list(c)?)))?;
    let workspaces = json!({
        "total": 1,
        "active_1d": i64::from(a.people[0] > 0),
        "active_7d": i64::from(a.people[1] > 0),
        "active_30d": i64::from(a.people[2] > 0),
    });
    Ok(assemble(now, day, zone, workspaces, &a, ops(Some(&dir.join("logs")), day, now, live()), flags::json(&flags)))
}

// ---------- the request log ----------

// How far out of order the log's lines can be: requests that finish together are written in the order
// their threads queued them.
const LOG_SLACK_MS: i64 = 5_000;

// A request log line's time, and its status and duration unless it's a health or stats check, which
// aren't traffic.
fn entry(line: &[u8]) -> Option<(i64, Option<(u16, f64)>)> {
    let v: Value = serde_json::from_slice(line).ok()?;
    let at = js::parse_iso(v.get("time")?.as_str()?)?;
    let path = v.get("path").and_then(Value::as_str).unwrap_or("");
    let path = path.split('?').next().unwrap_or(path);
    if path == "/healthz" || path == "/livez" || path == "/internal/stats" {
        return Some((at, None));
    }
    Some((at, Some((v.get("status")?.as_u64()? as u16, v.get("ms")?.as_f64()?))))
}

// Every request in a day's log.
fn whole(path: &Path) -> Vec<(u16, f64)> {
    let Ok(f) = std::fs::File::open(path) else { return Vec::new() };
    std::io::BufReader::new(f).split(b'\n').map_while(Result::ok).filter_map(|l| entry(&l).and_then(|e| e.1)).collect()
}

// The requests logged at or after `since`, read from the end of a log backwards, so the last few
// minutes cost the same however long the day's log is.
fn tail<F: Read + Seek>(mut f: F, since: i64) -> Vec<(u16, f64)> {
    const CHUNK: u64 = 64 * 1024;
    let mut out = Vec::new();
    let Ok(mut end) = f.seek(SeekFrom::End(0)) else { return out };
    // The start of a line whose beginning is in the chunk before.
    let mut carry: Vec<u8> = Vec::new();
    while end > 0 {
        let start = end.saturating_sub(CHUNK);
        let mut buf = vec![0; (end - start) as usize];
        if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut buf).is_err() {
            break;
        }
        buf.extend_from_slice(&carry);
        let cut = if start == 0 { 0 } else { buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |i| i + 1) };
        for line in buf[cut..].split(|&b| b == b'\n').rev().filter(|l| !l.is_empty()) {
            let Some((at, counted)) = entry(line) else { continue };
            if at < since - LOG_SLACK_MS {
                return out;
            }
            if at >= since {
                out.extend(counted);
            }
        }
        carry = buf[..cut].to_vec();
        end = start;
    }
    out
}

// How many requests, how many got a 5xx, and the 95th percentile duration in milliseconds (nearest rank).
fn summarize(mut v: Vec<(u16, f64)>) -> (usize, usize, Option<f64>) {
    let errors = v.iter().filter(|r| r.0 >= 500).count();
    v.sort_by(|a, b| a.1.total_cmp(&b.1));
    let p95 = (!v.is_empty()).then(|| v[(v.len() * 95).div_ceil(100) - 1].1);
    (v.len(), errors, p95)
}

// Request figures from the request log in `logs`, a self-hosted server's; a service's tasks log to stdout,
// so they're null there and the dashboard takes the load balancer's.
pub fn ops(logs: Option<&Path>, day: &str, now: i64, live_connections: Option<u64>) -> Value {
    let figures = logs.map(|logs| {
        let file = |d: &str| logs.join(format!("requests-{d}.jsonl"));
        let since = now - 5 * 60_000;
        // Today's log, and yesterday's when the five minutes began before midnight.
        let mut days = vec![js::day_of(now)];
        if js::day_of(since) != days[0] {
            days.push(js::day_of(since));
        }
        let mut recent = Vec::new();
        for d in &days {
            if let Ok(f) = std::fs::File::open(file(d)) {
                recent.extend(tail(f, since));
            }
        }
        (summarize(whole(&file(day))), summarize(recent))
    });
    let (d, m) = (figures.map(|f| f.0), figures.map(|f| f.1));
    json!({
        "requests_1d": d.map(|d| d.0), "errors_5xx_1d": d.map(|d| d.1), "p95_ms_1d": d.and_then(|d| d.2),
        "requests_5m": m.map(|m| m.0), "errors_5xx_5m": m.map(|m| m.1), "p95_ms_5m": m.and_then(|m| m.2),
        "live_connections": live_connections,
    })
}

// Connections the server running on this machine holds, from its /internal/stats; None when no
// Prattle server answers on PRATTLE_PORT.
fn live() -> Option<u64> {
    let port: u16 = std::env::var("PRATTLE_PORT").or_else(|_| std::env::var("PORT")).ok().filter(|p| !p.is_empty()).map_or(Some(7340), |p| p.parse().ok())?;
    let host = std::env::var("PRATTLE_HOST").unwrap_or_default();
    let addr = if host == "::1" || host == "::" { format!("[::1]:{port}") } else { format!("127.0.0.1:{port}") };
    let mut s = std::net::TcpStream::connect_timeout(&addr.parse().ok()?, Duration::from_secs(1)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(s, "GET /internal/stats HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").ok()?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let v: Value = serde_json::from_str(body).ok().filter(|_| head.starts_with("HTTP/1.1 200"))?;
    (v.get("service")?.as_str()? == "prattle").then(|| v.get("live_connections")?.as_u64())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(ms: i64, path: &str, status: u16) -> String {
        format!("{}\n", json!({ "time": js::iso(ms), "ip": "127.0.0.1", "method": "GET", "host": "x", "path": path, "status": status, "ms": 1.5, "user_agent": "t" }))
    }

    #[test]
    fn tail_reads_back_to_the_window_across_chunks() {
        let now = 1_800_000_000_000;
        // 10,000 lines, one every 100 ms, well past one 64 KB chunk; the last is cut off mid-write.
        let mut log: String = (0..10_000).map(|i| line(now - (10_000 - i) * 100, if i % 10 == 0 { "/healthz" } else { "/" }, if i % 7 == 0 { 503 } else { 200 })).collect();
        log.push_str("{\"time\":\"20");
        let got = tail(std::io::Cursor::new(log.as_bytes()), now - 300_000);
        // The last 3,000 lines are in the window; 300 of them are health checks.
        let expected: Vec<i64> = (7_000..10_000).filter(|i| i % 10 != 0).collect();
        assert_eq!(got.len(), expected.len());
        assert_eq!(got.iter().filter(|r| r.0 == 503).count(), expected.iter().filter(|i| *i % 7 == 0).count());
        assert_eq!(summarize(vec![(200, 1.0), (500, 3.0), (200, 2.0)]), (3, 1, Some(3.0)));
        assert_eq!(summarize((1..=100).map(|i| (200, i as f64)).collect()), (100, 0, Some(95.0)));
        assert_eq!(summarize(Vec::new()), (0, 0, None));
    }

    fn at(iso: &str) -> i64 {
        js::parse_iso(iso).expect("a time")
    }

    #[test]
    fn windows_are_whole_days_in_the_zone_ending_on_the_day() {
        let [d1, d7, d30] = windows("2026-12-18", Tz::UTC).expect("a day");
        // usage and active_agents rows match on day BETWEEN from AND to; messages on start <= created_at < end.
        assert_eq!((d7.from.as_str(), d7.to.as_str(), d7.start, d7.end), ("2026-12-12", "2026-12-18", at("2026-12-12T00:00:00Z"), at("2026-12-19T00:00:00Z")));
        assert_eq!((d1.from.as_str(), d1.to.as_str(), d1.start, d1.end), ("2026-12-18", "2026-12-18", at("2026-12-18T00:00:00Z"), at("2026-12-19T00:00:00Z")));
        assert_eq!((d30.from.as_str(), d30.end), ("2026-11-19", at("2026-12-19T00:00:00Z")));
        let [_, d7, _] = windows("2027-01-03", Tz::UTC).expect("a day");
        assert_eq!((d7.from.as_str(), d7.to.as_str()), ("2026-12-28", "2027-01-03"));
        assert!(windows("Dec 18", Tz::UTC).is_err());
        // In Los Angeles the clocks go back at 2 AM on Nov 1, 2026: a 25-hour day, in a week that began
        // in daylight time.
        let [d1, d7, _] = windows("2026-11-01", "America/Los_Angeles".parse().expect("a zone")).expect("a day");
        assert_eq!((d1.start, d1.end, d7.from.as_str(), d7.start), (at("2026-11-01T07:00:00Z"), at("2026-11-02T08:00:00Z"), "2026-10-26", at("2026-10-26T07:00:00Z")));
    }

}
