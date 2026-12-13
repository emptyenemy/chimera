//! A failed consumer must not prevent the others from reloading their rules.
//! Keep assignment updates in each manager, including its rollback behavior.
use crate::{Context, hosts, proxy, read_json, winws};
use anyhow::Result;
use serde_json::{Value, json};

fn try_apply(errors: &mut Vec<Value>, module: &str, action: impl FnOnce() -> Result<()>) {
    if let Err(e) = action() {
        errors.push(json!({"module":module,"error":crate::diagnostics::mask(&e.to_string())}));
    }
}

fn selected(config: &Value, key: &str) -> Result<Vec<String>> {
    match config.get(key) {
        Some(names) => Ok(serde_json::from_value(names.clone())?),
        None => Ok(vec![]),
    }
}

fn intersects(names: &[String], selected: &[String]) -> bool {
    selected
        .iter()
        .any(|entry| names.iter().any(|name| name.eq_ignore_ascii_case(entry)))
}

fn assigned_to(assignments: &Value, names: &[String]) -> bool {
    assignments
        .as_object()
        .into_iter()
        .flat_map(|map| map.values())
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(Value::as_str)
        .any(|s| names.iter().any(|name| name.eq_ignore_ascii_case(s)))
}

pub(super) fn annotate(ctx: &Context, rows: &mut Value) -> Result<()> {
    let winws = selected(
        &read_json(&ctx.data.join("winws.json"), json!({}))?,
        "lists",
    )?;
    let proxy = selected(
        &read_json(&ctx.data.join("proxy.json"), json!({}))?,
        "lists",
    )?;
    let hosts = hosts::assignments(ctx)?;
    for item in rows.as_array_mut().into_iter().flatten() {
        let names = [item["name"].as_str().unwrap_or_default().to_owned()];
        item["winws"] = json!(intersects(&names, &winws));
        item["proxy"] = json!(intersects(&names, &proxy));
        item["hosts"] = json!(assigned_to(&hosts, &names));
    }
    Ok(())
}

fn resync_if_active(ctx: &Context) -> Result<()> {
    if hosts::state(ctx)?["applied"] == true {
        hosts::resync(ctx)?;
    }
    Ok(())
}

pub fn direct_changed(ctx: &Context) -> Vec<Value> {
    let mut errors = vec![];
    try_apply(&mut errors, "winws", || winws::refresh_direct(ctx));
    try_apply(&mut errors, "hosts", || resync_if_active(ctx));
    errors
}

pub(super) fn refresh(ctx: &Context, names: &[String]) -> Value {
    let mut errors = vec![];
    let mut modules = vec![];
    let mut direct = false;
    try_apply(&mut errors, "winws", || {
        let config = read_json(&ctx.data.join("winws.json"), json!({}))?;
        let lists = selected(&config, "lists")?;
        if intersects(names, &lists) {
            modules.push("winws");
            winws::set_lists(ctx, &lists)?;
        }
        Ok(())
    });
    try_apply(&mut errors, "proxy", || {
        let config = read_json(&ctx.data.join("proxy.json"), json!({}))?;
        direct = intersects(names, &selected(&config, "direct_lists")?);
        if direct || intersects(names, &selected(&config, "lists")?) {
            modules.push("proxy");
            proxy::reload_lists(ctx)?;
        }
        Ok(())
    });
    if direct {
        try_apply(&mut errors, "winws", || winws::refresh_direct(ctx));
    }
    try_apply(&mut errors, "hosts", || {
        let assignments = hosts::assignments(ctx)?;
        let assigned = assigned_to(&assignments, names);
        if assigned {
            modules.push("hosts");
        }
        if direct {
            resync_if_active(ctx)?;
        } else if assigned {
            hosts::resync(ctx)?;
        }
        Ok(())
    });
    json!({"applied":names,"modules":modules,"apply_errors":errors})
}

pub fn apply_changes(ctx: &Context, names: &[String]) -> Result<Value> {
    Ok(refresh(ctx, names)["apply_errors"].take())
}

fn replace(lists: &mut Vec<String>, old: &str, new: Option<&str>) -> bool {
    let mut changed = false;
    lists.retain_mut(|name| {
        if !name.eq_ignore_ascii_case(old) {
            return true;
        }
        changed = true;
        if let Some(new) = new {
            *name = new.to_owned();
            true
        } else {
            false
        }
    });
    changed
}

// Static hosts providers bind a boolean, while DNS providers bind an array.
fn patch_assignments(assignments: &mut Value, old: &str, new: Option<&str>) -> bool {
    let mut changed = false;
    if let Some(map) = assignments.as_object_mut() {
        map.retain(|_, binding| {
            let Some(lists) = binding.as_array_mut() else {
                return true;
            };
            lists.retain_mut(|entry| {
                if !entry.as_str().is_some_and(|s| s.eq_ignore_ascii_case(old)) {
                    return true;
                }
                changed = true;
                if let Some(name) = new {
                    *entry = Value::from(name);
                    true
                } else {
                    false
                }
            });
            !lists.is_empty()
        });
    }
    changed
}

pub(super) fn relink(ctx: &Context, old: &str, new: Option<&str>) -> Vec<Value> {
    let mut errors = vec![];
    let mut direct = false;
    try_apply(&mut errors, "proxy", || {
        let config = read_json(&ctx.data.join("proxy.json"), json!({}))?;
        let mut lists = selected(&config, "lists")?;
        let mut exclusions = selected(&config, "direct_lists")?;
        let selected = replace(&mut lists, old, new);
        let excluded = replace(&mut exclusions, old, new);
        if selected || excluded {
            proxy::set_selections(ctx, &lists, &exclusions)?;
            direct = excluded;
        }
        Ok(())
    });
    try_apply(&mut errors, "winws", || {
        let config = read_json(&ctx.data.join("winws.json"), json!({}))?;
        let mut lists = selected(&config, "lists")?;
        if replace(&mut lists, old, new) {
            winws::set_lists(ctx, &lists)?;
        }
        Ok(())
    });
    if direct {
        try_apply(&mut errors, "winws", || winws::refresh_direct(ctx));
    }
    try_apply(&mut errors, "hosts", || {
        let mut assignments = hosts::assignments(ctx)?;
        if patch_assignments(&mut assignments, old, new) {
            hosts::restore_config(ctx, &json!({"assignments": assignments}))?;
        } else if direct {
            resync_if_active(ctx)?;
        }
        Ok(())
    });
    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn updates_list_selections_and_preserves_static_assignments() {
        let mut selected = vec!["a".into(), "Test".into(), "b".into()];
        assert!(replace(&mut selected, "test", Some("x")));
        assert_eq!(selected, ["a", "x", "b"]);
        assert!(replace(&mut selected, "x", None));
        assert_eq!(selected, ["a", "b"]);
        let mut map = json!({"static":true,"one":["A","b"],"two":["a"]});
        assert!(patch_assignments(&mut map, "a", Some("x")));
        assert_eq!(map, json!({"static":true,"one":["x","b"],"two":["x"]}));
        assert!(patch_assignments(&mut map, "x", None));
        assert_eq!(map, json!({"static":true,"one":["b"]}));
    }
}
