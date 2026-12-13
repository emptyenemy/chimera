//! Per-network hints and explicit, user-reviewed discussion reports.
use super::{now, rows};
use crate::{Context, read_json, write_json};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;
use std::time::Duration;

pub(super) fn key(adapters: &[Value]) -> Option<String> {
    adapters.iter().find_map(|a| {
        if a["status"] != "Up" {
            return None;
        }
        let [x, y, z, _] = a["ipv4"][0].as_str()?.parse::<Ipv4Addr>().ok()?.octets();
        let id = a["guid"].as_str().unwrap_or("None");
        let digest = Sha256::digest(format!("{id}|{x}.{y}.{z}"));
        Some(crate::hex(&digest)[..16].to_owned())
    })
}

pub(super) fn network(ctx: &Context, key: Option<&str>) -> Value {
    let Some(key) = key else { return Value::Null };
    read_json(&ctx.data.join("autotune-memory.json"), Value::Null).unwrap_or_default()[key].clone()
}

pub(super) fn remember(
    ctx: &Context,
    key: Option<&str>,
    fixes: &Value,
    provider: &Value,
) -> Result<()> {
    static WRITER: Mutex<()> = Mutex::new(());
    let Some(key) = key else { return Ok(()) };
    if !fixes.as_object().is_some_and(|o| !o.is_empty()) && provider.is_null() {
        return Ok(());
    }
    let _guard = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let path = ctx.data.join("autotune-memory.json");
    let mut data = read_json(&path, json!({})).unwrap_or_default();
    if !data.is_object() {
        data = json!({})
    }
    if !data[key].is_object() {
        data[key] = json!({})
    }
    data[key]["at"] = json!(now());
    if !provider.is_null() {
        data[key]["provider"] = provider.clone();
    }
    if let Some(fixes) = fixes.as_object() {
        if !data[key]["services"].is_object() {
            data[key]["services"] = json!({})
        }
        for (name, fix) in fixes {
            data[key]["services"][name] = json!({"kind":fix["kind"],"id":fix["id"]});
        }
    }
    if let Some(map) = data.as_object_mut() {
        let mut keys = map
            .iter()
            .map(|(k, v)| (k.clone(), v["at"].as_f64().unwrap_or(0.)))
            .collect::<Vec<_>>();
        keys.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (k, _) in keys.into_iter().skip(20) {
            map.remove(&k);
        }
    }
    write_json(&path, &data)
}

fn lookup(mut fetch: impl FnMut(&str, &str) -> Option<Value>) -> Option<Value> {
    let ip = fetch("whats-my-ip", "")?["ip"]
        .as_str()?
        .parse::<IpAddr>()
        .ok()?
        .to_string();
    let network = fetch("network-info", &ip)?;
    let raw = &network["asns"][0];
    let asn = raw
        .as_str()
        .and_then(|s| s.parse::<u32>().ok())
        .or_else(|| u32::try_from(raw.as_u64()?).ok())?;
    if asn == 0 {
        return None;
    }
    let info = fetch("as-overview", &format!("AS{asn}"))?;
    let name = info["holder"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(80)
        .collect::<String>();
    let country = fetch("rir-stats-country", &ip).and_then(|v| {
        let country = v["located_resources"][0]["location"]
            .as_str()?
            .to_ascii_uppercase();
        (country.len() == 2 && country.bytes().all(|c| c.is_ascii_alphabetic())).then_some(country)
    });
    Some(json!({"asn":asn,"name":name,"country":country}))
}

pub(super) fn provider(ctx: &Context, key: Option<&str>) -> Value {
    let cached = network(ctx, key)["provider"].clone();
    if cached["asn"].is_u64() && cached["name"].is_string() && cached["country"].is_string() {
        return cached;
    }
    // Avoid reporting the exit network of a full tunnel.
    let Ok(proxy) = crate::proxy::state(ctx) else {
        return Value::Null;
    };
    if proxy["running"] == true && proxy["mode"] == "tun" {
        return Value::Null;
    }
    let Ok(client) = reqwest::blocking::Client::builder()
        .user_agent("Chimera")
        .timeout(Duration::from_secs(4))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return Value::Null;
    };
    let found = lookup(|endpoint, resource| {
        let mut request = client.get(format!(
            "https://stat.ripe.net/data/{endpoint}/data.json?sourceapp=chimera"
        ));
        if !resource.is_empty() {
            request = request.query(&[("resource", resource)]);
        }
        let reply = request.send().ok()?.error_for_status().ok()?;
        let value: Value = serde_json::from_reader(reply.take(1 << 20)).ok()?;
        Some(value["data"].clone())
    })
    .unwrap_or_default();
    let _ = remember(ctx, key, &Value::Null, &found);
    found
}

fn ordered_hints(services: &Value) -> Value {
    let mut hints = json!({});
    if let Some(entries) = services.as_object() {
        for (name, fixes) in entries {
            let mut good = rows(fixes)
                .iter()
                .filter(|v| {
                    matches!(v["kind"].as_str(), Some("strategy" | "hosts" | "dns"))
                        && v["id"].is_string()
                })
                .collect::<Vec<_>>();
            good.sort_by_key(|v| std::cmp::Reverse(v["n"].as_u64().unwrap_or_default()));
            if !good.is_empty() {
                hints[name] = json!(good);
            }
        }
    }
    hints
}

pub(super) fn hints(ctx: &Context, key: Option<&str>) -> (Value, Value) {
    let map =
        read_json(&ctx.root.join("strategies/provider-map.json"), Value::Null).unwrap_or_default();
    if !map["providers"].as_object().is_some_and(|m| !m.is_empty()) {
        return (Value::Null, json!({}));
    }
    let found = provider(ctx, key);
    let services = &map["providers"][found["asn"].to_string()]["services"];
    (found, ordered_hints(services))
}

fn data_version(ctx: &Context) -> Option<String> {
    [
        ctx.root.join("data-manifest.json"),
        ctx.data.join("data-update.json"),
    ]
    .iter()
    .filter_map(|path| {
        let data = read_json(path, Value::Null).ok()?;
        let version = data["version"].as_str()?;
        let parts = version
            .split('.')
            .map(|s| s.parse::<u32>())
            .collect::<std::result::Result<Vec<_>, _>>()
            .ok()?;
        (3..=4)
            .contains(&parts.len())
            .then(|| (parts, version.to_owned()))
    })
    .max()
    .map(|(_, version)| version)
}

// Only copy agreed fields. In particular never embed checks, domains, raw configs,
// network identifiers, adapter names or the local session snapshot into the URL.
pub(super) fn report(ctx: &Context, rec: &Value) -> Result<Value> {
    ensure!(
        rec["report"]["services"].is_array(),
        "{}",
        ctx.tr("err.autotune.nothing_to_share")
    );
    let provider = if rec["provider"].is_object() {
        rec["provider"].clone()
    } else {
        let network = key(&crate::dns::adapters().unwrap_or_default());
        provider(ctx, network.as_deref())
    };
    let t = |suffix: &str| ctx.tr(&format!("msg.autotune.report.{suffix}"));
    let provider_name = provider["name"]
        .as_str()
        .unwrap_or("?")
        .replace(['\n', '\r', '<', '>', '|'], " ");
    let asn = provider["asn"].as_u64();
    let who = asn.map_or_else(
        || t("unknown_provider"),
        |n| format!("AS{n} · {provider_name}"),
    );
    let mode = if rec["mode"] == "smart" {
        "smart"
    } else {
        "fast"
    };
    let version = data_version(ctx);
    let mut info = json!({"v":1,"asn":asn,"name":asn.map(|_|&provider_name),"mode":mode,
        "app":env!("CARGO_PKG_VERSION"),"data":version,"services":{}});
    let mut lines = vec![
        format!("**{}:** {who}", t("provider")),
        format!(
            "**Chimera:** {} · {} {} · {}",
            env!("CARGO_PKG_VERSION"),
            t("data"),
            version.as_deref().unwrap_or("—"),
            t(&format!("mode_{mode}"))
        ),
        String::new(),
        format!(
            "| {} | {} | {} | {} |",
            t("service"),
            t("before"),
            t("fix"),
            t("after")
        ),
        "|---|---|---|---|".to_owned(),
    ];
    let valid = |id: &str| {
        !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
    };
    for row in rows(&rec["report"]["services"]) {
        let Some(name) = row["name"].as_str().filter(|v| valid(v)) else {
            continue;
        };
        if !row["skipped"].is_null() {
            continue;
        }
        let reasons = rows(&row["before"]["reasons"])
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| matches!(*s, "dpi" | "geo" | "dns" | "error"))
            .collect::<Vec<_>>();
        let before = if reasons.is_empty() {
            t("opened")
        } else {
            reasons
                .iter()
                .map(|r| ctx.tr(&format!("cli.fix.reason.{r}")))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (fix, via) = match (row["fix"]["kind"].as_str(), row["fix"]["id"].as_str()) {
            (Some(kind @ ("strategy" | "hosts" | "dns" | "proxy")), Some(id)) if valid(id) => (
                json!({"kind":kind,"id":id}),
                ctx.tr(&format!("cli.fix.via.{kind}")).replace("{id}", id),
            ),
            _ => (Value::Null, "—".to_owned()),
        };
        let ok = row["after"]["ok"] == true;
        info["services"][name] = json!({"before":reasons,"ok":ok,"fix":fix});
        lines.push(format!(
            "| {name} | {before} | {via} | {} |",
            if ok { t("opened") } else { t("failed") }
        ));
    }
    lines.extend([
        String::new(),
        t("keep_line"),
        format!("<!-- chimera-report {info} -->"),
    ]);
    let text = lines.join("\n");
    let title = t("title").replace("{provider}", &provider_name);
    let form = "https://github.com/emptyenemy/chimera/discussions/new?category=show-and-tell";
    let mut url = url::Url::parse(form)?;
    url.query_pairs_mut()
        .append_pair("title", &title)
        .append_pair("body", &text);
    Ok(
        json!({"text":text,"title":title,"url":(url.as_str().len()<=7500).then_some(url.as_str()),"form":form}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn memory_keeps_per_subnet_and_limits_history() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        let network =
            |addr: &str| key(&[json!({"status":"Up","guid":"adapter","ipv4":[addr]})]).unwrap();
        assert_eq!(network("192.0.2.3"), network("192.0.2.45"));
        assert_ne!(network("192.0.2.3"), network("192.0.3.45"));
        for i in 0..21 {
            remember(
                &ctx,
                Some(&i.to_string()),
                &json!({"service":{"kind":"dns","id":"a"}}),
                &Value::Null,
            )
            .unwrap();
        }
        let saved = read_json(&ctx.data.join("autotune-memory.json"), Value::Null).unwrap();
        assert_eq!(saved.as_object().unwrap().len(), 20);
        assert!(saved["0"].is_null());
        assert_eq!(saved["20"]["services"]["service"]["id"], "a");
    }
    #[test]
    fn provider_hints_are_validated_and_sorted() {
        let found = lookup(|name, _| match name {
            "whats-my-ip" => Some(json!({"ip":"203.0.113.7"})),
            "network-info" => Some(json!({"asns":["25513"]})),
            "as-overview" => Some(json!({"holder":"ISP"})),
            _ => None,
        })
        .unwrap();
        assert_eq!(found, json!({"asn":25513,"name":"ISP","country":null}));
        let hints = ordered_hints(
            &json!({"youtube":[{"kind":"strategy","id":"alt","n":1},{"kind":"proxy","id":"proxy","n":9},{"kind":"strategy","id":"alt2","n":2}]}),
        );
        assert_eq!(hints["youtube"][0]["id"], "alt2");
        assert_eq!(rows(&hints["youtube"]).len(), 2);
    }
    #[test]
    fn report_whitelists_fields_not_session_or_targets() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        let rec = json!({"mode":"fast","provider":{"asn":25513,"name":"ISP"},"before":{"private":"must_not_share"},
            "report":{"services":[{"name":"test","before":{"reasons":["dpi"],"targets":["private.test"]},
            "after":{"ok":true},"fix":{"kind":"strategy","id":"alt","token":"must_not_share"}}]}});
        let shared = report(&ctx, &rec).unwrap();
        assert!(!shared.to_string().contains("must_not_share"));
        assert!(!shared.to_string().contains("private.test"));
        assert!(
            shared["text"]
                .as_str()
                .unwrap()
                .contains("<!-- chimera-report ")
        );
        let url = url::Url::parse(shared["url"].as_str().unwrap()).unwrap();
        assert_eq!(
            url.query_pairs().find(|(k, _)| k == "body").unwrap().1,
            shared["text"].as_str().unwrap()
        );
    }
}
