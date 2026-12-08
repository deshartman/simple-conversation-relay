//! URL candidates twilio-node tries: split without normalising, add/remove the port, WHATWG
//! normalisation and the legacy querystring re-encode.

use super::querystring;

struct Parts<'a> {
    /// `scheme://`
    scheme: &'a str,
    /// `user:pass@` or empty
    user_info: &'a str,
    host: &'a str,
    /// `:8080` (colon included) or empty
    port: &'a str,
    /// everything after the authority
    rest: &'a str,
}

/// `^([a-z][a-z0-9+.-]*:\/\/)([^/?#]*)` (case-insensitive), then the userinfo/host/port split.
fn split_url(url: &str) -> Option<Parts<'_>> {
    let b = url.as_bytes();
    if !b.first()?.is_ascii_alphabetic() {
        return None;
    }
    let mut i = 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'+' | b'.' | b'-')) {
        i += 1;
    }
    if !url[i..].starts_with("://") {
        return None;
    }
    let scheme_end = i + 3;
    let auth_len = url[scheme_end..]
        .find(['/', '?', '#'])
        .unwrap_or(url.len() - scheme_end);
    let auth_end = scheme_end + auth_len;
    let authority = &url[scheme_end..auth_end];
    let ui_end = authority.rfind('@').map_or(0, |p| p + 1);
    let host_and_port = &authority[ui_end..];
    let search_from = host_and_port.rfind(']').map_or(0, |p| p + 1);
    let port_start = host_and_port[search_from..]
        .find(':')
        .map(|p| p + search_from);
    let (host, port) = match port_start {
        Some(p) => host_and_port.split_at(p),
        None => (host_and_port, ""),
    };
    Some(Parts {
        scheme: &url[..scheme_end],
        user_info: &authority[..ui_end],
        host,
        port,
        rest: &url[auth_end..],
    })
}

/// Add `:443` (https) or `:80` (anything else) when the URL has no port.
pub(crate) fn add_port(url: &str) -> String {
    match split_url(url) {
        Some(p) if p.port.is_empty() => {
            let port = if p.scheme.eq_ignore_ascii_case("https://") {
                ":443"
            } else {
                ":80"
            };
            format!("{}{}{}{}{}", p.scheme, p.user_info, p.host, port, p.rest)
        }
        _ => url.to_owned(),
    }
}

/// Remove the port, if any.
pub(crate) fn remove_port(url: &str) -> String {
    match split_url(url) {
        Some(p) => format!("{}{}{}{}", p.scheme, p.user_info, p.host, p.rest),
        None => url.to_owned(),
    }
}

/// Re-encode the query the way node's legacy `querystring` does.
pub(crate) fn with_legacy_querystring(url: &str) -> String {
    match url.find('?') {
        Some(q) if q + 1 < url.len() => {
            format!("{}?{}", &url[..q], querystring::reencode(&url[q + 1..]))
        }
        _ => url.to_owned(),
    }
}

/// `new URL(url).toString()`; `None` where node throws.
pub(crate) fn normalize(url: &str) -> Option<String> {
    url::Url::parse(url).ok().map(String::from)
}

/// Build the public URL a request was addressed to from its parts: `scheme://host` followed by
/// the path and query (which must start with `/`). A plain formatter: which forwarded headers to
/// trust is the caller's decision.
pub fn rebuild_url(scheme: &str, host: &str, path_and_query: &str) -> String {
    format!("{scheme}://{host}{path_and_query}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_toggling() {
        assert_eq!(add_port("https://h/p"), "https://h:443/p");
        assert_eq!(add_port("HTTPS://h/p"), "HTTPS://h:443/p");
        assert_eq!(add_port("http://h"), "http://h:80");
        assert_eq!(add_port("wss://h/p"), "wss://h:80/p");
        assert_eq!(add_port("https://h:8080/p"), "https://h:8080/p");
        assert_eq!(add_port("https://u:p@h/p"), "https://u:p@h:443/p");
        assert_eq!(add_port("https://[::1]/p"), "https://[::1]:443/p");
        assert_eq!(remove_port("https://[::1]:443/p"), "https://[::1]/p");
        assert_eq!(remove_port("https://u:p@h:8080?q"), "https://u:p@h?q");
        assert_eq!(remove_port("h:80/p"), "h:80/p");
        assert_eq!(add_port("example.com/p"), "example.com/p");
        // a bare colon counts as a port, like node
        assert_eq!(add_port("https://h:/p"), "https://h:/p");
        assert_eq!(remove_port("https://h:/p"), "https://h/p");
    }

    #[test]
    fn legacy_querystring() {
        assert_eq!(with_legacy_querystring("https://h/p"), "https://h/p");
        assert_eq!(with_legacy_querystring("https://h/p?"), "https://h/p?");
        assert_eq!(
            with_legacy_querystring("https://h/p?a=1&a=2&b=it%27s+x&c&d=%E9"),
            "https://h/p?a=1&a=2&b=it's%20x&c=&d=%EF%BF%BD"
        );
    }

    #[test]
    fn rebuild() {
        assert_eq!(
            rebuild_url("wss", "h.test", "/ws?a=1"),
            "wss://h.test/ws?a=1"
        );
    }
}
