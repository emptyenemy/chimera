//! Inventory of build inputs. Looking up installed versions is entirely offline.
use super::{client, valid_tag};
use crate::{Context, read_json};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) mod flowseal;
struct Source {
    id: &'static str,
    label: &'static str,
    kind: &'static str,
    repo: &'static str,
    pinned: &'static str,
}

const SOURCES: &[Source] = &[
    Source {
        id: "rust",
        label: "Rust",
        kind: "rust",
        repo: "https://github.com/rust-lang/rust",
        pinned: "",
    },
    Source {
        id: "zapret-discord-youtube",
        label: "strategies_flowseal",
        kind: "tag",
        repo: "https://github.com/Flowseal/zapret-discord-youtube",
        pinned: "",
    },
    Source {
        id: "zapret2",
        label: "zapret2_engine_winws2",
        kind: "tag",
        repo: "https://github.com/bol-van/zapret2",
        pinned: "",
    },
    Source {
        id: "tg-ws-proxy",
        label: "tg_proxy_flowseal",
        kind: "tag",
        repo: "https://github.com/Flowseal/tg-ws-proxy",
        pinned: "",
    },
    Source {
        id: "zapret-mac-discord-youtube",
        label: "ZapretMac",
        kind: "pin",
        repo: "https://github.com/Flowseal/zapret-mac-discord-youtube",
        pinned: "1.1.2",
    },
    Source {
        id: "inter",
        label: "inter_font",
        kind: "pin",
        repo: "https://github.com/rsms/inter",
        pinned: "v4.1",
    },
    Source {
        id: "jetbrainsmono",
        label: "jetbrains_mono_font",
        kind: "pin",
        repo: "https://github.com/JetBrains/JetBrainsMono",
        pinned: "v2.304",
    },
    Source {
        id: "cheburcheck",
        label: "cheburcheck_rkn_registry",
        kind: "service",
        repo: "https://cheburcheck.ru",
        pinned: "",
    },
];

fn tr(ctx: &Context, key: &str) -> String {
    ctx.tr(&format!("msg.modules.upstream.{key}"))
}

impl Source {
    fn dir(&self, ctx: &Context) -> PathBuf {
        ctx.root.join("upstream").join(self.id)
    }
    fn name(&self, ctx: &Context) -> String {
        if matches!(self.id, "rust" | "zapret-mac-discord-youtube") {
            self.label.to_owned()
        } else {
            tr(ctx, self.label)
        }
    }
    fn updatable(&self, ctx: &Context) -> bool {
        let dir = self.dir(ctx);
        self.kind == "tag"
            && !ctx.root.join("upstream").is_symlink()
            && !dir.is_symlink()
            && dir.join(".git").exists()
    }
    fn current(&self, ctx: &Context) -> String {
        match self.kind {
            "pin" => self.pinned.into(),
            "rust" => option_env!("CHIMERA_RUSTC_VERSION")
                .and_then(|v| v.split_whitespace().nth(1))
                .unwrap_or("—")
                .into(),
            "service" => tr(ctx, "online_service"),
            _ => {
                if self.updatable(ctx)
                    && let Ok(v) = git(Some(&self.dir(ctx)), &["describe", "--tags", "--always"], 5)
                    && !v.is_empty()
                {
                    return v;
                }
                let stored =
                    read_json(&ctx.root.join("versions.json"), Value::Null).unwrap_or_default();
                if let Some(v) = stored[format!("upstream/{}", self.id)].as_str() {
                    return v.into();
                }
                // Older packages indexed submodules by translated display name.
                for lang in ["ru", "en"] {
                    let mut localized = ctx.clone();
                    localized.lang = lang.into();
                    if let Some(v) = stored[self.name(&localized)].as_str() {
                        return v.into();
                    }
                }
                "—".into()
            }
        }
    }

    fn base(&self, ctx: &Context) -> Value {
        json!({"id":self.id,"name":self.name(ctx),"kind":self.kind,"repo":self.repo,"updatable":self.updatable(ctx)})
    }

    fn checked(&self, ctx: &Context, current: &str, latest: Option<&str>) -> Value {
        let mut row = self.base(ctx);
        row["current"] = current.into();
        row["latest"] = json!(latest);
        row["update"] = (current != "—" && latest.is_some_and(|v| key(current) < key(v))).into();
        row["error"] = if latest.is_none() {
            tr(ctx, "could_not_check_no_network").into()
        } else {
            Value::Null
        };
        row
    }

    fn check(&self, ctx: &Context) -> Value {
        if self.kind == "service" {
            if let Ok(status) = get_json("https://cheburcheck.ru/api/v1/status") {
                let version = status["version"].as_str().unwrap_or("live");
                let mut row = self.checked(ctx, version, Some(version));
                row["note"] = tr(ctx, "registry_updated")
                    .replace("{p0}", status["last_update"].as_str().unwrap_or("—"))
                    .into();
                return row;
            }
            let mut row = self.checked(ctx, "—", None);
            row["error"] = tr(ctx, "service_unavailable").into();
            return row;
        }
        let latest = if self.kind == "rust" {
            get_json("https://api.github.com/repos/rust-lang/rust/releases/latest")
                .ok()
                .and_then(|r| {
                    r["tag_name"]
                        .as_str()
                        .filter(|v| valid_tag(v))
                        .map(str::to_owned)
                })
        } else {
            self.latest().ok()
        };
        self.checked(ctx, &self.current(ctx), latest.as_deref())
    }

    fn latest(&self) -> Result<String> {
        if let Ok(refs) = git(None, &["ls-remote", "--tags", "--refs", self.repo], 15) {
            return latest_tag(&refs)
                .map(str::to_owned)
                .context("No release tags");
        }
        // End-user Windows packages need not bundle the Git client.
        let repo = self
            .repo
            .strip_prefix("https://github.com/")
            .context("Unsupported source")?;
        let tags = get_json(&format!(
            "https://api.github.com/repos/{repo}/tags?per_page=100"
        ))?;
        best_tag(
            tags.as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| row["name"].as_str()),
        )
        .map(str::to_owned)
        .context("No release tags")
    }

    fn update(&self, ctx: &Context) -> Result<Value> {
        ensure!(
            self.updatable(ctx),
            "{}",
            ctx.tr("err.upstream.cannot_be_updated_from_the_application_no_git_wo")
                .replace("{p0}", &self.name(ctx))
        );
        let dir = self.dir(ctx);
        let _lock = super::lock(ctx, self.id, &ctx.data)?;
        let before = self.current(ctx);
        let latest = self
            .latest()
            .map_err(|_| anyhow::anyhow!(ctx.tr("err.upstream.could_not_fetch_tags_no_network")))?;
        if before != "—" && key(&before) >= key(&latest) {
            let mut row = self.checked(ctx, &before, Some(&latest));
            row["changed"] = false.into();
            row["note"] = tr(ctx, "already_up_to_date").into();
            return Ok(row);
        }
        // Never discard local edits or replace an existing tag. Fetch only the
        // selected tag from the official repository, not a local remote override.
        ensure!(
            git(Some(&dir), &["status", "--porcelain"], 10)?.is_empty(),
            "{}",
            if ctx.lang == "ru" {
                "Есть локальные изменения, обновление отменено."
            } else {
                "Local changes found. Update cancelled."
            }
        );
        let previous = git(Some(&dir), &["rev-parse", "HEAD"], 5)?;
        let reference = format!("refs/tags/{latest}");
        git(
            Some(&dir),
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                self.repo,
                &format!("{reference}:{reference}"),
            ],
            300,
        )?;
        git(Some(&dir), &["checkout", "--detach", &reference], 120)?;
        let mut note = format!("{before} → {latest}");
        if self.id == "zapret-discord-youtube" {
            let count = match flowseal::regenerate(&dir, &ctx.root.join("strategies")) {
                Ok(count) => count,
                Err(err) => {
                    git(Some(&dir), &["checkout", "--detach", &previous], 120)
                        .with_context(|| format!("Could not restore {previous} after: {err}"))?;
                    return Err(err);
                }
            };
            note.push_str(". ");
            note.push_str(&tr(ctx, "strategies_regenerated"));
            note.push_str(&tr(ctx, "resources_updated").replace("{p0}", &count.to_string()));
        }
        let mut row = self.checked(ctx, &latest, Some(&latest));
        row["changed"] = true.into();
        row["note"] = note.into();
        Ok(row)
    }
}

fn get_json(url: &str) -> Result<Value> {
    let response = client()?
        .get(url)
        .timeout(Duration::from_secs(8))
        .send()?
        .error_for_status()?;
    Ok(serde_json::from_reader(response.take(4 << 20))?)
}

fn git(cwd: Option<&Path>, args: &[&str], seconds: u64) -> Result<String> {
    let mut cmd = Command::new("git");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    // A temporary file avoids blocking when stdout exceeds the pipe buffer.
    let mut stdout = tempfile::tempfile()?;
    let mut child = cmd
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    let start = Instant::now();
    loop {
        if let Some(exit) = child.try_wait()? {
            ensure!(exit.success(), "git {}: {exit}", args[0]);
            stdout.rewind()?;
            let mut text = String::new();
            stdout.take(8 << 20).read_to_string(&mut text)?;
            return Ok(text.trim().to_owned());
        }
        if start.elapsed() > Duration::from_secs(seconds) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("git {}: timeout", args[0]);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn key(version: &str) -> Vec<(Option<u64>, String)> {
    static PARTS: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new("[0-9]+|[A-Za-z]+").unwrap());
    PARTS
        .find_iter(version.trim_start_matches(['v', 'V']))
        .map(|m| {
            let p = m.as_str();
            match p.parse() {
                Ok(n) => (Some(n), String::new()),
                Err(_) => (None, p.to_ascii_lowercase()),
            }
        })
        .collect()
}

fn latest_tag(refs: &str) -> Option<&str> {
    best_tag(
        refs.lines()
            .filter_map(|line| line.split_once("refs/tags/").map(|(_, v)| v.trim())),
    )
}

fn best_tag<'a>(tags: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    tags.filter(|t| {
        valid_tag(t)
            && !t.contains('-')
            && t.trim_start_matches(['v', 'V'])
                .starts_with(|c: char| c.is_ascii_digit())
    })
    .max_by_key(|v| key(v))
}

fn source(ctx: &Context, name: &str) -> Result<&'static Source> {
    SOURCES
        .iter()
        .find(|s| s.id.eq_ignore_ascii_case(name) || s.name(ctx) == name)
        .with_context(|| ctx.tr("err.upstream.unknown_source").replace("{p0}", name))
}

pub(super) fn run(ctx: &Context, rest: &[&str]) -> Result<Value> {
    match rest {
        ["versions"] => Ok(Value::Array(
            SOURCES
                .iter()
                .map(|s| {
                    let mut row = s.base(ctx);
                    row["version"] = s.current(ctx).into();
                    row
                })
                .collect(),
        )),
        ["check"] => std::thread::scope(|scope| {
            let tasks = SOURCES
                .iter()
                .map(|s| scope.spawn(move || s.check(ctx)))
                .collect::<Vec<_>>();
            tasks
                .into_iter()
                .map(|task| {
                    task.join()
                        .map_err(|_| anyhow::anyhow!("Source check failed"))
                })
                .collect::<Result<Vec<_>>>()
                .map(Value::Array)
        }),
        ["check", name] => Ok(source(ctx, name)?.check(ctx)),
        ["update", name] => source(ctx, name)?.update(ctx),
        _ => bail!("chimera sources <versions|check|update>"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_tags_use_natural_order() {
        assert_eq!(key("v1.9.9C"), key("1.9.9c"));
        assert!(key("1.9.9") < key("1.9.9c"));
        assert!(key("1.9.9b") < key("1.9.9c"));
        assert_eq!(
            latest_tag("x refs/tags/v1.9.9c\nx refs/tags/v1.9.10\nx refs/tags/v2.0.0-beta.1"),
            Some("v1.9.10")
        );
        assert_eq!(
            latest_tag("x refs/tags/v1.0-beta.1\nx refs/tags/../../escape"),
            None
        );
    }

    #[test]
    fn packed_versions_by_path_or_old_translation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut ctx = Context::new(dir.path().into());
        let name = source(&ctx, "zapret2")?.name(&ctx);
        crate::write_json(
            &ctx.root.join("versions.json"),
            &json!({name:"v1.2.3","upstream/tg-ws-proxy":"v1.0.0"}),
        )?;
        ctx.lang = "en".into();
        let data = run(&ctx, &["versions"])?;
        assert_eq!(data[2]["version"], "v1.2.3");
        assert_eq!(data[3]["version"], "v1.0.0");
        assert_eq!(data[2]["updatable"], false);
        assert!(run(&ctx, &["update", "zapret2"]).is_err());
        assert!(run(&ctx, &["check", "unknown"]).is_err());
        Ok(())
    }
}
