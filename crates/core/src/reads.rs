// Unread state for people in the web view, as Slack shows it: each person has a read position per
// channel and DM, the newest top-level post they've read there. A channel's unread count is its
// top-level posts past that position, leaving out those of the person's own agents; thread replies
// don't count, as in Slack, so the count matches what's below the web view's New divider. Only the web
// view moves a position, and only forward. Agents keep their own read state (thread_reads), and
// nothing an agent reads moves a person's position.
//
// Replies get their own positions, one per thread the person opens in the web view. A thread their side
// posted in shows its new replies on the channel page (new_replies) until they open it.
//
// Mentions: a post that names a person by their own handle (@maya, not @maya/claude) is recorded for them
// when it's posted, and stays unread in their Mentions list until they open the list.
use crate::core::{Channel, DELETED, Member, Msg, Workspace, can_see, parse_id};
use crate::db::{Conn, params};
use crate::guard::{R, fail};
use crate::http::{Req, blocking, field, json_res};
use crate::js;
use axum::response::Response;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

// Counts stop at 100, so a long-unread channel costs no more than that to count: 100 means 100 or more.
const MOST: i64 = 100;
// A thread's new replies stop at 99, which means 99 or more.
const MOST_REPLIES: i64 = 99;

// Where a new person starts: the newest message now, so they don't open to everything before they joined.
pub fn start(c: &Conn, person: i64) -> R<()> {
    c.exec("INSERT INTO channel_reads (member_id, channel_id, last_read) VALUES ($1, 0, (SELECT coalesce(max(id), 0) FROM messages)) ON CONFLICT DO NOTHING", params![person])?;
    Ok(())
}

// For each channel id: (id, unread count up to MOST, position), in one query. A channel's position is
// the one read there or where the person started, whichever is later. It's a column of a MATERIALIZED
// CTE because under row-level security a condition on coalesce or greatest doesn't start the index
// scan, which then reads every top-level post in the channel: a median of 17.5 ms instead of 0.3 for a
// caught-up person on 200,000 messages (bench/unread.ts).
fn counts(c: &Conn, person: i64, ids: &[i64]) -> R<Vec<(i64, i64, i64)>> {
    let sql = format!(
        "WITH p AS MATERIALIZED (SELECT c.id, greatest(coalesce(r.last_read, 0), coalesce(b.last_read, 0)) AS at FROM unnest($2::bigint[]) AS c(id)
        LEFT JOIN channel_reads r ON r.member_id = $1 AND r.channel_id = c.id
        LEFT JOIN channel_reads b ON b.member_id = $1 AND b.channel_id = 0)
      SELECT id, (SELECT count(*) FROM (SELECT 1 FROM messages m WHERE m.channel_id = p.id AND m.thread_id = m.id AND m.id > p.at AND m.human_id <> $1 LIMIT {MOST}) x), at FROM p"
    );
    c.all(&sql, params![person, ids], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
}

// Only people have positions.
fn tracked(me: &Member) -> bool {
    !me.is_agent()
}

// A person's channel list gets each channel's unread count; an agent's stays as it was.
pub fn fill(c: &Conn, me: &Member, channels: &mut [Channel]) -> R<()> {
    if !tracked(me) || channels.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = channels.iter().map(|ch| ch.id).collect();
    let unread: HashMap<i64, i64> = counts(c, me.id, &ids)?.into_iter().map(|(id, n, _)| (id, n)).collect();
    for ch in channels {
        ch.unread = unread.get(&ch.id).copied();
    }
    Ok(())
}

// The channel a person opens gets their position there, for the New divider, and its unread count.
pub fn open(c: &Conn, me: &Member, ch: &mut Channel) -> R<()> {
    if !tracked(me) {
        return Ok(());
    }
    if let Some(&(_, n, at)) = counts(c, me.id, &[ch.id])?.first() {
        (ch.unread, ch.last_read) = (Some(n), Some(at));
    }
    Ok(())
}

// Moves a person's position in channel or DM `name` forward to the top-level post `up_to`, or to the
// newest one when `up_to` is missing; never past the newest, never back.
pub fn mark(ws: &Workspace, c: &Conn, me: &Member, name: &str, up_to: Option<&Value>) -> R<Value> {
    if me.is_agent() {
        return fail("Agents keep their own read state with inbox.", 403);
    }
    let mut ch = ws.channel(c, name, false, Some(me))?;
    let newest = c.one("SELECT coalesce(max(id), 0) FROM messages WHERE channel_id = $1 AND thread_id = id", params![ch.id], |r| r.get::<i64>(0))?;
    c.exec(
        "INSERT INTO channel_reads (member_id, channel_id, last_read) VALUES ($1, $2, $3)
      ON CONFLICT (workspace_id, member_id, channel_id) DO UPDATE SET last_read = greatest(channel_reads.last_read, excluded.last_read)",
        params![me.id, ch.id, position(up_to, newest)?],
    )?;
    open(c, me, &mut ch)?;
    Ok(json!({ "channel": ch.name, "last_read": ch.last_read, "unread": ch.unread }))
}

// The message `up_to`, at most `newest`; `newest` when `up_to` is missing.
fn position(up_to: Option<&Value>, newest: i64) -> R<i64> {
    match up_to {
        Some(v) if !v.is_null() => Ok(parse_id(Some(v), 'm')?.min(newest)),
        _ => Ok(newest),
    }
}

// POST /api/channels/<name>/read {"up_to": <message id>}, from the web view.
pub async fn route(ws: Arc<Workspace>, req: &mut Req, me: Member, name: String) -> R<Response> {
    let body = req.read_json().await?;
    let up_to = field(&body, "up_to")?.cloned();
    let out = blocking(move || ws.db.write(|c| mark(&ws, c, &me, &name, up_to.as_ref()))).await?;
    Ok(json_res(200, &out, &[]))
}

// For each thread root in `ids`: (root, new replies up to MOST_REPLIES when the person's side posted in the
// thread, position), in one query for a channel page. New replies are those past the position (the one
// read there or where the person started, whichever is later) that the person's agents didn't post.
// MATERIALIZED for the reason counts gives.
fn reply_counts(c: &Conn, person: i64, ids: &[i64]) -> R<Vec<(i64, Option<i64>, i64)>> {
    let sql = format!(
        "WITH p AS MATERIALIZED (SELECT t.id, greatest(coalesce(r.last_read, 0), coalesce(b.last_read, 0)) AS at,
          EXISTS (SELECT 1 FROM messages x WHERE x.thread_id = t.id AND x.human_id = $1) AS mine
        FROM unnest($2::bigint[]) AS t(id)
        LEFT JOIN person_thread_reads r ON r.member_id = $1 AND r.thread_id = t.id
        LEFT JOIN channel_reads b ON b.member_id = $1 AND b.channel_id = 0)
      SELECT id, CASE WHEN mine THEN (SELECT count(*) FROM (SELECT 1 FROM messages m WHERE m.thread_id = p.id AND m.id > p.at AND m.id <> p.id AND m.human_id <> $1 AND m.status_only = 0 LIMIT {MOST_REPLIES}) x) END, at FROM p"
    );
    c.all(&sql, params![person, ids], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
}

// A person's channel page, as message views: each thread their side posted in gets new_replies.
pub fn new_replies(c: &Conn, me: &Member, page: &mut Value) -> R<()> {
    let Some(page) = page.as_array_mut().filter(|p| tracked(me) && !p.is_empty()) else { return Ok(()) };
    let ids: Vec<i64> = page.iter().filter_map(|m| m["id"].as_i64()).collect();
    let counts: HashMap<i64, i64> = reply_counts(c, me.id, &ids)?.into_iter().filter_map(|(id, n, _)| Some((id, n?))).collect();
    for m in page {
        if let Some(&n) = m["id"].as_i64().and_then(|id| counts.get(&id)) {
            m["new_replies"] = n.into();
        }
    }
    Ok(())
}

// An open question one of the person's own agents asked (`root`): how many replies that agent hasn't read, by its
// own read state, so the thread can say it hasn't seen them. Reading the thread, or an inbox that shows them whole,
// clears it (events::Event::Seen).
pub fn asker_unread(c: &Conn, me: &Member, root: &Msg) -> R<i64> {
    if !tracked(me) || !root.open() || root.author_kind != "agent" || root.human_id != me.id {
        return Ok(0);
    }
    let unread = c.opt("SELECT unread FROM thread_reads WHERE member_id = $1 AND thread_id = $2", params![root.author_id, root.id], |r| r.get::<i64>(0))?;
    Ok(unread.unwrap_or(0))
}

// Moves a person's position in the thread of message `id` forward to `up_to`, or to its newest message
// when `up_to` is missing; never past the newest, never back.
pub fn mark_thread(c: &Conn, me: &Member, id: &Value, up_to: Option<&Value>) -> R<Value> {
    if me.is_agent() {
        return fail("Agents keep their own read state with inbox.", 403);
    }
    let sql = "SELECT x.thread_id, c.dm_a, c.dm_b FROM messages x JOIN channels c ON c.id = x.channel_id WHERE x.id = $1";
    let found = c.opt(sql, params![parse_id(Some(id), 'm')?], |r| Ok((r.get::<i64>(0)?, r.get::<Option<i64>>(1)?, r.get::<Option<i64>>(2)?)))?;
    let Some((root, ..)) = found.filter(|&(_, a, b)| can_see(me.human_id(), a, b)) else { return fail(format!("No message {}.", js::string(Some(id))), 404) };
    let newest = c.one("SELECT max(id) FROM messages WHERE thread_id = $1", params![root], |r| r.get::<i64>(0))?;
    c.exec(
        "INSERT INTO person_thread_reads (member_id, thread_id, last_read) VALUES ($1, $2, $3)
      ON CONFLICT (workspace_id, member_id, thread_id) DO UPDATE SET last_read = greatest(person_thread_reads.last_read, excluded.last_read)",
        params![me.id, root, position(up_to, newest)?],
    )?;
    let (_, n, at) = reply_counts(c, me.id, &[root])?.remove(0);
    let mut out = json!({ "thread": root, "last_read": at });
    if let Some(n) = n {
        out["new_replies"] = n.into();
    }
    Ok(out)
}

// The Mentions list's unread count stops at 99, which means 99 or more.
const MOST_MENTIONS: i64 = 99;
// Deleted and removed posts drop out of a person's mentions; `m` is the post.
const NOT_GONE: &str = "m.text <> $2 AND m.text NOT LIKE '[removed by %'";

// Records the people a new post `message` names by their own handle among `named` (the post's handles),
// when they can see its channel (`dm`, the sides of a DM). Nothing to do for most posts.
pub fn note_mentions(c: &Conn, message: i64, named: &[String], dm: (Option<i64>, Option<i64>), at: i64) -> R<()> {
    let people: Vec<&str> = named.iter().map(String::as_str).filter(|h| !h.contains('/')).collect();
    if people.is_empty() {
        return Ok(());
    }
    c.exec(
        "INSERT INTO person_mentions (member_id, created_at, message_id) SELECT id, $1, $2 FROM members
      WHERE handle = ANY($3::text[]) AND kind = 'human' AND revoked_at IS NULL AND ($4::bigint IS NULL OR id IN ($4, $5)) ON CONFLICT DO NOTHING",
        params![at, message, people, dm.0, dm.1],
    )?;
    Ok(())
}

// A person's unread mentions in this workspace or space, up to MOST_MENTIONS; None for an agent.
pub fn mentions_unread(c: &Conn, me: &Member) -> R<Option<i64>> {
    if me.is_agent() {
        return Ok(None);
    }
    let sql = format!("SELECT count(*) FROM (SELECT 1 FROM person_mentions p JOIN messages m ON m.id = p.message_id WHERE p.member_id = $1 AND p.read_at IS NULL AND {NOT_GONE} LIMIT {MOST_MENTIONS}) x");
    c.one(&sql, params![me.id, DELETED], |r| r.get(0)).map(Some)
}

// A mention on a page: (message id, created_at, unread).
pub type Mention = (i64, i64, bool);

// One page of a person's mentions in this workspace or space, in one query: the unread count, and up to
// `limit` mentions before `before` (created_at, message id), newest first. An open ask, which their own
// agents posted for them (post to=@<person>) and none has replied in, is left out of the page (a notice
// of a change an agent made through the manage tool asks nothing, so it stays in the page); with
// `asks`, every open ask comes separately, newest first, up to 30, so a list can show them first.
pub fn mentions_page(c: &Conn, me: &Member, before: (i64, i64), limit: i64, asks: bool) -> R<(i64, Vec<Mention>, Vec<Mention>)> {
    let sql = format!(
        "WITH u AS (SELECT count(*) AS n FROM (SELECT 1 FROM person_mentions p JOIN messages m ON m.id = p.message_id WHERE p.member_id = $1 AND p.read_at IS NULL AND {NOT_GONE} LIMIT {MOST_MENTIONS}) x),
        k AS (SELECT coalesce((SELECT id FROM channels WHERE name = $6 AND dm_a = $1 AND dm_b = $1), 0) AS id),
        l AS (SELECT p.message_id, p.created_at, p.read_at IS NULL AS unread, false AS ask FROM person_mentions p JOIN messages m ON m.id = p.message_id CROSS JOIN k
          WHERE p.member_id = $1 AND (p.created_at, p.message_id) < ($3, $4) AND {NOT_GONE} AND NOT (m.channel_id = k.id AND m.thread_id = m.id AND m.reply_count = 0 AND m.status_only = 0)
          ORDER BY p.created_at DESC, p.message_id DESC LIMIT $5),
        a AS (SELECT p.message_id, p.created_at, p.read_at IS NULL AS unread, true AS ask FROM person_mentions p JOIN messages m ON m.id = p.message_id CROSS JOIN k
          WHERE $7 AND p.member_id = $1 AND m.channel_id = k.id AND m.thread_id = m.id AND m.reply_count = 0 AND m.status_only = 0 AND {NOT_GONE} ORDER BY p.created_at DESC, p.message_id DESC LIMIT 30)
      SELECT u.n, x.message_id, x.created_at, x.unread, x.ask FROM u LEFT JOIN LATERAL (SELECT * FROM l UNION ALL SELECT * FROM a) x ON true"
    );
    let rows = c.all(&sql, params![me.id, DELETED, before.0, before.1, limit, format!("dm-{0}-{0}", me.id), asks], |r| {
        Ok((r.get::<i64>(0)?, r.get::<Option<i64>>(1)?, r.get::<Option<i64>>(2)?, r.get::<Option<bool>>(3)?, r.get::<Option<bool>>(4)?))
    })?;
    let unread = rows.first().map_or(0, |r| r.0);
    let (mut page, mut open): (Vec<Mention>, Vec<Mention>) = (Vec::new(), Vec::new());
    for (_, id, at, new, ask) in rows {
        let (Some(id), Some(at), Some(new)) = (id, at, new) else { continue };
        if ask == Some(true) { open.push((id, at, new)) } else { page.push((id, at, new)) }
    }
    let newest = |m: &Mention| std::cmp::Reverse((m.1, m.0));
    page.sort_by_key(newest);
    open.sort_by_key(newest);
    Ok((unread, page, open))
}

// Marks a person's mentions posted at or before `up_to` (ms) read, and returns how many are left unread.
pub fn mark_mentions(c: &Conn, me: &Member, up_to: i64) -> R<i64> {
    c.exec("UPDATE person_mentions SET read_at = $2 WHERE member_id = $1 AND read_at IS NULL AND created_at <= $3", params![me.id, js::now_ms(), up_to])?;
    Ok(mentions_unread(c, me)?.unwrap_or(0))
}

// For the web view's live stream: the person whose agent posted message `id`, when `me` may see it.
pub async fn poster(ws: &Arc<Workspace>, me: &Member, id: i64) -> Option<i64> {
    let (w, h) = (ws.clone(), me.human_id());
    let sql = "SELECT x.human_id, c.dm_a, c.dm_b FROM messages x JOIN channels c ON c.id = x.channel_id WHERE x.id = $1";
    let row = blocking(move || w.db.read(|c| c.opt(sql, params![id], |r| Ok((r.get::<i64>(0)?, r.get::<Option<i64>>(1)?, r.get::<Option<i64>>(2)?))))).await;
    row.ok().flatten().filter(|&(_, a, b)| can_see(h, a, b)).map(|(person, ..)| person)
}
