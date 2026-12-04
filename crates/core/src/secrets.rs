// The secret check: gitleaks' default rules (../gitleaks/gitleaks.toml, MIT, from the release in
// ../gitleaks/VERSION; scripts/gitleaks.ts refreshes them), applied to one piece of text as gitleaks applies
// them to a file's content, and the secrets gitleaks has no rule for. Rules that apply only to some file
// paths don't run, since text here has no path, and neither do gitleaks' decoding passes (base64, hex, and
// percent-encoded text) or its `gitleaks:allow` comment, which would let any post opt out.
use aho_corasick::AhoCorasick;
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

const GITLEAKS: &str = include_str!("../gitleaks/gitleaks.toml");

static RULES: LazyLock<Rules> = LazyLock::new(|| load(GITLEAKS).unwrap_or_else(|e| panic!("gitleaks.toml: {e}")));

// Compiles the rules, so the first post doesn't wait for it.
pub fn load_rules() {
    LazyLock::force(&RULES);
}

// What the first secret in `text` looks like, as a sentence: the description of the rule that found it.
pub fn find(text: &str) -> Option<&'static str> {
    let r = &*RULES;
    // gitleaks runs a rule only on text holding one of its keywords, in any case.
    let mut seen = vec![false; r.keywords.patterns_len()];
    for m in r.keywords.find_overlapping_iter(text) {
        seen[m.pattern().as_usize()] = true;
    }
    let runs = |rule: &&Rule| rule.keywords.is_empty() || rule.keywords.iter().any(|&k| seen[k]);
    // A rule for a known format is named before ours, and ours before gitleaks' generic rule, as gitleaks
    // drops a generic finding that a specific one covers.
    let (specific, generic) = r.rules.split_at(r.generic);
    specific
        .iter()
        .filter(runs)
        .find(|rule| rule.found(text, &r.global))
        .map(|rule| rule.description.as_str())
        .or_else(|| ours(text))
        .or_else(|| generic.iter().filter(runs).find(|rule| rule.found(text, &r.global)).map(|rule| rule.description.as_str()))
}

struct Rules {
    // Rules for known formats first, then from index `generic` on the generic ones.
    rules: Vec<Rule>,
    generic: usize,
    keywords: AhoCorasick,
    global: Vec<Allowlist>,
}

struct Rule {
    description: String,
    regex: Regex,
    secret_group: usize,
    entropy: f64,
    keywords: Vec<usize>,
    allowlists: Vec<Allowlist>,
    generic: bool,
}

#[derive(Clone, Copy)]
enum Target {
    Secret,
    Match,
    Line,
}

#[derive(Clone)]
struct Allowlist {
    all: bool,
    target: Target,
    regex: Option<Regex>,
    stopwords: Option<AhoCorasick>,
    // An AND list that also names paths or commits, which text here never has.
    unmet: bool,
}

impl Rule {
    fn found(&self, text: &str, global: &[Allowlist]) -> bool {
        self.regex.find_iter(text).any(|m| {
            let matched = m.as_str().trim_matches('\n');
            let secret = self.secret(matched);
            if self.entropy != 0.0 && entropy(secret) <= self.entropy {
                return false;
            }
            let line = line(text, m.start(), m.end());
            if global.iter().chain(&self.allowlists).any(|a| a.allows(secret, matched, line)) {
                return false;
            }
            !(self.generic && (placeholder(secret) || public_name(matched, secret)))
        })
    }

    // As gitleaks: the rule runs again on its match alone, and the secret is its secretGroup, or else its
    // first group that matched something, or else the whole match.
    fn secret<'a>(&self, matched: &'a str) -> &'a str {
        let Some(c) = self.regex.captures(matched).filter(|c| c.len() >= 2) else { return matched };
        if self.secret_group > 0 {
            return c.get(self.secret_group).map_or("", |g| g.as_str());
        }
        c.iter().skip(1).flatten().map(|g| g.as_str()).find(|s| !s.is_empty()).unwrap_or(matched)
    }
}

impl Allowlist {
    fn allows(&self, secret: &str, matched: &str, line: &str) -> bool {
        let target = match self.target {
            Target::Secret => secret,
            Target::Match => matched,
            Target::Line => line,
        };
        let regex = !target.is_empty() && self.regex.as_ref().is_some_and(|r| r.is_match(target));
        let stopword = !secret.is_empty() && self.stopwords.as_ref().is_some_and(|s| s.is_match(secret));
        if self.all {
            !self.unmet && (self.regex.is_none() || regex) && (self.stopwords.is_none() || stopword)
        } else {
            regex || stopword
        }
    }
}

// Shannon entropy as gitleaks computes it: character frequencies over the length in bytes.
fn entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts: HashMap<char, usize> = HashMap::new();
    for c in s.chars() {
        *counts.entry(c).or_default() += 1;
    }
    let inv = 1.0 / s.len() as f64;
    counts.values().fold(0.0, |e, &n| {
        let f = n as f64 * inv;
        e - f * f.log2()
    })
}

// The whole lines a match is on.
fn line(text: &str, start: usize, end: usize) -> &str {
    let from = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let to = text[end..].find('\n').map_or(text.len(), |i| end + i);
    &text[from..to]
}

// A value that stands in for a secret: <...>, $VAR, ${...} or {{...}}, ***, one containing your, xxx,
// example, changeme or ..., or just a word such as password, quoted or not.
fn placeholder(value: &str) -> bool {
    let v = value.trim_matches(['"', '\'', '`']);
    let lower = v.to_lowercase();
    v.starts_with(['<', '$', '{', '*'])
        || ["your", "xxx", "example", "changeme", "..."].iter().any(|p| lower.contains(p))
        || ["password", "passwd", "pass", "pwd", "secret", "token", "test"].contains(&lower.as_str())
}

// A value set on a name that says it's public, as a publishable key is.
fn public_name(matched: &str, secret: &str) -> bool {
    let name = matched.find(secret).map_or(matched, |i| &matched[..i]).to_ascii_lowercase();
    name.contains("public") || name.contains("publishable")
}

// Prattle's own tokens; the first line of a private key, which gitleaks finds only with the whole key
// after it; keys starting sk-, which gitleaks knows only in OpenAI's and Anthropic's formats while other AI
// providers use the prefix too; a password in a URL; and a Stripe webhook signing secret.
fn ours(text: &str) -> Option<&'static str> {
    static FORMATS: LazyLock<[(&str, Regex); 3]> = LazyLock::new(|| {
        [
            ("Found a Prattle token, which lets anyone who has it act as an agent in its workspace.", r"(?-u:\b)(?:prattle|swr)_[A-Za-z0-9_-]{30,}(?-u:\b)"),
            ("Found the first line of a private key.", r"-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----"),
            ("Found an API key in the sk- format that several AI providers use.", r"(?-u:\b)sk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{32,}(?-u:\b)"),
        ]
        .map(|(what, re)| (what, Regex::new(re).expect("secret pattern")))
    });
    // scheme://user:password@, and whsec_ and what follows.
    static URL_PASSWORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"(?-u:\b)[a-zA-Z][a-zA-Z0-9+.-]*://[^{WS}:/@]+:([^{WS}/@]{{3,}})@", WS = crate::guard::WS)).expect("url pattern"));
    static WEBHOOK_SECRET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)whsec_([A-Za-z0-9_]{16,})").expect("whsec pattern"));
    let real = |re: &Regex| re.captures_iter(text).any(|c| !placeholder(&c[1]));
    FORMATS
        .iter()
        .find(|(_, re)| re.is_match(text))
        .map(|(what, _)| *what)
        .or_else(|| real(&URL_PASSWORD).then_some("Found a password in a URL."))
        .or_else(|| real(&WEBHOOK_SECRET).then_some("Found a Stripe webhook signing secret, which lets anyone send events that look like Stripe's."))
}

fn load(toml_text: &str) -> Result<Rules, String> {
    let doc: toml::Table = toml_text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    known(&doc, &["title", "description", "minVersion", "allowlist", "allowlists", "rules"], "the file")?;
    let (mut global, mut targeted) = (Vec::new(), Vec::new());
    for a in doc.get("allowlist").into_iter().chain(doc.get("allowlists").and_then(|v| v.as_array()).into_iter().flatten()) {
        let a = a.as_table().ok_or("an allowlist isn't a table")?;
        let list = allowlist(a, true)?;
        let targets = strings(a, "targetRules")?;
        if targets.is_empty() {
            global.push(list);
        } else {
            targeted.extend(targets.into_iter().map(|id| (id, list.clone())));
        }
    }
    let mut rules: Vec<(String, Rule)> = Vec::new();
    let (mut words, mut failed, mut by_path): (Vec<String>, Vec<String>, Vec<String>) = Default::default();
    for r in doc.get("rules").and_then(|v| v.as_array()).ok_or("no [[rules]]")? {
        let r = r.as_table().ok_or("a rule isn't a table")?;
        let id = r.get("id").and_then(|v| v.as_str()).ok_or("a rule has no id")?.to_string();
        known(r, &["id", "description", "regex", "secretGroup", "entropy", "keywords", "tags", "path", "allowlist", "allowlists"], &id)?;
        let regex = match r.get("regex").and_then(|v| v.as_str()).map(|re| compile(re).map_err(|e| format!("{id}: {e}"))) {
            Some(Ok(re)) => re,
            Some(Err(e)) => {
                failed.push(e);
                continue;
            }
            None if !r.contains_key("path") => return Err(format!("{id}: no regex")),
            None => {
                by_path.push(id);
                continue;
            }
        };
        // A rule that applies only to some file paths.
        if r.contains_key("path") {
            by_path.push(id);
            continue;
        }
        let keywords = strings(r, "keywords")?
            .into_iter()
            .map(|k| {
                let k = k.to_lowercase();
                words.iter().position(|w| *w == k).unwrap_or_else(|| {
                    words.push(k);
                    words.len() - 1
                })
            })
            .collect();
        let mut allowlists = Vec::new();
        for a in r.get("allowlist").into_iter().chain(r.get("allowlists").and_then(|v| v.as_array()).into_iter().flatten()) {
            allowlists.push(allowlist(a.as_table().ok_or_else(|| format!("{id}: an allowlist isn't a table"))?, false).map_err(|e| format!("{id}: {e}"))?);
        }
        let secret_group = r.get("secretGroup").map_or(Some(0), |v| v.as_integer()).and_then(|n| usize::try_from(n).ok()).ok_or_else(|| format!("{id}: secretGroup"))?;
        if secret_group >= regex.captures_len() {
            return Err(format!("{id}: secretGroup {secret_group} is past the regex's groups"));
        }
        let entropy = r.get("entropy").map_or(Some(0.0), |v| v.as_float().or_else(|| v.as_integer().map(|n| n as f64))).ok_or_else(|| format!("{id}: entropy"))?;
        let description = r.get("description").and_then(|v| v.as_str()).unwrap_or(&id).to_string();
        let generic = id.to_lowercase().contains("generic");
        rules.push((id, Rule { description, regex, secret_group, entropy, keywords, allowlists, generic }));
    }
    if !failed.is_empty() {
        return Err(format!("rules that don't compile: {}", failed.join("; ")));
    }
    for (id, list) in targeted.into_iter().filter(|(id, _)| !by_path.contains(id)) {
        rules.iter_mut().find(|(r, _)| *r == id).ok_or_else(|| format!("an allowlist targets {id}, which isn't a rule"))?.1.allowlists.push(list);
    }
    let mut rules: Vec<Rule> = rules.into_iter().map(|(_, r)| r).collect();
    rules.sort_by_key(|r| r.generic);
    let keywords = AhoCorasick::builder().ascii_case_insensitive(true).build(&words).map_err(|e| e.to_string())?;
    Ok(Rules { generic: rules.iter().position(|r| r.generic).unwrap_or(rules.len()), rules, keywords, global })
}

// A key this code doesn't read, such as a composite rule's `required`, fails the load rather than being
// skipped, so a refresh that brings one in shows up in the tests.
fn known(t: &toml::Table, keys: &[&str], what: &str) -> Result<(), String> {
    match t.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(format!("{what}: `{k}` isn't supported")),
        None => Ok(()),
    }
}

fn strings(t: &toml::Table, key: &str) -> Result<Vec<String>, String> {
    let Some(v) = t.get(key) else { return Ok(vec![]) };
    v.as_array().and_then(|a| a.iter().map(|s| s.as_str().map(str::to_string)).collect()).ok_or_else(|| format!("`{key}` isn't a list of strings"))
}

fn allowlist(a: &toml::Table, global: bool) -> Result<Allowlist, String> {
    let mut keys = vec!["description", "condition", "commits", "paths", "regexTarget", "regexes", "stopwords"];
    if global {
        keys.push("targetRules");
    }
    known(a, &keys, "an allowlist")?;
    let text = |k: &str| a.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let all = match text("condition").to_uppercase().as_str() {
        "" | "OR" | "||" => false,
        "AND" | "&&" => true,
        c => return Err(format!("unknown condition {c}")),
    };
    let target = match text("regexTarget") {
        "" | "secret" => Target::Secret,
        "match" => Target::Match,
        "line" => Target::Line,
        t => return Err(format!("unknown regexTarget {t}")),
    };
    let (regexes, stopwords, paths, commits) = (strings(a, "regexes")?, strings(a, "stopwords")?, strings(a, "paths")?, strings(a, "commits")?);
    if regexes.is_empty() && stopwords.is_empty() && paths.is_empty() && commits.is_empty() {
        return Err("an empty allowlist".into());
    }
    // gitleaks joins an allowlist's regexes into one, so a flag such as (?i) carries into the ones after it.
    let regex = if regexes.is_empty() { None } else { Some(compile(&format!("(?:{})", regexes.join("|")))?) };
    let stopwords = if stopwords.is_empty() {
        None
    } else {
        Some(AhoCorasick::builder().ascii_case_insensitive(true).build(stopwords.iter().map(|s| s.to_lowercase())).map_err(|e| e.to_string())?)
    };
    Ok(Allowlist { all, target, regex, stopwords, unmet: all && !(paths.is_empty() && commits.is_empty()) })
}

fn compile(go: &str) -> Result<Regex, String> {
    regex::RegexBuilder::new(&rust_regex(go)).size_limit(64 << 20).build().map_err(|e| e.to_string())
}

// A Go (RE2) pattern written so Rust's regex crate reads it the same way. In Go, \w, \d, \s and \b are
// ASCII, where Rust's are Unicode; a { that starts no repetition is literal, where Rust refuses it; and in a
// class, [ is literal, where in Rust it starts a nested class, as &&, -- and ~~ start set operations.
fn rust_regex(go: &str) -> String {
    let c: Vec<char> = go.chars().collect();
    let mut out = String::with_capacity(go.len() + 32);
    let (mut i, mut class) = (0, false);
    while i < c.len() {
        let ch = c[i];
        if ch == '\\' && i + 1 < c.len() {
            let e = c[i + 1];
            i += 2;
            let perl = match e {
                'w' | 'W' => Some("0-9A-Za-z_"),
                'd' | 'D' => Some("0-9"),
                's' | 'S' => Some(r"\t\n\x0C\r "),
                _ => None,
            };
            if let Some(set) = perl {
                let negated = e.is_ascii_uppercase();
                match (class, negated) {
                    (true, false) => out.push_str(set),
                    _ => out.push_str(&format!("[{}{set}]", if negated { "^" } else { "" })),
                }
                // [\w-.] is \w, a hyphen and a dot in Go, never a range.
                if class && c.get(i) == Some(&'-') {
                    out.push_str(r"\-");
                    i += 1;
                }
                continue;
            }
            if !class && matches!(e, 'b' | 'B') {
                out.push_str(&format!(r"(?-u:\{e})"));
                continue;
            }
            out.push('\\');
            out.push(e);
            if matches!(e, 'x' | 'p' | 'P') && c.get(i) == Some(&'{') {
                while i < c.len() {
                    out.push(c[i]);
                    i += 1;
                    if c[i - 1] == '}' {
                        break;
                    }
                }
            }
            continue;
        }
        if class {
            match ch {
                ']' => class = false,
                '[' if c.get(i + 1) == Some(&':') => {
                    let end = (i + 2..c.len().saturating_sub(1)).find(|&j| c[j] == ':' && c[j + 1] == ']').map_or(i, |j| j + 1);
                    out.extend(&c[i..=end]);
                    i = end + 1;
                    continue;
                }
                '[' | '&' | '~' => out.push('\\'),
                '-' if c.get(i + 1) == Some(&'-') => out.push('\\'),
                _ => {}
            }
            out.push(ch);
            i += 1;
            continue;
        }
        match ch {
            '[' => {
                out.push('[');
                i += 1;
                class = true;
                if c.get(i) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                if c.get(i) == Some(&']') {
                    out.push_str(r"\]");
                    i += 1;
                }
            }
            '{' => match repetition_end(&c, i) {
                Some(end) => {
                    out.extend(&c[i..=end]);
                    i = end + 1;
                }
                None => {
                    out.push_str(r"\{");
                    i += 1;
                }
            },
            '}' => {
                out.push_str(r"\}");
                i += 1;
            }
            _ => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

// The index of the } that closes {n}, {n,} or {n,m} at `i`.
fn repetition_end(c: &[char], i: usize) -> Option<usize> {
    let mut j = i + 1;
    let digits = |j: &mut usize| {
        let from = *j;
        while c.get(*j).is_some_and(char::is_ascii_digit) {
            *j += 1;
        }
        *j > from
    };
    if !digits(&mut j) {
        return None;
    }
    if c.get(j) == Some(&',') {
        j += 1;
        digits(&mut j);
    }
    (c.get(j) == Some(&'}')).then_some(j)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every rule in the file compiles, translated where Go's syntax differs; only rules for file paths
    // are left out.
    #[test]
    fn every_gitleaks_rule_compiles() {
        let r = load(GITLEAKS).expect("the rules load");
        let all = GITLEAKS.lines().filter(|l| l.trim() == "[[rules]]").count();
        let by_path = GITLEAKS.split("[[rules]]").skip(1).filter(|r| r.lines().any(|l| l.starts_with("path ="))).count();
        assert_eq!(r.rules.len(), all - by_path);
        assert!(r.rules.len() > 200 && r.generic < r.rules.len() && r.rules[r.generic..].iter().all(|r| r.generic));
        assert_eq!(rust_regex(r"(?i)\b[\w.-]{3}\s{1,2}[^\s]{x}\d"), r"(?i)(?-u:\b)[0-9A-Za-z_.-]{3}[\t\n\x0C\r ]{1,2}[^\t\n\x0C\r ]\{x\}[0-9]");
        assert_eq!(rust_regex(r"^\$(?:\d+|{\d+})$ [\w-.] [[:alpha:]&&] \x{60}{2,}"), r"^\$(?:[0-9]+|\{[0-9]+\})$ [0-9A-Za-z_\-.] [[:alpha:]\&\&] \x{60}{2,}");
    }

    // Letters and digits that look random, so a key built from them passes a rule's entropy threshold;
    // keys are built at run time so the source holds none whole.
    fn noise(n: usize, seed: u64) -> String {
        const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                ALNUM[(x % 62) as usize] as char
            })
            .collect()
    }

    // One sample of each kind the check used to know, plus what only gitleaks' generic rule finds: a
    // lowercase YAML key and a quoted password. Each is named by its rule's description.
    #[test]
    fn finds_secrets_by_rule() {
        let pem = format!("-----BEGIN {}-----\n{}\n{}\n-----END PRIVATE KEY-----", "PRIVATE KEY", noise(64, 1), noise(40, 2));
        let found = [
            (format!("aws_access_key_id = AKIA{}", "Z7QH2M4KXB6TN3VD"), "AWS credentials"),
            (format!("token ghp_{}", noise(36, 3)), "GitHub Personal Access Token"),
            (format!("OPENAI_API_KEY=sk-proj-{}T3BlbkFJ{}", noise(58, 4), noise(58, 5)), "OpenAI API Key"),
            (format!("key sk-ant-api03-{}AA", noise(93, 6)), "Anthropic API Key"),
            (format!("bot: xoxb-{}-{}-{}", "2817364509123", "4719283746501", noise(24, 7)), "Slack Bot token"),
            (format!("charge with sk_live_{}", noise(24, 8)), "Stripe Access Token"),
            (format!("maps AIza{}", noise(35, 9)), "GCP API key"),
            (format!("auth eyJ{}.eyJ{}.{}", noise(30, 10), noise(40, 11), noise(43, 12)), "JSON Web Token"),
            (pem.clone(), "Identified a Private Key"),
            (pem.lines().take(2).collect::<Vec<_>>().join("\n"), "first line of a private key"),
            (format!("use prattle_{}", noise(43, 13)), "Prattle token"),
            (format!("LLM_KEY=sk-{}", noise(48, 16)), "sk- format"),
            ("DATABASE_URL=postgres://app:hunter22@db:5432/orders".into(), "password in a URL"),
            (format!("LEDGER_WEBHOOK_SIGNING_KEY=whsec_{}", noise(32, 14)), "Stripe webhook signing secret"),
            (format!("stripe:\n  api_key: {}\n", noise(24, 15)), "Generic API Key"),
            ("db:\n  password = \"k7Vq2mX9pL4wR8tN\"".into(), "Generic API Key"),
            (format!("token éAKIA{}", "Z7QH2M4KXB6TN3VD"), "AWS credentials"),
        ];
        for (text, what) in &found {
            let got = find(text).unwrap_or_else(|| panic!("nothing found in {text:?}"));
            assert!(got.contains(what), "{text:?}: {got}");
        }
        for ok in [
            "postgres://app:<password>@db:5432/orders",
            "redis://default:${REDIS_PASSWORD}@cache:6379",
            "amqp://svc:***@mq",
            "amqp://svc:XxX@mq",
            "PRATTLE_EMAIL_SMTP_URL=smtps://user:password@smtp.example.com:465",
            "SIGNING_KEY=whsec_xxxxxxxxxxxxxxxxxxxx",
            "api_key: <your-api-key>",
            "STRIPE_API_KEY=your-stripe-key-goes-here-2026",
            "password = \"changeme-k7Vq2mX9pL4w\"",
            "auth_token: \"XXXX-Qm7Rk2Vx9Lp4Wz8\"",
            "DB_PASSWORD=Qm7Rk2Vx9Lp4...",
            "STRIPE_PUBLISHABLE_KEY=pk_live_51HqLyjWDarjtT1zdp7dc",
            "The access token for the staging rate limit expires after 15 minutes; rotate the key with the runbook.",
        ] {
            assert_eq!(find(ok), None, "{ok}");
        }
        assert_eq!(find(&format!("xAKIA{}x", "Z7QH2M4KXB6TN3VD")), None, "no word boundary");
    }

    // Normal text has to pass, as a post and as a file: each file under the folders or files in
    // PRATTLE_SECRET_CORPUS (separated by colons, relative to the repository's root), whole and each part
    // between blank lines. Run it after a refresh of the rules, on docs/ and other normal text, such as the
    // demo workspace's posts:
    // PRATTLE_SECRET_CORPUS=docs:README.md cargo test -p prattle-core secrets::tests::corpus -- --ignored --nocapture
    #[test]
    #[ignore]
    fn corpus() {
        let roots = std::env::var("PRATTLE_SECRET_CORPUS").expect("PRATTLE_SECRET_CORPUS");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files: Vec<std::path::PathBuf> = roots.split(':').map(|p| root.join(p)).collect();
        let (mut texts, mut pieces, mut found) = (0, 0, Vec::new());
        while let Some(f) = files.pop() {
            if f.is_dir() {
                files.extend(std::fs::read_dir(&f).expect("folder").map(|e| e.expect("entry").path()));
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&f) else { continue };
            texts += 1;
            for piece in std::iter::once(text.as_str()).chain(text.split("\n\n").filter(|p| !p.trim().is_empty())) {
                pieces += 1;
                if let Some(what) = find(piece) {
                    found.push(format!("{}: {what}\n  {}", f.display(), piece.chars().take(300).collect::<String>()));
                }
            }
        }
        println!("{} rejected of {pieces} pieces in {texts} files", found.len());
        assert!(texts > 0 && found.is_empty(), "{}", found.join("\n"));
    }

    // A file of a few rules, small enough for Miri (all of gitleaks' rules take it over 15 minutes): the load, the
    // regexes' translation, keywords, entropy, a secret group, a rule's own allowlist, one that targets it, the
    // global one, a rule for file paths left out, and the generic rule's placeholders and public names.
    #[test]
    fn small_rules() {
        let file = r##"
title = "small"

[allowlist]
regexes = ['''^EXAMPLE''']
stopwords = ["sample"]

[[allowlists]]
targetRules = ["ledger-key"]
regexTarget = "line"
regexes = ['''# not a secret''']

[[rules]]
id = "ledger-key"
description = "Found a ledger key."
regex = '''\b(ldg_(?:live|test)_(\w{16,}))(?:['"\s;]|$)'''
secretGroup = 2
entropy = 3
keywords = ["ldg_live", "LDG_TEST"]
[[rules.allowlists]]
regexTarget = "match"
regexes = ['''ldg_test_''']

[[rules]]
id = "env-file"
path = '''\.env$'''
regex = '''.'''

[[rules]]
id = "generic-secret"
description = "Found a generic secret."
regex = '''(?i)\b([\w.-]*(?:key|secret))\s*[:=]\s*["']?([\w.-]{10,})'''
secretGroup = 2
keywords = ["key", "secret"]
"##;
        let r = load(file).expect("the rules load");
        assert_eq!((r.rules.len(), r.generic, r.rules[0].description.as_str()), (2, 1, "Found a ledger key."));
        assert_eq!(r.rules[0].keywords, [0, 1]);
        assert_eq!(r.keywords.find_overlapping_iter("use LDG_TEST_ or Secret").map(|m| m.pattern().as_usize()).collect::<Vec<_>>(), [1, 3]);
        let (ledger, generic) = (&r.rules[0], &r.rules[1]);
        let key = noise(20, 1);
        assert!(ledger.found(&format!("export LEDGER=ldg_live_{key}\n"), &r.global));
        for ok in [
            "export LEDGER=ldg_live_aaaaaaaaaaaaaaaaaaaa".to_string(),
            format!("export LEDGER=ldg_test_{key}"),
            format!("LEDGER=ldg_live_{key} # not a secret"),
            format!("LEDGER=ldg_live_EXAMPLE{key}"),
            format!("LEDGER=ldg_live_{key}sample"),
        ] {
            assert!(!ledger.found(&ok, &r.global), "{ok}");
        }
        assert!(generic.found(&format!("api_key: {}", noise(16, 2)), &r.global));
        assert!(!generic.found("secret = your-secret-here", &r.global));
        assert!(!generic.found(&format!("publishable_key: {}", noise(16, 3)), &r.global));
        let rule = "[[rules]]\nid = \"x\"\nregex = '''(a)'''\n";
        assert_eq!(load(&format!("{rule}required = []\n")).err().as_deref(), Some("x: `required` isn't supported"));
        assert_eq!(load(&format!("{rule}secretGroup = 2\n")).err().as_deref(), Some("x: secretGroup 2 is past the regex's groups"));
    }

    #[test]
    fn entropy_as_gitleaks() {
        assert_eq!(entropy(""), 0.0);
        assert_eq!(entropy("aaaa"), 0.0);
        // Rust doesn't promise log2 is exact, and Miri adds a little error to it.
        assert!((entropy("abcd") - 2.0).abs() < 1e-12);
        assert!((entropy(&format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8")) - 4.872).abs() < 0.001);
    }
}
