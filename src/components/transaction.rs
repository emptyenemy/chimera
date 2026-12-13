//! Prepare a whole release on the destination volume before replacing anything.
//! Hold old files until the metadata is written so a failed rename can be undone.
use super::{
    META, Spec, WINDOWS,
    archive::{self, Files},
};
use crate::read_json;
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn install(root: &Path, s: Spec, tag: &str, mut files: Files) -> Result<()> {
    let old = read_json(&root.join(META), Value::Null).unwrap_or_default();
    let obsolete: Vec<_> = old["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|f| {
            archive::managed(s, f, WINDOWS) && !files.keys().any(|k| k.eq_ignore_ascii_case(f))
        })
        .map(str::to_owned)
        .collect();
    let metadata = json!({
        "version":tag,"source":if tag==s.pin{"pinned"}else{"upstream"},
        "files":files.keys().collect::<Vec<_>>(),"installed_at":jiff::Timestamp::now().as_second()
    });
    files.insert(META.into(), serde_json::to_vec_pretty(&metadata)?);
    replace(root, files, obsolete)
}

pub(super) fn plain_directory(path: &Path) -> Result<()> {
    ensure!(
        !path.is_symlink(),
        "Refusing symlink directory {}",
        path.display()
    );
    fs::create_dir_all(path)?;
    Ok(())
}

fn destination(root: &Path, rel: &str) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    let mut it = rel.split('/').peekable();
    while let Some(part) = it.next() {
        ensure!(archive::safe_name(part), "Invalid path: {rel}");
        path.push(part);
        if it.peek().is_some() {
            plain_directory(&path)?;
        }
    }
    ensure!(
        !path.is_symlink() && (!path.exists() || path.is_file()),
        "Invalid target: {rel}"
    );
    Ok(path)
}

pub(super) fn replace(root: &Path, files: Files, obsolete: Vec<String>) -> Result<()> {
    plain_directory(root)?;
    // A mapped Windows executable can stay locked after a successful update.
    // Retry removal of only our numbered backup files. Leave unrelated files alone.
    for entry in fs::read_dir(root)?.flatten() {
        let retired = entry
            .file_name()
            .to_string_lossy()
            .strip_prefix(".chimera-retired-")
            .is_some_and(|s| s.len() == 6 && s.bytes().all(|c| c.is_ascii_alphanumeric()));
        if !retired || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if let Ok(files) = fs::read_dir(entry.path()) {
            for file in files.flatten() {
                if file
                    .file_name()
                    .to_string_lossy()
                    .strip_prefix("old-")
                    .is_some_and(|n| n.parse::<usize>().is_ok())
                    && file.file_type().is_ok_and(|t| t.is_file())
                {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
        let _ = fs::remove_dir(entry.path());
    }
    let stage = tempfile::Builder::new()
        .prefix(".chimera-stage-")
        .tempdir_in(root)?;
    let mut plan = Vec::new();
    for (rel, bytes) in &files {
        let dest = destination(root, rel)?;
        let prepared = stage.path().join(format!("new-{}", plan.len()));
        fs::write(&prepared, bytes)?;
        #[cfg(unix)]
        if matches!(&**rel, "nfqws" | "nfqws2" | "sing-box" | "utunws") {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&prepared, fs::Permissions::from_mode(0o755))?;
        }
        plan.push((dest, Some(prepared)));
    }
    for rel in obsolete {
        let dest = destination(root, &rel)?;
        if dest.exists() {
            plan.push((dest, None));
        }
    }
    plan.sort_by_key(|(dest, _)| dest.ends_with(META));
    let paths = plan
        .iter()
        .map(|(dest, _)| dest.strip_prefix(root).unwrap())
        .collect::<Vec<_>>();
    fs::write(
        stage.path().join("paths.json"),
        serde_json::to_vec_pretty(&paths)?,
    )?;
    let mut changes = Vec::new();
    let apply = (|| -> Result<()> {
        for (index, (dest, prepared)) in plan.into_iter().enumerate() {
            let old = if dest.exists() {
                let backup = stage.path().join(format!("old-{index}"));
                fs::rename(&dest, &backup)
                    .with_context(|| format!("Cannot replace {}", dest.display()))?;
                Some(backup)
            } else {
                None
            };
            changes.push((dest.clone(), old));
            if let Some(new) = prepared {
                fs::rename(new, dest)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = apply {
        let mut incomplete = false;
        for (dest, old) in changes.into_iter().rev() {
            if dest.exists() && fs::remove_file(&dest).is_err() {
                incomplete = true;
            }
            if let Some(old) = old
                && fs::rename(old, dest).is_err()
            {
                incomplete = true;
            }
        }
        if incomplete {
            let rescued = stage.keep();
            return Err(e.context(format!("Restore incomplete. Backup: {}", rescued.display())));
        }
        return Err(e);
    }
    let _ = fs::remove_file(stage.path().join("paths.json"));
    let dir = stage.path().to_path_buf();
    if stage.close().is_err() {
        let retired = dir.with_file_name(
            dir.file_name()
                .unwrap()
                .to_string_lossy()
                .replace("stage", "retired"),
        );
        let _ = fs::rename(dir, retired);
    }
    Ok(())
}
