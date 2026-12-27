// Keeps `prattle watch` running for one agent after its terminal closes: a launchd agent on macOS or a systemd user
// service on Linux. Both belong to the person, start when they log in, and never run as root.
use crate::js;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Service {
    // The agent's name, as prattle login's --agent has it.
    pub name: String,
    // The program and its arguments, each as it is. --dir, the folder sessions start in, is the last: folder() reads it
    // back. The service itself doesn't start there, since one whose folder is gone would then fail before it could say so.
    pub command: Vec<String>,
    // What the program needs from the person's shell: PATH, and where their client keeps its settings.
    pub env: Vec<(String, String)>,
    pub log: String,
}

pub fn root() -> bool {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and can't fail.
    return unsafe { libc::geteuid() } == 0;
    #[cfg(not(unix))]
    false
}

// Where the program by this name is on the person's PATH, whose relative folders don't count: they'd be the folder the
// person is in, whoever made it.
pub fn program(name: &str) -> Option<PathBuf> {
    std::env::var("PATH").unwrap_or_default().split(':').filter(|d| d.starts_with('/')).map(|d| Path::new(d).join(name)).find(|p| p.is_file())
}

pub fn on_path(name: &str) -> bool {
    program(name).is_some()
}

// Whether this system runs one, and why not. Never for root (offer_watch).
pub fn available() -> Result<(), String> {
    match std::env::consts::OS {
        "macos" => run("launchctl", &["print", &domain()]).map(drop).map_err(|_| "there's no desktop session to run it in".into()),
        "linux" => run("systemctl", &["--user", "show-environment"]).map(drop).map_err(|_| "this system has no systemd user services".into()),
        _ => Err("it runs on macOS and Linux".into()),
    }
}

fn domain() -> String {
    #[cfg(unix)]
    // SAFETY: getuid has no preconditions and can't fail.
    return format!("gui/{}", unsafe { libc::getuid() });
    #[cfg(not(unix))]
    String::new()
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program).args(args).stdin(std::process::Stdio::null()).output().map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(format!("{program} {}: {}", args.first().unwrap_or(&""), said.trim().lines().last().unwrap_or("failed")))
}

// In lower case: on macOS, agents named Work and work have one token file, so they need one service too.
fn label(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    if cfg!(target_os = "macos") { format!("dev.prattle.watch.{name}") } else { format!("prattle-watch-{name}.service") }
}

// Where the service's file is, for the agent `name`.
pub fn file(name: &str) -> Option<PathBuf> {
    let home = js::env("HOME")?;
    if cfg!(target_os = "macos") {
        return Some(Path::new(&home).join("Library/LaunchAgents").join(format!("{}.plist", label(name))));
    }
    let config = js::env("XDG_CONFIG_HOME").map_or_else(|| Path::new(&home).join(".config"), PathBuf::from);
    Some(config.join("systemd/user").join(label(name)))
}

// The agents with a service's file here, by name.
pub fn files() -> Vec<String> {
    let start = if cfg!(target_os = "macos") { "dev.prattle.watch." } else { "prattle-watch-" };
    let dir = file("").and_then(|p| std::fs::read_dir(p.parent()?).ok());
    dir.into_iter().flatten().flatten().filter_map(|e| Some(e.path().file_stem()?.to_str()?.strip_prefix(start)?.to_string())).collect()
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

// A word of a systemd unit: quoted, with its specifiers (%) and variables ($) as plain text.
fn unit_word(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', r"\\").replace('"', "\\\"").replace('%', "%%").replace('$', "$$"))
}

impl Service {
    // launchd starts it again only if it was killed or crashed: watch --service ends with 0 when it can't go on.
    fn plist(&self) -> String {
        let string = |s: &str| format!("<string>{}</string>", xml(s));
        let args: String = self.command.iter().map(|a| format!("    {}\n", string(a))).collect();
        let env: String = self.env.iter().map(|(k, v)| format!("    <key>{}</key>\n    {}\n", xml(k), string(v))).collect();
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  {}\n  <key>ProgramArguments</key>\n  <array>\n{args}  </array>\n  <key>EnvironmentVariables</key>\n  <dict>\n{env}  </dict>\n  <key>RunAtLoad</key>\n  <true/>\n  <key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>\n  <key>ThrottleInterval</key>\n  <integer>60</integer>\n  <key>StandardOutPath</key>\n  {}\n  <key>StandardErrorPath</key>\n  {}\n</dict>\n</plist>\n",
            string(&label(&self.name)),
            string(&self.log),
            string(&self.log),
        )
    }

    fn unit(&self) -> String {
        let command: Vec<String> = self.command.iter().map(|a| unit_word(a)).collect();
        let env: String = self.env.iter().map(|(k, v)| format!("Environment={}\n", unit_word(&format!("{k}={v}")).replace("$$", "$"))).collect();
        format!(
            "[Unit]\nDescription=prattle watch for {}\n\n[Service]\nExecStart={}\n{env}StandardOutput=append:{}\nStandardError=inherit\nRestart=on-failure\nRestartSec=60\n\n[Install]\nWantedBy=default.target\n",
            self.name,
            command.join(" "),
            // This one takes no quotes; a % still starts a specifier.
            self.log.replace('%', "%%"),
        )
    }

    // Writes the service's file and starts it.
    pub fn start(&self) -> Result<PathBuf, String> {
        available()?;
        // A line break would end a line of the unit and start another.
        if self.command.iter().chain(self.env.iter().map(|(_, v)| v)).any(|v| v.contains(char::is_control)) {
            return Err("Couldn't set it up: a folder's name or your PATH has a line break in it.".into());
        }
        let path = file(&self.name).ok_or("Set HOME: the service's file goes there.")?;
        let dir = path.parent().ok_or("It has no folder.")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
        let mac = cfg!(target_os = "macos");
        std::fs::write(&path, if mac { self.plist() } else { self.unit() }).map_err(|e| format!("Couldn't write {}: {e}", path.display()))?;
        let started = if mac {
            run("launchctl", &["bootstrap", &domain(), &path.to_string_lossy()])
        } else {
            run("systemctl", &["--user", "daemon-reload"]).and_then(|_| run("systemctl", &["--user", "enable", "--now", &label(&self.name)]))
        };
        if let Err(e) = started {
            let left = stop(&self.name).err().map(|e| format!(" {e}")).unwrap_or_default();
            return Err(format!("Couldn't start it. {e}{left}"));
        }
        Ok(path)
    }
}

// Every agent whose service the manager has, by name (label's lower case) whatever files there are, and whether it's
// running now. One that isn't running can start again. Err when the manager can't be asked.
pub fn loaded() -> Result<Vec<(String, bool)>, String> {
    let mac = cfg!(target_os = "macos");
    // A system without the program has none, unless a file says it once did.
    if !on_path(if mac { "launchctl" } else { "systemctl" }) && files().is_empty() {
        return Ok(Vec::new());
    }
    if mac {
        // A line for each: its process id (0 for none), its last exit, its label.
        let line = |l: &str| Some((l.split_whitespace().last()?.strip_prefix("dev.prattle.watch.")?.to_string(), l.split_whitespace().next()?.parse::<u32>().unwrap_or(0) > 0));
        return Ok(run("launchctl", &["print", &domain()])?.lines().filter_map(line).collect());
    }
    // A line for each: its name, whether its file loaded, its state.
    let line = |l: &str| {
        let words: Vec<&str> = l.split_whitespace().collect();
        let state = words.get(2).filter(|s| !["inactive", "failed"].contains(s))?;
        Some((words[0].strip_prefix("prattle-watch-")?.strip_suffix(".service")?.to_string(), *state == "active"))
    };
    Ok(run("systemctl", &["--user", "list-units", "--all", "--plain", "--no-legend", "prattle-watch-*.service"])?.lines().filter_map(line).collect())
}

// What nobody knows when the manager can't be asked, after "whether".
pub fn unknown(why: &str) -> String {
    format!("a background service starts sessions can't be checked from here ({why})")
}

// Stops the agent's service, whether or not its file is here, then removes the file. Whether there was one. Err, with
// the file kept, when it still runs or its manager can't say.
pub fn stop(name: &str) -> Result<bool, String> {
    let path = file(name).filter(|p| p.exists());
    let on = || loaded().map(|all| all.iter().any(|(n, _)| *n == name.to_ascii_lowercase()));
    let still = |why: String| {
        let kept = path.as_ref().map(|p| format!(" Its file is still at {}.", p.display())).unwrap_or_default();
        format!("Couldn't stop the service that starts sessions: {}.{kept}", why.trim_end_matches('.'))
    };
    // Root's own service manager doesn't have it, which would look as if it had stopped.
    if path.is_some() && root() {
        return Err(still("run this as yourself, without sudo".into()));
    }
    match (on(), &path) {
        (Ok(false), None) => return Ok(false),
        // Nothing says there is one. A service whose login was replaced ends by itself when it next starts (--login).
        (Err(why), None) => {
            println!("Whether {}.", unknown(&why));
            return Ok(false);
        }
        (Err(why), _) => return Err(still(why)),
        _ => {}
    }
    let mac = cfg!(target_os = "macos");
    let asked = if mac { run("launchctl", &["bootout", &format!("{}/{}", domain(), label(name))]) } else { run("systemctl", &["--user", "stop", &label(name)]) };
    // bootout returns before launchd has let go of the label, which can take the 5 seconds until launchd kills it.
    let mut tries = 100;
    while on().map_err(still)? {
        tries -= 1;
        if tries == 0 {
            return Err(still(asked.err().unwrap_or_else(|| "it's still running".into())));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !mac {
        let _ = run("systemctl", &["--user", "disable", &label(name)]);
    }
    if let Some(path) = &path {
        std::fs::remove_file(path).map_err(|e| format!("Couldn't remove {}: {e}", path.display()))?;
    }
    if !mac {
        let _ = run("systemctl", &["--user", "daemon-reload"]);
    }
    Ok(true)
}

// The folder the service's file names.
pub fn folder(name: &str) -> Option<String> {
    let text = std::fs::read_to_string(file(name)?).ok()?;
    if cfg!(target_os = "macos") { plist_folder(&text) } else { unit_folder(&text) }
}

fn plist_folder(text: &str) -> Option<String> {
    let value = text.split_once("<string>--dir</string>")?.1.split_once("<string>")?.1.split_once("</string>")?.0;
    Some(value.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&"))
}

// unit_word, undone.
fn unit_folder(text: &str) -> Option<String> {
    let mut rest = text.lines().find_map(|l| l.strip_prefix("ExecStart="))?.split_once("\"--dir\" \"")?.1.chars();
    let mut folder = String::new();
    loop {
        match rest.next()? {
            '"' => return Some(folder),
            '\\' | '%' | '$' => folder.push(rest.next()?),
            c => folder.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn odd() -> Service {
        Service {
            name: "claude".into(),
            command: ["/home/o'brien/.local/bin/prattle", "watch", "--dir", "/home/o'brien/a \"b\" & 100% $HOME\\c"].map(String::from).into(),
            env: vec![("PATH".into(), "/usr/bin:/opt/<x>/$bin".into())],
            log: "/home/o'brien/.local/state/prattle/watch-claude.log".into(),
        }
    }

    #[test]
    fn the_service_files_carry_every_word_as_it_is() {
        let unit = odd().unit();
        assert!(unit.contains(r#"ExecStart="/home/o'brien/.local/bin/prattle" "watch" "--dir" "/home/o'brien/a \"b\" & 100%% $$HOME\\c""#), "{unit}");
        assert!(unit.contains("Environment=\"PATH=/usr/bin:/opt/<x>/$bin\"\n"), "{unit}");
        let plist = odd().plist();
        assert!(plist.contains("<string>/home/o'brien/a \"b\" &amp; 100% $HOME\\c</string>") && plist.contains("<string>/usr/bin:/opt/&lt;x&gt;/$bin</string>"), "{plist}");
        let folder = odd().command.pop();
        assert_eq!((unit_folder(&unit), plist_folder(&plist)), (folder.clone(), folder));
        assert_eq!(file("Work"), file("work"), "one token file on macOS, so one service");
    }
}
