// Points the embedded web UI at web/dist (or the folder PRATTLE_WEB_DIST names, relative to the
// repository's root), or at a placeholder page, so the server compiles before the UI is built.
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let root = manifest.join("../..");
    let web = root.join("web");
    println!("cargo:rerun-if-env-changed=PRATTLE_WEB_DIST");
    let dist = std::env::var("PRATTLE_WEB_DIST").ok().filter(|d| !d.is_empty()).map_or_else(|| web.join("dist"), |d| root.join(d));
    let dir = if dist.join("index.html").is_file() {
        println!("cargo:rerun-if-changed={}", dist.display());
        dist
    } else {
        println!("cargo:rerun-if-changed={}", web.display());
        let out = PathBuf::from(std::env::var("OUT_DIR").expect("out dir")).join("web-placeholder");
        std::fs::create_dir_all(&out).expect("placeholder dir");
        std::fs::write(
            out.join("index.html"),
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>Prattle</title></head>\n<body><h1>Prattle</h1><p>The web UI wasn't built into this binary. Run <code>npm run build</code> in <code>web/</code>, then rebuild the server. The MCP endpoint and the API work without it.</p></body></html>\n",
        )
        .expect("placeholder page");
        out
    };
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=PRATTLE_WEB_DIR={}", dir.canonicalize().unwrap_or(dir).display());
    // The commit /healthz reports after the version: PRATTLE_GIT_SHA when set (CI), else git's HEAD,
    // but only when this crate is at the top of its own repository rather than inside another one.
    println!("cargo:rerun-if-env-changed=PRATTLE_GIT_SHA");
    if let Some(sha) = std::env::var("PRATTLE_GIT_SHA").ok().filter(|s| !s.is_empty()).or_else(|| git_sha(&manifest)) {
        println!("cargo:rustc-env=PRATTLE_GIT_SHA={sha}");
    }
    // Sanitizer and Miri builds (scripts/sanitize.ts) keep the system allocator: a sanitizer replaces it,
    // so with mimalloc AddressSanitizer couldn't see heap errors in Rust's allocations, and Miri can't
    // run mimalloc's C code.
    println!("cargo::rustc-check-cfg=cfg(system_alloc)");
    if std::env::var_os("CARGO_CFG_SANITIZE").is_some() || std::env::var_os("CARGO_CFG_MIRI").is_some() {
        println!("cargo:rustc-cfg=system_alloc");
    }
}

fn git_sha(manifest: &std::path::Path) -> Option<String> {
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git").args(args).current_dir(manifest).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let top = PathBuf::from(git(&["rev-parse", "--show-toplevel"])?);
    if top.canonicalize().ok()? != manifest.join("../..").canonicalize().ok()? {
        return None;
    }
    // A new commit moves the branch's ref, and a checkout moves HEAD.
    let git_dir = PathBuf::from(git(&["rev-parse", "--absolute-git-dir"])?);
    let head = git(&["rev-parse", "--symbolic-full-name", "HEAD"]).unwrap_or_default();
    for f in [git_dir.join("HEAD"), git_dir.join(&head), git_dir.join("packed-refs")] {
        if f.is_file() {
            println!("cargo:rerun-if-changed={}", f.display());
        }
    }
    git(&["rev-parse", "--short=12", "HEAD"])
}
