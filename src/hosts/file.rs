//! Write only Chimera's marked block. Keep file ownership, ACLs, line endings and
//! third-party bytes intact, even if the rest of the file is not UTF-8.
use super::{Context, Result, Value, bail, ensure};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::ops::Range;
use std::path::PathBuf;

pub(super) const BEGIN: &str = "# >>> chimera-hosts >>>";
pub(super) const END: &str = "# <<< chimera-hosts <<<";

pub fn hosts_path() -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join(r"System32\drivers\etc\hosts")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/etc/hosts")
    }
}

fn path(_ctx: &Context) -> PathBuf {
    #[cfg(test)]
    {
        _ctx.root.join("test-hosts")
    }
    #[cfg(not(test))]
    {
        hosts_path()
    }
}

pub(super) fn read(ctx: &Context) -> Result<Vec<u8>> {
    match fs::read(path(ctx)) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        result => Ok(result?),
    }
}

fn section(text: &[u8]) -> Result<Option<Range<usize>>> {
    let (mut offset, mut begin, mut found) = (0, None, None);
    for line in text.split_inclusive(|c| *c == b'\n') {
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        match body.strip_suffix(b"\r").unwrap_or(body) {
            b if b == BEGIN.as_bytes() => {
                ensure!(
                    begin.is_none() && found.is_none(),
                    "Duplicate Chimera block in hosts"
                );
                begin = Some(offset);
            }
            b if b == END.as_bytes() => {
                let Some(start) = begin.take() else {
                    bail!("Orphan Chimera end marker in hosts")
                };
                found = Some(start..offset + line.len());
            }
            _ => (),
        }
        offset += line.len();
    }
    ensure!(begin.is_none(), "Missing Chimera end marker in hosts");
    Ok(found)
}

pub(super) fn block(text: &[u8]) -> Result<Option<&str>> {
    Ok(section(text)?
        .map(|range| std::str::from_utf8(&text[range]))
        .transpose()?)
}

pub(super) fn newline(text: &[u8]) -> &'static str {
    if text.windows(2).any(|s| s == b"\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn replace(text: &[u8], block: Option<&str>) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() + block.map_or(0, str::len));
    if let Some(range) = section(text)? {
        let mut head = &text[..range.start];
        if block.is_none() {
            if head.ends_with(b"\r\n\r\n") {
                head = &head[..head.len() - 2];
            } else if head.ends_with(b"\n\n") {
                head = &head[..head.len() - 1];
            }
        }
        out.extend_from_slice(head);
        out.extend_from_slice(block.unwrap_or_default().as_bytes());
        if range.end < text.len() && block.is_some_and(|s| !s.ends_with('\n')) {
            out.extend_from_slice(newline(text).as_bytes());
        }
        out.extend_from_slice(&text[range.end..]);
    } else {
        out.extend_from_slice(text);
        if let Some(block) = block {
            let nl = newline(text).as_bytes();
            if !text.is_empty() {
                if !text.ends_with(b"\n") {
                    out.extend_from_slice(nl)
                }
                out.extend_from_slice(nl);
            }
            out.extend_from_slice(block.as_bytes());
        }
    }
    Ok(out)
}

pub(super) fn validate(block: &str) -> Result<()> {
    ensure!(
        section(block.as_bytes())? == Some(0..block.len()),
        "Invalid hosts snapshot boundaries"
    );
    for line in block.lines() {
        ensure!(
            !line.chars().any(|c| c.is_control() && c != '\t'),
            "Invalid control character in hosts"
        );
        if !line.starts_with('#') {
            let mut fields = line.split_whitespace();
            ensure!(
                fields
                    .next()
                    .is_some_and(|s| s.parse::<std::net::IpAddr>().is_ok())
                    && fields.next().is_some_and(super::valid_host)
                    && fields.next().is_none(),
                "Invalid hosts record"
            );
        }
    }
    Ok(())
}

fn open(ctx: &Context) -> Result<File> {
    let file = path(ctx);
    ensure!(!file.is_symlink(), "Refusing to overwrite a symbolic link");
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    for attempt in 1..=12 {
        match options.open(&file) {
            Ok(f) => {
                ensure!(f.metadata()?.is_file(), "Hosts is not a regular file");
                return Ok(f);
            }
            Err(err)
                if cfg!(windows)
                    && (err.kind() == io::ErrorKind::PermissionDenied
                        || err.raw_os_error() == Some(32)) =>
            {
                if attempt == 12 {
                    bail!(ctx.tr("err.hosts.manager.busy"))
                }
                std::thread::sleep(std::time::Duration::from_millis(attempt * 50));
            }
            Err(err) => return Err(err.into()),
        }
    }
    unreachable!()
}

fn overwrite(file: &mut File, body: &[u8]) -> io::Result<()> {
    file.rewind()?;
    file.write_all(body)?;
    file.set_len(body.len() as u64)?;
    file.sync_all()
}

pub(super) fn commit(ctx: &Context, old: &[u8], block: Option<&str>, state: &Value) -> Result<()> {
    let new = replace(old, block)?;
    let save = || crate::write_json(&ctx.data.join("hosts.json"), state);
    if new == old {
        return save();
    }
    super::require_admin(ctx)?;
    let mut file = open(ctx)?;
    file.try_lock()?;
    let mut current = vec![];
    file.read_to_end(&mut current)?;
    ensure!(
        current == old,
        "The hosts file changed while applying settings"
    );
    if let Err(err) = overwrite(&mut file, &new)
        .map_err(anyhow::Error::from)
        .and_then(|_| save())
    {
        overwrite(&mut file, old)?;
        return Err(err);
    }
    drop(file);
    #[cfg(all(windows, not(test)))]
    {
        use std::os::windows::process::CommandExt;
        if let Some(root) = std::env::var_os("SystemRoot") {
            let _ = std::process::Command::new(PathBuf::from(root).join("System32/ipconfig.exe"))
                .arg("/flushdns")
                .creation_flags(0x08000000)
                .output();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_roundtrip_and_external_bytes() -> Result<()> {
        for original in [
            &b""[..],
            &b"# local \xff\r\n"[..],
            &b"127.0.0.1 localhost\n\n"[..],
        ] {
            let nl = newline(original);
            let section = format!("{BEGIN}{nl}# Foo{nl}1.2.3.4 example.com{nl}{END}{nl}");
            let with = replace(original, Some(&section))?;
            assert_eq!(block(&with)?, Some(section.as_str()));
            assert_eq!(replace(&with, Some(&section))?, with);
            assert_eq!(replace(&with, None)?, original);
        }
        Ok(())
    }
    #[test]
    fn invalid_markers_and_extra_lines() {
        assert!(replace(BEGIN.as_bytes(), None).is_err());
        assert!(validate(&format!("{BEGIN}\n# hi\r1.2.3.4 host\n{END}\n")).is_err());
        assert!(validate(&format!("{BEGIN}\n{END}\n1.2.3.4 host\n")).is_err());
        assert!(validate(&format!("{BEGIN}\n{BEGIN}\n{END}\n")).is_err());
    }
}
