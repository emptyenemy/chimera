//! Translate the capture selectors bundled with Chimera. Rule text only ever
//! interpolates validated numeric ports and fixed expressions.
use super::validate_game_range;
use anyhow::{Context as _, Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions, Permissions};
use std::io::{Seek, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use tempfile::{NamedTempFile, TempDir};

const TABLE: &str = "chimera_managed";
const QUEUE: u16 = 201;
const GID: u32 = 0x7fff_ffff;

fn merged_ports(values: &[String]) -> Result<String> {
    let mut ranges = vec![];
    for pair in values.iter().flat_map(|v| v.split(',')) {
        let (lo, hi) = pair.split_once('-').unwrap_or((pair, pair));
        ranges.push((lo.parse::<u16>()?, hi.parse::<u16>()?));
    }
    ranges.sort_unstable();
    let mut merged = Vec::<(u16, u16)>::new();
    for (lo, hi) in ranges {
        if let Some((_, end)) = merged.last_mut()
            && lo <= end.saturating_add(1)
        {
            *end = hi.max(*end);
        } else {
            merged.push((lo, hi));
        }
    }
    Ok(merged
        .into_iter()
        .map(|(lo, hi)| {
            if lo == hi {
                lo.to_string()
            } else {
                format!("{lo}-{hi}")
            }
        })
        .collect::<Vec<_>>()
        .join(", "))
}

pub(super) fn prepare(args: Vec<String>) -> Result<(Vec<String>, String)> {
    let mut native = vec![format!("--qnum={QUEUE}")];
    let (mut tcp, mut udp) = (Vec::new(), Vec::new());
    let mut payloads = BTreeSet::new();
    for arg in args {
        let (flag, value) = arg.split_once('=').unwrap_or((&arg, ""));
        match flag {
            // The Linux TCP queue already includes empty TCP segments.
            "--wf-tcp-empty" if value == "1" => (),
            "--wf-tcp" | "--wf-tcp-out" => tcp.push(validate_game_range(value)?),
            "--wf-udp" | "--wf-udp-out" => udp.push(validate_game_range(value)?),
            "--wf-raw-part" => match value
                .strip_prefix('@')
                .unwrap_or(value)
                .rsplit('/')
                .next()
                .unwrap_or_default()
            {
                "windivert_part.discord_media.txt" => tcp.push("2053,2083,2087,2096,8443".into()),
                "windivert_part.stun.txt" => {
                    payloads.insert("@th,96,32 0x2112a442");
                }
                "windivert_part.wireguard.txt" => {
                    payloads.insert("@th,64,32 { 0x01000000, 0x02000000, 0x03000000 }");
                }
                "windivert_part.quic_initial_ietf.txt" => udp.push("443".into()),
                _ => bail!("Unsupported Linux capture filter"),
            },
            "--qnum"
            | "--fwmark"
            | "--dpi-desync-fwmark"
            | "--daemon"
            | "--pidfile"
            | "--uid"
            | "--user" => bail!("Unsupported managed Linux argument: {flag}"),
            _ if flag.starts_with("--wf-") => bail!("Unsupported Linux capture argument: {flag}"),
            _ => native.push(arg),
        }
    }
    ensure!(
        !tcp.is_empty() || !udp.is_empty() || !payloads.is_empty(),
        "Linux strategy requires a TCP or UDP capture filter"
    );
    let ports = [("tcp", merged_ports(&tcp)?), ("udp", merged_ports(&udp)?)];
    let mut rules = format!("create table inet {TABLE}\n");
    for (chain, hook, priority, field, direction) in [
        ("outbound", "postrouting", 101, "dport", "original"),
        ("inbound", "prerouting", -101, "sport", "reply"),
    ] {
        rules.push_str(&format!(
            "add chain inet {TABLE} {chain} {{ type filter hook {hook} priority {priority}; }}\n"
        ));
        let prefix = format!(
            "add rule inet {TABLE} {chain} meta mark & 0x40000000 == 0 ct direction {direction}"
        );
        let enqueue = format!("counter queue num {QUEUE} bypass");
        for (protocol, port) in &ports {
            if !port.is_empty() {
                rules.push_str(&format!(
                    "{prefix} {protocol} {field} {{ {port} }} {enqueue}\n"
                ));
            }
        }
        for payload in &payloads {
            rules.push_str(&format!("{prefix} meta l4proto udp {payload} {enqueue}\n"));
        }
    }
    Ok((native, rules))
}

fn nft(rules: &str) -> Result<()> {
    let mut input = tempfile::tempfile()?;
    input.write_all(rules.as_bytes())?;
    input.rewind()?;
    let nft = ["/usr/sbin/nft", "/usr/bin/nft", "/sbin/nft"]
        .iter()
        .find(|p| Path::new(p).is_file())
        .context("nftables is missing")?;
    let mut command = Command::new(nft);
    command.args(["-f", "-"]).stdin(input);
    let (status, detail) = super::process::output(&mut command, Duration::from_secs(10), 20)?;
    ensure!(status.success(), "nftables: {detail}");
    Ok(())
}

pub(super) fn activate(rules: &str) -> Result<()> {
    nft(rules)
}
pub(super) fn deactivate() -> Result<()> {
    nft(&format!("delete table inet {TABLE}\n"))
}

struct CopyFile {
    target: PathBuf,
    signature: Option<(u64, u64, SystemTime)>,
}

/// After dropping root nfqws cannot read private home folders. A private,
/// group-readable copy keeps the user's files and directories untouched.
pub(super) struct Inputs {
    dir: TempDir,
    copies: BTreeMap<PathBuf, CopyFile>,
    group: Option<u32>,
}

impl Inputs {
    pub(super) fn create(lists: &Path, args: &mut [String], engine_dir: &Path) -> Result<Self> {
        Self::new(lists, args, engine_dir, Path::new("/run"), Some(GID))
    }
    fn new(
        lists: &Path,
        args: &mut [String],
        engine_dir: &Path,
        tmp: &Path,
        group: Option<u32>,
    ) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("chimera-zapret-")
            .tempdir_in(tmp)?;
        if let Some(gid) = group {
            chown(dir.path(), None, Some(gid))?;
        }
        fs::set_permissions(dir.path(), Permissions::from_mode(0o750))?;
        let mut me = Self {
            dir,
            copies: BTreeMap::new(),
            group,
        };
        let lists = std::path::absolute(lists)?;
        let lua = std::path::absolute(engine_dir.join("lua"))?;
        for arg in args {
            let Some((key, value)) = arg.split_once('=') else {
                continue;
            };
            let lua_file = key == "--lua-init" && value.starts_with('@');
            if !lua_file
                && !matches!(
                    key,
                    "--hostlist" | "--hostlist-exclude" | "--ipset" | "--ipset-exclude"
                )
            {
                continue;
            }
            let src = engine_dir.join(if lua_file { &value[1..] } else { value });
            let source = std::path::absolute(src)?;
            let flowseal = engine_dir
                .parent()
                .and_then(Path::parent)
                .map(|root| root.join("assets/flowseal"));
            let parent = if lua_file {
                flowseal
                    .as_ref()
                    .filter(|p| source.parent() == Some(p.as_path()))
                    .unwrap_or(&lua)
            } else {
                &lists
            };
            ensure!(
                source.parent() == Some(parent) && !parent.symlink_metadata()?.is_symlink(),
                "Input outside managed strategy directories"
            );
            let index = me.copies.len();
            let copy = me.copies.entry(source).or_insert_with(|| CopyFile {
                target: me.dir.path().join(format!("input-{index}")),
                signature: None,
            });
            *arg = format!(
                "{key}{}{}",
                if lua_file { "=@" } else { "=" },
                copy.target.display()
            );
        }
        me.sync()?;
        Ok(me)
    }

    pub(super) fn sync(&mut self) -> Result<()> {
        for (source, copy) in &mut self.copies {
            let mut reader = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(source)
                .with_context(|| format!("Cannot open {}", source.display()))?;
            let metadata = reader.metadata()?;
            ensure!(metadata.is_file(), "Expected regular strategy input");
            let signature = (metadata.ino(), metadata.len(), metadata.modified()?);
            if copy.signature.as_ref() == Some(&signature) {
                continue;
            }
            let mut tmp = NamedTempFile::new_in(self.dir.path())?;
            std::io::copy(&mut reader, &mut tmp)?;
            if let Some(gid) = self.group {
                chown(tmp.path(), None, Some(gid))?;
            }
            tmp.as_file()
                .set_permissions(Permissions::from_mode(0o640))?;
            tmp.persist(&copy.target)?;
            copy.signature = Some(signature);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Context, hostlists};
    use super::*;
    #[test]
    fn arguments_and_rules_preserve_profiles() -> Result<()> {
        let (native, rules) = prepare(
            [
                "--wf-tcp-out=443,1024-65535,2053",
                "--wf-tcp=80",
                "--filter-tcp=443",
                "--wf-raw-part=@windivert_part.stun.txt",
            ]
            .map(String::from)
            .to_vec(),
        )?;
        assert_eq!(native, ["--qnum=201", "--filter-tcp=443"]);
        assert!(rules.contains("tcp dport { 80, 443, 1024-65535 }"));
        assert!(rules.contains("tcp sport { 80, 443, 1024-65535 }"));
        assert_eq!(rules.matches("counter queue num 201 bypass").count(), 4);
        for bad in [
            "--wf-tcp=123;foo",
            "--qnum=123",
            "--wf-raw-part=x",
            "--wf-tcp-in=1",
            "--user=joe",
            "--daemon",
        ] {
            assert!(prepare(vec!["--wf-tcp=80".into(), bad.into()]).is_err());
        }
        assert!(prepare(vec!["--filter-udp=53".into()]).is_err());
        Ok(())
    }

    #[test]
    fn private_inputs_sync_and_clean_up() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        let path = hostlists(&ctx).join("input.txt");
        fs::create_dir_all(hostlists(&ctx))?;
        fs::write(&path, "old")?;
        let mut args = [
            format!("--hostlist={}", path.display()),
            format!("--ipset-exclude={}", path.display()),
        ];
        let mut staged = Inputs::new(&hostlists(&ctx), &mut args, tmp.path(), tmp.path(), None)?;
        let p = Path::new(args[0].strip_prefix("--hostlist=").unwrap());
        assert_ne!(p, path);
        assert_eq!(args[1], format!("--ipset-exclude={}", p.display()));
        assert_eq!(fs::read_to_string(p)?, "old");
        assert_eq!(p.metadata()?.mode() & 0o777, 0o640);
        assert_eq!(p.parent().unwrap().metadata()?.mode() & 0o777, 0o750);
        crate::atomic_write(&path, b"changed")?;
        staged.sync()?;
        assert_eq!(fs::read_to_string(p)?, "changed");
        drop(staged);
        assert!(!p.exists());
        fs::remove_file(&path)?;
        std::os::unix::fs::symlink(tmp.path().join("elsewhere"), &path)?;
        let mut args = [format!("--hostlist={}", path.display())];
        assert!(Inputs::new(&hostlists(&ctx), &mut args, tmp.path(), tmp.path(), None).is_err());
        Ok(())
    }
}
