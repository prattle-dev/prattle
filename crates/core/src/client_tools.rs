// The client binary's stand-in for tools.rs: only the tools' names, which `watch --agent copilot` lists for a new
// session. The test below keeps them the server's.
pub const NAMES: [&str; 9] = ["inbox", "search", "read", "post", "react", "share_file", "edit", "delete", "manage"];

#[cfg(test)]
mod tests {
    #[test]
    fn the_client_lists_the_servers_tools() {
        assert_eq!(super::NAMES, crate::tools::NAMES);
    }
}
