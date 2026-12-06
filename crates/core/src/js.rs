// Helpers with the JavaScript semantics the server's text and rules follow: UTF-16 lengths and
// slices, String() and Number() of JSON values, truthiness, number formatting.
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

// process.env[k] || undefined: an environment variable, with an empty value counting as unset.
pub fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

// JavaScript's \s: Unicode spaces, line terminators and the BOM, but not U+0085.
pub fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

pub fn trim(s: &str) -> &str {
    s.trim_matches(is_space)
}

pub fn is_undefined_or_null(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null))
}

// String(v), where None stands for undefined.
pub fn string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => number_text(n),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().map(|x| if x.is_null() { String::new() } else { string(Some(x)) }).collect::<Vec<_>>().join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

// String(v ?? '')
pub fn string_or_empty(v: Option<&Value>) -> String {
    if is_undefined_or_null(v) { String::new() } else { string(v) }
}

fn number_text(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() { i.to_string() } else if let Some(u) = n.as_u64() { u.to_string() } else { fmt_num(n.as_f64().unwrap_or(f64::NAN)) }
}

// Number(v)
pub fn number(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => if *b { 1.0 } else { 0.0 },
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => parse_number(s),
        Some(Value::Array(a)) => match a.len() { 0 => 0.0, 1 => parse_number(&string(Some(&a[0]))), _ => f64::NAN },
        Some(Value::Object(_)) => f64::NAN,
    }
}

pub fn parse_number(s: &str) -> f64 {
    let t = trim(s);
    if t.is_empty() {
        return 0.0;
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let radix = |p: &str, r: u32| u64::from_str_radix(p, r).map(|v| v as f64).unwrap_or(f64::NAN);
    let lower = t.to_ascii_lowercase();
    if let Some(p) = lower.strip_prefix("0x") { return radix(p, 16); }
    if let Some(p) = lower.strip_prefix("0o") { return radix(p, 8); }
    if let Some(p) = lower.strip_prefix("0b") { return radix(p, 2); }
    if !t.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-')) {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

// Number.prototype.toString()
pub fn fmt_num(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if f == 0.0 {
        return "0".into();
    }
    if f.fract() == 0.0 && f.abs() < 1e21 {
        return format!("{f:.0}");
    }
    if f.abs() >= 1e21 || f.abs() < 1e-6 {
        let s = format!("{f:e}");
        return match s.split_once('e') {
            Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
            _ => s,
        };
    }
    format!("{f}")
}

// A number as JSON.stringify writes it: integers without a fraction.
pub fn json_num(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9.0e15 { Value::from(f as i64) } else { Value::from(f) }
}

// text.slice(start, end) in UTF-16 units. Half of a split surrogate pair becomes U+FFFD,
// since a Rust string can't hold a lone surrogate.
pub fn slice16(s: &str, start: usize, end: usize) -> String {
    let mut out = String::new();
    let mut pos = 0;
    for c in s.chars() {
        let w = c.len_utf16();
        let (a, b) = (pos, pos + w);
        pos = b;
        if b <= start {
            continue;
        }
        if a >= end {
            break;
        }
        if a >= start && b <= end { out.push(c) } else { out.push('\u{FFFD}') }
    }
    out
}

// The first `max` UTF-16 units, never splitting a surrogate pair.
pub fn prefix16(s: &str, max: usize) -> &str {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &s[..i];
        }
    }
    s
}

// String(id).slice(0, n)
pub fn head16(s: &str, n: usize) -> String {
    slice16(s, 0, n)
}

// new Date(ms).toISOString()
pub fn iso(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3_600_000, rem / 60_000 % 60, rem / 1000 % 60, rem % 1000)
}

// A name as a possessive in an email: "Northwind’s", "Acme Payments’". A rename label goes first, so
// "Acme Payments (was Acme)" gives "Acme Payments’".
pub fn owns(name: &str) -> String {
    let name = name.split_once(" (was ").map_or(name, |(n, _)| n);
    if name.ends_with(['s', 'S']) { format!("{name}’") } else { format!("{name}’s") }
}

pub fn day_of(ms: i64) -> String {
    iso(ms)[..10].to_string()
}

pub const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

// A time's UTC date, like "Dec 22, 2026".
pub fn date(ms: i64) -> String {
    let d = day_of(ms);
    let month: usize = d[5..7].parse().unwrap_or(1);
    let day: u32 = d[8..10].parse().unwrap_or(1);
    format!("{} {day}, {}", MONTHS[(month + 11) % 12], &d[..4])
}

fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// Date.parse for the ISO 8601 timestamps GitHub returns, like 2026-11-21T10:00:00Z.
pub fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |a: usize, n: usize| -> Option<i64> { s.get(a..a + n)?.parse().ok() };
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d, h, mi, sec) = (num(0, 4)?, num(5, 2)?, num(8, 2)?, num(11, 2)?, num(14, 2)?, num(17, 2)?);
    let mut i = 19;
    let mut ms = 0;
    if b.get(i) == Some(&b'.') {
        let start = i + 1;
        i = start;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let frac = &s[start..i];
        ms = format!("{frac:0<3}")[..3].parse().ok()?;
    }
    let offset = match &s[i..] {
        "Z" | "z" => 0,
        "" => return None,
        tz => {
            let sign = match tz.as_bytes()[0] { b'+' => 1, b'-' => -1, _ => return None };
            let t = tz[1..].replace(':', "");
            if t.len() != 4 { return None; }
            sign * (t[..2].parse::<i64>().ok()? * 60 + t[2..].parse::<i64>().ok()?)
        }
    };
    Some((days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - offset * 60) * 1000 + ms)
}

// path.resolve(p): absolute and lexically normalized.
pub fn resolve(p: &str) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let base = if p.starts_with('/') { PathBuf::from(p) } else { std::env::current_dir().unwrap_or_default().join(p) };
    let mut out = PathBuf::from("/");
    for c in base.components() {
        match c {
            Component::ParentDir => { out.pop(); }
            Component::Normal(x) => out.push(x),
            _ => {}
        }
    }
    out
}

// JSON.parse accepts an escaped lone surrogate ("\ud800"), which a JavaScript client writes when a
// string holds half of an emoji; serde_json rejects the whole body. Replaces each unpaired one with
// U+FFFD, the character a reader would see.
pub fn replace_lone_surrogates(raw: &str) -> std::borrow::Cow<'_, str> {
    if !raw.contains("\\u") {
        return std::borrow::Cow::Borrowed(raw);
    }
    let b = raw.as_bytes();
    let escape = |i: usize| (b.get(i) == Some(&b'\\') && b.get(i + 1) == Some(&b'u')).then(|| raw.get(i + 2..i + 6).and_then(|h| u16::from_str_radix(h, 16).ok())).flatten();
    let (mut out, mut last, mut i) = (String::new(), 0, 0);
    while i < b.len() {
        if b[i] != b'\\' {
            i += 1;
            continue;
        }
        match escape(i) {
            Some(0xD800..=0xDBFF) if matches!(escape(i + 6), Some(0xDC00..=0xDFFF)) => i += 12,
            Some(0xD800..=0xDFFF) => {
                out.push_str(&raw[last..i]);
                out.push_str("\\uFFFD");
                i += 6;
                last = i;
            }
            _ => i += 2,
        }
    }
    if last == 0 {
        return std::borrow::Cow::Borrowed(raw);
    }
    out.push_str(&raw[last..]);
    std::borrow::Cow::Owned(out)
}

// A setting from the environment: a number of 0 or more, `default` when unset. Anything else stops the
// process with a message naming the variable.
pub fn env_number(var: &str, default: f64) -> f64 {
    let v = env(var).map_or(default, |v| parse_number(&v));
    if v.is_finite() && v >= 0.0 {
        v
    } else {
        die(format!("{var} must be a number of 0 or more."))
    }
}

// Stops a command with its message on stderr.
pub fn die(msg: impl std::fmt::Display) -> ! {
    eprintln!("{msg}");
    std::process::exit(1)
}

// "A", "A and B", "A, B, and C".
pub fn and_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{}{} and {last}", rest.join(", "), if rest.len() > 1 { "," } else { "" }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists() {
        assert_eq!([and_list(&["A"]), and_list(&["A", "B"]), and_list(&["A", "B", "C"])], ["A", "A and B", "A, B, and C"]);
    }

    #[test]
    fn lone_surrogates() {
        assert_eq!(replace_lone_surrogates(r#"{"q":"zebra \ud800"}"#), r#"{"q":"zebra \uFFFD"}"#);
        assert_eq!(replace_lone_surrogates(r#""\udc00x\ud83d""#), r#""\uFFFDx\uFFFD""#);
        assert_eq!(replace_lone_surrogates(r#""\ud83d\ude00 \\ud800""#), r#""\ud83d\ude00 \\ud800""#);
        assert_eq!(serde_json::from_str::<Value>(&replace_lone_surrogates(r#"["\ud800", "é\u00e9"]"#)).unwrap(), serde_json::json!(["\u{FFFD}", "éé"]));
    }

    #[test]
    fn dates_and_numbers() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_795_281_620_288), "2026-11-21T17:20:20.288Z");
        assert_eq!(parse_iso("2026-11-21T17:20:20.288Z"), Some(1_795_281_620_288));
        assert_eq!(parse_iso("2026-11-21T19:20:20+02:00"), Some(1_795_281_620_000));
        assert_eq!(fmt_num(104_857_600.0), "104857600");
        assert_eq!(fmt_num(1e21), "1e+21");
        assert_eq!(fmt_num(0.5), "0.5");
        assert_eq!(slice16("a😀b", 0, 2), "a\u{FFFD}");
        assert_eq!(prefix16("a😀b", 2), "a");
        assert_eq!([parse_number(" 0x1F "), parse_number("0b11"), parse_number(""), parse_number("-Infinity")], [31.0, 3.0, 0.0, f64::NEG_INFINITY]);
        assert!(parse_number("12px").is_nan());
    }
}
