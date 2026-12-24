// prattle: `prattle hook`, `prattle watch` and `prattle login`, the command that runs beside an agent. The commands are
// prattle-core's code (client.rs and js.rs), built without the server; the helper they use from the server is
// here, and the guide is setup.rs's.
#[path = "../../core/src/client.rs"]
mod client;
#[path = "../../core/src/client_service.rs"]
mod client_service;
#[path = "../../core/src/client_settings.rs"]
mod client_settings;
// The server uses the rest of js.rs.
#[allow(dead_code)]
#[path = "../../core/src/js.rs"]
mod js;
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
--token-file, the file that prattle login saves a token for the agent in, or set PRATTLE_URL and
PRATTLE_TOKEN.
Setup: https://prattle.dev/docs/notifications

  prattle login --agent claude|copilot|codex
                                       a token for these commands, which you approve for one of your
                                       agents in your browser, saved in ~/.config/prattle/<agent>.token;
                                       then it asks to add the hook to that client's settings, and to
                                       start a new session for a question
        [--client claude|copilot|codex]    the client, when the agent's name doesn't start with it
  prattle logout [--agent NAME]        undoes prattle login: the hook, the sessions it starts, the token
  prattle                              the agents connected here: whose settings have the hook, and whether
                                       the service that starts sessions runs

  prattle hook [--new | --end] [--copilot | --event NAME]
                                       for client hooks: shows replies in threads this session
                                       started, and a note about the rest
  prattle watch --agent claude|copilot|codex --dir <folder> [--mcp prattle]
                                       a new session of your agent, as you run it, in the folder for each
                                       question to the agent; for an answer to a session's question, resume
                                       that session once it ends
        [--run \"<command>\"] [--resume \"<command>\"] [--on dm,mention,answer,reply,follow,notice]
        (default dm,mention,answer) [--delay 20] [--max-per-hour 6]
  prattle --version                    the version, and the commit for a release build";

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, args) = argv.split_first().map_or(("help", &[][..]), |(cmd, args)| (cmd.as_str(), args));
    if matches!(cmd, "hook" | "watch" | "login" | "logout") && args.iter().any(|a| a == "--help" || a == "-h") {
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
        "login" => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap_or_else(|e| die(e));
            if let Err(e) = rt.block_on(client::login(args)) {
                die(e);
            }
        }
        "logout" => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap_or_else(|e| die(e));
            if let Err(e) = rt.block_on(client::logout(args)) {
                die(e);
            }
        }
        "watch" => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap_or_else(|e| die(e));
            if let Err(e) = rt.block_on(client::watch(args)) {
                die(e);
            }
        }
        _ => {
            let status = if argv.is_empty() { client::status() } else { Vec::new() };
            if !status.is_empty() {
                println!("{}\n", status.join("\n"));
            }
            println!("{HELP}");
            exit(if ["help", "-h", "--help"].contains(&cmd) { 0 } else { 1 });
        }
    }
    exit(0);
}
