//! Data releases have independent dates and exact per-file hashes. A local
//! modification never becomes an update candidate just because its file is listed.
use super::{
    Asset, VERSION, digest,
    files::{self, Files, Transaction},
    releases,
};
use crate::Context;
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub(super) const SHIPPED: &str = "data-manifest.json";
const STATE: &str = "data-update.json";
const LIMIT: u64 = 32 << 20;

pub fn is_data_path(rel: &str) -> bool {
    if !files::safe_name(rel) {
        return false;
    }
    let lower = rel.to_ascii_lowercase();
    if lower.ends_with("-user.txt")
        || matches!(
            lower.as_str(),
            "strategies/hostlists/ipset-all.txt"
                | "strategies/assets/active_discord_udp.bin"
                | "strategies/assets/active_game_udp.bin"
        )
    {
        return false;
    }
    match rel.rsplit_once('/') {
        Some((
            "strategies"
            | "strategies/winws1"
            | "strategies/hosts"
            | "strategies/hostlists"
            | "lists",
            name,
        )) => name.ends_with(".txt") || rel == "strategies/provider-map.json",
        Some(("strategies/assets", name)) => name.ends_with(".bin"),
        _ => false,
    }
}

pub(super) fn version_key(version: &str) -> Option<(jiff::civil::Date, Option<u16>)> {
    let (date, n) = if let Some((date, n)) = version
        .rsplit_once('.')
        .filter(|(date, _)| date.len() == 10)
    {
        if n.len() > 3 || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        (date, Some(n.parse().ok()?))
    } else {
        (version, None)
    };
    if date.len() != 10 || date.as_bytes()[4] != b'.' || date.as_bytes()[7] != b'.' {
        return None;
    }
    Some((jiff::civil::Date::strptime("%Y.%m.%d", date).ok()?, n))
}

#[derive(Deserialize)]
pub(super) struct Manifest {
    schema: u32,
    pub version: String,
    #[serde(default)]
    min_app: Option<String>,
    pub files: BTreeMap<String, String>,
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let manifest: Self = serde_json::from_slice(bytes)?;
        let mut paths = BTreeSet::new();
        ensure!(
            manifest.schema == 1
                && version_key(&manifest.version).is_some()
                && manifest.files.iter().all(|(path, hash)| is_data_path(path)
                    && paths.insert(path.to_lowercase())
                    && super::valid_digest(hash)),
            "Invalid data manifest"
        );
        if let Some(min) = &manifest.min_app {
            super::version(min)?;
        }
        Ok(manifest)
    }
    fn unpack(&self, ctx: &Context, bytes: &[u8]) -> Result<Files> {
        let entries =
            files::unpack(bytes, LIMIT).map_err(|_| anyhow::anyhow!(ctx.tr("err.data.invalid")))?;
        ensure!(
            entries.keys().eq(self.files.keys()),
            "{}",
            ctx.tr("err.data.invalid")
        );
        for (name, data) in &entries {
            ensure!(
                digest(data) == self.files[name],
                "{}",
                ctx.tr("err.data.checksum")
            );
        }
        Ok(entries)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    version: String,
    pristine: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Default, Serialize)]
struct Plan {
    add: Vec<String>,
    update: Vec<String>,
    keep: Vec<String>,
    same: usize,
    #[serde(skip)]
    expected: BTreeMap<String, Option<String>>,
}

fn local(root: &Path, rel: &str) -> Result<Option<String>> {
    let path = files::target(root, rel)?;
    if path.try_exists()? {
        Ok(Some(files::file_digest(&path)?))
    } else {
        Ok(None)
    }
}

impl State {
    fn load(ctx: &Context) -> Result<Self> {
        let mut state: Self = match fs::read(files::target(&ctx.data, STATE)?) {
            Ok(raw) => serde_json::from_slice(&raw)?,
            Err(e) if e.kind() == ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e.into()),
        };
        if let Ok(raw) = fs::read(files::target(&ctx.root, SHIPPED)?) {
            let manifest = Manifest::parse(&raw)?;
            if version_key(&manifest.version) > version_key(&state.version) {
                state.version = manifest.version;
            }
            for (name, hash) in manifest.files {
                state.pristine.entry(name).or_default().insert(hash);
            }
        }
        Ok(state)
    }
    fn preview(&self, ctx: &Context, manifest: &Manifest) -> Result<Plan> {
        let mut plan = Plan::default();
        for (name, hash) in &manifest.files {
            let current = local(&ctx.root, name)?;
            match &current {
                None => plan.add.push(name.clone()),
                Some(value) if value == hash => {
                    plan.same += 1;
                    continue;
                }
                Some(value)
                    if self
                        .pristine
                        .get(name)
                        .is_some_and(|known| known.contains(value)) =>
                {
                    plan.update.push(name.clone())
                }
                Some(_) => {
                    plan.keep.push(name.clone());
                    continue;
                }
            }
            plan.expected.insert(name.clone(), current);
        }
        Ok(plan)
    }
    fn current(&self) -> Option<&str> {
        version_key(&self.version).map(|_| self.version.as_str())
    }
    fn info(&self, ctx: &Context, manifest: &Manifest) -> Result<Value> {
        let newer = version_key(&manifest.version) > version_key(&self.version);
        let compatible = match &manifest.min_app {
            Some(required) => super::version(VERSION)? >= super::version(required)?,
            None => true,
        };
        Ok(
            json!({"current":self.current(),"latest":manifest.version,"update":newer,
            "installable":newer && compatible,"plan":self.preview(ctx,manifest)?,"min_app":manifest.min_app,
            "release":format!("data-{}",manifest.version),"error":null}),
        )
    }
    fn apply(mut self, ctx: &Context, manifest: &Manifest, entries: Files) -> Result<Value> {
        let plan = self.preview(ctx, manifest)?;
        let lists: Vec<_> = plan
            .expected
            .keys()
            .filter_map(|path| path.strip_prefix("lists/")?.strip_suffix(".txt"))
            .collect();
        if !lists.is_empty() {
            crate::config::snapshot(ctx, &[], &lists, "auto")?;
        }
        for (name, hash) in &manifest.files {
            self.pristine
                .entry(name.clone())
                .or_default()
                .insert(hash.clone());
        }
        self.version.clone_from(&manifest.version);
        let state = serde_json::to_vec_pretty(&self)?;
        Transaction::new(&ctx.root)?.commit(|tx| {
            for (name, expected) in &plan.expected {
                ensure!(
                    &local(&ctx.root, name)? == expected,
                    "File changed while updating: {name}"
                );
                tx.change(
                    &files::target(&ctx.root, name)?,
                    Some(&entries[name]),
                    false,
                )?;
            }
            tx.change(&files::target(&ctx.data, STATE)?, Some(&state), false)
        })?;
        let mut result = json!({"version":manifest.version, "added":plan.add, "updated":plan.update,
            "kept": plan.keep,"apply_errors":[],"restarted":false});
        if !lists.is_empty() {
            for name in &lists {
                crate::lists::mark_written(ctx, name, Some(&entries[&format!("lists/{name}.txt")]));
            }
            let names = lists.into_iter().map(str::to_owned).collect::<Vec<_>>();
            result["apply_errors"] = crate::lists::apply_changes(ctx, &names)
                .unwrap_or_else(|e| json!([{"module":"lists","error":e.to_string()}]));
        }
        if plan.expected.keys().any(|name| {
            name.starts_with("strategies/")
                && !name.starts_with("strategies/hostlists/")
                && !name.ends_with(".json")
        }) {
            match crate::winws::restart_if_running(ctx) {
                Ok(restarted) => result["restarted"] = json!(restarted),
                Err(e) => result["restart_error"] = json!(e.to_string()),
            }
        }
        Ok(result)
    }
}

fn latest(releases: &[Value]) -> Option<(&str, Asset, Asset)> {
    releases
        .iter()
        .filter_map(|release| {
            if release["draft"] == true {
                return None;
            }
            let version = release["tag_name"].as_str()?.strip_prefix("data-")?;
            let key = version_key(version)?;
            let zip = Asset::find(release, &format!("chimera-data-{version}.zip"))?;
            let meta = Asset::find(release, &format!("chimera-data-{version}.json"))?;
            Some((key, (version, meta, zip)))
        })
        .max_by_key(|r| r.0)
        .map(|r| r.1)
}

fn download(ctx: &Context, asset: &Asset) -> Result<Vec<u8>> {
    ensure!(asset.verified(), "{}", ctx.tr("err.data.unverified"));
    let bytes = asset
        .download(LIMIT, |_| {})
        .with_context(|| ctx.tr("err.data.network"))?;
    ensure!(
        digest(&bytes) == asset.hash,
        "{}",
        ctx.tr("err.data.checksum")
    );
    Ok(bytes)
}

pub(super) fn run(ctx: &Context, install: bool) -> Result<Value> {
    ensure!(super::packaged(ctx), "{}", ctx.tr("err.data.source_run"));
    let state = State::load(ctx)?;
    let records = releases().with_context(|| ctx.tr("err.data.network"))?;
    let Some((version, meta, zip)) = latest(&records) else {
        ensure!(!install, "{}", ctx.tr("err.data.nothing"));
        return Ok(
            json!({"current":state.current(),"latest":null,"update":false,"installable":false,"plan":null,"min_app":null,"error":null}),
        );
    };
    let manifest =
        Manifest::parse(&download(ctx, &meta)?).with_context(|| ctx.tr("err.data.invalid"))?;
    ensure!(
        manifest.version == version,
        "{}",
        ctx.tr("err.data.invalid")
    );
    let info = state.info(ctx, &manifest)?;
    if !install {
        return Ok(info);
    }
    ensure!(info["update"] == true, "{}", ctx.tr("err.data.nothing"));
    ensure!(
        info["installable"] == true,
        "{}",
        ctx.tr("err.data.app_too_old")
    );
    let entries = manifest.unpack(ctx, &download(ctx, &zip)?)?;
    state.apply(ctx, &manifest, entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::tests::zip;

    #[test]
    fn data_allowlist() {
        for rel in [
            "strategies/alt.txt",
            "strategies/hostlists/list-general.txt",
            "strategies/winws1/foo.txt",
            "strategies/provider-map.json",
            "lists/youtube.txt",
            "strategies/assets/test.bin",
        ] {
            assert!(is_data_path(rel), "{rel}");
        }
        for rel in [
            "strategies/hostlists/list-general-user.txt",
            "strategies/hostlists/ipset-all.txt",
            "strategies/assets/ACTIVE_GAME_UDP.bin",
            "config.json",
            "lists/../config.json",
            "lists/sub/x.txt",
            "Chimera.exe",
            "lists\\youtube.txt",
        ] {
            assert!(!is_data_path(rel), "{rel}");
        }
    }

    #[test]
    fn newest_data_release_must_have_both_assets_and_valid_date() {
        fn release(v: &str) -> Value {
            json!({"tag_name":format!("data-{v}"),"assets":[{"name":format!("chimera-data-{v}.json")},{"name":format!("chimera-data-{v}.zip")}]})
        }
        let mut draft = release("2026.12.16");
        draft["draft"] = json!(true);
        let mut broken = release("2026.12.15");
        broken["assets"][0] = Value::Null;
        let releases = [
            draft,
            broken,
            release("2026.12.13.2"),
            release("2026.12.13.10"),
            release("2026.12.13"),
            release("2026.13.01"),
        ];
        assert_eq!(latest(&releases).unwrap().0, "2026.12.13.10");
    }

    #[test]
    fn preview_recognizes_modified_existing_new_and_historical_files() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        fs::create_dir(dir.path().join("lists")).unwrap();
        for name in ["lists/a.txt", "lists/b.txt", "lists/c.txt"] {
            fs::write(dir.path().join(name), b"original").unwrap();
        }
        super::super::write_manifests(dir.path(), "2026.10.01").unwrap();
        fs::write(dir.path().join("lists/b.txt"), b"mine").unwrap();
        fs::write(dir.path().join("lists/d.txt"), b"old").unwrap();
        crate::write_json(
            &ctx.data.join(STATE),
            &json!({"version":"2026.10.02","pristine":{"lists/d.txt":[digest(b"old")]}}),
        )
        .unwrap();
        let next=Manifest::parse(json!({"schema":1,"version":"2026.10.03","min_app":"999.0.0","files":{
            "lists/a.txt":digest(b"new"),"lists/b.txt":digest(b"new"),"lists/c.txt":digest(b"original"),
            "lists/d.txt":digest(b"new"),"lists/e.txt":digest(b"add")
        }}).to_string().as_bytes()).unwrap();
        let info = State::load(&ctx).unwrap().info(&ctx, &next).unwrap();
        assert_eq!(info["current"], "2026.10.02");
        assert_eq!(info["update"], true);
        assert_eq!(info["installable"], false);
        assert_eq!(
            info["plan"],
            json!({"add":["lists/e.txt"],"update":["lists/a.txt","lists/d.txt"],"keep":["lists/b.txt"],"same":1})
        );
    }

    #[test]
    fn verified_archive_commits_data_and_version_together() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        let name = "strategies/provider-map.json";
        let next = Manifest::parse(
            json!({"schema":1,"version":"2026.10.03","files":{name:digest(b"{}")}})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        assert!(next.unpack(&ctx, &zip(&[(name, b"oops")])).is_err());
        assert!(
            next.unpack(&ctx, &zip(&[(name, b"{}"), ("config.json", b"x")]))
                .is_err()
        );
        let entries = next.unpack(&ctx, &zip(&[(name, b"{}")])).unwrap();
        let info = State::load(&ctx)
            .unwrap()
            .apply(&ctx, &next, entries)
            .unwrap();
        assert_eq!(info["added"], json!([name]));
        assert_eq!(fs::read(ctx.root.join(name)).unwrap(), b"{}");
        let state = State::load(&ctx).unwrap();
        assert_eq!(state.current(), Some("2026.10.03"));
        assert_eq!(state.info(&ctx, &next).unwrap()["update"], false);
    }
}
