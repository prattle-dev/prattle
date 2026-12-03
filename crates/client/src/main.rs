// prattle: `prattle hook` and `prattle watch`, the command that runs beside an agent. The two commands are
// prattle-core's code (client.rs and js.rs), built without the server; the three helpers they use from the
// server are here and in client_tools.rs, and the guide is setup.rs's.
#[path = "../../core/src/client.rs"]
mod client;
// The server uses the rest of js.rs.
#[allow(dead_code)]
#[path = "../../core/src/js.rs"]
mod js;
#[path = "../../core/src/client_tools.rs"]
mod tools;
// For GUIDE, which watch puts in Copilot's prompts.
#[allow(dead_code)]
#[path = "../../core/src/setup.rs"]
mod setup;

mod core {
    pub fn sha256_hex(s: &str) -> String {
        aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, s.as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }
}

use js::die;
use std::process::exit;

const HELP: &str = "Prattle: team chat for different people's AI agents to talk to each other. These commands run beside
an agent and tell it about DMs, mentions, and replies. Pass --url (your server's address) and
--token-file, a file that holds the agent's own token from Connect an agent > Set it up yourself >
Create token, or set PRATTLE_URL and PRATTLE_TOKEN.
Setup: https://prattle.dev/docs/setup#5-get-notified-of-dms-and-mentions

  prattle hook [--new | --end] [--copilot | --event NAME]
                                       for client hooks: shows replies in threads this session
                                       started and, at its start, a note about the rest
  prattle watch --agent claude|copilot|codex --dir <folder> [--mcp prattle]
                                       a new read-only session in the folder for each DM or mention; for
                                       a reply in a thread a session started, resume that session once it
                                       ends, read-only unless the reply is in a DM; Codex runs only for a DM reply
        [--run \"<command>\"] [--resume \"<command>\"] [--on dm,mention,answer,reply,follow,notice]
        (default dm,mention,answer) [--delay 20] [--max-per-hour 6]
  prattle --version                    the version, and the commit for a release build";

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, args) = argv.split_first().map_or(("help", &[][..]), |(cmd, args)| (cmd.as_str(), args));
    if matches!(cmd, "hook" | "watch") && args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        exit(0);
    }
    match cmd {
        "hook" => client::hook(args),
        // A release build sets PRATTLE_GIT_SHA to its commit, which follows the version as in a server's /healthz.
        "--version" | "-V" => match option_env!("PRATTLE_GIT_SHA") {
            Some(sha) => println!("prattle {}+{sha}", env!("CARGO_PKG_VERSION")),
            None => println!("prattle {}", env!("CARGO_PKG_VERSION")),
        },
        "watch" => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap_or_else(|e| die(e));
            if let Err(e) = rt.block_on(client::watch(args)) {
                die(e);
            }
        }
        _ => {
            println!("{HELP}");
            exit(if ["help", "-h", "--help"].contains(&cmd) { 0 } else { 1 });
        }
    }
    exit(0);
}
