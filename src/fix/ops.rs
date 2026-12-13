//! Boundary between the selection algorithm and OS-specific modules. Only
//! modules marked in the durable journal may be changed or need restoration.
use super::{
    Session,
    engine::{Ops, Probe, Prober, STEPS, Service},
    rows,
};
use crate::{Context, check, dns, hosts, lists, proxy, winws};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::time::Duration;

fn curated(name: &str) -> &'static [&'static str] {
    match name {
        "youtube" => &["youtube.com", "i.ytimg.com", "youtubei.googleapis.com"],
        "discord" => &["discord.com", "gateway.discord.gg", "cdn.discordapp.com"],
        "openai" => &["chatgpt.com", "api.openai.com", "openai.com"],
        "anthropic" => &["claude.ai", "api.anthropic.com", "anthropic.com"],
        "google-gemini" => &[
            "gemini.google.com",
            "aistudio.google.com",
            "generativelanguage.googleapis.com",
        ],
        "telegram" => &["telegram.org", "web.telegram.org", "api.telegram.org"],
        "x" => &["x.com", "api.x.com", "abs.twimg.com"],
        "meta" => &["instagram.com", "facebook.com", "cdninstagram.com"],
        "threads" => &["threads.net", "threads.com"],
        "netflix" => &["netflix.com", "nflxext.com"],
        "spotify" => &[
            "open.spotify.com",
            "api.spotify.com",
            "accounts.spotify.com",
        ],
        "twitch" => &["twitch.tv", "gql.twitch.tv"],
        "linkedin" => &["linkedin.com"],
        "whatsapp" => &[
            "web.whatsapp.com",
            "static.whatsapp.net",
            "mmg.whatsapp.net",
            "whatsapp.com",
        ],
        "signal" => &["signal.org", "chat.signal.org"],
        "notion" => &["notion.so", "api.notion.com"],
        "deepl" => &["deepl.com"],
        "grok" => &["grok.com", "x.ai"],
        "microsoft-copilot" => &["copilot.microsoft.com"],
        "viber" => &["viber.com"],
        "torrents" => &["rutracker.org", "nnmclub.to"],
        "cloudflare" => &["speed.cloudflare.com", "cloudflare.com"],
        _ => &[],
    }
}

fn targets(name: &str, mut domains: Vec<String>) -> Vec<String> {
    domains.retain(|d| {
        d.contains('.')
            && d.len() <= 253
            && d.split('.').all(|part| {
                (1..=63).contains(&part.len())
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            })
    });
    let order = curated(name);
    domains.sort_by_key(|s| order.iter().position(|&d| d == s).unwrap_or(order.len()));
    // Prefer curated endpoints, then sample distinct suffixes before
    // spending the remaining budget on siblings from the same zone.
    let mut seen = std::collections::BTreeSet::new();
    let mut extra = vec![];
    domains.retain(|d| {
        let suffix = d.rsplitn(3, '.').take(2).collect::<Vec<_>>().join(".");
        if seen.insert(suffix) || order.contains(&d.as_str()) {
            true
        } else {
            extra.push(d.clone());
            false
        }
    });
    domains.extend(extra);
    domains.truncate(4);
    domains
}

pub(super) fn catalog(ctx: &Context) -> Result<Vec<Service>> {
    let proxy = crate::read_json(&ctx.data.join("proxy.json"), json!({}))?;
    let mut services = vec![];
    for name in lists::available_lists(ctx)? {
        if name == "russia-direct" || rows(&proxy["direct_lists"]).iter().any(|d| d == &name) {
            continue;
        }
        let (domains, _) = lists::split_lists(ctx, std::slice::from_ref(&name))?;
        let targets = targets(&name, domains);
        if !targets.is_empty() {
            services.push(Service { name, targets });
        }
    }
    Ok(services)
}

fn options(ctx: &Context, step: &str) -> Result<Vec<Value>> {
    let mut options = match step {
        "strategy" => rows(&winws::run(ctx, &["winws".into(), "strategies".into()])?)
            .iter()
            .filter(|s| s["runnable"] != false)
            .cloned()
            .collect(),
        "hosts" => {
            let hidden = crate::providers::hidden_ids(ctx)?;
            crate::providers::load_all(ctx)?
                .into_iter()
                .filter(|p| {
                    p["unblock"] == true
                        && !(p["builtin"] == true
                            && p["id"].as_str().is_some_and(|id| hidden.contains(id)))
                        && (p["doh"].as_str().is_some_and(|s| !s.is_empty())
                            || !rows(&p["servers"]).is_empty())
                })
                .collect()
        }
        "dns" => crate::providers::visible_dns(ctx)?
            .into_iter()
            .filter(|p| !rows(&p["servers"]).is_empty())
            .collect(),
        "proxy" => vec![json!({"id":"proxy"})],
        _ => bail!("unknown step"),
    };
    if step == "dns" {
        options.sort_by_key(|v| v["unblock"] == true)
    }
    Ok(options)
}

pub(super) fn methods(ctx: &Context) -> Result<Value> {
    let cfg = crate::config::load(ctx)?;
    let mut candidates = json!({});
    for step in ["strategy", "hosts", "dns"] {
        let mut items = vec![];
        for item in options(ctx, step)? {
            if let Some(id) = item["id"].as_str() {
                items.push(json!({"id":id,"name":item["name"].as_str().unwrap_or(id)}));
            }
        }
        candidates[step] = json!(items);
    }
    Ok(
        json!({"steps":STEPS,"enabled":cfg["autotune_steps"],"exclude":cfg["autotune_exclude"],"candidates":candidates}),
    )
}

fn probe(value: Value) -> Probe {
    Probe {
        status: value["status"].as_str().unwrap_or("error").to_owned(),
        ms: value["ms"].as_f64(),
    }
}
impl Prober for Context {
    fn batch(&self, domains: &[&str]) -> Result<Vec<Probe>> {
        Ok(check::reach_batch(self, domains, || Ok(()))?
            .into_iter()
            .map(probe)
            .collect())
    }
}

fn capture_dns(ctx: &Context) -> Result<Value> {
    let adapters = dns::adapters()?;
    let Some(a) = adapters
        .iter()
        .find(|a| a["status"] == "Up" && a["physical"] == true && !rows(&a["ipv4"]).is_empty())
    else {
        return Ok(Value::Null);
    };
    let index = u32::try_from(a["index"].as_u64().unwrap_or(0))?;
    ensure!(index > 0, "invalid adapter");
    Ok(
        json!({"adapter":index,"previous":dns::snapshot(index)?,"was_ours":dns::changed_adapters(ctx)?.contains(&index),
        "guid":a["guid"]}),
    )
}

pub(super) fn capture(ctx: &Context, steps: &[&str]) -> Result<Value> {
    let mut before = json!({});
    for &step in steps {
        match step {
            "strategy" => before["winws"] = winws::capture(ctx)?,
            "hosts" => before["hosts"] = hosts::capture(ctx)?,
            // Do not attempt a system-wide change if NetworkManager or
            // the Windows adapter snapshot is unavailable.
            "dns" => before["dns"] = capture_dns(ctx).unwrap_or_default(),
            "proxy" => {
                let p = proxy::state(ctx)?;
                before["proxy"] = json!({"mode":p["mode"],"running":p["running"],"lists":p["lists"],"external":p["external"]==true,
                    "available":!p["parsed"].is_null() && p["parsed"]!=false && p["core"]["present"]==true});
            }
            _ => bail!("unknown step"),
        }
    }
    Ok(before)
}

pub(super) fn valid_snapshot(record: &Value) -> bool {
    let b = &record["before"];
    let methods = record.get("touched");
    let touched = |kind: &str| methods.is_none_or(|v| rows(v).iter().any(|s| s == kind));
    if touched("strategy") {
        let w = &b["winws"];
        if !w["running"].is_boolean()
            || !w["external"].is_boolean()
            || !w["lists"].is_array()
            || (w["running"] == true && w["external"] != true && !w["current"].is_string())
        {
            return false;
        }
    }
    if touched("proxy") {
        let p = &b["proxy"];
        if !p["running"].is_boolean()
            || !p["external"].is_boolean()
            || !p["lists"].is_array()
            || !matches!(p["mode"].as_str(), Some("tun" | "split" | "pac"))
        {
            return false;
        }
    }
    if touched("hosts") && (!b["hosts"]["state"].is_object() || b["hosts"].get("block").is_none()) {
        return false;
    }
    if touched("dns") && !b["dns"].is_null() {
        let d = &b["dns"];
        if !d["adapter"].is_u64() || !d["previous"].is_object() || !d["was_ours"].is_boolean() {
            return false;
        }
    }
    true
}

fn list_command(group: &str, base: &Value, extra: &[String]) -> Result<Vec<String>> {
    let mut names: Vec<String> = serde_json::from_value(base.clone())?;
    for name in extra {
        if !names.contains(name) {
            names.push(name.clone())
        }
    }
    let mut args = vec![group.to_owned(), "lists".to_owned()];
    args.extend(names);
    Ok(args)
}

fn restore_proxy(ctx: &Context, b: &Value) -> Result<()> {
    if b["external"] == true {
        return Ok(());
    }
    let current = proxy::state(ctx)?;
    ensure!(current["external"] != true, "foreign proxy");
    let running = b["running"]
        .as_bool()
        .ok_or_else(|| anyhow::anyhow!("invalid proxy state"))?;
    let mode = b["mode"]
        .as_str()
        .filter(|s| matches!(*s, "pac" | "split" | "tun"))
        .ok_or_else(|| anyhow::anyhow!("invalid mode"))?;
    let names = list_command("proxy", &b["lists"], &[])?;
    if current["running"] == true && !running {
        proxy::run(ctx, &["proxy".into(), "stop".into()])?;
    }
    if current["lists"] != b["lists"] {
        proxy::run(ctx, &names)?;
    }
    if current["mode"] != mode {
        proxy::run(ctx, &["proxy".into(), "mode".into(), mode.into()])?;
    }
    if running && proxy::state(ctx)?["running"] != true {
        proxy::run(ctx, &["proxy".into(), "start".into()])?;
    }
    Ok(())
}

pub(super) fn restore(ctx: &Context, step: &str, before: &Value) -> Result<()> {
    match step {
        "strategy" if before["winws"]["external"] != true => winws::restore(ctx, &before["winws"])?,
        "strategy" => (),
        "hosts" => hosts::restore(ctx, &before["hosts"])?,
        "proxy" => restore_proxy(ctx, &before["proxy"])?,
        "dns" => {
            let b = &before["dns"];
            if b.is_null() {
                return Ok(());
            }
            let index = u32::try_from(b["adapter"].as_u64().unwrap_or(0))?;
            ensure!(index > 0 && b["was_ours"].is_boolean(), "invalid adapter");
            if let Some(guid) = b["guid"].as_str() {
                ensure!(
                    dns::adapters()?
                        .iter()
                        .any(|a| a["index"] == index && a["guid"] == guid),
                    "adapter changed"
                );
            }
            dns::restore_adapter(ctx, index, &b["previous"], b["was_ours"] == true)?;
        }
        _ => bail!("invalid step"),
    }
    Ok(())
}

fn apply(
    ctx: &Context,
    step: &str,
    id: &str,
    names: &[String],
    before: &Value,
    hosts_before: &Value,
) -> Result<()> {
    match step {
        "strategy" => {
            winws::run(
                ctx,
                &list_command("winws", &before["winws"]["lists"], names)?,
            )?;
            winws::run(ctx, &["winws".into(), "start".into(), id.to_owned()])?;
        }
        "hosts" => {
            let mut bindings = hosts_before["state"]["assignments"].clone();
            if bindings.is_null() {
                bindings = json!({});
            }
            let map = bindings
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("invalid bindings"))?;
            for entries in map.values_mut().filter_map(Value::as_array_mut) {
                entries.retain(|s| s != &names[0]);
            }
            map.entry(id)
                .or_insert(json!([]))
                .as_array_mut()
                .ok_or_else(|| anyhow::anyhow!("invalid provider"))?
                .push(json!(names[0]));
            hosts::restore_config(ctx, &json!({"enabled":true,"assignments":bindings}))?;
        }
        "dns" => {
            dns::run(
                ctx,
                &[
                    "dns".into(),
                    "set".into(),
                    before["dns"]["adapter"].to_string(),
                    id.to_owned(),
                ],
            )?;
        }
        "proxy" => {
            proxy::run(
                ctx,
                &list_command("proxy", &before["proxy"]["lists"], names)?,
            )?;
            if proxy::state(ctx)?["running"] != true {
                proxy::run(ctx, &["proxy".into(), "start".into()])?;
            }
        }
        _ => bail!("unknown step"),
    }
    Ok(())
}

impl Prober for Session<'_> {
    fn batch(&self, domains: &[&str]) -> Result<Vec<Probe>> {
        Ok(check::reach_batch(self.ctx, domains, || self.live())?
            .into_iter()
            .map(probe)
            .collect())
    }
    fn checkpoint(&self) -> Result<()> {
        self.live()
    }
}

impl Ops for Session<'_> {
    fn progress(&mut self, event: Value) -> Result<()> {
        self.event(event)
    }
    fn skip(&self, step: &str) -> Option<&'static str> {
        match step {
            "strategy" if self.before["winws"]["external"] == true => Some("external"),
            "dns" if self.before["dns"].is_null() => Some("unavailable"),
            "proxy"
                if self.before["proxy"]["external"] == true
                    || self.before["proxy"]["available"] != true =>
            {
                Some("unavailable")
            }
            _ => None,
        }
    }
    fn candidates(&self, step: &str, plain_dns: bool, names: &[String]) -> Result<Vec<String>> {
        let mut ids = vec![];
        for p in options(self.ctx, step)? {
            let Some(id) = p["id"].as_str() else { continue };
            if step == "dns" && !plain_dns && p["unblock"] != true {
                continue;
            }
            if step == "hosts"
                && rows(&self.before["hosts"]["state"]["assignments"][id])
                    .iter()
                    .any(|s| s == &names[0])
            {
                continue;
            }
            ids.push(id.to_owned());
        }
        Ok(ids)
    }
    fn begin_step(&mut self, step: &str) -> Result<()> {
        if step == "hosts" {
            self.hosts_before = hosts::capture(self.ctx)?;
        }
        self.touch(step)
    }
    fn apply(&mut self, step: &str, id: &str, names: &[String]) -> Result<()> {
        self.change(|| apply(self.ctx, step, id, names, &self.before, &self.hosts_before))?;
        let delay = match step {
            "proxy" => 1500,
            "dns" => 1000,
            _ => 500,
        };
        std::thread::sleep(Duration::from_millis(delay));
        self.live()
    }
    fn restore_step(&mut self, step: &str) -> Result<()> {
        self.change(|| {
            if step == "hosts" {
                hosts::restore(self.ctx, &self.hosts_before)
            } else {
                restore(self.ctx, step, &self.before)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_entries_only_prioritize_curated_with_bounded_targets() {
        let input = [
            "fallback.test",
            "youtubei.googleapis.com",
            "youtube.com",
            "another.test",
            "bad:port.test",
        ];
        assert_eq!(
            targets("youtube", input.map(str::to_owned).to_vec()),
            [
                "youtube.com",
                "youtubei.googleapis.com",
                "fallback.test",
                "another.test"
            ]
        );
    }
}
