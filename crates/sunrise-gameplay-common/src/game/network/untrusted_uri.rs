/// `Util.parseAndValidateUntrustedUri`: an absolute `http`/`https` URI accepted by `java.net.URI` (RFC 2396) with allowlisted scheme.
pub fn valid_untrusted_uri(uri: &str) -> bool {
    let Some(colon) = uri.find(':') else {
        return false;
    };
    let scheme = &uri[..colon];
    let mut chars = scheme.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return false;
    }
    let lower: String = scheme
        .chars()
        .map(sunrise_core::java_string::to_lower_char)
        .collect();
    if !matches!(lower.as_str(), "http" | "https") {
        return false;
    }
    let rest = &uri[colon + 1..];
    if let Some(after) = rest.strip_prefix("//") {
        // java.net.URI rejects exactly "scheme://", but an empty authority before path/query/fragment is allowed.
        !after.is_empty() && valid_authority_tail(after)
    } else if rest.starts_with('/') {
        valid_hierarchical_tail(rest)
    } else {
        !rest.is_empty() && valid_opaque(rest)
    }
}

fn valid_opaque(rest: &str) -> bool {
    let before_fragment = rest.split('#').next().unwrap_or("");
    if before_fragment.is_empty() {
        return false;
    }
    valid_tail_parts(rest, true)
}

fn valid_authority_tail(after: &str) -> bool {
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let (authority, tail) = after.split_at(end);
    let authority_ok = if authority.contains(['[', ']']) {
        valid_server_authority(authority)
    } else {
        valid_component(authority, Allowed::Authority)
    };
    authority_ok && valid_tail_parts(tail, false)
}

fn valid_hierarchical_tail(tail: &str) -> bool {
    valid_tail_parts(tail, false)
}

fn valid_tail_parts(s: &str, opaque: bool) -> bool {
    let (before_fragment, fragment) = match s.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (s, None),
    };
    let (path, query) = match before_fragment.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (before_fragment, None),
    };
    valid_component(
        path,
        if opaque {
            Allowed::OpaquePath
        } else {
            Allowed::Path
        },
    ) && query.is_none_or(|q| valid_component(q, Allowed::Query))
        && fragment.is_none_or(|f| valid_component(f, Allowed::Query))
}

fn valid_server_authority(auth: &str) -> bool {
    let (userinfo, hostport) = match auth.rsplit_once('@') {
        Some((userinfo, hostport)) => (Some(userinfo), hostport),
        None => (None, auth),
    };
    if userinfo.is_some_and(|u| !valid_component(u, Allowed::Userinfo)) {
        return false;
    }
    let Some(rest) = hostport.strip_prefix('[') else {
        return false;
    };
    let Some(close) = rest.find(']') else {
        return false;
    };
    let (literal, after) = rest.split_at(close);
    if !valid_ipv6(literal) {
        return false;
    }
    let after = &after[1..];
    if after.is_empty() {
        return true;
    }
    let Some(port) = after.strip_prefix(':') else {
        return false;
    };
    port.chars().all(|c| c.is_ascii_digit())
}

fn valid_ipv6(literal: &str) -> bool {
    let (address, zone) = match literal.split_once('%') {
        Some((address, zone)) => (address, Some(zone)),
        None => (literal, None),
    };
    if let Some(zone) = zone
        && (zone.is_empty()
            || !zone
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.')))
    {
        return false;
    }
    let (left, right, compressed) = match address.split_once("::") {
        Some((left, right)) => (left, Some(right), true),
        None => (address, None, false),
    };
    let mut slots = 0;
    if !left.is_empty() && !valid_ipv6_side(left, &mut slots) {
        return false;
    }
    if let Some(right) = right {
        if right.contains("::") {
            return false;
        }
        if !right.is_empty() && !valid_ipv6_side(right, &mut slots) {
            return false;
        }
    }
    if compressed { slots < 8 } else { slots == 8 }
}

fn valid_ipv6_side(side: &str, slots: &mut usize) -> bool {
    let mut parts = side.split(':').peekable();
    while let Some(part) = parts.next() {
        if part.is_empty() {
            return false;
        }
        if parts.peek().is_none() && part.contains('.') {
            if !valid_ipv4(part) {
                return false;
            }
            *slots += 2;
        } else if part.len() > 4 || !part.chars().all(|c| c.is_ascii_hexdigit()) {
            return false;
        } else {
            *slots += 1;
        }
    }
    true
}

fn valid_ipv4(s: &str) -> bool {
    let mut parts = s.split('.');
    let mut count = 0;
    for part in parts.by_ref() {
        count += 1;
        if count > 4 || part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        let trimmed = part.trim_start_matches('0');
        if trimmed.len() > 3 || trimmed.parse::<u16>().is_ok_and(|v| v > 255) {
            return false;
        }
    }
    count == 4
}

#[derive(Clone, Copy)]
enum Allowed {
    Authority,
    Userinfo,
    Path,
    OpaquePath,
    Query,
}

fn allowed(c: char, kind: Allowed) -> bool {
    if c.is_ascii() {
        let unreserved = c.is_ascii_alphanumeric()
            || matches!(c, '-' | '.' | '_' | '!' | '~' | '*' | '\'' | '(' | ')');
        let reserved = match kind {
            Allowed::Authority => matches!(c, ';' | ':' | '@' | '&' | '=' | '+' | '$' | ','),
            Allowed::Userinfo => matches!(c, ';' | ':' | '&' | '=' | '+' | '$' | ','),
            Allowed::Path | Allowed::OpaquePath => {
                matches!(c, ';' | '/' | ':' | '@' | '&' | '=' | '+' | '$' | ',')
                    || (matches!(kind, Allowed::OpaquePath) && matches!(c, '[' | ']'))
            }
            Allowed::Query => {
                matches!(
                    c,
                    ';' | '/' | '?' | ':' | '@' | '&' | '=' | '+' | '$' | ',' | '[' | ']'
                )
            }
        };
        unreserved || reserved
    } else {
        !c.is_control() && !c.is_whitespace()
    }
}

fn valid_component(s: &str, kind: Allowed) -> bool {
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            if !chars.next().is_some_and(|c| c.is_ascii_hexdigit())
                || !chars.next().is_some_and(|c| c.is_ascii_hexdigit())
            {
                return false;
            }
        } else if !allowed(c, kind) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_uris_follow_java_uri_syntax() {
        for ok in [
            "https://example.net/x",
            "http://example.net",
            "HTTPS://EXAMPLE.NET",
            "https://example.net/a%20b?q=%7B",
            "https://example.net/report(1)",
            "https://user:pass@example.net:80/p?q#f",
            "https://[::1]/x",
            "https://[::ffff:192.0.2.1]/x",
            "https://[fe80::1%25eth0]/x",
            "https:/foo",
            "https:foo/bar",
            "https:foo[bar]",
            "https:?q",
            "https:///x",
            "http://a/b?q[]",
            "http://a/b#f[]",
            "http://a:abc/x",
            "http://a/b%2f",
            "http://a/é",
        ] {
            assert!(valid_untrusted_uri(ok), "{ok}");
        }
        for bad in [
            "example.net/no-scheme",
            "ftp://example.net",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://exa mple.net",
            "https://example.net/%zz",
            "https://example.net/%4",
            "https://example.net/<x>",
            "://example.net",
            "",
            "https:",
            "https://",
            "https:#f",
            "https://example.net/report[old]",
            "http://a/b[",
            "http://a[b]/c",
            "https://[::1",
            "https://[::1]:abc/x",
            "https://[2001:db8:::1]/x",
            "https://[v1.fe]/x",
            "http://a\\b/c",
            "http://a/b c",
            "http://a/b?x#y#z",
            "http://a/b#c#d",
            "http://a/b?q\\",
            "http://a/\u{a0}",
            "http://a/\u{85}",
        ] {
            assert!(!valid_untrusted_uri(bad), "{bad}");
        }
    }
}
