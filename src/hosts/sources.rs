//! Built-in and user-supplied HTTPS hosts sources.
//! A newer packaged file invalidates an overlay fetched against an earlier version.
use super::{Context, Result, Value, ensure, json};
use crate::{atomic_write, read_json, write_json};
use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

const BUILTIN: &str = "flowseal-hosts";
const FLOWSEAL_URL: &str =
    "https://raw.githubusercontent.com/Flowseal/zapret-discord-youtube/main/.service/hosts";
const LIMIT: u64 = 5 * 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
struct Source {
    id: String,
    name: String,
    url: String,
    #[serde(default)]
    auto: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Store {
    sources: Vec<Source>,
    meta: BTreeMap<String, Value>,
    builtin_auto: Vec<String>,
}

fn base(ctx: &Context) -> PathBuf {
    ctx.root.join("strategies/hosts/flowseal.txt")
}
fn base_hash(ctx: &Context) -> Option<String> {
    fs::read(base(ctx))
        .ok()
        .map(|bytes| crate::hex(&Sha256::digest(bytes)))
}

fn path(ctx: &Context) -> PathBuf {
    ctx.data.join("hosts-sources.json")
}

impl Store {
    fn open(ctx: &Context) -> Result<Self> {
        ensure!(
            !ctx.data.join("hosts-sources").is_symlink() && !path(ctx).is_symlink(),
            "Invalid hosts source folder"
        );
        let store: Self = serde_json::from_value(read_json(&path(ctx), json!({}))?)?;
        ensure!(
            store
                .sources
                .iter()
                .all(|s| s.id != BUILTIN && super::valid_id(&s.id) && !s.copy(ctx).is_symlink()),
            "Invalid hosts source id"
        );
        Ok(store)
    }
    fn save(&self, ctx: &Context) -> Result<()> {
        write_json(&path(ctx), &serde_json::to_value(self)?)
    }
    fn all(&self) -> impl Iterator<Item = Source> + '_ {
        let packaged = Source {
            id: BUILTIN.into(),
            name: "Flowseal (GitHub/Telegram/Discord)".into(),
            url: FLOWSEAL_URL.into(),
            auto: self.builtin_auto.iter().any(|id| id == BUILTIN),
        };
        std::iter::once(packaged).chain(self.sources.iter().cloned())
    }
    fn lookup(&self, ctx: &Context, id: &str) -> Result<Source> {
        self.all().find(|s| s.id == id).with_context(|| {
            ctx.tr("err.hosts.static_providers.static_provider_was_not_found")
                .replace("{p0}", id)
        })
    }
    fn file(&self, ctx: &Context, src: &Source) -> PathBuf {
        let fresh = src.copy(ctx);
        if src.id == BUILTIN
            && (!fresh.is_file()
                || self.meta.get(BUILTIN).and_then(|m| m["base"].as_str())
                    != base_hash(ctx).as_deref())
        {
            base(ctx)
        } else {
            fresh
        }
    }
    fn public(&self, ctx: &Context, src: &Source) -> Value {
        let file = self.file(ctx, src);
        let meta = self.meta.get(&src.id).unwrap_or(&Value::Null);
        let available = file.is_file();
        let url = if ctx.show_secrets {
            src.url.clone()
        } else {
            public_url(&src.url)
        };
        json!({"id":src.id,"name":src.name,"url":url,"builtin":src.id==BUILTIN,"auto":src.auto,
            "type":"static","unblock":true,"available":available,
            "source":{"copy":if file==src.copy(ctx){"fresh"}else{"shipped"},"check":meta["check"],"updated_at":meta["updated_at"]},
            "reason":(!available).then(||ctx.tr("msg.modules.hosts.static_providers.the_zapret_discord_youtube_submodule_was_not_fou"))})
    }
}

impl Source {
    fn copy(&self, ctx: &Context) -> PathBuf {
        ctx.data
            .join("hosts-sources")
            .join(format!("{}.txt", self.id))
    }
}

fn public_url(url: &str) -> String {
    // Private feeds often use a token in the query string.
    if let Ok(mut parsed) = url::Url::parse(url) {
        let _ = parsed.set_password(None);
        let _ = parsed.set_username("");
        parsed.set_query(None);
        parsed.set_fragment(None);
        parsed.to_string()
    } else {
        String::new()
    }
}

pub fn providers(ctx: &Context) -> Result<Vec<Value>> {
    let store = Store::open(ctx)?;
    Ok(store.all().map(|s| store.public(ctx, &s)).collect())
}

pub(super) fn parse(text: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let mut fields = line.split('#').next().unwrap_or("").split_whitespace();
        let Some(ip) = fields.next() else { continue };
        if ip.parse::<std::net::IpAddr>().is_err() {
            continue;
        }
        for host in fields.filter(|h| super::valid_host(h)) {
            entries.push((ip.to_owned(), host.to_owned()));
        }
    }
    entries
}

fn pairs(text: &str) -> HashSet<(String, String)> {
    parse(text)
        .into_iter()
        .map(|(ip, h)| (ip, h.to_ascii_lowercase()))
        .collect()
}

pub(super) fn entries(ctx: &Context, id: &str) -> Result<Vec<(String, String)>> {
    let store = Store::open(ctx)?;
    let source = store.lookup(ctx, id)?;
    let file = store.file(ctx, &source);
    ensure!(!file.is_symlink(), "Invalid hosts source file");
    let bytes = fs::read(&file).with_context(|| {
        ctx.tr("err.hosts.static_providers.file_not_found_the_zapret_discord_youtube_submod")
            .replace("{p0}", &source.name)
            .replace("{p1}", &file.display().to_string())
    })?;
    Ok(parse(&String::from_utf8_lossy(&bytes)))
}

fn fetch(ctx: &Context, raw: &str) -> Result<String> {
    let bad_url = || ctx.tr("err.hosts.source_https_only");
    let mut url = url::Url::parse(raw.trim())
        .ok()
        .filter(|url| {
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
        })
        .with_context(bad_url)?;
    url.query_pairs_mut()
        .append_pair("t", &jiff::Timestamp::now().as_second().to_string());
    let response = reqwest::blocking::Client::builder()
        .user_agent("chimera")
        .https_only(true)
        .timeout(Duration::from_secs(20))
        .build()?
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(reqwest::Error::without_url)?;
    let mut bytes = Vec::new();
    response.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "{}",
        ctx.tr("err.hosts.source_too_big")
    );
    let text = String::from_utf8_lossy(&bytes).into_owned();
    ensure!(
        !parse(&text).is_empty(),
        "{}",
        ctx.tr("err.hosts.source_empty")
    );
    Ok(text)
}

pub fn delete(ctx: &Context, id: &str) -> Result<()> {
    let _guard = super::lock(ctx)?;
    let mut store = Store::open(ctx)?;
    let src = store.lookup(ctx, id)?;
    ensure!(id != BUILTIN, "{}", ctx.tr("err.hosts.source_builtin"));
    let before = read_json(&path(ctx), json!({}))?;
    let mut saved = super::load(ctx)?;
    store.sources.retain(|s| s.id != id);
    store.meta.remove(id);
    store.save(ctx)?;
    if saved["assignments"]
        .as_object_mut()
        .unwrap()
        .remove(id)
        .is_some()
        && let Err(e) = super::sync_locked(ctx, saved)
    {
        write_json(&path(ctx), &before)?;
        return Err(e);
    }
    let _ = fs::remove_file(src.copy(ctx));
    Ok(())
}

pub(super) fn set_auto(ctx: &Context, id: &str, enabled: bool) -> Result<Value> {
    let _guard = super::lock(ctx)?;
    let mut store = Store::open(ctx)?;
    let mut source = store.lookup(ctx, id)?;
    source.auto = enabled;
    if id == BUILTIN {
        store.builtin_auto.retain(|s| s != id);
        if enabled {
            store.builtin_auto.push(id.into())
        }
    } else if let Some(item) = store.sources.iter_mut().find(|s| s.id == id) {
        item.auto = enabled;
    }
    store.save(ctx)?;
    Ok(store.public(ctx, &source))
}

fn checked(count: usize, added: usize, removed: usize) -> Value {
    json!({"fresh":added==0 && removed==0,"added":added,"removed":removed,"count":count,"checked_at":jiff::Timestamp::now().as_second()})
}

pub(super) fn add(ctx: &Context, name: &str, url: &str) -> Result<Value> {
    let name = name.trim();
    ensure!(
        !name.is_empty() && !name.chars().any(char::is_control),
        "{}",
        ctx.tr("err.hosts.source_name_empty")
    );
    let unique = |store: &Store| -> Result<()> {
        ensure!(
            !store
                .all()
                .any(|src| src.name.to_lowercase() == name.to_lowercase()),
            "{}",
            ctx.tr("err.hosts.source_name_taken").replace("{p0}", name)
        );
        Ok(())
    };
    unique(&Store::open(ctx)?)?;
    let text = fetch(ctx, url)?;
    let _guard = super::lock(ctx)?;
    let mut store = Store::open(ctx)?;
    unique(&store)?;
    let source = Source {
        id: format!("url-{:010x}", rand::random::<u64>() & 0xffffffffff),
        name: name.into(),
        url: url.trim().into(),
        auto: false,
    };
    ensure!(
        !source.copy(ctx).exists() && store.all().all(|s| s.id != source.id),
        "Duplicate hosts source ID"
    );
    store.sources.push(source.clone());
    publish(ctx, &mut store, &source, &text, false)?;
    Ok(store.public(ctx, &source))
}

// A failed resync must not silently activate the new feed during the next unrelated edit.
fn publish(
    ctx: &Context,
    store: &mut Store,
    source: &Source,
    text: &str,
    apply: bool,
) -> Result<()> {
    let copy = source.copy(ctx);
    ensure!(!copy.is_symlink(), "Invalid hosts source file");
    let prior = if copy.try_exists()? {
        Some(fs::read(&copy)?)
    } else {
        None
    };
    let prior_store = read_json(&path(ctx), json!({}))?;
    let mut meta = json!({"updated_at":jiff::Timestamp::now().as_second(),"check":checked(pairs(text).len(),0,0)});
    if source.id == BUILTIN {
        meta["base"] = json!(base_hash(ctx));
    }
    store.meta.insert(source.id.clone(), meta);
    atomic_write(&copy, text.as_bytes())?;
    if let Err(err) = store.save(ctx).and_then(|()| {
        if apply {
            super::sync_locked(ctx, super::load(ctx)?)?;
        }
        Ok(())
    }) {
        if let Some(bytes) = prior {
            atomic_write(&copy, &bytes)?
        } else {
            fs::remove_file(copy)?
        }
        write_json(&path(ctx), &prior_store)?;
        return Err(err);
    }
    Ok(())
}

pub(super) fn refresh(ctx: &Context, id: &str, update: bool, background: bool) -> Result<Value> {
    let src = Store::open(ctx)?.lookup(ctx, id)?;
    if update && super::active(&super::assignments(ctx)?[id]) {
        super::require_admin(ctx)?;
    }
    let text = fetch(ctx, &src.url)?;
    let _mutation = background.then(|| crate::mutation_lock().lock());
    let _guard = super::lock(ctx)?;
    let mut store = Store::open(ctx)?;
    let current = store.lookup(ctx, id)?;
    ensure!(src.url == current.url, "Hosts source changed during fetch");
    let state = super::load(ctx)?;
    let bound = super::active(&state["assignments"][id]) && state["enabled"] != false;
    if background {
        ensure!(
            bound && (!update || current.auto) && super::background::allowed(ctx),
            "Hosts source no longer active"
        );
    }
    let before = fs::read(store.file(ctx, &current)).unwrap_or_default();
    let local = pairs(&String::from_utf8_lossy(&before));
    let remote = pairs(&text);
    if !update {
        let meta = store.meta.entry(id.to_owned()).or_insert_with(|| json!({}));
        ensure!(meta.is_object(), "Invalid source metadata");
        meta["check"] = checked(
            remote.len(),
            remote.difference(&local).count(),
            local.difference(&remote).count(),
        );
        store.save(ctx)?;
        return Ok(store.public(ctx, &current));
    }
    let changed = local != remote;
    publish(ctx, &mut store, &current, &text, changed && bound)?;
    let mut value = store.public(ctx, &current);
    value["changed"] = json!(changed);
    value["applied"] = json!(changed && bound);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_hosts_and_multimaps() {
        let text = "1.2.3.4 A.example b.example # my note\n::1 b.example\n%iface host\n127.0.0.1 * bad/name\n";
        assert_eq!(parse(text).len(), 3);
        assert!(pairs(text).contains(&("1.2.3.4".into(), "a.example".into())));
        assert_eq!(
            public_url("https://a:b@example.org/file?q=secret#frag"),
            "https://example.org/file"
        );
    }
    #[test]
    fn invalid_source_ids_are_never_used_as_paths() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = Context::new(dir.path().into());
        write_json(
            &path(&ctx),
            &json!({"sources":[{"id":"../x","name":"Unsafe","url":"https://example.org"}]}),
        )?;
        assert!(providers(&ctx).is_err());
        assert!(delete(&ctx, "../x").is_err());
        Ok(())
    }

    #[test]
    fn failed_source_resync_undoes_copy_and_metadata() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = Context::new(dir.path().into());
        let src = Source {
            id: "url-example".into(),
            name: "Test".into(),
            url: "https://example.org/hosts".into(),
            auto: false,
        };
        let mut store = Store::open(&ctx)?;
        store.sources.push(src.clone());
        publish(&ctx, &mut store, &src, "1.2.3.4 a.example\n", false)?;
        let prior = read_json(&path(&ctx), Value::Null)?;
        write_json(
            &ctx.data.join("hosts.json"),
            &json!({"assignments":{"url-example":true,"missing":["test"]}}),
        )?;
        assert!(publish(&ctx, &mut store, &src, "5.6.7.8 b.example\n", true).is_err());
        assert_eq!(entries(&ctx, &src.id)?[0].0, "1.2.3.4");
        assert_eq!(read_json(&path(&ctx), Value::Null)?, prior);
        assert!(delete(&ctx, &src.id).is_err());
        assert_eq!(entries(&ctx, &src.id)?[0].1, "a.example");
        Ok(())
    }
    #[test]
    fn overlay_expires_after_bundle_update() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = Context::new(dir.path().into());
        atomic_write(&base(&ctx), b"1.2.3.4 a.example\n")?;
        let mut store = Store::open(&ctx)?;
        let src = store.lookup(&ctx, BUILTIN)?;
        publish(&ctx, &mut store, &src, "::1 a.example\n", false)?;
        assert_eq!(entries(&ctx, BUILTIN)?[0].0, "::1");
        atomic_write(&base(&ctx), b"1.2.3.5 b.example\n")?;
        assert_eq!(entries(&ctx, BUILTIN)?[0].0, "1.2.3.5");
        assert_eq!(set_auto(&ctx, BUILTIN, true)?["auto"], true);
        assert_eq!(providers(&ctx)?[0]["auto"], true);
        assert!(delete(&ctx, BUILTIN).is_err());
        assert!(add(&ctx, "bad", "file:///etc/hosts").is_err());
        Ok(())
    }
}
