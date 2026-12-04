// The limits that every copy of the server counts together: each agent's requests, posts and reactions in a
// minute, each person's, the web view's, and those a service adds (ext::Policy::agent_limits). A server running
// alone counts them in memory (guard::Limiter), exactly. With other copies live, each copy's
// memory sees only the requests the load balancer sent it, so these are counted in the rate_counts table
// instead, and a limit holds however the requests are spread: every limit a request counts against in one
// statement, run on its own rather than in a transaction, so its rows stay locked only while it runs, on the
// connections kept for it (db.rs). As in guard::Limiter, a key's window starts at its first request.
use crate::core::Workspace;
use crate::db::{Pool, params};
use crate::guard::{Error, R};
use crate::js;
use std::cell::{Cell, RefCell};

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

// A limit a request counts against: its key (a:<agent>:req, h:<person>:post and the like), the most
// in a window of `window` ms, the words its refusal names it by, and, for a limit whose refusal says more,
// what turns the refusal into that.
pub struct Limit<'a> {
    pub key: String,
    pub max: f64,
    pub window: i64,
    pub what: String,
    pub words: Option<Box<dyn FnOnce(Error) -> Error + 'a>>,
}

impl<'a> Limit<'a> {
    pub fn minute(key: String, max: f64, what: impl Into<String>) -> Limit<'a> {
        Limit { key, max, window: MINUTE, what: what.into(), words: None }
    }

    fn refused(self, e: Error) -> Error {
        match self.words {
            Some(f) => f(e),
            None => e,
        }
    }
}

thread_local! {
    static SETTING_UP: Cell<bool> = const { Cell::new(false) };
    static IN_MEMORY: Cell<bool> = const { Cell::new(false) };
    // The keys the request under way already counted at its start (core.rs, touch_later), which a post's or
    // a reaction's own limits then skip.
    static COUNTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

// As guard::setting_up, for the counts here: the calls that set up an MCP session neither count nor are refused.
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

// Counts f's limits in this copy's memory even while others are live: for the hook's check, which is
// answered from memory nearly every time and mustn't cost a round trip to count.
pub fn in_memory<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IN_MEMORY.set(self.0);
        }
    }
    let _restore = Restore(IN_MEMORY.replace(true));
    f()
}

// Whether the limits are counted in the database: while other copies are live, outside in_memory.
pub fn shared() -> bool {
    crate::guard::tasks() > 1 && !IN_MEMORY.get()
}

// Counts a request against each limit, refused with the first that's full. Alone, in memory, in order, as
// before; shared, in one statement that counts none of them unless all have room.
pub fn count(ws: &Workspace, limits: Vec<Limit<'_>>) -> R<()> {
    if !shared() {
        for l in limits {
            if let Err(e) = ws.limiter.hit(&l.key, l.max, l.window, &l.what) {
                return Err(l.refused(e));
            }
        }
        return Ok(());
    }
    let limits: Vec<Limit> = limits.into_iter().filter(|l| l.max.is_finite()).collect();
    if SETTING_UP.get() || limits.is_empty() {
        return Ok(());
    }
    let now = js::now_ms();
    let keys: Vec<String> = limits.iter().map(|l| l.key.clone()).collect();
    // A count is whole, so it's under `max` exactly when it's under `max` rounded up.
    let maxes: Vec<i64> = limits.iter().map(|l| l.max.ceil().min(i64::MAX as f64) as i64).collect();
    let windows: Vec<i64> = limits.iter().map(|l| l.window).collect();
    // `now_`: each key's row before this statement; `up` counts them all when every one has room, in key order
    // so two requests sharing keys lock them in the same order. A window that ended starts over at this
    // request; the update's own condition holds a count under its limit when another copy counted first.
    let sql = "WITH k AS (SELECT * FROM unnest($3::text[], $4::bigint[], $5::bigint[]) AS u(k, m, w)),
                 now_ AS (SELECT k.k, r.started_at, k.m < 1 OR (r.started_at IS NOT NULL AND $2::bigint - r.started_at < k.w AND r.count >= k.m) AS is_full
                          FROM k LEFT JOIN rate_counts r ON r.workspace_id = $1::bigint AND r.key = k.k),
                 up AS (
                   INSERT INTO rate_counts AS r (workspace_id, key, started_at, count)
                   SELECT $1::bigint, k, $2::bigint, 1 FROM now_ WHERE NOT EXISTS (SELECT 1 FROM now_ WHERE is_full)
                   ORDER BY k
                   ON CONFLICT (workspace_id, key) DO UPDATE SET
                     started_at = CASE WHEN $2::bigint - r.started_at >= ($5::bigint[])[array_position($3::text[], r.key)] THEN $2::bigint ELSE r.started_at END,
                     count = CASE WHEN $2::bigint - r.started_at >= ($5::bigint[])[array_position($3::text[], r.key)] THEN 1 ELSE r.count + 1 END
                   WHERE $2::bigint - r.started_at >= ($5::bigint[])[array_position($3::text[], r.key)] OR r.count < ($4::bigint[])[array_position($3::text[], r.key)]
                   RETURNING key)
               SELECT now_.k, EXISTS (SELECT 1 FROM up WHERE up.key = now_.k), now_.is_full, now_.started_at FROM now_";
    let rows = ws.db.counted(sql, params![ws.db.id(), now, keys, maxes, windows], |r| Ok((r.get::<String>(0)?, r.get::<bool>(1)?, r.get::<bool>(2)?, r.get::<Option<i64>>(3)?)))?;
    // The limit that refused: the first in order that was full, or else one another copy filled while this
    // statement ran.
    let row = |l: &Limit| rows.iter().find(|(k, ..)| *k == l.key);
    let at = limits.iter().position(|l| row(l).is_some_and(|r| r.2)).or_else(|| limits.iter().position(|l| row(l).is_some_and(|r| !r.1)));
    let Some(at) = at else { return Ok(()) };
    let started = row(&limits[at]).and_then(|r| r.3);
    let l = limits.into_iter().nth(at).expect("found above");
    // A key another copy counted first while this ran has no row in this statement's view: a whole window.
    let wait = ((started.unwrap_or(now) + l.window - now) as f64 / 1000.0).ceil().max(1.0);
    let msg = format!("Rate limited: at most {} {}. Try again in {}.", js::fmt_num(l.max), l.what, crate::guard::wait_words(wait));
    Err(l.refused(Error { msg, status: 429, expose: true, retry_after: Some(wait as u64) }))
}

// Notes the keys a request counted at its start, for counted_at_start; each request's start replaces them.
pub fn started(keys: Vec<String>) {
    COUNTED.set(keys);
}

// Whether the request under way counted `key` at its start, so it isn't counted again.
pub fn counted_at_start(key: &str) -> bool {
    COUNTED.with_borrow(|k| k.iter().any(|x| x == key))
}

// Deletes the counts whose window ended a while ago, since no window is longer than an hour (events.rs, every
// few checks). A count past its window starts over at its next request, so one kept a while does no harm.
pub fn sweep(pool: &Pool, now: i64) -> R<()> {
    pool.counted("DELETE FROM rate_counts WHERE started_at < $1::bigint", params![now - 2 * HOUR], |_| Ok(()))?;
    Ok(())
}
