// Feature flags: each is on for a percentage of workspaces, plus an allow-list of workspace addresses
// (slugs) that always have it; a service with many workspaces can also list people who always have it,
// by keys of its own (for_person). They live in the table flags. The server rereads them every
// PRATTLE_METER_SECONDS and checks them in process, so a check costs no query.
//
// A workspace has a flag when the first 4 bytes of SHA-256("<flag>:<workspace id>"), as a big-endian
// number, mod 100 are below the percentage, so raising the percentage only adds workspaces and a
// workspace keeps its answer across restarts.
use crate::access::Actor;
use crate::core::{Limits, Workspace, sha256, sha256_hex};
use crate::db::{Conn, DbConfig, Pool, params, tx};
use crate::guard::{R, fail};
use crate::js::{self, die};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

// The inbox's tip to react rather than post thanks: harmless guidance that proves the flag path.
pub const INBOX_REACT_TIP: &str = "inbox-react-tip";

pub struct Flag {
    pub percent: u32,
    // Workspace ids the allow-list's addresses resolved to at the last reread.
    pub ids: HashSet<String>,
    // Keys of the people who always have it, as of the last reread.
    pub people: HashSet<String>,
}

static FLAGS: LazyLock<RwLock<HashMap<String, Flag>>> = LazyLock::new(RwLock::default);

// Workspaces this process allowed, as (flag, id, when): a reread whose snapshot predates the allowing
// write's commit would drop them, so rereads keep them for a while, well past a reread's interval.
static RECENT: LazyLock<Mutex<Vec<(String, String, Instant)>>> = LazyLock::new(Mutex::default);
const RECENT_FOR: Duration = Duration::from_secs(300);

fn keep_recent(next: &mut HashMap<String, Flag>) {
    let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    recent.retain(|(_, _, at)| at.elapsed() < RECENT_FOR);
    for (name, id, _) in recent.iter() {
        if let Some(f) = next.get_mut(name) {
            f.ids.insert(id.clone());
        }
    }
}

// Where a workspace falls for a flag, 0 to 99.
pub fn bucket(name: &str, workspace_id: &str) -> u32 {
    let h = sha256(format!("{name}:{workspace_id}").as_bytes());
    u32::from_be_bytes([h[0], h[1], h[2], h[3]]) % 100
}

// Whether a workspace has a flag, as the server last read the flags.
pub fn flag(name: &str, workspace_id: &str) -> bool {
    let flags = FLAGS.read().unwrap_or_else(|e| e.into_inner());
    flags.get(name).is_some_and(|f| f.ids.contains(workspace_id) || bucket(name, workspace_id) < f.percent)
}

// Whether a person has a flag by one of their `keys`.
pub fn for_person(name: &str, keys: &[String]) -> bool {
    let flags = FLAGS.read().unwrap_or_else(|e| e.into_inner());
    flags.get(name).is_some_and(|f| keys.iter().any(|k| f.people.contains(k)))
}

// Whether a flag is set at all, as the server last read the flags.
pub fn is_set(name: &str) -> bool {
    FLAGS.read().unwrap_or_else(|e| e.into_inner()).contains_key(name)
}

// A flag's percentage and allow-listed workspace ids as the server last read them, for a job that picks
// the workspaces with it in SQL, by the same bucket.
pub fn rule(name: &str) -> (i64, Vec<String>) {
    let flags = FLAGS.read().unwrap_or_else(|e| e.into_inner());
    flags.get(name).map_or((0, Vec::new()), |f| (i64::from(f.percent), f.ids.iter().cloned().collect()))
}

// Whether a flag is on for any workspace, so a job can skip its work while the flag is off.
pub fn anywhere(name: &str) -> bool {
    let flags = FLAGS.read().unwrap_or_else(|e| e.into_inner());
    flags.get(name).is_some_and(|f| f.percent > 0 || !f.ids.is_empty())
}

// The id a workspace's flags are checked against: a service's workspace's own, or on a self-hosted server
// one derived from its secret, which never changes.
pub fn workspace_id(ws: &Workspace) -> String {
    ws.id.clone().unwrap_or_else(|| self_hosted_id(&ws.secret))
}

// Also the public_id of a self-hosted server's one workspaces row.
pub fn self_hosted_id(secret: &str) -> String {
    sha256_hex(&format!("flags.{secret}"))[..12].to_string()
}

pub struct Row {
    pub name: String,
    pub percent: i64,
    pub workspaces: Vec<String>,
    pub people: Vec<String>,
    pub updated_at: Option<i64>,
}

pub fn split(list: Option<String>) -> Vec<String> {
    list.unwrap_or_default().split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect()
}

// Every flag, by name.
pub fn list(c: &Conn) -> R<Vec<Row>> {
    c.all("SELECT name, percent, workspaces, updated_at FROM flags ORDER BY name", params![], |r| {
        Ok(Row { name: r.get(0)?, percent: r.get(1)?, workspaces: split(r.get(2)?), people: Vec::new(), updated_at: r.get(3)? })
    })
}

pub fn json(rows: &[Row]) -> Value {
    Value::Array(rows.iter().map(|f| json!({ "name": f.name, "percent": f.percent, "workspaces": f.workspaces, "people": f.people, "updated_at": f.updated_at })).collect())
}

// Rereads the flags from `rows`; `resolve` turns an allow-listed address into a workspace id, and `key`
// a person in a row's people into their key.
pub fn reload(rows: Vec<Row>, resolve: impl Fn(&str) -> Option<String>, key: impl Fn(&str) -> Option<String>) {
    let mut next: HashMap<String, Flag> = rows
        .into_iter()
        .map(|f| (f.name, Flag { percent: f.percent.clamp(0, 100) as u32, ids: f.workspaces.iter().filter_map(|s| resolve(s)).collect(), people: f.people.iter().filter_map(|p| key(p)).collect() }))
        .collect();
    keep_recent(&mut next);
    let mut flags = FLAGS.write().unwrap_or_else(|e| e.into_inner());
    for (name, f) in &next {
        if flags.get(name).is_none_or(|old| old.percent != f.percent || old.ids != f.ids || old.people != f.people) {
            let named = if f.ids.is_empty() { String::new() } else { format!(" and {} more by name", f.ids.len()) };
            let people = match f.people.len() {
                0 => String::new(),
                1 => " and for 1 person".to_string(),
                n => format!(" and for {n} people"),
            };
            println!("Flag {name} is on for {}% of workspaces{named}{people} now.", f.percent);
        }
    }
    for name in flags.keys().filter(|n| !next.contains_key(*n)) {
        println!("Flag {name} is cleared now.");
    }
    *flags = next;
}

// Adds workspace `public_id` to flag `name` in this process at once, after a write that allowed it; other
// processes pick it up at their next reread.
pub fn allowed_here(name: &str, public_id: &str) {
    if let Some(f) = FLAGS.write().unwrap_or_else(|e| e.into_inner()).get_mut(name) {
        f.ids.insert(public_id.to_string());
    }
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).push((name.to_string(), public_id.to_string(), Instant::now()));
}

// A server for one workspace: flags from its own database; its allow-list matches the workspace's name.
pub fn reload_single(ws: &Workspace) {
    let (id, name) = (workspace_id(ws), ws.name.to_lowercase());
    match ws.db.read(list) {
        Ok(rows) => reload(rows, |slug| (slug == name).then(|| id.clone()), |_| None),
        Err(e) => eprintln!("Reading flags failed: {}", e.msg),
    }
}

pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.as_bytes()[0].is_ascii_lowercase() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_' || b == b'.')
}

fn usage() -> String {
    let bin = crate::ext::hooks().bin();
    format!("Usage: {bin} flag set <name> <percent> [--workspaces a,b]\n       {bin} flag add|remove <name> --workspaces a,b\n       {bin} flag list [--json]\n       {bin} flag clear <name>")
}

// `prattle-server flag set|add|remove|list|clear`. Changes go to the workspace's audit log, unless the service
// runs the command (ext::Hooks::flag_command).
pub fn command(args: &[String]) {
    let out = crate::ext::hooks().flag_command(args).unwrap_or_else(|| {
        let pool = connect();
        let dir = js::resolve(&js::env("PRATTLE_DATA").unwrap_or_else(|| "prattle-data".into()));
        Workspace::new(pool.workspace(SINGLE), dir, String::new(), Limits::default()).and_then(|ws| ws.db.write(|c| run(c, args, |c, line| ws.audit(c, &Actor::system(&format!("{} flag", crate::ext::hooks().bin())), "flag.changed", &line.0, &line.1))))
    });
    match out {
        Ok(text) => println!("{}", text.trim_end()),
        Err(e) => die(e.msg),
    }
}

// The workspaces.id of a self-hosted server's one workspace.
pub const SINGLE: i64 = 1;

// The database a one-off command works on: PRATTLE_DATABASE_URL, or PRATTLE_DATABASE_HOST and its parts.
pub fn connect() -> Pool {
    match DbConfig::from_env() {
        Ok(Some(cfg)) => Pool::connect(&cfg).unwrap_or_else(|e| die(e.msg)),
        Ok(None) => die(crate::db::NO_DATABASE),
        Err(e) => die(e.msg),
    }
}

// (flag name, what changed, percent, allow-list), recorded in the audit log.
type Change = (String, String, Option<i64>, Option<String>);

// What a flag is on for beyond its percentage: ", and always for acme, initech, and for a@x.com".
pub fn also(workspaces: &[String], people: &[String]) -> String {
    let mut out = String::new();
    if !workspaces.is_empty() {
        out.push_str(&format!(", and always for {}", workspaces.join(", ")));
    }
    if !people.is_empty() {
        out.push_str(&format!(", and for {}", people.join(", ")));
    }
    out
}

fn run(c: &Conn, args: &[String], record: impl Fn(&Conn, &Change) -> R<()>) -> R<String> {
    let opt = |name: &str| args.iter().position(|a| a == name).map(|i| args.get(i + 1).cloned().unwrap_or_else(|| die(format!("{name} needs a value."))));
    let positional: Vec<&String> = {
        let mut skip = false;
        args.iter()
            .filter(|a| {
                let keep = !skip && !a.starts_with("--");
                skip = a.as_str() == "--workspaces";
                keep
            })
            .collect()
    };
    let named = |i: usize| -> R<String> {
        let name = positional.get(i).map(|s| s.to_string()).unwrap_or_else(|| die(usage()));
        if !valid_name(&name) {
            return fail(format!("{name} isn't a flag name: up to 64 lowercase letters, digits, -, _, or ., starting with a letter."), 400);
        }
        Ok(name)
    };
    let applies = "A running server applies it within a minute (PRATTLE_METER_SECONDS).";
    match positional.first().map(|s| s.as_str()) {
        Some("list") => {
            let rows = list(c)?;
            if args.iter().any(|a| a == "--json") {
                return Ok(json(&rows).to_string());
            }
            if rows.is_empty() {
                return Ok("No flags are set.".into());
            }
            let mut out = String::new();
            for f in rows {
                let at = f.updated_at.map(|t| format!(" (set {} UTC)", js::iso(t)[..16].replace('T', " "))).unwrap_or_default();
                out.push_str(&format!("{}: {}% of workspaces{}{at}\n", f.name, f.percent, also(&f.workspaces, &[])));
            }
            Ok(out)
        }
        Some(cmd @ ("set" | "add" | "remove")) => {
            let name = named(1)?;
            let percent: Option<i64> = match cmd {
                "set" => {
                    let raw = positional.get(2).map(|s| s.as_str()).unwrap_or_else(|| die(usage()));
                    match raw.trim_end_matches('%').parse() {
                        Ok(p) if (0..=100).contains(&p) => Some(p),
                        _ => return fail(format!("{raw} isn't a percentage: a whole number from 0 to 100."), 400),
                    }
                }
                _ => None,
            };
            // A list left out stays as it was. set replaces a list given ('' empties it); add and remove
            // change only the entries given. add sets a flag that isn't set, at 0%.
            let given = opt("--workspaces").map(|w| split(Some(w)));
            if let Some(bad) = given.iter().flatten().find(|s| !s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')) {
                return fail(format!("{bad} isn't a workspace address: lowercase letters, digits, and -."), 400);
            }
            if cmd != "set" && given.is_none() {
                die(usage());
            }
            let merge = |old: Option<String>, given: Option<Vec<String>>| -> Option<String> {
                let Some(given) = given else { return old };
                let mut list = if cmd == "set" { Vec::new() } else { split(old) };
                if cmd == "remove" {
                    list.retain(|x| !given.contains(x));
                } else {
                    for g in given {
                        if !list.contains(&g) {
                            list.push(g);
                        }
                    }
                }
                (!list.is_empty()).then(|| list.join(","))
            };
            let changed = tx(c, || {
                let old: Option<(i64, Option<String>)> = c.opt("SELECT percent, workspaces FROM flags WHERE name = $1", params![name], |r| Ok((r.get(0)?, r.get(1)?)))?;
                if cmd == "remove" && old.is_none() {
                    return Ok(None);
                }
                let (old_percent, old_workspaces) = old.unwrap_or((0, None));
                let (percent, workspaces) = (percent.unwrap_or(old_percent), merge(old_workspaces, given));
                c.exec(
                    "INSERT INTO flags (name, percent, workspaces, updated_at) VALUES ($1, $2, $3, $4) ON CONFLICT (name) DO UPDATE SET percent = $2, workspaces = $3, updated_at = $4",
                    params![name, percent, workspaces, js::now_ms()],
                )?;
                let what = format!("set to {percent}%{}", also(&split(workspaces.clone()), &[]));
                record(c, &(name.clone(), what, Some(percent), workspaces.clone()))?;
                Ok(Some((percent, workspaces)))
            })?;
            let Some((percent, workspaces)) = changed else { return Ok(format!("{name} wasn't set.")) };
            Ok(format!("{name} is on for {percent}% of workspaces{}. {applies}", also(&split(workspaces), &[])))
        }
        Some("clear") => {
            let name = named(1)?;
            let cleared = tx(c, || {
                let n = c.exec("DELETE FROM flags WHERE name = $1", params![name])?;
                if n > 0 {
                    record(c, &(name.clone(), "cleared".into(), None, None))?;
                }
                Ok(n > 0)
            })?;
            Ok(if cleared { format!("{name} is cleared: off for every workspace. {applies}") } else { format!("{name} wasn't set.") })
        }
        _ => die(usage()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_are_fixed() {
        // Computed outside Prattle (Python's hashlib), as the dashboard or a test would.
        assert_eq!(bucket("inbox-react-tip", "abcdefghijkl"), 15);
        assert_eq!(bucket("x", "0"), 94);
        let on = (0..1000).filter(|i| bucket("x", &i.to_string()) < 30).count();
        assert!((250..350).contains(&on), "{on} of 1000 at 30%");
    }

    #[test]
    fn a_reread_keeps_recent_allowances() {
        let old = Instant::now().checked_sub(RECENT_FOR + Duration::from_secs(1)).unwrap();
        RECENT.lock().unwrap().extend([("test-recent".into(), "new".into(), Instant::now()), ("test-recent".into(), "stale".into(), old)]);
        let mut next = HashMap::from([("test-recent".to_string(), Flag { percent: 0, ids: HashSet::new(), people: HashSet::new() })]);
        keep_recent(&mut next);
        assert_eq!(next["test-recent"].ids, HashSet::from(["new".to_string()]));
    }
}
