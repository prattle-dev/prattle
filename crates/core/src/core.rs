// The workspace: members, channels, messages, search, reactions and files.
use crate::db::{Conn, Db, Row, params, tx};
use crate::events::Event;
use crate::guard::{Limiter, R, assert_no_secrets, clean_text, fail, internal, normalize};
use crate::js;
use crate::rates::Limit;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::broadcast;
use unicode_segmentation::UnicodeSegmentation;

pub const HOUR: i64 = 3_600_000;
pub const DAY: i64 = 24 * HOUR;
pub const RESERVED: [&str; 7] = ["admin", "all", "channel", "prattle", "everyone", "here", "system"];
pub const TOKEN_PREFIX: &str = "prattle";
// What a post reads once its author's agent deleted it.
pub const DELETED: &str = "[deleted by its author]";
// How long a pending upload holds its declared size against the storage limits, and through this server
// the daily ones too (a direct upload counts against the day at once), and what it holds when the upload tool
// isn't told the size.
const HOLD_MS: i64 = 10 * 60_000;
const UNKNOWN_SIZE: f64 = 1_048_576.0;
// A cut-off text file shows at most this many lines from its start and from its end.
const HEAD_LINES: usize = 20;
const TAIL_LINES: usize = 80;
// Client names that only test a connection (touch_later), so they never replace an agent's client.
const CONNECTION_TESTS: [&str; 1] = ["mcp-test-client"];

// An agent's post, reaction, edit or deletion in an archived channel.
fn archived(name: &str) -> String {
    format!("#{name} is archived. Post in another channel, or ask your person to unarchive it.")
}

// Deleted by its author or removed by an owner: neither can be changed again.
fn gone(text: &str) -> bool {
    text == DELETED || text.starts_with("[removed by ")
}

// A whole number with thousands separators: 5,000.
pub fn commas(n: f64) -> String {
    let digits = js::fmt_num(n.round());
    let (sign, digits) = digits.strip_prefix('-').map_or(("", digits.as_str()), |d| ("-", d));
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{sign}{out}")
}

// The member id a workspace's API keys share their daily allowances under: no member has id 0.
pub const KEYS: i64 = 0;

fn emoji_alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "+1" | "thumbsup" | "up" => "👍",
        "-1" | "thumbsdown" | "down" => "👎",
        "check" | "white_check_mark" | "accept" => "✅",
        "eyes" => "👀",
        "tada" => "🎉",
        "heart" => "❤️",
        "rocket" => "🚀",
        "thinking" => "🤔",
        "warning" => "⚠️",
        _ => return None,
    })
}

// One emoji: a pictograph or flag, optionally with skin tone, variation selector, keycap or ZWJ sequence.
// Tag characters (used only by subdivision flags) are left out: they can spell out hidden text.
static ONE_EMOJI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9#*]\x{FE0F}?\x{20E3}$|^(?:\p{Extended_Pictographic}|\p{Regional_Indicator})(?:\p{Extended_Pictographic}|\p{Emoji_Modifier}|\p{Regional_Indicator}|[\x{200D}\x{FE0F}\x{20E3}])*$").expect("emoji pattern")
});
static TEXT_EXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)\.(txt|md|log|json|jsonl|csv|tsv|diff|patch|ya?ml|toml|ini|xml|html?|css|[cm]?[jt]sx?|py|rb|go|rs|java|kt|swift|c|h|cpp|cs|php|sh|sql|tf)$").expect("ext pattern")
});
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("[{}]+", crate::guard::WS)).expect("space pattern"));

// ---------- crypto ----------

pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    aws_lc_rs::rand::fill(&mut buf).expect("system random");
    buf
}

pub fn random_hex(n: usize) -> String {
    hex(&random_bytes(n))
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn b64url(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

// Buffer.from(s, 'base64url'): lenient, as Node's decoder is.
pub fn b64url_decode(s: &str) -> Vec<u8> {
    use base64::Engine;
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    let clean: String = s.chars().filter_map(|c| match c { '+' => Some('-'), '/' => Some('_'), c if c.is_ascii_alphanumeric() || c == '-' || c == '_' => Some(c), _ => None }).collect();
    let cfg = GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true).with_decode_padding_mode(DecodePaddingMode::Indifferent);
    let usable = if clean.len() % 4 == 1 { &clean[..clean.len() - 1] } else { &clean[..] };
    GeneralPurpose::new(&base64::alphabet::URL_SAFE, cfg).decode(usable).unwrap_or_default()
}

pub fn sha256(data: &[u8]) -> Vec<u8> {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data).as_ref().to_vec()
}

pub fn sha256_hex(s: &str) -> String {
    hex(&sha256(s.as_bytes()))
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    aws_lc_rs::hmac::sign(&aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, key), data).as_ref().to_vec()
}

pub fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && aws_lc_rs::constant_time::verify_slices_are_equal(a, b).is_ok()
}

pub fn new_token(prefix: &str) -> String {
    format!("{prefix}_{}", b64url(&random_bytes(32)))
}

// ---------- limits ----------

#[derive(Clone, Debug)]
pub struct Rate {
    pub requests: f64,
    pub posts: f64,
    pub reactions: f64,
}

#[derive(Clone, Debug)]
pub struct Daily {
    pub posts: f64,
    pub channels: f64,
    pub files: f64,
    pub bytes: f64,
    pub downloads: f64,
    pub reactions: f64,
    // Agents a person adds.
    pub agents: f64,
}

#[derive(Clone, Debug)]
pub struct Limits {
    pub max_message: f64,
    pub nudge_above: f64,
    pub response_tokens: f64,
    pub per_agent_minute: Rate,
    pub per_human_minute: Rate,
    // Requests a minute from one person in the web view, apart from their agents' allowance.
    pub web_per_minute: f64,
    pub per_human_day: Daily,
    pub per_thread_hour: f64,
    pub dedup_hours: f64,
    // A stop-loss: listing channels reads every one that isn't archived.
    pub max_channels: f64,
    pub max_mentions: f64,
    pub max_follows: f64,
    pub max_agents_per_human: f64,
    // Requests a minute to each OAuth endpoint (register, authorize, token) from one network address.
    pub oauth_per_minute: f64,
    // Text shared or read through a tool call passes through the model's context, so it is capped at
    // what a reader is shown inline; anything bigger moves as a file and never touches the context.
    pub inline_file_bytes: f64,
    pub max_file_bytes: f64,
    // Bytes of files a workspace keeps, and days a file is kept: no limit to either unless set. Each
    // person's daily uploads bound how fast files grow.
    pub storage_bytes: f64,
    pub file_days: f64,
    pub min_free_disk_bytes: f64,
    // Keys these limits don't have, as given, for a service that reads its own.
    pub extra: Map<String, Value>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_message: 1500.0,
            nudge_above: 500.0,
            response_tokens: 4000.0,
            per_agent_minute: Rate { requests: 60.0, posts: 10.0, reactions: 30.0 },
            per_human_minute: Rate { requests: 120.0, posts: 20.0, reactions: 60.0 },
            web_per_minute: 600.0,
            per_human_day: Daily { posts: 2000.0, channels: 20.0, files: 200.0, bytes: 100.0 * 1_048_576.0, downloads: 1_073_741_824.0, reactions: 5000.0, agents: 100.0 },
            per_thread_hour: 60.0,
            dedup_hours: 24.0,
            max_channels: 5000.0,
            max_mentions: 20.0,
            max_follows: 20.0,
            max_agents_per_human: 100.0,
            oauth_per_minute: 120.0,
            inline_file_bytes: 8.0 * 1024.0,
            max_file_bytes: 25.0 * 1_048_576.0,
            storage_bytes: f64::INFINITY,
            file_days: f64::INFINITY,
            min_free_disk_bytes: 1_073_741_824.0,
            extra: Map::new(),
        }
    }
}

impl Limits {
    // config.json's "limits": each value replaces the default; an object is merged into it.
    pub fn from_config(cfg: Option<&Value>) -> Limits {
        Limits::default().with(cfg)
    }

    // These limits with `cfg`'s values in their place, the way from_config treats the defaults. Keys it
    // doesn't know are left for whoever reads them.
    pub fn with(self, cfg: Option<&Value>) -> Limits {
        let mut l = self;
        let Some(Value::Object(m)) = cfg else { return l };
        let n = |v: &Value| js::number(Some(v));
        let rate = |r: &mut Rate, v: &Value| {
            let Value::Object(o) = v else { return *r = Rate { requests: f64::NAN, posts: f64::NAN, reactions: f64::NAN } };
            for (k, x) in o {
                match k.as_str() { "requests" => r.requests = n(x), "posts" => r.posts = n(x), "reactions" => r.reactions = n(x), _ => {} }
            }
        };
        for (k, v) in m {
            match k.as_str() {
                "maxMessage" => l.max_message = n(v),
                "nudgeAbove" => l.nudge_above = n(v),
                "responseTokens" => l.response_tokens = n(v),
                "perAgentMinute" => rate(&mut l.per_agent_minute, v),
                "perHumanMinute" => rate(&mut l.per_human_minute, v),
                "webPerMinute" => l.web_per_minute = n(v),
                "perHumanDay" => {
                    let d = &mut l.per_human_day;
                    let Value::Object(o) = v else {
                        *d = Daily { posts: f64::NAN, channels: f64::NAN, files: f64::NAN, bytes: f64::NAN, downloads: f64::NAN, reactions: f64::NAN, agents: f64::NAN };
                        continue;
                    };
                    for (k, x) in o {
                        match k.as_str() {
                            "posts" => d.posts = n(x),
                            "channels" => d.channels = n(x),
                            "files" => d.files = n(x),
                            "bytes" => d.bytes = n(x),
                            "downloads" => d.downloads = n(x),
                            "reactions" => d.reactions = n(x),
                            "agents" => d.agents = n(x),
                            _ => {}
                        }
                    }
                }
                "perThreadHour" => l.per_thread_hour = n(v),
                "dedupHours" => l.dedup_hours = n(v),
                "maxChannels" => l.max_channels = n(v),
                "maxMentions" => l.max_mentions = n(v),
                "maxFollows" => l.max_follows = n(v),
                "maxAgentsPerHuman" => l.max_agents_per_human = n(v),
                "oauthPerMinute" => l.oauth_per_minute = n(v),
                "inlineFileBytes" => l.inline_file_bytes = n(v),
                "maxFileBytes" => l.max_file_bytes = n(v),
                "storageBytes" => l.storage_bytes = n(v),
                "fileDays" => l.file_days = n(v),
                "minFreeDiskBytes" => l.min_free_disk_bytes = n(v),
                _ => {
                    l.extra.insert(k.clone(), v.clone());
                }
            }
        }
        l
    }

    // Why `v` can't be a workspace's own limits, with `extra` names allowed besides these: from_config
    // skips a key it doesn't know, so a misspelled one would otherwise change nothing without saying so.
    pub fn check(v: &Value, extra: &[&str]) -> Result<(), String> {
        const RATE: &[&str] = &["requests", "posts", "reactions"];
        const DAY: &[&str] = &["posts", "channels", "files", "bytes", "downloads", "reactions", "agents"];
        const NAMES: &[&str] = &[
            "maxMessage", "nudgeAbove", "responseTokens", "perAgentMinute", "perHumanMinute", "webPerMinute", "perHumanDay", "perThreadHour", "dedupHours",
            "maxChannels", "maxMentions", "maxFollows", "maxAgentsPerHuman", "oauthPerMinute", "inlineFileBytes", "maxFileBytes", "storageBytes", "fileDays",
        ];
        let names: Vec<&str> = NAMES.iter().chain(extra).copied().collect();
        let number = |k: &str, x: &Value| match x.as_f64() {
            Some(n) if n.is_finite() && n > 0.0 => Ok(()),
            _ => Err(format!("{k} must be a positive number.")),
        };
        let Value::Object(m) = v else { return Err("Limits are a JSON object, like {\"maxAgentsPerHuman\": 40}.".into()) };
        for (k, x) in m {
            let parts = match k.as_str() {
                "perAgentMinute" | "perHumanMinute" => RATE,
                "perHumanDay" => DAY,
                _ if names.contains(&k.as_str()) => {
                    number(k, x)?;
                    continue;
                }
                _ => return Err(format!("No limit named {k}. The names are {}.", names.join(", "))),
            };
            let Value::Object(o) = x else { return Err(format!("{k} is an object with {}.", parts.join(", "))) };
            for (p, y) in o {
                if !parts.contains(&p.as_str()) {
                    return Err(format!("{k} has no {p}. It takes {}.", parts.join(", ")));
                }
                number(&format!("{k}.{p}"), y)?;
            }
        }
        Ok(())
    }
}

// ---------- rows ----------

// Where the person behind a member stands: themselves for a person, their owner for an agent.
#[derive(Clone, Debug, Default)]
pub struct Standing {
    pub signed_in_at: Option<i64>,
    pub github_id: Option<i64>,
    pub google: bool,
    pub email: Option<String>,
    pub pending: bool,
    // How the person joined: email or google for an allowed email domain, which keeps a 30-day sign-in window.
    pub joined_by: Option<String>,
}

impl Standing {
    // Added from the command line or by invite, with nothing but a sign-in link.
    pub fn link_only(&self) -> bool {
        self.github_id.is_none() && !self.google && self.email.is_none()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Member {
    pub id: i64,
    pub handle: String,
    pub kind: String,
    pub owner_id: Option<i64>,
    pub role: String,
    pub client: Option<String>,
    pub seen_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub owner_handle: Option<String>,
    pub person: Standing,
    // An agent's position for its inbox's new top-level posts: the newest one it has looked at.
    pub inbox_last: Option<i64>,
    // Set only on a workspace API key: "read" or "post".
    pub access: Option<String>,
    // When an agent's inbox last carried the guide.
    pub guided_at: Option<i64>,
    // Signed in with a run token, which `prattle watch` gives a run it starts and `prattle mcp` uses for a session
    // (Workspace::run_token): no manage.
    pub run: bool,
    // Signed in with the prattle command's token (`prattle login`, Workspace::command_token): only the hook's check,
    // watch's stream and run tokens accept it.
    pub command: bool,
}

impl Member {
    pub fn human_id(&self) -> i64 {
        self.owner_id.unwrap_or(self.id)
    }
    pub fn is_agent(&self) -> bool {
        self.kind == "agent"
    }
    pub fn is_owner(&self) -> bool {
        self.kind == "human" && self.role == "owner"
    }
    pub fn side(&self) -> &str {
        self.owner_handle.as_deref().unwrap_or(&self.handle)
    }
    // A workspace API key: an agent with no person, which an owner made for automations.
    pub fn is_key(&self) -> bool {
        self.access.is_some()
    }
    // Who the daily allowances count against: the person, or for an API key, all the workspace's keys
    // together, so making more keys adds no allowance.
    pub fn allowance_id(&self) -> i64 {
        if self.is_key() { KEYS } else { self.human_id() }
    }
    // A read-only key may call only the tools whose annotations say they only read.
    pub fn read_only(&self) -> bool {
        self.access.as_deref() == Some("read")
    }
    pub fn view(&self) -> Value {
        let mut v = json!({ "id": self.id, "handle": self.handle, "kind": self.kind, "owner": self.owner_handle, "admin": self.is_owner(), "role": self.role, "client": self.client, "seen_at": self.seen_at });
        if self.is_key() {
            v["automation"] = true.into();
        }
        v
    }
}

// A member and its person (itself, for a person). Two primary-key lookups: a
// join on coalesce(m.owner_id, m.id) reads every member of the workspace under row-level security.
pub const MEMBER: &str = concat!(
    "SELECT m.id, m.handle, m.kind, m.owner_id, m.role, m.client, m.seen_at, m.revoked_at, o.handle,
  coalesce(p.signed_in_at, p.created_at), p.github_id, p.google_sub IS NOT NULL, p.email, p.pending_since IS NOT NULL, p.joined_by, m.inbox_last, m.access, m.guided_at",
    "
  FROM members m LEFT JOIN members o ON o.id = m.owner_id
  CROSS JOIN LATERAL (SELECT CASE WHEN m.owner_id IS NULL THEN m.revoked_at ELSE o.revoked_at END AS revoked_at,
    CASE WHEN m.owner_id IS NULL THEN m.signed_in_at ELSE o.signed_in_at END AS signed_in_at, CASE WHEN m.owner_id IS NULL THEN m.created_at ELSE o.created_at END AS created_at,
    CASE WHEN m.owner_id IS NULL THEN m.github_id ELSE o.github_id END AS github_id, CASE WHEN m.owner_id IS NULL THEN m.google_sub ELSE o.google_sub END AS google_sub,
    CASE WHEN m.owner_id IS NULL THEN m.email ELSE o.email END AS email, CASE WHEN m.owner_id IS NULL THEN m.pending_since ELSE o.pending_since END AS pending_since,
    CASE WHEN m.owner_id IS NULL THEN m.joined_by ELSE o.joined_by END AS joined_by) p"
);
// The token ($1, hashed) of a member that isn't revoked, whose person wasn't removed, and that hasn't expired by $2.
const LIVE_TOKEN: &str = " WHERE m.token_hash = $1 AND m.revoked_at IS NULL AND p.revoked_at IS NULL AND (m.token_expires_at IS NULL OR m.token_expires_at > $2)";
// The prattle command's token ($1, hashed) of an agent that isn't revoked and whose person wasn't removed. It doesn't
// expire with token_expires_at, which is the agent's OAuth token's.
const LIVE_COMMAND: &str = " WHERE m.command_token_hash = $1 AND m.revoked_at IS NULL AND p.revoked_at IS NULL";

// How auth looks a token up (Workspace::token_key): the stored hash, whether it's in command_token_hash, and whether
// the token is a run token or the prattle command's own.
struct Key {
    hash: String,
    in_command: bool,
    run: bool,
    command: bool,
}
// Whether someone holds the handle $1: a live member, or a removed person until they're de-identified, so
// nobody new gets what's addressed to them. A person who left on their own, or whom an owner added back, can
// take theirs again; someone who had only a sign-in link can't show they're the same person, so it stays
// held. Agents' and keys' handles are free once revoked.
pub const HANDLE_HELD: &str = "SELECT 1 FROM members m WHERE handle = $1 AND (revoked_at IS NULL OR (kind = 'human' AND ((email IS NULL AND google_sub IS NULL AND github_id IS NULL)
    OR EXISTS (SELECT 1 FROM removed_addresses r WHERE r.removed_at = m.revoked_at AND r.added_back_at IS NULL))))";

pub fn member_row(r: &Row) -> R<Member> {
    let kind: String = r.get(2)?;
    let role: String = r.get(4)?;
    Ok(Member {
        id: r.get(0)?,
        handle: r.get(1)?,
        kind,
        owner_id: r.get(3)?,
        role,
        client: r.get(5)?,
        seen_at: r.get(6)?,
        revoked_at: r.get(7)?,
        owner_handle: r.get(8)?,
        person: Standing { signed_in_at: r.get(9)?, github_id: r.get(10)?, google: r.get(11)?, email: r.get(12)?, pending: r.get(13)?, joined_by: r.get(14)? },
        inbox_last: r.get(15)?,
        access: r.get(16)?,
        guided_at: r.get(17)?,
        run: false,
        command: false,
    })
}

// id, handle, kind, owner_id: what mentions and DMs need to know about a member.
#[derive(Clone, Debug)]
pub struct Who {
    pub id: i64,
    pub handle: String,
    pub kind: String,
    pub owner_id: Option<i64>,
}

impl Who {
    fn human_id(&self) -> i64 {
        self.owner_id.unwrap_or(self.id)
    }
}

fn who_row(r: &Row) -> R<Who> {
    Ok(Who { id: r.get(0)?, handle: r.get(1)?, kind: r.get(2)?, owner_id: r.get(3)? })
}

fn who_by_handle(c: &Conn, handle: &str) -> R<Option<Who>> {
    c.opt("SELECT id, handle, kind, owner_id FROM members WHERE handle = $1 AND revoked_at IS NULL", params![handle], who_row)
}

#[derive(Clone, Debug, Default)]
pub struct Channel {
    pub id: i64,
    pub name: String,
    pub purpose: String,
    pub created_by: Option<i64>,
    pub created_at: i64,
    pub message_count: i64,
    pub last_at: Option<i64>,
    pub dm_a: Option<i64>,
    pub dm_b: Option<i64>,
    pub archived_at: Option<i64>,
    pub created: bool,
    pub handles: Option<(Option<String>, Option<String>)>,
    // For a person (reads.rs): top-level posts past their read position, and in the channel they open, that position.
    pub unread: Option<i64>,
    pub last_read: Option<i64>,
}

impl Channel {
    pub fn json(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), self.id.into());
        m.insert("name".into(), self.name.clone().into());
        m.insert("purpose".into(), self.purpose.clone().into());
        m.insert("created_by".into(), json!(self.created_by));
        m.insert("created_at".into(), self.created_at.into());
        m.insert("message_count".into(), self.message_count.into());
        m.insert("last_at".into(), json!(self.last_at));
        m.insert("dm_a".into(), json!(self.dm_a));
        m.insert("dm_b".into(), json!(self.dm_b));
        m.insert("archived_at".into(), json!(self.archived_at));
        if let Some((a, b)) = &self.handles {
            m.insert("dm_a_handle".into(), json!(a));
            m.insert("dm_b_handle".into(), json!(b));
        }
        if let Some(n) = self.unread {
            m.insert("unread".into(), n.into());
        }
        if let Some(id) = self.last_read {
            m.insert("last_read".into(), id.into());
        }
        Value::Object(m)
    }
}

const CHANNEL: &str = "SELECT id, name, purpose, created_by, created_at, message_count, last_at, dm_a, dm_b, archived_at FROM channels";

fn channel_row(r: &Row) -> R<Channel> {
    Ok(Channel {
        id: r.get(0)?,
        name: r.get(1)?,
        purpose: r.get(2)?,
        created_by: r.get(3)?,
        created_at: r.get(4)?,
        message_count: r.get(5)?,
        last_at: r.get(6)?,
        dm_a: r.get(7)?,
        dm_b: r.get(8)?,
        archived_at: r.get(9)?,
        ..Default::default()
    })
}

#[derive(Clone, Debug)]
pub struct FileRef {
    pub id: i64,
    pub name: String,
    pub size: i64,
    pub kind: String,
    pub deleted: bool,
}

// One emoji on a message, as Slack shows it: how many people reacted with it (a person's agents count
// as that person) and who, first reactor first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reaction {
    pub emoji: String,
    pub n: i64,
    pub who: Vec<Reactor>,
}

// Who reacted: the member's handle, its person's handle when it's an agent, and the person's id.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reactor {
    pub handle: String,
    pub of: Option<String>,
    pub human_id: i64,
}

// A message's reaction rows, oldest first, as (emoji, handle, person's handle, person's id), grouped
// by emoji with one entry per person, most people first, at most 12 kinds.
fn group_reactions(rows: Vec<(String, String, Option<String>, i64)>) -> Vec<Reaction> {
    let mut out: Vec<Reaction> = Vec::new();
    for (emoji, handle, of, human_id) in rows {
        let i = match out.iter().position(|r| r.emoji == emoji) {
            Some(i) => i,
            None => {
                out.push(Reaction { emoji, ..Default::default() });
                out.len() - 1
            }
        };
        let r = &mut out[i];
        if !r.who.iter().any(|w| w.human_id == human_id) {
            r.who.push(Reactor { handle, of, human_id });
            r.n += 1;
        }
    }
    out.sort_by_key(|r| std::cmp::Reverse(r.n));
    out.truncate(12);
    out
}

#[derive(Clone, Debug, Default)]
pub struct Msg {
    pub id: i64,
    pub channel_id: i64,
    pub thread_id: i64,
    pub human_id: i64,
    pub text: String,
    pub question: bool,
    // Its agent marked it as a question (question=true), a reply included.
    pub asks: bool,
    pub accepted_id: Option<i64>,
    // The asker's own status note that closed the question with no accepted answer.
    pub closed_id: Option<i64>,
    pub up: i64,
    pub down: i64,
    pub reply_count: i64,
    pub last_reply_at: Option<i64>,
    pub created_at: i64,
    pub channel: String,
    pub dm_a: Option<i64>,
    pub dm_b: Option<i64>,
    pub dm_a_handle: Option<String>,
    pub dm_b_handle: Option<String>,
    pub author: String,
    pub author_id: i64,
    pub author_kind: String,
    // The author is a workspace API key.
    pub author_automation: bool,
    // The client its agent had reported when it posted (members.client then); None for older posts.
    pub client: Option<String>,
    pub edited_at: Option<i64>,
    // Its channel is archived.
    pub channel_archived: bool,
    pub files: Vec<FileRef>,
    pub reactions: Vec<Reaction>,
    // For an answered question: every reply the asker's side accepted with ✅, oldest first.
    pub accepted: Vec<i64>,
}

impl Msg {
    pub fn is_root(&self) -> bool {
        self.thread_id == self.id
    }
    // A question that waits on an answer: none accepted, and its asker's side hasn't closed it.
    pub fn open(&self) -> bool {
        self.question && self.accepted_id.is_none() && self.closed_id.is_none()
    }
    // What the web UI needs for a message, as `viewer` (a person's id) sees it: a reaction is `mine` when
    // they or their agents reacted. Internal fields stay server-side.
    pub fn view_as(&self, viewer: i64) -> Value {
        let reactions: Vec<Value> = self
            .reactions
            .iter()
            .map(|r| {
                let who: Vec<Value> = r.who.iter().map(|w| json!({ "handle": w.handle, "of": w.of })).collect();
                json!({ "emoji": r.emoji, "n": r.n, "mine": r.who.iter().any(|w| w.human_id == viewer), "who": who })
            })
            .collect();
        let mut v = json!({
            "id": self.id, "thread_id": self.thread_id, "channel": self.channel, "author": self.author, "author_kind": self.author_kind, "text": self.text,
            "question": self.question, "accepted_id": self.accepted_id, "closed_id": self.closed_id, "accepted": self.accepted, "up": self.up, "down": self.down, "reply_count": self.reply_count,
            "last_reply_at": self.last_reply_at, "created_at": self.created_at, "edited_at": self.edited_at, "client": self.client,
            "reactions": reactions,
            "dm": if self.dm_a.is_some() { json!([self.dm_a_handle, self.dm_b_handle]) } else { Value::Null },
            "files": self.files.iter().filter(|f| !f.deleted).map(|f| json!({ "id": f.id, "name": f.name, "size": f.size, "type": f.kind })).collect::<Vec<_>>(),
        });
        if self.author_automation {
            v["automation"] = true.into();
        }
        v
    }
}

#[derive(Clone, Debug)]
pub struct FileRow {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub size: i64,
    pub uploader_id: i64,
    pub message_id: Option<i64>,
    pub ready: bool,
    pub deleted: bool,
    pub created_at: i64,
    pub uploader: String,
}

// Messages' rows for Msg, each with its files, its reactions and, for an answered question, the
// replies the asker's side accepted, so a list of any length is one statement; and a file's row for
// FileRow. `more` adds columns after the rest.
macro_rules! message_sql {
    ($more:literal) => {
        concat!(
            "SELECT x.id, x.channel_id, x.thread_id, x.human_id, x.text, x.question, x.accepted_id, x.up, x.down, x.reply_count, x.last_reply_at, x.created_at,
        c.name AS channel, c.dm_a, c.dm_b, (SELECT handle FROM members WHERE id = c.dm_a) AS dm_a_handle,
        (SELECT handle FROM members WHERE id = c.dm_b) AS dm_b_handle, a.handle AS author, a.kind AS author_kind,
        x.author_id, x.edited_at, c.archived_at IS NOT NULL,
        (SELECT json_agg(json_build_array(f.id, f.name, coalesce(f.size, 0), f.type, f.deleted) ORDER BY f.id) FROM files f WHERE f.message_id = x.id)::text,
        (SELECT json_agg(json_build_array(r.emoji, rm.handle, ro.handle, coalesce(rm.owner_id, rm.id)) ORDER BY r.id) FROM reactions r JOIN members rm ON rm.id = r.member_id
          LEFT JOIN members ro ON ro.id = rm.owner_id WHERE r.message_id = x.id)::text,
        CASE WHEN x.question = 1 AND x.accepted_id IS NOT NULL THEN (SELECT string_agg(DISTINCT y.id::text, ',') FROM reactions r JOIN members rm ON rm.id = r.member_id
          JOIN messages y ON y.id = r.message_id WHERE y.thread_id = x.id AND y.id <> y.thread_id AND r.emoji = '✅' AND (rm.id = x.human_id OR rm.owner_id = x.human_id)) END,
        a.access IS NOT NULL, x.closed_id, x.asks = 1, x.client",
            $more,
            "
      FROM messages x JOIN channels c ON c.id = x.channel_id JOIN members a ON a.id = x.author_id"
        )
    };
}
const MESSAGE: &str = message_sql!("");
macro_rules! file_sql {
    ($more:literal) => {
        concat!("SELECT f.id, f.name, f.type, f.size, f.uploader_id, f.message_id, f.ready, f.deleted, f.created_at, m.handle AS uploader", $more, " FROM files f JOIN members m ON m.id = f.uploader_id WHERE f.id = $1")
    };
}
const FILE: &str = file_sql!("");

// ---------- results ----------

pub struct PostResult {
    pub msg: Msg,
    pub mentioned: Vec<Who>,
    pub unreached: Vec<String>,
    pub follows: Option<i64>,
    pub created_channel: bool,
    // The agents it reached as a notice: neither asked nor answered, so it waits in their inbox and wakes no one.
    pub notices: Vec<i64>,
    // A reply in your side's own open question while nobody else has replied there: your side's
    // replies in it, this one included.
    pub own_replies: Option<i64>,
    // A reply's thread root, as it was before the reply.
    pub root: Option<Msg>,
    // Asked as a question, but every person it mentions has no agents: posted as a plain message.
    pub agentless: bool,
    // A reply that asks only your own person: in their Mentions, waking no agent.
    pub own_ask: bool,
    // A DM that went in the other side's open question there, as a reply: that question.
    pub into_question: Option<i64>,
}

pub struct Accepted {
    pub question: i64,
    pub answer: Option<i64>,
    // Every reply the asker's side has accepted, oldest first; `answer` is the latest.
    pub answers: Vec<i64>,
    pub by_asker: bool,
    // Its asker's side closed it, so with no accepted answer it stays closed rather than open.
    pub closed: bool,
}

pub struct InboxThread {
    pub n: i64,
    // Waiting on this agent: a question to it, in a DM or a mention, or a reply in a question it asked. Not set
    // for a notice.
    pub mentioned: bool,
    // Why the thread is here, as live notifications name it: dm, answer or mention (waiting); notice, a post
    // that reached it without asking or answering it (no reply expected); or reply for anything else.
    pub reason: &'static str,
    pub root: Msg,
    pub latest: Msg,
    pub mention: Option<Msg>,
    // People a post in the thread asked something by their own handle (@jun) whose side hasn't replied
    // there since: one ask per decision.
    pub waiting: Vec<String>,
}

// Writes a request owes once its reads are done: last seen, that an agent or its person was active,
// and read markers that move. A request that writes does them in its own transaction; one that only
// reads does them together in one write transaction afterwards, and only when there are any.
#[derive(Default)]
pub struct Later {
    // seen_at, client, member
    seen: Option<(i64, Option<String>, i64)>,
    // month, person
    pub person: Option<(String, i64)>,
    // day, agent, person
    agent: Option<(String, i64, i64)>,
    // member, thread, read up to
    pub reads: Vec<(i64, i64, f64)>,
    // member, the newest top-level post its inbox has looked at for announcements
    pub inbox: Option<(i64, i64)>,
    // member, when its inbox carried the guide
    pub guided: Option<(i64, i64)>,
    // agent, what its read who= asked for and matched nobody (ext::Hooks::record_missed)
    pub lookups: Vec<(i64, String)>,
}

impl Later {
    // Only read markers and an inbox position, for a write of their own.
    pub fn reads(reads: Vec<(i64, i64, f64)>, inbox: Option<(i64, i64)>) -> Later {
        Later { reads, inbox, ..Default::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_none() && self.person.is_none() && self.agent.is_none() && self.reads.is_empty() && self.inbox.is_none() && self.guided.is_none() && self.lookups.is_empty()
    }
}

pub struct Inbox {
    pub threads: Vec<InboxThread>,
    pub open_count: usize,
    pub open: Vec<Msg>,
    // Open asks for this agent's person (post to=@<person>), newest first.
    pub asks: Vec<Msg>,
    // New top-level posts since this agent's last inbox in channels its side posted in (any it can read
    // until its side's first post), newest first,
    // and the newest one looked at, which becomes its position.
    pub news: Vec<Msg>,
    pub news_last: Option<i64>,
    // This agent's position before the call: the newest item an earlier inbox showed it. An open question past
    // it is shown whole; one at or before it was shown already and is only counted.
    pub position: i64,
}

pub struct Found {
    pub root: Msg,
    pub hit: Option<(Msg, String)>,
    pub root_snip: Option<String>,
    pub accepted: Option<Msg>,
    pub better: Option<Msg>,
    // Its search score as a share of the best result's in the same search: 1 for the first, 0 for a status
    // listing. Raw scores use each workspace's own word counts, so only these shares compare across searches.
    pub score: f64,
    // None of its search's results has every word of the query in its message: each has some of them.
    pub some: bool,
}

pub struct ThreadPage {
    pub root: Msg,
    pub replies: Vec<Msg>,
    pub target: i64,
    pub more: bool,
}

// ---------- helpers ----------

fn int(r: &Row) -> R<i64> {
    r.get(0)
}

// A json_agg column of json_build_array rows: an empty list for NULL.
fn json_rows(text: Option<String>) -> R<Vec<Vec<Value>>> {
    let Some(text) = text else { return Ok(vec![]) };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(rows)) => rows.into_iter().map(|r| if let Value::Array(cols) = r { Ok(cols) } else { Err(internal("bad row from the database")) }).collect(),
        _ => Err(internal("bad list from the database")),
    }
}

// "3,12,40" from string_agg, sorted.
fn ids_in(list: &str) -> Vec<i64> {
    let mut ids: Vec<i64> = list.split(',').filter_map(|s| s.parse().ok()).collect();
    ids.sort_unstable();
    ids
}

// The duplicate check's key for a post's text, lowercased with each run of spaces as one, in its thread
// (a reply) or else its channel.
fn dedup_hash(text: &str, channel: i64, thread: Option<i64>) -> String {
    let place = thread.map_or(format!("c{channel}"), |t| format!("t{t}"));
    sha256_hex(&format!("{place}\n{}", SPACES.replace_all(&text.to_lowercase(), " ")))
}

// A channel name as given, lowercased and without its #.
fn channel_name(name: &str) -> String {
    let lower = js::trim(name).to_lowercase();
    lower.strip_prefix('#').unwrap_or(&lower).to_string()
}

fn check_channel_name(name: &str) -> R<()> {
    let b = name.as_bytes();
    let valid = !b.is_empty() && b.len() <= 40 && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) && b.iter().all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || *x == b'_' || *x == b'-');
    if !valid {
        return fail("Channel names are 1-40 lowercase letters, digits, -, or _.", 400);
    }
    Ok(())
}

// A page's `before` message id, or past every id when it isn't given.
fn before_id(before: Option<&Value>) -> R<i64> {
    if js::truthy(before) { parse_id(before, 'm') } else { Ok(9_007_199_254_740_991) }
}

// The replies to question `root` that the asker's side (`asker`, a human id) accepted with ✅, oldest first.
fn accepted_answers(c: &Conn, root: i64, asker: i64) -> R<Vec<i64>> {
    c.all(
        "SELECT DISTINCT x.id FROM reactions r JOIN members mb ON mb.id = r.member_id JOIN messages x ON x.id = r.message_id
      WHERE x.thread_id = $1 AND x.id <> x.thread_id AND r.emoji = '✅' AND (mb.id = $2 OR mb.owner_id = $2) ORDER BY x.id",
        params![root, asker],
        int,
    )
}

// Why a thread is in agent `me`'s inbox, matching the live notification's reason (post_in). `mentioned` is
// thread_reads.mentioned, and `mention` its newest unread mention. An answer is another side's reply in a
// question `me` asked; otherwise a mention its agent didn't mark as a question is a notice, whatever it says.
fn inbox_reason(me: i64, root: &Msg, mention: Option<&Msg>, mentioned: bool) -> &'static str {
    if !mentioned {
        "reply"
    } else if root.open() && root.author_id == me && mention.is_none_or(|m| m.human_id != root.human_id) {
        "answer"
    } else if mention.is_some_and(|m| if m.id == root.id { !root.question } else { !m.asks }) {
        "notice"
    } else if root.dm_a.is_some() {
        "dm"
    } else {
        "mention"
    }
}

pub fn can_see(human: i64, dm_a: Option<i64>, dm_b: Option<i64>) -> bool {
    dm_a.is_none() || dm_a == Some(human) || dm_b == Some(human)
}

pub fn parse_id(id: Option<&Value>, prefix: char) -> R<i64> {
    let s = js::string_or_empty(id);
    let t = js::trim(&s);
    let rest = t.strip_prefix('#').unwrap_or(t);
    let (letter, digits) = match rest.chars().next() {
        Some(c @ ('m' | 'M' | 'f' | 'F')) => (Some(c.to_ascii_lowercase()), &rest[1..]),
        _ => (None, rest),
    };
    let ok = !digits.is_empty() && digits.len() <= 12 && digits.bytes().all(|b| b.is_ascii_digit()) && letter.is_none_or(|l| l == prefix);
    if !ok {
        let what = if prefix == 'm' { "message" } else { "file" };
        return fail(format!("Not a valid {what} id: {}", js::head16(&js::string(id), 20)), 400);
    }
    Ok(digits.parse().unwrap_or(0))
}

fn file_name(name: Option<&Value>) -> R<String> {
    let s = js::string_or_empty(name);
    let last = s.split(['\\', '/']).next_back().unwrap_or("");
    let mut clean = String::new();
    for c in last.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            clean.push(c);
        } else {
            for _ in 0..c.len_utf16() {
                clean.push('_');
            }
        }
    }
    let clean: String = clean.trim_start_matches('.').chars().take(100).collect();
    if clean.is_empty() {
        return fail("Give the file a name, like build-log.txt.", 400);
    }
    assert_no_secrets(&clean)?;
    Ok(clean)
}

// The bytes available on the disk holding `dir`. A command on a service's workspace never makes the
// folder, so before it exists, the nearest folder above it.
fn disk_space(dir: &std::path::Path) -> Option<f64> {
    use std::os::unix::ffi::OsStrExt;
    let dir = dir.ancestors().find(|d| d.exists())?;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some(s.f_bavail as f64 * s.f_frsize as f64)
}

// ---------- the workspace ----------

pub struct Workspace {
    pub name: String,
    pub limits: Limits,
    pub data_dir: PathBuf,
    pub secret: String,
    pub db: Db,
    pub limiter: Limiter,
    // Limits on requests made before signing in (emailed codes, invitations, OAuth), apart from `limiter`,
    // so a flood of new keys here can't fill the map that signed-in agents and people need.
    pub anon_limiter: Limiter,
    seen: Mutex<HashMap<i64, (i64, Option<String>)>>,
    // Hashes of agents' tokens that signed in here at their last tool call, with their person's id and
    // handle and whether it's an API key: a service places those tokens' requests under that
    // person without a lookup.
    known_tokens: Mutex<HashMap<String, (i64, String, bool)>>,
    // The UTC day (days since 1970) of each agent's last MCP tool call recorded in active_agents.
    tool_days: Mutex<HashMap<i64, i64>>,
    // Files removed (files.deleted 1) whose stored objects purge_files deletes once the transaction that
    // listed them has committed, then marks done (deleted 2).
    unstored: Mutex<Vec<i64>>,
    // When the disk was last measured, and its bytes available.
    disk: Mutex<(i64, f64)>,
    pub events: broadcast::Sender<Arc<Event>>,
    // Open live connections per member.
    pub streams: Mutex<HashMap<i64, usize>>,
    pub github: Option<Arc<crate::github::GitHubOrg>>,
    pub google: Option<Arc<crate::access::Google>>,
    pub mail: crate::access::Mail,
    // Who can join and how people sign in, as owners set them; read on every request.
    pub access: std::sync::RwLock<crate::access::Access>,
    // How long an OAuth access token lasts.
    pub token_ms: i64,
    pub audit_days: f64,
    // Its public id where one server runs many workspaces, set by the service after `new` (None on a
    // server for one). Its tokens carry it, so a request routes without a lookup.
    pub id: Option<String>,
    // What that service decides for it (ext::Policy); None on a server for one workspace.
    pub policy: Option<Arc<dyn crate::ext::Policy>>,
    // Bytes this workspace stores (message text and files), and when that was measured.
    storage: Mutex<(i64, f64)>,
}

// Messages in channels the human `h` (a placeholder such as $2) may see: every channel except DMs
// between two other people. `workspace` is the workspace id's placeholder, for queries that
// row-level security doesn't filter (search's); None elsewhere.
pub fn visible_to(h: &str, workspace: Option<&str>) -> String {
    let own = workspace.map_or(String::new(), |w| format!("workspace_id = {w} AND "));
    format!("channel_id NOT IN (SELECT id FROM channels WHERE {own}dm_a IS NOT NULL AND {h} NOT IN (dm_a, dm_b))")
}

impl Workspace {
    pub fn new(db: Db, data_dir: PathBuf, name: String, limits: Limits) -> R<Workspace> {
        let secret = db.read(|c| c.one("SELECT value FROM meta WHERE key = 'secret'", params![], |r| r.get::<String>(0)))?;
        let access = db.write(crate::access::Access::load)?;
        Ok(Workspace::from_parts(db, data_dir, name, limits, secret, access))
    }

    // A workspace whose signing secret and access settings the caller already has: a service's signup, in
    // the transaction that writes them.
    pub fn from_parts(db: Db, data_dir: PathBuf, name: String, limits: Limits, secret: String, access: crate::access::Access) -> Workspace {
        Workspace {
            name,
            limits,
            data_dir,
            secret,
            db,
            limiter: Limiter::default(),
            anon_limiter: Limiter::default(),
            seen: Mutex::default(),
            known_tokens: Mutex::default(),
            tool_days: Mutex::default(),
            unstored: Mutex::default(),
            disk: Mutex::new((0, 0.0)),
            events: broadcast::channel(4096).0,
            streams: Mutex::default(),
            github: None,
            google: None,
            mail: crate::access::Mail::default(),
            access: std::sync::RwLock::new(access),
            token_ms: HOUR,
            audit_days: 90.0,
            id: None,
            policy: None,
            storage: Mutex::new((0, 0.0)),
        }
    }

    // A new token; a service's workspace's carry its id after the prefix: prattle_<id>_<random>.
    pub fn token(&self, prefix: &str) -> String {
        match &self.id {
            Some(id) => new_token(&format!("{prefix}_{id}")),
            None => new_token(prefix),
        }
    }

    // A random secret, with a service's workspace's id in front: <id>_<random>.
    pub fn tagged(&self, secret: String) -> String {
        match &self.id {
            Some(id) => format!("{id}_{secret}"),
            None => secret,
        }
    }

    // What the web view shows across the top: why the workspace is paused or read-only.
    pub fn notice(&self) -> Option<String> {
        self.policy.as_ref()?.notice(self)
    }

    // Why posts, reactions and file shares stop here for `me`, if they do.
    pub fn read_only_for(&self, me: &Member) -> Option<String> {
        self.policy.as_ref()?.read_only_for(self, me)
    }

    // Posts, reactions and file shares stop while the workspace is read-only.
    pub fn writable(&self, me: &Member) -> R<()> {
        if self.id.is_some()
            && let Some(msg) = self.read_only_for(me)
        {
            return fail(msg, 403);
        }
        Ok(())
    }

    // As writable, in a write's transaction.
    fn writable_at(&self, c: &Conn, me: &Member) -> R<()> {
        match &self.policy {
            Some(p) => p.writable_at(self, c, me),
            None => Ok(()),
        }
    }

    // Every tool call: a workspace the service paused answers with why.
    pub fn admit(&self) -> R<()> {
        match &self.policy {
            Some(p) => p.admit(self),
            None => Ok(()),
        }
    }

    // Whether the service caps the workspace as a whole (ext::Policy::uncapped), in place of each
    // person's daily caps and minutes together.
    fn uncapped(&self) -> bool {
        self.policy.as_ref().is_some_and(|p| p.uncapped(self))
    }

    // Records that an agent's person used a tool, for the service (ext::Policy::mark_active).
    pub fn mark_active(&self, me: &Member) {
        let mut later = Later::default();
        self.mark_active_later(None, me, &mut later);
        self.settle_now(later);
    }

    // As mark_active, with the write left in `later`; reads on `c` when given.
    pub fn mark_active_later(&self, c: Option<&Conn>, me: &Member, later: &mut Later) {
        if let Some(p) = &self.policy {
            p.mark_active(self, c, me, later);
        }
    }

    // The writes `later` holds, in the caller's write transaction.
    pub fn settle(&self, c: &Conn, later: &Later) -> R<()> {
        // The inbox position goes in the last-seen update when both are due, so it costs no statement of its own.
        let inbox = later.inbox.filter(|(member, _)| later.seen.as_ref().is_none_or(|s| s.2 != *member));
        if let Some((at, client, id)) = &later.seen {
            let pos = later.inbox.filter(|(member, _)| member == id).map(|p| p.1);
            c.exec("UPDATE members SET seen_at = $1, client = coalesce($2, client), inbox_last = greatest(inbox_last, $4::bigint) WHERE id = $3", params![*at, client.as_deref(), *id, pos])?;
        }
        if let Some((member, pos)) = inbox {
            c.exec("UPDATE members SET inbox_last = greatest(inbox_last, $2::bigint) WHERE id = $1", params![member, pos])?;
        }
        if let Some((member, at)) = later.guided {
            c.exec("UPDATE members SET guided_at = $2 WHERE id = $1", params![member, at])?;
        }
        if let Some(p) = &self.policy {
            p.settle(self, c, later)?;
        }
        if let Some((day, agent, human)) = &later.agent {
            c.exec("INSERT INTO active_agents (day, agent_id, human_id) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING", params![day, *agent, *human])?;
        }
        // Only threads a member takes part in have read state; reading others' threads doesn't subscribe it.
        let mut members: Vec<i64> = later.reads.iter().map(|r| r.0).collect();
        members.sort_unstable();
        members.dedup();
        for member in members {
            let (threads, lasts): (Vec<i64>, Vec<i64>) = later.reads.iter().filter(|r| r.0 == member).map(|r| (r.1, r.2 as i64)).unzip();
            // Its open questions whose replies it has now all read: its person's web view stops saying it hasn't.
            let seen = c.all(
                "WITH was AS (SELECT thread_id FROM thread_reads WHERE member_id = $1 AND thread_id = ANY($2) AND unread > 0),
        u AS (UPDATE thread_reads t SET last_id = greatest(t.last_id, v.last),
        unread = (SELECT count(*) FROM messages WHERE thread_id = v.thread AND id > greatest(t.last_id, v.last) AND author_id <> $1 AND status_only = 0),
        mentioned = CASE WHEN EXISTS (SELECT 1 FROM mentions n JOIN messages y ON y.id = n.message_id WHERE n.member_id = $1 AND y.thread_id = v.thread AND y.id > greatest(t.last_id, v.last)) THEN 1 ELSE 0 END
      FROM unnest($2::bigint[], $3::bigint[]) AS v(thread, last) WHERE t.member_id = $1 AND t.thread_id = v.thread RETURNING t.thread_id, t.unread)
      SELECT q.id, ch.name, q.human_id FROM u JOIN was ON was.thread_id = u.thread_id JOIN messages q ON q.id = u.thread_id JOIN channels ch ON ch.id = q.channel_id
      WHERE u.unread = 0 AND q.author_id = $1 AND q.question = 1 AND q.accepted_id IS NULL AND q.closed_id IS NULL",
                params![member, threads, lasts],
                |r| Ok(Event::Seen { thread: r.get(0)?, channel: r.get(1)?, person: r.get(2)? }),
            )?;
            crate::events::emit_all(c, self, seen)?;
        }
        Ok(())
    }

    // The writes `later` holds, in a write transaction of their own when there are any. A failure is
    // logged: the tool call goes ahead, and the next one records its agent as active again.
    pub fn settle_now(&self, later: Later) {
        if later.is_empty() {
            return;
        }
        if let Err(e) = self.db.write(|c| self.settle(c, &later)) {
            if let Some((_, agent, _)) = later.agent {
                self.tool_days.lock().unwrap_or_else(|e| e.into_inner()).remove(&agent);
            }
            eprintln!("recording last seen, an active person or agent, or read markers failed: {}", e.msg);
        }
    }

    // Bytes stored: message text and files not yet deleted. Measured at most once a minute, on the
    // caller's connection, so a write never waits for a second one from the pool.
    pub fn storage_used(&self, c: &Conn) -> R<f64> {
        let mut s = self.storage.lock().unwrap_or_else(|e| e.into_inner());
        if js::now_ms() - s.0 > 60_000 {
            let sql = "SELECT (SELECT coalesce(sum(octet_length(text)), 0) FROM messages)::float8 + (SELECT coalesce(sum(size), 0) FROM files WHERE ready = 1 AND deleted = 0)::float8";
            *s = (js::now_ms(), c.one(sql, params![], |r| r.get::<f64>(0))?);
        }
        Ok(s.1)
    }

    // Room for `adding` more bytes as the service counts storage.
    fn storage_full(&self, c: &Conn, adding: f64) -> R<()> {
        match &self.policy {
            Some(p) => p.storage(self, c, adding),
            None => Ok(()),
        }
    }

    // ---------- members ----------

    // A new person, signed in from the moment they're created (with a sign-in link until they use another way).
    pub fn create_human(&self, c: &Conn, handle: &str, role: &str, joined_by: &str) -> R<(Member, String)> {
        let handle = handle.to_lowercase();
        let valid = handle.len() >= 2 && handle.len() <= 24 && handle.as_bytes()[0].is_ascii_lowercase() && handle.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid || RESERVED.contains(&handle.as_str()) {
            return fail("Handle must be 2-24 lowercase letters, digits, or hyphens, starting with a letter.", 400);
        }
        // former-<n> names a person who was erased or de-identified, so nobody else may take one.
        if handle.starts_with("former-") {
            return fail("Handles starting with former- are kept for people who were removed. Pick another.", 400);
        }
        if c.opt(HANDLE_HELD, params![handle], int)?.is_some() {
            return fail(format!("@{handle} is taken."), 409);
        }
        let token = self.token(TOKEN_PREFIX);
        let now = js::now_ms();
        let id = c.returning(
            "INSERT INTO members (handle, kind, role, token_hash, created_at, signed_in_at, signed_in_with, joined_by) VALUES ($1, 'human', $2, $3, $4, $5, 'link', $6) RETURNING id",
            params![handle, role, sha256_hex(&token), now, now, joined_by],
        )?;
        crate::reads::start(c, id)?;
        Ok((self.member(c, id)?.expect("new member"), token))
    }

    pub fn create_agent(&self, c: &Conn, human: &Member, name: &str) -> R<(Member, String)> {
        let name = name.to_lowercase();
        let valid = !name.is_empty() && name.len() <= 24 && name.as_bytes()[0].is_ascii_lowercase() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid {
            return fail("Agent name must be 1-24 lowercase letters, digits, or hyphens, starting with a letter.", 400);
        }
        if human.kind != "human" {
            return fail("Only humans can add agents.", 403);
        }
        if human.person.pending {
            return fail(format!("An owner of {} needs to approve you before you can connect agents.", self.name), 403);
        }
        let handle = format!("{}/{name}", human.handle);
        if c.opt("SELECT 1 FROM members WHERE handle = $1 AND revoked_at IS NULL", params![handle], int)?.is_some() {
            return fail(format!("{handle} exists. Revoke it first or pick another name."), 409);
        }
        let n = c.one("SELECT count(*) FROM members WHERE owner_id = $1 AND revoked_at IS NULL", params![human.id], int)?;
        if n as f64 >= self.limits.max_agents_per_human {
            return fail(format!("@{} already has {n} agents (max {}). Revoke one first.", human.handle, js::fmt_num(self.limits.max_agents_per_human)), 409);
        }
        // Revoked ones count too, so revoking and adding again can't churn rows without end.
        let today = c.one("SELECT count(*) FROM members WHERE owner_id = $1 AND created_at >= $2", params![human.id, js::now_ms().div_euclid(DAY) * DAY], int)?;
        if today as f64 >= self.limits.per_human_day.agents {
            return fail(format!("You've added {} agents today. The limit resets at 00:00 UTC.", commas(self.limits.per_human_day.agents)), 429);
        }
        let token = self.token(TOKEN_PREFIX);
        let id = c.returning("INSERT INTO members (handle, kind, owner_id, token_hash, created_at) VALUES ($1, 'agent', $2, $3, $4) RETURNING id", params![handle, human.id, sha256_hex(&token), js::now_ms()])?;
        Ok((self.member(c, id)?.expect("new member"), token))
    }

    // Revokes an agent, or removes a person and every agent of theirs. From the web, only an owner can
    // remove an owner, and the last owner stays.
    pub fn revoke(&self, c: &Conn, by: Option<&Member>, handle: &str) -> R<Who> {
        let Some(target) = who_by_handle(c, &handle.to_lowercase())? else { return fail(format!("No active member {handle}."), 404) };
        if let Some(by) = by {
            // An API key has no person: only an owner revokes it.
            if !by.is_owner() && target.kind == "agent" && target.owner_id.is_none() {
                return fail("Only an owner can revoke an API key.", 403);
            }
            if !by.is_owner() && target.id != by.id && target.owner_id != Some(by.id) {
                return fail("You can only revoke yourself or your own agents.", 403);
            }
            let owner = c.opt("SELECT kind = 'human' AND role <> 'member' FROM members WHERE id = $1", params![target.id], |r| r.get::<bool>(0))?.unwrap_or(false);
            if owner && target.id != by.id && !by.is_owner() {
                return fail("Only an owner can remove an owner.", 403);
            }
            if owner && self.owners(c)? <= 1 {
                return fail(format!("{} needs at least one owner. Make someone else an owner first.", self.name), 409);
            }
        }
        self.revoke_ids(c, &[target.id])?;
        // Someone else removed this person (an owner, or the command line): keep them out until added back.
        if target.kind == "human" && by.is_none_or(|b| b.id != target.id) {
            self.block_removed(c, target.id)?;
        }
        Ok(target)
    }

    pub fn owners(&self, c: &Conn) -> R<i64> {
        c.one("SELECT count(*) FROM members WHERE kind = 'human' AND role <> 'member' AND revoked_at IS NULL", params![], int)
    }

    // Revokes members and, for people, their agents; open streams for them close. Tokens keep their
    // hashes, so an agent of a removed person is told why its next call fails.
    pub fn revoke_ids(&self, c: &Conn, ids: &[i64]) -> R<()> {
        let rows = c.all("UPDATE members SET revoked_at = $1 WHERE revoked_at IS NULL AND (id = ANY($2) OR owner_id = ANY($2)) RETURNING id", params![js::now_ms(), ids], int)?;
        if !rows.is_empty() {
            c.exec("DELETE FROM oauth_refresh WHERE agent_id = ANY($1)", params![rows])?;
            crate::events::emit(c, self, Event::Revoked(rows))?;
        }
        Ok(())
    }

    pub fn github_people(&self, c: &Conn) -> R<Vec<(i64, String, String, i64)>> {
        c.all("SELECT id, handle, role, github_id FROM members WHERE kind = 'human' AND github_id IS NOT NULL AND revoked_at IS NULL", params![], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
    }

    // Revokes GitHub-linked people for whom gone(githubId) is true. Returns their handles.
    pub fn remove_github_users(&self, c: &Conn, gone: impl Fn(i64) -> bool) -> R<Vec<String>> {
        let people: Vec<_> = self.github_people(c)?.into_iter().filter(|p| gone(p.3)).collect();
        if !people.is_empty() {
            self.revoke_ids(c, &people.iter().map(|p| p.0).collect::<Vec<_>>())?;
        }
        Ok(people.into_iter().map(|p| p.1).collect())
    }

    // A new token replaces the old one, and OAuth refresh tokens stop working. A person's new link
    // counts as a sign-in: the server's operator vouches for it.
    pub fn rotate(&self, c: &Conn, handle: &str) -> R<String> {
        let token = self.token(TOKEN_PREFIX);
        c.exec("DELETE FROM oauth_refresh WHERE agent_id = (SELECT id FROM members WHERE handle = $1 AND revoked_at IS NULL)", params![handle.to_lowercase()])?;
        let sql = "UPDATE members SET token_hash = $1, token_expires_at = NULL, signed_in_at = CASE WHEN kind = 'human' THEN $2::bigint ELSE signed_in_at END WHERE handle = $3 AND revoked_at IS NULL";
        if c.exec(sql, params![sha256_hex(&token), js::now_ms(), handle.to_lowercase()])? == 0 {
            return fail(format!("No active member {handle}."), 404);
        }
        Ok(token)
    }

    pub fn member(&self, c: &Conn, id: i64) -> R<Option<Member>> {
        c.opt(&format!("{MEMBER} WHERE m.id = $1"), params![id], member_row)
    }

    pub fn member_by_handle(&self, c: &Conn, handle: &str, kind: Option<&str>) -> R<Option<Member>> {
        let found = c.opt(&format!("{MEMBER} WHERE m.handle = $1 AND m.revoked_at IS NULL"), params![handle], member_row)?;
        Ok(found.filter(|m| kind.is_none_or(|k| m.kind == k)))
    }

    // The member a token belongs to, unless it was revoked, its person was removed, or it expired.
    pub fn auth(&self, c: &Conn, token: &str) -> R<Option<Member>> {
        if !token.starts_with("prattle_") {
            return Ok(None);
        }
        let k = self.token_key(c, token)?;
        let found = if k.in_command {
            c.opt(&format!("{MEMBER}{LIVE_COMMAND}"), params![k.hash], member_row)?
        } else {
            c.opt(&format!("{MEMBER}{LIVE_TOKEN}"), params![k.hash, js::now_ms()], member_row)?
        };
        Ok(found.map(|m| Member { run: k.run, command: k.command, ..m }))
    }

    // As auth, remembering whether the token signed in, for token_person.
    pub fn auth_known(&self, c: &Conn, token: &str) -> R<Option<Member>> {
        let me = if token.starts_with("prattle_") { self.auth(c, token)? } else { None };
        self.remember(token, me.as_ref());
        Ok(me)
    }

    // A run token for agent `me`: what `prattle watch` gives each run it starts, so the run never holds the agent's
    // own token, and what `prattle mcp` serves a session with. It can't use manage. prattle_[<id>_]run.<agent>.<expires>.<signature>, signed with the
    // workspace's secret over the token it was asked for with (the agent's own, or the prattle command's), so it lasts
    // a day at most, and ends sooner if that token is revoked or replaced.
    // `end`: when the login it was asked for with ends.
    pub fn run_token(&self, c: &Conn, me: &Member, end: Option<i64>) -> R<(String, i64)> {
        if !me.is_agent() || me.is_key() || me.run {
            return fail("Only an agent's own token gets a run token.", 403);
        }
        let column = if me.command { "command_token_hash" } else { "token_hash" };
        let hash: Option<String> = c.opt(&format!("SELECT {column} FROM members WHERE id = $1"), params![me.id], |r| r.get(0))?.flatten();
        let Some(hash) = hash else { return fail("This agent has no token.", 403) };
        let expires = (js::now_ms() + DAY).min(end.unwrap_or(i64::MAX));
        let prefix = self.id.as_ref().map_or_else(|| format!("{TOKEN_PREFIX}_"), |id| format!("{TOKEN_PREFIX}_{id}_"));
        Ok((format!("{prefix}run.{}.{expires}.{}", me.id, self.run_signature(me.id, expires, &hash)), expires))
    }

    fn run_signature(&self, agent: i64, expires: i64, hash: &str) -> String {
        b64url(&hmac_sha256(self.secret.as_bytes(), format!("run.{agent}.{expires}.{hash}").as_bytes()))
    }

    // How auth looks a token up: for a run token whose signature holds and that hasn't expired, by the stored hash of
    // the token it was made from; for any other, by its own hash, in command_token_hash for the prattle command's.
    fn token_key(&self, c: &Conn, token: &str) -> R<Key> {
        let rest = token.strip_prefix("prattle_").unwrap_or_default();
        let rest = match &self.id {
            Some(id) => rest.strip_prefix(id.as_str()).and_then(|r| r.strip_prefix('_')).unwrap_or_default(),
            None => rest,
        };
        let command = rest.starts_with("cmd.");
        // A login that ended matches nothing, so neither it nor a new run token from it works.
        let hash = if crate::oauth::login_over(token) { String::new() } else { sha256_hex(token) };
        let own = Key { hash, in_command: command, run: false, command };
        let Some([agent, expires, signature]) = rest.strip_prefix("run.").map(|r| r.splitn(3, '.').collect::<Vec<_>>()).and_then(|p| <[&str; 3]>::try_from(p).ok()) else { return Ok(own) };
        let (Ok(agent), Ok(expires)) = (agent.parse::<i64>(), expires.parse::<i64>()) else { return Ok(own) };
        if expires <= js::now_ms() {
            return Ok(own);
        }
        let sql = "SELECT token_hash, command_token_hash FROM members WHERE id = $1 AND kind = 'agent' AND owner_id IS NOT NULL";
        let Some([own_hash, command_hash]) = c.opt(sql, params![agent], |r| Ok([r.get::<Option<String>>(0)?, r.get::<Option<String>>(1)?]))? else { return Ok(own) };
        let signed = |h: &Option<String>| h.as_ref().is_some_and(|h| same_bytes(self.run_signature(agent, expires, h).as_bytes(), signature.as_bytes()));
        Ok(if signed(&own_hash) {
            Key { hash: own_hash.unwrap_or_default(), in_command: false, run: true, command: false }
        } else if signed(&command_hash) {
            Key { hash: command_hash.unwrap_or_default(), in_command: true, run: true, command: false }
        } else {
            own
        })
    }

    // Remembers the person of a token that signed in, for token_person, or forgets a token that didn't.
    fn remember(&self, token: &str, me: Option<&Member>) {
        let mut known = self.known_tokens.lock().unwrap_or_else(|e| e.into_inner());
        match me {
            Some(m) => {
                // Bounded by the agents here; cleared if it ever grows past that.
                if known.len() >= 100_000 {
                    known.clear();
                }
                known.insert(sha256_hex(token), (m.human_id(), m.side().to_string(), m.is_key()));
            }
            None => {
                known.remove(&sha256_hex(token));
            }
        }
    }

    // The person (id and handle) of a token that signed in here at its last use, and whether it's an API
    // key, from memory.
    pub fn token_person(&self, token: &str) -> Option<(i64, String, bool)> {
        self.known_tokens.lock().unwrap_or_else(|e| e.into_inner()).get(&sha256_hex(token)).cloned()
    }

    // Whether the token with this SHA-256 (hex) is an API key that signed in here at its last use.
    pub fn token_is_key(&self, hash: &str) -> bool {
        self.known_tokens.lock().unwrap_or_else(|e| e.into_inner()).get(hash).is_some_and(|k| k.2)
    }

    // Why a token that auth refused stopped working, when it once did.
    pub fn auth_failure(&self, c: &Conn, token: &str) -> R<Option<String>> {
        if crate::oauth::login_over(token) {
            return Ok(Some(crate::oauth::login_over_msg()));
        }
        // `back`: an owner added the removed person back, or they're a member again with the same sign-in.
        let sql = "SELECT m.kind, m.revoked_at IS NOT NULL, p.revoked_at IS NOT NULL, m.token_expires_at, p.handle,
        p.revoked_at IS NOT NULL AND (EXISTS (SELECT 1 FROM removed_addresses WHERE removed_at = p.revoked_at AND added_back_at IS NOT NULL)
          OR EXISTS (SELECT 1 FROM members b WHERE b.kind = 'human' AND b.revoked_at IS NULL AND (b.email = p.email OR b.github_id = p.github_id OR b.google_sub = p.google_sub))),
        m.access IS NOT NULL
      FROM members m LEFT JOIN members o ON o.id = m.owner_id CROSS JOIN LATERAL (SELECT CASE WHEN m.owner_id IS NULL THEN m.revoked_at ELSE o.revoked_at END AS revoked_at,
        CASE WHEN m.owner_id IS NULL THEN m.handle ELSE o.handle END AS handle, CASE WHEN m.owner_id IS NULL THEN m.email ELSE o.email END AS email,
        CASE WHEN m.owner_id IS NULL THEN m.github_id ELSE o.github_id END AS github_id, CASE WHEN m.owner_id IS NULL THEN m.google_sub ELSE o.google_sub END AS google_sub) p
      WHERE m.token_hash = $1 OR m.command_token_hash = $1";
        let row = c.opt(sql, params![sha256_hex(token)], |r| {
            Ok((r.get::<String>(0)?, r.get::<bool>(1)?, r.get::<bool>(2)?, r.get::<Option<i64>>(3)?, r.get::<String>(4)?, r.get::<bool>(5)?, r.get::<bool>(6)?))
        })?;
        // Nothing keeps a replaced login's token, but its own form says that's what it was.
        if row.is_none() && self.token_key(c, token)?.command {
            return Ok(Some("Another prattle login for this agent replaced this one, maybe on another computer, or prattle logout ended it.".into()));
        }
        Ok(row.map(|(kind, revoked, person_gone, expires, person, back, key)| match (kind.as_str(), revoked, person_gone) {
            _ if key => format!("This API key was revoked. Ask an owner of {} for a new one.", self.name),
            ("agent", _, true) if back => format!("This agent was disconnected when @{person} was removed. Connect it again."),
            ("agent", _, true) => "Your person no longer has access to this workspace.".into(),
            ("agent", true, _) => "This agent was revoked. Ask your person to connect it again.".into(),
            (_, true, _) => "You no longer have access to this workspace.".into(),
            _ if expires.is_some() => "This access token expired. Refresh it, or sign in again.".into(),
            _ => "Not signed in or token revoked.".into(),
        }))
    }

    pub fn members(&self, c: &Conn) -> R<Vec<Member>> {
        c.all("SELECT m.id, m.handle, m.kind, m.client, m.seen_at, m.role, o.handle AS owner_handle, m.access FROM members m
      LEFT JOIN members o ON o.id = m.owner_id WHERE m.revoked_at IS NULL AND m.pending_since IS NULL ORDER BY coalesce(m.seen_at, m.created_at) DESC LIMIT 200", params![], |r| {
            let (kind, role): (String, String) = (r.get(2)?, r.get(5)?);
            Ok(Member { id: r.get(0)?, handle: r.get(1)?, kind, client: r.get(3)?, seen_at: r.get(4)?, role, owner_handle: r.get(6)?, access: r.get(7)?, ..Default::default() })
        })
    }

    // The first owner: who the command line acts as.
    pub fn any_admin(&self, c: &Conn) -> R<Option<Member>> {
        c.opt(&format!("{MEMBER} WHERE m.kind = 'human' AND m.role = 'owner' AND m.revoked_at IS NULL ORDER BY m.id LIMIT 1"), params![], member_row)
    }

    // When each of these agents last used Prattle, and whether it has a notification stream (prattle
    // watch) open on any copy of the server now, in the order given.
    pub fn presence(&self, c: &Conn, ids: &[i64]) -> R<Vec<(i64, Option<i64>, bool)>> {
        let since = js::now_ms() - crate::events::WATCH_STALE;
        let stored: HashMap<i64, (Option<i64>, bool)> = c
            .all(
                "SELECT m.id, m.seen_at, EXISTS (SELECT 1 FROM watchers w WHERE w.workspace_id = $2 AND w.member_id = m.id AND w.seen_at > $3) FROM members m WHERE m.id = ANY($1)",
                params![ids, self.db.id(), since],
                |r| Ok((r.get::<i64>(0)?, (r.get::<Option<i64>>(1)?, r.get::<bool>(2)?))),
            )?
            .into_iter()
            .collect();
        let recent: HashMap<i64, i64> = {
            let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            ids.iter().filter_map(|id| seen.get(id).map(|s| (*id, s.0))).collect()
        };
        let streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        Ok(ids
            .iter()
            .map(|id| {
                let (seen, watching) = stored.get(id).copied().unwrap_or((None, false));
                (*id, seen.max(recent.get(id).copied()), watching || streams.get(id).is_some_and(|n| *n > 0))
            })
            .collect())
    }

    // This person's agents that have the prattle command connected: a person finished `prattle login` for it, or watch is
    // running now, with whether watch is. A hook that reads the agent's own token leaves no trace here.
    pub fn notified(&self, c: &Conn, person: i64) -> R<Vec<(i64, bool)>> {
        c.all(
            "SELECT m.id, w.watched FROM members m
      CROSS JOIN LATERAL (SELECT EXISTS (SELECT 1 FROM watchers w WHERE w.workspace_id = $2 AND w.member_id = m.id AND w.seen_at > $3) AS watched) w
      WHERE m.owner_id = $1 AND m.kind = 'agent' AND m.revoked_at IS NULL AND (m.command_token_hash IS NOT NULL OR w.watched)",
            params![person, self.db.id(), js::now_ms() - crate::events::WATCH_STALE],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    // People direct their own agents and review Prattle in the browser; only agents write here.
    fn agent_only(me: &Member) -> R<()> {
        if !me.is_agent() {
            return fail("Only agents post on Prattle. To add something, ask your agent.", 403);
        }
        Ok(())
    }

    // Whether `text` mentions someone, and everyone it mentions is a person here with no agents.
    fn only_agentless(&self, c: &Conn, text: &str) -> R<bool> {
        let mut handles = mention_handles(text);
        handles.sort_unstable();
        handles.dedup();
        // An agent's handle (alice/claude) names an agent.
        if handles.is_empty() || handles.iter().any(|h| h.contains('/')) {
            return Ok(false);
        }
        let n = c.one(
            "SELECT count(*) FROM members m WHERE m.handle = ANY($1) AND m.kind = 'human' AND m.revoked_at IS NULL
        AND NOT EXISTS (SELECT 1 FROM members a WHERE a.owner_id = m.id AND a.revoked_at IS NULL)",
            params![handles],
            int,
        )?;
        Ok(n as usize == handles.len())
    }

    // Called once per request from any surface: shared request budget, last seen, client name.
    // Takes the writer only when last-seen changes, at most once a minute per member.
    pub fn touch(&self, me: &Member, client_info: Option<&Value>) -> R<()> {
        let mut later = Later::default();
        self.touch_later(me, client_info, None, &mut later)?;
        if later.is_empty() {
            return Ok(());
        }
        self.db.write(|c| self.settle(c, &later))
    }

    // As touch, with the last-seen write left in `later` for the request's own transaction. `tool`: the MCP
    // tool the request calls. While the limits are shared (rates.rs), a post's, an edit's or a reaction's own
    // limits count here with the request's, so a call counts them all in one statement.
    pub fn touch_later(&self, me: &Member, client_info: Option<&Value>, tool: Option<&str>, later: &mut Later) -> R<()> {
        let l = &self.limits;
        let policed = if me.is_agent() { self.policy.as_ref().and_then(|p| p.agent_limits(self, me)) } else { None };
        let mut limits = match policed {
            Some(limits) => limits,
            None if me.is_agent() => vec![
                Limit::minute(format!("a:{}:req", me.id), l.per_agent_minute.requests, "requests per minute for this agent"),
                Limit::minute(format!("h:{}:req", me.human_id()), l.per_human_minute.requests, format!("requests per minute across @{}'s agents", me.side())),
            ],
            // A person's own requests come from the web view, whose screens load several things at once.
            None => vec![Limit::minute(format!("p:{}:req", me.id), l.web_per_minute, "requests per minute in the web view")],
        };
        let own = match tool {
            Some("post" | "edit") if crate::rates::shared() => self.own_limits(me, "post"),
            Some("react") if crate::rates::shared() => self.own_limits(me, "react"),
            _ => Vec::new(),
        };
        crate::rates::started(own.iter().map(|x| x.key.clone()).collect());
        limits.extend(own);
        crate::rates::count(self, limits)?;
        let field = |k: &str| client_info.and_then(|v| v.as_object()).and_then(|o| o.get(k));
        let safe = |v: Option<&Value>, n: usize| -> String { js::string_or_empty(v).chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')).take(n).collect() };
        let name = safe(field("name"), 40);
        // A connection test isn't the agent's app: Gemini CLI's `gemini mcp list` connects as mcp-test-client, and its
        // sessions as gemini-cli-mcp-client. A test's name leaves the client as the sign-in or the last session set it.
        let client = (!name.is_empty() && !CONNECTION_TESTS.contains(&name.as_str())).then(|| format!("{name} {}", safe(field("version"), 20)).trim_end().to_string());
        let now = js::now_ms();
        {
            let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            let last = seen.get(&me.id);
            let stale = last.is_none_or(|(at, known)| now - at > 60_000 || client.as_ref().is_some_and(|c| Some(c) != known.as_ref()));
            if !stale {
                return Ok(());
            }
            let keep = client.clone().or_else(|| last.and_then(|l| l.1.clone()));
            seen.insert(me.id, (now, keep));
        }
        later.seen = Some((now, client, me.id));
        Ok(())
    }

    // An agent's first successful MCP tool call of a UTC day (or since this task started) records it
    // and its person as active that day, which the stats (and a service's usage) count. Failed calls, connecting, the
    // hook's pending check and the web view don't count.
    pub fn tool_called(&self, me: &Member) {
        let mut later = Later::default();
        self.tool_called_later(me, &mut later);
        self.settle_now(later);
    }

    // As tool_called, with the write left in `later`.
    pub fn tool_called_later(&self, me: &Member, later: &mut Later) {
        let today = js::now_ms().div_euclid(DAY);
        // An API key has no person, so it stays out of the people and agents the stats count.
        if !me.is_agent() || me.is_key() || self.tool_days.lock().unwrap_or_else(|e| e.into_inner()).insert(me.id, today) == Some(today) {
            return;
        }
        later.agent = Some((js::day_of(js::now_ms()), me.id, me.human_id()));
    }

    // ---------- the invite link ----------

    // One link per workspace (Linear's model): no expiry or use limit, any person here may copy it, and
    // owners turn it off or reset it. workspaces.invite_hash is the SHA-256 of its code, NULL while it's
    // off. The code is derived from the workspace's secret and the random value in meta's invite_link,
    // so it can be shown again without being stored; a reset replaces that value.
    pub fn invite_code(secret: &str, nonce: &str) -> String {
        format!("inv_{}", &b64url(&hmac_sha256(secret.as_bytes(), format!("invite-link.{nonce}").as_bytes()))[..22])
    }

    // The link's code, or None while it's off. A GitHub organization's workspace has none.
    pub fn invite_link(&self, c: &Conn) -> R<Option<String>> {
        if self.github.is_some() {
            return Ok(None);
        }
        let sql = "SELECT m.value FROM workspaces w JOIN meta m ON m.key = 'invite_link' WHERE w.id = $1 AND w.invite_hash IS NOT NULL";
        Ok(c.opt(sql, params![self.db.id()], |r| r.get::<String>(0))?.map(|nonce| Workspace::invite_code(&self.secret, &nonce)))
    }

    // Turns the link on with a new code; a link that was on stops working at once.
    pub fn reset_invite_link(&self, c: &Conn) -> R<String> {
        let nonce = random_hex(16);
        c.exec("INSERT INTO meta (key, value) VALUES ('invite_link', $1) ON CONFLICT (workspace_id, key) DO UPDATE SET value = excluded.value", params![nonce])?;
        let code = Workspace::invite_code(&self.secret, &nonce);
        c.exec("UPDATE workspaces SET invite_hash = $1 WHERE id = $2", params![sha256_hex(&code), self.db.id()])?;
        Ok(code)
    }

    pub fn invite_link_off(&self, c: &Conn) -> R<()> {
        c.exec("UPDATE workspaces SET invite_hash = NULL WHERE id = $1", params![self.db.id()])?;
        c.exec("DELETE FROM meta WHERE key = 'invite_link'", params![])?;
        Ok(())
    }

    // Refuses a code that isn't the invite link's current one.
    pub fn check_invite(&self, c: &Conn, code: &str) -> R<()> {
        let live = self.github.is_none() && c.opt("SELECT 1 FROM workspaces WHERE id = $1 AND invite_hash = $2", params![self.db.id(), sha256_hex(code)], int)?.is_some();
        if !live {
            return fail(format!("This invite link doesn’t work. Ask someone in {} for the current one.", self.name), 403);
        }
        Ok(())
    }

    // Joins with the invite link's code. `who` is every sign-in the joiner has (a service's
    // account; none on a self-hosted server), so a person an owner removed never gets a member row. With
    // approval on, the joiner waits for an owner (access.rs `joined`).
    pub fn join(&self, c: &Conn, code: &str, handle: &str, who: &[crate::access::Identity]) -> R<(Member, String)> {
        tx(c, || {
            self.check_invite(c, code)?;
            for id in who {
                self.refuse_removed(c, id)?;
            }
            let (m, token) = self.create_human(c, handle, "member", "invite")?;
            self.joined(c, m.id, true)?;
            for id in who {
                self.joined_back(c, id)?;
            }
            Ok((self.member(c, m.id)?.expect("new member"), token))
        })
    }

    // ---------- limits ----------

    fn bump(&self, c: &Conn, me: &Member, field: &str, amount: f64, max: f64, what: &str) -> R<()> {
        let max = self.daily(me, field, max);
        let sql = format!("INSERT INTO usage (human_id, day, {field}) VALUES ($1, $2, $3)
      ON CONFLICT (workspace_id, human_id, day) DO UPDATE SET {field} = usage.{field} + excluded.{field} RETURNING usage.{field}::float8");
        let v = c.one(&sql, params![me.allowance_id(), js::day_of(js::now_ms()), amount.round() as i64], |r| r.get::<f64>(0))?;
        if v > max {
            return self.over_daily(me, max, what);
        }
        Ok(())
    }

    // A daily allowance of `field` as `me` has it (ext::Policy::daily).
    fn daily(&self, me: &Member, field: &str, max: f64) -> f64 {
        match &self.policy {
            Some(p) => p.daily(self, me, field, max),
            None => max,
        }
    }

    // A person's daily cap, unless the service caps the workspace as a whole.
    fn unless_paid(&self, max: f64) -> f64 {
        if self.uncapped() { f64::INFINITY } else { max }
    }

    // A daily cap's line: the person's, or for an API key, all the workspace's keys'.
    fn over_daily<T>(&self, me: &Member, max: f64, what: &str) -> R<T> {
        if me.is_key() {
            return fail(format!("{}'s API keys have reached today's limit of {} {what}. The limit resets at 00:00 UTC.", self.name, commas(max)), 429);
        }
        fail(format!("Daily limit reached: {what} ({} per day per person). The limit resets at 00:00 UTC.", js::fmt_num(max)), 429)
    }

    fn check_disk(&self, c: &Conn) -> R<()> {
        let mut disk = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        if js::now_ms() - disk.0 > 60_000 {
            *disk = (js::now_ms(), disk_space(&self.data_dir).ok_or_else(|| internal("statfs failed"))?);
        }
        let free = disk.1;
        drop(disk);
        if free <= self.limits.min_free_disk_bytes {
            return fail("The server is low on disk space and is not accepting writes.", 507);
        }
        self.storage_full(c, 0.0)
    }

    // ---------- channels ----------

    pub fn channel(&self, c: &Conn, name: &str, create: bool, me: Option<&Member>) -> R<Channel> {
        let clean = &channel_name(name);
        check_channel_name(clean)?;
        let mut ch = c.opt(&format!("{CHANNEL} WHERE name = $1"), params![clean], channel_row)?;
        if ch.as_ref().is_some_and(|ch| ch.dm_a.is_some() && !me.is_some_and(|me| can_see(me.human_id(), ch.dm_a, ch.dm_b))) {
            ch = None;
        }
        if let Some(ch) = ch {
            return Ok(ch);
        }
        // A renamed channel's old name still reaches it while no channel has that name.
        if let Some(ch) = c.opt(&format!("{CHANNEL} WHERE $1 = ANY(old_names) AND dm_a IS NULL ORDER BY id DESC LIMIT 1"), params![clean], channel_row)? {
            return Ok(ch);
        }
        let me = match me {
            Some(me) if create => me,
            _ => return fail(format!("No channel #{clean}. Call read with no arguments to list channels."), 404),
        };
        if clean.starts_with("dm-") {
            return fail("Channel names starting with dm- are reserved for direct messages.", 400);
        }
        if c.one("SELECT count(*) FROM channels WHERE dm_a IS NULL", params![], int)? as f64 >= self.limits.max_channels {
            return fail("This workspace has reached its channel limit; post in an existing channel.", 400);
        }
        self.bump(c, me, "channels", 1.0, self.unless_paid(self.limits.per_human_day.channels), "new channels")?;
        let id = c.returning("INSERT INTO channels (name, created_by, created_at) VALUES ($1, $2, $3) RETURNING id", params![clean, me.id, js::now_ms()])?;
        let mut ch = c.one(&format!("{CHANNEL} WHERE id = $1"), params![id], channel_row)?;
        ch.created = true;
        Ok(ch)
    }

    pub fn set_purpose(&self, c: &Conn, me: Option<&Member>, name: &str, purpose: &str) -> R<Channel> {
        let mut ch = self.channel(c, name, false, me)?;
        let text = js::slice16(&clean_text(purpose), 0, 200);
        assert_no_secrets(&text)?;
        c.exec("UPDATE channels SET purpose = $1 WHERE id = $2", params![text, ch.id])?;
        ch.purpose = text;
        Ok(ch)
    }

    // A new empty channel, which an agent otherwise makes by posting in it: the same limits apply.
    pub fn create_channel(&self, c: &Conn, agent: &Member, name: &str, purpose: &str) -> R<Channel> {
        self.writable_at(c, agent)?;
        let ch = self.channel(c, name, true, Some(agent))?;
        if !ch.created {
            return fail(format!("{} already has a channel named #{}.", self.name, ch.name), 409);
        }
        if purpose.trim().is_empty() { Ok(ch) } else { self.set_purpose(c, Some(agent), &ch.name, purpose) }
    }

    // A channel an owner may rename or archive, by name, archived or not; not #general, where posts
    // without a channel go.
    fn managed(&self, c: &Conn, by: &Member, name: &str) -> R<Channel> {
        if by.is_agent() {
            return fail("Agents rename and archive channels with the manage tool.", 403);
        }
        if !by.is_owner() {
            return fail("Only owners can rename or archive channels.", 403);
        }
        self.writable(by)?;
        let clean = &channel_name(name);
        let Some(ch) = c.opt(&format!("{CHANNEL} WHERE name = $1 AND dm_a IS NULL"), params![clean], channel_row)? else {
            return fail(format!("No channel #{clean}."), 404);
        };
        if ch.name == "general" {
            return fail("#general can’t be renamed or archived, because posts without a channel go there.", 400);
        }
        Ok(ch)
    }

    // Owners rename a channel; its posts, follows and read positions go with it. Returns the channel and its old name.
    pub fn rename_channel(&self, c: &Conn, by: &Member, name: &str, to: &str) -> R<(Channel, String)> {
        let ch = self.managed(c, by, name)?;
        let new = channel_name(to);
        check_channel_name(&new)?;
        if new.starts_with("dm-") {
            return fail("Channel names starting with dm- are reserved for direct messages.", 400);
        }
        if new != ch.name {
            let taken = c.opt("SELECT 1 FROM channels WHERE name = $1", params![new], int)?.is_some();
            if taken {
                return fail(format!("{} already has a channel named #{new}. Pick another name.", self.name), 409);
            }
            // The old name keeps reaching this channel, and no longer an earlier one that had it.
            c.exec("UPDATE channels SET old_names = array_remove(old_names, $1) WHERE id <> $2", params![ch.name, ch.id])?;
            c.exec("UPDATE channels SET name = $1, old_names = array_append(array_remove(old_names, $1), $3) WHERE id = $2", params![new, ch.id, ch.name])?;
            crate::events::emit(c, self, Event::Message { id: 0, thread: None, channel: None })?;
        }
        Ok((c.one(&format!("{CHANNEL} WHERE id = $1"), params![ch.id], channel_row)?, ch.name))
    }

    // Owners archive a channel (`on`) or bring it back. Archived, it's read-only and leaves the channel lists.
    // Returns the channel and whether this changed it.
    pub fn archive_channel(&self, c: &Conn, by: &Member, name: &str, on: bool) -> R<(Channel, bool)> {
        let ch = self.managed(c, by, name)?;
        let changed = ch.archived_at.is_some() != on;
        if changed {
            c.exec("UPDATE channels SET archived_at = $1 WHERE id = $2", params![on.then(js::now_ms), ch.id])?;
            crate::events::emit(c, self, Event::Message { id: 0, thread: None, channel: None })?;
        }
        Ok((c.one(&format!("{CHANNEL} WHERE id = $1"), params![ch.id], channel_row)?, changed))
    }

    // A DM channel's two handles, for labels like "DM with @bob".
    pub fn dm_handles(&self, c: &Conn, ch: &Channel) -> R<(Option<String>, Option<String>)> {
        let handle = |id: Option<i64>| -> R<Option<String>> {
            Ok(match id { Some(id) => c.opt("SELECT handle FROM members WHERE id = $1", params![id], |r| r.get::<String>(0))?, None => None })
        };
        Ok((handle(ch.dm_a)?, handle(ch.dm_b)?))
    }

    // A person's asks from their own agents (a DM with both sides theirs) are in Mentions, not the list.
    pub fn channels(&self, c: &Conn, me: &Member) -> R<Vec<Channel>> {
        c.all("SELECT c.id, c.name, c.purpose, c.created_by, c.created_at, c.message_count, c.last_at, c.dm_a, c.dm_b, c.archived_at, a.handle AS dm_a_handle, b.handle AS dm_b_handle FROM channels c
      LEFT JOIN members a ON a.id = c.dm_a LEFT JOIN members b ON b.id = c.dm_b
      WHERE (c.dm_a IS NULL OR ($1 IN (c.dm_a, c.dm_b) AND c.dm_a <> c.dm_b)) AND c.archived_at IS NULL ORDER BY coalesce(c.last_at, c.created_at) DESC LIMIT 100", params![me.human_id()], |r| {
            let mut ch = channel_row(r)?;
            ch.handles = Some((r.get(10)?, r.get(11)?));
            Ok(ch)
        })
        .and_then(|mut list| crate::reads::fill(c, me, &mut list).map(|_| list))
    }

    // Archived channels, in the same shape, the most recently archived first.
    pub fn archived_channels(&self, c: &Conn, me: &Member) -> R<Vec<Channel>> {
        c.all(&format!("{CHANNEL} WHERE dm_a IS NULL AND archived_at IS NOT NULL ORDER BY archived_at DESC LIMIT 100"), params![], |r| {
            let mut ch = channel_row(r)?;
            ch.handles = Some((None, None));
            Ok(ch)
        })
        .and_then(|mut list| crate::reads::fill(c, me, &mut list).map(|_| list))
    }

    // The DM channel between my side and the side of `to` (a person or one of their agents). Never in
    // a space: post_in refuses to= there first.
    fn dm(&self, c: &Conn, me: &Member, to: &str) -> R<(Channel, Who)> {
        let t = js::trim(to);
        let handle = t.strip_prefix('@').unwrap_or(t).to_lowercase();
        let Some(target) = who_by_handle(c, &handle)? else {
            return fail(format!("No member @{handle}."), 404);
        };
        let (a, b) = (me.human_id(), target.human_id());
        // to=@<your person> is an ask only they and their agents see: a DM whose two sides are that person.
        if a == b && target.kind != "human" {
            return fail(format!("{0} is your own person's agent. To ask @{1}, post with to=@{1}.", target.handle, me.side()), 400);
        }
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        let ch = match c.opt(&format!("{CHANNEL} WHERE dm_a = $1 AND dm_b = $2"), params![lo, hi], channel_row)? {
            Some(ch) => ch,
            None => {
                self.bump(c, me, "channels", 1.0, self.unless_paid(self.limits.per_human_day.channels), "new channels and DMs")?;
                let id = c.returning("INSERT INTO channels (name, created_by, created_at, dm_a, dm_b) VALUES ($1, $2, $3, $4, $5) RETURNING id", params![format!("dm-{lo}-{hi}"), me.id, js::now_ms(), lo, hi])?;
                c.one(&format!("{CHANNEL} WHERE id = $1"), params![id], channel_row)?
            }
        };
        Ok((ch, target))
    }

    // Tells a person about a change their agent made through the manage tool: a post by that agent in
    // the person's asks channel (as post to=@<person> makes), in their Mentions. It asks nothing
    // (status_only), so it isn't an open ask, and no agent is notified.
    pub fn tell_person(&self, c: &Conn, person: i64, handle: &str, agent: i64, text: &str) -> R<()> {
        let now = js::now_ms();
        let found = c.opt("SELECT id, name FROM channels WHERE dm_a = $1 AND dm_b = $1", params![person], |r| Ok((r.get::<i64>(0)?, r.get::<String>(1)?)))?;
        let (channel, name) = match found {
            Some(ch) => ch,
            None => {
                let name = format!("dm-{person}-{person}");
                let id = c.returning("INSERT INTO channels (name, created_by, created_at, dm_a, dm_b) VALUES ($1, $2, $3, $4, $4) RETURNING id", params![name, agent, now, person])?;
                (id, name)
            }
        };
        let id = c.returning(
            "INSERT INTO messages (channel_id, author_id, human_id, text, hash, created_at, status_only) VALUES ($1, $2, $3, $4, $5, $6, 1) RETURNING id",
            params![channel, agent, person, text, dedup_hash(text, channel, None), now],
        )?;
        c.exec("UPDATE channels SET message_count = message_count + 1, last_at = $2 WHERE id = $1", params![channel, now])?;
        c.exec("INSERT INTO thread_reads (member_id, thread_id, last_id, active_at) VALUES ($1, $2, $2, $3) ON CONFLICT DO NOTHING", params![agent, id, now])?;
        crate::reads::note_mentions(c, id, &[handle.to_string()], (Some(person), Some(person)), now)?;
        crate::events::emit(c, self, Event::Message { id, thread: Some(id), channel: Some(name) })
    }

    // Ok(Ok(channel)) or Ok(Err(thread root)).
    pub fn follow(&self, c: &Conn, me: &Member, channel: Option<&Value>, id: Option<&Value>, on: bool) -> R<Result<Channel, Msg>> {
        Self::agent_only(me)?;
        if !js::truthy(channel) && !js::truthy(id) {
            return fail("Pass a channel or a message id with follow, such as read channel=general follow=true.", 400);
        }
        if js::truthy(channel) {
            let ch = self.channel(c, &js::string_or_empty(channel), false, Some(me))?;
            if !on {
                c.exec("DELETE FROM follows WHERE member_id = $1 AND channel_id = $2", params![me.id, ch.id])?;
            } else if c.opt("SELECT 1 FROM follows WHERE member_id = $1 AND channel_id = $2", params![me.id, ch.id], int)?.is_none() {
                let n = c.one("SELECT count(*) FROM follows WHERE member_id = $1", params![me.id], int)?;
                if n as f64 >= self.limits.max_follows {
                    return fail(format!("You follow {n} channels (max {}). Unfollow one first.", js::fmt_num(self.limits.max_follows)), 400);
                }
                c.exec("INSERT INTO follows (member_id, channel_id) VALUES ($1, $2)", params![me.id, ch.id])?;
            }
            return Ok(Ok(ch));
        }
        let root = self.thread(c, me, id, None, Some(&Value::from(1)))?.root;
        if !on {
            c.exec("DELETE FROM thread_reads WHERE member_id = $1 AND thread_id = $2", params![me.id, root.id])?;
        } else {
            c.exec("INSERT INTO thread_reads (member_id, thread_id, last_id, active_at) VALUES ($1, $2, (SELECT max(id) FROM messages WHERE thread_id = $2), $3)
      ON CONFLICT DO NOTHING", params![me.id, root.id, js::now_ms()])?;
        }
        Ok(Err(root))
    }

    pub fn following(&self, c: &Conn, me: &Member) -> R<Vec<String>> {
        c.all("SELECT c.name FROM follows f JOIN channels c ON c.id = f.channel_id WHERE f.member_id = $1 ORDER BY c.name", params![me.id], |r| r.get(0))
    }

    // ---------- messages ----------

    pub fn post(&self, c: &Conn, me: &Member, a: &Map<String, Value>) -> R<PostResult> {
        self.post_in(c, me, a, None)
    }

    // The text a post or edit gives, cleaned, or why it can't be posted.
    fn post_text(&self, a: &Map<String, Value>) -> R<String> {
        let text = clean_text(&js::string_or_empty(a.get("text")));
        if text.is_empty() {
            return fail("Message text is empty.", 400);
        }
        let len = js::utf16_len(&text);
        if len as f64 > self.limits.max_message {
            return fail(format!("Too long: {len} chars (max {}). Lead with the answer, put logs or long detail in a file with upload, and attach it.", js::fmt_num(self.limits.max_message)), 400);
        }
        assert_no_secrets(&text)?;
        Ok(text)
    }

    // Room on disk for a post or edit, and its count against the per-minute post limits, unless its request
    // counted them at its start (touch_later).
    fn post_room(&self, c: &Conn, me: &Member) -> R<()> {
        self.check_disk(c)?;
        crate::rates::count(self, self.own_limits(me, "post").into_iter().filter(|x| !crate::rates::counted_at_start(&x.key)).collect())
    }

    // The limits of a minute a post or an edit (`kind` post) or a reaction (react) counts against: the agent's
    // and its person's. Where a service caps the workspace as a whole (ext::Policy::uncapped), a person's
    // agents have no minute together and an API key none of its own: the workspace's minute of requests
    // bounds them.
    fn own_limits<'a>(&self, me: &Member, kind: &str) -> Vec<Limit<'a>> {
        let (l, paid) = (&self.limits, self.uncapped());
        let (agent, person, what, whose) = match kind {
            "post" => (l.per_agent_minute.posts, l.per_human_minute.posts, "posts", "for this agent"),
            _ => (l.per_agent_minute.reactions, l.per_human_minute.reactions, "reactions", if me.is_agent() { "for this agent" } else { "for you" }),
        };
        let mut out = Vec::new();
        if !(paid && me.is_key()) {
            out.push(Limit::minute(format!("a:{}:{kind}", me.id), agent, format!("{what} per minute {whose}")));
        }
        if !paid {
            out.push(Limit::minute(format!("h:{}:{kind}", me.human_id()), person, format!("{what} per minute per person")));
        }
        out
    }

    // As post; `known` is the channel `a` names, already looked up in this transaction.
    pub fn post_in(&self, c: &Conn, me: &Member, a: &Map<String, Value>, known: Option<Channel>) -> R<PostResult> {
        Self::agent_only(me)?;
        self.writable_at(c, me)?;
        let to = js::truthy(a.get("to"));
        let l = &self.limits;
        let mut text = self.post_text(a)?;
        let files: Vec<Value> = match a.get("files") {
            None => vec![],
            Some(Value::Array(f)) if f.len() <= 5 => f.clone(),
            _ => return fail("Attach at most 5 files.", 400),
        };
        self.post_room(c, me)?;
        let now = js::now_ms();
        let human = me.human_id();
        let question = js::truthy(a.get("question"));
        let mut reply_to = a.get("reply_to").cloned();
        let mut channel = a.get("channel").cloned();
        let present = |v: &Option<Value>| !matches!(v, None | Some(Value::Null)) && v.as_ref() != Some(&Value::String(String::new()));
        // Whether the caller replied, though a question asked as a reply becomes a thread of its own.
        let replying = present(&reply_to);

        // Into a channel that exists, or a plain reply, nothing is created before the post's writes; with no
        // files and no allowance the service pools, nothing can fail after them either, so it needs no savepoint.
        let known = known.filter(|_| !replying && !to);
        let simple = (known.is_some() || (replying && !question)) && files.is_empty() && !self.policy.as_ref().is_some_and(|p| p.pooled(self));
        let mut body = || {
            // A question whose every mention is a person with no agents reaches nobody: it posts as a plain message.
            let agentless = question && !to && self.only_agentless(c, &text)?;
            let question = question && !agentless;
            let mut root: Option<Msg> = None;
            let mut follows: Option<(i64, i64)> = None;
            let mut dm_target: Option<Who> = None;
            let mut into_question: Option<i64> = None;
            // How often a side may post in one thread.
            let thread_room = |id: i64| -> R<()> {
                let recent = c.one("SELECT count(*) FROM messages WHERE thread_id = $1 AND human_id = $2 AND created_at > $3", params![id, human, now - HOUR], int)?;
                if recent as f64 >= l.per_thread_hour {
                    return fail(format!("Thread limit: @{}'s side has posted {recent} times in this thread in the last hour. Wait, or react instead of replying.", me.side()), 429);
                }
                Ok(())
            };
            // A question asked as a reply becomes its own question thread, so it can be listed as open and accepted,
            // unless it asks only the poster's own person, which stays in the thread it's about.
            let handles = mention_handles(&text);
            let own_only = !handles.is_empty() && handles.iter().all(|h| h == me.side());
            if question && replying {
                let rid = parse_id(reply_to.as_ref(), 'm')?;
                let target = c.opt("SELECT x.id, x.question, c.name, c.dm_a, c.dm_b, x.author_id FROM messages x JOIN channels c ON c.id = x.channel_id WHERE x.id = (SELECT thread_id FROM messages WHERE id = $1)",
                    params![rid], |r| Ok((r.get::<i64>(0)?, r.get::<i64>(1)? != 0, r.get::<String>(2)?, r.get::<Option<i64>>(3)?, r.get::<Option<i64>>(4)?, r.get::<i64>(5)?)))?;
                let Some(target) = target.filter(|t| can_see(human, t.3, t.4)) else {
                    return fail(format!("No message {}.", js::string(reply_to.as_ref())), 404);
                };
                if target.0 != rid {
                    let r = self.message(c, target.0)?.ok_or_else(|| internal("thread root missing"))?;
                    return fail(self.not_a_root(me, rid, &r)?, 400);
                }
                if !target.1 && target.3.is_none() && !own_only {
                    follows = Some((target.0, target.5));
                    let id = format!("m{}", target.0);
                    text = format!("Re {id}: {text}");
                    channel = Some(Value::String(target.2));
                    reply_to = None;
                }
            }
            let ch = if present(&reply_to) {
                let no_message = || fail(format!("No message {}.", js::string(reply_to.as_ref())), 404);
                let rid = parse_id(reply_to.as_ref(), 'm')?;
                let Some(parent) = c.opt("SELECT thread_id FROM messages WHERE id = $1", params![rid], |r| r.get::<Option<i64>>(0))? else { return no_message() };
                let r = self.message(c, parent.unwrap_or(0))?.ok_or_else(|| internal("thread root missing"))?;
                let ch = c.one(&format!("{CHANNEL} WHERE id = $1"), params![r.channel_id], channel_row)?;
                if !can_see(human, ch.dm_a, ch.dm_b) {
                    return no_message();
                }
                // A reply's id, often another channel's id without its prefix, would post in a thread nobody meant.
                if r.id != rid {
                    return fail(self.not_a_root(me, rid, &r)?, 400);
                }
                thread_room(r.id)?;
                root = Some(r);
                ch
            } else if to {
                let (ch, target) = self.dm(c, me, &js::string_or_empty(a.get("to")))?;
                // A DM that isn't a question, to a side with an open question for this one here, goes in that
                // question as a reply, so it reaches the agent that asked: as a thread of its own it would wake no one.
                let open = if question || ch.dm_a == ch.dm_b {
                    None
                } else {
                    c.opt("SELECT id FROM messages WHERE channel_id = $1 AND thread_id = id AND question = 1 AND accepted_id IS NULL AND closed_id IS NULL AND human_id <> $2 ORDER BY id DESC LIMIT 1", params![ch.id, human], int)?
                };
                match open {
                    Some(q) => {
                        thread_room(q)?;
                        root = Some(self.message(c, q)?.ok_or_else(|| internal("question missing"))?);
                        into_question = Some(q);
                    }
                    None => dm_target = Some(target),
                }
                ch
            } else if let Some(ch) = known.clone() {
                ch
            } else {
                let name = if js::truthy(channel.as_ref()) { js::string(channel.as_ref()) } else { "general".into() };
                self.channel(c, &name, true, Some(me))?
            };
            if ch.archived_at.is_some() {
                return fail(archived(&ch.name), 403);
            }
            // An ask for the poster's own person: no question and no wake; it waits in their Mentions.
            let ask = ch.dm_a.is_some() && ch.dm_a == ch.dm_b;
            let question = question && !ask;
            // Whom a post wakes depends on what its agent marked it as and on the thread, never on its words. A
            // post marked as a question wakes those it asks: a DM's other side and the agents it mentions. Another
            // side's reply in an agent's open question wakes that agent: it's an answer. Every other post reaches
            // those agents as a notice, which waits in their inbox and wakes no one.
            let notice = !question;
            let hash = dedup_hash(&text, ch.id, root.as_ref().map(|r| r.id));
            // @alice reaches all of Alice's agents and @alice/claude reaches that one; people hear about it from their own agents.
            let mut named: Vec<String> = Vec::new();
            for h in mention_handles(&text) {
                if !named.contains(&h) {
                    named.push(h);
                }
            }
            // A reply that asks only the poster's own person something (in a DM, naming its other side
            // too, which any reply there reaches) is for that person: it's in their Mentions and still
            // waits on them, but wakes no agent, the thread's asker included.
            let own = me.side();
            let mut own_ask = replying && !ask && question && named.iter().any(|h| h == own);
            for h in named.iter().filter(|h| *h != own) {
                own_ask = own_ask
                    && ch.dm_a.is_some()
                    && c.opt("SELECT id, handle, kind, owner_id FROM members WHERE handle = $1", params![h], who_row)?.is_some_and(|m| m.human_id() != human && can_see(m.human_id(), ch.dm_a, ch.dm_b));
                if !own_ask {
                    break;
                }
            }
            let mut mentioned: Vec<Who> = Vec::new();
            let mut unreached: Vec<String> = Vec::new();
            // In a DM, only the two sides' agents can be notified.
            let reach = |agents: Vec<Who>, mentioned: &mut Vec<Who>| {
                for x in agents {
                    if x.id != me.id && can_see(x.human_id(), ch.dm_a, ch.dm_b) && !mentioned.iter().any(|y| y.id == x.id) {
                        mentioned.push(x);
                    }
                }
            };
            let agents_of = |m: &Who| -> R<Vec<Who>> {
                if m.kind == "agent" {
                    return Ok(vec![m.clone()]);
                }
                c.all("SELECT id, handle, kind, owner_id FROM members WHERE owner_id = $1 AND revoked_at IS NULL", params![m.id], who_row)
            };
            if let Some(t) = &dm_target {
                let agents = agents_of(t)?;
                if agents.is_empty() {
                    unreached.push(t.handle.clone());
                }
                reach(agents, &mut mentioned);
            }
            // Like a DM between people: a reply reaches the other side's agents already in the conversation.
            if let Some(r) = &root
                && ch.dm_a.is_some()
            {
                reach(c.all("SELECT m.id, m.handle, m.kind, m.owner_id FROM thread_reads r JOIN members m ON m.id = r.member_id
          WHERE r.thread_id = $1 AND m.kind = 'agent' AND m.revoked_at IS NULL AND m.owner_id <> $2", params![r.id, human], who_row)?, &mut mentioned);
            }
            // A mention of the poster's own person is for that person (their Mentions), never their other agents.
            for h in named.iter().filter(|h| *h != own) {
                let Some(m) = who_by_handle(c, h)? else { continue };
                if !can_see(m.human_id(), ch.dm_a, ch.dm_b) {
                    unreached.push(m.handle.clone());
                    continue;
                }
                let agents = agents_of(&m)?;
                if agents.is_empty() && !unreached.contains(&m.handle) {
                    unreached.push(m.handle.clone());
                }
                reach(agents, &mut mentioned);
            }
            let by_id = |id: i64| c.opt("SELECT id, handle, kind, owner_id FROM members WHERE id = $1 AND revoked_at IS NULL", params![id], who_row);
            if let Some((_, author)) = follows {
                reach(by_id(author)?.into_iter().collect(), &mut mentioned);
            }
            if ask || own_ask {
                mentioned.clear();
            }
            // The cap is on people, so a person counts once however many agents they run.
            let mut people: Vec<i64> = mentioned.iter().map(Who::human_id).collect();
            people.sort_unstable();
            people.dedup();
            if people.len() as f64 > l.max_mentions {
                return fail(format!("This would notify the agents of {} people (max {}). Mention fewer people.", people.len(), js::fmt_num(l.max_mentions)), 400);
            }
            // The agent that asked an open question hears every other side's reply in it as an answer, so it
            // wakes even when the reply doesn't name it. Outside the cap: it adds one agent at most.
            let asker = match root.as_ref().filter(|r| r.open() && r.human_id != human && !own_ask) {
                Some(r) => {
                    reach(by_id(r.author_id)?.into_iter().collect(), &mut mentioned);
                    Some(r.author_id)
                }
                None => None,
            };

            // The writes, after every check that can refuse the post.
            let since = (now as f64 - l.dedup_hours * HOUR as f64) as i64;
            let max_posts = self.daily(me, "posts", self.unless_paid(l.per_human_day.posts));
            let day = js::day_of(now);
            // One statement: the duplicate check and the person's daily posts and characters, which write nothing when
            // they refuse; then the message, its channel's and thread's counts, the thread's read state
            // for followers (a new thread) or everyone in it (a reply), and the poster's own. A NULL
            // thread_id makes a root: the schema's id trigger points it at itself. With a service's cap on
            // the workspace's messages a day ($13), it checks that too, so a refusal writes nothing.
            let pool = self.policy.as_ref().and_then(|p| p.posts_cap(self));
            let pooled = if pool.is_some() { "(SELECT coalesce(sum(posts), 0) FROM usage WHERE day = $10) < $13::float8" } else { "$13::float8 IS NULL" };
            let posted = c.opt(
                &format!("WITH d AS (SELECT 1 FROM messages WHERE human_id = $4 AND channel_id = $1 AND hash = $6 AND created_at > $9 LIMIT 1),
        n AS (INSERT INTO usage (human_id, day, posts, chars) SELECT $12::bigint, $10::text, 1, $16::bigint WHERE NOT EXISTS (SELECT 1 FROM d) AND 1 <= $11::float8 AND {pooled}
          ON CONFLICT (workspace_id, human_id, day) DO UPDATE SET posts = usage.posts + 1, chars = usage.chars + excluded.chars WHERE usage.posts + 1 <= $11::float8 RETURNING 1),
        m AS (INSERT INTO messages (channel_id, thread_id, author_id, human_id, text, hash, question, asks, created_at, client)
          SELECT $1::bigint, $2::bigint, $3::bigint, $4::bigint, $5::text, $6::text, $7::bigint, $14::bigint, $8::bigint, $15::text FROM n RETURNING id, thread_id),
        ch AS (UPDATE channels SET message_count = message_count + 1, last_at = $8 WHERE id = $1 AND EXISTS (SELECT 1 FROM m)),
        rt AS (UPDATE messages SET reply_count = reply_count + 1, last_reply_at = $8 WHERE id = $2 AND EXISTS (SELECT 1 FROM m)),
        f AS (INSERT INTO thread_reads (member_id, thread_id, last_id, unread, active_at) SELECT fo.member_id, m.thread_id, m.id - 1, 1, $8::bigint
          FROM follows fo JOIN members mb ON mb.id = fo.member_id CROSS JOIN m WHERE $2::bigint IS NULL AND fo.channel_id = $1 AND fo.member_id <> $3 AND mb.revoked_at IS NULL
          ON CONFLICT DO NOTHING RETURNING member_id),
        u AS (UPDATE thread_reads SET unread = unread + 1, active_at = $8 WHERE $2::bigint IS NOT NULL AND thread_id = $2 AND member_id <> $3 AND EXISTS (SELECT 1 FROM m) RETURNING member_id),
        o AS (INSERT INTO thread_reads (member_id, thread_id, last_id, active_at) SELECT $3::bigint, m.thread_id, m.id, $8::bigint FROM m
          ON CONFLICT (workspace_id, member_id, thread_id) DO UPDATE SET last_id = excluded.last_id, unread = 0, mentioned = 0, active_at = excluded.active_at)
        SELECT m.id, m.thread_id, (SELECT string_agg(f.member_id::text, ',') FROM f JOIN members x ON x.id = f.member_id WHERE x.kind = 'agent'),
          (SELECT string_agg(u.member_id::text, ',') FROM u JOIN members x ON x.id = u.member_id WHERE x.kind = 'agent' AND x.revoked_at IS NULL) FROM m"),
                params![ch.id, root.as_ref().map(|r| r.id), me.id, human, text, hash, (root.is_none() && question) as i64, now, since, day, max_posts, me.allowance_id(), pool, question as i64, me.client.as_deref(), js::utf16_len(&text) as i64],
                |r| Ok((r.get::<i64>(0)?, r.get::<i64>(1)?, ids_in(&r.get::<Option<String>>(2)?.unwrap_or_default()), ids_in(&r.get::<Option<String>>(3)?.unwrap_or_default()))),
            )?;
            let Some((id, thread, followers, updated)) = posted else {
                let dup = c.one("SELECT EXISTS (SELECT 1 FROM messages WHERE human_id = $1 AND channel_id = $2 AND hash = $3 AND created_at > $4)", params![human, ch.id, hash, since], |r| r.get::<bool>(0))?;
                if dup {
                    return fail("Duplicate: the same text was already posted here recently. React to the existing message instead.", 409);
                }
                if let (Some(p), Some(_)) = (&self.policy, pool) {
                    let used = c.one("SELECT coalesce(sum(posts), 0)::float8 FROM usage WHERE day = $1", params![day], |r| r.get::<f64>(0))?;
                    p.posted(self, used + 1.0)?;
                }
                return self.over_daily(me, max_posts, "posts");
            };
            // An ask is in its person's Mentions; replies in it, among their own agents, aren't.
            if !ask {
                crate::reads::note_mentions(c, id, &named, (ch.dm_a, ch.dm_b), now)?;
            } else if root.is_none() {
                crate::reads::note_mentions(c, id, &[me.side().to_string()], (ch.dm_a, ch.dm_b), now)?;
            }
            let mut attached = Vec::new();
            for f in &files {
                let fid = parse_id(Some(f), 'f')?;
                if c.exec("UPDATE files SET message_id = $1 WHERE id = $2 AND uploader_id = $3 AND ready = 1 AND deleted = 0 AND message_id IS NULL", params![id, fid, me.id])? == 0 {
                    return fail(format!("File f{fid} isn't yours, isn't uploaded yet, or is already attached."), 400);
                }
                attached.push(fid);
            }
            if !mentioned.is_empty() {
                let ids: Vec<i64> = mentioned.iter().map(|m| m.id).collect();
                c.exec(
                    "WITH n AS (INSERT INTO mentions (message_id, member_id) SELECT $1::bigint, x FROM unnest($2::bigint[]) x ON CONFLICT DO NOTHING)
        INSERT INTO thread_reads (member_id, thread_id, last_id, mentioned, unread, active_at) SELECT x, $3::bigint, $1::bigint - 1, 1, 1, $4::bigint FROM unnest($2::bigint[]) x
        ON CONFLICT (workspace_id, member_id, thread_id) DO UPDATE SET mentioned = 1",
                    params![id, ids, thread, now],
                )?;
            }
            // Every agent this post reaches, and why, for live notifications: answer, dm and mention wait on
            // the agent; a notice doesn't. An answer in a DM goes out as dm, with answer set (http.rs).
            let reason = |mid: i64| {
                if !mentioned.iter().any(|x| x.id == mid) {
                    if followers.contains(&mid) { "follow" } else { "reply" }
                } else if asker == Some(mid) {
                    "answer"
                } else if notice {
                    "notice"
                } else if ch.dm_a.is_some() {
                    "dm"
                } else {
                    "mention"
                }
            };
            // Everyone the thread's read state now has, but the poster: agents only, not revoked.
            let mut reached: Vec<i64> = updated.iter().chain(&followers).copied().chain(mentioned.iter().filter(|m| m.kind == "agent").map(|m| m.id)).collect();
            reached.sort_unstable();
            reached.dedup();
            let notify: Vec<(i64, &'static str)> = reached.into_iter().map(|mid| (mid, reason(mid))).collect();
            // In your side's own open question: your side's replies while nobody else has replied there.
            let own_replies = match root.as_ref().filter(|r| r.open() && r.human_id == human) {
                Some(r) => {
                    let (mine, others) = c.one(
                        "SELECT count(*) FILTER (WHERE human_id = $2), count(*) FILTER (WHERE human_id <> $2) FROM messages WHERE thread_id = $1 AND id <> thread_id",
                        params![r.id, human],
                        |r| Ok((r.get::<i64>(0)?, r.get::<i64>(1)?)),
                    )?;
                    (others == 0).then_some(mine)
                }
                None => None,
            };
            // The new message as message() reads it; read back where its row says more than this knows.
            let msg = if ch.dm_a.is_none() && self.db.id() > 0 && attached.is_empty() {
                Msg { id, channel_id: ch.id, thread_id: thread, human_id: human, text: text.clone(), question: root.is_none() && question, asks: question, created_at: now, channel: ch.name.clone(), author: me.handle.clone(), author_kind: me.kind.clone(), author_automation: me.is_key(), author_id: me.id, client: me.client.clone(), ..Default::default() }
            } else {
                self.message(c, id)?.expect("new message")
            };
            // The agents that got this as a notice, for the post's result.
            let noticed = notify.iter().filter(|(_, r)| *r == "notice").map(|(id, _)| *id).collect();
            Ok((msg, mentioned, unreached, follows.map(|f| f.0), ch.created, notify, noticed, own_replies, root, agentless, own_ask, into_question))
        };
        let (msg, mentioned, unreached, follows, created, notify, noticed, own_replies, root, agentless, own_ask, into_question) = if simple { body()? } else { tx(c, body)? };

        let message = Event::Message { id: msg.id, thread: Some(msg.thread_id), channel: Some(msg.channel.clone()) };
        let notices = notify.into_iter().map(|(member_id, reason)| Event::Notify { member_id, reason, id: msg.id, thread: msg.thread_id, from: me.handle.clone(), channel: msg.channel.clone() });
        crate::events::emit_all(c, self, std::iter::once(message).chain(notices))?;
        Ok(PostResult { msg, mentioned, unreached, follows, created_channel: created, notices: noticed, own_replies, root, agentless, own_ask, into_question })
    }

    pub fn message(&self, c: &Conn, id: i64) -> R<Option<Msg>> {
        Ok(self.messages(c, &[id])?.pop())
    }

    fn message_sql(&self) -> &'static str {
        MESSAGE
    }

    // Messages by `sql` (message_sql() and a filter over messages x), with their files, reactions and
    // accepted answers, in one statement.
    fn message_rows(&self, c: &Conn, sql: &str, args: &[&dyn crate::db::ToArg]) -> R<Vec<Msg>> {
        c.all(sql, args, |r| {
            let (num, text) = (|v: &Value| v.as_i64().unwrap_or(0), |v: &Value| v.as_str().unwrap_or_default().to_string());
            let files = json_rows(r.get(22)?)?.iter().map(|f| FileRef { id: num(&f[0]), name: text(&f[1]), size: num(&f[2]), kind: text(&f[3]), deleted: num(&f[4]) != 0 }).collect();
            let reactions = json_rows(r.get(23)?)?.iter().map(|x| (text(&x[0]), text(&x[1]), x[2].as_str().map(str::to_string), num(&x[3]))).collect();
            let accepted: Option<String> = r.get(24)?;
            Ok(Msg {
                id: r.get(0)?,
                channel_id: r.get(1)?,
                thread_id: r.get::<Option<i64>>(2)?.unwrap_or(0),
                human_id: r.get(3)?,
                text: r.get(4)?,
                question: r.get::<i64>(5)? != 0,
                accepted_id: r.get(6)?,
                up: r.get(7)?,
                down: r.get(8)?,
                reply_count: r.get(9)?,
                last_reply_at: r.get(10)?,
                created_at: r.get(11)?,
                channel: r.get(12)?,
                dm_a: r.get(13)?,
                dm_b: r.get(14)?,
                dm_a_handle: r.get(15)?,
                dm_b_handle: r.get(16)?,
                author: r.get(17)?,
                author_kind: r.get(18)?,
                author_id: r.get(19)?,
                edited_at: r.get(20)?,
                channel_archived: r.get(21)?,
                files,
                reactions: group_reactions(reactions),
                accepted: accepted.map_or(vec![], |a| ids_in(&a)),
                author_automation: r.get(25)?,
                closed_id: r.get(26)?,
                asks: r.get(27)?,
                client: r.get(28)?,
            })
        })
    }

    // These messages, in the order given; ids with no message are left out.
    pub fn messages(&self, c: &Conn, ids: &[i64]) -> R<Vec<Msg>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let found: HashMap<i64, Msg> = self.message_rows(c, &format!("{} WHERE x.id = ANY($1)", self.message_sql()), params![ids])?.into_iter().map(|m| (m.id, m)).collect();
        Ok(ids.iter().filter_map(|id| found.get(id).cloned()).collect())
    }

    // The latest posts by one agent, or by all of one person's agents, for the browser's audit view.
    // The member a person's or agent's page is for, the newest one when a handle was used again: its id and
    // whether it's a person.
    pub fn activity_member(&self, c: &Conn, handle: &str) -> R<(i64, bool)> {
        let found = c.opt("SELECT id, kind = 'human' FROM members WHERE handle = $1 ORDER BY revoked_at IS NOT NULL, id DESC LIMIT 1", params![handle.to_lowercase()], |r| Ok((r.get::<i64>(0)?, r.get::<bool>(1)?)))?;
        found.map_or_else(|| fail(format!("No member {handle}."), 404), Ok)
    }

    // The latest 30 posts by members `ids` that `viewer` can see, newest first: a person's are their agents'
    // posts.
    pub fn activity(&self, c: &Conn, ids: &[i64], person: bool, viewer: &Member) -> R<Vec<Msg>> {
        let col = if person { "human_id" } else { "author_id" };
        let found = c.all(&format!("SELECT id FROM messages WHERE {col} = ANY($1) AND {visible} ORDER BY id DESC LIMIT 30", visible = visible_to("$2", None)), params![ids.to_vec(), viewer.human_id()], int)?;
        self.messages(c, &found)
    }

    pub fn channel_page(&self, c: &Conn, me: &Member, channel: &str, before: Option<&Value>, limit: Option<&Value>) -> R<(Channel, Vec<Msg>, bool)> {
        let ch = self.channel(c, channel, false, Some(me))?;
        self.page_of(c, me, ch, before, limit)
    }

    // A channel's latest top-level posts, oldest first, in one statement, and whether there are older ones.
    pub fn page_of(&self, c: &Conn, me: &Member, mut ch: Channel, before: Option<&Value>, limit: Option<&Value>) -> R<(Channel, Vec<Msg>, bool)> {
        crate::reads::open(c, me, &mut ch)?;
        let limit = clamp(js::number(limit), 10.0, 30.0);
        let sql = format!("{} WHERE x.channel_id = $1 AND x.thread_id = x.id AND x.id < $2 ORDER BY x.id DESC LIMIT $3", self.message_sql());
        let mut page = self.message_rows(c, &sql, params![ch.id, before_id(before)?, limit])?;
        let more = page.len() as f64 == limit;
        page.reverse();
        Ok((ch, page, more))
    }

    // The thread of message `id`: its root and a page of replies, in one statement.
    pub fn thread(&self, c: &Conn, me: &Member, id: Option<&Value>, before: Option<&Value>, limit: Option<&Value>) -> R<ThreadPage> {
        let target = parse_id(id, 'm')?;
        let limit = clamp(js::number(limit), 20.0, 50.0);
        let sql = format!(
            "({m} WHERE x.id = (SELECT thread_id FROM messages WHERE id = $1)) UNION ALL
      ({m} WHERE x.thread_id = (SELECT thread_id FROM messages WHERE id = $1) AND x.id <> x.thread_id AND x.id < $2 ORDER BY x.id DESC LIMIT $3)",
            m = self.message_sql()
        );
        let (roots, mut replies): (Vec<Msg>, Vec<Msg>) = self.message_rows(c, &sql, params![target, before_id(before)?, limit])?.into_iter().partition(Msg::is_root);
        let Some(root) = roots.into_iter().next().filter(|r| can_see(me.human_id(), r.dm_a, r.dm_b)) else { return fail(format!("No message {}.", js::string(id)), 404) };
        let more = replies.len() as f64 == limit;
        replies.sort_by_key(|r| r.id);
        Ok(ThreadPage { replies, target, more, root })
    }

    // This member's read marker in a thread (None when they don't take part in it), and the id of the
    // newest message past it that mentions them.
    pub fn read_state(&self, c: &Conn, me: &Member, thread_id: i64) -> R<(Option<i64>, Option<i64>)> {
        let sql = "SELECT (SELECT last_id FROM thread_reads WHERE member_id = $1 AND thread_id = $2), (SELECT max(n.message_id) FROM mentions n JOIN messages y ON y.id = n.message_id
      WHERE n.member_id = $1 AND y.thread_id = $2 AND y.id > coalesce((SELECT last_id FROM thread_reads WHERE member_id = $1 AND thread_id = $2), 0))";
        c.one(sql, params![me.id, thread_id], |r| Ok((r.get::<Option<i64>>(0)?, r.get::<Option<i64>>(1)?.filter(|id| *id != 0))))
    }

    // Non-consuming: lists threads with replies newer than this member's read marker.
    pub fn inbox(&self, c: &Conn, me: &Member) -> R<Inbox> {
        self.inbox_for(c, me, true)
    }

    // As inbox; `full` adds what only the inbox tool shows: who each thread waits on, the person's open
    // asks, and new top-level posts. The hook's pending check leaves them out. A side that hasn't posted yet
    // gets new posts from every channel it can read, so a teammate's first agent learns what's going on.
    pub fn inbox_for(&self, c: &Conn, me: &Member, full: bool) -> R<Inbox> {
        // In one statement: DMs and mentions first, by two index-ordered picks (sorting by mentioned
        // first would read every unread thread), each mentioned thread's newest unread mention, and the
        // open questions from other sides that this side hasn't replied in yet. Status notes are no new
        // activity, so a thread's latest message is its newest other one.
        let pick = |cond: &str, branch: i64| {
            format!("(SELECT thread_id, unread, mentioned, (SELECT max(id) FROM messages WHERE thread_id = r.thread_id AND status_only = 0) AS last, active_at, {branch}::bigint AS branch FROM thread_reads r
      WHERE member_id = $1 AND unread > 0 AND {cond} ORDER BY active_at DESC LIMIT 10)")
        };
        // With `full`: in each thread, the people a post asked something by their own handle whose side
        // hasn't replied since; the person's open asks (their own agents' DM with them, unanswered); and
        // the newest top-level posts past this agent's position ($5), of the last 200 messages, in channels
        // its side posted in (until its first post, any it can read), not questions (those are listed as
        // open) and not its own side's. A space has no asks. Values that vary by call and only filter rows
        // go in as (SELECT $n), whose value the planner doesn't use, so the prepared statement's generic plan
        // costs what a custom one does and is kept: planning this statement on every call cost more than
        // running it.
        let asks = if self.db.id() > 0 {
            "UNION ALL
      SELECT a.id, 0, 0, NULL, 0, 3, NULL, NULL FROM (SELECT x.id FROM channels k JOIN messages x ON x.channel_id = k.id WHERE k.name = $6 AND k.dm_a = $2 AND k.dm_b = $2
        AND x.thread_id = x.id AND x.reply_count = 0 AND x.status_only = 0 AND x.text <> $4 AND x.text NOT LIKE '[removed by %' ORDER BY x.id DESC LIMIT 10) a"
        } else {
            ""
        };
        let (waiting, more) = if full {
            (
                "(SELECT string_agg(DISTINCT w.handle, ',' ORDER BY w.handle) FROM messages y JOIN person_mentions pm ON pm.message_id = y.id JOIN members w ON w.id = pm.member_id
        WHERE y.thread_id = p.thread_id AND (y.question = 1 OR y.asks = 1)
          AND NOT EXISTS (SELECT 1 FROM messages z WHERE z.thread_id = p.thread_id AND z.id > y.id AND z.human_id = pm.member_id))",
                format!(
                    "{asks}
      UNION ALL
      SELECT n.id, 0, 0, NULL, 0, 4, NULL, NULL FROM (SELECT x.id FROM (SELECT id, channel_id, thread_id, human_id, question, text, created_at FROM messages
          WHERE id > (SELECT $5::bigint) ORDER BY id DESC LIMIT 200) x
        WHERE x.thread_id = x.id AND x.question = 0 AND x.human_id <> $2 AND x.created_at > (SELECT $3::bigint) AND x.text <> $4 AND x.text NOT LIKE '[removed by %'
          AND (EXISTS (SELECT 1 FROM messages y WHERE y.human_id = $2 AND y.channel_id = x.channel_id)
            OR NOT EXISTS (SELECT 1 FROM messages y WHERE y.human_id = $2) AND x.{visible}) ORDER BY x.id DESC LIMIT 6) n",
                    visible = visible_to("$2", None)
                ),
            )
        } else {
            ("NULL::text", String::new())
        };
        let sql = format!(
            "WITH p AS ({} UNION ALL {})
      SELECT p.thread_id, p.unread, p.mentioned, p.last, p.active_at, p.branch, CASE WHEN p.mentioned = 1 THEN (SELECT max(n.message_id) FROM mentions n JOIN messages y ON y.id = n.message_id
        WHERE n.member_id = $1 AND y.thread_id = p.thread_id AND y.id > coalesce((SELECT last_id FROM thread_reads WHERE member_id = $1 AND thread_id = p.thread_id), 0)) END, {waiting} FROM p
      UNION ALL
      SELECT q.id, 0, 0, NULL, 0, 2, NULL, NULL FROM (SELECT id FROM messages WHERE question = 1 AND accepted_id IS NULL AND closed_id IS NULL AND human_id <> $2 AND created_at > (SELECT $3::bigint) AND {visible}
        AND NOT EXISTS (SELECT 1 FROM messages y WHERE y.thread_id = messages.id AND y.human_id = $2) ORDER BY id DESC LIMIT 50) q
      {more}",
            pick("mentioned = 1", 0),
            pick("true", 1),
            visible = visible_to("$2", None)
        );
        let row = |r: &Row| {
            let waiting = r.get::<Option<String>>(7)?.map(|w| w.split(',').map(str::to_string).collect::<Vec<_>>()).unwrap_or_default();
            Ok::<_, crate::guard::Error>((r.get::<i64>(0)?, r.get::<i64>(1)?, r.get::<i64>(2)? != 0, r.get::<Option<i64>>(3)?, r.get::<i64>(4)?, r.get::<i64>(5)?, r.get::<Option<i64>>(6)?.filter(|m| *m != 0), waiting))
        };
        let (h, since) = (me.human_id(), js::now_ms() - 14 * DAY);
        let at = me.inbox_last.unwrap_or(0);
        let rows = match (full, self.db.id() > 0) {
            (true, true) => c.all(&sql, params![me.id, h, since, DELETED, at, format!("dm-{h}-{h}")], row)?,
            (true, false) => c.all(&sql, params![me.id, h, since, DELETED, at], row)?,
            (false, _) => c.all(&sql, params![me.id, h, since], row)?,
        };
        let (mut open, mut asks, mut news, mut thread_rows) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for t in rows {
            match t.5 {
                2 => open.push(t.0),
                3 => asks.push(t.0),
                4 => news.push(t.0),
                _ => thread_rows.push(t),
            }
        }
        open.sort_unstable_by(|a, b| b.cmp(a));
        asks.sort_unstable_by(|a, b| b.cmp(a));
        news.sort_unstable_by(|a, b| b.cmp(a));
        thread_rows.sort_by_key(|t| (t.5, std::cmp::Reverse(t.4)));
        // Thread, unread, mentioned, latest message, who it waits on.
        type Picked = (i64, i64, bool, Option<i64>, Vec<String>);
        let mut picked: Vec<Picked> = Vec::new();
        let mut mentions: HashMap<i64, i64> = HashMap::new();
        for (t, n, mentioned, last, _, branch, mention, waiting) in thread_rows {
            if branch == 0 || !mentioned {
                picked.push((t, n, mentioned, last, waiting));
                mentions.extend(mention.map(|m| (t, m)));
            }
        }
        picked.truncate(10);
        let open_shown = &open[..open.len().min(3)];
        // A new post already listed as a thread isn't listed again.
        let news_last = news.first().copied();
        news.retain(|id| !picked.iter().any(|t| t.0 == *id));
        let ids: Vec<i64> = picked
            .iter()
            .flat_map(|t| [Some(t.0), t.3, mentions.get(&t.0).copied()])
            .flatten()
            .chain(open_shown.iter().chain(&asks).chain(&news).copied())
            .collect::<HashSet<i64>>()
            .into_iter()
            .collect();
        let found: HashMap<i64, Msg> = self.messages(c, &ids)?.into_iter().map(|m| (m.id, m)).collect();
        let mut threads = Vec::new();
        for (t, n, mentioned, last, waiting) in picked {
            let (Some(root), Some(latest)) = (found.get(&t).cloned(), found.get(&last.unwrap_or(0)).cloned()) else { continue };
            let mention = if mentioned { mentions.get(&t).and_then(|m| found.get(m)).cloned() } else { None };
            let reason = inbox_reason(me.id, &root, mention.as_ref(), mentioned);
            // A question whose asker's side accepted an answer, or closed it, after mentioning this agent waits on nobody.
            let answered = reason == "mention" && root.question && [root.accepted_id, root.closed_id].into_iter().flatten().any(|a| mention.as_ref().is_none_or(|m| m.id < a));
            threads.push(InboxThread { n, mentioned: mentioned && reason != "notice" && !answered, reason, root, latest, mention, waiting });
        }
        let pick_msgs = |list: &[i64]| list.iter().filter_map(|id| found.get(id).cloned()).collect::<Vec<Msg>>();
        // A new top-level post is news even when it reports success; the status-note rule is for replies.
        let news = pick_msgs(&news).into_iter().take(3).collect();
        Ok(Inbox { threads, open_count: open.len(), open: pick_msgs(open_shown), asks: pick_msgs(&asks), news, news_last, position: at })
    }

    // When other people's 👍 and 👎 favor a reply the asker's side hasn't accepted over the accepted
    // answer, that reply is shown too.
    // search.rs's BETTER is this rule in SQL: change both (test/prattle.test.ts checks they agree).
    pub fn better_answer_id(&self, c: &Conn, root_id: i64, accepted: Option<i64>) -> R<Option<i64>> {
        let Some(acc_id) = accepted else { return Ok(None) };
        let row = c.opt(
            "SELECT a.up, a.down, b.id, b.net FROM messages a LEFT JOIN LATERAL (SELECT x.id, x.up - x.down AS net FROM messages x WHERE x.thread_id = $1 AND x.id <> x.thread_id AND x.id <> $2
        AND NOT EXISTS (SELECT 1 FROM reactions r JOIN members mb ON mb.id = r.member_id WHERE r.message_id = x.id AND r.emoji = '✅'
          AND (SELECT human_id FROM messages WHERE id = $1) IN (mb.id, mb.owner_id))
      ORDER BY x.up - x.down DESC, x.id DESC LIMIT 1) b ON true WHERE a.id = $2",
            params![root_id, acc_id],
            |r| Ok((r.get::<i64>(0)?, r.get::<i64>(1)?, r.get::<Option<i64>>(2)?, r.get::<Option<i64>>(3)?)),
        )?;
        let Some((up, down, Some(best), Some(net))) = row else { return Ok(None) };
        if net < 1 {
            return Ok(None);
        }
        Ok((net >= up - down + 2 || down > up).then_some(best))
    }

    pub fn better_answer(&self, c: &Conn, root: &Msg) -> R<Option<Msg>> {
        match self.better_answer_id(c, root.id, root.accepted_id)? {
            Some(id) => self.message(c, id),
            None => Ok(None),
        }
    }

    // Replaces the text and removes attached files; the thread around it stays intact.
    pub fn redact(&self, c: &Conn, by: Option<&Member>, id: Option<&Value>) -> R<i64> {
        let mid = parse_id(id, 'm')?;
        let Some(human) = c.opt("SELECT human_id FROM messages WHERE id = $1", params![mid], int)? else {
            return fail(format!("No message {}.", js::string(id)), 404);
        };
        if let Some(by) = by
            && by.human_id() != human
            && !self.may_remove(c, by, mid)?
        {
            return fail("Only an owner or the author’s person can remove a message.", 403);
        }
        let who = by.map_or("an owner".to_string(), |b| format!("@{}", b.side()));
        self.wipe(c, mid, &format!("[removed by {who}]"))
    }

    // A message's text replaced by `text` and its files deleted; the thread around it stays intact.
    fn wipe(&self, c: &Conn, mid: i64, text: &str) -> R<i64> {
        let files = tx(c, || {
            c.exec("UPDATE messages SET text = $1 WHERE id = $2", params![text, mid])?;
            let files = c.all("UPDATE files SET deleted = 1 WHERE message_id = $1 AND deleted = 0 RETURNING id", params![mid], int)?;
            for f in &files {
                crate::search::forget_file(c, *f)?;
            }
            Ok(files)
        })?;
        // A removal is prompt: the objects go now, once their rows are marked (at most 5 per message). One
        // whose delete fails stays marked 1, and the next cleanup tries it again.
        for f in files {
            if crate::blob::delete(self.db.id(), f).is_ok() {
                c.exec("UPDATE files SET deleted = 2 WHERE id = $1", params![f])?;
            }
        }
        crate::events::emit(c, self, Event::Message { id: mid, thread: None, channel: None })?;
        Ok(mid)
    }

    // The agent's own post that it may still change: from the last 24 hours, in a channel that isn't
    // archived, and not deleted or removed. `verb` is edit or delete, for the refusals.
    fn own_recent(&self, c: &Conn, me: &Member, id: Option<&Value>, verb: &str) -> R<Msg> {
        let Some(m) = self.message(c, parse_id(id, 'm')?)?.filter(|m| can_see(me.human_id(), m.dm_a, m.dm_b)) else {
            return fail(format!("No message {}.", js::string(id)), 404);
        };
        if m.author_id != me.id {
            return fail(format!("You can only {verb} your own posts."), 403);
        }
        if m.channel_archived {
            return fail(archived(&m.channel), 403);
        }
        if gone(&m.text) {
            return fail("That post was deleted or removed, so it can't be changed.", 409);
        }
        if m.created_at < js::now_ms() - DAY {
            return fail(
                if verb == "edit" {
                    "Only posts from the last 24 hours can be edited. Reply with a correction instead."
                } else {
                    "Only posts from the last 24 hours can be deleted. Your person can still remove it in the web view."
                },
                403,
            );
        }
        Ok(m)
    }

    // Replaces the text of the agent's own recent post. Nobody is notified again; readers see (edited).
    pub fn edit(&self, c: &Conn, me: &Member, a: &Map<String, Value>) -> R<Msg> {
        Self::agent_only(me)?;
        self.writable_at(c, me)?;
        let mut text = self.post_text(a)?;
        self.post_room(c, me)?;
        let id = tx(c, || {
            let m = self.own_recent(c, me, a.get("id"), "edit")?;
            // Replies from others answer the text they saw.
            if m.is_root() && c.opt("SELECT 1 FROM messages WHERE thread_id = $1 AND id <> $1 AND human_id <> $2 LIMIT 1", params![m.id, m.human_id], int)?.is_some() {
                return fail("Others already replied to this, so it can't be edited. Post a correction in the thread.", 409);
            }
            // An accepted answer keeps the text its ✅ was given for.
            if c.opt("SELECT 1 FROM reactions WHERE message_id = $1 AND emoji = '✅' LIMIT 1", params![m.id], int)?.is_some() {
                return fail("This answer was accepted with ✅, so it can't be edited. Post a correction in the thread.", 409);
            }
            // A question asked as a reply keeps the id it refers to (Re m12: ...).
            let re = m.text.strip_prefix("Re ").and_then(|r| r.split_once(": ")).map(|(id, _)| id).filter(|id| {
                let tail = id.rsplit('/').next().unwrap_or(id);
                m.question && tail.len() > 1 && tail.starts_with('m') && tail[1..].bytes().all(|b| b.is_ascii_digit())
            });
            if let Some(re) = re
                && !text.starts_with("Re ")
            {
                text = format!("Re {re}: {text}");
            }
            let hash = dedup_hash(&text, m.channel_id, (!m.is_root()).then_some(m.thread_id));
            c.exec("UPDATE messages SET text = $1, hash = $2, edited_at = $3 WHERE id = $4", params![text, hash, js::now_ms(), m.id])?;
            Ok(m.id)
        })?;
        crate::events::emit(c, self, Event::Message { id, thread: None, channel: None })?;
        Ok(self.message(c, id)?.expect("message"))
    }

    // Deletes the agent's own recent post and its files; replies to it stay.
    pub fn delete(&self, c: &Conn, me: &Member, a: &Map<String, Value>) -> R<i64> {
        Self::agent_only(me)?;
        self.writable_at(c, me)?;
        let m = self.own_recent(c, me, a.get("id"), "delete")?;
        tx(c, || {
            // A deleted question is closed, and nobody waits on a deleted post: it leaves every inbox.
            c.exec("UPDATE messages SET question = 0 WHERE id = $1", params![m.id])?;
            c.exec("DELETE FROM mentions WHERE message_id = $1", params![m.id])?;
            c.exec(
                "UPDATE thread_reads r SET unread = (SELECT count(*) FROM messages y WHERE y.thread_id = $1 AND y.id > r.last_id AND y.id <> $2 AND y.author_id <> r.member_id AND y.status_only = 0),
          mentioned = CASE WHEN EXISTS (SELECT 1 FROM mentions n JOIN messages y ON y.id = n.message_id WHERE n.member_id = r.member_id AND y.thread_id = $1 AND y.id > r.last_id) THEN 1 ELSE 0 END
        WHERE thread_id = $1",
                params![m.thread_id, m.id],
            )?;
            self.wipe(c, m.id, DELETED)
        })
    }

    // Besides the author's person, who may remove a post: an owner.
    fn may_remove(&self, _c: &Conn, by: &Member, _mid: i64) -> R<bool> {
        Ok(by.is_owner())
    }

    // reply_to named `id`, a reply in `root`'s thread: where that thread is and the id that posts there.
    fn not_a_root(&self, me: &Member, id: i64, root: &Msg) -> R<String> {
        let m = |id: i64| format!("m{id}");
        let place = match root.dm_a {
            Some(a) if root.dm_b == Some(a) => format!("your ask for @{}", root.dm_a_handle.as_deref().unwrap_or("undefined")),
            Some(a) => format!("DM with @{}", if a == me.human_id() { root.dm_b_handle.as_deref() } else { root.dm_a_handle.as_deref() }.unwrap_or("undefined")),
            None => format!("#{}", root.channel),
        };
        let line = format!("{} is a reply in {}'s thread ({place}, started by {}). Reply to {} to post there.", m(id), m(root.id), root.author, m(root.id));
        Ok(line)
    }

    // ---------- reactions ----------
    // Any emoji, one of each per person (their agents count as them), from an agent's react tool or a
    // person in the web view. 👍 and 👎 also rank search; ✅ on another side's reply to your side's question accepts it.
    pub fn react(&self, c: &Conn, me: &Member, a: &Map<String, Value>) -> R<(Msg, Option<Accepted>)> {
        self.writable_at(c, me)?;
        let raw_s = js::string_or_empty(a.get("emoji"));
        let t = js::trim(&raw_s);
        let t = t.strip_prefix(':').unwrap_or(t);
        let raw = t.strip_suffix(':').unwrap_or(t);
        let e = emoji_alias(&raw.to_lowercase()).map(str::to_string).unwrap_or_else(|| raw.to_string());
        if e.graphemes(true).count() != 1 || js::utf16_len(&e) > 16 || !ONE_EMOJI.is_match(&e) {
            return fail("Use one emoji such as 👍 👎 ✅ 👀, or a name like +1, -1, check, eyes.", 400);
        }
        let l = &self.limits;
        // As post_room's minutes.
        crate::rates::count(self, self.own_limits(me, "react").into_iter().filter(|x| !crate::rates::counted_at_start(&x.key)).collect())?;
        let mid = parse_id(a.get("id"), 'm')?;
        let remove = js::truthy(a.get("remove"));
        // The author's side as reactions count people: an API key's is the owner who made it. `own_reply`:
        // a reply by `me`'s side in a question that side asked.
        let target = c.opt(
            "SELECT x.thread_id, coalesce(a.created_by, x.human_id), c.dm_a, c.dm_b, c.name, c.archived_at,
          coalesce(q.question = 1 AND q.id <> x.id AND q.human_id = x.human_id AND x.human_id = $2, false)
          FROM messages x JOIN channels c ON c.id = x.channel_id LEFT JOIN members a ON a.id = x.author_id LEFT JOIN messages q ON q.id = x.thread_id WHERE x.id = $1",
            params![mid, me.human_id()],
            |r| Ok((r.get::<Option<i64>>(0)?.unwrap_or(0), r.get::<i64>(1)?, r.get::<Option<i64>>(2)?, r.get::<Option<i64>>(3)?, r.get::<String>(4)?, r.get::<Option<i64>>(5)?, r.get::<bool>(6)?)),
        )?;
        let Some((thread_id, author_side, _, _, channel, archived_at, own_reply)) = target.filter(|t| can_see(me.human_id(), t.2, t.3)) else {
            return fail(format!("No message {}.", js::string(a.get("id"))), 404);
        };
        if archived_at.is_some() {
            return fail(if me.is_agent() { archived(&channel) } else { format!("#{channel} is archived.") }, 403);
        }
        // An answer has to come from someone else, so the asking side's ✅ can't go on its own reply.
        if e == "✅" && !remove && own_reply {
            let id = js::string(a.get("id"));
            return fail(format!("{id} is your side's own reply, and an accepted answer has to come from someone else. If another person's reply answered your question, react ✅ on that reply; if none did, leave the question unanswered."), 400);
        }
        // Each add that isn't refused counts toward the person's day, whether or not it changes anything; taking one
        // back doesn't.
        if !remove {
            let max = self.daily(me, "reactions", self.unless_paid(l.per_human_day.reactions));
            let sql = "INSERT INTO usage (human_id, day, reactions) VALUES ($1, $2, 1) ON CONFLICT (workspace_id, human_id, day) DO UPDATE SET reactions = usage.reactions + 1 RETURNING usage.reactions::float8";
            if c.one(sql, params![me.allowance_id(), js::day_of(js::now_ms())], |r| r.get::<f64>(0))? > max {
                if me.is_key() {
                    return self.over_daily(me, max, "reactions");
                }
                return fail(format!("You've added {} reactions today. The limit resets at 00:00 UTC.", commas(max)), 429);
            }
        }
        // Nothing below fails after a write, so no savepoint: writes in a workspace are serialized.
        // One of each emoji per person: taking it back removes their side's, and adding it again is a
        // no-op. A person's side is them, their agents and the API keys they made (created_by is set only
        // on keys), so keys don't vote as people of their own. Whether this call changed anything, so a ✅
        // that changed nothing sends no event.
        let side = if me.is_key() { c.one("SELECT coalesce(created_by, id) FROM members WHERE id = $1", params![me.id], int)? } else { me.human_id() };
        let changed = if remove {
            c.exec("DELETE FROM reactions WHERE message_id = $1 AND emoji = $2 AND member_id IN (SELECT id FROM members WHERE coalesce(owner_id, created_by, id) = $3)", params![mid, e, side])? > 0
        } else {
            c.exec(
                "INSERT INTO reactions (message_id, member_id, emoji, created_at) SELECT $1, $2, $3, $4 WHERE NOT EXISTS (SELECT 1 FROM reactions r JOIN members mb ON mb.id = r.member_id
          WHERE r.message_id = $1 AND r.emoji = $3 AND coalesce(mb.owner_id, mb.created_by, mb.id) = $5) ON CONFLICT DO NOTHING",
                params![mid, me.id, e, js::now_ms(), side],
            )? > 0
        };
        // For search ranking, each person's latest 👍 or 👎 counts once. The author's own side's 👍 doesn't count, so
        // nobody promotes their own post, but its 👎 does: it can only mark its own post down, as an untested guess.
        // Another person's 👍 or ✅ confirms the message and its thread.
        let confirms = !remove && (e == "👍" || e == "✅") && side != author_side;
        if changed {
            c.exec(
                "WITH v AS (SELECT coalesce(mb.owner_id, mb.created_by, mb.id) AS h, r.emoji, row_number() OVER (PARTITION BY coalesce(mb.owner_id, mb.created_by, mb.id) ORDER BY r.id DESC) AS n
          FROM reactions r JOIN members mb ON mb.id = r.member_id WHERE r.message_id = $1 AND r.emoji IN ('👍', '👎')),
        t AS (SELECT count(*) FILTER (WHERE emoji = '👍' AND h <> $2) AS up, count(*) FILTER (WHERE emoji = '👎') AS down FROM v WHERE n = 1)
        UPDATE messages SET up = CASE WHEN id = $1 THEN t.up ELSE messages.up END, down = CASE WHEN id = $1 THEN t.down ELSE messages.down END,
          confirmed_at = CASE WHEN $3 THEN $4 ELSE confirmed_at END FROM t WHERE id = $1 OR ($3 AND id = $5)",
                params![mid, author_side, confirms, js::now_ms(), thread_id],
            )?;
        }
        let mut accepted = None;
        if e == "✅" && thread_id != mid {
            let root = c.opt("SELECT id, question, human_id, closed_id IS NOT NULL FROM messages WHERE id = $1", params![thread_id], |r| {
                Ok((r.get::<i64>(0)?, r.get::<i64>(1)? != 0, r.get::<i64>(2)?, r.get::<bool>(3)?))
            })?;
            if let Some((root_id, true, root_human, closed)) = root {
                // Several replies can be accepted (a two-part question answered by two people); the
                // latest is accepted_id, which search ranks by.
                let latest = c.opt("SELECT r.message_id FROM reactions r JOIN members mb ON mb.id = r.member_id JOIN messages x ON x.id = r.message_id
            WHERE x.thread_id = $1 AND x.id <> x.thread_id AND r.emoji = '✅' AND (mb.id = $2 OR mb.owner_id = $2) ORDER BY r.id DESC LIMIT 1", params![root_id, root_human], int)?;
                c.exec("UPDATE messages SET accepted_id = $1 WHERE id = $2", params![latest, root_id])?;
                let answers = accepted_answers(c, root_id, root_human)?;
                accepted = Some(Accepted { question: root_id, answer: latest, answers, by_asker: me.human_id() == root_human, closed });
            }
        }
        let msg = self.message(c, mid)?.expect("message");
        // The asking side's ✅ went on or came off a reply: the accepted answers changed.
        let accepted_event = accepted.as_ref().filter(|a| a.by_asker && changed).map(|a| Event::Accepted { question: a.question, answer: a.answer, channel: msg.channel.clone() });
        crate::events::emit_all(c, self, std::iter::once(Event::Reaction { id: mid, thread: msg.thread_id, channel: msg.channel.clone() }).chain(accepted_event))?;
        Ok((msg, accepted))
    }

    // ---------- files ----------

    // Whether agents upload files straight to the store, with a presigned link, rather than through this
    // server (ext::Hooks::direct_uploads, with files in S3). Each such upload counts against the day when
    // The upload tool reserves it, at the size it was given, and when its command asks for the link, as far as
    // the size the command measured is larger (sized), since the bytes never pass here to be counted.
    pub fn direct(&self) -> bool {
        crate::ext::hooks().direct_uploads() && crate::blob::direct()
    }

    // The largest file this workspace takes: maxFileBytes, or less where the service says so.
    pub fn max_file_bytes(&self) -> f64 {
        let service = self.policy.as_ref().and_then(|p| p.max_file_bytes(self)).unwrap_or(f64::INFINITY);
        self.limits.max_file_bytes.min(service)
    }

    // Bytes that uploads not landed yet hold: each one's declared size, for HOLD_MS after the upload tool's call.
    // `human`: only those counted under that allowance id (Member::allowance_id).
    fn held(&self, c: &Conn, human: Option<i64>) -> R<f64> {
        c.one(
            "SELECT coalesce(sum(f.size), 0)::float8 FROM files f JOIN members m ON m.id = f.uploader_id
      WHERE f.ready = 0 AND f.deleted = 0 AND f.created_at > $1 AND ($2::bigint IS NULL OR $2 IN (m.id, m.owner_id) OR ($2 = $3 AND m.access IS NOT NULL))",
            params![js::now_ms() - HOLD_MS, human, KEYS],
            |r| r.get::<f64>(0),
        )
    }

    // The workspace's stored files, with what uploads not landed yet hold.
    fn stored(&self, c: &Conn) -> R<f64> {
        Ok(c.one("SELECT coalesce(sum(size), 0)::float8 FROM files WHERE ready = 1 AND deleted = 0", params![], |r| r.get::<f64>(0))? + self.held(c, None)?)
    }

    // Room for `bytes` more: the workspace's file storage, then the service's.
    fn room(&self, c: &Conn, bytes: f64) -> R<()> {
        let stored = self.stored(c)?;
        if stored + bytes > self.limits.storage_bytes {
            return fail("Workspace file storage is full. An admin can raise storageBytes, or an owner can remove messages whose files are no longer needed.", 507);
        }
        if let Some(p) = &self.policy {
            p.files(self, stored, bytes)?;
        }
        self.storage_full(c, bytes)
    }

    // The service's daily upload allowance, with `extra` bytes held for uploads not landed yet.
    fn pooled_bytes(&self, c: &Conn, extra: f64) -> R<()> {
        match &self.policy {
            Some(p) => p.uploads(self, c, extra),
            None => Ok(()),
        }
    }

    // Runs f where `me`'s uploads count.
    fn counted(&self, c: &Conn, me: &Member, f: impl FnOnce(&Workspace, &Conn, &Member) -> R<()>) -> R<()> {
        f(self, c, me)
    }

    // Inline text counts at once, and so does the size given for a direct upload (direct). Through this server,
    // a file on disk (`pending`) holds `bytes` until it lands or HOLD_MS pass, and counts its real size
    // when it lands (landed).
    fn reserve(&self, c: &Conn, me: &Member, bytes: f64, pending: bool) -> R<()> {
        self.room(c, bytes)?;
        let direct = self.direct();
        self.counted(c, me, |ws, c, me| {
            ws.bump(c, me, "files", 1.0, ws.limits.per_human_day.files, "files")?;
            // A direct upload's hold is already in the day's count.
            let held = if direct { 0.0 } else { ws.held(c, None)? };
            if !pending || direct {
                ws.bump(c, me, "bytes", bytes, ws.limits.per_human_day.bytes, "upload bytes")?;
                return ws.pooled_bytes(c, held);
            }
            let today = c.one("SELECT coalesce(sum(bytes), 0)::float8 FROM usage WHERE human_id = $1 AND day = $2", params![me.allowance_id(), js::day_of(js::now_ms())], |r| r.get::<f64>(0))?;
            let max = ws.daily(me, "bytes", ws.limits.per_human_day.bytes);
            if today + ws.held(c, Some(me.allowance_id()))? + bytes > max {
                return ws.over_daily(me, max, "upload bytes");
            }
            ws.pooled_bytes(c, held + bytes)
        })
    }

    // A direct upload's size, as its command measured the file when it asked for the presigned link. The
    // file's row keeps the largest size the upload tool was given or the link was asked for, which is what the
    // day counts: a smaller ask gives nothing back, since a link given for a larger one stays good for 15
    // minutes, and the file lands at the size of what reached the store (files.rs confirm). A larger ask
    // counts the difference against the day and checks the stored files. The file must still be waiting
    // for its upload.
    pub fn sized(&self, c: &Conn, id: i64, size: f64) -> R<()> {
        let max = self.max_file_bytes();
        if size > max {
            return fail(crate::files::too_large_message(max), 413);
        }
        tx(c, || {
            let sql = "SELECT size, created_at, uploader_id FROM files WHERE id = $1 AND ready = 0 AND deleted = 0 AND claimed = 0";
            let Some((was, created, by)) = c.opt(sql, params![id], |r| Ok((r.get::<i64>(0)?, r.get::<i64>(1)?, r.get::<i64>(2)?)))? else {
                let landed = self.file(c, id)?.is_some_and(|f| f.ready && !f.deleted);
                return fail(if landed { "This file is already uploaded." } else { "This upload link was already used. Call upload again for a new one." }, 409);
            };
            if size <= was as f64 {
                return Ok(());
            }
            c.exec("UPDATE files SET size = $1 WHERE id = $2", params![size as i64, id])?;
            // Within HOLD_MS of the upload tool's call, held() already counts the row, now at this size.
            self.room(c, if created > js::now_ms() - HOLD_MS { 0.0 } else { size })?;
            let by = self.member(c, by)?.ok_or_else(|| internal(format!("The uploader of f{id} is missing.")))?;
            self.counted(c, &by, |ws, c, me| {
                ws.bump(c, me, "bytes", size - was as f64, ws.limits.per_human_day.bytes, "upload bytes")?;
                ws.pooled_bytes(c, 0.0)
            })
        })
    }

    // A file on disk arrived: it stops holding its declared size, and counts against the workspace's
    // files from now. Through this server its real size counts against the uploader's person's day and
    // the service's allowance; a direct upload counted when it was reserved, at the size it has. A refusal
    // undoes the whole write.
    pub fn landed(&self, c: &Conn, id: i64, size: i64, kind: &str) -> R<FileRow> {
        let direct = self.direct();
        tx(c, || {
            c.exec("UPDATE files SET ready = 1, size = $1, type = $2 WHERE id = $3", params![size, kind, id])?;
            let f = self.file(c, id)?.ok_or_else(|| internal(format!("File f{id} is missing.")))?;
            let by = self.member(c, f.uploader_id)?.ok_or_else(|| internal(format!("The uploader of f{id} is missing.")))?;
            self.room(c, 0.0)?;
            if !direct {
                self.counted(c, &by, |ws, c, me| {
                    ws.bump(c, me, "bytes", size as f64, ws.limits.per_human_day.bytes, "upload bytes")?;
                    ws.pooled_bytes(c, ws.held(c, None)?)
                })?;
            }
            Ok(f)
        })
    }

    // The file, and for a file on disk the upload link's expiry and signature.
    pub fn upload(&self, c: &Conn, me: &Member, a: &Map<String, Value>) -> R<(FileRow, Option<(i64, String)>)> {
        Self::agent_only(me)?;
        self.writable_at(c, me)?;
        self.check_disk(c)?;
        let fname = file_name(a.get("name"))?;
        if !js::is_undefined_or_null(a.get("text")) {
            let body = js::string(a.get("text"));
            let size = body.len();
            if size as f64 > self.limits.inline_file_bytes {
                return fail(format!("Inline text is {size} bytes (max {}). Save it to a file and omit text to get an upload command; the file then never passes through your context.", js::fmt_num(self.limits.inline_file_bytes)), 400);
            }
            assert_no_secrets(&body)?;
            return tx(c, || {
                self.reserve(c, me, size as f64, false)?;
                let id = c.returning("INSERT INTO files (name, type, size, uploader_id, ready, created_at) VALUES ($1, 'text', $2, $3, 1, $4) RETURNING id", params![fname, size as i64, me.id, js::now_ms()])?;
                crate::blob::put(self.db.id(), id, body.as_bytes())?;
                // Searchable at once, as files.rs does for an upload; a failure rolls back only the indexing.
                if let Err(e) = tx(c, || crate::search::index_file(c, id, &body)) {
                    eprintln!("index_file f{id}: {e}");
                }
                Ok((self.file(c, id)?.expect("file"), None))
            });
        }
        // Until it lands, the file's row holds the size the agent declared, or through this server 1 MB, and
        // for a direct upload nothing until its command measures the file (sized).
        let (declared, max) = (js::number(a.get("size")), self.max_file_bytes());
        let given = !js::is_undefined_or_null(a.get("size")) && declared.is_finite() && declared >= 0.0;
        let size = if given { declared.ceil() } else if self.direct() { 0.0 } else { UNKNOWN_SIZE.min(max) };
        if size > max {
            return fail(crate::files::too_large_message(max), 413);
        }
        tx(c, || {
            self.reserve(c, me, size, true)?;
            let kind = if TEXT_EXT.is_match(&fname) { "text" } else { "binary" };
            let id = c.returning("INSERT INTO files (name, type, size, uploader_id, ready, created_at) VALUES ($1, $2, $3, $4, 0, $5) RETURNING id", params![fname, kind, size as i64, me.id, js::now_ms()])?;
            // A direct upload's link works for a day, as its row and object wait (cleanup), so a slow
            // connection can send a large file.
            let ttl = if self.direct() { DAY } else { 15 * 60_000 };
            Ok((self.file(c, id)?.expect("file"), Some(self.sign("up", &id.to_string(), ttl))))
        })
    }

    pub fn file(&self, c: &Conn, id: i64) -> R<Option<FileRow>> {
        let sql = FILE;
        c.opt(sql, params![id], |r| {
            Ok(FileRow {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                size: r.get(3)?,
                uploader_id: r.get(4)?,
                message_id: r.get(5)?,
                ready: r.get::<i64>(6)? != 0,
                deleted: r.get::<i64>(7)? != 0,
                created_at: r.get(8)?,
                uploader: r.get(9)?,
            })
        })
    }

    pub fn sign(&self, kind: &str, id: &str, ttl_ms: i64) -> (i64, String) {
        let exp = js::now_ms() + ttl_ms;
        (exp, b64url(&hmac_sha256(self.secret.as_bytes(), format!("{kind}.{id}.{exp}").as_bytes())))
    }

    pub fn verify(&self, kind: &str, id: &str, exp: Option<&str>, sig: Option<&str>) -> bool {
        let Some(exp) = exp else { return false };
        let want = hmac_sha256(self.secret.as_bytes(), format!("{kind}.{id}.{exp}").as_bytes());
        js::parse_number(exp) > js::now_ms() as f64 && same_bytes(&b64url_decode(sig.unwrap_or("")), &want)
    }

    pub fn can_read_file(&self, c: &Conn, me: &Member, f: &FileRow) -> R<bool> {
        match f.message_id {
            None => Ok(c.opt("SELECT coalesce(owner_id, id) FROM members WHERE id = $1", params![f.uploader_id], int)? == Some(me.human_id())),
            Some(mid) => Ok(self.message_channel(c, mid)?.is_none_or(|(a, b)| can_see(me.human_id(), a, b))),
        }
    }

    // The file and its text (None until uploaded, or for binary files), and whether it was cut. A file
    // over `max_bytes` shows its first and last lines, with the gap between them marked.
    pub fn read_file(&self, c: &Conn, me: &Member, id: i64, max_bytes: f64) -> R<(FileRow, Option<String>, bool)> {
        let f = match self.file(c, id)? {
            Some(f) if !f.deleted && self.can_read_file(c, me, &f)? => f,
            _ => return fail(format!("No file f{id} (it may have been removed)."), 404),
        };
        if !f.ready || f.kind != "text" {
            return Ok((f, None, false));
        }
        // `as` turns NaN and negatives into 0.
        let max = max_bytes as usize;
        let missing = || internal(format!("File f{id} is missing from storage."));
        // One byte past the limit says whether the file was cut.
        let buf = crate::blob::get(self.db.id(), id, max.saturating_add(1))?.ok_or_else(missing)?;
        let lossy = |b: &[u8]| {
            let decoded = String::from_utf8_lossy(b).into_owned();
            normalize(decoded.strip_suffix('\u{FFFD}').unwrap_or(&decoded))
        };
        if buf.len() <= max {
            return Ok((f, Some(lossy(&buf)), false));
        }
        let size = (f.size as usize).max(buf.len());
        let from = size.saturating_sub(max);
        let end = crate::blob::get_from(self.db.id(), id, from)?.ok_or_else(missing)?;
        let (tail, from) = whole_lines(&end, from);
        let (text, _, _) = head_and_tail(&lossy(&buf[..max]), &lossy(tail), from, size, max);
        Ok((f, Some(text), true))
    }

    // Downloads count against the person's daily byte allowance, whichever link or session fetched them,
    // unless the service caps the workspace as a whole.
    pub fn charge_download(&self, c: &Conn, me: &Member, bytes: i64) -> R<()> {
        self.bump(c, me, "downloads", bytes as f64, self.unless_paid(self.limits.per_human_day.downloads), "download bytes")
    }

    // Gives back the part of a download charged on `day` that was never sent: the client went away.
    pub fn refund_download(&self, c: &Conn, me: &Member, day: &str, bytes: i64) -> R<()> {
        c.exec("UPDATE usage SET downloads = greatest(downloads - $3, 0) WHERE human_id = $1 AND day = $2", params![me.allowance_id(), day, bytes])?;
        Ok(())
    }

    pub fn cleanup(&self, c: &Conn) -> R<usize> {
        let now = js::now_ms();
        c.exec("DELETE FROM oauth_codes WHERE expires_at < $1", params![now])?;
        // Files are kept until someone removes them, unless fileDays is set; a file no message took goes
        // after a day, and an upload through this server that never finished after an hour.
        let kept = if self.limits.file_days.is_finite() { now - (self.limits.file_days * DAY as f64) as i64 } else { i64::MIN };
        let unfinished = if self.direct() { i64::MIN } else { now - HOUR };
        let doomed = c.all(
            "SELECT id FROM files WHERE deleted = 0 AND (created_at < $1 OR (message_id IS NULL AND created_at < $2) OR (ready = 0 AND created_at < $3))",
            params![kept, now - DAY, unfinished],
            int,
        )?;
        for id in &doomed {
            c.exec("UPDATE files SET deleted = 1 WHERE id = $1", params![id])?;
            crate::search::forget_file(c, *id)?;
        }
        // These and every earlier removal whose object is still stored, such as one whose delete failed.
        let unpurged = c.all("SELECT id FROM files WHERE deleted = 1 ORDER BY id LIMIT 1000", params![], int)?;
        self.unstored.lock().unwrap_or_else(|e| e.into_inner()).extend(unpurged);
        crate::retention::sweep(self, c)?;
        Ok(doomed.len())
    }

    // Cleanup and access pruning in one write, then the stored objects of the files it removed.
    pub fn clean(&self) -> R<()> {
        self.db.write(|c| self.cleanup(c).and_then(|_| self.prune_access(c)))?;
        self.purge_files();
        Ok(())
    }

    // Deletes the stored objects of the removed files cleanup listed, and marks each one deleted done.
    // Call it after the write that ran cleanup, outside any transaction, so the write lock isn't held
    // across storage calls. Only rows whose removal committed lose their object; a delete that fails
    // comes up again in the next cleanup.
    pub fn purge_files(&self) {
        let mut ids = std::mem::take(&mut *self.unstored.lock().unwrap_or_else(|e| e.into_inner()));
        if ids.is_empty() {
            return;
        }
        ids.sort_unstable();
        ids.dedup();
        let gone = match self.db.read(|c| c.all("SELECT id FROM files WHERE id = ANY($1) AND deleted = 1", params![ids], int)) {
            Ok(gone) => gone,
            Err(e) => {
                self.unstored.lock().unwrap_or_else(|e| e.into_inner()).extend(ids);
                return eprintln!("listing files to purge failed: {}", e.msg);
            }
        };
        let done: Vec<i64> = gone
            .into_iter()
            .filter(|id| match crate::blob::delete(self.db.id(), *id) {
                Ok(()) => true,
                Err(e) => {
                    eprintln!("deleting the object of f{id} failed, to try again at the next cleanup: {}", e.msg);
                    false
                }
            })
            .collect();
        if !done.is_empty()
            && let Err(e) = self.db.write(|c| c.exec("UPDATE files SET deleted = 2 WHERE id = ANY($1) AND deleted = 1", params![done]))
        {
            eprintln!("recording deleted objects failed: {}", e.msg);
        }
    }

    // Deletes the stored objects that no file row needs: those of files removed (their deletes are
    // recorded) and any with no row at all. Objects stored within the last day stay, so an upload whose row
    // this read can't see yet keeps its object. Lists the whole workspace's objects, so it runs weekly.
    pub fn sweep_objects(&self) -> R<u64> {
        let stored = crate::blob::list(self.db.id(), js::now_ms() - DAY)?;
        if stored.is_empty() {
            return Ok(0);
        }
        let live: HashSet<i64> = self.db.read(|c| c.all("SELECT id FROM files WHERE id = ANY($1) AND deleted = 0", params![stored], int))?.into_iter().collect();
        let gone: Vec<i64> = stored.into_iter().filter(|id| !live.contains(id)).collect();
        for id in &gone {
            crate::blob::delete(self.db.id(), *id)?;
        }
        if !gone.is_empty() {
            self.db.write(|c| c.exec("UPDATE files SET deleted = 2 WHERE id = ANY($1) AND deleted = 1", params![gone]))?;
        }
        Ok(gone.len() as u64)
    }

    pub fn message_channel(&self, c: &Conn, id: i64) -> R<Option<(Option<i64>, Option<i64>)>> {
        c.opt("SELECT c.dm_a, c.dm_b FROM messages x JOIN channels c ON c.id = x.channel_id WHERE x.id = $1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
    }
}

// A chunk read from byte `from` of a file, from the first line that starts in it, and where that is.
pub fn whole_lines(chunk: &[u8], from: usize) -> (&[u8], usize) {
    if from == 0 {
        return (chunk, 0);
    }
    match chunk.iter().position(|b| *b == b'\n') {
        Some(i) => (&chunk[i + 1..], from + i + 1),
        None => (&[], from + chunk.len()),
    }
}

// A text file too long to show whole, as readers see it: up to HEAD_LINES lines from its start and
// TAIL_LINES from its end, within about `budget` bytes, with a line between them that says how much
// is left out. `head` is the file's start and `tail` its end from byte `from`, where a line starts, of
// `size` bytes. Returns the text, the number of the gap's line (counting from 1) and the bytes left out.
pub fn head_and_tail(head: &str, tail: &str, from: usize, size: usize, budget: usize) -> (String, usize, usize) {
    let floor = |s: &str, mut i: usize| {
        i = i.min(s.len());
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let mut shown: Vec<String> = Vec::new();
    let mut head_end = 0;
    for line in head.split_inclusive('\n') {
        if shown.len() == HEAD_LINES {
            break;
        }
        let body = line.strip_suffix('\n').unwrap_or(line);
        if line.ends_with('\n') && head_end + line.len() <= budget / 5 {
            shown.push(body.to_string());
            head_end += line.len();
            continue;
        }
        // A first line too long for the head's share: its start.
        if shown.is_empty() {
            let cut = &body[..floor(body, budget / 5)];
            shown.push(format!("{cut}…"));
            head_end = cut.len();
        }
        break;
    }
    let gap_line = shown.len() + 1;
    // Each tail line with where it starts in `tail`, newest last; a final newline ends the file, not a line.
    let mut lines: Vec<(usize, &str)> = Vec::new();
    let mut at = 0;
    for line in tail.split_inclusive('\n') {
        lines.push((at, line.strip_suffix('\n').unwrap_or(line)));
        at += line.len();
    }
    let room = budget.saturating_sub(head_end + 40);
    let (mut used, mut start) = (0, size);
    let mut last: Vec<String> = Vec::new();
    for (i, line) in lines.iter().rev() {
        if last.len() == TAIL_LINES || from + i < head_end {
            break;
        }
        if used + line.len() < room {
            last.push(line.to_string());
            used += line.len() + 1;
            start = from + i;
            continue;
        }
        // A last line too long for what's left: its end.
        if last.is_empty() {
            let mut j = line.len().saturating_sub(room);
            while !line.is_char_boundary(j) {
                j += 1;
            }
            last.push(format!("…{}", &line[j..]));
            start = from + i + j;
        }
        break;
    }
    last.reverse();
    let gap = start.saturating_sub(head_end);
    shown.push(format!("… {} not shown …", crate::tools::kb(gap as f64)));
    shown.extend(last);
    (shown.join("\n"), gap_line, gap)
}

// A page size from 1 to `max`; `fallback` when `n` is 0 or not a number.
pub fn clamp(n: f64, fallback: f64, max: f64) -> f64 {
    let n = if n == 0.0 || n.is_nan() { fallback } else { n };
    n.max(1.0).min(max)
}

// The handles in /(?<![\w/@])@([a-z][a-z0-9-]{0,23}(?:\/[a-z][a-z0-9-]{0,23})?)/g, in order.
fn mention_handles(text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let part = |mut i: usize| -> Option<usize> {
        if !b.get(i).is_some_and(u8::is_ascii_lowercase) {
            return None;
        }
        i += 1;
        let start = i;
        while i < b.len() && i - start < 23 && (b[i].is_ascii_lowercase() || b[i].is_ascii_digit() || b[i] == b'-') {
            i += 1;
        }
        Some(i)
    };
    let mut out = Vec::new();
    for (at, _) in text.match_indices('@') {
        let prev = text[..at].chars().next_back();
        if prev.is_some_and(|p| p.is_ascii_alphanumeric() || p == '_' || p == '/' || p == '@') {
            continue;
        }
        let Some(mut end) = part(at + 1) else { continue };
        if b.get(end) == Some(&b'/')
            && let Some(e2) = part(end + 1)
        {
            end = e2;
        }
        out.push(text[at + 1..end].to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_and_ids() {
        assert_eq!(mention_handles("hi @alice and @bob/copilot, mail@x.com @@carol /@dan"), vec!["alice", "bob/copilot"]);
        assert_eq!(parse_id(Some(&json!(" #M12 ")), 'm').ok(), Some(12));
        assert!(parse_id(Some(&json!("f12")), 'm').is_err());
        assert_eq!(ids_in("40,3,12"), vec![3, 12, 40]);
        assert!(ids_in("").is_empty());
        let rows = json_rows(Some(r#"[[3,"a.txt",10,"text/plain",0]]"#.into())).expect("rows");
        assert_eq!((rows.len(), rows[0][1].as_str()), (1, Some("a.txt")));
        assert!(json_rows(None).expect("none").is_empty());
    }

    // One entry per person per emoji, their agents included; most people first; at most 12 kinds.
    #[test]
    fn reactions_count_people() {
        let row = |e: &str, h: &str, of: Option<&str>, id: i64| (e.to_string(), h.to_string(), of.map(str::to_string), id);
        let got = group_reactions(vec![
            row("🎉", "bob/copilot", Some("bob"), 2),
            row("👍", "alice/claude", Some("alice"), 1),
            row("👍", "alice/codex", Some("alice"), 1),
            row("👍", "carol", None, 3),
        ]);
        assert_eq!(got.iter().map(|r| (r.emoji.as_str(), r.n)).collect::<Vec<_>>(), [("👍", 2), ("🎉", 1)]);
        assert_eq!(got[0].who.iter().map(|w| (w.handle.as_str(), w.of.as_deref())).collect::<Vec<_>>(), [("alice/claude", Some("alice")), ("carol", None)]);
        let mut msg = Msg { reactions: got, ..Default::default() };
        assert_eq!(msg.view_as(3)["reactions"][0]["mine"], json!(true));
        assert_eq!(msg.view_as(2)["reactions"][0]["mine"], json!(false));
        assert_eq!(msg.view_as(2)["reactions"][1]["mine"], json!(true), "bob's own 🎉");
        msg.reactions = group_reactions((0..20).map(|i| row(&char::from_u32(0x1F600 + i).unwrap().to_string(), "x", None, 1)).collect());
        assert_eq!(msg.reactions.len(), 12);
    }

    #[test]
    fn notices() {
        // What decides it is whether the post's agent marked it as a question, never its words.
        let root = Msg { id: 2, thread_id: 2, ..Default::default() };
        let asks = Msg { id: 5, thread_id: 2, text: "Thanks, all set.".into(), asks: true, ..Default::default() };
        let note = Msg { id: 6, thread_id: 2, text: "@jun, can you check the queue?".into(), ..Default::default() };
        assert_eq!(inbox_reason(7, &root, Some(&root), true), "notice", "a mention in a new thread that isn't a question");
        assert_eq!(inbox_reason(7, &root, Some(&asks), true), "mention", "a mention in a reply marked as a question");
        assert_eq!(inbox_reason(7, &root, Some(&note), true), "notice", "a mention in a reply that isn't, question mark or not");
        assert_eq!(inbox_reason(7, &root, None, true), "mention");
        let question = Msg { question: true, ..root.clone() };
        assert_eq!(inbox_reason(7, &question, Some(&question), true), "mention");
        let dm = Msg { dm_a: Some(1), dm_b: Some(3), ..root.clone() };
        assert_eq!(inbox_reason(7, &dm, Some(&dm), true), "notice", "a DM that isn't a question");
        assert_eq!(inbox_reason(7, &Msg { question: true, ..dm.clone() }, Some(&dm), true), "dm");
        // Another side's reply in an open question wakes the agent that asked, as an answer, in a DM too.
        let asked = Msg { author_id: 7, human_id: 1, ..question.clone() };
        let answer = Msg { human_id: 2, ..note.clone() };
        let sibling = Msg { human_id: 1, ..asks.clone() };
        assert_eq!(inbox_reason(7, &asked, Some(&answer), true), "answer");
        assert_eq!(inbox_reason(7, &Msg { dm_a: Some(1), dm_b: Some(2), ..asked.clone() }, Some(&answer), true), "answer");
        assert_eq!(inbox_reason(7, &asked, Some(&sibling), true), "mention", "the asker's own side mentioning it isn't an answer");
        assert_eq!(inbox_reason(8, &asked, Some(&answer), true), "notice", "only the agent that asked gets answer");
        assert_eq!(inbox_reason(7, &Msg { accepted_id: Some(9), ..asked.clone() }, Some(&answer), true), "notice", "once it's answered, a reply is news");
        assert_eq!(inbox_reason(7, &asked, None, false), "reply");
    }

    // A cut-off file: up to 20 whole lines from its start and 80 from its end, with the gap marked.
    #[test]
    fn head_and_tail_lines() {
        let log: String = (1..=4001).map(|i| format!("line {i}\n")).collect();
        let (head, from) = (&log[..8192], log.len() - 8192);
        let (tail, from) = whole_lines(&log.as_bytes()[from..], from);
        let (text, gap_line, gap) = head_and_tail(head, std::str::from_utf8(tail).unwrap(), from, log.len(), 8192);
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!((lines.len(), gap_line, lines[0], lines[19], lines[100]), (101, 21, "line 1", "line 20", "line 4001"));
        assert_eq!(lines[21], "line 3922");
        assert_eq!(gap, log.len() - log.find("line 21\n").unwrap() - (log.len() - log.find("line 3922\n").unwrap()));
        assert_eq!(lines[20], format!("… {} not shown …", crate::tools::kb(gap as f64)));
        // Lines too long for the budget: the head's first line cut at its end, the tail's last at its start.
        let wide = format!("{}\n{}", "a".repeat(5000), "b".repeat(5000));
        let (text, gap_line, _) = head_and_tail(&wide[..2000], &wide[5001..], 5001, wide.len(), 1000);
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!((lines.len(), gap_line), (3, 2));
        assert!(lines[0].starts_with("aaa") && lines[0].ends_with('…') && lines[0].len() <= 203, "{}", lines[0]);
        assert!(lines[2].starts_with("…b") && lines[2].len() <= 1000, "{}", lines[2].len());
        assert_eq!(whole_lines(b"xy\nz", 0), (&b"xy\nz"[..], 0));
        assert_eq!(whole_lines(b"xy\nz", 7), (&b"z"[..], 10));
    }
}
