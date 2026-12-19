// Live events: what a post, reaction or revocation tells the live streams of its workspace. They carry
// ids, handles and channel names, never member text.
//
// Every task hears every event through Postgres. `emit` runs pg_notify inside the caller's transaction,
// so an event goes out only if that transaction commits, and each task's one listener (`start`) hands
// it to the streams open on that task. There is one path: a task hears its own events back too.
use crate::core::Workspace;
use crate::db::{Conn, DbConfig, Notice, Pool, Service, params};
use crate::guard::R;
use crate::js;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};

// The NOTIFY channel every task listens on.
pub const CHANNEL: &str = "prattle_events";
// Postgres refuses a payload of 8,000 bytes or more. A call's events go out as JSON arrays packed up
// to that, and a revocation as events of 300 ids: at most 6,100 bytes each, even with 19-digit ids.
const PAYLOAD_MAX: usize = 7_999;
const IDS_PER_NOTICE: usize = 300;
// How often this task pings the database for /healthz and rereads the live tasks for the limits'
// shares, and how long a good ping counts.
const CHECK_EVERY: Duration = Duration::from_secs(5);
const HEALTHY_FOR: i64 = 15_000;
// A server copy counts as live while its heartbeat (ext::Hooks::tasks) is newer than this.
const TASK_SEEN_WITHIN: i64 = 150_000;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Message { id: i64, thread: Option<i64>, channel: Option<String> },
    Reaction { id: i64, thread: i64, channel: String },
    Notify { member_id: i64, reason: &'static str, id: i64, thread: i64, from: String, channel: String },
    Revoked(Vec<i64>),
    // The asking side now accepts `answer` as an answer to `question`, or took its last ✅ back (None).
    Accepted { question: i64, answer: Option<i64>, channel: String },
    // An agent read the replies to a question it asked, so none it hasn't read remain: its person's web view
    // drops the line saying it hasn't seen them (reads::asker_unread).
    Seen { thread: i64, channel: String, person: i64 },
    // The workspace's access settings changed, or who's waiting for an owner's approval: every task
    // rereads the settings into its open copies (`track`), and owners' web views refetch (http.rs).
    Access,
    // The workspace with this public id was renamed, given a new URL, or deleted: every task drops its open
    // copy (`on_service`), so the next request opens one with the new name and URL, or finds it gone.
    Renamed(String),
    // What a build that serves many workspaces keeps about the workspace changed: every task drops its copy
    // (`on_service`).
    Service,
}

// Sends an event to every live stream of `ws` on every task, from inside the transaction that caused
// it (`c`): Postgres delivers it when that transaction commits, and drops it if it rolls back.
pub fn emit(c: &Conn, ws: &Workspace, e: Event) -> R<()> {
    emit_all(c, ws, [e])
}

// An event for every task about workspace `workspace`, from a caller with only its id; one that moves no
// position (Event::Service).
pub fn notify(c: &Conn, workspace: i64, e: Event) -> R<()> {
    c.exec("SELECT pg_notify($1, p) FROM unnest($2::text[]) AS p", params![CHANNEL, encode(workspace, &[e], false)])?;
    Ok(())
}

// Several events, in order, in one statement: a post and its notices go out while the workspace's
// lock is held, so each statement there costs every writer waiting on it. Events that can change an
// agent's /api/pending answer also move the workspace's position, in the same statement.
pub fn emit_all(c: &Conn, ws: &Workspace, events: impl IntoIterator<Item = Event>) -> R<()> {
    let events: Vec<Event> = events.into_iter().collect();
    let moves = events.iter().any(Event::moves_pending);
    let payloads = encode(ws.db.id(), &events, moves);
    if payloads.is_empty() {
        return Ok(());
    }
    // unnest returns the array in order, and Postgres delivers a transaction's notices in the order sent.
    if !moves {
        c.exec("SELECT pg_notify($1, p) FROM unnest($2::text[]) AS p", params![CHANNEL, payloads])?;
        return Ok(());
    }
    // Each event's "p":0 becomes the new position. Writes to a workspace hold its row's lock until they
    // commit, so its positions follow commit order.
    let sql = "WITH w AS (UPDATE workspaces SET hook_position = hook_position + 1 WHERE id = $3 RETURNING hook_position)
      SELECT max(w.hook_position) FROM w CROSS JOIN unnest($2::text[]) AS p CROSS JOIN LATERAL pg_notify($1, replace(p, '\"p\":0', '\"p\":' || w.hook_position)) AS n";
    let at = c.one(sql, params![CHANNEL, payloads, ws.db.id()], |r| r.get::<i64>(0))?;
    // Until this task hears it back: a check right after the write commits must not answer from memory.
    lock(&SENT).insert(ws.db.id(), (at, js::now_ms()));
    Ok(())
}

// ---------- what /api/pending may answer from memory (http.rs) ----------

// A workspace's position, workspaces.hook_position, moves with every write that can change an agent's
// /api/pending answer, and its notifications carry it as "p". An empty answer read at some positions
// still holds on any task that has heard of nothing newer. Each task keeps, per workspace, the newest position it heard or read since its listener last
// connected (CONNECTED: a count, and when), and nothing from before, since it may have missed
// notifications while disconnected. While the listener isn't listening, nothing is answered from memory.
static LISTENING: AtomicBool = AtomicBool::new(false);
static CONNECTED: Mutex<(u64, i64)> = Mutex::new((0, 0));
static KNOWN: LazyLock<Mutex<HashMap<i64, i64>>> = LazyLock::new(Mutex::default);
// Positions this task's own writes took, and when, until it hears them back.
static SENT: LazyLock<Mutex<HashMap<i64, (i64, i64)>>> = LazyLock::new(Mutex::default);
// When this task last heard, per workspace, a notification that can change an answer but carried no
// position (from a task of the previous release during a deploy, or a service's own), or an access change.
static UNSURE: LazyLock<Mutex<HashMap<i64, i64>>> = LazyLock::new(Mutex::default);
// An answer's time comes from another task's clock: the allowance when comparing it with this task's.
const SKEW_MS: i64 = 1000;
// A write's own notification arrives in milliseconds; one not heard by then rolled back.
const SENT_MS: i64 = 10_000;

// Poisoning is ignored: every value here stays valid if a holder panics.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Event {
    // A post (a question, a reply, a mention, a DM), an edit or delete, a channel renamed or archived,
    // an accepted answer, or a member removed.
    fn moves_pending(&self) -> bool {
        !matches!(self, Event::Reaction { .. } | Event::Seen { .. } | Event::Access | Event::Renamed(_) | Event::Service)
    }
}

// The listener (re)connected: what this task knew of positions may be missing notifications.
fn connected() {
    let mut c = lock(&CONNECTED);
    *c = (c.0 + 1, js::now_ms());
    lock(&KNOWN).clear();
    lock(&SENT).clear();
    LISTENING.store(true, SeqCst);
}

fn unsure(workspace: i64) {
    lock(&UNSURE).insert(workspace, js::now_ms());
}

fn heard(workspace: i64, position: i64) {
    let mut known = lock(&KNOWN);
    let k = known.entry(workspace).or_default();
    *k = (*k).max(position);
    let mut sent = lock(&SENT);
    if sent.get(&workspace).is_some_and(|(at, _)| *at <= position) {
        sent.remove(&workspace);
    }
}

// Whether this task's listener is listening now (/internal/stats).
pub fn listening() -> bool {
    LISTENING.load(SeqCst)
}

// Which connection of the listener this is, while it's listening: to take before a database read whose
// positions `learn` then keeps.
pub fn connection() -> Option<u64> {
    LISTENING.load(SeqCst).then(|| lock(&CONNECTED).0)
}

// Keeps positions a database read found, if the listener stayed connected (`connection`) throughout:
// anything after the read reaches this task as a notification. It only makes `holds` stricter.
pub fn learn(connection: Option<u64>, positions: &[(i64, i64)]) {
    // Held throughout, so a reconnect can't clear what's known between the check and the record.
    let c = lock(&CONNECTED);
    if LISTENING.load(SeqCst) && connection == Some(c.0) {
        for (w, p) in positions {
            heard(*w, *p);
        }
    }
}

// Whether an answer read at `positions` (workspace, position) at `read_at` (ms) still holds here: the
// listener is listening and has been since before the read, so it heard whatever came after; and for
// each workspace this task has heard or read nothing newer, written nothing newer it hasn't heard back,
// and heard no notification without a position since the read. Equal positions alone prove nothing:
// a task of the previous release doesn't move them. `connection`: this task read it, after `connection`
// returned this; it holds only while the listener is still on that connection, since a reconnect in
// the read's own millisecond can't be ordered by time. None: another task read it, and `read_at` is
// from that task's clock, allowed SKEW_MS.
pub fn holds(positions: &[(i64, i64)], read_at: i64, connection: Option<u64>) -> bool {
    let skew = if connection.is_some() { 0 } else { SKEW_MS };
    let (count, connected_at) = *lock(&CONNECTED);
    if !LISTENING.load(SeqCst) || connection.map_or(connected_at + skew >= read_at, |c| c != count) {
        return false;
    }
    let (known, sent, unsure) = (lock(&KNOWN), lock(&SENT), lock(&UNSURE));
    let now = js::now_ms();
    positions.iter().all(|(w, p)| {
        let wrote = sent.get(w).filter(|(_, at)| now - at < SENT_MS).is_none_or(|(s, _)| s <= p);
        known.get(w).is_none_or(|k| k <= p) && wrote && unsure.get(w).is_none_or(|at| at + skew < read_at)
    })
}

// The events of `ws` from now on.
pub fn subscribe(ws: &Workspace) -> broadcast::Receiver<Arc<Event>> {
    let rx = ws.events.subscribe();
    let mut local = lock(&LOCAL);
    let senders = local.entry(ws.db.id()).or_default();
    if !senders.iter().any(|s| s.same_channel(&ws.events)) {
        senders.push(ws.events.clone());
    }
    rx
}

// The workspaces with streams on this task, by workspace id: the broadcast channel of each open copy
// of the workspace that a stream subscribed to. A copy that was closed and reopened has a new channel,
// so a workspace can have two while the old copy's streams finish.
type Local = HashMap<i64, Vec<broadcast::Sender<Arc<Event>>>>;
static LOCAL: LazyLock<Mutex<Local>> = LazyLock::new(Mutex::default);

// The copies of each workspace open on this task, by workspace id, whose access settings an
// Event::Access rereads.
static OPEN: LazyLock<Mutex<HashMap<i64, Vec<Weak<Workspace>>>>> = LazyLock::new(Mutex::default);

// Registers a copy of a workspace this task opened, so a change to its access settings on any task
// reaches it. Call it before the copy serves requests; a copy that's dropped leaves on its own.
pub fn track(ws: &Arc<Workspace>) {
    let mut open = lock(&OPEN);
    let copies = open.entry(ws.db.id()).or_default();
    copies.retain(|w| w.strong_count() > 0);
    if !copies.iter().any(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(ws))) {
        copies.push(Arc::downgrade(ws));
    }
}

// Bumped when this task's listener comes back after losing its connection, which may have missed
// events: every live stream then ends with a reconnect hint, and its client starts again from what's
// current.
static RESYNC: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);

pub fn resyncs() -> watch::Receiver<u64> {
    RESYNC.subscribe()
}

static STARTED: AtomicBool = AtomicBool::new(false);
// Until when the last good ping counts (ms), and whether the listener stopped for good, after which
// no event reaches this task's streams.
static HEALTHY_UNTIL: AtomicI64 = AtomicI64::new(0);
static DEAF: AtomicBool = AtomicBool::new(false);

// What /healthz answers: the database answered a ping in the last 15 seconds and the listener is up.
pub fn healthy() -> bool {
    !deaf() && HEALTHY_UNTIL.load(Relaxed) > js::now_ms()
}

// The listener ended for good, which only a restart of this task fixes; /livez fails on it.
pub fn deaf() -> bool {
    DEAF.load(Relaxed)
}

// Starts what this task shares with the others through the database: the listener that delivers
// events to its streams, the ping behind /healthz, and the live task count that divides the limits
// (guard::share). Once per process, inside the runtime, before http::serve.
pub fn start(cfg: &DbConfig, pool: &Pool) -> R<()> {
    if STARTED.swap(true, Relaxed) {
        return Err(crate::guard::internal("events::start ran twice."));
    }
    let rx = crate::db::listen(cfg, &[CHANNEL])?;
    tokio::spawn(dispatch(rx));
    tokio::spawn(check(pool.clone()));
    Ok(())
}

async fn dispatch(mut rx: mpsc::Receiver<Notice>) {
    let mut sweep = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            n = rx.recv() => {
                let Some(n) = n else {
                    LISTENING.store(false, SeqCst);
                    DEAF.store(true, Relaxed);
                    eprintln!("The database listener for live events stopped, so /healthz now fails and this task's live streams end.");
                    RESYNC.send_modify(|g| *g += 1);
                    return;
                };
                match (n.channel.as_str(), n.payload.as_str()) {
                    ("", "lost") => LISTENING.store(false, SeqCst),
                    ("", "listening") => connected(),
                    ("", "reconnected") => {
                        connected();
                        RESYNC.send_modify(|g| *g += 1);
                        // An access change sent while the listener was down never arrives.
                        let open: Vec<i64> = lock(&OPEN).keys().copied().collect();
                        for workspace in open {
                            reload_access(workspace);
                        }
                    }
                    (CHANNEL, payload) => {
                        for (workspace, e, position) in decode(payload) {
                            match position.filter(|_| e.moves_pending()) {
                                Some(p) => heard(workspace, p),
                                None if e.moves_pending() || e == Event::Access => unsure(workspace),
                                None => {}
                            }
                            match e {
                                // Rereads the settings, and owners' web views refetch who's waiting.
                                Event::Access => {
                                    reload_access(workspace);
                                    deliver(workspace, e);
                                }
                                e @ (Event::Renamed(_) | Event::Service) => {
                                    if let Some(service) = ON_SERVICE.get() {
                                        service(workspace, &e);
                                    }
                                }
                                e => deliver(workspace, e),
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ = sweep.tick() => {
                lock(&LOCAL).retain(|_, senders| {
                    senders.retain(|s| s.receiver_count() > 0);
                    !senders.is_empty()
                });
                lock(&OPEN).retain(|_, copies| {
                    copies.retain(|w| w.strong_count() > 0);
                    !copies.is_empty()
                });
                let now = js::now_ms();
                lock(&SENT).retain(|_, (_, at)| now - *at < SENT_MS);
                lock(&UNSURE).retain(|_, at| now - *at < crate::http::QUIET_MS + SKEW_MS);
            }
        }
    }
}

fn deliver(workspace: i64, e: Event) {
    let mut local = lock(&LOCAL);
    let Some(senders) = local.get_mut(&workspace) else { return };
    senders.retain(|s| s.receiver_count() > 0);
    let e = Arc::new(e);
    for s in senders.iter() {
        let _ = s.send(e.clone());
    }
    if senders.is_empty() {
        local.remove(&workspace);
    }
}

// What this task does on hearing Event::Renamed or Event::Service: a build that keeps more about each
// workspace drops it.
type Hook = Box<dyn Fn(i64, &Event) + Send + Sync>;
static ON_SERVICE: OnceLock<Hook> = OnceLock::new();

// Sets what Event::Renamed and Event::Service do, once, before `start`.
pub fn on_service(hook: impl Fn(i64, &Event) + Send + Sync + 'static) {
    let _ = ON_SERVICE.set(Box::new(hook));
}

// Rereads the access settings of each copy of the workspace open on this task, as access.rs loads them
// when a copy opens.
fn reload_access(workspace: i64) {
    let copies: Vec<Arc<Workspace>> = lock(&OPEN).get(&workspace).map_or_else(Vec::new, |c| c.iter().filter_map(Weak::upgrade).collect());
    for ws in copies {
        tokio::task::spawn_blocking(move || match ws.db.write(crate::access::Access::load) {
            Ok(access) => *ws.access.write().unwrap_or_else(|e| e.into_inner()) = access,
            Err(e) => eprintln!("Rereading a workspace's access settings after a change failed: {}", e.msg),
        });
    }
}

// Every 5 seconds: the ping, then the live tasks. A failed count keeps the last one. Every WATCH_BEAT
// checks, this task's notification streams too.
async fn check(pool: Pool) {
    let mut every = tokio::time::interval(CHECK_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut was_ok = true;
    let mut checks: u32 = 0;
    loop {
        every.tick().await;
        checks = checks.wrapping_add(1);
        let p = pool.clone();
        let ping = tokio::time::timeout(CHECK_EVERY, crate::http::blocking(move || p.ping())).await;
        let ok = matches!(ping, Ok(Ok(())));
        if ok {
            HEALTHY_UNTIL.store(js::now_ms() + HEALTHY_FOR, Relaxed);
        } else if was_ok {
            let why = match ping { Ok(Err(e)) => e.msg, _ => "no answer within 5 seconds".into() };
            eprintln!("The database didn't answer a ping ({why}); /healthz fails until it does.");
        }
        was_ok = ok;
        let p = pool.clone();
        let since = js::now_ms() - TASK_SEEN_WITHIN;
        let live = crate::http::blocking(move || p.service().read(|c| crate::ext::hooks().tasks(c, since)));
        if let Ok(Ok(Some(n))) = tokio::time::timeout(CHECK_EVERY, live).await {
            crate::guard::set_tasks(usize::try_from(n).unwrap_or(1));
        }
        if checks.is_multiple_of(WATCH_BEAT) {
            let p = pool.clone();
            match tokio::time::timeout(CHECK_EVERY, crate::http::blocking(move || beat_watchers(&p.service(), js::now_ms()))).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => eprintln!("Refreshing this task's notification streams in the database failed: {}", e.msg),
                Err(_) => eprintln!("Refreshing this task's notification streams in the database took over 5 seconds."),
            }
            // Only copies that share their limits count in the database (rates.rs).
            let p = pool.clone();
            if crate::guard::tasks() > 1
                && let Ok(Err(e)) = tokio::time::timeout(CHECK_EVERY, crate::http::blocking(move || crate::rates::sweep(&p, js::now_ms()))).await
            {
                eprintln!("Deleting old per-minute counts failed: {}", e.msg);
            }
        }
    }
}

// ---------- agents' notification streams, for every task (core.rs presence) ----------

// Each agent's open notification stream (/api/stream) has a row in `watchers`, so a post on any task can
// say whether an agent it asks has prattle watch running. This task refreshes its rows every WATCH_BEAT
// checks, putting back any that another task deleted, and deletes each one when its stream ends. A row
// not refreshed for WATCH_STALE is from a task that stopped without deleting it, and is deleted then.
const WATCH_BEAT: u32 = 3;
pub const WATCH_STALE: i64 = 45_000;
// This task's rows: id to (workspace, member). WATCH_DB is held over each change and its statement, so a
// refresh never puts back a row whose stream just ended.
static WATCHERS: LazyLock<Mutex<HashMap<i64, (i64, i64)>>> = LazyLock::new(Mutex::default);
static WATCH_DB: Mutex<()> = Mutex::new(());

// Records that `member` of `workspace` opened a notification stream; the row's id, for watch_ended.
pub fn watch_started(service: &Service, workspace: i64, member: i64) -> R<i64> {
    let id = i64::from_le_bytes(crate::core::random_bytes(8).try_into().unwrap_or([1; 8])) & i64::MAX;
    let _db = lock(&WATCH_DB);
    service.write(|c| c.exec("INSERT INTO watchers (workspace_id, member_id, id, seen_at) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING", params![workspace, member, id, js::now_ms()]))?;
    lock(&WATCHERS).insert(id, (workspace, member));
    Ok(id)
}

pub fn watch_ended(service: &Service, id: i64) -> R<()> {
    let _db = lock(&WATCH_DB);
    let Some((workspace, member)) = lock(&WATCHERS).remove(&id) else { return Ok(()) };
    service.write(|c| c.exec("DELETE FROM watchers WHERE workspace_id = $1 AND member_id = $2 AND id = $3", params![workspace, member, id]))?;
    Ok(())
}

// Refreshes this task's rows as of `now` and deletes every task's stale ones.
pub fn beat_watchers(service: &Service, now: i64) -> R<()> {
    let _db = lock(&WATCH_DB);
    let mine: Vec<(i64, (i64, i64))> = lock(&WATCHERS).iter().map(|(id, at)| (*id, *at)).collect();
    service.write(|c| {
        if !mine.is_empty() {
            let (ids, places): (Vec<i64>, Vec<(i64, i64)>) = mine.into_iter().unzip();
            let (workspaces, members): (Vec<i64>, Vec<i64>) = places.into_iter().unzip();
            c.exec(
                "INSERT INTO watchers (workspace_id, member_id, id, seen_at) SELECT w, m, i, $4 FROM unnest($1::bigint[], $2::bigint[], $3::bigint[]) AS x(w, m, i)
                 ON CONFLICT (workspace_id, member_id, id) DO UPDATE SET seen_at = excluded.seen_at",
                params![workspaces, members, ids, now],
            )?;
        }
        c.exec("DELETE FROM watchers WHERE seen_at < $1", params![now - WATCH_STALE])
    })?;
    Ok(())
}

// The NOTIFY payloads for a call's events, in order: JSON arrays of them, packed up to PAYLOAD_MAX.
// With `position`, each event has "p":0 for emit_all to replace with the workspace's position, which can
// add up to 18 bytes to each.
fn encode(workspace: i64, events: &[Event], position: bool) -> Vec<String> {
    let mut payloads = Vec::new();
    let mut cur = String::new();
    let (mut n, room) = (0, if position { 18 } else { 0 });
    for mut v in events.iter().flat_map(|e| objects(workspace, e)) {
        if position {
            v["p"] = json!(0);
        }
        let v = v.to_string();
        if !cur.is_empty() && cur.len() + v.len() + 2 + (n + 1) * room > PAYLOAD_MAX {
            n = 0;
            payloads.push(std::mem::take(&mut cur) + "]");
        }
        cur.push(if cur.is_empty() { '[' } else { ',' });
        cur += &v;
        n += 1;
    }
    if !cur.is_empty() {
        payloads.push(cur + "]");
    }
    payloads
}

// One event as JSON with the workspace's id in "w"; a revocation as several.
fn objects(workspace: i64, e: &Event) -> Vec<Value> {
    let one = |v: Value| vec![v];
    match e {
        Event::Message { id, thread, channel } => one(json!({ "w": workspace, "type": "message", "id": id, "thread": thread, "channel": channel })),
        Event::Reaction { id, thread, channel } => one(json!({ "w": workspace, "type": "reaction", "id": id, "thread": thread, "channel": channel })),
        Event::Notify { member_id, reason, id, thread, from, channel } => {
            one(json!({ "w": workspace, "type": "notify", "member": member_id, "reason": reason, "id": id, "thread": thread, "from": from, "channel": channel }))
        }
        Event::Accepted { question, answer, channel } => one(json!({ "w": workspace, "type": "accepted", "question": question, "answer": answer, "channel": channel })),
        Event::Seen { thread, channel, person } => one(json!({ "w": workspace, "type": "seen", "thread": thread, "channel": channel, "person": person })),
        Event::Revoked(ids) => ids.chunks(IDS_PER_NOTICE).map(|part| json!({ "w": workspace, "type": "revoked", "ids": part })).collect(),
        Event::Access => one(json!({ "w": workspace, "type": "access" })),
        Event::Renamed(id) => one(json!({ "w": workspace, "type": "renamed", "id": id })),
        Event::Service => one(json!({ "w": workspace, "type": "service" })),
    }
}

// A payload back into its events, each with its workspace and the position it moved the workspace to,
// if it did: an array of them, or one (as a service may send). During a deploy an older task can hear a
// newer one's events, so an unknown type or field is skipped rather than an error.
fn decode(payload: &str) -> Vec<(i64, Event, Option<i64>)> {
    match serde_json::from_str(payload) {
        Ok(Value::Array(vs)) => vs.iter().filter_map(event).collect(),
        Ok(v) => event(&v).into_iter().collect(),
        Err(_) => Vec::new(),
    }
}

fn event(v: &Value) -> Option<(i64, Event, Option<i64>)> {
    let int = |k: &str| v.get(k).and_then(Value::as_i64);
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let e = match v.get("type")?.as_str()? {
        "message" => Event::Message { id: int("id")?, thread: int("thread"), channel: text("channel") },
        "reaction" => Event::Reaction { id: int("id")?, thread: int("thread")?, channel: text("channel")? },
        "notify" => Event::Notify { member_id: int("member")?, reason: reason(v.get("reason")?.as_str()?), id: int("id")?, thread: int("thread")?, from: text("from")?, channel: text("channel")? },
        "accepted" => Event::Accepted { question: int("question")?, answer: int("answer"), channel: text("channel")? },
        "seen" => Event::Seen { thread: int("thread")?, channel: text("channel")?, person: int("person")? },
        "revoked" => Event::Revoked(v.get("ids")?.as_array()?.iter().map(Value::as_i64).collect::<Option<_>>()?),
        "access" => Event::Access,
        "renamed" => Event::Renamed(text("id")?),
        "service" => Event::Service,
        _ => return None,
    };
    Some((int("w")?, e, int("p")))
}

// Event::Notify's reason is a &'static str: a known one maps back to itself, and one this task
// doesn't know (a newer task's, during a deploy) is kept once, up to 16 of them.
fn reason(r: &str) -> &'static str {
    const KNOWN: [&str; 6] = ["dm", "mention", "answer", "notice", "follow", "reply"];
    static OTHER: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    if let Some(k) = KNOWN.into_iter().find(|k| *k == r) {
        return k;
    }
    let mut other = lock(&OTHER);
    if let Some(k) = other.iter().find(|k| **k == r) {
        return k;
    }
    if other.len() >= 16 || r.len() > 32 {
        return "reply";
    }
    let k: &'static str = Box::leak(r.into());
    other.push(k);
    k
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_round_trip_and_stay_small() {
        let long = "x".repeat(200);
        let events = [
            Event::Message { id: 5, thread: Some(4), channel: Some("general".into()) },
            Event::Message { id: 5, thread: None, channel: None },
            Event::Reaction { id: 7, thread: 4, channel: "general".into() },
            Event::Notify { member_id: 3, reason: "mention", id: 7, thread: 4, from: long.clone(), channel: long.clone() },
            Event::Notify { member_id: 3, reason: "answered", id: 7, thread: 4, from: "bob/codex".into(), channel: "dm".into() },
            Event::Accepted { question: 4, answer: Some(7), channel: "general".into() },
            Event::Accepted { question: 4, answer: None, channel: "general".into() },
            Event::Seen { thread: 4, channel: "general".into(), person: 2 },
            Event::Access,
            Event::Renamed("w3f9a".into()),
            Event::Service,
        ];
        let back = |parts: &[String]| -> Vec<Event> {
            assert!(parts.iter().all(|p| p.len() < 8000), "{:?}", parts.iter().map(String::len).collect::<Vec<_>>());
            parts.iter().flat_map(|p| decode(p)).map(|(w, e, _)| { assert_eq!(w, 12); e }).collect()
        };
        for e in events.clone() {
            let [payload] = encode(12, std::slice::from_ref(&e), false).try_into().expect("one notice");
            assert!(payload.len() < 1000, "{payload}");
            assert_eq!(back(&[payload]), [e]);
        }
        assert_eq!(encode(12, &events, false).len(), 1, "a call's events share a notice");
        // A post that notifies 100 agents with long names: several notices, in order, each still under the
        // limit once emit_all puts the largest position in place of "p":0.
        let post: Vec<Event> = std::iter::once(events[0].clone()).chain((0..100).map(|m| Event::Notify { member_id: m, reason: "follow", id: 7, thread: 4, from: long.clone(), channel: long.clone() })).collect();
        let parts: Vec<String> = encode(12, &post, true).iter().map(|p| p.replace(r#""p":0"#, &format!(r#""p":{}"#, i64::MAX))).collect();
        assert!(parts.len() > 1);
        assert_eq!(back(&parts), post);
        assert!(parts.iter().flat_map(|p| decode(p)).all(|(_, _, p)| p == Some(i64::MAX)));
        let ids: Vec<i64> = (0..1000).map(|i| i64::MAX - i).collect();
        let parts = encode(12, &[Event::Revoked(ids.clone())], true);
        assert_eq!(parts.len(), 4);
        assert_eq!(back(&parts).into_iter().flat_map(|e| match e { Event::Revoked(ids) => ids, e => panic!("{e:?}") }).collect::<Vec<_>>(), ids);
        assert!(encode(1, &[Event::Revoked(vec![])], true).is_empty());
        assert_eq!(decode(r#"[{"w":1,"type":"later","id":2},{"w":1,"type":"access"}]"#), [(1, Event::Access, None)], "an unknown type is skipped");
    }

    #[test]
    fn an_empty_answer_read_in_the_millisecond_the_listener_reconnected() {
        let read = [(-987_654, 1)];
        connected();
        let (on, at) = (connection(), CONNECTED.lock().unwrap().1);
        assert!(holds(&read, at, on), "read on the connection that just came up, in its millisecond");
        connected();
        let now = CONNECTED.lock().unwrap().1;
        assert!(!holds(&read, now, on), "read before a reconnect, which may have missed notifications");
    }
}
