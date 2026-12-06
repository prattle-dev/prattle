// Emails sent each calendar month (UTC), against the email provider's monthly quota. A provider may stop sending
// at its quota, which would lock members out of emailed codes, so once this month's sends pass the
// quota minus a reserve, codes go only to addresses that already belong to a member. Counted in the
// service table email_sends.
//   PRATTLE_EMAIL_MONTHLY_QUOTA            the provider's emails a month (50,000)
//   PRATTLE_EMAIL_RESERVE_PERCENT          the share kept for members (20)
use crate::db::{Conn, params};
use crate::guard::{R, fail};
use crate::js;
use std::sync::OnceLock;

pub fn setting(var: &str, default: f64, max: f64) -> f64 {
    let raw = std::env::var(var).unwrap_or_default();
    let v = if raw.trim().is_empty() { default } else { js::parse_number(&raw) };
    if v.is_finite() && (0.0..=max).contains(&v) {
        return v;
    }
    eprintln!("{var} must be a number from 0 to {}; using {}.", js::fmt_num(max), js::fmt_num(default));
    default
}

// Emails a month anyone can be sent; past this, only members.
fn open_to_all() -> f64 {
    static LIMIT: OnceLock<f64> = OnceLock::new();
    *LIMIT.get_or_init(|| setting("PRATTLE_EMAIL_MONTHLY_QUOTA", 50_000.0, 1e12) * (1.0 - setting("PRATTLE_EMAIL_RESERVE_PERCENT", 20.0, 100.0) / 100.0))
}

fn this_month() -> String {
    js::day_of(js::now_ms())[..7].to_string()
}

// The first day of next month (UTC), like "Dec 1", when this month's count starts over.
pub fn next_first() -> String {
    let month: usize = this_month()[5..7].parse().unwrap_or(1);
    format!("{} 1", js::MONTHS[month % 12])
}

// Call after each email the sender accepted.
pub fn count(c: &Conn) -> R<()> {
    c.exec("INSERT INTO email_sends (month, sent) VALUES ($1, 1) ON CONFLICT (month) DO UPDATE SET sent = email_sends.sent + 1", params![this_month()])?;
    Ok(())
}

// Whether this month's sends have reached the reserve.
pub fn in_reserve(c: &Conn) -> R<bool> {
    let sent: i64 = c.opt("SELECT sent FROM email_sends WHERE month = $1", params![this_month()], |r| r.get(0))?.unwrap_or(0);
    Ok(sent as f64 >= open_to_all())
}

// Refuses a code for an address that isn't a member's once this month is into the reserve. `who` is
// the service or workspace; `methods` are its sign-in methods, to point at the others.
pub fn admit(c: &Conn, member: bool, link: bool, who: &str, methods: &[&str]) -> R<()> {
    if member || !in_reserve(c)? {
        return Ok(());
    }
    let next = next_first();
    let saving = format!("{who} is saving this month's remaining sign-in emails for existing members");
    if link {
        return fail(format!("{saving}, so it can't confirm a new address until {next}."), 429);
    }
    fail(format!("{saving}. {}", instead(methods, &format!("on {next}"))), 429)
}

// What to do instead of an emailed code: the other ways to sign in, or try again `when`.
pub fn instead(methods: &[&str], when: &str) -> String {
    let others: Vec<&str> = methods.iter().filter(|m| ["github", "google"].contains(m)).map(|m| crate::access::label(m)).collect();
    if others.is_empty() { format!("Try again {when}.") } else { format!("Sign in with {} instead, or try again {when}.", others.join(" or ")) }
}
