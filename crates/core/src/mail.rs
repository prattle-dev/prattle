// The one email sender: sign-in codes, invitations and other notices.
// PRATTLE_EMAIL_SMTP_URL sends through an SMTP server, such as a mail provider's or Google Workspace's
// relay; a service can bring its own way to send instead (ext::Hooks::mail, Mail::with). With neither,
// emails are printed to the output (development). Replies to any of them go to PRATTLE_EMAIL_REPLY_TO
// when it's set.
use crate::access::clean_email;
use crate::ext::Pending;
use crate::js;
use lettre::message::{Mailbox, MultiPart};
use lettre::message::header::{HeaderName, HeaderValue};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use std::sync::Arc;
use std::time::Duration;

// lettre's timeout covers only the TCP connect, so a whole SMTP send gets this long.
const SMTP_SEND: Duration = Duration::from_secs(20);

#[derive(Clone, Default)]
pub struct Mail {
    from: String,
    reply_to: Option<String>,
    via: Via,
}

#[derive(Clone, Default)]
enum Via {
    #[default]
    Print,
    Smtp { transport: Box<AsyncSmtpTransport<Tokio1Executor>>, from: Mailbox },
    Service(Arc<dyn Transport>),
}

// A way to send that a service brings (ext::Hooks::mail), such as an email provider's API.
pub trait Transport: Send + Sync {
    fn send<'a>(&'a self, email: Outgoing<'a>) -> Pending<'a, Result<(), String>>;
    // Whether it reaches any address, and why.
    fn reaches_anyone(&self) -> Pending<'_, Result<(bool, &'static str), String>>;
    // Whether a send's error means it doesn't email that address yet, as an email API's sandbox refuses an
    // address it hasn't verified.
    fn refused_address(&self, _err: &str) -> bool {
        false
    }
}

// One email as a Transport gets it: the template's parts, rendered (Email::text and Email::html), and its
// headers.
pub struct Outgoing<'a> {
    pub from: &'a str,
    pub reply_to: Option<&'a str>,
    pub to: &'a str,
    pub subject: &'a str,
    pub text: &'a str,
    pub html: &'a str,
    pub headers: &'a [(&'a str, String)],
}

impl Mail {
    pub fn from_env() -> Result<Mail, String> {
        if let Some(service) = crate::ext::hooks().mail() {
            return service;
        }
        let reply_to = reply_to()?;
        let Some(url) = js::env("PRATTLE_EMAIL_SMTP_URL") else { return Ok(Mail { reply_to, ..Mail::default() }) };
        let (from, mailbox) = sender("PRATTLE_EMAIL_SMTP_URL")?;
        Ok(Mail { from, reply_to, via: Via::Smtp { transport: Box::new(smtp_transport(&url)?), from: mailbox } })
    }

    // Sends through a service's own transport, from PRATTLE_EMAIL_FROM with replies to PRATTLE_EMAIL_REPLY_TO.
    // `set` names the setting that chose it, for the error when PRATTLE_EMAIL_FROM is missing.
    pub fn with(transport: Arc<dyn Transport>, set: &str) -> Result<Mail, String> {
        let reply_to = reply_to()?;
        let (from, _) = sender(set)?;
        Ok(Mail { from, reply_to, via: Via::Service(transport) })
    }

    // Whether emails go out; otherwise they're printed.
    pub fn configured(&self) -> bool {
        !matches!(self.via, Via::Print)
    }

    // Whether emails reach any address, and why.
    pub async fn reaches_anyone(&self) -> Result<(bool, &'static str), String> {
        match &self.via {
            Via::Print => Ok((false, "emails are only printed")),
            Via::Smtp { .. } => Ok((true, "the SMTP server can email anyone")),
            Via::Service(t) => t.reaches_anyone().await,
        }
    }

    // Whether a send's error means the sender doesn't email that address yet (Transport::refused_address).
    pub fn refused_address(&self, err: &str) -> bool {
        matches!(&self.via, Via::Service(t) if t.refused_address(err))
    }

    // The one way to send an email: the template's HTML and the plain text made from the same content, plus
    // one-click unsubscribe headers when it has a link that stops it.
    pub async fn send(&self, to: &str, email: &Email) -> Result<(), String> {
        let (subject, text, html) = (&email.subject, email.text(), email.html());
        let headers: Vec<(&str, String)> = email.stop.iter().flat_map(|s| [("List-Unsubscribe", format!("<{s}>")), ("List-Unsubscribe-Post", "List-Unsubscribe=One-Click".to_string())]).collect();
        match &self.via {
            Via::Print => {
                println!("Email to {to}: {subject}\n{text}\n");
                Ok(())
            }
            Via::Service(t) => t.send(Outgoing { from: &self.from, reply_to: self.reply_to.as_deref(), to, subject, text: &text, html: &html, headers: &headers }).await,
            Via::Smtp { transport, from } => {
                let message = self.smtp_message(from, to, subject, &text, &html, &headers)?;
                match tokio::time::timeout(SMTP_SEND, transport.send(message)).await {
                    Ok(sent) => sent.map(drop).map_err(|e| format!("the SMTP server: {e}")),
                    Err(_) => Err(format!("the SMTP server didn't finish within {} seconds", SMTP_SEND.as_secs())),
                }
            }
        }
    }

    fn smtp_message(&self, from: &Mailbox, to: &str, subject: &str, text: &str, html: &str, headers: &[(&str, String)]) -> Result<Message, String> {
        let mailbox = |a: &str| a.parse::<Mailbox>().map_err(|e| format!("{a}: {e}"));
        let mut m = Message::builder().message_id(None).from(from.clone()).to(mailbox(to)?).subject(subject);
        if let Some(r) = &self.reply_to {
            m = m.reply_to(mailbox(r)?);
        }
        for (k, v) in headers {
            m = m.raw_header(HeaderValue::new(HeaderName::new_from_ascii(k.to_string()).map_err(|e| e.to_string())?, v.clone()));
        }
        m.multipart(MultiPart::alternative_plain_html(text.to_string(), html.to_string())).map_err(|e| e.to_string())
    }
}

// Waits for an email on a blocking thread, a job's or a webhook's. `what` names the emails in the error
// a single-threaded runtime gives.
pub fn block_on(sending: impl Future<Output = Result<(), String>>, what: &str) -> Result<(), String> {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(rt) if rt.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(|| rt.block_on(sending)),
        Ok(_) => Err(format!("{what} can't be sent from a single-threaded runtime")),
        Err(_) => tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?.block_on(sending),
    }
}

// For HTML text and attribute values.
pub fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

// The emails' look, after the website's light theme in what email clients render: Geist where it's
// installed, else the system's font (Gmail loads no web fonts); reading text in --t-2; links in --t-1,
// underlined; supporting text in --t-3.
const FONT: &str = "Geist,-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif";
const TEXT: &str = "font-size:15.5px;line-height:25px;color:#3d3f45";
const LINK: &str = "color:#1b1b1d;text-decoration:underline";
const MUTED: &str = "color:#6a6c72";
const SMALL: &str = "font-size:12.5px;line-height:18px;color:#6a6c72";
// A section's title inside an email's body.
const TITLE: &str = "font-size:17.5px;line-height:25px;font-weight:500;color:#1b1b1d";

// What an email says. Every email goes out through Mail::send as one of these, so each has the logo, a
// heading, its blocks, an optional button and the one-line footer, as HTML (html) and as plain text made
// from the same content (text).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Email {
    pub subject: String,
    // What inbox lists show after the subject; the first paragraph when empty.
    pub preview: String,
    pub heading: String,
    pub blocks: Vec<Block>,
    // The one button: its label and the address it opens.
    pub button: Option<(String, String)>,
    // An address on the site the email is from: the logo and the footer link to its origin.
    pub home: String,
    // A link that stops emails like this one: in the footer, and in one-click unsubscribe headers.
    pub stop: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Para(Vec<Run>),
    // A section's title inside the body.
    Title(String),
    // A bulleted list, one item to a line.
    List(Vec<Vec<Run>>),
    // A sign-in code, large enough to read off a phone.
    Code(String),
}

// Text, or a link with the text it shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Run {
    Text(String),
    Link(String, String),
}

impl Email {
    pub fn new(subject: impl Into<String>, heading: impl Into<String>, home: impl Into<String>) -> Email {
        Email { subject: subject.into(), heading: heading.into(), home: home.into(), ..Email::default() }
    }

    pub fn preview(mut self, text: impl Into<String>) -> Email {
        self.preview = text.into();
        self
    }

    pub fn para(self, text: impl Into<String>) -> Email {
        self.block(Block::Para(vec![Run::Text(text.into())]))
    }

    pub fn paras(self, texts: impl IntoIterator<Item = String>) -> Email {
        texts.into_iter().fold(self, Email::para)
    }

    pub fn block(mut self, block: Block) -> Email {
        self.blocks.push(block);
        self
    }

    pub fn button(mut self, label: impl Into<String>, link: impl Into<String>) -> Email {
        self.button = Some((label.into(), link.into()));
        self
    }

    pub fn stop(mut self, link: impl Into<String>) -> Email {
        self.stop = Some(link.into());
        self
    }

    // The site's origin and host, from `home`.
    fn origin(&self) -> (String, String) {
        let origin = self.home.split_once("://").map(|(scheme, rest)| format!("{scheme}://{}", rest.split(['/', '#', '?']).next().unwrap_or_default())).unwrap_or_default();
        let host = origin.split_once("://").map(|(_, h)| h.to_string()).unwrap_or_default();
        (origin, host)
    }

    // The plain-text part: the heading, each block, the button as "Label: link", and the footer's links, a blank
    // line apart, but a title right above its block.
    pub fn text(&self) -> String {
        let mut text = self.heading.clone();
        let mut after_title = false;
        for b in &self.blocks {
            text.push_str(if after_title { "\n" } else { "\n\n" });
            text.push_str(&b.text());
            after_title = matches!(b, Block::Title(_));
        }
        let tail = self.button.iter().map(|(label, link)| format!("{label}: {link}")).chain([self.origin().0]).chain(self.stop.iter().map(|s| format!("Stop these emails: {s}")));
        for line in tail {
            text.push_str("\n\n");
            text.push_str(&line);
        }
        text + "\n"
    }

    // The HTML part, in the layout every email shares: the logo, the heading, the blocks, the button, and under
    // a rule one line: the site's host, linked home, then the link that stops these emails. The logo links home
    // too, only where it is: an inline link around a block image would take the whole row. It's brand/v3's black
    // lockup on a white plate with one bubble's width of clear space (web/public/assets/email-logo-1.png, at
    // 3x): an image, since email clients drop SVG, and on a plate, since Gmail's apps darken an email's colors
    // but not its images. The text starts where the lockup does, inside the plate. The button is a 40px pill in
    // Ink, #3e45d1, the brand's color for buttons. White, with no card: a frame would hold the code's box.
    pub fn html(&self) -> String {
        let (origin, host) = self.origin();
        let preview = match self.blocks.iter().find(|b| matches!(b, Block::Para(_))) {
            Some(first) if self.preview.is_empty() => first.text(),
            _ => self.preview.clone(),
        };
        let body: String = self.blocks.iter().enumerate().map(|(i, b)| b.html(i == 0, self.blocks.get(i + 1), self.button.is_some())).collect();
        let button = self.button.as_ref().map_or_else(String::new, |(label, link)| {
            let [label, link] = [label, link].map(|s| escape_html(s));
            format!(r#"<table role="presentation" cellpadding="0" cellspacing="0"><tr><td style="background:#3e45d1;border-radius:999px"><a href="{link}" style="display:inline-block;padding:9px 18px;font-size:14.5px;line-height:22px;font-weight:500;color:#ffffff;text-decoration:none">{label}</a></td></tr></table>"#)
        });
        let stop = self.stop.as_ref().map(|s| format!(" &nbsp;·&nbsp; <a href=\"{}\" style=\"{MUTED}\">Stop these emails</a>", escape_html(s))).unwrap_or_default();
        let [heading, preview, origin, host] = [&self.heading, &preview, &origin, &host].map(|s| escape_html(s));
        format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta name="color-scheme" content="light"><meta name="supported-color-schemes" content="light"><title>{heading}</title></head>
<body style="margin:0;padding:0;background:#ffffff">
<div style="display:none;max-height:0;overflow:hidden;opacity:0">{preview}</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="background:#ffffff"><tr><td align="center" style="padding:32px 12px 48px">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="max-width:504px;font-family:{FONT};color:#1b1b1d">
<tr><td><a href="{origin}/" style="display:block;width:128px"><img src="{origin}/assets/email-logo-1.png" width="128" height="47" alt="Prattle" style="display:block;border:0"></a></td></tr>
<tr><td style="padding:20px 11px 0">
<h1 style="margin:0 0 12px;font-size:23px;line-height:30px;font-weight:500;letter-spacing:-0.69px;color:#1b1b1d">{heading}</h1>
{body}{button}
<div style="margin:32px 0 0;padding:16px 0 0;border-top:1px solid #e3e3e7"><p style="margin:0;{SMALL}"><a href="{origin}/" style="{MUTED}">{host}</a>{stop}</p></div>
</td></tr></table>
</td></tr></table>
</body></html>"#
        )
    }
}

impl Block {
    // As plain text: a link as "text (address)", or the address alone when it shows itself; a list item that is
    // one link puts its address on the next line.
    pub fn text(&self) -> String {
        let runs = |runs: &[Run]| -> String {
            runs.iter()
                .map(|r| match r {
                    Run::Text(t) => t.clone(),
                    Run::Link(t, l) if t == l => l.clone(),
                    Run::Link(t, l) => format!("{t} ({l})"),
                })
                .collect()
        };
        match self {
            Block::Para(r) => runs(r),
            Block::Title(t) | Block::Code(t) => t.clone(),
            Block::List(items) => items
                .iter()
                .map(|item| match item.as_slice() {
                    [Run::Link(t, l)] if t != l => format!("- {t}\n  {l}"),
                    _ => format!("- {}", runs(item)),
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    // As HTML. Blocks are 16px apart; a title has 24px above it and sits close to its list; a code's box and
    // the paragraph before it, and the last block before the button, have 24px under them.
    fn html(&self, first: bool, next: Option<&Block>, button: bool) -> String {
        let runs = |runs: &[Run]| -> String {
            runs.iter()
                .map(|r| match r {
                    Run::Text(t) => escape_html(t),
                    // An address that shows itself may break anywhere to fit a phone.
                    Run::Link(t, l) if t == l => format!("<a href=\"{0}\" style=\"{LINK};word-break:break-all\">{0}</a>", escape_html(l)),
                    Run::Link(t, l) => format!("<a href=\"{}\" style=\"{LINK}\">{}</a>", escape_html(l), escape_html(t)),
                })
                .collect()
        };
        let under: u32 = match next {
            None if button => 24,
            None => 0,
            Some(Block::Code(_)) => 24,
            _ => 16,
        };
        match self {
            Block::Para(r) => format!("<p style=\"margin:0 0 {under}px;{TEXT}\">{}</p>\n", runs(r)),
            Block::Title(t) => format!("<p style=\"margin:{} 0 8px;{TITLE}\">{}</p>\n", if first { "0" } else { "8px" }, escape_html(t)),
            Block::List(items) => {
                let items: String = items.iter().map(|item| format!("<li style=\"margin:0 0 4px;{TEXT}\">{}</li>", runs(item))).collect();
                format!("<ul style=\"margin:0 0 {}px;padding:0 0 0 20px\">{items}</ul>\n", under.saturating_sub(4))
            }
            Block::Code(code) => format!(
                "<div style=\"margin:0 0 24px;padding:16px 18px 16px 24px;border-radius:9px;background:#f5f5f8;text-align:center;font-family:'Geist Mono',ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:31px;line-height:40px;font-weight:500;letter-spacing:6px;color:#1b1b1d\">{}</div>\n",
                escape_html(code)
            ),
        }
    }
}

// A sign-in code's email: the code large enough to read off a phone, then a button for the link, which works
// as the code does. `what` finishes "Enter this code to", and `action` labels the button.
pub fn code_email(subject: String, what: &str, action: &str, code: &str, link: &str) -> Email {
    Email::new(subject, "Your sign-in code", link)
        .preview(format!("Your code is {code}. It expires in 15 minutes."))
        .para(format!("Enter this code to {what}. It expires in 15 minutes."))
        .block(Block::Code(code.to_string()))
        .button(action, link)
}

fn reply_to() -> Result<Option<String>, String> {
    match js::env("PRATTLE_EMAIL_REPLY_TO") {
        Some(raw) => Ok(Some(clean_email(&raw).ok_or_else(|| format!("PRATTLE_EMAIL_REPLY_TO must be one email address, like hello@example.com, not {raw}."))?)),
        None => Ok(None),
    }
}

// PRATTLE_EMAIL_FROM, which `set` needs.
fn sender(set: &str) -> Result<(String, Mailbox), String> {
    let Some(from) = js::env("PRATTLE_EMAIL_FROM") else { return Err(format!("{set} is set, so also set PRATTLE_EMAIL_FROM to the address emails come from, like Prattle <signin@example.com>.")) };
    let mailbox = from.parse().map_err(|_| format!("PRATTLE_EMAIL_FROM must be an address like Prattle <signin@example.com>, not {from}."))?;
    Ok((from, mailbox))
}

// smtps://user:password@host:465 connects with TLS. smtp://user:password@host:587 must upgrade with
// STARTTLS before it sends the password or any email. Errors never repeat the URL, which holds the password.
fn smtp_transport(raw: &str) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
    let bad = || "PRATTLE_EMAIL_SMTP_URL must look like smtps://user:password@smtp.example.com:465 for TLS, or smtp://user:password@smtp.example.com:587 for STARTTLS.".to_string();
    let u = url::Url::parse(raw).map_err(|_| bad())?;
    let host = u.host_str().filter(|h| !h.is_empty()).ok_or_else(bad)?.trim_start_matches('[').trim_end_matches(']');
    let builder = match u.scheme() {
        "smtps" => AsyncSmtpTransport::<Tokio1Executor>::relay(host),
        "smtp" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host),
        _ => return Err(bad()),
    }
    .map_err(|e| format!("PRATTLE_EMAIL_SMTP_URL: {e}"))?;
    let mut builder = builder.timeout(Some(Duration::from_secs(10)));
    if let Some(port) = u.port() {
        builder = builder.port(port);
    }
    if !u.username().is_empty() {
        let decode = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
        builder = builder.credentials(Credentials::new(decode(u.username()), decode(u.password().unwrap_or_default())));
    }
    Ok(builder.build())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail() -> Mail {
        Mail { from: "Prattle <signin@prattle.dev>".into(), reply_to: Some("hello@prattle.dev".into()), via: Via::Print }
    }

    #[test]
    fn smtp_messages_carry_reply_to_and_extra_headers() {
        let from: Mailbox = "Prattle <signin@prattle.dev>".parse().unwrap();
        let headers = [("List-Unsubscribe", "<https://prattle.dev/api/notices/off?t=1.2.x>".to_string()), ("List-Unsubscribe-Post", "List-Unsubscribe=One-Click".to_string())];
        let m = mail().smtp_message(&from, "ana@acme.com", "Your Prattle notices", "Hi.\n", "<p>Hi.</p>", &headers).unwrap();
        let text = String::from_utf8(m.formatted()).unwrap();
        for line in [
            "From: Prattle <signin@prattle.dev>\r\n",
            "To: ana@acme.com\r\n",
            "Reply-To: hello@prattle.dev\r\n",
            "Subject: Your Prattle notices\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative;",
            "List-Unsubscribe: <https://prattle.dev/api/notices/off?t=1.2.x>\r\n",
            "List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n",
        ] {
            assert!(text.contains(line), "{line:?} in\n{text}");
        }
        assert!(text.contains("Message-ID: <"), "{text}");
        for part in ["Content-Type: text/plain; charset=utf-8", "Hi.", "Content-Type: text/html; charset=utf-8", "<p>Hi.</p>"] {
            assert!(text.contains(part), "{part:?} in\n{text}");
        }
    }

    #[test]
    fn every_email_is_the_template_in_both_parts() {
        let code = code_email("012345 is your code".into(), "sign in to <Acme> & Co", "Sign in", "012345", "https://app.acme.com/signin/email#t\"x");
        let html = code.html();
        for part in [
            "<title>Your sign-in code</title>",
            ">Your code is 012345. It expires in 15 minutes.</div>",
            ">Enter this code to sign in to &lt;Acme&gt; &amp; Co. It expires in 15 minutes.</p>",
            ">012345</div>",
            "href=\"https://app.acme.com/signin/email#t&quot;x\"",
            "<a href=\"https://app.acme.com/\" style=\"display:block;width:128px\"><img src=\"https://app.acme.com/assets/email-logo-1.png\"",
            "border-top:1px solid #e3e3e7\"><p style=\"margin:0;font-size:12.5px;line-height:18px;color:#6a6c72\"><a href=\"https://app.acme.com/\" style=\"color:#6a6c72\">app.acme.com</a></p></div>",
        ] {
            assert!(html.contains(part), "{part:?} in\n{html}");
        }
        assert_eq!(
            code.text(),
            "Your sign-in code\n\nEnter this code to sign in to <Acme> & Co. It expires in 15 minutes.\n\n012345\n\nSign in: https://app.acme.com/signin/email#t\"x\n\nhttps://app.acme.com\n"
        );

        // A notice with no button: a title, a list with links, a paragraph with one, and the link that stops it.
        let link = |t: &str, l: &str| Run::Link(t.into(), l.into());
        let digest = Email::new("Acme: 2 messages", "Acme: 2 messages", "https://prattle.dev/acme/")
            .block(Block::Title("Waiting on you".into()))
            .block(Block::List(vec![vec![link("olga/claude: OK?", "https://prattle.dev/acme/m1")], vec![Run::Text("ben@acme.example".into())]]))
            .block(Block::Para(vec![Run::Text("Send them the invite link: ".into()), link("https://prattle.dev/join/x", "https://prattle.dev/join/x")]))
            .block(Block::Para(vec![link("Turn on the invite link", "https://prattle.dev/acme/settings/people"), Run::Text(" to invite them.".into())]))
            .stop("https://prattle.dev/api/notices/off?t=1");
        assert_eq!(
            digest.text(),
            "Acme: 2 messages\n\nWaiting on you\n- olga/claude: OK?\n  https://prattle.dev/acme/m1\n- ben@acme.example\n\nSend them the invite link: https://prattle.dev/join/x\n\nTurn on the invite link (https://prattle.dev/acme/settings/people) to invite them.\n\nhttps://prattle.dev\n\nStop these emails: https://prattle.dev/api/notices/off?t=1\n"
        );
        let html = digest.html();
        assert!(!html.contains("#3e45d1"), "no button");
        for part in [
            "opacity:0\">Send them the invite link: https://prattle.dev/join/x</div>",
            "<p style=\"margin:0 0 8px;font-size:17.5px",
            "<a href=\"https://prattle.dev/acme/m1\" style=\"color:#1b1b1d;text-decoration:underline\">olga/claude: OK?</a>",
            "word-break:break-all\">https://prattle.dev/join/x</a>",
            ">prattle.dev</a> &nbsp;·&nbsp; <a href=\"https://prattle.dev/api/notices/off?t=1\" style=\"color:#6a6c72\">Stop these emails</a></p></div>",
        ] {
            assert!(html.contains(part), "{part:?} in\n{html}");
        }
    }
}
