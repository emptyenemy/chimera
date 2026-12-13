//! Shared parsing for the list editor, route explanation and generated rules.
//! Display raw entries in the editor; canonicalize only for consumers.
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};

use ipnet::IpNet;
use serde_json::{Value, json};

use crate::Context;

pub(super) fn entry(line: &str) -> &str {
    line.split_once('#').map_or(line, |(part, _)| part).trim()
}

pub(super) fn entries(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(entry).filter(|s| !s.is_empty())
}

pub fn as_network(text: &str) -> Option<IpNet> {
    if !text.contains('/') {
        return text.parse::<IpAddr>().ok().map(IpNet::from);
    }
    let (addr, suffix) = text.split_once('/')?;
    let addr: IpAddr = addr.parse().ok()?;
    // ipaddress also accepts dotted IPv4 netmasks and hostmasks.
    let prefix = if addr.is_ipv4() && suffix.contains('.') {
        let mask = u32::from(suffix.parse::<Ipv4Addr>().ok()?);
        let mask = if mask != 0 && mask.leading_zeros() > 0 {
            !mask
        } else {
            mask
        };
        (mask.leading_ones() + mask.trailing_zeros() == 32).then_some(mask.leading_ones() as u8)?
    } else {
        if !suffix.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        suffix.parse().ok()?
    };
    Some(IpNet::new(addr, prefix).ok()?.trunc())
}

fn ip_like(addr: &str) -> bool {
    !addr.is_empty()
        && addr
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.'))
}

fn subnet_like(text: &str) -> bool {
    text.split_once('/').is_some_and(|(addr, mask)| {
        ip_like(addr) && !mask.is_empty() && mask.bytes().all(|b| b.is_ascii_digit())
    })
}

pub fn normalize_entry(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() || as_network(raw).is_some() || subnet_like(raw) {
        return raw.to_owned();
    }
    // Parse the authority without URL parsers' conversion of bare numbers
    // (e.g. "123") to IPv4 addresses. Do not retain URL user information.
    let (_, rest) = raw.split_once("://").unwrap_or(("", raw));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if host.is_empty() && raw.contains("://") {
        return raw.to_owned();
    }
    let host = if let Some(ip) = host.strip_prefix('[') {
        match ip.split_once(']') {
            Some((address, tail))
                if (tail.is_empty() || tail.starts_with(':'))
                    && address.parse::<std::net::Ipv6Addr>().is_ok() =>
            {
                address
            }
            _ => return host.to_owned(),
        }
    } else if let Some((address, port)) = host.split_once(':')
        && !port.contains(':')
    {
        address
    } else {
        host
    };
    let lower = host.trim().trim_matches('.').to_lowercase();
    let mut name = lower.as_str();
    for prefix in ["*.", "www."] {
        if let Some(suffix) = name.strip_prefix(prefix)
            && suffix.contains('.')
        {
            name = suffix;
        }
    }
    if !name.is_ascii()
        && let Ok(ascii) = idna::domain_to_ascii(name)
    {
        return ascii;
    }
    name.to_owned()
}

pub fn split_entries(entries: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut domains, mut networks) = (Vec::new(), Vec::new());
    let mut seen = HashSet::new();
    for entry in entries {
        let normalized = normalize_entry(entry);
        let (key, output) = if let Some(net) = as_network(&normalized) {
            (net.to_string(), &mut networks)
        } else {
            (normalized, &mut domains)
        };
        if !key.is_empty() && seen.insert(key.clone()) {
            output.push(key);
        }
    }
    (domains, networks)
}

/// Match complete DNS labels only. "notexample.com" is outside "example.com".
pub fn covered_by(host: &str, suffixes: &[String]) -> bool {
    let lower = host.trim_matches('.').to_lowercase();
    suffixes.iter().any(|suffix| {
        !suffix.is_empty()
            && lower
                .strip_suffix(suffix)
                .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
    })
}

fn domain_problem(name: &str) -> Option<&'static str> {
    if name.contains("://") {
        return Some("looks_like_a_url_keep_only_the_domain");
    }
    if name.contains('*') {
        return Some("an_asterisk_is_not_needed_example_com_also_cover");
    }
    if name.contains(char::is_whitespace) {
        return Some("whitespace_inside_the_entry");
    }
    if subnet_like(name)
        || ip_like(name)
            && (name.contains(':')
                || name.rsplit('.').next().is_some_and(|part| {
                    !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
                }))
    {
        return Some("looks_like_an_ip_address_or_subnet_but_cannot_be");
    }
    if name.contains(['/', ':', '@']) {
        return Some("domains_must_not_contain_paths_ports_or_credenti");
    }
    if name.chars().count() > 253
        || name.split('.').any(|label| {
            !(1..=63).contains(&label.chars().count())
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
        })
    {
        return Some("not_a_domain_empty_parts_or_invalid_characters");
    }
    None
}

pub(super) fn invalid_file(name: &str, problem: String) -> Value {
    json!({"name": name, "entries": 0, "domains": 0, "networks": 0, "ok": false,
        "errors": [{"line": null, "entry": "", "problem": problem}], "warnings": []})
}

pub(super) fn validate(ctx: &Context, name: &str, data: &[u8]) -> Value {
    let msg = |key: &str| ctx.tr(&format!("msg.modules.domains.{key}"));
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut seen = HashMap::new();
    let (mut entries, mut domains, mut networks) = (0, 0, 0);
    let text = match std::str::from_utf8(data) {
        Ok(text) => text,
        Err(e) => {
            return invalid_file(
                name,
                msg("the_file_is_not_utf_8_first_invalid_byte")
                    .replace("{p0}", &e.valid_up_to().to_string()),
            );
        }
    };
    let text = if let Some(rest) = text.strip_prefix('\u{feff}') {
        errors.push(json!({"line": 1, "entry": "", "problem": msg("bom_at_the_beginning_of_the_file_save_as_utf_8_w")}));
        rest
    } else {
        text
    };
    for (i, line) in text.lines().enumerate() {
        let item = entry(line);
        if item.is_empty() {
            continue;
        }
        entries += 1;
        let number = i + 1;
        let issue = |message: String| json!({"line": number, "entry": item, "problem": message});
        let normalized = normalize_entry(item);
        let network = as_network(&normalized);
        if network.is_none()
            && let Some(problem) = domain_problem(&normalized)
        {
            errors.push(issue(msg(problem)));
            continue;
        }
        if normalized != item.trim_matches('.').to_lowercase() {
            warnings.push(issue(msg("read_as").replace("{p0}", &normalized)));
        }
        let key = network.map(|net| net.to_string()).unwrap_or(normalized);
        if let Some(first) = seen.get(&key) {
            warnings.push(issue(
                msg("duplicate_of_the_entry_on_line").replace("{p0}", &format!("{first}")),
            ));
            continue;
        }
        seen.insert(key, number);
        if network.is_some() {
            networks += 1;
        } else {
            domains += 1;
        }
    }
    json!({"name": name, "entries": entries, "domains": domains, "networks": networks,
        "ok": errors.is_empty(), "errors": errors, "warnings": warnings})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalize_domains_urls_and_subnets() {
        for (raw, expected) in [
            (
                " https://WWW.Example.com:440/path?name#fragment ",
                "example.com",
            ),
            ("http://user:pass@www.example.com/", "example.com"),
            ("*.www.example.com.", "example.com"),
            ("www.ru", "www.ru"),
            ("..Пример.РФ.", "xn--e1afmkfd.xn--p1ai"),
            ("user@foo.ru:80/bar", "foo.ru"),
            ("https://[2001:db8::1]:8080", "2001:db8::1"),
            ("10.0.0.12/24", "10.0.0.12/24"),
            ("10.0.0.12/33", "10.0.0.12/33"),
            ("127.0.0.1:8080", "127.0.0.1"),
        ] {
            assert_eq!(normalize_entry(raw), expected, "{raw}");
        }
    }

    #[test]
    fn mixed_entries_canonicalize_before_deduplication() {
        let mixed = [
            " .x.com ",
            "X.com",
            "WWW.X.COM",
            "",
            "  ",
            "123.foo",
            "1.2.3.4",
            "1.2.3.4/32",
            "10.0.0.5/24",
            "10.0.0.9/255.255.255.0",
            "2001:db8::1",
            "2001:db8::5/64",
        ]
        .map(String::from);
        let (domains, nets) = split_entries(&mixed);
        assert_eq!(domains, ["x.com", "123.foo"]);
        assert_eq!(
            nets,
            [
                "1.2.3.4/32",
                "10.0.0.0/24",
                "2001:db8::1/128",
                "2001:db8::/64"
            ]
        );
    }

    #[test]
    fn coverage_respects_label_boundaries() {
        let suffixes = ["a.ru".into(), "test.com".into()];
        assert!(covered_by("a.ru.", &suffixes));
        assert!(covered_by("sub.foo.TEST.COM", &suffixes));
        assert!(!covered_by("nota.ru", &suffixes));
        assert!(!covered_by("", &suffixes));
    }

    #[test]
    fn validation_reports_bad_entries_and_duplicate_lines() {
        let ctx = Context::new(Default::default());
        let sample = "# comment\r\nПример.рф\r\nxn--e1afmkfd.xn--p1ai\n*.x.ru\nhttps://www.x.ru/path\ninvalid..com\nhas space\n999.0.0.5\n10.0.0.1/33\n-bad\n1.2.3.4\n1.2.3.4/32\n_dmarc.a.com\n";
        let result = validate(&ctx, "test", sample.as_bytes());
        let lines = |key: &str| {
            result[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|issue| issue["line"].as_u64().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(lines("errors"), [6, 7, 8, 9, 10]);
        assert_eq!(lines("warnings"), [2, 3, 4, 5, 5, 12]);
        assert_eq!(result["ok"], false);
        assert_eq!(result["entries"], 12);
        assert_eq!(result["domains"], 3);
        assert_eq!(result["networks"], 1);
        assert!(
            result["warnings"][1]["problem"]
                .as_str()
                .unwrap()
                .contains('2')
        );
    }

    #[test]
    fn invalid_encodings_and_bom_report_issues_without_losing_valid_lines() {
        let ctx = Context::new(Default::default());
        let bom = validate(&ctx, "test", b"\xef\xbb\xbfexample.com\r\nfoo.com\n");
        assert_eq!(bom["errors"][0]["line"], 1);
        assert_eq!(bom["domains"], 2);
        assert_eq!(bom["ok"], false);
        let invalid = validate(&ctx, "test", b"foo\xff");
        assert_eq!(invalid["errors"][0]["line"], Value::Null);
        assert!(
            invalid["errors"][0]["problem"]
                .as_str()
                .unwrap()
                .contains("UTF-8")
        );
    }
}
