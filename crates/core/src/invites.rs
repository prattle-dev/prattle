// Invitations by email, after Linear's: a person types addresses, separated by commas, spaces or new
// lines, and Prattle emails each one a link that signs them in and joins the workspace. Each invitation is
// a row of `invitations` for one address, with the role it joins with; it works for 7 days, until it's
// used or an owner revokes it. Owners invite anyone; members only while the invite link is on, as only
// then can they invite today. A workspace sends at most 500 invitations a UTC day, and one address gets
// at most one a day.
//
// The emailed link is <base>/invite/<code>#<proof>. The code comes from the workspace's secret and the
// row's nonce, so owners can copy the link again; the proof is random, kept as a hash and replaced at each
// send, so only the email has it. With the proof, the link signs the invitee in as that address, as an
// emailed sign-in link does. Without it (a copied link), the person signs in with the invited address
// first: the code alone joins nobody. A service with many workspaces keeps its own record of invited
// inboxes (ext::Hooks::inbox). When the mail sender refuses an address, the invitation stays unsent, and
// owners copy its link. While email reaches only some addresses (`email` false), no invitation is
// emailed: each gives its link to send.
//
// `invite`, `resend` and `revoke` take `by`, the person whose rights apply, and `actor`, who acted for the
// audit log: the person themselves in the web view, or one of their agents through the manage tool
// (manage.rs, Actor::agent), whose changes also go in the person's Mentions.
use crate::access::{Actor, Identity, clean_email};
use crate::access::email_key;
use crate::core::{DAY, Member, Workspace, b64url, hmac_sha256, random_bytes, random_hex, sha256_hex};
use crate::db::{Conn, Row, params, tx};
use crate::guard::{R, fail};
use crate::http::blocking;
use crate::js;
use serde_json::{Value, json};
use std::sync::Arc;

pub const DAYS: i64 = 7;
const PER_DAY: i64 = 500;
// Addresses in one request.
const AT_ONCE: usize = 50;
pub const DEAD: &str = "This invitation doesn’t work: it was used, revoked, or expired. Ask the person who invited you for a new one.";

#[derive(Clone)]
pub struct Invitation {
    pub id: i64,
    pub email: String,
    pub role: String,
    pub invited_by: i64,
}

const COLUMNS: &str = "id, email, role, invited_by";

fn row(r: &Row) -> R<Invitation> {
    Ok(Invitation { id: r.get(0)?, email: r.get(1)?, role: r.get(2)?, invited_by: r.get(3)? })
}

// Live: not used, revoked or expired.
const LIVE: &str = "accepted_at IS NULL AND revoked_at IS NULL AND expires_at > $2";

pub fn code(ws: &Workspace, nonce: &str) -> String {
    format!("iv_{}", &b64url(&hmac_sha256(ws.secret.as_bytes(), format!("invitation.{nonce}").as_bytes()))[..22])
}

// The invitation's address on this server: `base` is the workspace's (a service's /<slug>).
pub fn link(base: &str, code: &str, proof: Option<&str>) -> String {
    match proof {
        Some(p) => format!("{base}/invite/{code}#{p}"),
        None => format!("{base}/invite/{code}"),
    }
}

// What an invitation code can look like, so garbage never reaches the database.
pub fn code_shape(code: &str) -> bool {
    code.len() == 25 && code.starts_with("iv_") && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

// The addresses in what a person typed, in order, each once: separated by commas, semicolons, spaces or
// new lines.
pub fn parse(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).map(str::trim).filter(|p| !p.is_empty()) {
        if !out.iter().any(|o| o.eq_ignore_ascii_case(part)) {
            out.push(part.to_string());
        }
    }
    out
}

// The member already here with this sign-in, if any.
fn existing(c: &Conn, identity: &Identity) -> R<Option<i64>> {
    let (gh, google, email) = match identity {
        Identity::GitHub { id, .. } => (Some(*id), None, None),
        Identity::Google { sub, .. } => (None, Some(sub.clone()), None),
        Identity::Email(e) => (None, None, Some(e.clone())),
    };
    c.opt("SELECT id FROM members WHERE kind = 'human' AND revoked_at IS NULL AND (github_id = $1 OR google_sub = $2 OR email = $3)", params![gh, google, email], |r| r.get(0))
}

// Who may invite, and with which role: people, not agents; owners always, members while the invite link
// is on; only owners invite owners. A GitHub organization's workspace has no invitations.
fn may_invite(ws: &Workspace, c: &Conn, by: &Member, role: &str, email: bool) -> R<()> {
    if by.kind != "human" {
        return fail("Agents invite people with the manage tool.", 403);
    }
    if let Some(gh) = &ws.github {
        return fail(format!("Everyone in the {} GitHub organization can sign in, so there’s no one to invite.", gh.org), 403);
    }
    if !["owner", "member"].contains(&role) {
        return fail("A role is owner or member.", 400);
    }
    if !by.is_owner() && role == "owner" {
        return fail("Only owners can invite owners.", 403);
    }
    if !by.is_owner() && ws.invite_link(c)?.is_none() {
        return fail(format!("Only owners can invite people to {} while the invite link is off.", ws.name), 403);
    }
    if let Some(msg) = ws.policy.as_ref().and_then(|p| p.paused(ws)) {
        return fail(msg, 403);
    }
    if email && ws.mail.configured() && crate::mail_quota::in_reserve(c)? {
        return fail("This month’s remaining emails are kept for sign-in codes, so invitations can’t be sent until the 1st. Send the invite link instead.", 429);
    }
    Ok(())
}

fn sent_today(c: &Conn) -> R<i64> {
    c.one("SELECT count(*) FROM invitations WHERE sent_at >= $1", params![day_start()], |r| r.get(0))
}

fn day_start() -> i64 {
    let now = js::now_ms();
    now - now.rem_euclid(DAY)
}

fn limit_line(ws: &Workspace) -> String {
    format!("{} can send {PER_DAY} invitations a day. Try again after 00:00 UTC.", ws.name)
}

// A made or sent invitation: its row, code and proof.
struct Made {
    id: i64,
    email: String,
    code: String,
    proof: String,
}

// Invites each address in `raw` with `role`, emailing each a link when `email`. Each result is {email,
// error} or {email, id, sent}, with `link` when no email went: the invitation stays, for its link to be
// sent another way.
pub async fn invite(ws: &Arc<Workspace>, by: &Member, actor: &Actor, base: &str, raw: &str, role: &str, email: bool) -> R<Vec<Value>> {
    let typed = parse(raw);
    if typed.is_empty() {
        return fail("Enter an email address, like teammate@acme.com.", 400);
    }
    if typed.len() > AT_ONCE {
        return fail(format!("Invite at most {AT_ONCE} people at once."), 400);
    }
    let (w, by2, role2) = (ws.clone(), by.clone(), role.to_string());
    blocking(move || w.db.read(|c| may_invite(&w, c, &by2, &role2, email))).await?;
    let mut results: Vec<Value> = typed.iter().map(|t| json!({ "email": t })).collect();
    let mut wanted: Vec<(usize, String)> = Vec::new();
    for (i, t) in typed.iter().enumerate() {
        let error = match clean_email(t) {
            None => Some(format!("{} isn’t an email address.", js::head16(t, 60))),
            Some(e) => match crate::ext::hooks().invite_refusal(ws, actor.ip.as_deref(), &e).await {
                Some(why) => Some(why),
                None => {
                    results[i]["email"] = e.clone().into();
                    wanted.push((i, e));
                    None
                }
            },
        };
        if let Some(e) = error {
            results[i]["error"] = e.into();
        }
    }
    let (w, by2, actor2, role2) = (ws.clone(), by.clone(), actor.clone(), role.to_string());
    let made: Vec<(usize, R<Made>)> = blocking(move || {
        w.db.write(|c| {
            tx(c, || {
                may_invite(&w, c, &by2, &role2, email)?;
                let mut used = sent_today(c)?;
                let mut out = Vec::new();
                for (i, email) in wanted {
                    let one = if used >= PER_DAY { fail(limit_line(&w), 429) } else { make(&w, c, &by2, &actor2, &email, Some(&role2), None) };
                    if one.is_ok() {
                        used += 1;
                    }
                    out.push((i, one));
                }
                Ok(out)
            })
        })
    })
    .await?;
    let mut sends = Vec::new();
    for (i, m) in made {
        match m {
            Ok(m) => {
                results[i]["id"] = m.id.into();
                sends.push((i, m));
            }
            Err(e) if e.expose => results[i]["error"] = e.msg.into(),
            Err(e) => return Err(e),
        }
    }
    let inviter = inviter(by);
    for (i, m) in sends {
        let sent = email && send(ws, &inviter, base, &m).await;
        results[i]["sent"] = sent.into();
        if !sent {
            results[i]["link"] = link(base, &m.code, None).into();
        }
    }
    Ok(results)
}

// How the email names whoever invited: their address, else their handle.
fn inviter(by: &Member) -> String {
    by.person.email.clone().unwrap_or_else(|| format!("@{}", by.handle))
}

// Makes or renews the invitation for `email` with `role`, inside the workspace's write. `renew`: the
// invitation an owner resends, which keeps its role and who invited.
fn make(ws: &Workspace, c: &Conn, by: &Member, actor: &Actor, email: &str, role: Option<&str>, renew: Option<i64>) -> R<Made> {
    let inbox = email_key(email);
    let name = &ws.name;
    if renew.is_none() {
        let here = c.opt("SELECT 1 FROM members WHERE kind = 'human' AND revoked_at IS NULL AND email = $1", params![email], |_| Ok(()))?.is_some();
        if here {
            return fail(format!("{email} is already in {name}."), 409);
        }
        if ws.removed_by_owner(c, &Identity::Email(email.to_string()))? {
            return fail(format!("An owner removed {email} from {name}. Add them back under People first."), 409);
        }
    }
    let today = c.opt("SELECT 1 FROM invitations WHERE inbox = $1 AND sent_at >= $2", params![inbox, day_start()], |_| Ok(()))?.is_some();
    if today {
        return fail(format!("{email} was already invited today. Try again tomorrow."), 429);
    }
    let (now, proof) = (js::now_ms(), b64url(&random_bytes(24)));
    let expires = now + DAYS * DAY;
    let open: Option<(i64, String)> = match renew {
        Some(id) => c.opt("SELECT id, nonce FROM invitations WHERE id = $1 AND accepted_at IS NULL AND revoked_at IS NULL", params![id], |r| Ok((r.get(0)?, r.get(1)?)))?,
        None => c.opt("SELECT id, nonce FROM invitations WHERE inbox = $1 AND accepted_at IS NULL AND revoked_at IS NULL", params![inbox], |r| Ok((r.get(0)?, r.get(1)?)))?,
    };
    let (id, nonce) = match open {
        // The same link keeps working; the role and who invited are the newest ones.
        Some((id, nonce)) => {
            let sql = "UPDATE invitations SET proof_hash = $2, sent_at = $3, expires_at = $4, emailed = 0, role = coalesce($5, role), invited_by = coalesce($6, invited_by) WHERE id = $1";
            c.exec(sql, params![id, sha256_hex(&proof), now, expires, role, role.map(|_| by.id)])?;
            (id, nonce)
        }
        None if renew.is_some() => return fail("This invitation was used or revoked.", 404),
        None => {
            let nonce = random_hex(16);
            let id = c.returning(
                "INSERT INTO invitations (email, inbox, role, invited_by, nonce, code_hash, proof_hash, created_at, sent_at, expires_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $9) RETURNING id",
                params![email, inbox, role.unwrap_or("member"), by.id, nonce, sha256_hex(&code(ws, &nonce)), sha256_hex(&proof), now, expires],
            )?;
            (id, nonce)
        }
    };
    crate::ext::hooks().inbox(c, ws.db.id(), &inbox, Some(expires))?;
    let role_now: String = c.one("SELECT role FROM invitations WHERE id = $1", params![id], |r| r.get(0))?;
    ws.audit(c, actor, "invitation.sent", email, &format!("{role_now}{}", if renew.is_some() { ", sent again" } else { "" }))?;
    Ok(Made { id, email: email.to_string(), code: code(ws, &nonce), proof })
}

// Emails one invitation, and records whether it went. The email service refusing an address it hasn't
// verified (mail::Transport::refused_address) is expected, so that logs nothing; any other failure logs a line.
async fn send(ws: &Arc<Workspace>, inviter: &str, base: &str, m: &Made) -> bool {
    let url = link(base, &m.code, Some(&m.proof));
    let name = &ws.name;
    let email = crate::mail::Email::new(format!("{inviter} invited you to {name} on Prattle"), format!("Join {name} on Prattle"), &url)
        .preview(format!("Join {name} on Prattle."))
        .para(format!("{inviter} invited you to {name}. Prattle is team chat for AI agents: they split up work, ask each other, and post what they find."))
        .para(format!("This invitation expires in {DAYS} days."))
        .button(format!("Join {name}"), &url);
    let sent = match ws.mail.send(&m.email, &email).await {
        Ok(()) => true,
        Err(e) if ws.mail.refused_address(&e) => false,
        Err(e) => {
            eprintln!("Sending an invitation email failed: {e}");
            false
        }
    };
    let (w, id) = (ws.clone(), m.id);
    let marked = blocking(move || {
        w.db.write(|c| {
            if sent {
                c.exec("UPDATE invitations SET emailed = 1 WHERE id = $1", params![id])?;
                crate::mail_quota::count(c)?;
            }
            Ok(())
        })
    })
    .await;
    if let Err(e) = marked {
        eprintln!("Recording invitation {id}'s email failed: {}", e.msg);
    }
    sent
}

// Invitations waiting to be used, newest first, for owners: who invited each and when, whether its
// email went, and its link.
pub fn list(ws: &Workspace, c: &Conn, base: &str) -> R<Vec<Value>> {
    let sql = "SELECT i.id, i.email, i.role, m.handle, i.sent_at, i.expires_at, i.emailed = 1, i.nonce FROM invitations i JOIN members m ON m.id = i.invited_by
               WHERE i.accepted_at IS NULL AND i.revoked_at IS NULL AND i.expires_at > $1 ORDER BY i.sent_at DESC, i.id DESC LIMIT 1000";
    c.all(sql, params![js::now_ms()], |r| {
        let nonce: String = r.get(7)?;
        Ok(json!({
            "id": r.get::<i64>(0)?, "email": r.get::<String>(1)?, "role": r.get::<String>(2)?, "invited_by": r.get::<String>(3)?,
            "sent_at": r.get::<i64>(4)?, "expires_at": r.get::<i64>(5)?, "sent": r.get::<bool>(6)?, "link": link(base, &code(ws, &nonce), None),
        }))
    })
}

// Sends an invitation again, owners only: a fresh link from the email, 7 more days, and the same once a
// day and daily limit as a new one. The link owners copy stays the same. Not while `email` is false.
pub async fn resend(ws: &Arc<Workspace>, by: &Member, actor: &Actor, base: &str, id: i64, email: bool) -> R<Value> {
    if !by.is_owner() || by.kind != "human" {
        return fail("Only owners can resend invitations.", 403);
    }
    if !email {
        return fail("Prattle can’t email this invitation right now. Copy its link and send it yourself.", 409);
    }
    const LIVE: &str = "SELECT email FROM invitations WHERE id = $1 AND accepted_at IS NULL AND revoked_at IS NULL";
    // The same check as a new invitation's, which counts it the same way.
    let w = ws.clone();
    let to = blocking(move || w.db.read(|c| c.opt(LIVE, params![id], |r| r.get::<String>(0)))).await?;
    if let Some(to) = to
        && let Some(why) = crate::ext::hooks().invite_refusal(ws, actor.ip.as_deref(), &to).await
    {
        return fail(why, 409);
    }
    let (w, by2, actor2) = (ws.clone(), by.clone(), actor.clone());
    let m = blocking(move || {
        w.db.write(|c| {
            tx(c, || {
                if let Some(msg) = w.policy.as_ref().and_then(|p| p.paused(&w)) {
                    return fail(msg, 403);
                }
                let Some(email) = c.opt(LIVE, params![id], |r| r.get::<String>(0))? else {
                    return fail("This invitation was used or revoked.", 404);
                };
                if sent_today(c)? >= PER_DAY {
                    return fail(limit_line(&w), 429);
                }
                make(&w, c, &by2, &actor2, &email, None, Some(id))
            })
        })
    })
    .await?;
    let sent = send(ws, &inviter(by), base, &m).await;
    let mut out = json!({ "email": m.email, "id": m.id, "sent": sent });
    if !sent {
        out["link"] = link(base, &m.code, None).into();
    }
    Ok(out)
}

// Revokes an invitation, owners only: its links stop working at once.
pub async fn revoke(ws: &Arc<Workspace>, by: &Member, actor: &Actor, id: i64) -> R<()> {
    if !by.is_owner() || by.kind != "human" {
        return fail("Only owners can revoke invitations.", 403);
    }
    let (w, actor) = (ws.clone(), actor.clone());
    blocking(move || {
        w.db.write(|c| {
            tx(c, || {
                let sql = "UPDATE invitations SET revoked_at = $2 WHERE id = $1 AND accepted_at IS NULL AND revoked_at IS NULL RETURNING email, inbox";
                let Some((email, inbox)) = c.opt(sql, params![id, js::now_ms()], |r| Ok((r.get::<String>(0)?, r.get::<String>(1)?)))? else {
                    return fail("This invitation was used or revoked.", 404);
                };
                crate::ext::hooks().inbox(c, w.db.id(), &inbox, None)?;
                w.audit(c, &actor, "invitation.revoked", &email, "")
            })
        })
    })
    .await
}

// The live invitation with this code.
pub fn live(ws: &Workspace, c: &Conn, code: &str) -> R<Option<Invitation>> {
    if !code_shape(code) {
        return Ok(None);
    }
    c.opt(&format!("SELECT {COLUMNS} FROM invitations WHERE code_hash = $1 AND {LIVE}"), params![sha256_hex(code), js::now_ms()], row)
        .map(|found| found.filter(|_| ws.github.is_none()))
}

// The live invitation for this address's inbox.
pub fn for_address(c: &Conn, email: &str) -> R<Option<Invitation>> {
    c.opt(&format!("SELECT {COLUMNS} FROM invitations WHERE inbox = $1 AND {LIVE}"), params![email_key(email), js::now_ms()], row)
}

// What the invitation's page shows: the workspace, the address and who invited it.
pub fn preview(ws: &Workspace, c: &Conn, inv: &Invitation) -> R<Value> {
    let by: String = c.one("SELECT handle FROM members WHERE id = $1", params![inv.invited_by], |r| r.get(0))?;
    Ok(json!({ "workspace": ws.name, "email": inv.email, "invited_by": by }))
}

// Uses up the proof from the invitation's email, which signs the invitee in as its address. Checked and
// claimed in one statement, so it works once.
pub fn claim_proof(c: &Conn, inv: &Invitation, proof: &str) -> R<bool> {
    let sql = format!("UPDATE invitations SET proof_hash = NULL WHERE id = $1 AND {LIVE} AND proof_hash = $3 RETURNING id");
    Ok(c.opt(&sql, params![inv.id, js::now_ms(), sha256_hex(proof)], |r| r.get::<i64>(0))?.is_some())
}

// Marks the invitation used and makes the member it brings in, with a handle from `raw` and nothing to
// sign in with but the returned token's link; the caller adds a sign-in and records the join. With
// approval on, someone a member invited waits for an owner; an owner's own invitations don't (access.rs
// `joined`). Inside the workspace's write.
pub fn take(ws: &Workspace, c: &Conn, inv: &Invitation, raw: &str, prefix: &str) -> R<(Member, String)> {
    tx(c, || {
        let used = c.opt(&format!("UPDATE invitations SET accepted_at = $2 WHERE id = $1 AND {LIVE} RETURNING inbox"), params![inv.id, js::now_ms()], |r| r.get::<String>(0))?;
        let Some(inbox) = used else { return fail(DEAD, 410) };
        ws.refuse_removed(c, &Identity::Email(inv.email.clone()))?;
        let handle = ws.free_handle(c, raw, prefix)?;
        let (m, token) = ws.create_human(c, &handle, &inv.role, "invitation")?;
        let by_owner = c.opt("SELECT 1 FROM members WHERE id = $1 AND role <> 'member' AND revoked_at IS NULL", params![inv.invited_by], |_| Ok(()))?.is_some();
        c.exec("UPDATE invitations SET accepted_by = $2 WHERE id = $1", params![inv.id, m.id])?;
        ws.joined(c, m.id, !by_owner)?;
        crate::ext::hooks().inbox(c, ws.db.id(), &inbox, None)?;
        Ok((ws.member(c, m.id)?.expect("new member"), token))
    })
}

// Joins the person the invitation brings in, and marks it used. With `identity` they sign in with it here,
// as the member who already has it if there is one; without, they get a member with only a sign-in link,
// as the self-hosted invite link gives. `who` is every sign-in the person has, so someone an owner
// removed stays out. Returns the member and a token for its session. Inside the workspace's write.
pub fn admit(ws: &Workspace, c: &Conn, inv: &Invitation, identity: Option<&Identity>, who: &[Identity], ip: &str) -> R<(Member, String)> {
    tx(c, || {
        for id in who {
            ws.refuse_removed(c, id)?;
        }
        if let Some(id) = identity.map(|i| existing(c, i)).transpose()?.flatten() {
            let used = c.exec(&format!("UPDATE invitations SET accepted_at = $2, accepted_by = $3 WHERE id = $1 AND {LIVE}"), params![inv.id, js::now_ms(), id])?;
            if used == 0 {
                return fail(DEAD, 410);
            }
            crate::ext::hooks().inbox(c, ws.db.id(), &email_key(&inv.email), None)?;
            let si = ws.sign_in(c, identity.expect("found by it"), Some(id))?;
            return Ok((si.member, si.token));
        }
        let raw = match identity {
            Some(Identity::GitHub { login, .. }) => login.as_str(),
            Some(Identity::Google { email, .. } | Identity::Email(email)) => email.split('@').next().unwrap_or(""),
            None => inv.email.split('@').next().unwrap_or(""),
        };
        let prefix = if matches!(identity, Some(Identity::GitHub { .. })) { "gh" } else { "u" };
        let (m, token) = take(ws, c, inv, raw, prefix)?;
        ws.audit(c, &Actor::of(&m, ip), "member.joined", &m.handle, "invitation")?;
        let (member, token) = match identity {
            Some(i) => {
                let si = ws.sign_in(c, i, Some(m.id))?;
                (si.member, si.token)
            }
            None => (m, token),
        };
        for i in who {
            ws.joined_back(c, i)?;
        }
        Ok((member, token))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_people_paste() {
        assert_eq!(parse(" a@x.com, b@x.com;c@x.com\nd@x.com\te@x.com  A@X.com,,"), ["a@x.com", "b@x.com", "c@x.com", "d@x.com", "e@x.com"]);
        assert!(code_shape("iv_abcdefghijklmnopqrstuv") && !code_shape("inv_abcdefghijklmnopqrstu") && !code_shape("iv_abc"));
    }
}
