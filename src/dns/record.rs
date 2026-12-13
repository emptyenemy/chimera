//! Keep cache contents in memory. Only the difference between samples is returned.
use super::platform;
use crate::Context;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::Instant;

const SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "me.uk", "com.au", "net.au", "org.au", "co.jp", "or.jp",
    "co.nz", "com.br", "com.tr", "com.cn", "com.ua", "com.mx", "com.ar", "co.in", "co.za", "co.kr",
];
const LOCAL: &[&str] = &[
    "local",
    "lan",
    "home",
    "internal",
    "localdomain",
    "arpa",
    "corp",
    "intranet",
];
const TRACKERS: &[&str] = &[
    "doubleclick",
    "analytics",
    "metrics",
    "metrika",
    "telemetry",
    "adservice",
    "googlesyndication",
    "googletagmanager",
    "googleadservices",
    "scorecardresearch",
    "hotjar",
    "mixpanel",
    "segment.io",
    "sentry.io",
    "adsystem",
    "tracking",
    "appsflyer",
    "adjust.com",
    "mc.yandex",
    "an.yandex",
    "criteo",
    "taboola",
    "outbrain",
];

fn registrable(host: &str) -> Option<String> {
    let labels: Vec<_> = host.split('.').collect();
    if labels.len() < 2
        || host.parse::<IpAddr>().is_ok()
        || host.starts_with("wpad.")
        || LOCAL.contains(labels.last()?)
        || labels
            .iter()
            .any(|label| label.is_empty() || label.starts_with('_'))
    {
        return None;
    }
    let base = labels[labels.len() - 2..].join(".");
    if SUFFIXES.contains(&base.as_str()) {
        return Some(labels[labels.len().checked_sub(3)?..].join("."));
    }
    Some(base)
}

fn normalized(names: Vec<String>) -> BTreeSet<String> {
    names
        .into_iter()
        .map(|n| n.trim().trim_end_matches('.').to_lowercase())
        .filter(|n| !n.is_empty())
        .collect()
}

fn suggest(before: &BTreeSet<String>, after: BTreeSet<String>) -> Vec<Value> {
    let mut groups = BTreeMap::<String, Vec<&str>>::new();
    for host in after.difference(before) {
        if let Some(base) = registrable(host) {
            groups.entry(base).or_default().push(host);
        }
    }
    let mut out: Vec<_> = groups
        .into_iter()
        .map(|(domain, hosts)| {
            let tracker = hosts
                .iter()
                .all(|h| TRACKERS.iter().any(|hint| h.contains(hint)));
            json!({"domain":domain,"hosts":hosts,"tracker":tracker})
        })
        .collect();
    out.sort_by_key(|x| x["tracker"] == true);
    out
}

pub(super) struct Recording {
    before: BTreeSet<String>,
    start: Instant,
    flushed: bool,
}

impl Recording {
    pub fn start(slot: &mut Option<Self>, request_flush: bool) -> Result<Value> {
        let admin = crate::is_admin();
        let flushed = request_flush && admin;
        if flushed {
            platform::flush()?;
        }
        let before = normalized(platform::cache()?);
        *slot = Some(Self {
            before,
            start: Instant::now(),
            flushed,
        });
        Ok(json!({"started":true,"admin":admin,"flushed":flushed}))
    }

    pub fn stop(ctx: &Context, slot: &mut Option<Self>) -> Result<Value> {
        ensure!(slot.is_some(), "{}", ctx.tr("err.record.not_started"));
        let after = normalized(platform::cache()?);
        let rec = slot
            .take()
            .expect("checked while holding the recording lock");
        Ok(
            json!({"domains":suggest(&rec.before,after),"flushed":rec.flushed,
            "seconds":rec.start.elapsed().as_secs_f64().round() as u64}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_noise() {
        for name in [
            "localhost",
            "printer",
            "nas.local",
            "router.lan",
            "wpad.example.org",
            "_ldap._tcp.dc.example.com",
            "1.0.0.127.in-addr.arpa",
            "192.168.1.5",
            "::1",
            "",
            "co.uk",
            "shop..net",
        ] {
            assert_eq!(registrable(name), None, "{name}");
        }
        assert_eq!(registrable("cdn.shop.co.uk").as_deref(), Some("shop.co.uk"));
        assert_eq!(
            registrable("cdn.news.example.com.au").as_deref(),
            Some("example.com.au")
        );
    }
    #[test]
    fn sample_diff_ignores_duplicates_and_sorts_trackers_last() {
        let before = normalized(vec!["WWW.Example.com".into()]);
        let after = normalized(
            [
                "www.example.com.",
                "cdN.example.com.",
                "analytics.example.com",
                "cdn.example.com",
                "ad.doubleclick.net",
                "router.home",
                "www.z.net",
            ]
            .map(String::from)
            .to_vec(),
        );
        assert_eq!(
            json!(suggest(&before, after)),
            json!([
                {"domain":"example.com","tracker":false,"hosts":["analytics.example.com","cdn.example.com"]},
                {"domain":"z.net","tracker":false,"hosts":["www.z.net"]},
                {"domain":"doubleclick.net","tracker":true,"hosts":["ad.doubleclick.net"]}
            ])
        );
    }
}
