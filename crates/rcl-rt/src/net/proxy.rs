//! Which proxy a request goes through (network.md, section 3.2).

use std::net::IpAddr;

use super::url::{Url, split_port};
use crate::host::NetSettings;
use crate::message::{Message, public};
use crate::say;

/// The proxy for `url` by the variables of the machine, or `None` for a
/// server that is reached without one. The error says why the proxy cannot
/// be used, and never quotes its address, which can hold a password.
pub(super) fn choose(settings: &NetSettings, url: &Url) -> Result<Option<Url>, Message> {
    // A proxy would reach its own machine, not the one of the session.
    if url.is_loopback() {
        return Ok(None);
    }
    let get = |names: &[&'static str]| {
        names.iter().find_map(|name| {
            let (_, value) = settings.variables.iter().find(|(n, _)| n == name)?;
            Some((*name, value.as_str()))
        })
    };
    // HTTP_PROXY in capitals is not read: a CGI program gets it from a
    // header of a request.
    let named = if url.secure {
        get(&["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"])
    } else {
        get(&["http_proxy", "all_proxy", "ALL_PROXY"])
    };
    let Some((variable, address)) = named else {
        return Ok(None);
    };
    if let Some((_, direct)) = get(&["no_proxy", "NO_PROXY"])
        && direct.split(',').any(|entry| matches(entry.trim(), url))
    {
        return Ok(None);
    }
    // An address without a scheme, such as `proxy:3128`, is common.
    let parsed = if address.contains("://") {
        Url::parse(address)
    } else {
        Url::parse(&format!("http://{address}"))
    };
    match parsed {
        Ok(proxy) if !proxy.secure => Ok(Some(proxy)),
        Ok(_) => Err(say!(
            "the proxy that {} names cannot be used: its scheme is https, and only http is supported",
            public(variable)
        )),
        Err(why) => Err(say!(
            "the proxy that {} names cannot be used: {}",
            public(variable),
            public(why)
        )),
    }
}

/// Whether an entry of `no_proxy` names the server of `url`: `*`, a name
/// with its subdomains, an address, or a block in CIDR notation, each with
/// an optional port.
fn matches(entry: &str, url: &Url) -> bool {
    // An IPv6 address without brackets has colons and no port.
    let (name, port) = if entry.parse::<IpAddr>().is_ok() || block(entry).is_some() {
        (entry, None)
    } else {
        match split_port(entry) {
            Some(parts) => parts,
            None => return false,
        }
    };
    if name.is_empty() || port.is_some_and(|p| p != url.port) {
        return false;
    }
    if name == "*" {
        return true;
    }
    let name = name
        .strip_prefix('[')
        .and_then(|n| n.strip_suffix(']'))
        .unwrap_or(name);
    if let Ok(host) = url.host.parse::<IpAddr>() {
        return match block(name) {
            Some((network, bits)) => within(host, network, bits),
            None => name.parse() == Ok(host),
        };
    }
    let name = name.trim_start_matches('.').trim_end_matches('.');
    let host = url.host.trim_end_matches('.');
    match host.len().checked_sub(name.len()) {
        Some(at) => {
            !name.is_empty()
                && host.is_char_boundary(at)
                && host[at..].eq_ignore_ascii_case(name)
                && (at == 0 || host[..at].ends_with('.'))
        }
        None => false,
    }
}

/// A block of addresses such as `10.0.0.0/8`.
fn block(text: &str) -> Option<(IpAddr, u32)> {
    let (address, bits) = text.split_once('/')?;
    let address: IpAddr = address.parse().ok()?;
    let bits: u32 = bits.parse().ok()?;
    (bits <= if address.is_ipv4() { 32 } else { 128 }).then_some((address, bits))
}

fn within(host: IpAddr, network: IpAddr, bits: u32) -> bool {
    let (host, network, width) = match (host, network) {
        (IpAddr::V4(h), IpAddr::V4(n)) => (u32::from(h).into(), u32::from(n).into(), 32),
        (IpAddr::V6(h), IpAddr::V6(n)) => (u128::from(h), u128::from(n), 128),
        _ => return false,
    };
    // A shift by the whole width of the number has no result: a block of
    // zero bits holds every address.
    (host ^ network).checked_shr(width - bits).unwrap_or(0) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(variables: &[(&str, &str)]) -> NetSettings {
        NetSettings {
            variables: variables
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
            store: Vec::new(),
        }
    }

    #[test]
    fn the_first_variable_of_the_scheme_names_the_proxy() {
        type Row = (
            &'static [(&'static str, &'static str)],
            &'static str,
            Option<&'static str>,
        );
        let rows: [Row; 8] = [
            (&[], "https://h/", None),
            (
                &[
                    ("ALL_PROXY", "http://d"),
                    ("all_proxy", "http://c"),
                    ("HTTPS_PROXY", "http://b"),
                    ("https_proxy", "http://a:1"),
                ],
                "https://h/",
                Some("a:1"),
            ),
            (
                &[("HTTPS_PROXY", "http://b:2"), ("all_proxy", "http://c")],
                "https://h/",
                Some("b:2"),
            ),
            (
                &[("ALL_PROXY", "http://d"), ("all_proxy", "http://c")],
                "http://h/",
                Some("c:80"),
            ),
            (
                &[("http_proxy", "proxy:3128")],
                "http://h/",
                Some("proxy:3128"),
            ),
            (&[("http_proxy", "http://p")], "https://h/", None),
            (&[("https_proxy", "http://p")], "http://h/", None),
            (&[("HTTP_PROXY", "http://cgi")], "http://h/", None),
        ];
        for (variables, url, want) in rows {
            let got = choose(&settings(variables), &Url::parse(url).unwrap()).unwrap();
            assert_eq!(
                got.map(|p| p.place()).as_deref(),
                want,
                "{variables:?} {url}"
            );
        }
    }

    #[test]
    fn a_proxy_of_another_scheme_is_an_error_that_does_not_quote_it() {
        for address in [
            "https://me:secret@p",
            "socks5://me:secret@p:1080",
            "http://me:secret@p:x",
        ] {
            let error = choose(
                &settings(&[("all_proxy", address)]),
                &Url::parse("http://h/").unwrap(),
            )
            .unwrap_err();
            assert!(
                error.contains("all_proxy") && !error.contains("secret"),
                "{error}"
            );
        }
    }

    #[test]
    fn the_machine_itself_is_reached_without_a_proxy() {
        for host in ["localhost", "127.0.0.1", "127.1.2.3", "[::1]"] {
            for scheme in ["http", "https"] {
                for address in ["http://p", "socks5://p"] {
                    let url = Url::parse(&format!("{scheme}://{host}:8080/")).unwrap();
                    let proxy = choose(&settings(&[("all_proxy", address)]), &url);
                    assert_eq!(proxy, Ok(None), "{scheme} {host} {address}");
                }
            }
        }
    }

    #[test]
    fn no_proxy_lists_what_goes_direct() {
        for (entry, url, direct) in [
            ("*", "http://h/", true),
            ("example.com", "http://example.com/", true),
            ("example.com", "http://API.example.com/", true),
            (".example.com", "http://example.com/", true),
            ("EXAMPLE.com.", "http://a.example.com./", true),
            ("example.com", "http://badexample.com/", false),
            ("example.com", "http://example.com.evil/", false),
            ("example.com:8080", "http://example.com:8080/", true),
            ("example.com:8080", "http://example.com/", false),
            ("example.com:443", "https://example.com/", true),
            ("a, b ,c", "http://b/", true),
            ("", "http://b/", false),
            (".", "http://b/", false),
            ("10.1.2.3", "http://10.1.2.3/", true),
            ("10.1.2.3:81", "http://10.1.2.3:81/", true),
            ("10.1.2.3:81", "http://10.1.2.3/", false),
            ("2.3", "http://10.1.2.3/", false),
            ("10.0.0.0/8", "http://10.1.2.3/", true),
            ("10.0.0.0/8", "http://11.1.2.3/", false),
            ("10.0.0.0/8:81", "http://10.1.2.3:81/", true),
            ("0.0.0.0/0", "http://10.1.2.3/", true),
            ("0.0.0.0/0", "http://name/", false),
            ("10.1.2.3/32", "http://10.1.2.3/", true),
            ("10.0.0.0/33", "http://10.0.0.0/", false),
            ("::2", "http://[::2]/", true),
            ("[::2]:81", "http://[::2]:81/", true),
            ("[::2]:81", "http://[::2]/", false),
            ("2001:db8::/32", "http://[2001:db8:1::1]/", true),
            ("[2001:db8::/32]:81", "http://[2001:db8:1::1]:81/", true),
            ("2001:db8::/32", "http://[2001:db9::1]/", false),
            ("::/0", "http://[2001:db9::1]/", true),
            ("::/0", "http://10.1.2.3/", false),
        ] {
            let set = settings(&[
                ("http_proxy", "p"),
                ("https_proxy", "p"),
                ("no_proxy", entry),
            ]);
            let proxy = choose(&set, &Url::parse(url).unwrap()).unwrap();
            assert_eq!(proxy.is_none(), direct, "{entry} {url}");
        }
    }
}
