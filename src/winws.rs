//! Backend for the native zapret engines. Strategy selection, list edits and
//! previews are separate from privileged launches.
mod filters;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod process;
pub(crate) mod strategy;
#[cfg(windows)]
mod windows;

use crate::{Context, atomic_write, components, lists, read_json, write_json};
use anyhow::{Context as _, Result, bail, ensure};
pub use filters::validate_game_range;
use parking_lot::Mutex;
use process::{Runtime, dry_run};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

static RUNTIME: Mutex<Runtime> = Mutex::new(Runtime::new());
#[cfg(target_os = "macos")]
pub(crate) const ENGINES: [&str; 1] = ["zapret1"];
#[cfg(not(target_os = "macos"))]
pub(crate) const ENGINES: [&str; 2] = ["zapret2", "zapret1"];
type Shape = (bool, bool);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    last_strategy: Option<String>,
    autostart: bool,
    lists: Vec<String>,
    engine: String,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            last_strategy: None,
            autostart: false,
            lists: Vec::new(),
            engine: ENGINES[0].into(),
            extra: BTreeMap::new(),
        }
    }
}
impl Config {
    fn load(ctx: &Context) -> Result<Self> {
        let mut raw = read_json(&ctx.data.join("winws.json"), json!({}))?;
        ensure!(raw.is_object(), "Invalid winws.json");
        if !raw["engine"].as_str().is_some_and(|s| ENGINES.contains(&s)) {
            raw["engine"] = json!(ENGINES[0]);
        }
        Ok(serde_json::from_value(raw)?)
    }
    fn save(&self, ctx: &Context) -> Result<()> {
        write_json(&ctx.data.join("winws.json"), &serde_json::to_value(self)?)
    }
}

fn component(engine: &str) -> Result<&'static str> {
    ensure!(
        ENGINES.contains(&engine),
        "Unsupported engine on this platform"
    );
    match engine {
        "zapret1" => Ok("winws1"),
        "zapret2" => Ok("winws"),
        _ => bail!("Unknown engine"),
    }
}

fn hostlists(ctx: &Context) -> PathBuf {
    ctx.root.join("strategies/hostlists")
}

fn guard_paths(ctx: &Context) -> Result<()> {
    for subdir in ["strategies", "strategies/hostlists", "strategies/assets"] {
        ensure!(
            !ctx.root.join(subdir).is_symlink(),
            "Invalid strategy directory"
        );
    }
    Ok(())
}

pub(crate) fn strategy_exists(ctx: &Context, id: &str) -> Result<bool> {
    for engine in ENGINES {
        if strategy::strategies(ctx, engine)?
            .iter()
            .any(|s| s["id"] == id)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Keep output files in sync with their saved selection even if one of the
/// atomic replacements fails. No generated network file is ever left empty in
/// the selected-lists profile: an empty ipset there would match all addresses.
fn update_lists(
    ctx: &Context,
    root: &Path,
    names: &[String],
    direct: bool,
    save: impl FnOnce() -> Result<()>,
) -> Result<Shape> {
    guard_paths(ctx)?;
    let (domains, mut networks) = lists::split_lists(ctx, names)?;
    let shape = (!domains.is_empty(), !networks.is_empty());
    let paths = if direct {
        [
            root.join("list-direct-user.txt"),
            root.join("ipset-direct-user.txt"),
        ]
    } else {
        if networks.is_empty() {
            networks.push(filters::PLACEHOLDER.to_owned());
        }
        [
            root.join("list-general-user.txt"),
            root.join("ipset-user.txt"),
        ]
    };
    let mut previous = Vec::new();
    let result = (|| -> Result<()> {
        for (path, items) in paths.iter().zip([domains, networks]) {
            ensure!(!path.is_symlink(), "Invalid hostlist file");
            let old = if path.try_exists()? {
                Some(fs::read(path)?)
            } else {
                None
            };
            let text = if items.is_empty() {
                String::new()
            } else {
                format!("{}\n", items.join("\n"))
            };
            if old.as_deref() != Some(text.as_bytes()) {
                atomic_write(path, text.as_bytes())?;
                previous.push((path, old));
            }
        }
        save()
    })();
    if let Err(e) = result {
        for (path, old) in previous.into_iter().rev() {
            if let Some(data) = old {
                atomic_write(path, &data)?;
            } else {
                fs::remove_file(path)?;
            }
        }
        return Err(e);
    }
    Ok(shape)
}

fn direct_lists(ctx: &Context, folder: &Path) -> Result<Shape> {
    let proxy = read_json(&ctx.data.join("proxy.json"), json!({}))?;
    let available = lists::available_lists(ctx)?;
    let names = proxy["direct_lists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| available.iter().any(|name| name == s))
        .map(String::from)
        .collect::<Vec<_>>();
    update_lists(ctx, folder, &names, true, || Ok(()))
}

fn posix(path: &Path) -> Result<String> {
    let s = std::path::absolute(path)?
        .to_str()
        .context("Unsupported path encoding")?
        .replace('\\', "/");
    Ok(s.strip_prefix("//?/").unwrap_or(&s).to_string())
}

fn finalize(
    ctx: &Context,
    mut lines: Vec<String>,
    root: &Path,
    lists: &Path,
) -> Result<(Vec<String>, Shape)> {
    let cfg = Config::load(ctx)?;
    update_lists(ctx, lists, &cfg.lists, false, || Ok(()))?;
    let shape = direct_lists(ctx, lists)?;
    let ipset = lists.join("ipset-all.txt");
    if !ipset.try_exists()? {
        atomic_write(&ipset, format!("{}\n", filters::PLACEHOLDER).as_bytes())?;
    }
    let any_ip = fs::read_to_string(&ipset)?.trim().is_empty();
    #[cfg(target_os = "macos")]
    strategy::port::mac_youtube_ws(
        &mut lines,
        cfg.extra
            .get("youtube_ws")
            .and_then(Value::as_str)
            .unwrap_or("ws-disorder"),
    )?;
    #[cfg(not(target_os = "macos"))]
    strategy::port::youtube_ws(
        &mut lines,
        cfg.extra
            .get("youtube_ws")
            .and_then(Value::as_str)
            .unwrap_or("ws-disorder"),
    )?;
    let paths = [
        ("{WINWS}", posix(root)?),
        ("{ASSETS}", posix(&ctx.root.join("strategies/assets"))?),
        ("{LISTS}", posix(lists)?),
        ("{FLOWSEAL}", posix(&ctx.root.join("assets/flowseal"))?),
    ];
    let user_ipset = format!("--ipset={}/ipset-user.txt", paths[2].1);
    let mut direct = vec![];
    if shape.0 {
        direct.push(format!(
            "--hostlist-exclude={}/list-direct-user.txt",
            paths[2].1
        ));
    }
    if shape.1 {
        direct.push(format!(
            "--ipset-exclude={}/ipset-direct-user.txt",
            paths[2].1
        ));
    }
    let mut out = vec![];
    for mut arg in lines {
        for (key, value) in &paths {
            arg = arg.replace(key, value);
        }
        if any_ip && arg == user_ipset {
            continue;
        }
        if arg == "--new" {
            out.extend(direct.iter().cloned());
        }
        out.push(arg);
    }
    out.extend(direct);
    let args = filters::apply_game(ctx, out)?;
    ensure!(!args.is_empty(), ctx.tr("err.winws.strategy_empty"));
    Ok((args, shape))
}

fn core_state(ctx: &Context, runtime: &Runtime, config: &Config) -> Value {
    let current = runtime.current(ctx);
    let external = runtime.external(ctx);
    json!({"running":current.is_some()||external,"external":external,"current":current,
        "last_strategy":config.last_strategy,"autostart":config.autostart,
        "lists":config.lists,"engine":config.engine,"youtube_ws":config.extra.get("youtube_ws").and_then(Value::as_str).unwrap_or("ws-disorder")})
}

fn state(ctx: &Context, runtime: &Runtime, config: &Config) -> Result<Value> {
    let mut v = core_state(ctx, runtime, config);
    let available = lists::available_lists(ctx)?;
    v["error"] = json!(runtime.error(ctx));
    // Keep the list picker usable even after a manual deletion or an
    // invalid edit. A launch still requires all selected files to be valid.
    let (domains, nets) = match lists::split_lists(ctx, &config.lists) {
        Ok(entries) => entries,
        Err(e) => {
            if v["error"].is_null() {
                v["error"] = json!(e.to_string());
            }
            let valid = config
                .lists
                .iter()
                .filter(|n| available.contains(n))
                .cloned()
                .collect::<Vec<_>>();
            lists::split_lists(ctx, &valid).unwrap_or_default()
        }
    };
    v["list_domains"] = json!(domains.len());
    v["list_ips"] = json!(nets.len());
    v["all_lists"] = json!(available);
    v["strategies"] = json!(strategy::strategies(ctx, &config.engine)?);
    #[cfg(windows)]
    {
        v["windivert"] = json!(windows::driver());
    }
    #[cfg(not(windows))]
    {
        v["windivert"] = Value::Null;
    }
    for engine in ENGINES {
        let installed = components::installed(ctx, component(engine)?);
        v["engines"][engine] = json!(installed.is_some());
        if config.engine == engine {
            v["version"] = installed.unwrap_or_default()["version"].clone();
        }
    }
    Ok(v)
}

pub fn capture(ctx: &Context) -> Result<Value> {
    let mut runtime = RUNTIME.lock();
    runtime.poll(ctx)?;
    Ok(core_state(ctx, &runtime, &Config::load(ctx)?))
}

pub fn running_engine(ctx: &Context) -> Result<Option<String>> {
    let mut runtime = RUNTIME.lock();
    runtime.poll(ctx)?;
    Ok(runtime.engine(ctx))
}

pub fn set_last_strategy(ctx: &Context, strategy: Option<&str>) -> Result<()> {
    let _guard = RUNTIME.lock();
    if let Some(id) = strategy {
        ensure!(
            strategy_exists(ctx, id)?,
            ctx.tr("err.winws.manager.no_strategy").replace("{p0}", id)
        );
    }
    let mut config = Config::load(ctx)?;
    config.last_strategy = strategy.map(str::to_string);
    config.save(ctx)
}

pub fn select_strategy(ctx: &Context, id: &str) -> Result<()> {
    set_last_strategy(ctx, Some(id))
}

pub fn set_lists(ctx: &Context, names: &[String]) -> Result<Value> {
    let mut runtime = RUNTIME.lock();
    runtime.poll(ctx)?;
    let valid = lists::available_lists(ctx)?;
    let mut config = Config::load(ctx)?;
    config.lists = names
        .iter()
        .filter(|n| valid.contains(n))
        .cloned()
        .collect();
    update_lists(ctx, &hostlists(ctx), &config.lists, false, || {
        config.save(ctx)
    })?;
    state(ctx, &runtime, &config)
}

pub fn refresh_direct(ctx: &Context) -> Result<()> {
    let mut runtime = RUNTIME.lock();
    runtime.poll(ctx)?;
    let shape = direct_lists(ctx, &hostlists(ctx))?;
    if runtime.shape(ctx).is_some_and(|s| s != shape) {
        restart(ctx, &mut runtime)?;
    }
    Ok(())
}

fn restart(ctx: &Context, runtime: &mut Runtime) -> Result<bool> {
    if let Some(id) = runtime.current(ctx).map(str::to_owned) {
        runtime.start(ctx, &id, &Config::load(ctx)?.engine)?;
        return Ok(true);
    }
    Ok(false)
}

pub fn restart_if_running(ctx: &Context) -> Result<bool> {
    let mut runtime = RUNTIME.lock();
    runtime.poll(ctx)?;
    restart(ctx, &mut runtime)
}

pub fn autostart(ctx: &Context) -> Result<()> {
    let mut runtime = RUNTIME.lock();
    let config = Config::load(ctx)?;
    if config.autostart
        && let Some(id) = &config.last_strategy
        && strategy_exists(ctx, id)?
    {
        runtime.start(ctx, id, &config.engine)?;
    }
    Ok(())
}
pub fn shutdown(ctx: &Context) -> Result<()> {
    RUNTIME.lock().stop(ctx)
}

fn restore_inner(ctx: &Context, target: &Value, restore_running: bool) -> Result<()> {
    let mut runtime = RUNTIME.lock();
    runtime.poll(ctx)?;
    ensure!(
        !runtime.external(ctx) && target["external"] != true,
        ctx.tr("err.winws.foreign")
    );
    let mut config = Config::load(ctx)?;
    let previous = config.clone();
    let selected: Config = serde_json::from_value(target.clone())?;
    ensure!(
        ENGINES.contains(&selected.engine.as_str()),
        ctx.tr("err.backup.invalid")
    );
    if let Some(id) = &selected.last_strategy {
        ensure!(
            strategy_exists(ctx, id)?,
            ctx.tr("err.winws.manager.no_strategy").replace("{p0}", id)
        );
    }
    if let Some(mode) = selected.extra.get("youtube_ws") {
        ensure!(
            matches!(
                mode.as_str(),
                Some("disabled" | "ws-disorder" | "ws-disorder2" | "ws-fake")
            ),
            ctx.tr("err.backup.invalid")
        );
        config.extra.insert("youtube_ws".into(), mode.clone());
    } else {
        config.extra.remove("youtube_ws");
    }
    config.engine = selected.engine;
    config.last_strategy = selected.last_strategy;
    config.autostart = selected.autostart;
    config.lists = selected.lists;
    let desired = if restore_running {
        if target["running"] == true {
            Some(
                target["current"]
                    .as_str()
                    .context("Missing strategy in snapshot")?,
            )
        } else {
            None
        }
    } else if runtime.current(ctx).is_some() {
        config.last_strategy.as_deref()
    } else {
        None
    };
    if let Some(id) = desired {
        strategy::lines(ctx, id, &config.engine)?;
    }
    update_lists(ctx, &hostlists(ctx), &config.lists, false, || {
        config.save(ctx)
    })?;
    let result = match desired {
        None => runtime.stop(ctx),
        Some(id)
            if runtime.current(ctx) == Some(id)
                && runtime.engine(ctx).as_deref() == Some(&config.engine) =>
        {
            Ok(())
        }
        Some(id) => runtime.start(ctx, id, &config.engine),
    };
    if let Err(error) = result {
        update_lists(ctx, &hostlists(ctx), &previous.lists, false, || {
            previous.save(ctx)
        })?;
        return Err(error);
    }
    Ok(())
}

pub fn restore(ctx: &Context, before: &Value) -> Result<()> {
    restore_inner(ctx, before, true)
}
pub fn restore_config(ctx: &Context, target: &Value) -> Result<()> {
    restore_inner(ctx, target, false)
}

fn set_engine(
    ctx: &Context,
    runtime: &mut Runtime,
    config: &mut Config,
    engine: &str,
) -> Result<Value> {
    ensure!(
        ENGINES.contains(&engine),
        ctx.tr("err.winws.engine_unknown").replace("{p0}", engine)
    );
    let mut stopped = false;
    if config.engine != engine {
        let current = runtime.current(ctx).map(str::to_owned);
        let old = config.engine.clone();
        config.engine = engine.into();
        config.save(ctx)?;
        if let Some(id) = current {
            let can_run = strategy::strategies(ctx, engine)?
                .iter()
                .any(|s| s["id"] == id && s["runnable"] == true);
            let result = if can_run {
                runtime.start(ctx, &id, engine)
            } else {
                stopped = true;
                runtime.stop(ctx)
            };
            if let Err(e) = result {
                config.engine = old;
                config.save(ctx)?;
                return Err(e);
            }
        }
    }
    let mut data = state(ctx, runtime, config)?;
    data["stopped"] = json!(stopped);
    Ok(data)
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let command = args.get(1).context("chimera winws --help")?.as_str();
    let params = &args[2..];
    let required = |i: usize| {
        params
            .get(i)
            .map(String::as_str)
            .context("chimera winws --help")
    };
    guard_paths(ctx)?;
    if command == "lists" {
        return set_lists(ctx, params);
    }
    let mut runtime = RUNTIME.lock();
    runtime.poll(ctx)?;
    let mut config = Config::load(ctx)?;
    match command {
        "state" => (),
        "strategies" => return Ok(json!(strategy::strategies(ctx, &config.engine)?)),
        "youtube-ws" => {
            let mode = required(0)?;
            ensure!(
                matches!(
                    mode,
                    "disabled" | "ws-disorder" | "ws-disorder2" | "ws-fake"
                ),
                "Invalid YouTube WS mode"
            );
            let active = runtime.current(ctx).map(str::to_owned);
            let previous = config.clone();
            config.extra.insert("youtube_ws".into(), json!(mode));
            config.save(ctx)?;
            if (config.engine == "zapret2" || cfg!(target_os = "macos"))
                && let Err(error) = restart(ctx, &mut runtime)
            {
                previous.save(ctx)?;
                if let Some(id) = active {
                    runtime.start(ctx, &id, &previous.engine)?;
                }
                return Err(error);
            }
        }
        "engine" => return set_engine(ctx, &mut runtime, &mut config, required(0)?),
        "autostart" => {
            config.autostart = match required(0)?.to_lowercase().as_str() {
                "on" | "true" | "1" | "yes" | "да" => true,
                "off" | "false" | "0" | "no" | "нет" => false,
                _ => bail!(ctx.tr("cli.usage.need_onoff")),
            };
            config.save(ctx)?;
        }
        "start" => {
            let id = params
                .first()
                .or(config.last_strategy.as_ref())
                .context(ctx.tr("cli.err.no_strategy"))?
                .clone();
            runtime.start(ctx, &id, &config.engine)?;
            if config.last_strategy.as_ref() != Some(&id) {
                config.last_strategy = Some(id);
                if let Err(e) = config.save(ctx) {
                    runtime.stop(ctx)?;
                    return Err(e);
                }
            }
        }
        "stop" => {
            ensure!(!runtime.external(ctx), ctx.tr("err.winws.foreign"));
            runtime.stop(ctx)?;
        }
        "filters" => return filters::state(ctx),
        "ipset-update" => return filters::update_ipset(ctx),
        "game" | "fake" | "ipset" => {
            let (mut value, apply) = match command {
                "game" => (filters::set_game(ctx, params)?, true),
                "fake" => (filters::set_fake(ctx, required(0)?, required(1)?)?, true),
                _ => {
                    let before = filters::ipset_mode(ctx)? == "any";
                    let status = filters::set_ipset(ctx, required(0)?)?;
                    let changed = before != (status["state"] == "any");
                    (status, changed)
                }
            };
            if apply && let Err(e) = restart(ctx, &mut runtime) {
                value["apply_error"] = json!(e.to_string());
                value["apply_error_code"] = json!("winws_restart");
                value["apply_error_params"] = json!({});
            }
            return Ok(value);
        }
        name if name.starts_with("strategy-") => {
            let result = strategy::run(ctx, args, &config.engine)?;
            if command != "strategy-delete" {
                return Ok(result);
            }
            if config.last_strategy.as_deref() == Some(required(0)?) {
                config.last_strategy = None;
                config.save(ctx)?;
            }
        }
        _ => bail!("chimera winws --help"),
    }
    state(ctx, &runtime, &config)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cmd(ctx: &Context, args: &[&str]) -> Result<Value> {
        run(
            ctx,
            &std::iter::once("winws")
                .chain(args.iter().copied())
                .map(str::to_string)
                .collect::<Vec<_>>(),
        )
    }
    fn setup() -> Result<(tempfile::TempDir, Context)> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        atomic_write(
            &ctx.root.join("lists/news.txt"),
            b"www.EXAMPLE.com\n10.0.0.5/24\n",
        )?;
        atomic_write(&ctx.root.join("lists/music.txt"), b"music.example\n")?;
        atomic_write(
            &ctx.root.join(if cfg!(target_os = "macos") {
                "assets/zapret-mac/alt.txt"
            } else {
                "strategies/winws1/alt.txt"
            }),
            b"# name: ALT\n--wf-tcp=443\n--filter-tcp=443\n",
        )?;
        Ok((tmp, ctx))
    }

    #[test]
    fn selection_is_independent_of_engine_and_does_not_start_it() -> Result<()> {
        let (_tmp, ctx) = setup()?;
        assert_eq!(
            cmd(&ctx, &["strategies"])?.as_array().unwrap().len(),
            usize::from(cfg!(target_os = "macos"))
        );
        assert!(!ctx.data.exists());
        write_json(
            &ctx.data.join("winws.json"),
            &json!({"engine":false,"unknown":[3]}),
        )?;
        select_strategy(&ctx, "alt")?;
        assert!(select_strategy(&ctx, "../file").is_err());
        assert_eq!(Config::load(&ctx)?.engine, ENGINES[0]);
        assert!(cmd(&ctx, &["engine", "invalid"]).is_err());
        let state = cmd(&ctx, &["engine", "zapret1"])?;
        assert_eq!(state["strategies"][0]["id"], "alt");
        assert_eq!(state["last_strategy"], "alt");
        assert_eq!(state["stopped"], false);
        assert!(state["current"].is_null());
        assert_eq!(cmd(&ctx, &["autostart", "on"])?["autostart"], true);
        assert!(running_engine(&ctx)?.is_none());
        assert_eq!(Config::load(&ctx)?.extra["unknown"], json!([3]));
        assert!(!ctx.root.join("bin").exists());
        Ok(())
    }

    #[test]
    fn list_assignment_rolls_back_both_outputs_and_preserves_a_safe_empty_ipset() -> Result<()> {
        let (_tmp, ctx) = setup()?;
        let state = cmd(&ctx, &["lists", "news", "missing"])?;
        assert_eq!(state["lists"], json!(["news"]));
        assert_eq!(state["list_domains"], 1);
        assert_eq!(state["list_ips"], 1);
        let root = hostlists(&ctx);
        let domains = root.join("list-general-user.txt");
        let networks = root.join("ipset-user.txt");
        let result = update_lists(&ctx, &root, &["music".into()], false, || {
            bail!("write failed")
        });
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&domains)?, "example.com\n");
        assert_eq!(fs::read_to_string(&networks)?, "10.0.0.0/24\n");
        assert_eq!(cmd(&ctx, &["lists", "music"])?["list_ips"], 0);
        assert_eq!(fs::read_to_string(&networks)?.trim(), filters::PLACEHOLDER);
        Ok(())
    }

    #[test]
    fn finalization_excludes_direct_targets_in_every_profile_and_respects_any_mode() -> Result<()> {
        let (_tmp, ctx) = setup()?;
        write_json(
            &ctx.data.join("proxy.json"),
            &json!({"direct_lists":["news"]}),
        )?;
        let lines = [
            "--wf-tcp-out=443",
            "--ipset={LISTS}/ipset-user.txt",
            "--new",
            "--filter-tcp=80",
            "--ipset={LISTS}/ipset-all.txt",
        ]
        .map(String::from);
        let staged = tempfile::tempdir()?;
        atomic_write(&staged.path().join("ipset-all.txt"), b"")?;
        let (preview, shape) = finalize(&ctx, lines.to_vec(), &ctx.root, staged.path())?;
        assert_eq!(shape, (true, true));
        assert!(!hostlists(&ctx).exists());
        let profiles: Vec<_> = preview.split(|arg| arg == "--new").collect();
        // ZapretMac prepends the active YouTube WS profile.
        assert_eq!(profiles.len(), 2 + usize::from(cfg!(target_os = "macos")));
        for profile in profiles {
            for prefix in ["--hostlist-exclude=", "--ipset-exclude="] {
                assert_eq!(
                    profile.iter().filter(|arg| arg.starts_with(prefix)).count(),
                    1
                );
            }
        }
        assert!(!preview.iter().any(|s| s.ends_with("/ipset-user.txt")));
        assert!(preview.iter().any(|s| s.ends_with("/ipset-all.txt")));
        let (normal, _) = finalize(&ctx, lines.to_vec(), &ctx.root, &hostlists(&ctx))?;
        assert!(normal.iter().any(|s| s.ends_with("/ipset-user.txt")));
        Ok(())
    }

    #[test]
    fn invalid_game_settings_are_atomic() -> Result<()> {
        let (_tmp, ctx) = setup()?;
        assert!(cmd(&ctx, &["game", "tcp", "--tcp", "42", "--udp", "0"]).is_err());
        assert!(!ctx.root.join("config.json").exists());
        let state = cmd(&ctx, &["game", "tcp", "--tcp", "443, 8080"])?;
        assert_eq!(state["game"], "tcp");
        assert_eq!(state["game_ranges"]["tcp"], "443,8080");
        assert!(cmd(&ctx, &["game", "bogus"]).is_err());
        assert_eq!(cmd(&ctx, &["filters"])?["game"], "tcp");
        Ok(())
    }

    #[test]
    fn check_missing_binary_does_not_install_or_write_to_live_lists() -> Result<()> {
        let (_tmp, ctx) = setup()?;
        let file = ctx.root.join(if cfg!(target_os = "macos") {
            "assets/zapret-mac/alt.txt"
        } else {
            "strategies/winws1/alt.txt"
        });
        assert!(
            cmd(
                &ctx,
                &[
                    "strategy-check",
                    file.to_str().unwrap(),
                    "--engine",
                    "zapret1"
                ]
            )
            .is_err()
        );
        assert!(!hostlists(&ctx).exists());
        assert!(!ctx.root.join("bin").exists());
        Ok(())
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    fn deleted_list_keeps_selection_editable() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let ctx = Context::new(temp.path().into());
        atomic_write(&ctx.root.join("lists/news.txt"), b"example.org\n")?;
        write_json(
            &ctx.data.join("winws.json"),
            &json!({"lists":["missing","news"]}),
        )?;
        let state = run(&ctx, &["winws".into(), "state".into()])?;
        assert_eq!(state["all_lists"], json!(["news"]));
        assert_eq!(state["list_domains"], 1);
        assert!(
            state["error"]
                .as_str()
                .is_some_and(|s| s.contains("missing"))
        );
        let fixed = set_lists(&ctx, &["news".into()])?;
        assert_eq!(fixed["lists"], json!(["news"]));
        assert!(fixed["error"].is_null());
        Ok(())
    }
}
