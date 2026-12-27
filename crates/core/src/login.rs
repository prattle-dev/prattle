// What `prattle login` and the server it's to both work out: a login's hash and its code. The prattle command has this
// file too (crates/client).
use crate::core::sha256_hex;

// A server's address as the URL parser writes it, so HTTPS://Prattle.example.com/ and https://prattle.example.com are one.
pub fn address(url: &str) -> String {
    reqwest::Url::parse(url).map_or_else(|_| url.to_string(), |u| u.to_string()).trim_end_matches('/').to_string()
}

// Whether an address is this computer's own.
pub fn here(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|h| h == "localhost" || h.ends_with(".localhost") || h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()))
}

// The hash a login's link carries: the first 32 hex digits of the SHA-256 of the command's secret and the address of the
// server it was given. The command sends that server its secret, and that server can send the browser on to another one's
// page, to have the person approve a login there. So the other server makes a token only for a hash with its own address
// (oauth.rs Started::of), and the server the command was given has to bring a login of its own, whose code is another.
pub fn hash(secret: &str, server: &str) -> String {
    sha256_hex(&format!("{secret} {server}"))[..32].to_string()
}

// What the command sends to have a login's start signed (oauth.rs start_login), before anything tells the hash itself. So
// a server picks the start it answers with before it knows the code its own login has to match.
pub fn mark(hash: &str) -> String {
    sha256_hex(&format!("login {hash}"))[..32].to_string()
}

// The code the terminal and the approval page both show. It's from the start too, which only the server that shows the
// page can sign, so nobody can work out a login with someone else's code: each try takes a request to that server.
pub fn code(hash: &str, start: &str) -> String {
    let digits = sha256_hex(&format!("{hash} {start}"))[..8].to_ascii_uppercase();
    format!("{}-{}", &digits[..4], &digits[4..])
}
