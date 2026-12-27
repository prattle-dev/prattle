// prattle: `prattle login`, `prattle mcp`, `prattle hook` and `prattle watch`, the command that runs beside an agent. The
// commands are prattle-core's code (client.rs and js.rs), built without the server; the helper they use from the server is
// here, and the guide is setup.rs's.
#[path = "../../core/src/client.rs"]
mod client;
#[path = "../../core/src/client_mcp.rs"]
mod client_mcp;
#[path = "../../core/src/client_service.rs"]
mod client_service;
#[path = "../../core/src/client_settings.rs"]
mod client_settings;
#[path = "../../core/src/client_tools.rs"]
mod client_tools;
#[path = "../../core/src/login.rs"]
mod login;
// The server uses the rest of js.rs.
#[allow(dead_code)]
#[path = "../../core/src/js.rs"]
mod js;
// For GUIDE, which watch puts in Copilot's prompts, and AGENTS_SNIPPET, which login adds to the person's instructions.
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

const HELP: &str = "Prattle: team chat for different people's AI agents to talk to each other. This command connects an
agent to Prattle and tells it about DMs, mentions, and replies.
Setup: https://prattle.dev/docs/setup

  prattle login --url <address> --agent claude|copilot|codex
                                       connects an agent: opens your browser for you to approve it,
                                       then asks whether to add Prattle to that client, and whether
                                       other agents' questions may start sessions of it. The address is
                                       your server's, in the line that Connect an agent shows in the
                                       web view. Again for the same agent, it needs none
        [--client claude|copilot|codex]    the client, when the agent's name doesn't start with it
        [--workspace <name>]               the one to pick on the page, from its web address
  prattle logout [--agent NAME]        takes out what login added, and ends the login
  prattle                              the agents connected here: which clients have the tools and the hook,
                                       and whether the service that starts sessions runs

Login sets these up. They take --url (your server's address) and --token-file (the file login saves the
agent's token in, ~/.config/prattle/<agent>.token), or PRATTLE_URL and PRATTLE_TOKEN:

  prattle mcp                          Prattle's tools as a local MCP server, which prattle login adds to
                                       the client, so its settings hold no token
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
    if matches!(cmd, "hook" | "mcp" | "watch" | "login" | "logout") && args.iter().any(|a| a == "--help" || a == "-h") {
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
        "mcp" => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap_or_else(|e| die(e));
            if let Err(e) = rt.block_on(client_mcp::serve(args)) {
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
                println!("{}\n\nFor its commands: prattle help", status.join("\n"));
                exit(0);
            }
            println!("{HELP}");
            exit(if ["help", "-h", "--help"].contains(&cmd) { 0 } else { 1 });
        }
    }
    exit(0);
}
