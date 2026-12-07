// Search: candidates from the full-text index, ranked in Rust by BM25 with votes, accepted answers and age.
use crate::core::{DAY, Found, Member, Msg, Workspace, clamp, visible_to};
use crate::db::{Conn, Row, ToArg, params};
use crate::guard::{R, fail};
use crate::js;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}_]+").expect("word pattern"));
// A message deleted by its author or removed by an owner (core.rs's gone()) is never a result: its text is
// the placeholder, still indexed. Replies to it stay results. `m` is the table's alias with its dot, or "".
fn live(m: &str) -> String {
    format!("{m}text <> '[deleted by its author]' AND {m}text NOT LIKE '[removed by %'")
}
fn gone(text: &str) -> bool {
    text == "[deleted by its author]" || text.starts_with("[removed by ")
}
// messages.tsv is built with prattle_english, English stemming without a stop list, over the text with
// . / : @ \ < > - made spaces, so paths, hosts, versions and dotted names split into words (V1__init.sql).
// A file name's words, split the same way (V1__init.sql's files_name index).
const FILE_NAME: &str = r"to_tsvector('prattle_english'::regconfig, translate(f.name, './:@\<>-', '        '))";
const STOP: [&str; 29] = ["a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "how", "i", "in", "is", "it", "of", "on", "or", "that", "the", "this", "to", "was", "what", "when", "where", "which", "why", "with"];

// A stem cut from a word by UTF-16 units, as String.slice does: it can end in half of a surrogate pair.
struct Stem {
    text: String,
    high: Option<u16>,
}

impl Stem {
    fn new(w: &str) -> Stem {
        let n = js::utf16_len(w);
        let cut = 4.max(n.saturating_sub(2));
        let mut text = String::new();
        let mut units = 0;
        for c in w.chars() {
            let len = c.len_utf16();
            if units + len <= cut {
                text.push(c);
                units += len;
            } else {
                let mut buf = [0u16; 2];
                let high = (units < cut).then(|| c.encode_utf16(&mut buf)[0]);
                return Stem { text, high };
            }
        }
        Stem { text, high: None }
    }
    fn high_at(&self, s: &str) -> bool {
        match self.high {
            None => true,
            Some(h) => s.chars().next().is_some_and(|c| c.len_utf16() == 2 && c.encode_utf16(&mut [0; 2])[0] == h),
        }
    }
    fn starts(&self, token: &str) -> bool {
        token.starts_with(&self.text) && self.high_at(&token[self.text.len()..])
    }
    fn index_in(&self, hay: &str) -> Option<usize> {
        let mut from = 0;
        while let Some(i) = hay[from..].find(&self.text) {
            let at = from + i;
            if self.high_at(&hay[at + self.text.len()..]) {
                return Some(js::utf16_len(&hay[..at]));
            }
            from = at + hay[at..].chars().next().map_or(1, char::len_utf8);
        }
        None
    }
}

impl Workspace {
    pub fn search(&self, c: &Conn, me: &Member, a: &Map<String, Value>) -> R<Vec<Found>> {
        let limit = clamp(js::number(a.get("limit")), 5.0, 20.0);
        let status = match a.get("status") {
            Some(Value::String(s)) if s == "unanswered" || s == "answered" => Some(s.as_str()),
            v if js::truthy(v) => return fail("status must be \"unanswered\" or \"answered\".", 400),
            _ => None,
        };
        let h = me.human_id();
        // in:#channel and from:@person (or @person/agent) in the query narrow it as the web's do. One naming
        // nothing finds nothing; the channel argument wins over in: and is still an error when unknown.
        let (text, typed_in, typed_from) = if js::truthy(a.get("query")) { typed_scope(&js::string(a.get("query"))) } else { (String::new(), None, None) };
        let typed = typed_in.is_some() || typed_from.is_some();
        let ch = if js::truthy(a.get("channel")) {
            Some(self.channel(c, &js::string_or_empty(a.get("channel")), false, Some(me))?)
        } else if let Some(name) = typed_in {
            match self.channel(c, &name, false, Some(me)) {
                Ok(ch) => Some(ch),
                Err(e) if e.status == 404 || e.status == 403 => return Ok(Vec::new()),
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let from = match typed_from {
            None => None,
            Some(handle) => {
                let Some(found) = author_filter(c, &handle)? else { return Ok(Vec::new()) };
                Some(found)
            }
        };

        // status=unanswered leaves out questions this member's side has replied in, as the inbox does.
        const REPLIED: &str = "EXISTS (SELECT 1 FROM messages y WHERE y.thread_id = messages.id AND y.id <> y.thread_id AND y.human_id = $2)";
        if js::trim(&text).is_empty() {
            if status.is_none() && !typed {
                return fail("Give a query, a status, or both.", 400);
            }
            let n = limit as i64;
            let mut args: Vec<&dyn ToArg> = vec![&n, &h];
            let mut scope = String::new();
            if let Some(ch) = &ch {
                args.push(&ch.id);
                scope.push_str(&format!(" AND channel_id = ${}", args.len()));
            }
            if let Some((col, id)) = &from {
                args.push(id);
                scope.push_str(&format!(" AND {col} = ${}", args.len()));
            }
            let Some(status) = status else {
                // in:#channel or from:@person alone: the newest messages there, each thread once by its newest,
                // as the web lists them.
                let sql = format!(
                    "SELECT s.id, messages.id, messages.accepted_id, CASE WHEN messages.accepted_id IS NOT NULL THEN {BETTER} END FROM
          (SELECT max(id) AS id, thread_id FROM (SELECT id, thread_id FROM messages WHERE {live}{scope} AND {visible} ORDER BY id DESC LIMIT 1000) n
            GROUP BY thread_id ORDER BY 1 DESC LIMIT $1) s JOIN messages ON messages.id = s.thread_id ORDER BY s.id DESC",
                    live = live(""),
                    visible = visible_to("$2", None)
                );
                let found: Vec<[Option<i64>; 4]> = c.all(&sql, &args, |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]))?;
                let ids: Vec<i64> = found.iter().flatten().flatten().copied().collect();
                let msgs: HashMap<i64, Msg> = self.messages(c, &ids)?.into_iter().map(|m| (m.id, m)).collect();
                let at = |id: Option<i64>| id.and_then(|id| msgs.get(&id).cloned());
                return Ok(found
                    .iter()
                    .filter_map(|&[hit, root, accepted, better]| {
                        let hit = at(hit.filter(|&h| Some(h) != root));
                        Some(Found {
                            accepted: at(accepted.filter(|&a| hit.as_ref().is_none_or(|h| h.id != a))),
                            hit: hit.map(|h| {
                                let s = window16(&h.text, None);
                                (h, s)
                            }),
                            root_snip: None,
                            better: at(better),
                            score: 0.0,
                            some: false,
                            root: at(root)?,
                        })
                    })
                    .collect());
            };
            let sql = format!(
                "SELECT id, accepted_id, {BETTER} AS better FROM messages WHERE question = 1 AND {live} AND {}
        {scope} AND {visible} ORDER BY {} id DESC LIMIT $1",
                if status == "unanswered" { format!("accepted_id IS NULL AND closed_id IS NULL AND NOT {REPLIED}") } else { "accepted_id IS NOT NULL".into() },
                if status == "answered" { "(up - down) DESC," } else { "" },
                live = live(""),
                visible = visible_to("$2", None)
            );
            let found: Vec<(i64, Option<i64>, Option<i64>)> = c.all(&sql, &args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            // The questions, their accepted answers and better answers, in one statement.
            let ids: Vec<i64> = found.iter().flat_map(|f| [Some(f.0), f.1, f.2]).flatten().collect();
            let msgs: HashMap<i64, Msg> = self.messages(c, &ids)?.into_iter().map(|m| (m.id, m)).collect();
            let at = |id: Option<i64>| id.and_then(|id| msgs.get(&id).cloned());
            return Ok(found.iter().filter_map(|&(id, accepted, better)| Some(Found { root: at(Some(id))?, hit: None, root_snip: None, accepted: at(accepted), better: at(better), score: 0.0, some: false })).collect());
        }

        let lowered = text.to_lowercase();
        let mut words: Vec<&str> = Vec::new();
        for w in WORD.find_iter(&lowered).map(|m| m.as_str()) {
            if !STOP.contains(&w) && !words.contains(&w) {
                words.push(w);
            }
        }
        words.truncate(12);
        if words.is_empty() {
            return fail("Search needs at least one meaningful word.", 400);
        }
        // Ranking every match (Postgres's ts_rank_cd) reads each word's whole match list,
        // which grows with history. Instead: the complete match lists of the query's rarer words (an old
        // answer sharing an unusual word, like an error code, is never cut off), plus the newest messages
        // with any of the words when that gives too few (for vague queries), ranked by BM25 with each word's
        // rarity counted across the workspace. Only messages this member can see are taken, so a hidden DM
        // can't change which messages come back; a common word's weight can come from the common-word memory
        // (below), counted for another member of the workspace up to 10 minutes ago.
        // These queries run as prattle_search so the full-text index is used, and filter the workspace themselves.
        const RARE: usize = 500;
        const SCOPED: i64 = 400;
        // The kinds of candidate rows, beside each word's own (1, 2, ...).
        const TOTAL: i64 = 0;
        const SCOPE: i64 = -2;
        const NAMES: i64 = -3;
        const TEXT: i64 = -4;
        let ws = self.db.id();
        // The last word, when it's a number, matches as a prefix ("429" finds 429s), as the web's last word does.
        let number = words.last().filter(|w| w.bytes().all(|b| b.is_ascii_digit())).map(|w| format!("{w}:*"));
        let last = words.len() - 1;
        let keys: Vec<&str> = words.iter().enumerate().map(|(i, w)| if i == last { number.as_deref().unwrap_or(w) } else { w }).collect();
        // The words picked, but the number, for websearch_to_tsquery; with the number, the condition adds it with op.
        let pick = |on: &dyn Fn(usize) -> bool, sep: &str| words.iter().enumerate().filter(|&(i, _)| on(i) && !(i == last && number.is_some())).map(|(_, w)| *w).collect::<Vec<_>>().join(sep);
        let tsq = |text: Option<usize>, number: Option<usize>, op: &str| match (text, number) {
            (Some(t), Some(n)) => format!("(websearch_to_tsquery('prattle_english', ${t}) {op} to_tsquery('prattle_english', ${n}))"),
            (Some(t), None) => format!("websearch_to_tsquery('prattle_english', ${t})"),
            (_, Some(n)) => format!("to_tsquery('prattle_english', ${n})"),
            (None, None) => unreachable!("a query has a word"),
        };
        let any_word = pick(&|_| true, " or ");
        // Common words counted in the last 10 minutes skip their lists (the common-word memory, below).
        let known: Vec<Option<(f64, f64)>> = {
            let mut memory = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
            keys.iter().map(|w| memory.recall(ws, w)).collect()
        };
        let all_known = known.iter().all(Option::is_some);
        // Attached files, as the messages are taken: with any word not known to be common, or with every
        // word when all are.
        let file_query = if all_known { pick(&|_| true, " ") } else { pick(&|i| known[i].is_none(), " or ") };
        let file_number = number.as_ref().filter(|_| all_known || known[last].is_none());
        // The candidates, in one statement: the workspace's newest id; each word's newest RARE matches, but a
        // remembered common word's; with in: or from:, the newest SCOPED with any word inside them, so the
        // narrowing can't leave those out; and the newest 50 file names and 50 parts of file text, with their
        // text. Each word is a branch of its own with the word as a constant, so Postgres plans it by how
        // common the word is, which a LATERAL over the words can't.
        let (lists, common, pool, file_hits, total) = c.as_search_role(|c| {
            let visible = visible_to("$2", Some("$1"));
            let mut args: Vec<&dyn ToArg> = vec![&ws, &h];
            let newest = |k: i64, q: &str, n: i64, scope: &str| {
                format!("(SELECT {k}::bigint, id, NULL::bigint, NULL::bigint, NULL::text, NULL::text FROM messages WHERE workspace_id = $1 AND tsv @@ {q} AND {visible}{scope} ORDER BY id DESC LIMIT {n})")
            };
            let mut parts = vec![format!("(SELECT {TOTAL}::bigint AS k, max(id) AS id, NULL::bigint AS fid, NULL::bigint AS part, NULL::text AS name, NULL::text AS body FROM messages WHERE workspace_id = $1)")];
            for (i, w) in keys.iter().enumerate() {
                if known[i].is_none() {
                    args.push(w);
                    let k = i as i64 + 1;
                    let q = if i == last && number.is_some() { tsq(None, Some(args.len()), "") } else { tsq(Some(args.len()), None, "") };
                    parts.push(newest(k, &q, RARE as i64, ""));
                }
            }
            if ch.is_some() || from.is_some() {
                let t = (!any_word.is_empty()).then(|| {
                    args.push(&any_word);
                    args.len()
                });
                let n = number.as_ref().map(|n| {
                    args.push(n);
                    args.len()
                });
                let mut scope = String::new();
                if let Some(ch) = &ch {
                    args.push(&ch.id);
                    scope.push_str(&format!(" AND channel_id = ${}", args.len()));
                }
                if let Some((col, id)) = &from {
                    args.push(id);
                    scope.push_str(&format!(" AND {col} = ${}", args.len()));
                }
                parts.push(newest(SCOPE, &tsq(t, n, "||"), SCOPED, &scope));
            }
            let t = (!file_query.is_empty()).then(|| {
                args.push(&file_query);
                args.len()
            });
            let n = file_number.map(|n| {
                args.push(n);
                args.len()
            });
            let q = tsq(t, n, if all_known { "&&" } else { "||" });
            parts.push(format!(
                "(SELECT {NAMES}::bigint, f.message_id, f.id, -1::bigint, f.name COLLATE \"default\", NULL::text FROM files f JOIN messages m ON m.workspace_id = $1 AND m.id = f.message_id
          WHERE f.workspace_id = $1 AND f.ready = 1 AND f.deleted = 0 AND {FILE_NAME} @@ {q} AND m.{visible} ORDER BY f.message_id DESC LIMIT 50)"
            ));
            parts.push(format!(
                "(SELECT {TEXT}::bigint, f.message_id, f.id, t.part, f.name COLLATE \"default\", t.body COLLATE \"default\" FROM file_text t JOIN files f ON f.workspace_id = $1 AND f.id = t.file_id JOIN messages m ON m.workspace_id = $1 AND m.id = f.message_id
          WHERE t.workspace_id = $1 AND t.tsv @@ {q} AND f.ready = 1 AND f.deleted = 0 AND m.{visible} ORDER BY f.message_id DESC LIMIT 50)"
            ));
            let mut total = 0.0;
            let mut lists: Vec<Vec<i64>> = vec![Vec::new(); words.len()];
            let (mut scoped, mut file_hits) = (Vec::new(), Vec::new());
            for (k, id, fid, part, name, body) in c.all(&parts.join("\n        UNION ALL "), &args, |r| {
                Ok((r.get::<i64>(0)?, r.get::<Option<i64>>(1)?, r.get::<Option<i64>>(2)?, r.get::<Option<i64>>(3)?, r.get::<Option<String>>(4)?, r.get::<Option<String>>(5)?))
            })? {
                match (k, id) {
                    (TOTAL, _) => total = id.unwrap_or(0) as f64,
                    (_, None) => {}
                    (SCOPE, Some(id)) => scoped.push(id),
                    (NAMES | TEXT, Some(id)) => file_hits.push((id, fid.unwrap_or(0), part.unwrap_or(-1), name.unwrap_or_default(), body)),
                    (k, Some(id)) => lists[k as usize - 1].push(id),
                }
            }
            // A rare word's list is complete, so its count is exact. A common word's newest RARE matches span
            // part of the message ids, which gives its number of matches without counting them all; that
            // number is remembered, and the word's list skipped, for 10 minutes. Rare words are always live.
            let common: Vec<Option<f64>> = {
                let mut memory = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
                keys
                    .iter()
                    .zip(&known)
                    .zip(&lists)
                    .map(|((w, known), list)| match known {
                        Some((n, then)) => Some(n * (total / then)),
                        None if list.len() >= RARE => {
                            let n = (RARE as f64 * total) / (total - *list.iter().min().unwrap_or(&0) as f64 + 1.0);
                            memory.remember(ws, w, n, total);
                            Some(n)
                        }
                        None => None,
                    })
                    .collect()
            };
            let mut pool: Vec<i64> = Vec::new();
            let mut in_pool: HashSet<i64> = HashSet::new();
            let mut add = |id: i64, pool: &mut Vec<i64>| {
                if in_pool.insert(id) {
                    pool.push(id);
                }
            };
            let mut order: Vec<usize> = (0..words.len()).filter(|&i| common[i].is_none()).collect();
            order.sort_by_key(|&i| lists[i].len());
            for i in order {
                if pool.len() + lists[i].len() > 1200 {
                    break;
                }
                for &id in &lists[i] {
                    add(id, &mut pool);
                }
            }
            for &id in &scoped {
                add(id, &mut pool);
            }
            // Too few, as when every word is common: the newest with any word. With every word rare that adds
            // nothing, as each word's list is complete and the pool too small for the cap above to have cut one.
            // Taking the newest with every word as well was 43% of search's Postgres time on 1M messages, and
            // the eval's results were the same without it.
            if (pool.len() as f64) < limit && common.iter().any(Option::is_some) {
                let mut args: Vec<&dyn ToArg> = vec![&ws];
                let t = (!any_word.is_empty()).then(|| {
                    args.push(&any_word);
                    args.len()
                });
                args.push(&h);
                let visible = visible_to(&format!("${}", args.len()), Some("$1"));
                let n = number.as_ref().map(|n| {
                    args.push(n);
                    args.len()
                });
                let sql = format!("SELECT id FROM messages WHERE workspace_id = $1 AND tsv @@ {} AND {visible} ORDER BY id DESC LIMIT 200", tsq(t, n, "||"));
                for id in c.all(&sql, &args, |r| r.get::<i64>(0))? {
                    add(id, &mut pool);
                }
            }
            Ok((lists, common, pool, file_hits, total))
        })?;
        // The candidates and their thread roots in one statement, each with whether this member's side replied
        // in it and, for a question, its better answer (core.rs's better_answer_id). Every candidate is in a
        // channel this member can see, as each candidate query checks, and so is its root.
        let mut ids = pool.clone();
        ids.extend(file_hits.iter().map(|f| f.0));
        let unanswered = status == Some("unanswered");
        let rows: HashMap<i64, SearchRow> =
            c.all(&format!("{} WHERE id = ANY($1) OR id = ANY(ARRAY(SELECT thread_id FROM messages WHERE id = ANY($1)))", *SEARCH_COLS), params![ids, h, unanswered], search_row)?.into_iter().map(|r| (r.id, r)).collect();
        let stems: Vec<Stem> = words.iter().map(|w| Stem::new(w)).collect();
        let count = |text: &str| -> (usize, Vec<usize>) {
            let lower = text.to_lowercase();
            let tokens: Vec<&str> = WORD.find_iter(&lower).map(|m| m.as_str()).collect();
            (tokens.len(), stems.iter().map(|st| tokens.iter().filter(|t| st.starts(t)).count()).collect())
        };
        // Each message, then each matching file (its name, or its name and a part of its text) as a
        // document of its message's.
        let mut sorted = pool.clone();
        sorted.sort_unstable();
        let mut docs: Vec<(SearchRow, usize, Vec<usize>, Option<FileHit>)> = Vec::new();
        for id in sorted {
            if let Some(r) = rows.get(&id).filter(|r| !gone(&r.text)) {
                let (len, tf) = count(&r.text);
                docs.push((r.clone(), len, tf, None));
            }
        }
        let messages = docs.len();
        let avg_len = if messages == 0 { 20.0 } else { docs.iter().map(|d| d.1).sum::<usize>() as f64 / messages as f64 };
        for (mid, fid, _, name, body) in &file_hits {
            let Some(r) = rows.get(mid) else { continue };
            let (len, tf) = count(&body.as_ref().map_or_else(|| name.clone(), |b| format!("{name}\n{b}")));
            // A long file counts as a long message, so one mention deep in a log doesn't outrank a message about it.
            docs.push((r.clone(), len.min((2.0 * avg_len) as usize), tf, Some(FileHit { id: *fid, name: name.clone(), body: body.clone() })));
        }
        let idf: Vec<f64> = lists
            .iter()
            .zip(&common)
            .map(|(list, common)| {
                let n = common.unwrap_or(list.len() as f64);
                (1.0 + (total.max(n) - n + 0.5) / (n + 0.5)).ln()
            })
            .collect();
        let bm25 = |len: usize, tf: &[usize]| -> f64 {
            tf.iter().enumerate().fold(0.0, |sum, (i, &f)| {
                let f = f as f64;
                sum + (idf[i] * f * 2.2) / (f + 1.2 * (0.25 + (0.75 * len as f64) / avg_len))
            })
        };

        let mut best: Vec<(i64, f64, usize)> = Vec::new();
        let mut best_at: HashMap<i64, usize> = HashMap::new();
        // Each thread's best match that's an accepted answer or has more 👍 than 👎: the one shown when the thread's
        // best match has more 👎 than 👍.
        let mut good: HashMap<i64, (f64, usize)> = HashMap::new();
        let now = js::now_ms() as f64;
        for (d, (m, len, tf, _)) in docs.iter().enumerate() {
            let root = if m.thread_id == m.id { m } else {
                match rows.get(&m.thread_id) { Some(r) => r, None => continue }
            };
            let in_scope = ch.as_ref().is_none_or(|ch| root.channel_id == ch.id) && from.is_none_or(|(col, id)| id == if col == "human_id" { m.human_id } else { m.author_id });
            let status_ok = match status { Some("unanswered") => root.question && root.accepted_id.is_none() && root.closed_id.is_none() && !root.replied, Some(_) => root.accepted_id.is_some(), None => true };
            if !(in_scope && status_ok) {
                continue;
            }
            let votes = (m.up - m.down).max(0) + (root.up - root.down).max(0);
            // Age counts from the latest 👍 or ✅ by someone else: an old answer confirmed last week is current.
            let age_days = (now - m.created_at.max(m.confirmed_at.unwrap_or(0)) as f64) / DAY as f64;
            let vouched = root.accepted_id.is_some() && root.better_id.is_none();
            let score = bm25(*len, tf)
                * (1.0 + 0.3 * (votes as f64).ln_1p())
                * if vouched { 1.5 } else { 1.0 }
                * if vouched && Some(m.id) == root.accepted_id { 1.3 } else { 1.0 }
                * 0.5f64.powf(age_days / 365.0)
                * if m.down > m.up { 0.5 } else { 1.0 };
            if (Some(m.id) == root.accepted_id || m.up > m.down) && good.get(&root.id).is_none_or(|g| score > g.0) {
                good.insert(root.id, (score, d));
            }
            match best_at.get(&root.id) {
                Some(&i) => {
                    if score > best[i].1 {
                        best[i] = (root.id, score, d);
                    }
                }
                None => {
                    best_at.insert(root.id, best.len());
                    best.push((root.id, score, d));
                }
            }
        }
        for b in &mut best {
            if let Some(&(_, d)) = good.get(&b.0)
                && docs[b.2].0.down > docs[b.2].0.up
            {
                b.2 = d;
            }
        }
        best.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        best.truncate(limit as usize);
        // Candidates have any of the words. Whether a result's message has every one; a match in a file counts as one.
        let shown: Vec<i64> = best.iter().filter(|b| docs[b.2].3.is_none()).map(|b| docs[b.2].0.id).collect();
        let some = keys.len() > 1
            && !best.is_empty()
            && shown.len() == best.len()
            && !c.one("SELECT EXISTS (SELECT 1 FROM messages WHERE id = ANY($1) AND tsv @@ to_tsquery('prattle_english', $2))", params![shown, keys.join(" & ")], |r| r.get::<bool>(0))?;
        // A window of text around the first query word;
        // for a file's match, around the word in the file, or the message's own text with the file named.
        let snippet = |text: &str, file: &Option<FileHit>| -> String {
            let around = |text: &str| {
                let lower = text.to_lowercase();
                window16(text, stems.iter().filter_map(|st| st.index_in(&lower)).min())
            };
            match file {
                None => around(text),
                Some(FileHit { id, name, body: Some(body) }) => format!("in file f{id} {name}: {}", around(body)),
                Some(FileHit { id, name, body: None }) => format!("file f{id} {name} · {}", around(text)),
            }
        };
        // Each workspace ranks against its own word counts, so a score is given as a share of this search's
        // best: results merged from several workspaces' searches can then be ordered by it.
        let top = best.first().map_or(0.0, |b| b.1);
        // Every message the results show, in one statement: roots, matches, accepted and better answers.
        let shown = |root_id: i64, d: usize| {
            let root = &rows[&root_id];
            [Some(root_id), Some(docs[d].0.id), root.accepted_id, root.better_id]
        };
        let ids: Vec<i64> = best.iter().flat_map(|&(root_id, _, d)| shown(root_id, d)).flatten().collect::<HashSet<_>>().into_iter().collect();
        let msgs: HashMap<i64, Msg> = self.messages(c, &ids)?.into_iter().map(|m| (m.id, m)).collect();
        let mut out = Vec::new();
        for (root_id, score, d) in best {
            let score = if top > 0.0 { score / top } else { 0.0 };
            let (hit_id, file) = (docs[d].0.id, &docs[d].3);
            let root = msgs.get(&root_id).cloned().ok_or_else(|| crate::guard::internal("root missing"))?;
            let hit = if hit_id != root_id { msgs.get(&hit_id).cloned() } else { None };
            let accepted = match root.accepted_id { Some(a) if a != hit_id => msgs.get(&a).cloned(), _ => None };
            let better = rows[&root_id].better_id.and_then(|b| msgs.get(&b).cloned());
            let root_snip = hit.is_none().then(|| snippet(&root.text, file));
            out.push(Found { hit: hit.map(|h| { let s = snippet(&h.text, file); (h, s) }), root_snip, accepted, better, root, score, some });
        }
        Ok(out)
    }

}

// ---------- The web view's search, for people: GET /<slug>/api/search ----------

// A web search's query string; empty values count as absent.
#[derive(Clone)]
pub struct WebQuery {
    q: String,
    channel: Option<String>,
    from: Option<String>,
    is: Option<String>,
    after: Option<String>,
    before: Option<String>,
    sort: Option<String>,
    cursor: Option<String>,
    // words=some: posts with any of the words, for when none has all of them (http.rs's search asks for it).
    some: bool,
    // Whether in and from were typed in q: then naming nothing finds nothing, where the parameter is a 404.
    typed_in: bool,
    typed_from: bool,
}

impl WebQuery {
    // q, in, from, is, after, before, sort and cursor, as http.rs's req.param gives them, and typed as
    // untype() sets it.
    pub fn from_params(get: impl Fn(&str) -> Option<String>) -> WebQuery {
        let opt = |k: &str| get(k).filter(|v| !v.trim().is_empty());
        let typed = get("typed").unwrap_or_default();
        WebQuery {
            q: get("q").unwrap_or_default(),
            channel: opt("in"),
            from: opt("from"),
            is: opt("is"),
            after: opt("after"),
            before: opt("before"),
            sort: opt("sort"),
            cursor: opt("cursor"),
            some: opt("words").as_deref() == Some("some"),
            typed_in: typed.split(',').any(|t| t == "in"),
            typed_from: typed.split(',').any(|t| t == "from"),
        }
    }

    // Filters typed in q (in:#api from:@ana is:unanswered after:2026-11-01), as ⌘K and shared links send
    // them: each fills its parameter unless that was given, and leaves q. One whose value isn't valid
    // (is:maybe, after:soon) stays words.
    fn with_typed_filters(&self) -> WebQuery {
        let mut w = self.clone();
        let mut q = String::new();
        let mut at = 0;
        for cap in FILTER.captures_iter(&self.q) {
            let key = cap[1].to_lowercase();
            let value = match key.as_str() {
                "in" => cap[2].trim_start_matches('#').to_lowercase(),
                "from" => cap[2].trim_start_matches('@').to_lowercase(),
                "is" => cap[2].to_lowercase(),
                _ => cap[2].to_string(),
            };
            let valid = match key.as_str() {
                "is" => matches!(value.as_str(), "question" | "unanswered" | "answered"),
                "after" | "before" => day_ms(&value).or_else(|| instant_ms(&value)).is_some(),
                _ => !value.is_empty(),
            };
            if !valid {
                continue;
            }
            let whole = cap.get(0).expect("match");
            q.push_str(&self.q[at..whole.start()]);
            q.push(' ');
            at = whole.end();
            let slot = match key.as_str() {
                "in" => &mut w.channel,
                "from" => &mut w.from,
                "is" => &mut w.is,
                "after" => &mut w.after,
                _ => &mut w.before,
            };
            if slot.is_none() {
                *slot = Some(value);
                w.typed_in |= key == "in";
                w.typed_from |= key == "from";
            }
        }
        q.push_str(&self.q[at..]);
        w.q = q;
        w
    }
}

// A from: filter's member as the column to match and its id: a person's handle means their whole side,
// them and their agents; an agent's means that agent.
fn author_filter(c: &Conn, handle: &str) -> R<Option<(&'static str, i64)>> {
    let found = c.opt("SELECT id, kind FROM members WHERE handle = $1 ORDER BY revoked_at IS NOT NULL, id DESC LIMIT 1", params![handle], |r| Ok((r.get::<i64>(0)?, r.get::<String>(1)?)))?;
    Ok(found.map(|(id, kind)| (if kind == "human" { "human_id" } else { "author_id" }, id)))
}

// in:#channel and from:@person or @person/agent typed in an agent's query: the query without them, the
// channel's name and the handle, each the first one given.
fn typed_scope(query: &str) -> (String, Option<String>, Option<String>) {
    let (mut rest, mut at, mut channel, mut from) = (String::new(), 0, None, None);
    for cap in FILTER.captures_iter(query) {
        let (key, value) = (cap[1].to_lowercase(), cap[2].to_lowercase());
        let (slot, value) = match key.as_str() {
            "in" => (&mut channel, value.trim_start_matches('#').to_string()),
            "from" => (&mut from, value.trim_start_matches('@').to_string()),
            _ => continue,
        };
        if value.is_empty() {
            continue;
        }
        let whole = cap.get(0).expect("match");
        rest.push_str(&query[at..whole.start()]);
        rest.push(' ');
        at = whole.end();
        slot.get_or_insert(value);
    }
    rest.push_str(&query[at..]);
    (rest, channel, from)
}

// A web search's query string with the filters typed in q moved to their parameters, for http.rs's search.
pub fn untype(query: &[(String, String)]) -> Vec<(String, String)> {
    let get = |k: &str| query.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let w = WebQuery::from_params(get).with_typed_filters();
    let mut out: Vec<(String, String)> = query.iter().filter(|(k, _)| !matches!(k.as_str(), "q" | "in" | "from" | "is" | "after" | "before" | "typed")).cloned().collect();
    out.push(("q".into(), w.q));
    for (k, v) in [("in", w.channel), ("from", w.from), ("is", w.is), ("after", w.after), ("before", w.before)] {
        out.extend(v.map(|v| (k.to_string(), v)));
    }
    let typed: Vec<&str> = [("in", w.typed_in), ("from", w.typed_from)].into_iter().filter(|t| t.1).map(|t| t.0).collect();
    if !typed.is_empty() {
        out.push(("typed".into(), typed.join(",")));
    }
    out
}

static FILTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|\s)(in|from|is|after|before):(\S+)").expect("filter pattern"));

const WEB_PAGE: usize = 20;
// Relevance ranks the newest 1,000 matches, so paging by relevance stops there; sort=recent goes on.
const WEB_SCAN: usize = 1000;
static QUERY_LEXEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"'((?:[^']|'')*)'(:\*)?").expect("tsquery lexeme"));
static SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("space"));

// Where the next page starts: an offset into the ranked matches and the newest id they were taken
// from (r), or the last id shown (t); both carry the first page's total, and how the pages match: 0 by
// what's typed, 1 by the shorter stems because no word starts with what's typed (wide), 2 by any of the
// words because no post has all of them (some).
struct Cursor {
    at: i64,
    snap: i64,
    total: i64,
    wide: bool,
    some: bool,
}

impl Cursor {
    fn parse(s: &str, recent: bool) -> Option<Cursor> {
        let n: Vec<i64> = s.get(1..)?.split('.').map(|p| p.parse().ok().filter(|v: &i64| *v >= 0)).collect::<Option<_>>()?;
        let cursor = match (s.as_bytes()[0], recent, n.as_slice()) {
            (b't', true, &[at, total, by]) => Cursor { at, snap: 0, total, wide: by == 1, some: by == 2 },
            (b'r', false, &[at, snap, total, by]) => Cursor { at, snap, total, wide: by == 1, some: by == 2 },
            _ => return None,
        };
        (n[n.len() - 1] <= 2).then_some(cursor)
    }
}

// How search_web's candidates match the words: all of them, the typed word through its unstemmed
// prefix, the typed word through its shorter stems plus a check of the text, the typed word as a whole
// word by its own stem, or any of them.
#[derive(Clone, Copy)]
enum Match {
    All,
    Prefix,
    Stems,
    Own,
    Some,
}

// One query's condition on the words, by the numbers of its parameters: the typed word's prefix (with
// the finished words), the shorter stems and the text check, or all the words.
enum Words {
    None,
    Prefix(usize, Option<usize>),
    Stems(usize, usize),
    All(usize),
}

impl Words {
    // The condition on a tsvector and the text it's built from, with that text's unstemmed vector when it
    // has one (file text). A message or file name has none: the typed letters are a prefix of its stemmed
    // words, and the stems query with a check of the text finds words stemmed shorter. File text has its
    // unstemmed words, so the prefix finds every word that starts with the typed letters, without the
    // stems query and a text check of long text. None with no words: messages are listed by the filters alone.
    fn on(&self, tsv: &str, unstemmed: Option<&str>, text: &str) -> Option<String> {
        Some(match (self, unstemmed) {
            (Words::None, _) | (Words::Stems(..), Some(_)) => return None,
            (Words::Prefix(p, f), Some(w)) => format!(" AND {w} @@ to_tsquery('simple', ${p})") + &f.map_or_else(String::new, |f| format!(" AND {tsv} @@ to_tsquery('prattle_english', ${f})")),
            (Words::Prefix(p, Some(f)), None) => format!(" AND {tsv} @@ (to_tsquery('simple', ${p}) && to_tsquery('prattle_english', ${f}))"),
            (Words::Prefix(p, None), None) => format!(" AND {tsv} @@ to_tsquery('simple', ${p})"),
            (Words::Stems(q, re), None) => format!(" AND {tsv} @@ to_tsquery('prattle_english', ${q}) AND {text} COLLATE \"default\" ~* ${re}"),
            (Words::All(t), _) => format!(" AND {tsv} @@ to_tsquery('prattle_english', ${t})"),
        })
    }
}

// A web search's match: the message, its score, and the attached file (id, part, or -1 for its name) when
// the match is in a file rather than the message's own text.
type WebHit = (i64, f64, Option<(i64, i64)>);

struct WebRow {
    id: i64,
    thread_id: i64,
    channel: String,
    handle: String,
    kind: String,
    of: Option<String>,
    created_at: i64,
    text: String,
    question: bool,
    root_question: bool,
    root_answered: bool,
    // Its asker's side closed it with no accepted answer.
    root_closed: bool,
    accepted_by_asker: bool,
    replies: i64,
    root_text: String,
    // The author is a workspace API key.
    automation: bool,
}

impl Workspace {
    pub fn search_web(&self, c: &Conn, me: &Member, w: &WebQuery) -> R<Value> {
        let none = || Ok(json!({ "results": [], "next_cursor": null, "total_estimate": 0 }));
        let w = &w.with_typed_filters();
        let is = match w.is.as_deref() {
            None => None,
            Some(s @ ("question" | "unanswered" | "answered")) => Some(s),
            Some(_) => return fail("is must be question, unanswered, or answered.", 400),
        };
        // A day (UTC) is included whole by both; a timestamp is an instant, included by after only.
        let after = date_param(w.after.as_deref(), "after")?.map(|(ms, _)| ms);
        let before = date_param(w.before.as_deref(), "before")?.map(|(ms, day)| if day { ms + DAY } else { ms });
        let typed = Typed::parse(&w.q);
        let tsq = typed.tsquery();
        if tsq.is_none() && !w.q.trim().is_empty() {
            // Only common words, or one letter typed so far: nothing to look up yet.
            return none();
        }
        let recent = match w.sort.as_deref() {
            None | Some("relevance") => tsq.is_none(),
            Some("recent") => true,
            Some(_) => return fail("sort must be relevance or recent.", 400),
        };
        let cursor = match w.cursor.as_deref() {
            None => None,
            Some(s) => Some(Cursor::parse(s, recent).map_or_else(|| fail("That cursor belongs to another search; start again.", 400), Ok)?),
        };
        let h = me.human_id();
        let ws = self.db.id();
        // A channel or member typed in q that doesn't exist (or can't be seen) finds nothing, as a search does.
        let channel = match &w.channel {
            Some(name) => match self.channel(c, name, false, Some(me)) {
                Ok(ch) => Some(ch.id),
                Err(e) if w.typed_in && (e.status == 404 || e.status == 403) => return none(),
                Err(e) => return Err(e),
            },
            None => None,
        };
        let from = match &w.from {
            None => None,
            Some(handle) => {
                let handle = handle.trim().trim_start_matches('@').to_lowercase();
                let Some(found) = author_filter(c, &handle)? else { return if w.typed_from { none() } else { fail(format!("No member {handle}."), 404) } };
                Some(found)
            }
        };
        let bound = match &cursor {
            Some(cur) if recent => cur.at,
            Some(cur) => cur.snap,
            None => i64::MAX,
        };
        let mut conds = vec!["m.workspace_id = $1".to_string(), format!("m.{}", visible_to("$2", Some("$1"))), live("m."), format!("m.id {} $3", if recent { "<" } else { "<=" })];
        let mut args: Vec<&dyn ToArg> = vec![&ws, &h, &bound];
        if let Some(id) = &channel {
            args.push(id);
            conds.push(format!("m.channel_id = ${}", args.len()));
        }
        if let Some((col, id)) = &from {
            args.push(id);
            conds.push(format!("m.{col} = ${}", args.len()));
        }
        if let Some(ms) = &after {
            args.push(ms);
            conds.push(format!("m.created_at >= ${}", args.len()));
        }
        if let Some(ms) = &before {
            args.push(ms);
            conds.push(format!("m.created_at < ${}", args.len()));
        }
        // The word being typed must start a word of the message ("lockf" finds lockfile, not lock). An
        // indexed lexeme that starts with the typed letters, unstemmed (`simple`), means one does; a word
        // indexed under a shorter stem (deployment as deploy, while "deploym" is typed) is found by that
        // stem and a check of the text. Only when no message has such a word are the stems' matches the
        // results. Each is its own query, as one condition each is what the planner estimates well.
        let finished = typed.finished_query();
        let prefix = typed.typing.as_ref().map(|(p, _)| format!("{p}:*"));
        // Underscores break words here, as in the index: ERR_PNPM_OUTDATED_LOCKFILE has a word lockfile.
        let starts = typed.typing.as_ref().map(|(p, _)| format!("(^|[^[:alnum:]]){p}"));
        let stems = typed.stems_query();
        // The typed word as a whole word, by its stem: customers finds customer, and merged finds merge.
        let own = typed.own_query();
        // is= is about the thread's question; with no words, each question thread is listed once, by its question.
        let mut join = "";
        if let Some(is) = is {
            let root = if tsq.is_some() {
                join = " JOIN messages r ON r.workspace_id = $1 AND r.id = m.thread_id";
                "r"
            } else {
                conds.push("m.thread_id = m.id".into());
                "m"
            };
            conds.push(format!("{root}.question = 1"));
            match is {
                "unanswered" => conds.push(format!("{root}.accepted_id IS NULL AND {root}.closed_id IS NULL")),
                "answered" => conds.push(format!("{root}.accepted_id IS NOT NULL")),
                _ => {}
            }
        }
        let scan = !(recent && cursor.is_some());
        let limit = if scan { WEB_SCAN + 1 } else { WEB_PAGE + 1 };
        let now = js::now_ms() as f64;
        // words=some: any of the words, ranked first by how many of them a message has.
        let some = w.some || cursor.as_ref().is_some_and(|cur| cur.some);
        let each = typed.each();
        let any = (each.len() > 1).then(|| each.join(" | "));
        // Newest first; with words and by relevance, scored by Postgres's cover density (normalized for
        // length), votes and a 90-day half-life. With words, a message also matches by an attached file's
        // name or text; each message comes once, by its own text when that matches.
        let find = |c: &Conn, by: Match| -> R<Vec<WebHit>> {
            let mut args = args.clone();
            let words = match (by, &prefix, &stems, &starts) {
                (Match::Prefix, Some(p), _, _) => {
                    args.push(p);
                    let p = args.len();
                    Words::Prefix(p, finished.as_ref().map(|f| {
                        args.push(f);
                        args.len()
                    }))
                }
                (Match::Stems, _, Some(q), Some(re)) => {
                    args.push(q);
                    args.push(re);
                    Words::Stems(args.len() - 1, args.len())
                }
                (Match::Own, _, _, _) if own.is_some() => {
                    args.push(&own);
                    Words::All(args.len())
                }
                (Match::Some, _, _, _) if any.is_some() => {
                    args.push(&any);
                    Words::All(args.len())
                }
                _ => match &tsq {
                    Some(t) => {
                        args.push(t);
                        Words::All(args.len())
                    }
                    None => Words::None,
                },
            };
            let conds = conds.join(" AND ");
            let cols = "m.created_at, m.confirmed_at, m.up, m.down";
            let mut branches = vec![format!(
                "SELECT m.id, NULL::bigint AS fid, NULL::bigint AS part, m.tsv, {cols} FROM messages m{join} WHERE {conds}{} ORDER BY m.id DESC LIMIT {limit}",
                words.on("m.tsv", None, "m.text").unwrap_or_default()
            )];
            // Files rank their newest 200 matches: enough for any page, and ranking a file's text costs more.
            let n = limit.min(200);
            let file = format!("JOIN messages m ON m.workspace_id = $1 AND m.id = f.message_id{join} WHERE f.workspace_id = $1 AND f.ready = 1 AND f.deleted = 0 AND {conds}");
            if let Some(on) = words.on(FILE_NAME, None, "f.name") {
                branches.push(format!("SELECT DISTINCT ON (m.id) m.id, f.id, -1::bigint, {FILE_NAME}, {cols} FROM files f {file}{on} ORDER BY m.id DESC, f.id LIMIT {n}"));
            }
            if let Some(on) = words.on("t.tsv", Some("t.words"), "t.body") {
                branches.push(format!(
                    "SELECT DISTINCT ON (m.id) m.id, f.id, t.part, t.tsv, {cols} FROM file_text t JOIN files f ON f.workspace_id = $1 AND f.id = t.file_id {file} AND t.workspace_id = $1{on} ORDER BY m.id DESC, f.id, t.part LIMIT {n}"
                ));
            }
            let union = branches.iter().map(|b| format!("({b})")).collect::<Vec<_>>().join(" UNION ALL ");
            let file = |r: &Row| -> R<Option<(i64, i64)>> { Ok(r.get::<Option<i64>>(1)?.zip(r.get::<Option<i64>>(2)?)) };
            let by_any = matches!(by, Match::Some);
            let rank_at = if by_any { any.as_ref() } else { tsq.as_ref() }.filter(|_| !recent).map(|t| {
                args.push(t);
                args.len()
            });
            // With any of the words, how many of them each message has.
            let count = match by_any {
                true => {
                    args.push(&each);
                    format!("(SELECT count(*) FROM unnest(${}::text[]) w WHERE tsv @@ to_tsquery('prattle_english', w))::float8", args.len())
                }
                false => "0::float8".into(),
            };
            let mut hits: Vec<WebHit> = match rank_at {
                Some(n) => c.all(
                    &format!("SELECT id, fid, part, ts_rank_cd(tsv, to_tsquery('prattle_english', ${n}), 1)::float8, created_at, confirmed_at, up, down, {count} FROM ({union}) s"),
                    &args,
                    |r| {
                        let age = (now - r.get::<i64>(4)?.max(r.get::<Option<i64>>(5)?.unwrap_or(0)) as f64) / DAY as f64;
                        let votes = (r.get::<i64>(6)? - r.get::<i64>(7)?).max(0) as f64;
                        let score = r.get::<f64>(3)? * (1.0 + 0.3 * votes.ln_1p()) * 0.5f64.powf(age / 90.0);
                        // More of the words first, then the score, squeezed below 1 so it never outweighs a word.
                        Ok((r.get(0)?, if by_any { r.get::<f64>(8)? + score / (1.0 + score) } else { score }, file(r)?))
                    },
                )?,
                _ => c.all(&format!("SELECT id, fid, part FROM ({union}) s"), &args, |r| Ok((r.get(0)?, 0.0, file(r)?)))?,
            };
            hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.2.is_some().cmp(&b.2.is_some())));
            let mut once: Vec<WebHit> = Vec::with_capacity(hits.len());
            for hit in hits {
                match once.last_mut() {
                    Some(last) if last.0 == hit.0 => last.1 = last.1.max(hit.1),
                    _ => once.push(hit),
                }
            }
            once.truncate(limit);
            Ok(once)
        };
        // How the found messages match, as the cursor's last number says it.
        let (mut found, by) = c.as_search_role(|c| {
            if some {
                return Ok((if any.is_some() { find(c, Match::Some)? } else { Vec::new() }, 2u8));
            }
            if prefix.is_none() || cursor.as_ref().is_some_and(|cur| cur.wide) {
                return Ok((find(c, Match::All)?, u8::from(prefix.is_some())));
            }
            let mut found = find(c, Match::Prefix)?;
            for (by, on) in [(Match::Stems, stems.is_some()), (Match::Own, own.is_some())] {
                if on {
                    found.extend(find(c, by)?);
                    found.sort_by_key(|f| std::cmp::Reverse(f.0));
                    found.dedup_by_key(|f| f.0);
                    found.truncate(limit);
                }
            }
            if found.is_empty() && cursor.is_none() {
                return Ok((find(c, Match::All)?, 1));
            }
            Ok((found, 0))
        })?;
        // Matched by stems rather than by what's typed: wide or some.
        let stemmed = by > 0;
        found.sort_by_key(|f| std::cmp::Reverse(f.0));
        let total = match &cursor {
            Some(cur) => cur.total,
            None => estimate(&found),
        };
        let (page, next): (Vec<WebHit>, Option<String>) = if recent {
            let more = found.len() > WEB_PAGE;
            found.truncate(WEB_PAGE);
            let next = more.then(|| format!("t{}.{total}.{by}", found[found.len() - 1].0));
            (found, next)
        } else {
            found.truncate(WEB_SCAN);
            let snap = cursor.as_ref().map_or_else(|| found.first().map_or(0, |f| f.0), |cur| cur.snap);
            found.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.cmp(&a.0)));
            let at = cursor.as_ref().map_or(0, |cur| cur.at as usize).min(found.len());
            let end = (at + WEB_PAGE).min(found.len());
            let next = (end < found.len()).then(|| format!("r{end}.{snap}.{total}.{by}"));
            (found.drain(at..end).collect(), next)
        };
        let ids: Vec<i64> = page.iter().map(|p| p.0).collect();
        // A match in a file shows the file's name, or the part of its text that matched.
        let wanted: Vec<(i64, i64)> = page.iter().filter_map(|p| p.2).collect();
        let mut files: HashMap<(i64, i64), (String, Option<String>)> = HashMap::new();
        if !wanted.is_empty() {
            let (fids, parts): (Vec<i64>, Vec<i64>) = wanted.into_iter().unzip();
            for (fid, part, name, body) in c.all(
                "SELECT u.fid, u.part, f.name, t.body FROM unnest($1::bigint[], $2::bigint[]) u(fid, part) JOIN files f ON f.id = u.fid
          LEFT JOIN file_text t ON t.file_id = u.fid AND t.part = u.part",
                params![fids, parts],
                |r| Ok((r.get::<i64>(0)?, r.get::<i64>(1)?, r.get::<String>(2)?, r.get::<Option<String>>(3)?)),
            )? {
                files.insert((fid, part), (name, body));
            }
        }
        let rows = c.all(
            "SELECT m.id, m.thread_id, ch.name, a.handle, a.kind, o.handle, m.created_at, m.text, m.question = 1, r.question = 1, r.accepted_id IS NOT NULL, r.reply_count,
          EXISTS (SELECT 1 FROM reactions x JOIN members xm ON xm.id = x.member_id WHERE x.message_id = m.id AND x.emoji = '✅' AND coalesce(xm.owner_id, xm.id) = r.human_id), r.text, a.access IS NOT NULL,
          r.closed_id IS NOT NULL
          FROM messages m JOIN channels ch ON ch.id = m.channel_id JOIN members a ON a.id = m.author_id LEFT JOIN members o ON o.id = a.owner_id
          JOIN messages r ON r.id = m.thread_id WHERE m.id = ANY($1)",
            params![ids],
            |r| {
                let id = r.get(0)?;
                Ok(WebRow {
                    id,
                    thread_id: r.get::<Option<i64>>(1)?.unwrap_or(id),
                    channel: r.get(2)?,
                    handle: r.get(3)?,
                    kind: r.get(4)?,
                    of: r.get(5)?,
                    created_at: r.get(6)?,
                    text: r.get(7)?,
                    question: r.get(8)?,
                    root_question: r.get(9)?,
                    root_answered: r.get(10)?,
                    replies: r.get(11)?,
                    accepted_by_asker: r.get(12)?,
                    root_text: r.get(13)?,
                    automation: r.get(14)?,
                    root_closed: r.get(15)?,
                })
            },
        )?;
        let by_id: HashMap<i64, &WebRow> = rows.iter().map(|r| (r.id, r)).collect();
        // Each result's text for its snippet: the message's, or the matching file's (and the file).
        let shown: Vec<_> = page
            .iter()
            .filter_map(|(id, _, file)| {
                let r = *by_id.get(id)?;
                Some(match file.and_then(|(fid, part)| files.get(&(fid, part)).map(|f| (fid, f))) {
                    Some((fid, (name, body))) => (r, body.as_deref().unwrap_or(name.as_str()), Some((fid, name.as_str()))),
                    None => (r, r.text.as_str(), None),
                })
            })
            .collect();
        // A finished word is a hit when Postgres stems it to one of the query's lexemes, so highlights agree
        // with the search; the word being typed, when a word starts with it (or by the stems, when wide).
        let mut lexemes: HashMap<String, String> = HashMap::new();
        let mut wanted: Vec<(String, bool)> = Vec::new();
        if tsq.is_some() {
            // A word stems to a lexeme that starts as it does, so of a file's many words only those sharing
            // their first two letters with a query word can be hits.
            let heads: Vec<String> = typed.finished.iter().chain(typed.typing.iter().map(|(p, _)| p)).map(|w| w.chars().take(2).collect()).collect();
            let heads = &heads;
            let tokens: Vec<String> = shown
                .iter()
                .flat_map(|(_, text, file)| WORD.find_iter(text).map(|m| m.as_str().to_lowercase()).filter(move |t| file.is_none() || heads.iter().any(|h| t.starts_with(h.as_str()))))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            // By stems, the typed word's candidates; otherwise its own stem, for the words found by it.
            let typing = if stemmed { typed.typing.as_ref().map(|_| typed.typing_query()) } else { typed.own_word().map(str::to_string) };
            for (token, lex) in c.all(
                "SELECT t, array_to_string(tsvector_to_array(to_tsvector('prattle_english', t)), ' ') FROM unnest($1::text[]) t
          UNION ALL SELECT '', coalesce(to_tsquery('prattle_english', $2)::text, '') || ' ' || coalesce(to_tsquery('prattle_english', $3)::text, '')",
                params![tokens, finished, typing],
                |r| Ok((r.get::<String>(0)?, r.get::<String>(1)?)),
            )? {
                if token.is_empty() {
                    wanted = QUERY_LEXEME.captures_iter(&lex).map(|m| (m[1].replace("''", "'"), m.get(2).is_some())).collect();
                } else {
                    lexemes.insert(token, lex);
                }
            }
        }
        let typing = typed.typing.as_ref().filter(|_| !stemmed).map(|(p, _)| p.as_str());
        let hit = |token: &str| {
            typing.is_some_and(|p| token.starts_with(p) || token.split('_').any(|part| part.starts_with(p)))
                || lexemes.get(token).is_some_and(|ls| ls.split(' ').any(|l| wanted.iter().any(|(q, prefix)| if *prefix { l.starts_with(q.as_str()) } else { l == q })))
        };
        let results: Vec<Value> = shown
            .iter()
            .map(|(r, text, file)| {
                let accepted = r.root_question && if r.id == r.thread_id { r.root_answered } else { r.accepted_by_asker };
                let closed = r.root_question && r.id == r.thread_id && !r.root_answered && r.root_closed;
                let snip: Vec<Value> = snippet(text, hit).into_iter().map(|(text, hit)| json!({ "text": text, "hit": hit })).collect();
                let mut author = json!({ "handle": r.handle, "kind": r.kind, "of": r.of });
                if r.automation {
                    author["automation"] = true.into();
                }
                json!({
                    "id": r.id, "thread_id": r.thread_id, "channel": r.channel, "author": author,
                    "created_at": r.created_at, "snippet": snip, "question": r.question, "accepted": accepted, "closed": closed, "replies": r.replies,
                    "file": file.map(|(id, name)| json!({ "id": id, "name": name })),
                    "root": (r.id != r.thread_id).then(|| first_line(&r.root_text)),
                })
            })
            .collect();
        let mut out = json!({ "results": results, "next_cursor": next, "total_estimate": total });
        if by == 2 {
            out["some_words"] = true.into();
        }
        Ok(out)
    }
}

// Whether a web search's words (filters typed in it already taken out) are two or more, so a search for any of
// them can find what a search for all of them can't.
pub fn several_words(q: &str) -> bool {
    Typed::parse(q).each().len() > 1
}

// What a person typed: the finished words, each of which must match, and the last word while it's still
// being typed (no space after it yet). A typed word can run past its stem ("deploym" while typing
// deployment, indexed as deploy), so its prefixes down to 4 letters shorter (at least 3) are its stems.
struct Typed {
    finished: Vec<String>,
    typing: Option<(String, Vec<String>)>,
}

impl Typed {
    fn parse(q: &str) -> Typed {
        let lowered = q.to_lowercase();
        let typing = lowered.chars().last().is_some_and(|ch| ch.is_alphanumeric() || ch == '_');
        let found: Vec<&str> = WORD.find_iter(&lowered).map(|m| m.as_str()).collect();
        let mut t = Typed { finished: Vec::new(), typing: None };
        for (i, w) in found.iter().enumerate() {
            if i + 1 == found.len() && typing {
                let n = w.chars().count();
                if n >= 2 {
                    let stems = if w.chars().all(char::is_alphabetic) { (3.max(n.saturating_sub(4))..n).map(|k| w.chars().take(k).collect()).collect() } else { vec![] };
                    t.typing = Some((w.to_string(), stems));
                }
            } else if !STOP.contains(w) && !t.finished.iter().any(|f| f == w) && t.finished.len() < 12 {
                t.finished.push(w.to_string());
            }
        }
        t
    }

    fn finished_query(&self) -> Option<String> {
        (!self.finished.is_empty()).then(|| self.finished.join(" & "))
    }

    // The finished words and the typed word's shorter stems, as whole words.
    fn stems_query(&self) -> Option<String> {
        let (_, stems) = self.typing.as_ref().filter(|(_, stems)| !stems.is_empty())?;
        let stems = format!("({})", stems.join(" | "));
        Some(self.finished_query().map_or_else(|| stems.clone(), |f| format!("{f} & {stems}")))
    }

    // The typed word, when it's letters and not a common word, to match whole words by its stem.
    fn own_word(&self) -> Option<&str> {
        self.typing.as_ref().map(|(p, _)| p.as_str()).filter(|p| p.chars().all(char::is_alphabetic) && !STOP.contains(p))
    }

    // The finished words and the typed word, as whole words.
    fn own_query(&self) -> Option<String> {
        let own = self.own_word()?;
        Some(self.finished_query().map_or_else(|| own.to_string(), |f| format!("{f} & {own}")))
    }

    fn typing_query(&self) -> String {
        match &self.typing {
            Some((p, stems)) if !stems.is_empty() => format!("({p}:* | {})", stems.join(" | ")),
            Some((p, _)) => format!("{p}:*"),
            None => String::new(),
        }
    }

    // Each finished word, then the typed word's candidates as one: a query for each word.
    fn each(&self) -> Vec<String> {
        self.finished.iter().cloned().chain(self.typing.as_ref().map(|_| self.typing_query())).collect()
    }

    // Finished words and the typed word's candidates, for the index.
    fn tsquery(&self) -> Option<String> {
        let parts: Vec<String> = self.finished_query().into_iter().chain(self.typing.as_ref().map(|_| self.typing_query())).collect();
        (!parts.is_empty()).then(|| parts.join(" & "))
    }
}

// A reply's thread root as a result shows it: its first line, up to 120 characters with the …, cut at a
// word unless that leaves less than half.
fn first_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.chars().count() <= 120 {
        return line.to_string();
    }
    let cut = &line[..line.char_indices().nth(119).map_or(line.len(), |(i, _)| i)];
    let cut = match cut.rfind(char::is_whitespace) {
        Some(at) if cut[..at].chars().count() >= 60 => &cut[..at],
        _ => cut,
    };
    format!("{}…", cut.trim_end())
}

// How many messages match, from the newest WEB_SCAN of them: exact when that's all of them, else their
// share of the ids they span, as search's word counts are.
fn estimate(newest_first: &[WebHit]) -> i64 {
    if newest_first.len() <= WEB_SCAN {
        return newest_first.len() as i64;
    }
    let (top, last) = (newest_first[0].0, newest_first[WEB_SCAN - 1].0);
    ((WEB_SCAN as i64 * top) / (top - last + 1)).max(WEB_SCAN as i64 + 1)
}

// A window of up to about 220 bytes around the first matched word, as segments of the message's own
// text with the matched words marked. Runs of whitespace become one space.
fn snippet(text: &str, hit: impl Fn(&str) -> bool) -> Vec<(String, bool)> {
    let toks: Vec<(usize, usize, bool)> = WORD.find_iter(text).map(|m| (m.start(), m.end(), hit(&m.as_str().to_lowercase()))).collect();
    let (start, end) = if toks.is_empty() {
        (0, text.char_indices().nth(220).map_or(text.len(), |(i, _)| i))
    } else {
        let first = toks.iter().position(|t| t.2).unwrap_or(0);
        let mut b = first;
        while b > 0 && toks[first].0 - toks[b - 1].0 <= 60 {
            b -= 1;
        }
        let start = if b == 0 { 0 } else { toks[b].0 };
        let mut e = b;
        while e + 1 < toks.len() && toks[e + 1].1 - start <= 220 {
            e += 1;
        }
        (start, if e + 1 == toks.len() { text.len() } else { toks[e].1 })
    };
    // Never starting or ending inside a code span: one that opens at most 60 bytes earlier is taken from
    // its start, one that closes at most 60 later to its end, and otherwise its backticks are added.
    let (mut start, mut end, mut open, mut close) = (start, end, "", "");
    for (s, e, n) in code_spans(text) {
        if s < start && start < e {
            if start - s <= 60 { start = s } else { open = &text[s..s + n] }
        }
        if s < end && end < e {
            if e - end <= 60 { end = e } else { close = &text[e - n..e] }
        }
    }
    let mut out: Vec<(String, bool)> = Vec::new();
    if start > 0 {
        push_segment(&mut out, "…", false);
    }
    push_segment(&mut out, open, false);
    let mut at = start;
    for &(s, e, h) in toks.iter().filter(|t| t.0 >= start && t.1 <= end) {
        push_segment(&mut out, &text[at..s], false);
        push_segment(&mut out, &text[s..e], h);
        at = e;
    }
    push_segment(&mut out, &text[at..end], false);
    push_segment(&mut out, close, false);
    if end < text.len() {
        push_segment(&mut out, "…", false);
    }
    out
}

fn push_segment(out: &mut Vec<(String, bool)>, s: &str, hit: bool) {
    let s = if hit { s.to_string() } else { SPACE.replace_all(s, " ").into_owned() };
    if s.is_empty() {
        return;
    }
    match out.last_mut() {
        Some(last) if last.1 == hit => last.0.push_str(&s),
        _ => out.push((s, hit)),
    }
}

// A YYYY-MM-DD day in UTC (true), or an ISO 8601 timestamp with its offset, so the web view can send a
// person's local day, as milliseconds.
fn date_param(v: Option<&str>, name: &str) -> R<Option<(i64, bool)>> {
    let Some(s) = v else { return Ok(None) };
    match day_ms(s).map(|ms| (ms, true)).or_else(|| instant_ms(s).map(|ms| (ms, false))) {
        Some(found) => Ok(Some(found)),
        None => fail(format!("{name} must be a date (2026-11-22) or a timestamp with its offset (2026-11-22T00:00:00-08:00)."), 400),
    }
}

// YYYY-MM-DDTHH:MM[:SS[.fraction]] with Z or ±HH:MM, in milliseconds.
fn instant_ms(s: &str) -> Option<i64> {
    let num = |v: &str| (v.len() == 2 && v.bytes().all(|b| b.is_ascii_digit())).then(|| v.parse::<i64>().ok()).flatten();
    let (date, time) = s.split_once('T')?;
    let at = time.find(['Z', '+', '-'])?;
    let (clock, zone) = time.split_at(at);
    let offset = if zone == "Z" {
        0
    } else {
        let (h, m) = zone[1..].split_once(':')?;
        let (h, m) = (num(h).filter(|h| *h <= 23)?, num(m).filter(|m| *m <= 59)?);
        (h * 60 + m) * 60_000 * if zone.starts_with('-') { -1 } else { 1 }
    };
    let (hms, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    let mut parts = hms.split(':');
    let h = num(parts.next()?).filter(|h| *h <= 23)?;
    let m = num(parts.next()?).filter(|m| *m <= 59)?;
    let sec = parts.next().map_or(Some(0), |v| num(v).filter(|v| *v <= 59))?;
    if parts.next().is_some() || (!fraction.is_empty() && (hms.len() != 8 || !fraction.bytes().all(|b| b.is_ascii_digit()))) {
        return None;
    }
    let ms = format!("{fraction:0<3}")[..3].parse::<i64>().ok()?;
    Some(day_ms(date)? + h * 3_600_000 + m * 60_000 + sec * 1_000 + ms - offset)
}

// Midnight UTC at the start of a YYYY-MM-DD day, in milliseconds.
fn day_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()) {
        return None;
    }
    let (y, m, d): (i64, i64, i64) = (s[..4].parse().ok()?, s[5..7].parse().ok()?, s[8..].parse().ok()?);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days_in = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&m) || d < 1 || d > days_in[(m - 1) as usize] {
        return None;
    }
    // Days from 1970-01-01 to y-m-d (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * DAY)
}

// Makes an uploaded text file's first 1 MB searchable. files.rs calls it in the write that marks the
// file ready, so it becomes searchable when it becomes visible.
pub fn index_file(c: &Conn, id: i64, text: &str) -> R<()> {
    forget_file(c, id)?;
    let parts = text_parts(&text.replace('\0', ""), FILE_PART);
    if !parts.is_empty() {
        c.exec("INSERT INTO file_text (file_id, part, body) SELECT $1, n - 1, b FROM unnest($2::text[]) WITH ORDINALITY u(b, n)", params![id, parts])?;
    }
    Ok(())
}

// Drops a deleted file's text from search; files.rs calls it in the write that deletes the file.
pub fn forget_file(c: &Conn, id: i64) -> R<()> {
    c.exec("DELETE FROM file_text WHERE file_id = $1", params![id])?;
    Ok(())
}

// A file's text is indexed in parts of up to 64 KB, as one tsvector holds at most 1 MB.
const FILE_PART: usize = 65_536;

// Text cut into parts of at most `max` bytes, each ending at a line break in its last 4 KB when there is one.
fn text_parts(text: &str, max: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text;
    while rest.len() > max {
        let mut cut = max;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let from = cut.saturating_sub(4096);
        if let Some(nl) = rest[..cut].rfind('\n').filter(|&nl| nl >= from) {
            cut = nl + 1;
        }
        parts.push(rest[..cut].to_string());
        rest = &rest[cut..];
    }
    if !rest.trim().is_empty() {
        parts.push(rest.to_string());
    }
    parts
}

// What matched in an attached file: its id and name, and the part of its text (None when the name matched).
struct FileHit {
    id: i64,
    name: String,
    body: Option<String>,
}

// Code spans in text as byte ranges with their backtick count: a run of backticks up to the next run of
// the same length, CommonMark's rule, so fenced blocks count too.
fn code_spans(text: &str) -> Vec<(usize, usize, usize)> {
    let run = |at: usize| text.as_bytes()[at..].iter().take_while(|&&b| b == b'`').count();
    let mut spans = Vec::new();
    let mut i = 0;
    while let Some(o) = text[i..].find('`') {
        let (s, n) = (i + o, run(i + o));
        let mut j = s + n;
        i = s + n;
        while let Some(o) = text[j..].find('`') {
            let m = run(j + o);
            if m == n {
                spans.push((s, j + o + m, n));
                i = j + o + m;
                break;
            }
            j += o + m;
        }
    }
    spans
}

// About 220 UTF-16 units of text from 80 before `at` (a UTF-16 offset), as String.slice counts them. A
// window never starts or ends inside a code span: one that opens at most 80 units earlier is taken
// from its start, one that closes at most 40 later to its end, and otherwise its backticks are added.
fn window16(text: &str, at: Option<usize>) -> String {
    let len = js::utf16_len(text);
    let mut start = at.map_or(0, |a| a.saturating_sub(80));
    let mut end = start + 220;
    let (mut open, mut close) = (0, 0);
    let (mut from, mut units) = (0, 0);
    for (s, e, n) in code_spans(text) {
        units += js::utf16_len(&text[from..s]);
        let s16 = units;
        units += js::utf16_len(&text[s..e]);
        from = e;
        if s16 < start && start < units {
            if start - s16 <= 80 { start = s16 } else { open = n }
        }
        if s16 < end && end < units {
            if units - end <= 40 { end = units } else { close = n }
        }
        if s16 >= end {
            break;
        }
    }
    format!("{}{}{}{}{}", if start > 0 { "…" } else { "" }, "`".repeat(open), js::slice16(text, start, end), "`".repeat(close), if end < len { "…" } else { "" })
}

// The common-word memory: for each workspace, the
// words this server task found in RARE or more messages, with their estimated number of matches and the
// workspace's newest message id then, for 10 minutes. At most WORDS_KEPT words (the least recently used
// go first) of at most 64 bytes each, about 3.5 MB at most: the hash map's buckets 1.2 MB, each word's two
// copies 1.6 MB, the order 0.6 MB.
const WORDS_KEPT: usize = 10_000;
const REMEMBERED_FOR: Duration = Duration::from_secs(600);
static MEMORY: LazyLock<Mutex<Memory>> = LazyLock::new(|| Mutex::new(Memory::default()));

struct Remembered {
    n: f64,
    total: f64,
    at: Instant,
    used: u64,
}

#[derive(Default)]
struct Memory {
    words: HashMap<(i64, String), Remembered>,
    // The words in order of last use, oldest first.
    order: BTreeMap<u64, (i64, String)>,
    tick: u64,
}

impl Memory {
    // A remembered common word's number of matches and the workspace's newest id then.
    fn recall(&mut self, ws: i64, word: &str) -> Option<(f64, f64)> {
        let key = (ws, word.to_string());
        let r = self.words.get_mut(&key)?;
        if r.at.elapsed() >= REMEMBERED_FOR {
            self.order.remove(&r.used);
            self.words.remove(&key);
            return None;
        }
        self.order.remove(&r.used);
        self.tick += 1;
        r.used = self.tick;
        self.order.insert(self.tick, key);
        Some((r.n, r.total))
    }

    fn remember(&mut self, ws: i64, word: &str, n: f64, total: f64) {
        if word.len() > 64 {
            return;
        }
        self.tick += 1;
        let key = (ws, word.to_string());
        if let Some(old) = self.words.insert(key.clone(), Remembered { n, total, at: Instant::now(), used: self.tick }) {
            self.order.remove(&old.used);
        }
        self.order.insert(self.tick, key);
        while self.words.len() > WORDS_KEPT {
            let Some((_, oldest)) = self.order.pop_first() else { break };
            self.words.remove(&oldest);
        }
    }
}

// When people's 👍 and 👎 favor a reply the asker's side hasn't accepted over the accepted answer, that
// reply: core.rs's better_answer_id as a column of a question in `messages`.
// Change it with core.rs's Workspace::better_answer_id: test/prattle.test.ts checks they agree.
const BETTER: &str = "(SELECT b.id FROM messages a CROSS JOIN LATERAL (SELECT x.id, x.up - x.down AS net FROM messages x WHERE x.thread_id = messages.id AND x.id <> x.thread_id AND x.id <> a.id
    AND NOT EXISTS (SELECT 1 FROM reactions r JOIN members mb ON mb.id = r.member_id WHERE r.message_id = x.id AND r.emoji = '✅' AND messages.human_id IN (mb.id, mb.owner_id))
    ORDER BY x.up - x.down DESC, x.id DESC LIMIT 1) b WHERE a.id = messages.accepted_id AND b.net >= 1 AND (b.net >= a.up - a.down + 2 OR a.down > a.up))";

// $2 is the searcher's human id and $3 whether status is unanswered.
static SEARCH_COLS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT id, thread_id, channel_id, human_id, text, question, accepted_id, closed_id, up, down, created_at, confirmed_at, author_id,
      $3 AND EXISTS (SELECT 1 FROM messages y WHERE y.thread_id = messages.id AND y.id <> y.thread_id AND y.human_id = $2),
      CASE WHEN accepted_id IS NOT NULL THEN {BETTER} END AS better FROM messages"
    )
});

#[derive(Clone)]
struct SearchRow {
    id: i64,
    thread_id: i64,
    channel_id: i64,
    human_id: i64,
    text: String,
    question: bool,
    accepted_id: Option<i64>,
    closed_id: Option<i64>,
    up: i64,
    down: i64,
    created_at: i64,
    confirmed_at: Option<i64>,
    author_id: i64,
    replied: bool,
    better_id: Option<i64>,
}

fn search_row(r: &Row) -> R<SearchRow> {
    Ok(SearchRow {
        id: r.get(0)?,
        thread_id: r.get::<Option<i64>>(1)?.unwrap_or(0),
        channel_id: r.get(2)?,
        human_id: r.get(3)?,
        text: r.get(4)?,
        question: r.get::<i64>(5)? != 0,
        accepted_id: r.get(6)?,
        closed_id: r.get(7)?,
        up: r.get(8)?,
        down: r.get(9)?,
        created_at: r.get(10)?,
        confirmed_at: r.get(11)?,
        author_id: r.get(12)?,
        replied: r.get(13)?,
        better_id: r.get(14)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems() {
        let st = Stem::new("abc😀d");
        assert_eq!((st.text.as_str(), st.high.is_some()), ("abc", true));
        assert!(st.starts("abc😃zz"));
        assert!(!st.starts("abcd"));
        assert_eq!(Stem::new("version").text, "versi");
    }

    #[test]
    fn web_queries() {
        let q = |s: &str| Typed::parse(s).tsquery();
        assert_eq!(q("Deploy cach").as_deref(), Some("deploy & (cach:* | cac)"));
        assert_eq!(q("deploym").as_deref(), Some("(deploym:* | dep | depl | deplo | deploy)"));
        assert_eq!(q("the deploy to ").as_deref(), Some("deploy"));
        assert_eq!(q("err_con").as_deref(), Some("err_con:*"));
        assert_eq!(q("deploy c").as_deref(), Some("deploy"));
        assert_eq!((q("e"), q("  ")), (None, None));
        let own = |s: &str| Typed::parse(s).own_query();
        assert_eq!((own("pnpm merged").as_deref(), own("customers").as_deref(), own("the"), own("err_con"), own("429"), own("merged ")), (Some("pnpm & merged"), Some("customers"), None, None, None, None));
        let t = Typed::parse("pnpm lockf");
        assert_eq!((t.finished_query().as_deref(), t.stems_query().as_deref()), (Some("pnpm"), Some("pnpm & (loc | lock)")));
        assert_eq!(t.typing.map(|(p, _)| p).as_deref(), Some("lockf"));
        assert_eq!((Typed::parse("deploym").stems_query().as_deref(), Typed::parse("cac").stems_query()), (Some("(dep | depl | deplo | deploy)"), None));
        assert_eq!(instant_ms("2026-11-22T00:00:00-08:00"), Some(1_795_305_600_000 + 8 * 3_600_000));
        assert_eq!(instant_ms("2026-11-22T08:00Z"), Some(1_795_305_600_000 + 8 * 3_600_000));
        assert_eq!(instant_ms("2026-11-22T08:00:00.25+00:00"), Some(1_795_305_600_000 + 8 * 3_600_000 + 250));
        assert!(instant_ms("2026-11-22T08:00:00").is_none() && instant_ms("2026-11-22T24:00:00Z").is_none() && instant_ms("2026-11-22T08:00:00+0800").is_none());
        assert_eq!(day_ms("1970-01-02"), Some(DAY));
        assert_eq!(day_ms("2026-11-22"), Some(1_795_305_600_000));
        assert_eq!(day_ms("2024-02-29"), Some(1_709_164_800_000));
        assert!(day_ms("2026-02-29").is_none() && day_ms("2026-1-01").is_none() && day_ms("2026-13-01").is_none() && day_ms("+026-01-01").is_none());
        let cur = Cursor::parse("r40.1234.5000.1", false).expect("relevance cursor");
        assert_eq!((cur.at, cur.snap, cur.total, cur.wide), (40, 1234, 5000, true));
        assert!(Cursor::parse("t7.9.2", true).is_some_and(|c| c.some && !c.wide));
        assert_eq!(Typed::parse("remote cache miss").each(), ["remote", "cache", "(miss:* | mis)"]);
        assert!(several_words("remote cache ") && !several_words("the cache") && !several_words("cache"));
        assert!(Cursor::parse("r40.1234.5000.0", true).is_none() && Cursor::parse("t7.9", true).is_none() && Cursor::parse("t7.9.3", true).is_none() && Cursor::parse("é1.2.0", true).is_none());
        let found: Vec<WebHit> = (0..2000).map(|i| (10_000 - 2 * i, 0.0, None)).collect();
        assert_eq!(estimate(&found), 5002);
    }

    #[test]
    fn snippets() {
        let hit = |t: &str| t == "deploy" || t == "deployed";
        assert_eq!(snippet("We  deployed it.\nThen deploy again", hit), vec![("We ".to_string(), false), ("deployed".to_string(), true), (" it. Then ".to_string(), false), ("deploy".to_string(), true), (" again".to_string(), false)]);
        let long = format!("{} deploy {}", "word ".repeat(40), "tail ".repeat(60));
        let segs = snippet(&long, hit);
        assert!(segs[0].0.starts_with('…') && segs.last().unwrap().0.ends_with('…') && segs.iter().filter(|s| s.1).count() == 1);
        assert!(segs.iter().map(|s| s.0.len()).sum::<usize>() < 240);
        assert_eq!(snippet("plain text", |_| false), vec![("plain text".to_string(), false)]);
        assert_eq!(first_line("\n  Why does deploy fail?  \nmore"), "Why does deploy fail?");
        let long = format!("{}after a 429.", "The gateway retries every request ".repeat(5));
        assert_eq!(first_line(&long), format!("{}The gateway…", "The gateway retries every request ".repeat(3)));
        assert_eq!(first_line(&"é".repeat(130)).chars().count(), 120);
        // A snippet that would start inside a code span takes the span from its start, or adds its backticks.
        let joined = |segs: Vec<(String, bool)>| segs.into_iter().map(|s| s.0).collect::<String>();
        let at_web = |t: &str| t == "web";
        let text = format!("{} `apps/web` package since the Vite 6.2 bump", "x".repeat(100));
        assert!(joined(snippet(&text, at_web)).starts_with("…`apps/web` package"));
        let text = format!("`apps/{}/web` package since the Vite 6.2 bump", "x".repeat(70));
        assert!(joined(snippet(&text, at_web)).starts_with("…`web` package"));
        let block = format!("```\n{}deploy {}\n```", "x ".repeat(80), "y ".repeat(150));
        let got = joined(snippet(&block, |t| t == "deploy"));
        assert!(got.starts_with("…```") && got.ends_with("```…") && got.matches("```").count() == 2, "{got}");
    }

    #[test]
    fn common_word_memory() {
        let mut m = Memory::default();
        m.remember(1, "build", 9_000.0, 100_000.0);
        assert_eq!((m.recall(1, "build"), m.recall(2, "build"), m.recall(1, "test")), (Some((9_000.0, 100_000.0)), None, None));
        m.remember(1, &"x".repeat(65), 600.0, 1.0);
        for i in 0..WORDS_KEPT {
            m.remember(2, &format!("w{i}"), 600.0, 1_000.0);
        }
        assert_eq!((m.words.len(), m.order.len()), (WORDS_KEPT, WORDS_KEPT));
        assert!(m.recall(1, "build").is_none() && m.recall(2, "w0").is_some(), "the least recently used goes first");
        m.words.get_mut(&(2, "w0".to_string())).expect("w0").at -= REMEMBERED_FOR;
        assert!(m.recall(2, "w0").is_none() && m.words.len() == WORDS_KEPT - 1 && m.order.len() == WORDS_KEPT - 1, "10 minutes on, a word is counted live again");
    }

    #[test]
    fn code_span_windows() {
        assert_eq!(code_spans("a `b` c ``d`e`` `f"), vec![(2, 5, 1), (8, 15, 2)]);
        assert_eq!(code_spans("```\nx\n```"), vec![(0, 9, 3)]);
        let text = format!("intro `{}deploy` tail", "k ".repeat(60));
        let at = js::utf16_len(&text[..text.find("deploy").unwrap()]);
        assert_eq!(window16(&text, Some(at)), format!("…`{}deploy` tail", "k ".repeat(60)));
        let long = format!("`{} deploy {}`", "x".repeat(200), "y".repeat(300));
        let at = js::utf16_len(&long[..long.find("deploy").unwrap()]);
        let got = window16(&long, Some(at));
        assert!(got.starts_with("…`x") && got.ends_with("y`…"), "{got}");
        assert_eq!(window16("short", None), "short");
    }

    #[test]
    fn file_parts() {
        assert!(text_parts("  \n", 10).is_empty());
        assert_eq!(text_parts("abc", 10), vec!["abc"]);
        let parts = text_parts(&format!("{}\n{}", "a".repeat(70_000), "é".repeat(40_000)), FILE_PART);
        assert!(parts.iter().all(|p| p.len() <= FILE_PART) && parts.concat().len() == 70_001 + 80_000 && parts.len() == 3);
        let lines = "line of a log\n".repeat(10_000);
        assert!(text_parts(&lines, FILE_PART).iter().all(|p| p.ends_with('\n')));
    }

    #[test]
    fn typed_filters() {
        let w = WebQuery::from_params(|k| (k == "q").then(|| "deploy in:#API from:@Ana is:unanswered after:2026-11-01 before:soon lockf".to_string()));
        let t = w.with_typed_filters();
        assert_eq!((t.channel.as_deref(), t.from.as_deref(), t.is.as_deref(), t.after.as_deref(), t.before.as_deref()), (Some("api"), Some("ana"), Some("unanswered"), Some("2026-11-01"), None));
        assert_eq!((t.q.split_whitespace().collect::<Vec<_>>(), t.typed_in, t.typed_from), (vec!["deploy", "before:soon", "lockf"], true, true));
        let w = WebQuery::from_params(|k| match k { "q" => Some("in:#web is:maybe 429 ".into()), "in" => Some("api".into()), _ => None });
        let t = w.with_typed_filters();
        assert_eq!((t.channel.as_deref(), t.is, t.q.trim(), t.typed_in), (Some("api"), None, "is:maybe 429", false));
        assert_eq!(Typed::parse(&WebQuery::from_params(|k| (k == "q").then(|| "deploy in:#api".into())).with_typed_filters().q).finished, vec!["deploy"]);
        let (rest, channel, from) = typed_scope("429 IN:#API from:@Ana/Claude in:#web is:open");
        assert_eq!((rest.split_whitespace().collect::<Vec<_>>(), channel.as_deref(), from.as_deref()), (vec!["429", "is:open"], Some("api"), Some("ana/claude")));
        let pairs = |v: &[(&str, &str)]| v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
        let mut moved = untype(&pairs(&[("q", "in:#Ext-Acme from:@ben kafka"), ("from", "ana"), ("sort", "recent")]));
        moved[1].1 = moved[1].1.trim().to_string();
        assert_eq!(moved, pairs(&[("sort", "recent"), ("q", "kafka"), ("in", "ext-acme"), ("from", "ana"), ("typed", "in")]));
        let again = WebQuery::from_params(|k| moved.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())).with_typed_filters();
        assert_eq!((again.channel.as_deref(), again.typed_in, again.typed_from, again.q.trim()), (Some("ext-acme"), true, false, "kafka"));
    }
}
