// Adds Prattle's hook to a client's settings, for `prattle login`: Claude Code's settings.json, Codex's hooks.json, and a
// file of Prattle's own in Copilot CLI's hooks folder. An edit keeps everything else in the file, comments and layout
// too, and the file as it was is saved beside it first.
use crate::js;
use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstObject, CstRootNode, CstStringLit};
use jsonc_parser::json;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Client {
    Claude,
    Copilot,
    Codex,
}

// What an edit did, or None when the file already ran the hook with this token.
#[derive(Debug, PartialEq)]
pub struct Edit {
    pub text: String,
    // The events that got the hook, or whose hook now names another server.
    pub events: Vec<&'static str>,
    // Whether the file runs the hook with this token file for another server.
    pub moved: bool,
}

impl Client {
    // The client that runs the agent `name`, as setup names agents: claude, claude-2.
    pub fn of(name: &str) -> Option<Client> {
        [("claude", Client::Claude), ("copilot", Client::Copilot), ("codex", Client::Codex)].into_iter().find(|(c, _)| name == *c || name.strip_prefix(c).is_some_and(|rest| rest.starts_with('-'))).map(|(_, c)| c)
    }
    pub fn name(self) -> &'static str {
        match self {
            Client::Claude => "Claude Code",
            Client::Copilot => "Copilot CLI",
            Client::Codex => "Codex",
        }
    }
    // Where the client reads its hooks. CLAUDE_CONFIG_DIR, COPILOT_HOME and CODEX_HOME move it, as they do for the client.
    pub fn path(self) -> Option<PathBuf> {
        let (var, default, file) = match self {
            Client::Claude => ("CLAUDE_CONFIG_DIR", ".claude", "settings.json"),
            Client::Copilot => ("COPILOT_HOME", ".copilot", "hooks/prattle.json"),
            Client::Codex => ("CODEX_HOME", ".codex", "hooks.json"),
        };
        let dir = js::env(var).map(PathBuf::from).or_else(|| Some(Path::new(&js::env("HOME")?).join(default)))?;
        Some(dir.join(file))
    }
    // The events the hook runs at, and what each adds to its command.
    fn events(self) -> [(&'static str, &'static str); 3] {
        match self {
            Client::Copilot => [("sessionStart", " --copilot"), ("postToolUse", " --copilot --new"), ("sessionEnd", " --end")],
            _ => [("SessionStart", ""), ("PostToolUse", " --new --event PostToolUse"), ("SessionEnd", " --end")],
        }
    }
    // The line that keeps the client from reading the settings `text`. Claude Code (seen on 2.1.355) and Codex
    // (load_hooks_json) take strict JSON and skip a whole file with a comment or a trailing comma.
    pub fn skips(self, text: &str) -> Option<usize> {
        serde_json::from_str::<serde_json::Value>(text).err().filter(|_| self != Client::Copilot).map(|e| e.line())
    }
    fn entry(self, command: String) -> CstInputValue {
        match self {
            Client::Copilot => json!({ "type": "command", "bash": command, "timeoutSec": 10 }),
            _ => json!({ "hooks": [{ "type": "command", "command": command }] }),
        }
    }
}

// The words of a shell command, with its quotes and backslashes taken out.
fn words(command: &str) -> Vec<String> {
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None);
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None | Some('"'), '\\') => word.get_or_insert_default().extend(chars.next()),
            (None, _) if c.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

// The --token-file (~/ as the home folder) and --url of a `prattle hook` command; None for another program's.
fn hook_of(command: &str) -> Option<(String, Option<String>)> {
    let words = words(command);
    let at = words.iter().position(|w| w == "hook")?;
    if !words.get(at.checked_sub(1)?)?.rsplit('/').next()?.starts_with("prattle") {
        return None;
    }
    let opt = |name: &str| words.iter().position(|w| w == name).and_then(|i| words.get(i + 1)).cloned();
    let file = opt("--token-file")?;
    let file = match (file.strip_prefix("~/"), js::env("HOME")) {
        (Some(rest), Some(home)) => format!("{}/{rest}", home.trim_end_matches('/')),
        _ => file,
    };
    Some((file, opt("--url")))
}

// The commands under one event: `command` (Claude Code, Codex) in each group's `hooks`, or `bash` (Copilot CLI).
fn commands(hooks: &CstObject, event: &str) -> Vec<CstStringLit> {
    let mut found = Vec::new();
    for item in hooks.array_value(event).map(|a| a.elements()).unwrap_or_default() {
        let Some(item) = item.as_object() else { continue };
        let inner = item.array_value("hooks").map(|a| a.elements()).unwrap_or_default().into_iter().filter_map(|h| h.as_object());
        found.extend(inner.chain([item.clone()]).flat_map(|o| ["command", "bash"].map(|k| o.get(k))).flatten().filter_map(|p| p.value()?.as_string_lit()));
    }
    found
}

// A client reads only the last of two entries by one name, and an edit would go to the first.
fn once(object: &CstObject, names: &[&str]) -> Result<(), String> {
    let mut seen: Vec<String> = object.properties().iter().filter_map(|p| p.decoded_name()).filter(|n| names.contains(&n.as_str())).collect();
    seen.sort_unstable();
    seen.windows(2).find(|w| w[0] == w[1]).map_or(Ok(()), |w| Err(format!("it has two \"{}\" entries", w[0])))
}

// `text`, a client's settings (None: no file), with the hook added at each event: `command` is `prattle hook` with its
// --url and --token-file, whose file is `token`. An event that already runs it for that token file stays as it is, unless
// it names another server than `url`. Ok(None) when nothing needs to change; Err says why the file can't be edited.
pub fn with_hook(client: Client, text: Option<&str>, command: &str, url: &str, token: &str) -> Result<Option<Edit>, String> {
    let fresh = if client == Client::Copilot { "{\n  \"version\": 1\n}\n" } else { "{}\n" };
    let text = text.filter(|t| !t.trim().is_empty()).unwrap_or(fresh);
    let root = CstRootNode::parse(text, &ParseOptions::default()).map_err(|e| format!("it isn't valid JSON ({e})"))?;
    let top = root.object_value().ok_or("it doesn't hold a JSON object")?;
    once(&top, &["hooks"])?;
    let hooks = top.object_value_or_create("hooks").ok_or("its \"hooks\" isn't an object")?;
    once(&hooks, &client.events().map(|(e, _)| e))?;
    let runs = |c: &CstStringLit| c.decoded_value().ok().and_then(|c| hook_of(&c)).filter(|(file, _)| file == token);
    let (mut events, mut moved) = (Vec::new(), false);
    for (event, flags) in client.events() {
        let whole = format!("{command}{flags}");
        let ours: Vec<_> = commands(&hooks, event).into_iter().filter_map(|c| Some((runs(&c)?.1, c))).collect();
        if ours.is_empty() {
            hooks.array_value_or_create(event).ok_or_else(|| format!("its \"{event}\" isn't a list"))?.append(client.entry(whole));
            events.push(event);
            continue;
        }
        // Only the address changes: the command may do more than run the hook. One with no --url reads PRATTLE_URL.
        for (server, c) in ours.iter().filter_map(|(server, c)| Some((server.as_ref().filter(|s| s.trim_end_matches('/') != url)?, c))) {
            let old = c.decoded_value().unwrap_or_default();
            let new = old.replacen(&format!("--url {server}"), &format!("--url {url}"), 1);
            if new == old {
                return Err("it runs Prattle's hook for another server".into());
            }
            c.set_raw_value(serde_json::to_string(&new).unwrap_or_default());
            events.push(event);
            moved = true;
        }
    }
    events.dedup();
    if events.is_empty() {
        return Ok(None);
    }
    let text = root.to_string();
    // What a client will read has to parse and hold the hook, whatever the file looked like.
    let again = CstRootNode::parse(&text, &ParseOptions::default()).ok().and_then(|r| r.object_value()?.object_value("hooks"));
    if !again.is_some_and(|h| client.events().iter().all(|(e, _)| commands(&h, e).iter().any(|c| runs(c).is_some()))) {
        return Err("adding to it didn't work".into());
    }
    Ok(Some(Edit { text, events, moved }))
}

// Saves `text` at `path`, through a link to the file it names, in one step and with the file's permissions, after saving
// the file as it was (`before`) beside `path`. Returns where that copy is; None when there was no file. Refuses when the
// file isn't as it was, or there's one now.
pub fn save(path: &Path, before: Option<&str>, text: &str) -> Result<Option<PathBuf>, String> {
    let shown = path.display();
    let changed = || format!("{shown} changed in the meantime, so nothing was added. Run prattle login again.");
    let real = if before.is_some() { std::fs::canonicalize(path).map_err(|e| format!("Couldn't open {shown}: {e}"))? } else { path.to_path_buf() };
    let (dir, name) = (real.parent().ok_or("It has no folder.")?, real.file_name().unwrap_or_default().to_string_lossy().into_owned());
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let create = |at: &Path, private: bool| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        }
        let mut file = options.open(at)?;
        let written = file.write_all(text.as_bytes()).and_then(|()| file.sync_all());
        written.inspect_err(|_| drop(std::fs::remove_file(at)))
    };
    let Some(before) = before else {
        return match create(&real, false) {
            Ok(()) => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(changed()),
            Err(e) => Err(format!("Couldn't save {shown}: {e}")),
        };
    };
    if std::fs::read_to_string(&real).ok().as_deref() != Some(before) {
        return Err(changed());
    }
    let stamp: String = js::iso(js::now_ms()).chars().take(19).filter(char::is_ascii_digit).collect();
    let copy = path.with_file_name(format!("{}.before-prattle-{stamp}", path.file_name().unwrap_or_default().to_string_lossy()));
    std::fs::copy(&real, &copy).map_err(|e| format!("Couldn't save a copy at {}: {e}", copy.display()))?;
    // Settings can hold keys, so only the person can read the new file until it has the old one's permissions.
    let part = dir.join(format!(".{name}.prattle-{}", std::process::id()));
    let written = create(&part, true).and_then(|()| std::fs::set_permissions(&part, std::fs::metadata(&real)?.permissions())).and_then(|()| std::fs::rename(&part, &real));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&part);
        return Err(format!("Couldn't save {shown}: {e}"));
    }
    Ok(Some(copy))
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://team.example.com";
    const TOKEN: &str = "/home/maya/.config/prattle/claude.token";
    const COMMAND: &str = "/home/maya/.local/bin/prattle hook --url https://team.example.com --token-file /home/maya/.config/prattle/claude.token";

    fn edit(client: Client, text: Option<&str>) -> Result<Option<Edit>, String> {
        with_hook(client, text, COMMAND, URL, TOKEN)
    }

    #[test]
    fn a_new_file_gets_the_hook_as_the_docs_write_it() {
        let made = edit(Client::Claude, None).unwrap().unwrap();
        assert_eq!(made.events, ["SessionStart", "PostToolUse", "SessionEnd"]);
        let v: serde_json::Value = serde_json::from_str(&made.text).unwrap();
        assert_eq!(v["hooks"]["PostToolUse"], serde_json::json!([{ "hooks": [{ "type": "command", "command": format!("{COMMAND} --new --event PostToolUse") }] }]));
        assert_eq!(edit(Client::Codex, Some(" \n")).unwrap().unwrap().text, made.text, "an empty file is no file");
        let copilot: serde_json::Value = serde_json::from_str(&edit(Client::Copilot, None).unwrap().unwrap().text).unwrap();
        assert_eq!((&copilot["version"], &copilot["hooks"]["postToolUse"]), (&1.into(), &serde_json::json!([{ "type": "command", "bash": format!("{COMMAND} --copilot --new"), "timeoutSec": 10 }])));
        assert_eq!(edit(Client::Claude, Some(&made.text)).unwrap(), None, "a second time changes nothing");
    }

    #[test]
    fn an_edit_only_adds() {
        // Comments, a trailing comma, tabs, another program's hooks at the same event, and a setting after them.
        let before = "{\n\t// Work laptop\n\t\"model\": \"opus\",\n\t\"hooks\": {\n\t\t\"PostToolUse\": [\n\t\t\t{ \"matcher\": \"Edit\", \"hooks\": [{ \"type\": \"command\", \"command\": \"prettier --write\" }] }, // format\n\t\t],\n\t},\n\t/* keep */ \"permissions\": { \"allow\": [\"Bash(git log:*)\"] },\n}\n";
        let after = edit(Client::Claude, Some(before)).unwrap().unwrap().text;
        let mut left = after.lines();
        for line in before.lines() {
            assert!(left.any(|l| l == line || l.trim_end_matches(',') == line.trim_end_matches(',')), "{line:?} is still there, in order:\n{after}");
        }
        assert!(after.contains("\n\t\t\"SessionStart\": ["), "the added lines are indented as the file is:\n{after}");
        let hooks = CstRootNode::parse(&after, &ParseOptions::default()).unwrap().object_value().unwrap().object_value("hooks").unwrap();
        assert_eq!(commands(&hooks, "PostToolUse").iter().map(|c| c.decoded_value().unwrap()).collect::<Vec<_>>(), ["prettier --write".to_string(), format!("{COMMAND} --new --event PostToolUse")]);
    }

    #[test]
    fn a_hook_for_the_same_token_is_not_added_twice() {
        // The lines the docs had people paste, for two agents. Only the one whose token this is counts.
        let line = |file: &str, url: &str, flags: &str| format!("[{{\"hooks\": [{{\"type\": \"command\", \"command\": \"prattle hook --url {url} --token-file {file}{flags}\"}}]}}]");
        let file = |f: &str, url: &str| format!("{{\"hooks\": {{\n  \"SessionStart\": {},\n  \"PostToolUse\": {},\n  \"SessionEnd\": {}\n}}}}\n", line(f, url, ""), line(f, url, " --new --event PostToolUse"), line(f, url, " --end"));
        assert_eq!(edit(Client::Claude, Some(&file(TOKEN, URL))).unwrap(), None);
        assert_eq!(edit(Client::Claude, Some(&file("'/home/maya/.config/prattle/claude.token'", URL))).unwrap(), None);
        let other = edit(Client::Claude, Some(&file("/home/maya/.config/prattle/claude-2.token", URL))).unwrap().unwrap();
        assert_eq!((other.events.len(), other.text.matches("claude-2.token").count(), other.text.matches("claude.token").count()), (3, 3, 3));
        // The token file now holds another server's token, so its hook has to name that server.
        let moved = edit(Client::Claude, Some(&file(TOKEN, "http://127.0.0.1:7340").replace("prattle hook", "date; prattle hook"))).unwrap().unwrap();
        assert_eq!(moved.text.matches("date; prattle hook").count(), 3, "and keep whatever else the command does");
        assert_eq!(edit(Client::Claude, Some(&file(TOKEN, "https://team.example.com/"))).unwrap(), None);
        assert_eq!((moved.moved, moved.events.len(), moved.text.matches("127.0.0.1").count(), moved.text.matches("prattle hook").count()), (true, 3, 0, 3));
        // A home folder with an apostrophe, quoted as `prattle login` quotes it.
        let (token, command) = ("/home/o'brien/.config/prattle/claude.token", r"'/home/o'\''brien/.local/bin/prattle' hook --url https://team.example.com --token-file '/home/o'\''brien/.config/prattle/claude.token'");
        let made = with_hook(Client::Claude, None, command, URL, token).unwrap().unwrap();
        assert_eq!(with_hook(Client::Claude, Some(&made.text), command, URL, token).unwrap(), None);
    }

    #[test]
    fn a_file_it_cannot_read_is_left_alone() {
        for bad in ["{\"hooks\": ", "[]", "{\"hooks\": []}", "{\"hooks\": {\"SessionStart\": {}}}", "{\"hooks\": {}, \"hooks\": {}}", "{\"hooks\": {\"SessionEnd\": [], \"SessionEnd\": []}}"] {
            assert!(edit(Client::Claude, Some(bad)).is_err(), "{bad}");
        }
        assert_eq!([Client::Claude.skips("{\n// x\n}"), Client::Codex.skips("{\"a\": 1,\n}"), Client::Claude.skips("{}")], [Some(2), Some(2), None]);
    }

    #[cfg(unix)]
    #[test]
    fn saving_keeps_a_link_its_file_and_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("prattle-settings-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("dotfiles")).unwrap();
        let (link, real) = (dir.join("settings.json"), dir.join("dotfiles/claude.json"));
        std::fs::write(&real, "{}").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let copy = save(&link, Some("{}"), "{\"a\": 1}").unwrap().unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!((std::fs::read_to_string(&real).unwrap().as_str(), std::fs::metadata(&real).unwrap().permissions().mode() & 0o777), ("{\"a\": 1}", 0o600));
        assert_eq!((std::fs::read_to_string(&copy).unwrap().as_str(), copy.parent()), ("{}", Some(dir.as_path())), "the copy is beside the link, where the person looks");
        assert!(save(&link, Some("{}"), "{}").unwrap_err().contains("changed in the meantime"));
        let new = dir.join("new/hooks/prattle.json");
        assert_eq!((save(&new, None, "{}").unwrap(), new.exists()), (None, true));
        assert!(save(&new, None, "{\"b\": 1}").unwrap_err().contains("changed in the meantime"), "a file made while the question waited stays");
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "{}");
        assert_eq!(std::fs::read_dir(dir.join("dotfiles")).unwrap().count(), 1, "nothing left over");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_agents_name_says_its_client() {
        assert_eq!(["claude", "claude-2", "copilot", "codex-work", "claudette", "laptop"].map(Client::of), [Some(Client::Claude), Some(Client::Claude), Some(Client::Copilot), Some(Client::Codex), None, None]);
    }
}
