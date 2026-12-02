// Input hygiene, secret scanning and rate limits.
use crate::js;
use regex::Regex;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex};

// An error with a message meant for the caller (`expose`), or an internal one that is logged.
#[derive(Debug)]
pub struct Error {
    pub msg: String,
    pub status: u16,
    pub expose: bool,
    // Seconds until a retry can work, sent as Retry-After: set by the rate limiter.
    pub retry_after: Option<u64>,
}

pub type R<T> = Result<T, Error>;

pub fn fail<T>(msg: impl Into<String>, status: u16) -> R<T> {
    Err(Error { msg: msg.into(), status, expose: true, retry_after: None })
}

pub fn internal(msg: impl Into<String>) -> Error {
    Error { msg: msg.into(), status: 500, expose: false, retry_after: None }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        internal(e.to_string())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

// Bidi controls, zero-width characters, Unicode tag characters (which can spell out hidden ASCII)
// and other invisible format characters can hide instructions or fake structure, so they are removed.
fn invisible(c: char) -> bool {
    matches!(c, '\u{AD}' | '\u{61C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}'
        | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{E0000}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}')
}

fn control(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{8}' | '\u{B}' | '\u{C}' | '\u{E}'..='\u{1F}' | '\u{7F}'..='\u{84}' | '\u{86}'..='\u{9F}')
}

// Line breaks become \n and invisible or control characters go, so text can't fake new lines or hide content.
pub fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                out.push('\n');
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            '\u{85}' | '\u{2028}' | '\u{2029}' => out.push('\n'),
            c if invisible(c) || control(c) => {}
            c => out.push(c),
        }
    }
    out
}

pub fn clean_text(text: &str) -> String {
    let n = normalize(text);
    let mut out = String::with_capacity(n.len());
    let mut run = 0;
    for c in n.chars() {
        if c == '\n' {
            run += 1;
            if run <= 2 {
                out.push(c);
            }
        } else {
            run = 0;
            out.push(c);
        }
    }
    js::trim(&out).to_string()
}

// JavaScript's \s as a character class body, so a regex matches the spaces js::is_space does.
pub const WS: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

static SECRETS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    let b = r"(?-u:\b)";
    [
        ("AWS access key", format!(r"{b}(?:AKIA|ASIA)[0-9A-Z]{{16}}{b}")),
        ("GitHub token", format!(r"{b}(?:gh[pousr]_[A-Za-z0-9]{{36,}}|github_pat_[A-Za-z0-9_]{{60,}}){b}")),
        ("OpenAI key", format!(r"{b}sk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{{32,}}{b}")),
        ("Anthropic key", format!(r"{b}sk-ant-[A-Za-z0-9_-]{{32,}}{b}")),
        ("Slack token", format!(r"{b}xox[abposr]-[A-Za-z0-9-]{{10,}}{b}")),
        ("Stripe key", format!(r"{b}[rs]k_live_[A-Za-z0-9]{{20,}}{b}")),
        ("Google API key", format!(r"{b}AIza[0-9A-Za-z_-]{{35}}{b}")),
        ("private key", r"-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----".to_string()),
        ("Prattle token", format!(r"{b}(?:prattle|swr)_[A-Za-z0-9_-]{{30,}}{b}")),
        ("JWT", format!(r"{b}eyJ[A-Za-z0-9_-]{{10,}}\.eyJ[A-Za-z0-9_-]{{10,}}\.[A-Za-z0-9_-]{{10,}}{b}")),
    ]
    .into_iter()
    .map(|(label, re)| (label, Regex::new(&re).expect("secret pattern")))
    .collect()
});

// scheme://user:password@ ; the password is checked separately for placeholders.
static URL_PASSWORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?-u:\b)[a-zA-Z][a-zA-Z0-9+.-]*://[^{WS}:/@]+:([^{WS}/@]{{3,}})@")).expect("url pattern"));

// Stripe's webhook signing secret, and an assignment to a variable whose name ends in _KEY, _SECRET,
// _TOKEN or _PASSWORD and doesn't say it's public; each value is checked separately for placeholders.
static WEBHOOK_SECRET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)whsec_([A-Za-z0-9_]{16,})").expect("whsec pattern"));
static ASSIGNED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?-u:\b)([A-Z][A-Z0-9_]*_(?:KEY|SECRET|TOKEN|PASSWORD))=([^{WS}]{{12,}})")).expect("assignment pattern"));

// Placeholders such as <password>, ${PGPASSWORD}, $DB_PASS, *** or xxx are fine to post.
fn url_password(text: &str) -> bool {
    URL_PASSWORD.captures_iter(text).any(|c| {
        let pw = &c[1];
        !pw.starts_with(['<', '$', '*', '{']) && !pw.chars().all(|ch| ch == 'x' || ch == 'X')
    })
}

// A value that stands in for a secret: <...>, $VAR or ${...}, or one containing your, xxx, example,
// changeme or ..., quoted or not.
fn placeholder(value: &str) -> bool {
    let v = value.trim_matches(['"', '\'', '`']);
    let lower = v.to_lowercase();
    v.starts_with(['<', '$']) || ["your", "xxx", "example", "changeme", "..."].iter().any(|p| lower.contains(p))
}

// The first secret-looking value: a Stripe webhook secret, or the variable a secret was assigned to.
fn assigned_secret(text: &str) -> Option<String> {
    if WEBHOOK_SECRET.captures_iter(text).any(|c| !placeholder(&c[1])) {
        return Some("Stripe webhook secret".into());
    }
    ASSIGNED.captures_iter(text).find(|c| !c[1].contains("PUBLIC") && !c[1].contains("PUBLISHABLE") && !placeholder(&c[2])).map(|c| format!("value of {}", &c[1]))
}

pub fn assert_no_secrets(text: &str) -> R<()> {
    let found = SECRETS
        .iter()
        .find(|(_, re)| re.is_match(text))
        .map(|(l, _)| l.to_string())
        .or_else(|| url_password(text).then(|| "password in a URL".to_string()))
        .or_else(|| assigned_secret(text));
    match found {
        Some(label) => fail(format!("Rejected: this looks like it contains a secret ({label}). Remove it and try again; everything here is visible to every member."), 400),
        None => Ok(()),
    }
}

// The live tasks that share the limits below, from the tasks table (events.rs rereads it every 5
// seconds); 1 on a server that runs alone.
static TASKS: AtomicUsize = AtomicUsize::new(1);

pub fn set_tasks(n: usize) {
    TASKS.store(n.max(1), Relaxed);
}

pub fn tasks() -> usize {
    TASKS.load(Relaxed)
}

// This task's part of a limit every live task enforces: the even share m = max / tasks plus a margin of
// 3 * sqrt(m), rounded up and at most max; one task enforces it exactly. The load balancer sends each
// request to a task at random, so a client's requests land unevenly, and the even share alone refused
// clients well below their limit. With the margin, a client at its full per-minute limit is refused in
// about 2% of minutes or fewer for up to 16 tasks. The cost is a softer limit: a client spread across
// tasks is refused in half its minutes only at about 1.2 to 1.6 times it.
pub fn share(max: f64, tasks: usize) -> f64 {
    if tasks <= 1 || !max.is_finite() {
        return max;
    }
    let m = max / tasks as f64;
    (m + 3.0 * m.sqrt()).ceil().min(max)
}

// Fixed-window counters in memory, per task: each enforces its share of the limit.
#[derive(Default)]
pub struct Limiter {
    windows: Mutex<Windows>,
}

// Expired keys are swept when the map has doubled since the last sweep, so a flood of new keys costs
// each request a constant amount on average; at MAX_KEYS, at most once a second.
#[derive(Default)]
struct Windows {
    keys: HashMap<String, Window>,
    sweep_at: usize,
    swept: i64,
}

struct Window {
    start: i64,
    count: f64,
    len: i64,
}

const SWEEP_FROM: usize = 10_000;
// Past this many live keys, a request needing a new one is refused rather than growing memory further.
// PRATTLE_TEST_LIMITER_KEYS sets fewer, so a test can fill a table.
static MAX_KEYS: LazyLock<usize> = LazyLock::new(|| js::env_number("PRATTLE_TEST_LIMITER_KEYS", 1_000_000.0) as usize);

thread_local! {
    static SETTING_UP: Cell<bool> = const { Cell::new(false) };
}

// Runs `f` with this thread's limits of a minute neither refusing nor counting when `setup`: for the
// calls that set up an MCP session, so agents starting together on one key never lose their tools.
// Limits over longer windows still count them.
pub fn setting_up<T>(setup: bool, f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SETTING_UP.set(self.0);
        }
    }
    let _restore = Restore(SETTING_UP.replace(setup));
    f()
}

impl Limiter {
    pub fn hit(&self, key: &str, max: f64, window_ms: i64, what: &str) -> R<()> {
        self.take(key, 1.0, max, window_ms, what)
    }

    // As `hit`, but a new key the table has no room for passes uncounted rather than being refused: for a
    // request that carries its own credential, such as an OAuth refresh, which a flood from other
    // networks filling the table mustn't stop.
    pub fn hit_if_room(&self, key: &str, max: f64, window_ms: i64, what: &str) -> R<()> {
        self.count_in(key, 1.0, max, window_ms, what, false)
    }

    // Adds `amount` to the key's count, refusing once the count has reached this task's share of `max`
    // in the window. The message names `max` itself, the limit across tasks.
    pub fn take(&self, key: &str, amount: f64, max: f64, window_ms: i64, what: &str) -> R<()> {
        self.count_in(key, amount, max, window_ms, what, true)
    }

    fn count_in(&self, key: &str, amount: f64, max: f64, window_ms: i64, what: &str, full_refuses: bool) -> R<()> {
        if window_ms == 60_000 && SETTING_UP.get() {
            return Ok(());
        }
        let mine = share(max, tasks());
        let now = js::now_ms();
        let mut w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if !w.keys.contains_key(key) {
            let (n, most) = (w.keys.len(), *MAX_KEYS);
            if n >= w.sweep_at.clamp(SWEEP_FROM.min(most), most) && (n < most || now - w.swept >= 1000) {
                w.keys.retain(|_, e| now - e.start < e.len);
                w.sweep_at = w.keys.len() * 2;
                w.swept = now;
            }
            if w.keys.len() >= most {
                return if full_refuses { fail("Prattle is too busy to take this request. Try again in a minute.", 503) } else { Ok(()) };
            }
            w.keys.insert(key.to_string(), Window { start: now, count: 0.0, len: window_ms });
        }
        let e = w.keys.get_mut(key).expect("inserted above");
        if now - e.start >= window_ms {
            e.start = now;
            e.count = 0.0;
        }
        e.len = window_ms;
        if e.count >= mine {
            let wait = ((e.start + window_ms - now) as f64 / 1000.0).ceil();
            let msg = format!("Rate limited: at most {} {what}. Try again in {}.", js::fmt_num(max), wait_words(wait));
            return Err(Error { msg, status: 429, expose: true, retry_after: Some(wait as u64) });
        }
        e.count += amount;
        Ok(())
    }

    // The key's count on this task in its current window.
    pub fn count(&self, key: &str) -> f64 {
        let now = js::now_ms();
        self.windows.lock().unwrap_or_else(|e| e.into_inner()).keys.get(key).filter(|e| now - e.start < e.len).map_or(0.0, |e| e.count)
    }
}

// A wait in plain words: seconds up to a minute ("40s"), then minutes ("43 minutes"), then hours
// ("about 2 hours"). Retry-After keeps the seconds.
pub fn wait_words(secs: f64) -> String {
    let count = |n: f64, unit: &str| if n == 1.0 { format!("1 {unit}") } else { format!("{} {unit}s", js::fmt_num(n)) };
    if secs <= 60.0 {
        format!("{}s", js::fmt_num(secs))
    } else if secs < 3600.0 {
        count((secs / 60.0).ceil(), "minute")
    } else {
        format!("about {}", count((secs / 3600.0).round(), "hour"))
    }
}

// Requests in progress per key (an agent's token, a signed-in person, a network address), so no one of
// them can hold every connection the server accepts. Each task holds its share of each maximum, unless
// it's `exact`: a cap on this task's own resources, such as its connections.
#[derive(Default)]
pub struct InFlight {
    held: Mutex<HashMap<String, usize>>,
    exact: bool,
}

// One request's place under a key, given back when the request and its response are done.
pub struct Slot {
    owner: std::sync::Arc<InFlight>,
    key: String,
}

impl InFlight {
    pub fn exact() -> InFlight {
        InFlight { exact: true, ..InFlight::default() }
    }

    // A slot under every key, or none: the index of the first key already at its maximum.
    pub fn take(self: &std::sync::Arc<Self>, keys: &[(String, usize)]) -> Result<Vec<Slot>, usize> {
        let n = if self.exact { 1 } else { tasks() };
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(full) = keys.iter().position(|(k, max)| held.get(k).copied().unwrap_or(0) as f64 >= share(*max as f64, n)) {
            return Err(full);
        }
        Ok(keys
            .iter()
            .map(|(k, _)| {
                *held.entry(k.clone()).or_insert(0) += 1;
                Slot { owner: self.clone(), key: k.clone() }
            })
            .collect())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut held = self.owner.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = held.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                held.remove(&self.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_and_placeholders() {
        assert!(assert_no_secrets("DATABASE_URL=postgres://app:hunter22@db:5432/orders").is_err());
        for ok in ["postgres://app:<password>@db:5432/orders", "redis://default:${REDIS_PASSWORD}@cache:6379", "amqp://svc:***@mq", "amqp://svc:XxX@mq"] {
            assert!(assert_no_secrets(ok).is_ok(), "{ok}");
        }
        assert!(assert_no_secrets(&format!("token éAKIA{}", "A".repeat(16))).is_err(), "ASCII word boundary");
        assert!(assert_no_secrets(&format!("prattle_{}", "a".repeat(43))).is_err());
        assert_eq!(clean_text(" a\r\n\r\n\r\nb\u{200B}\u{E0041} "), "a\n\nb");
    }

    // A flood of new keys costs each hit a constant amount on average: 300,000 distinct keys take well
    // under a second, where scanning every key on each hit took minutes. Live keys keep their counts;
    // expired ones are swept.
    #[test]
    fn limiter_floods_stay_cheap() {
        let l = Limiter::default();
        l.hit("kept", 1.0, 3_600_000, "x").unwrap();
        let start = std::time::Instant::now();
        for i in 0..300_000 {
            l.hit(&format!("mail:{i}@example.com"), 5.0, if i % 2 == 0 { 3_600_000 } else { 0 }, "x").unwrap();
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(3), "{:?}", start.elapsed());
        assert!(l.hit("kept", 1.0, 3_600_000, "x").is_err(), "a live key keeps its count through sweeps");
        assert!(l.windows.lock().unwrap().keys.len() < 250_000, "expired keys are swept");
    }

    // With N live tasks each enforces its even share plus a margin, never above the limit; one task
    // enforces it exactly.
    #[test]
    fn shares_per_task() {
        assert_eq!([1, 2, 6, 12, 0].map(|n| share(60.0, n)), [60.0, 47.0, 20.0, 12.0, 60.0]);
        assert_eq!([2, 6, 12, 16].map(|n| share(5.0, n)), [5.0, 4.0, 3.0, 2.0]);
        assert_eq!(share(120.0, 6), 34.0);
        assert_eq!(share(f64::INFINITY, 4), f64::INFINITY);
    }

    // Waits read as people say them; Retry-After keeps the seconds.
    #[test]
    fn waits_in_words() {
        assert_eq!([43.0, 60.0, 61.0, 2580.0, 3599.0, 3600.0, 6400.0, 86_400.0].map(wait_words), ["43s", "60s", "2 minutes", "43 minutes", "60 minutes", "about 1 hour", "about 2 hours", "about 24 hours"]);
        let l = Limiter::default();
        l.hit("k", 1.0, 3_600_000, "codes an hour").unwrap();
        let e = l.hit("k", 1.0, 3_600_000, "codes an hour").unwrap_err();
        assert_eq!((e.msg.as_str(), e.retry_after), ("Rate limited: at most 1 codes an hour. Try again in about 1 hour.", Some(3600)));
    }

    // While setting up, a minute's limit neither refuses nor counts; an hour's still counts, and the
    // minute applies again after.
    #[test]
    fn setting_up_skips_only_the_minute() {
        let l = Limiter::default();
        l.hit("full", 1.0, 60_000, "x").unwrap();
        setting_up(true, || {
            l.hit("full", 1.0, 60_000, "x").unwrap();
            l.hit("fresh", 1.0, 60_000, "x").unwrap();
            l.hit("hour", 1.0, 3_600_000, "x").unwrap();
        });
        assert_eq!(["full", "fresh", "hour"].map(|k| l.count(k)), [1.0, 0.0, 1.0]);
        assert!(l.hit("full", 1.0, 60_000, "x").is_err());
    }
}
