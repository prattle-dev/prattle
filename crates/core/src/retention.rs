// Keeping only what's meant to be kept, and erasing a person on request.
//   sweep: from the periodic cleanup (and before an export). People removed PRATTLE_PURGE_DAYS ago
//          (default 30) are de-identified, daily usage counts older than PRATTLE_USAGE_DAYS (90) go,
//          and so do request logs older than PRATTLE_REQUEST_LOG_DAYS (30) and invitations a day after
//          they were used, revoked or expired.
//   erase: `prattle-server erase <handle> [--messages]`, for an owner's request to erase a named person.
// A service with many workspaces adds its own rows to each (ext::Hooks::sweep, erase_account, erased).
use crate::access::Actor;
use crate::core::{DAY, Workspace};
use crate::db::{Conn, params, tx};
use crate::tools::plural;
use crate::guard::{R, fail};
use crate::js;

use std::sync::Once;

pub fn purge_days() -> f64 {
    static WARNED: Once = Once::new();
    days("PRATTLE_PURGE_DAYS", 30.0, 0.0, &WARNED)
}

// At least a day: the daily limits read today's counts.
pub fn usage_days() -> f64 {
    static WARNED: Once = Once::new();
    days("PRATTLE_USAGE_DAYS", 90.0, 1.0, &WARNED)
}

fn days(name: &str, default: f64, min: f64, warned: &Once) -> f64 {
    let raw = std::env::var(name).unwrap_or_default();
    let days = if raw.trim().is_empty() { default } else { js::parse_number(&raw) };
    if days.is_finite() && days >= min {
        return days;
    }
    warned.call_once(|| eprintln!("{name} must be a number of days{}; using {default}.", if min > 0.0 { format!(", at least {min}") } else { String::new() }));
    default
}

pub fn sweep(ws: &Workspace, c: &Conn) -> R<()> {
    let now = js::now_ms();
    // A day's counts go once that day began PRATTLE_USAGE_DAYS ago.
    let old = js::day_of(now - (usage_days() * DAY as f64) as i64);
    c.exec("DELETE FROM usage WHERE day <= $1", params![old])?;
    c.exec("DELETE FROM active_agents WHERE day <= $1", params![old])?;
    // An invitation goes a day after it was used, revoked or expired; the one-a-day check reads that day.
    c.exec("DELETE FROM invitations WHERE coalesce(accepted_at, revoked_at, expires_at) < $1", params![now - DAY])?;
    crate::ext::hooks().sweep(ws, c)?;
    let days = purge_days();
    let cutoff = now - (days * DAY as f64) as i64;
    // Until nothing identifying is left: a handle someone chose as former-<their id> doesn't count.
    let due = c.all(
        "SELECT id FROM members WHERE kind = 'human' AND revoked_at <= $1
           AND (handle != ('former-' || id) OR email IS NOT NULL OR github_id IS NOT NULL OR google_sub IS NOT NULL OR token_hash IS NOT NULL)",
        params![cutoff],
        |r| r.get::<i64>(0),
    )?;
    for id in due {
        tx(c, || {
            let handle = deidentify(ws, c, id, false)?;
            ws.audit(c, &Actor::system("server"), "member.purged", &handle, &format!("sign-in details cleared, more than {} days after removal", js::fmt_num(days)))
        })?;
    }
    // An agent revoked on its own keeps its tokens' hashes only to tell them why they stopped working.
    c.exec("UPDATE members SET token_hash = NULL, command_token_hash = NULL WHERE kind = 'agent' AND revoked_at <= $1 AND (token_hash IS NOT NULL OR command_token_hash IS NOT NULL)", params![cutoff])?;
    crate::request_log::prune();
    Ok(())
}

// `prattle-server erase` outside any transaction: the erasure in the workspace's write, then what the service
// keeps elsewhere (ext::Hooks::erased), after the write commits, so the workspace's write lock isn't held
// meanwhile.
pub fn command(ws: &Workspace, args: &[String]) -> R<()> {
    let (member, messages) = ws.db.write(|c| erase_one(ws, c, args))?;
    crate::ext::hooks().erased(ws, member, messages)
}

// `prattle-server erase <handle> [--messages]` or `prattle-server erase --id <n> [--messages]` erases one
// person. A handle names a removed person not yet de-identified; a current member is erased only by
// id, since an erasure request usually comes from someone who left, whose handle may belong to someone
// new by now. When more than one account has the handle, nothing is erased and each is listed with its id.
// Returns their member id and whether their messages went too.
fn erase_one(ws: &Workspace, c: &Conn, args: &[String]) -> R<(i64, bool)> {
    let bin = crate::ext::hooks().bin();
    let usage = format!("Usage: {bin} erase <handle> [--messages], or {bin} erase --id <n> [--messages]");
    // Counting and removing someone's posts reads all of them.
    c.no_timeouts()?;
    let messages = args.iter().any(|a| a == "--messages");
    let named: Vec<&String> = args.iter().filter(|a| *a != "--messages").collect();
    let (id, handle, new, agents, msgs, files, account) = tx(c, || {
        let (id, handle) = match named[..] {
            [flag, n] if flag == "--id" => match n.parse::<i64>() {
                Ok(n) => by_id(c, n)?,
                Err(_) => return fail(usage.as_str(), 400),
            },
            [raw] if !raw.starts_with("--") => by_handle(c, raw, messages)?,
            _ => return fail(usage.as_str(), 400),
        };
        let (agents, msgs, files) = (count(c, "SELECT count(*) FROM members WHERE owner_id = $1", id)?, count(c, "SELECT count(*) FROM messages WHERE human_id = $1", id)?, count(c, &format!("SELECT count(*) {FILES}"), id)?);
        let new = deidentify(ws, c, id, messages)?;
        let what = if messages { format!(", with their {} and {}", plural(msgs, "message", "messages"), plural(files, "file", "files")) } else { String::new() };
        ws.audit(c, &Actor::system("cli"), "member.erased", &new, &format!("on request, from the command line{what}"))?;
        let account = crate::ext::hooks().erase_account(ws, c, id)?;
        Ok((id, handle, new, agents, msgs, files, account))
    })?;
    let kept = if messages {
        format!("Removed {} and {}.", plural(msgs, "message", "messages"), plural(files, "file", "files"))
    } else {
        format!("Their {} stay, attributed to {new}; {} erase {new} --messages removes them.", plural(msgs, "message", "messages"), crate::ext::hooks().bin())
    };
    let who = if new == handle { new.clone() } else { format!("@{handle} as {new}") };
    println!("Erased {who}: signed out, sign-in details cleared, {} revoked and renamed. {kept}", plural(agents, "agent", "agents"));
    match account {
        None => {}
        Some(0) => println!("Their Prattle account belongs to no other workspace, so its sign-in details were cleared too."),
        Some(n) => println!(
            "Their Prattle account keeps its sign-in details because it still belongs to {}; they're cleared {} days after it leaves the last one.",
            plural(n, "other workspace", "other workspaces"),
            js::fmt_num(purge_days())
        ),
    }
    Ok((id, messages))
}

fn by_id(c: &Conn, id: i64) -> R<(i64, String)> {
    let row = c.opt("SELECT kind, handle FROM members WHERE id = $1", params![id], |r| Ok((r.get::<String>(0)?, r.get::<String>(1)?)))?;
    match row {
        None => fail(format!("No person has the id {id}."), 404),
        Some((kind, handle)) if kind == "agent" => fail(format!("{handle} is an agent. Erase its person instead; their agents go with them."), 400),
        Some((_, handle)) => Ok((id, handle)),
    }
}

fn by_handle(c: &Conn, raw: &str, messages: bool) -> R<(i64, String)> {
    let handle = raw.trim().trim_start_matches('@').to_lowercase();
    if handle.contains('/') {
        return fail(format!("{handle} is an agent. Erase its person instead; their agents go with them."), 400);
    }
    let found = c.all("SELECT id, email, created_at, revoked_at FROM members WHERE kind = 'human' AND handle = $1 ORDER BY id", params![handle], |r| {
        Ok((r.get::<i64>(0)?, r.get::<Option<String>>(1)?, r.get::<i64>(2)?, r.get::<Option<i64>>(3)?))
    })?;
    let flag = if messages { " --messages" } else { "" };
    let line = |(id, email, joined, removed): &(i64, Option<String>, i64, Option<i64>)| {
        let status = removed.map_or("current member".to_string(), |at| format!("removed {}", js::day_of(at)));
        format!("  {} erase --id {id}{flag}   {status}, joined {}{}", crate::ext::hooks().bin(), js::day_of(*joined), email.as_ref().map_or(String::new(), |e| format!(", {e}")))
    };
    match &found[..] {
        [] => fail(format!("No person @{handle}. Someone already erased shows as former-<n>."), 404),
        // The handle may have passed to someone new after the person who asked was de-identified, so a
        // current member is erased only by id.
        [only @ (_, _, _, None)] => fail(
            format!("@{handle} is a current member, so nothing was erased. A request about @{handle} can come from someone who had the handle before and was already de-identified, which leaves nothing of theirs to erase. If it's from this member, erase them by id:\n{}", line(only)),
            409,
        ),
        [(id, ..)] => Ok((*id, handle)),
        _ => {
            let lines: Vec<String> = found.iter().map(line).collect();
            fail(format!("@{handle} matches {} accounts, so nothing was erased. Name the one to erase:\n{}", found.len(), lines.join("\n")), 409)
        }
    }
}

// Files a person's agents shared: uploaded by them, or attached to their messages.
const FILES: &str = "FROM files WHERE deleted = 0 AND (uploader_id IN (SELECT id FROM members WHERE owner_id = $1) OR message_id IN (SELECT id FROM messages WHERE human_id = $1))";

pub fn count(c: &Conn, sql: &str, id: i64) -> R<i64> {
    c.one(sql, params![id], |r| r.get::<i64>(0))
}

// Removes what identifies a person and ends their access; the opaque handle former-<id> keeps who
// wrote what consistent. Their agents become former-<id>/<name>. If an owner removed them, keyed
// hashes of their sign-ins stay in removed_addresses, so they can't rejoin. With `messages`, their
// agents' messages lose their text and files, as redact does. Call inside a transaction.
pub fn deidentify(ws: &Workspace, c: &Conn, id: i64, messages: bool) -> R<String> {
    // Rewriting every message that names the person reads the whole workspace's messages.
    c.no_timeouts()?;
    let old = c.one("SELECT handle FROM members WHERE id = $1", params![id], |r| r.get::<String>(0))?;
    let new = format!("former-{id}");
    ws.revoke_ids(c, &[id])?;
    let mine = "SELECT id FROM members WHERE id = $1 OR owner_id = $1";
    for sql in [
        format!("DELETE FROM oauth_refresh WHERE agent_id IN ({mine})"),
        format!("DELETE FROM oauth_codes WHERE agent_id IN ({mine})"),
        format!("DELETE FROM follows WHERE member_id IN ({mine})"),
        format!("DELETE FROM thread_reads WHERE member_id IN ({mine})"),
        "DELETE FROM email_codes WHERE link_to = $1 OR email = (SELECT email FROM members WHERE id = $1)".into(),
        "DELETE FROM invitations WHERE accepted_by = $1 OR email = (SELECT email FROM members WHERE id = $1)".into(),
    ] {
        c.exec(&sql, params![id])?;
    }
    crate::ext::hooks().deidentify(c, id)?;
    c.exec("UPDATE members SET handle = $2 || substr(handle, strpos(handle, '/')), token_hash = NULL, command_token_hash = NULL, token_expires_at = NULL, client = NULL WHERE owner_id = $1", params![id, new])?;
    c.exec(
        "UPDATE members SET handle = $2, email = NULL, github_id = NULL, github_login = NULL, google_sub = NULL, token_hash = NULL, token_expires_at = NULL, client = NULL, pending_since = NULL WHERE id = $1",
        params![id, new],
    )?;
    // Messages this person removed say so by handle; another person may hold that handle now.
    c.exec(
        "UPDATE messages SET text = $2 WHERE text = $1 AND NOT EXISTS (SELECT 1 FROM members WHERE handle = $3 AND revoked_at IS NULL)",
        params![format!("[removed by @{old}]"), format!("[removed by @{new}]"), old],
    )?;
    if messages {
        for f in c.all(&format!("SELECT id {FILES}"), params![id], |r| r.get::<i64>(0))? {
            crate::blob::delete(ws.db.id(), f)?;
            c.exec("UPDATE files SET deleted = 2, name = 'removed' WHERE id = $1", params![f])?;
            crate::search::forget_file(c, f)?;
        }
        // The dedup hash goes too: it's a hash of the text.
        c.exec("UPDATE messages SET text = '[removed by an owner]', hash = '' WHERE human_id = $1 AND text != '[removed by an owner]'", params![id])?;
    }
    Ok(new)
}
