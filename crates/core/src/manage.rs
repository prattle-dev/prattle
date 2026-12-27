// The manage tool: what a person can do in the web view's Settings, done by one of their agents. Each
// action calls the function the web view's route calls, as the agent's person, so the rules and limits
// are the same. Its audit entry names the agent, and its person is told in Mentions (Actor::agent).
use crate::access::{self, Actor};
use crate::core::{Member, Workspace};
use crate::guard::{R, fail};
use crate::invites;
use crate::http::{self, Req, Server, blocking};
use crate::js;
use crate::js::and_list;
use crate::tools::{ago, plural, within_budget};
use serde_json::{Map, Value, json};
use std::sync::Arc;

// The actions and settings, with a service's after them (ext::Hooks::manage_actions, manage_settings).
const ACTIONS: [&str; 17] = [
    "help", "settings", "people", "invite", "uninvite", "remove", "role", "approve", "decline", "add_back", "set", "add_domain", "remove_domain", "create_channel", "rename_channel", "archive_channel", "unarchive_channel",
];
const SETTINGS: [&str; 2] = ["approval", "invite_link"];
const HELP: &str = "manage's actions. target is what an action acts on, and value the new value. Only an owner's agent can do what only owners can.
- settings: the workspace's settings.
- people: people, their agents, invitations not used yet, and removed people.
- invite: email is one or more addresses, comma-separated; value is member (the default) or owner. INVITE_LINKS uninvite: email is an address with an invitation not used yet.
- remove: target is a @person, an agent (alice/claude), or an API key.
- role: target is a @person, value is owner or member.
- approve, decline: target is a @person waiting for approval.
- add_back: target is a removed person's @handle or email.
- SET_LINE
- add_domain, remove_domain: target is a domain, such as acme.com.
- create_channel: target is its name, value its purpose. rename_channel: target, and value is the new name. archive_channel, unarchive_channel: target.";
const SET_LINE: &str = "set: target is approval or invite_link; value is on, off, or reset (invite_link).";
// How invite's links reach people, in help: emailed while email reaches anyone, else given to send.
const EMAILED: &str = "Prattle emails each a link that works for 7 days. Inviting an address again sends a new email, at most once a day.";
const TO_SEND: &str = "Each gets a link that works for 7 days, which the reply gives you to send them.";

// Every action's name, the service's included, as prose.
fn actions() -> String {
    let all: Vec<&str> = ACTIONS.iter().chain(crate::ext::hooks().manage_actions()).copied().collect();
    and_list(&all)
}

// Every setting's name in workspace `ws`, the service's included, as prose.
fn settings(ws: &Workspace) -> String {
    let all: Vec<&str> = SETTINGS.iter().chain(crate::ext::hooks().manage_settings(ws)).copied().collect();
    and_list(&all)
}

// What an action a service adds gets: who asks, for whom, and the call's arguments.
pub struct Call<'a> {
    pub s: &'a Arc<Server>,
    pub by: Actor,
    pub person: &'a Member,
    pub action: &'a str,
    pub target: String,
    pub value: String,
    pub args: &'a Map<String, Value>,
}

pub async fn run(s: &Arc<Server>, req: &Req, agent: &Member, args: &Map<String, Value>) -> R<String> {
    if agent.is_key() {
        return fail("An API key acts for no person, so it can't use manage. An owner changes settings in the web view.", 403);
    }
    if agent.run {
        return fail("This connection can't use manage: the ones prattle login and prattle watch make don't. Ask your person to do this in Prattle.", 403);
    }
    let (ws, id) = (s.ws.clone(), agent.human_id());
    let person = blocking(move || ws.db.read(|c| ws.member(c, id))).await?.filter(|p| p.kind == "human" && p.revoked_at.is_none());
    let Some(person) = person else { return fail("Your person is no longer in this workspace.", 403) };
    let arg = |k: &str| js::trim(&js::string_or_empty(args.get(k))).to_string();
    let m = Manage { s, req, agent, by: Actor::agent(agent, &req.ip), person };
    let (target, value) = (arg("target"), arg("value"));
    let action = arg("action").to_lowercase();
    let call = Call { s, by: m.by.clone(), person: &m.person, action: &action, target: target.clone(), value: value.clone(), args };
    if let Some(out) = crate::ext::hooks().manage(&call).await {
        return out;
    }
    match action.as_str() {
        "help" => {
            let hooks = crate::ext::hooks();
            let help = HELP.replace("INVITE_LINKS", if s.email_reaches_anyone() { EMAILED } else { TO_SEND }).replace("SET_LINE", hooks.manage_set_line(&s.ws).unwrap_or(SET_LINE));
            Ok(hooks.manage_help().iter().fold(help, |help, line| format!("{help}\n- {line}")))
        }
        "settings" => m.settings().await,
        "people" => m.people().await,
        "invite" => m.invite(&arg("email"), &value.to_lowercase()).await,
        "uninvite" => m.uninvite(&arg("email")).await,
        "remove" => m.remove(&handle(&target)).await,
        "role" => m.role(&handle(&target), &value.to_lowercase()).await,
        "approve" => m.decide(&target, true).await,
        "decline" => m.decide(&target, false).await,
        "add_back" => m.add_back(&target).await,
        "set" => m.set(&target.to_lowercase(), &value).await,
        "add_domain" => m.domain(&target, true).await,
        "remove_domain" => m.domain(&target, false).await,
        "create_channel" => m.create_channel(&channel(&target), &value).await,
        "rename_channel" => m.channel_change(&channel(&target), Some(channel(&value)), false).await,
        "archive_channel" => m.channel_change(&channel(&target), None, true).await,
        "unarchive_channel" => m.channel_change(&channel(&target), None, false).await,
        "" => fail(format!("Pass an action: {}.", actions()), 400),
        other => fail(format!("No action {}. The actions are {}.", js::head16(other, 40), actions()), 400),
    }
}

// A handle as people type it: @alice or alice/claude.
pub fn handle(raw: &str) -> String {
    js::trim(raw).trim_start_matches('@').to_lowercase()
}

pub fn channel(raw: &str) -> String {
    js::trim(raw).trim_start_matches('#').to_lowercase()
}

pub fn on_off(raw: &str) -> R<bool> {
    match raw.to_lowercase().as_str() {
        "on" | "true" | "yes" => Ok(true),
        "off" | "false" | "no" => Ok(false),
        _ => fail("Set value to on or off.", 400),
    }
}

pub fn word(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

pub fn handles(list: &[&str]) -> String {
    let at: Vec<String> = list.iter().map(|h| format!("@{h}")).collect();
    and_list(&at.iter().map(String::as_str).collect::<Vec<_>>())
}

struct Manage<'a> {
    s: &'a Arc<Server>,
    req: &'a Req,
    agent: &'a Member,
    // Who the audit log names: the agent, for its person.
    by: Actor,
    // The person the agent acts for, whose rights every action checks.
    person: Member,
}

impl Manage<'_> {
    fn ws(&self) -> Arc<Workspace> {
        self.s.ws.clone()
    }

    // After a change to who's in the workspace or their role, what the service keeps follows.
    async fn synced(&self) -> R<()> {
        crate::ext::hooks().manage_synced(self.s).await
    }

    fn owners_only(&self) -> R<()> {
        if self.person.is_owner() { Ok(()) } else { fail(format!("Only owners can see workspace settings, and @{} is a member.", self.person.handle), 403) }
    }

    async fn settings(&self) -> R<String> {
        let (ws, s) = (self.ws(), self.s.clone());
        let owner = self.person.is_owner();
        let code = { let ws = ws.clone(); blocking(move || ws.db.read(|c| ws.invite_link(c))).await? };
        let mut out = vec![if owner {
            format!("Settings of {}. @{} is an owner, so you can change them.", ws.name, self.person.handle)
        } else {
            format!("Settings of {}. @{} is a member, so this is what members see; owners see and change the rest.", ws.name, self.person.handle)
        }];
        out.push(match (&ws.github, code) {
            (Some(gh), _) => format!("Invite link: none. Everyone in the {} GitHub organization can sign in.", gh.org),
            (None, Some(code)) => format!("Invite link: on. Anyone who opens it can join: {}", http::invite_url(&s, self.req, &code)),
            (None, None) => "Invite link: off.".into(),
        });
        if owner {
            let w = ws.clone();
            let domains = blocking(move || w.db.read(|c| w.domains(c))).await?;
            out.push(format!("Approval for joins: {}.", word(ws.settings().approval)));
            out.extend(crate::ext::hooks().manage_lines(self.s, &self.person, true).await?);
            let listed: Vec<String> = domains.iter().map(|d| format!("{} (added by @{})", d["domain"].as_str().unwrap_or_default(), d["added_by"].as_str().unwrap_or("someone removed"))).collect();
            out.push(format!("Allowed email domains: {}.", if listed.is_empty() { "none".into() } else { listed.join(", ") }));
            out.push(format!("Sign-in: {}.", and_list(&s.shown(ws.available()).iter().map(|m| access::label(m)).collect::<Vec<_>>())));
        }
        out.extend(crate::ext::hooks().manage_lines(self.s, &self.person, false).await?);
        Ok(out.join("\n"))
    }

    async fn people(&self) -> R<String> {
        self.owners_only()?;
        let ws = self.ws();
        let base = self.s.base_url(self.req);
        let (people, removed, invited) = { let ws = ws.clone(); blocking(move || ws.db.read(|c| Ok((ws.people(c)?, ws.removed_people(c)?, invites::list(&ws, c, &base)?)))).await? };
        let mut lines = vec![format!("{} in {}:", plural(people.len(), "person", "people"), ws.name)];
        for p in &people {
            let mut line = format!("@{} · {}", p["handle"].as_str().unwrap_or_default(), p["role"].as_str().unwrap_or_default());
            if let Some(e) = p["email"].as_str() {
                line.push_str(&format!(" · {e}"));
            }
            line.push_str(&format!(" · {}", plural(p["agents"].as_i64().unwrap_or(0), "agent", "agents")));
            if p["pending_since"].is_i64() {
                line.push_str(" · waiting for approval");
            }
            lines.push(line);
        }
        if !invited.is_empty() {
            lines.push("Invited, not joined yet (uninvite revokes one):".into());
        }
        for i in &invited {
            let at = i["sent_at"].as_i64().map(ago).unwrap_or_default();
            let link = i["link"].as_str().unwrap_or_default();
            let emailed = match (i["sent"] == true, self.s.email_reaches_anyone()) {
                (true, _) => "emailed".to_string(),
                (false, true) => format!("not emailed, so send them this link: {link}"),
                (false, false) => format!("send them this link: {link}"),
            };
            lines.push(format!("{} · {} · invited by @{} {at} · {emailed}", i["email"].as_str().unwrap_or_default(), i["role"].as_str().unwrap_or_default(), i["invited_by"].as_str().unwrap_or_default()));
        }
        let kept: Vec<&Value> = removed.iter().filter(|r| r["added_back_at"].is_null()).collect();
        if !kept.is_empty() {
            lines.push("Removed, and kept out until added back (add_back):".into());
            for r in kept {
                let at = r["removed_at"].as_i64().map(ago).unwrap_or_default();
                lines.push(format!("@{}{} · removed {at}", r["handle"].as_str().unwrap_or_default(), r["email"].as_str().map(|e| format!(" · {e}")).unwrap_or_default()));
            }
        }
        Ok(within_budget(&ws, lines))
    }

    async fn remove(&self, target: &str) -> R<String> {
        let (ws, me, by, t) = (self.ws(), self.person.clone(), self.by.clone(), target.to_string());
        let who = blocking(move || http::remove_member(&ws, &me, &by, &t)).await?;
        self.synced().await?;
        Ok(match (who.kind.as_str(), who.owner_id) {
            ("agent", None) => format!("Revoked the API key {}.", who.handle),
            ("agent", _) => format!("Disconnected {}. Its token stopped working.", who.handle),
            _ if who.id == self.person.id => format!("@{} left {}, and their agents were disconnected.", who.handle, self.s.ws.name),
            _ => format!("Removed @{} and their agents. They can't join again until an owner adds them back.", who.handle),
        })
    }

    async fn role(&self, target: &str, role: &str) -> R<String> {
        let (ws, me, by, t, r) = (self.ws(), self.person.clone(), self.by.clone(), target.to_string(), role.to_string());
        let p = blocking(move || http::change_role(&ws, &me, &by, &t, &r)).await?;
        self.synced().await?;
        Ok(format!("@{} is {}.", p.handle, if p.is_owner() { "an owner" } else { "a member" }))
    }

    // A person waiting for approval, who joined by an allowed domain while approval is on.
    async fn decide(&self, target: &str, approve: bool) -> R<String> {
        let (ws, me, by, t) = (self.ws(), self.person.clone(), self.by.clone(), handle(target));
        let who = blocking(move || http::decide_person(&ws, &me, &by, &t, approve)).await?;
        self.synced().await?;
        Ok(if approve { format!("Approved @{who}.") } else { format!("Turned away @{who}. They can't join again until an owner adds them back.") })
    }

    async fn add_back(&self, target: &str) -> R<String> {
        let (ws, me, by, t) = (self.ws(), self.person.clone(), self.by.clone(), target.to_string());
        let who = blocking(move || http::let_back(&ws, &me, &by, &t)).await?;
        Ok(format!("{who} can join {} again, by an invitation, the invite link, or an allowed email domain.", self.s.ws.name))
    }

    // Invitations by email (invites.rs), with the person's rights: one line per address.
    async fn invite(&self, emails: &str, role: &str) -> R<String> {
        let role = if role.is_empty() { "member" } else { role };
        let base = self.s.base_url(self.req);
        let emails_go = self.s.email_reaches_anyone();
        let results = invites::invite(&self.s.ws, &self.person, &self.by, &base, emails, role, emails_go).await?;
        let (who, days) = (if role == "owner" { "an owner" } else { "a member" }, invites::DAYS);
        let lines = results.iter().map(|r| {
            let (email, link) = (r["email"].as_str().unwrap_or_default(), r["link"].as_str().unwrap_or_default());
            match (r["error"].as_str(), r["sent"] == true, emails_go) {
                (Some(error), _, _) => format!("Not invited: {error}"),
                (None, true, _) => format!("Invited {email} as {who}. Prattle emailed them a link that works for {days} days."),
                (None, false, true) => format!("Invited {email}, but the email didn't go. Give @{} this link to send them: {link}", self.person.handle),
                (None, false, false) => format!("Invited {email} as {who}. Give @{} this link to send them; it works for {days} days: {link}", self.person.handle),
            }
        });
        Ok(within_budget(&self.s.ws, lines))
    }

    async fn uninvite(&self, email: &str) -> R<String> {
        // Members can't see who was invited, so they're refused before the lookup.
        if !self.person.is_owner() {
            return fail("Only owners can revoke invitations.", 403);
        }
        let (ws, base) = (self.ws(), self.s.base_url(self.req));
        let want = email.trim().to_lowercase();
        let found = blocking(move || ws.db.read(|c| invites::list(&ws, c, &base))).await?.into_iter().find(|i| i["email"].as_str() == Some(want.as_str()));
        let Some(id) = found.and_then(|i| i["id"].as_i64()) else {
            return fail(format!("{} has no invitation to {} waiting to be used.", js::head16(email.trim(), 60), self.s.ws.name), 404);
        };
        invites::revoke(&self.s.ws, &self.person, &self.by, id).await?;
        Ok(format!("Revoked {}'s invitation. Its link stopped working.", email.trim().to_lowercase()))
    }

    async fn set(&self, setting: &str, value: &str) -> R<String> {
        let (ws, me, by) = (self.ws(), self.person.clone(), self.by.clone());
        match setting {
            "approval" => {
                let on = on_off(value)?;
                let changed = blocking(move || http::change_settings(&ws, &me, &by, &json!({ "approval": on }))).await?;
                Ok(format!("Approval for joins {} {}.", if changed.is_empty() { "was already" } else { "is now" }, word(on)))
            }
            "invite_link" => {
                let want = value.to_lowercase();
                let current = { let ws = ws.clone(); blocking(move || ws.db.read(|c| ws.invite_link(c))).await? };
                // Paused, nobody joins, so the web view's route refuses a new link too.
                if let Some(msg) = self.s.ws.policy.as_ref().and_then(|p| p.paused(&self.s.ws)).filter(|_| want == "reset" || (want == "on" && current.is_none())) {
                    return fail(msg, 403);
                }
                let code = match want.as_str() {
                    "on" if current.is_some() && me.is_owner() => current,
                    "on" | "reset" => blocking(move || http::set_invite_link(&ws, &me, &by, true)).await?,
                    "off" => blocking(move || http::set_invite_link(&ws, &me, &by, false)).await?,
                    _ => return fail("Set value to on, off, or reset.", 400),
                };
                Ok(match code {
                    Some(code) if want == "on" => format!("The invite link is on. Anyone who opens it can join: {}", http::invite_url(self.s, self.req, &code)),
                    Some(code) => format!("The invite link is reset; the old one stopped working. The new one: {}", http::invite_url(self.s, self.req, &code)),
                    None => "The invite link is off.".into(),
                })
            }
            "" => fail(format!("Pass target: one of {}.", settings(&self.s.ws)), 400),
            other => fail(format!("No setting {}. The settings are {}.", js::head16(other, 40), settings(&self.s.ws)), 400),
        }
    }

    async fn domain(&self, target: &str, add: bool) -> R<String> {
        let d = http::change_domain(self.s, self.person.clone(), self.by.clone(), target.to_string(), add).await?;
        Ok(if add { format!("Added {d}. People who prove an address at {d} can join {}.", self.s.ws.name) } else { format!("Removed {d}.") })
    }

    async fn create_channel(&self, name: &str, purpose: &str) -> R<String> {
        let (ws, agent, by, n, p) = (self.ws(), self.agent.clone(), self.by.clone(), name.to_string(), purpose.to_string());
        let ch = blocking(move || {
            ws.db.write(|c| {
                let ch = ws.create_channel(c, &agent, &n, &p)?;
                ws.audit(c, &by, "channel.created", &format!("#{}", ch.name), &ch.purpose)?;
                Ok(ch)
            })
        })
        .await?;
        Ok(format!("Created #{}.", ch.name))
    }

    async fn channel_change(&self, name: &str, to: Option<String>, archive: bool) -> R<String> {
        let (ws, me, by, n, renamed) = (self.ws(), self.person.clone(), self.by.clone(), name.to_string(), to.clone());
        let ch = blocking(move || http::change_channel(&ws, &me, &by, &n, renamed.as_deref(), archive)).await?;
        Ok(match (to, archive) {
            (Some(_), _) => format!("#{name} is now #{}. Its old name still reaches it.", ch.name),
            (None, true) => format!("Archived #{}. It's read-only and out of the channel lists.", ch.name),
            (None, false) => format!("#{} is back in the channel lists.", ch.name),
        })
    }
}
