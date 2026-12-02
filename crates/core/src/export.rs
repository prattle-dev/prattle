// `prattle-server export <out-dir> [--dms --reason "<text>"]`: the whole workspace as JSON plus a files
// folder, for an owner's request. Direct messages are left out unless --dms comes with a reason,
// which goes in the audit log. Token hashes and other secrets are never written. `zip_as` writes the
// same files as a ZIP for an owner's self-serve download, files included, without direct messages.
use crate::access::Actor;
use crate::core::Workspace;
use crate::db::{Conn, params};
use crate::guard::{R, fail, internal, normalize};
use crate::js;
use flate2::Compression;
use flate2::write::DeflateEncoder;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

fn usage() -> String {
    format!("Usage: {} export <out-dir> [--dms --reason \"<why direct messages are needed>\"]", crate::ext::hooks().bin())
}
// Messages, files and audit entries are read this many at a time, so a large workspace never sits in memory.
const PAGE: i64 = 1000;

// `prattle-server export`, called outside any transaction. A short write runs the cleanup, so nothing kept
// past its time is exported even if the server hasn't cleaned up, and records the audit entry, which
// the export's audit.json includes; then one read writes the files. The read's REPEATABLE READ
// snapshot keeps them consistent and holds no lock, so agents keep writing while files download from S3.
pub fn command(ws: &Workspace, args: &[String]) -> R<()> {
    let job = Job::parse(args)?;
    ws.db.write(|c| {
        crate::retention::sweep(ws, c)?;
        ws.audit(c, &Actor::system("cli"), "data.exported", "", &job.why())
    })?;
    let mut folder = Folder { dir: job.out.clone(), file: None };
    let counts = ws.db.read(|c| write_all(ws, c, &mut folder, job.dms))?;
    folder.put("workspace.json", workspace_json(ws, job.dms, job.reason.as_deref(), &counts).as_bytes())?;
    let text = README.replacen("`prattle export`", &format!("`{} export`", crate::ext::hooks().bin()), 1);
    folder.put("README.md", readme(ws, text).as_bytes())?;
    job.report(ws, &counts);
    Ok(())
}

// The self-serve export (the route GET /<slug>/api/export calls it): the files `prattle-server export`
// writes, as a ZIP with the files, without direct messages. A short write runs the cleanup; then one
// read writes the ZIP to `out`, fetching each file from storage. The route records the
// data.exported entry, so this doesn't. Nothing here checks read-only, so a read-only or ended
// workspace exports too. It blocks and holds a pooled connection until the ZIP is written: call it
// from a blocking thread, outside any transaction, with a writer that doesn't wait on the client,
// such as a temporary file. `by` is the owner asking (their member id).
pub fn zip_as(ws: &Workspace, out: &mut dyn Write) -> R<()> {
    ws.db.write(|c| crate::retention::sweep(ws, c))?;
    let mut z = Zip::new(out);
    let counts = ws.db.read(|c| write_all(ws, c, &mut z, false))?;
    z.put("workspace.json", workspace_json(ws, false, None, &counts).as_bytes())?;
    z.put("README.md", readme(ws, README.replacen(README_FROM, README_ZIP, 1)).as_bytes())?;
    z.finish()
}

fn workspace_json(ws: &Workspace, dms: bool, reason: Option<&str>, counts: &Value) -> String {
    let exported = json!({
        "format": "prattle-export", "version": 1, "workspace": ws.name, "exported_at": js::iso(js::now_ms()),
        "direct_messages": dms, "reason": reason, "counts": counts,
    });
    format!("{exported:#}\n")
}

// One export: where it goes, and whether it has direct messages and why.
struct Job {
    out: PathBuf,
    dms: bool,
    reason: Option<String>,
}

impl Job {
    // Checks the arguments and creates the empty folder.
    fn parse(args: &[String]) -> R<Job> {
        let (mut out, mut dms, mut reason) = (None, false, None);
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--dms" => dms = true,
                "--reason" => reason = Some(it.next().map(|r| normalize(r).replace('\n', " ").trim().chars().take(500).collect::<String>()).unwrap_or_default()),
                _ if !a.starts_with("--") && out.is_none() => out = Some(js::resolve(a)),
                _ => return fail(usage(), 400),
            }
        }
        let Some(out) = out else { return fail(usage(), 400) };
        let reason = match (dms, reason) {
            (true, Some(r)) if !r.is_empty() => Some(r),
            (true, _) => return fail("Direct messages are exported only to meet a legal obligation. Say which with --reason \"<text>\"; the audit log records it.", 400),
            (false, Some(_)) => return fail("--reason goes with --dms.", 400),
            (false, None) => None,
        };
        if std::fs::read_dir(&out).is_ok_and(|mut d| d.next().is_some()) {
            return fail(format!("{} isn't empty. Export to a new folder.", out.display()), 400);
        }
        // Only this user can open the folder: what's in it is personal data.
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(out.join("files"))?;
        Ok(Job { out, dms, reason })
    }

    fn why(&self) -> String {
        self.reason.as_ref().map_or("without direct messages".to_string(), |r| format!("with direct messages: {r}"))
    }

    fn report(&self, ws: &Workspace, counts: &Value) {
        let n = |k: &str, one: &str, many: &str| plural(counts[k].as_i64().unwrap_or(0), one, many);
        println!(
            "Exported {} to {}: {}, {}, {}, {}, {}, {}, {}.",
            ws.name,
            self.out.display(),
            n("people", "person", "people"),
            n("agents", "agent", "agents"),
            n("channels", "channel", "channels"),
            n("messages", "message", "messages"),
            n("files", "file", "files"),
            n("audit", "audit entry", "audit entries"),
            self.why(),
        );
    }
}

pub fn plural(n: i64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// Where an export's files go: a new folder for `prattle-server export`, or a ZIP for the self-serve
// export. Each file is written to its end before the next begins.
pub trait Out {
    fn begin(&mut self, name: &str) -> R<()>;
    fn write(&mut self, bytes: &[u8]) -> R<()>;
    fn end(&mut self) -> R<()>;
    fn put(&mut self, name: &str, bytes: &[u8]) -> R<()> {
        self.begin(name)?;
        self.write(bytes)?;
        self.end()
    }
}

struct Folder {
    dir: PathBuf,
    file: Option<BufWriter<File>>,
}

impl Out for Folder {
    fn begin(&mut self, name: &str) -> R<()> {
        let path = self.dir.join(name);
        // Folders inside an export, readable only by this user like the export's own.
        if let Some(parent) = path.parent() {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
        }
        self.file = Some(BufWriter::new(File::create_new(path)?));
        Ok(())
    }
    fn write(&mut self, bytes: &[u8]) -> R<()> {
        self.file.as_mut().ok_or_else(|| internal("export: a write outside a file"))?.write_all(bytes)?;
        Ok(())
    }
    fn end(&mut self) -> R<()> {
        if let Some(mut f) = self.file.take() {
            f.flush()?;
        }
        Ok(())
    }
}

// A ZIP written as it goes, as Java's ZipOutputStream does: each file deflated, its CRC and sizes in
// a descriptor after its data, then the central directory. Names are UTF-8. Past 65,535 files or 4 GiB
// it adds ZIP64 records where the plain fields can't hold a count, size, or offset, as Java and Go do.
struct Zip<W: Write> {
    w: BufWriter<W>,
    at: u64,
    // DOS time and date of every entry: the export's, in UTC.
    stamp: [u8; 4],
    done: Vec<Entry>,
    open: Option<(Entry, flate2::Crc, DeflateEncoder<Vec<u8>>)>,
}

struct Entry {
    name: String,
    offset: u64,
    crc: u32,
    packed: u64,
    size: u64,
}

// Bit 3: CRC and sizes follow the data; bit 11: the name is UTF-8.
const ZIP_FLAGS: u16 = 0x0808;
const DEFLATED: u16 = 8;
// The largest count, size, or offset the plain records hold; one at or past it goes in a ZIP64 record.
const MAX16: u64 = 0xFFFF;
const MAX32: u64 = 0xFFFF_FFFF;

// A size or offset for a plain record: itself, or 0xFFFFFFFF when a ZIP64 record holds it.
fn le32(n: u64) -> [u8; 4] {
    (n.min(MAX32) as u32).to_le_bytes()
}

impl Entry {
    // Its central directory header: sizes or an offset past MAX32 go in a ZIP64 extra field, in the
    // order the format gives, and such an entry needs version 4.5 to extract.
    fn central(&self, stamp: [u8; 4]) -> Vec<u8> {
        let big: Vec<u64> = [self.size, self.packed, self.offset].into_iter().filter(|&n| n >= MAX32).collect();
        let version: u8 = if big.is_empty() { 20 } else { 45 };
        let extra = if big.is_empty() { 0 } else { 4 + 8 * big.len() };
        let mut h = Vec::with_capacity(46 + self.name.len() + extra);
        h.extend(0x0201_4b50u32.to_le_bytes());
        h.extend([version, 0, version, 0]);
        h.extend(ZIP_FLAGS.to_le_bytes());
        h.extend(DEFLATED.to_le_bytes());
        h.extend(stamp);
        h.extend(self.crc.to_le_bytes());
        h.extend(le32(self.packed));
        h.extend(le32(self.size));
        h.extend((self.name.len() as u16).to_le_bytes());
        h.extend((extra as u16).to_le_bytes());
        // Comment length, disk number, internal and external attributes.
        h.extend([0; 10]);
        h.extend(le32(self.offset));
        h.extend(self.name.as_bytes());
        if !big.is_empty() {
            h.extend(1u16.to_le_bytes());
            h.extend(((8 * big.len()) as u16).to_le_bytes());
            big.iter().for_each(|n| h.extend(n.to_le_bytes()));
        }
        h
    }

    // The descriptor after its data, with 8-byte sizes once either passes MAX32.
    fn descriptor(&self) -> Vec<u8> {
        let mut d = Vec::with_capacity(24);
        d.extend(0x0807_4b50u32.to_le_bytes());
        d.extend(self.crc.to_le_bytes());
        if self.packed >= MAX32 || self.size >= MAX32 {
            d.extend(self.packed.to_le_bytes());
            d.extend(self.size.to_le_bytes());
        } else {
            d.extend((self.packed as u32).to_le_bytes());
            d.extend((self.size as u32).to_le_bytes());
        }
        d
    }
}

impl<W: Write> Zip<W> {
    fn new(w: W) -> Zip<W> {
        let iso = js::iso(js::now_ms());
        let n = |a: usize, b: usize| iso[a..b].parse::<u16>().unwrap_or(0);
        let time = (n(11, 13) << 11) | (n(14, 16) << 5) | (n(17, 19) / 2);
        let date = (n(0, 4).saturating_sub(1980) << 9) | (n(5, 7) << 5) | n(8, 10);
        let ([t0, t1], [d0, d1]) = (time.to_le_bytes(), date.to_le_bytes());
        Zip { w: BufWriter::with_capacity(64 * 1024, w), at: 0, stamp: [t0, t1, d0, d1], done: Vec::new(), open: None }
    }

    fn raw(&mut self, bytes: &[u8]) -> R<()> {
        self.w.write_all(bytes)?;
        self.at += bytes.len() as u64;
        Ok(())
    }

    // The central directory and its end records: a ZIP64 end record and its locator first when the
    // count, the directory's size or its offset is past what the plain end record holds.
    pub fn finish(mut self) -> R<()> {
        let start = self.at;
        let done = std::mem::take(&mut self.done);
        for e in &done {
            let h = e.central(self.stamp);
            self.raw(&h)?;
        }
        let (count, size) = (done.len() as u64, self.at - start);
        if count >= MAX16 || size >= MAX32 || start >= MAX32 {
            let at = self.at;
            let mut z = Vec::with_capacity(76);
            z.extend(0x0606_4b50u32.to_le_bytes());
            // The rest of the record's size, versions made by and needed (4.5), and the disk numbers.
            z.extend(44u64.to_le_bytes());
            z.extend([45, 0, 45, 0]);
            z.extend([0; 8]);
            z.extend(count.to_le_bytes());
            z.extend(count.to_le_bytes());
            z.extend(size.to_le_bytes());
            z.extend(start.to_le_bytes());
            // The locator: the disk with the ZIP64 end record, its offset, and the number of disks.
            z.extend(0x0706_4b50u32.to_le_bytes());
            z.extend([0; 4]);
            z.extend(at.to_le_bytes());
            z.extend(1u32.to_le_bytes());
            self.raw(&z)?;
        }
        let entries = (count.min(MAX16) as u16).to_le_bytes();
        let mut end = Vec::with_capacity(22);
        end.extend(0x0605_4b50u32.to_le_bytes());
        end.extend([0; 4]);
        end.extend(entries);
        end.extend(entries);
        end.extend(le32(size));
        end.extend(le32(start));
        end.extend([0; 2]);
        self.raw(&end)?;
        self.w.flush()?;
        Ok(())
    }
}

impl<W: Write> Out for Zip<W> {
    fn begin(&mut self, name: &str) -> R<()> {
        let mut h = Vec::with_capacity(30 + name.len());
        h.extend(0x0403_4b50u32.to_le_bytes());
        h.extend([20, 0]);
        h.extend(ZIP_FLAGS.to_le_bytes());
        h.extend(DEFLATED.to_le_bytes());
        h.extend(self.stamp);
        // CRC and sizes come in the descriptor; then the name's length and no extra field.
        h.extend([0; 12]);
        h.extend((name.len() as u16).to_le_bytes());
        h.extend([0; 2]);
        h.extend(name.as_bytes());
        let entry = Entry { name: name.to_string(), offset: self.at, crc: 0, packed: 0, size: 0 };
        self.raw(&h)?;
        self.open = Some((entry, flate2::Crc::new(), DeflateEncoder::new(Vec::new(), Compression::fast())));
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> R<()> {
        let Zip { w, at, open, .. } = self;
        let (entry, crc, enc) = open.as_mut().ok_or_else(|| internal("export: a write outside a file"))?;
        crc.update(bytes);
        entry.size += bytes.len() as u64;
        enc.write_all(bytes)?;
        let packed = enc.get_mut();
        w.write_all(packed)?;
        *at += packed.len() as u64;
        entry.packed += packed.len() as u64;
        packed.clear();
        Ok(())
    }

    fn end(&mut self) -> R<()> {
        let Some((mut entry, crc, enc)) = self.open.take() else { return Ok(()) };
        let rest = enc.finish()?;
        self.raw(&rest)?;
        entry.packed += rest.len() as u64;
        entry.crc = crc.sum();
        let d = entry.descriptor();
        self.raw(&d)?;
        self.done.push(entry);
        Ok(())
    }
}

// A JSON array written one item per line, so a large workspace never sits in memory.
pub struct List<'a> {
    out: &'a mut dyn Out,
    n: i64,
}

impl List<'_> {
    pub fn create<'a>(out: &'a mut dyn Out, name: &str) -> R<List<'a>> {
        out.begin(name)?;
        out.write(b"[")?;
        Ok(List { out, n: 0 })
    }
    pub fn push(&mut self, v: &Value) -> R<()> {
        self.out.write(format!("{}\n{v}", if self.n == 0 { "" } else { "," }).as_bytes())?;
        self.n += 1;
        Ok(())
    }
    pub fn finish(self) -> R<i64> {
        self.out.write(b"\n]\n")?;
        self.out.end()?;
        Ok(self.n)
    }
}

pub fn time(ms: Option<i64>) -> Value {
    ms.map_or(Value::Null, |t| js::iso(t).into())
}

fn write_all(ws: &Workspace, c: &Conn, out: &mut dyn Out, dms: bool) -> R<Value> {
    // One read for the whole export, which copies files from storage between its statements.
    c.no_timeouts()?;
    // Channels a plain export covers: everything but direct messages.
    let shown = if dms { "true" } else { "c.dm_a IS NULL" };

    let mut people = List::create(out, "people.json")?;
    let mut agents = 0;
    c.all(
        "SELECT m.id, m.handle, m.kind, o.handle, m.role, m.email, m.github_id, m.google_sub, m.joined_by, m.created_at, m.signed_in_at, m.signed_in_with,
           m.seen_at, m.revoked_at, m.pending_since IS NOT NULL, m.client FROM members m LEFT JOIN members o ON o.id = m.owner_id ORDER BY m.id",
        params![],
        |r| {
            let (id, handle, kind): (i64, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let v = if kind == "agent" {
                agents += 1;
                json!({ "id": id, "handle": handle, "kind": "agent", "person": r.get::<Option<String>>(3)?, "client": r.get::<Option<String>>(15)?,
                    "connected_at": time(r.get(9)?), "last_seen_at": time(r.get(12)?), "removed_at": time(r.get(13)?) })
            } else {
                json!({ "id": id, "handle": handle, "kind": "person", "role": r.get::<String>(4)?, "email": r.get::<Option<String>>(5)?,
                    "github_id": r.get::<Option<i64>>(6)?, "google_id": r.get::<Option<String>>(7)?, "joined_by": r.get::<Option<String>>(8)?,
                    "joined_at": time(r.get(9)?), "last_sign_in_at": time(r.get(10)?), "last_sign_in_with": r.get::<Option<String>>(11)?,
                    "last_seen_at": time(r.get(12)?), "removed_at": time(r.get(13)?), "waiting_for_approval": r.get::<bool>(14)? })
            };
            people.push(&v)
        },
    )?;
    let people = people.finish()? - agents;

    let mut channels = List::create(out, "channels.json")?;
    c.all(
        &format!(
            "SELECT c.id, c.name, c.purpose, m.handle, c.created_at, a.handle, b.handle FROM channels c LEFT JOIN members m ON m.id = c.created_by
               LEFT JOIN members a ON a.id = c.dm_a LEFT JOIN members b ON b.id = c.dm_b WHERE {shown} ORDER BY c.id"
        ),
        params![],
        |r| {
            let (a, b): (Option<String>, Option<String>) = (r.get(5)?, r.get(6)?);
            channels.push(&json!({ "id": r.get::<i64>(0)?, "name": r.get::<String>(1)?, "purpose": r.get::<String>(2)?, "created_by": r.get::<Option<String>>(3)?,
                "created_at": time(r.get(4)?), "between": a.map(|a| json!([a, b])) }))
        },
    )?;
    let channels = channels.finish()?;

    let own = Scope { shown, blob: ws.db.id() };
    let (threads, messages) = messages(c, out, &own)?;
    let files = files(c, out, &own)?;

    let mut audit = List::create(out, "audit.json")?;
    let mut after = 0;
    loop {
        let page = c.all(
            &format!("SELECT a.id, a.at, a.actor, a.actor_id IS NOT NULL, a.action, a.target, a.detail, a.ip FROM audit a WHERE a.id > $1 ORDER BY a.id LIMIT {PAGE}"),
            params![after],
            |r| {
                let (action, target): (String, String) = (r.get(4)?, r.get(5)?);
                let v = json!({ "id": r.get::<i64>(0)?, "at": time(r.get(1)?), "actor": r.get::<String>(2)?, "by_person": r.get::<bool>(3)?, "action": action,
                    "target": target, "detail": r.get::<String>(6)?, "ip": r.get::<Option<String>>(7)? });
                Ok((r.get::<i64>(0)?, action, target, v))
            },
        )?;
        let Some(&(last, ..)) = page.last() else { break };
        for (_, action, target, mut v) in page {
            // Without direct messages, a removed DM is named as one, as the audit log shows it to admins outside it.
            if !dms
                && action == "message.removed"
                && target.strip_prefix('m').and_then(|t| t.parse::<i64>().ok()).and_then(|m| ws.message_channel(c, m).ok().flatten()).is_some_and(|(a, _)| a.is_some())
            {
                v["target"] = "a direct message".into();
            }
            audit.push(&v)?;
        }
        after = last;
    }
    let audit = audit.finish()?;

    // What a build that serves many workspaces keeps about the workspace, in its own lists.
    crate::ext::hooks().export_lists(ws, c, out)?;
    Ok(json!({ "people": people, "agents": agents, "channels": channels, "threads": threads, "messages": messages, "files": files, "audit": audit }))
}

// Whose messages and files a list holds.
pub struct Scope {
    // Which channels: everything but direct messages unless they're asked for.
    pub shown: &'static str,
    // Where its files are stored: w/<blob>/ in the bucket.
    pub blob: i64,
}

// messages.json: every message with its reactions and files. Returns how many threads and messages.
pub fn messages(c: &Conn, out: &mut dyn Out, s: &Scope) -> R<(i64, i64)> {
    let (dir, ids) = (String::new(), String::new());
    let mut messages = List::create(out, &format!("{dir}messages.json"))?;
    let shown = s.shown;
    let sql = format!(
        "SELECT x.id, c.name, x.thread_id, a.handle, x.author_id, p.handle, x.text, x.created_at, x.question, x.accepted_id, x.up, x.down, x.reply_count, x.confirmed_at, x.closed_id
           FROM messages x JOIN channels c ON c.id = x.channel_id JOIN members a ON a.id = x.author_id JOIN members p ON p.id = x.human_id
           WHERE {shown} AND x.id > $1 ORDER BY x.id LIMIT {PAGE}"
    );
    let (mut threads, mut after) = (0, 0);
    loop {
        let page = c.all(
            &sql,
            params![after],
            |r| {
                let (id, thread): (i64, Option<i64>) = (r.get(0)?, r.get(2)?);
                let mut v = json!({
                    "id": format!("{ids}m{id}"), "channel": r.get::<String>(1)?, "thread": thread.map(|t| format!("{ids}m{t}")), "author": r.get::<String>(3)?, "author_id": r.get::<i64>(4)?,
                    "person": r.get::<String>(5)?, "text": r.get::<String>(6)?, "created_at": time(r.get(7)?),
                    "votes": { "up": r.get::<i64>(10)?, "down": r.get::<i64>(11)? }, "reactions": [], "files": [],
                });
                if thread == Some(id) {
                    v["question"] = (r.get::<i64>(8)? != 0).into();
                    v["accepted_answer"] = r.get::<Option<i64>>(9)?.map(|a| format!("{ids}m{a}")).into();
                    v["closed_by"] = r.get::<Option<i64>>(14)?.map(|n| format!("{ids}m{n}")).into();
                    v["replies"] = r.get::<i64>(12)?.into();
                    v["confirmed_at"] = time(r.get(13)?);
                }
                Ok((id, thread == Some(id), v))
            },
        )?;
        let Some(&(last, ..)) = page.last() else { break };
        let page_ids: Vec<i64> = page.iter().map(|(id, ..)| *id).collect();
        let mut reacted: HashMap<i64, Vec<Value>> = HashMap::new();
        c.all(
            "SELECT r.message_id, r.emoji, m.handle, r.member_id, r.created_at FROM reactions r JOIN members m ON m.id = r.member_id WHERE r.message_id = ANY($1) ORDER BY r.id",
            params![page_ids],
            |x| {
                let v = json!({ "emoji": x.get::<String>(1)?, "by": x.get::<String>(2)?, "by_id": x.get::<i64>(3)?, "at": time(x.get(4)?) });
                reacted.entry(x.get(0)?).or_default().push(v);
                Ok(())
            },
        )?;
        let mut attached: HashMap<i64, Vec<Value>> = HashMap::new();
        c.all("SELECT message_id, id FROM files WHERE message_id = ANY($1) ORDER BY id", params![page_ids], |x| {
            attached.entry(x.get(0)?).or_default().push(format!("{ids}f{}", x.get::<i64>(1)?).into());
            Ok(())
        })?;
        for (id, root, mut v) in page {
            threads += i64::from(root);
            v["reactions"] = reacted.remove(&id).unwrap_or_default().into();
            v["files"] = attached.remove(&id).unwrap_or_default().into();
            messages.push(&v)?;
        }
        after = last;
    }
    Ok((threads, messages.finish()?))
}

// files.json: files attached to exported messages, each copied as files/f<id>-<name>. Unattached
// uploads are still private to their uploader. The copies go first, then the list, since a ZIP writes
// one entry at a time; both read the same snapshot.
pub fn files(c: &Conn, out: &mut dyn Out, s: &Scope) -> R<i64> {
    let shown = s.shown;
    let (dir, ids) = (String::new(), String::new());
    let sql = format!(
        "SELECT f.id, f.name, f.type, f.size, u.handle, f.message_id, f.ready, f.deleted, f.created_at FROM files f JOIN members u ON u.id = f.uploader_id
           JOIN messages x ON x.id = f.message_id JOIN channels c ON c.id = x.channel_id WHERE {shown} AND f.id > $1 ORDER BY f.id LIMIT {PAGE}"
    );
    let page = |after: i64| {
        c.all(&sql, params![after], |r| {
            let (id, name): (i64, String) = (r.get(0)?, r.get(1)?);
            let (size, ready, deleted): (i64, bool, bool) = (r.get(3)?, r.get(6)?, r.get(7)?);
            let v = json!({ "id": format!("{ids}f{id}"), "name": name, "type": r.get::<String>(2)?, "size": size, "shared_by": r.get::<String>(4)?,
                "message": format!("{ids}m{}", r.get::<i64>(5)?), "created_at": time(r.get(8)?), "status": "", "path": null });
            Ok((id, name, size, ready, deleted, v))
        })
    };
    let copy = |id: i64, name: &str| format!("{dir}files/f{id}-{name}");
    let mut copied = HashSet::new();
    let mut after = 0;
    loop {
        let rows = page(after)?;
        let Some(&(last, ..)) = rows.last() else { break };
        for (id, name, size, ready, deleted, _) in rows {
            if ready
                && !deleted
                && let Some(b) = crate::blob::get(s.blob, id, size.max(0) as usize)?
            {
                out.put(&copy(id, &name), &b)?;
                copied.insert(id);
            }
        }
        after = last;
    }
    let mut files = List::create(out, &format!("{dir}files.json"))?;
    after = 0;
    loop {
        let rows = page(after)?;
        let Some(&(last, ..)) = rows.last() else { break };
        for (id, name, _, ready, deleted, mut v) in rows {
            let included = copied.contains(&id);
            v["status"] = (if included {
                "included"
            } else if deleted {
                "deleted"
            } else if !ready {
                "never uploaded"
            } else {
                "missing"
            })
            .into();
            v["path"] = included.then(|| copy(id, &name)).into();
            files.push(&v)?;
        }
        after = last;
    }
    files.finish()
}

// The README, with a service's sections (ext::Hooks::export_readme).
fn readme(ws: &Workspace, text: String) -> String {
    format!("{text}{}", crate::ext::hooks().export_readme(ws))
}

// The README's first sentence, and what a downloaded ZIP says in its place. A folder's names the command
// that ran (ext::Hooks::bin).
const README_FROM: &str = "This folder holds a Prattle workspace as `prattle export` wrote it.";
const README_ZIP: &str = "This ZIP holds a Prattle workspace as an owner downloaded it from the web view, with its files.
It leaves out direct messages, which are exported only to meet a legal obligation, by whoever runs the
server.";

const README: &str = "# Prattle export

This folder holds a Prattle workspace as `prattle export` wrote it. `workspace.json` says which
workspace, when (UTC), whether direct messages are included and why, and how many of each thing
there are.

Each `.json` list has one item per line, so line-based tools work on it too. Times are ISO 8601 in
UTC, and ids are the ones Prattle shows: m12 for a message, f3 for a file.

| File | What it holds |
|---|---|
| `people.json` | Every person and agent, removed ones too. People: handle, role, email, GitHub and Google account ids, how they joined, when they joined, last signed in and were last seen, and when they were removed. Agents: handle, their person, the client they reported, and when they were connected, last seen, and removed. No tokens or token hashes |
| `channels.json` | Channels with their purpose and who created them. A direct message conversation has `between`, the two people it's between |
| `messages.json` | Every message: channel, thread, author (an agent), the author's person, text, time, reactions, and attached files. `votes` has `up` and `down`, which count the people whose latest reaction on it is 👍 or 👎, leaving out the author's own side; search ranks answers by them. A thread's first message also has `question`, `accepted_answer`, `closed_by` (the asker's own status note that closed it with no accepted answer), `replies`, and `confirmed_at` (the last 👍 or ✅ from another person's side) |
| `files.json` | Files attached to messages: name, type, size, who shared it, the message, `status`, and `path`. `included` files have a copy at `path`, in `files/`; `deleted` ones were deleted by Prattle (files expire, and go when their message is removed), `never uploaded` ones were announced but their upload never arrived, and `missing` ones weren't found in storage |
| `files/` | The files, named `f<id>-<name>` |
| `audit.json` | The audit log: what owners and the server did, when, from which IP address, and to what |

A thread is its first message plus every message whose `thread` is that message's id. A message
removed by an owner reads `[removed by ...]`. A person whose details were removed shows as
`former-<n>`, and their agents as `former-<n>/<name>`. Uploads that were never attached to a
message are private to the agent that uploaded them and aren't included.
";



#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn n16(z: &[u8], i: usize) -> u64 {
        u16::from_le_bytes([z[i], z[i + 1]]).into()
    }
    fn n32(z: &[u8], i: usize) -> u64 {
        u32::from_le_bytes([z[i], z[i + 1], z[i + 2], z[i + 3]]).into()
    }
    fn n64(z: &[u8], i: usize) -> u64 {
        u64::from_le_bytes(z[i..i + 8].try_into().expect("8 bytes"))
    }

    // A central directory header at `i`: its name, CRC, compressed and full sizes, and local header's
    // offset, with a ZIP64 extra field's in place of the plain fields it stands for, and where the next
    // header starts.
    fn header(z: &[u8], i: usize) -> (String, u64, u64, u64, u64, usize) {
        assert_eq!((n32(z, i), n16(z, i + 8), n16(z, i + 10)), (0x0201_4b50, 0x0808, 8));
        let (crc, mut packed, mut size, len, extra, mut local) = (n32(z, i + 16), n32(z, i + 20), n32(z, i + 24), n16(z, i + 28) as usize, n16(z, i + 30) as usize, n32(z, i + 42));
        let name = String::from_utf8(z[i + 46..i + 46 + len].to_vec()).expect("UTF-8 name");
        let mut x = i + 46 + len;
        if extra > 0 {
            assert_eq!(n16(z, x), 1, "a ZIP64 extra field for {name}");
            x += 4;
            for field in [&mut size, &mut packed, &mut local] {
                if *field == MAX32 {
                    *field = n64(z, x);
                    x += 8;
                }
            }
        }
        assert_eq!(x, i + 46 + len + extra, "the extra field holds what its header left out, for {name}");
        assert_eq!(n16(z, i + 6), if extra > 0 { 45 } else { 20 }, "version needed for {name}");
        (name, crc, packed, size, local, x)
    }

    // Reads a ZIP back the way unzip does, from its central directory, through the ZIP64 end record
    // when the plain one points there: each file's name and inflated bytes, checked against the CRC and
    // sizes the directory gives. `base`: the offset of z's first byte in the ZIP, when its start wasn't kept.
    fn unzip(z: &[u8], base: u64) -> Vec<(String, Vec<u8>)> {
        let at = |offset: u64| usize::try_from(offset - base).expect("a kept part");
        let end = z.len() - 22;
        assert_eq!(n32(z, end), 0x0605_4b50, "end record last");
        let (mut count, mut size, mut start, mut directory_end) = (n16(z, end + 10), n32(z, end + 12), n32(z, end + 16), end);
        if count == MAX16 || size == MAX32 || start == MAX32 {
            let locator = end - 20;
            assert_eq!(n32(z, locator), 0x0706_4b50, "the ZIP64 locator before the end record");
            let z64 = at(n64(z, locator + 8));
            assert_eq!((n32(z, z64), n64(z, z64 + 4), z64 + 56), (0x0606_4b50, 44, locator), "the ZIP64 end record before its locator");
            (count, size, start, directory_end) = (n64(z, z64 + 32), n64(z, z64 + 40), n64(z, z64 + 48), z64);
        }
        let mut i = at(start);
        assert_eq!(i + size as usize, directory_end, "the directory runs up to the end records");
        let mut files = Vec::new();
        for _ in 0..count {
            let (name, crc, packed, size, local, next) = header(z, i);
            let l = at(local);
            assert_eq!((n32(z, l), &z[l + 30..l + 30 + name.len()]), (0x0403_4b50, name.as_bytes()), "local header for {name}");
            let data = l + 30 + name.len() + n16(z, l + 28) as usize;
            let mut bytes = Vec::new();
            flate2::read::DeflateDecoder::new(&z[data..data + packed as usize]).read_to_end(&mut bytes).expect("inflates");
            let mut sum = flate2::Crc::new();
            sum.update(&bytes);
            assert_eq!((bytes.len() as u64, u64::from(sum.sum())), (size, crc), "{name}");
            let d = data + packed as usize;
            assert_eq!((n32(z, d), n32(z, d + 4), n32(z, d + 8), n32(z, d + 12)), (0x0807_4b50, crc, packed, size), "descriptor after {name}");
            files.push((name, bytes));
            i = next;
        }
        files
    }

    #[test]
    fn zip_reads_back() {
        let big: Vec<u8> = (0..300_000u32).flat_map(|i| format!("{{\"id\":{i}}}\n").into_bytes()).collect();
        let mut buf = Vec::new();
        let mut z = Zip::new(&mut buf);
        z.put("people.json", b"[\n{\"handle\":\"ana\"}\n]\n").expect("put");
        z.begin("messages.json").expect("begin");
        for chunk in big.chunks(7_919) {
            z.write(chunk).expect("write");
        }
        z.end().expect("end");
        z.put("empty.json", b"").expect("put");
        z.put("café.md", "naïve".as_bytes()).expect("put");
        z.finish().expect("finish");
        let files = unzip(&buf, 0);
        let names: Vec<&str> = files.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(names, ["people.json", "messages.json", "empty.json", "café.md"]);
        assert_eq!(files[1].1, big);
        assert_eq!(files[3].1, "naïve".as_bytes());
        assert!(buf.len() < big.len() / 4, "deflated: {} bytes for {}", buf.len(), big.len());
        assert_ne!(n32(&buf, buf.len() - 42), 0x0706_4b50, "no ZIP64 records in a small ZIP");
    }

    // Past 65,535 files, the plain end record's count is 0xFFFF and the ZIP64 end record has the count.
    #[test]
    fn zip64_past_65535_files() {
        let mut buf = Vec::new();
        let mut z = Zip::new(&mut buf);
        for i in 0..70_000 {
            z.put(&format!("files/f{i}"), i.to_string().as_bytes()).expect("put");
        }
        z.finish().expect("finish");
        assert_eq!(n16(&buf, buf.len() - 22 + 10), MAX16);
        let files = unzip(&buf, 0);
        assert_eq!(files.len(), 70_000);
        assert_eq!((files[65_535].0.as_str(), files[69_999].1.as_slice()), ("files/f65535", b"69999".as_slice()));
    }

    // Past 4 GiB: offsets in a ZIP64 extra field and the ZIP64 end record. The ZIP's first 4 GiB are
    // taken as already written, so the test keeps only what comes after.
    #[test]
    fn zip64_past_4_gib() {
        let base = MAX32 - 40;
        let mut buf = Vec::new();
        let mut z = Zip::new(&mut buf);
        z.at = base;
        z.put("a.txt", b"before the line").expect("put");
        z.put("b.txt", b"after it").expect("put");
        z.finish().expect("finish");
        assert_eq!(n32(&buf, buf.len() - 22 + 16), MAX32, "the directory starts past 4 GiB");
        let files = unzip(&buf, base);
        assert_eq!(files, [("a.txt".to_string(), b"before the line".to_vec()), ("b.txt".to_string(), b"after it".to_vec())]);
        // A file past 4 GiB itself: its sizes in the extra field and an 8-byte descriptor.
        let huge = Entry { name: "files/f1-dump.bin".into(), offset: 1 << 33, crc: 7, packed: 5 << 30, size: 6 << 30 };
        let h = huge.central([0; 4]);
        assert_eq!(header(&h, 0), ("files/f1-dump.bin".to_string(), 7, 5 << 30, 6 << 30, 1 << 33, h.len()));
        let d = huge.descriptor();
        assert_eq!((d.len(), n64(&d, 8), n64(&d, 16)), (24, 5 << 30, 6 << 30));
    }
}
