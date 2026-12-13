//! Build a validated restore plan and its inverse *before* any change. Never
//! display the values of individual fields in a preview or comparison.
use super::{
    backup::{self, BAD, Snapshot, capture_state},
    state::{self, SECTIONS},
};
use crate::{Context, atomic_write, lists, write_json};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

fn title(ctx: &Context, sid: &str) -> String {
    match sid {
        "config" => ctx.tr("msg.backup.config_title"),
        "filters" => ctx.tr("msg.backup.filters_title"),
        _ => ctx.tr(&format!("msg.share.section.{sid}")),
    }
}

fn label(ctx: &Context, key: &str) -> String {
    let title = match key {
        "theme" | "lang" => key,
        "ipset" => "ipset_mode",
        "content" => "ipset_content",
        "loaded" => "ipset_loaded",
        _ => return key.into(),
    };
    ctx.tr(&format!("msg.backup.field.{title}"))
}

fn list_changes(ctx: &Context, a: &Snapshot, b: &Snapshot, preview: bool) -> Vec<String> {
    let fold = |s: &Snapshot| {
        s.lists
            .iter()
            .map(|(k, text)| {
                (
                    k.to_ascii_lowercase(),
                    (k.clone(), text.as_ref().map(|v| v.replace("\r\n", "\n"))),
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    let (left, right) = (fold(a), fold(b));
    let mut changes = vec![];
    if !preview && a.complete != b.complete {
        changes.push(ctx.tr("msg.backup.compare.list_scope"));
    }
    for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
        let name = &right.get(key).or_else(|| left.get(key)).unwrap().0;
        let old = left.get(key).and_then(|v| v.1.as_ref());
        let new = right.get(key).and_then(|v| v.1.as_ref());
        let unknown_left = !a.complete && !left.contains_key(key);
        let unknown_right = !b.complete && !right.contains_key(key);
        let msg = if !preview && (unknown_left || unknown_right) {
            let side = ctx.tr(if unknown_left {
                "msg.backup.compare.first"
            } else {
                "msg.backup.compare.second"
            });
            ctx.tr("msg.backup.compare.list_unknown")
                .replace("{side}", &side)
        } else if old == new {
            continue;
        } else if preview {
            ctx.tr(if new.is_none() {
                "msg.backup.list_delete"
            } else {
                "msg.backup.list_replace"
            })
        } else {
            ctx.tr(if old.is_none() {
                "msg.backup.compare.list_added"
            } else if new.is_none() {
                "msg.backup.compare.list_removed"
            } else {
                "msg.backup.compare.list_changed"
            })
        };
        changes.push(msg.replace("{name}", name));
    }
    changes
}

fn providers(v: &Value) -> BTreeMap<&str, &Value> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["id"].as_str()?, p)))
        .collect()
}

fn diff(ctx: &Context, a: &Snapshot, b: &Snapshot, preview: bool) -> Value {
    let mut sections = vec![];
    let mut sensitive = false;
    let mut warnings = vec![];
    if a.legacy || b.legacy {
        warnings.push(ctx.tr("msg.backup.legacy_warning"));
    }
    if a.obsolete || b.obsolete {
        warnings.push(ctx.tr("msg.backup.obsolete_warning"));
    }
    for sid in SECTIONS {
        if preview && !b.sections().contains(&sid) {
            continue;
        }
        let mut changes = vec![];
        if sid == "lists" {
            changes = list_changes(ctx, a, b, preview);
        } else {
            match (a.states.get(sid), b.states.get(sid)) {
                (None, None) => continue,
                (None, _) | (_, None) => {
                    let side = ctx.tr(if a.states.contains_key(sid) {
                        "msg.backup.compare.second"
                    } else {
                        "msg.backup.compare.first"
                    });
                    changes.push(
                        ctx.tr("msg.backup.compare.section_unknown")
                            .replace("{side}", &side),
                    );
                }
                (Some(old), Some(new)) if sid == "dns" => {
                    let (left, right) = (providers(old), providers(new));
                    if preview {
                        if left != right {
                            changes.push(ctx.trn("msg.backup.providers_replace", right.len()));
                        }
                    } else {
                        for &id in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
                            if left.get(id) == right.get(id) {
                                continue;
                            }
                            let key = if !left.contains_key(id) {
                                "added"
                            } else if !right.contains_key(id) {
                                "removed"
                            } else {
                                "changed"
                            };
                            changes.push(
                                ctx.tr(&format!("msg.backup.compare.provider_{key}"))
                                    .replace("{id}", id),
                            );
                        }
                    }
                }
                (Some(old), Some(new)) => {
                    let fields = old
                        .as_object()
                        .unwrap()
                        .keys()
                        .chain(new.as_object().unwrap().keys())
                        .collect::<BTreeSet<_>>();
                    for field in fields {
                        if old.get(field) == new.get(field) {
                            continue;
                        }
                        let secret = matches!(
                            field.as_str(),
                            "secret" | "host" | "link" | "servers" | "subscription"
                        );
                        sensitive |= secret;
                        let prefix = if preview {
                            "msg.backup"
                        } else {
                            "msg.backup.compare"
                        };
                        let key = if secret {
                            "secret_change"
                        } else {
                            "setting_change"
                        };
                        changes.push(
                            ctx.tr(&format!("{prefix}.{key}"))
                                .replace("{field}", &label(ctx, field)),
                        );
                    }
                    if preview
                        && sid == "config"
                        && ["ui_port", "ui_backend", "interface"]
                            .iter()
                            .any(|&field| old[field] != new[field])
                    {
                        warnings.push(ctx.tr("msg.backup.restart_warning"));
                    }
                }
            }
        }
        if preview || !changes.is_empty() {
            sections.push(json!({"id":sid,"title":title(ctx,sid),"changes":changes}));
        }
    }
    let mut result = json!({"ok":true,"error":null,"errors":[],"sections":sections,"warnings":warnings,"secrets_changed":sensitive});
    if preview {
        result["id"] = json!(b.id);
    } else {
        result["left_id"] = json!(a.id);
        result["right_id"] = json!(b.id);
        result["identical"] = json!(sections.is_empty());
    }
    result
}

fn invalid(ctx: &Context) -> Value {
    let message = ctx.tr(BAD).replace("{name}", "manifest.json");
    json!({"ok":false,"error":message,"errors":[message],"sections":[],"warnings":[],"secrets_changed":false})
}

pub(super) fn compare(ctx: &Context, left: &str, right: &str) -> Value {
    match (backup::load(ctx, left), backup::load(ctx, right)) {
        (Ok(a), Ok(b)) => diff(ctx, &a, &b, false),
        _ => {
            let mut out = invalid(ctx);
            out["left_id"] = json!(backup::valid_id(left).then_some(left));
            out["right_id"] = json!(backup::valid_id(right).then_some(right));
            out["identical"] = json!(false);
            out
        }
    }
}

fn available_after(ctx: &Context, target: &mut Snapshot) -> Result<BTreeSet<String>> {
    let mut names = lists::available_lists(ctx)?
        .into_iter()
        .map(|s| s.to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    if target.complete {
        let saved = target
            .lists
            .keys()
            .map(|s| s.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        for name in lists::available_lists(ctx)? {
            if !saved.contains(&name.to_ascii_lowercase()) {
                target.lists.insert(name, None);
            }
        }
    }
    for (name, text) in &target.lists {
        if text.is_some() {
            names.insert(name.to_ascii_lowercase());
        } else {
            names.remove(&name.to_ascii_lowercase());
        }
    }
    Ok(names)
}

fn valid_refs(values: &Value, available: &BTreeSet<String>) -> bool {
    values.as_array().is_some_and(|items| {
        items.iter().all(|v| {
            v.as_str()
                .is_some_and(|s| available.contains(&s.to_ascii_lowercase()))
        })
    })
}

fn validate_hosts(
    ctx: &Context,
    target: &mut Snapshot,
    names: &BTreeSet<String>,
    removed: &BTreeSet<String>,
) -> Result<()> {
    let dns = target.states.get("dns");
    if dns.is_none() && removed.is_empty() && !target.states.contains_key("hosts") {
        return Ok(());
    }
    let static_ids = crate::hosts::sources::providers(ctx)?
        .into_iter()
        .filter_map(|s| s["id"].as_str().map(str::to_owned))
        .collect::<BTreeSet<_>>();
    let mut known = crate::providers::load_all(ctx)?
        .into_iter()
        .filter(|p| dns.is_none() || p["builtin"] == true)
        .filter_map(|s| s["id"].as_str().map(str::to_owned))
        .collect::<BTreeSet<_>>();
    if let Some(users) = dns {
        for id in providers(users).keys() {
            ensure!(
                !static_ids.contains(*id) && known.insert(id.to_string()),
                "{BAD}"
            );
        }
    }
    if !target.states.contains_key("hosts") {
        let mut hosts = capture_state(ctx, "hosts")?;
        let original = hosts.clone();
        hosts["assignments"]
            .as_object_mut()
            .unwrap()
            .retain(|id, value| {
                if *value == true {
                    return static_ids.contains(id);
                }
                if !known.contains(id) {
                    return false;
                }
                let selected = value.as_array_mut().unwrap();
                selected
                    .retain(|v| !removed.contains(&v.as_str().unwrap_or("").to_ascii_lowercase()));
                !selected.is_empty()
            });
        if dns.is_some() || hosts != original {
            target.states.insert("hosts".into(), hosts);
        }
    }
    if let Some(hosts) = target.states.get("hosts") {
        for (id, values) in hosts["assignments"].as_object().unwrap() {
            ensure!(
                if *values == true {
                    static_ids.contains(id)
                } else {
                    known.contains(id) && valid_refs(values, names)
                },
                "{BAD}"
            );
        }
    }
    Ok(())
}

pub(super) fn validate(ctx: &Context, target: &mut Snapshot) -> Result<()> {
    let names = available_after(ctx, target)?;
    let removed = target
        .lists
        .iter()
        .filter(|(_, v)| v.is_none())
        .map(|(s, _)| s.to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    for sid in ["proxy", "winws"] {
        if !removed.is_empty() && !target.states.contains_key(sid) {
            let mut current = capture_state(ctx, sid)?;
            let original = current.clone();
            for key in ["lists", "direct_lists"] {
                if let Some(items) = current.get_mut(key).and_then(Value::as_array_mut) {
                    items.retain(|v| {
                        !removed.contains(&v.as_str().unwrap_or("").to_ascii_lowercase())
                    });
                }
            }
            if original != current {
                target.states.insert(sid.into(), current);
            }
        }
        if let Some(state) = target.states.get(sid) {
            ensure!(valid_refs(&state["lists"], &names), "{BAD}");
            if let Some(id) = state["last_strategy"].as_str() {
                ensure!(crate::winws::strategy_exists(ctx, id)?, "{BAD}");
            }
        }
    }
    validate_hosts(ctx, target, &names, &removed)?;
    Ok(())
}

struct Plan {
    target: Snapshot,
    before: Snapshot,
    admin: bool,
    running: Vec<String>,
}

fn game_changed(a: &Snapshot, b: &Snapshot) -> bool {
    match (a.states.get("config"), b.states.get("config")) {
        (Some(old), Some(new)) => ["game_filter", "game_filter_tcp", "game_filter_udp"]
            .iter()
            .any(|&f| old[f] != new[f]),
        _ => false,
    }
}

fn prepare(ctx: &Context, id: &str) -> Result<Plan> {
    let mut target = backup::load(ctx, id)?;
    validate(ctx, &mut target)?;
    let fields = target.sections();
    let names = target.lists.keys().map(String::as_str).collect::<Vec<_>>();
    let before = backup::capture(ctx, &fields, &names)?;
    let mut admin = target
        .states
        .get("hosts")
        .is_some_and(|s| Some(s) != before.states.get("hosts"));
    admin |= target.states.get("hosts").is_some_and(|s| {
        s["enabled"] == true && s["assignments"].as_object().is_some_and(|a| !a.is_empty())
    }) && target.states.get("dns") != before.states.get("dns");
    let mut running = vec![];
    for (sid, group) in [("winws", "winws"), ("proxy", "proxy"), ("telegram", "tg")] {
        let relevant = target.states.contains_key(sid)
            || (sid == "winws"
                && (target.states.contains_key("filters") || game_changed(&target, &before)))
            || (sid != "telegram" && !names.is_empty());
        if !relevant {
            continue;
        }
        let live = if group == "winws" {
            crate::winws::capture(ctx)?
        } else {
            ctx.run(&[group.into(), "state".into()])?
        };
        ensure!(live["external"] != true, "{BAD}");
        if live["running"] == true {
            running.push(group.to_owned());
            admin |= sid == "winws"
                || (sid == "proxy"
                    && (live["mode"] != "pac"
                        || target.states.get(sid).is_some_and(|s| s["mode"] != "pac")));
        }
    }
    if !names.is_empty() {
        let hosts = capture_state(ctx, "hosts")?;
        admin |= hosts["enabled"] == true
            && hosts["assignments"].as_object().unwrap().values().any(|v| {
                v.as_array().is_some_and(|items| {
                    items.iter().any(|v| {
                        names
                            .iter()
                            .any(|n| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(n)))
                    })
                })
            });
    }
    Ok(Plan {
        target,
        before,
        admin,
        running,
    })
}

pub(super) fn preview(ctx: &Context, id: &str) -> Value {
    match prepare(ctx, id) {
        Ok(plan) => {
            let mut out = diff(ctx, &plan.before, &plan.target, true);
            out["requires_admin"] = json!(plan.admin);
            out
        }
        Err(_) => {
            let mut out = invalid(ctx);
            out["id"] = json!(backup::valid_id(id).then_some(id));
            out["requires_admin"] = json!(false);
            out
        }
    }
}

fn put(path: &Path, text: Option<&str>) -> Result<()> {
    ensure!(!backup::link(path), "{BAD}");
    if let Some(content) = text {
        atomic_write(path, content.as_bytes())?;
    } else if path.try_exists()? {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn apply(
    ctx: &Context,
    target: &Snapshot,
    previous: &Snapshot,
    running: &[String],
    rollback: bool,
) -> Result<()> {
    let states = &target.states;
    let changed =
        |sid: &str| states.contains_key(sid) && states.get(sid) != previous.states.get(sid);
    let mut edited = vec![];
    for (name, text) in &target.lists {
        let old = previous.lists.keys().find(|n| n.eq_ignore_ascii_case(name));
        if old.is_some_and(|n| n == name && previous.lists[n] == *text) {
            continue;
        }
        if let Some(old) = old.filter(|n| *n != name) {
            put(&lists::path(ctx, old)?, None)?;
            lists::mark_written(ctx, old, None);
        }
        put(&lists::path(ctx, name)?, text.as_deref())?;
        lists::mark_written(ctx, name, text.as_deref().map(str::as_bytes));
        edited.push(name.clone());
    }
    if changed("dns") {
        write_json(&ctx.data.join(state::filename("dns")?), &states["dns"])?;
    }
    if changed("filters") {
        let dir = state::filter_dir(ctx);
        for (field, file) in state::FILTERS {
            put(&dir.join(file), states["filters"][field].as_str())?;
        }
    }
    if changed("config") {
        let _guard = super::lock(ctx)?;
        let mut cfg = super::load(ctx)?;
        cfg.as_object_mut()
            .unwrap()
            .retain(|key, _| !super::EXTRA.contains(&key.as_str()) && key != "frontend");
        cfg.as_object_mut()
            .unwrap()
            .extend(states["config"].as_object().unwrap().clone());
        write_json(&ctx.root.join("config.json"), &cfg)?;
    }
    if changed("proxy") {
        crate::proxy::restore(ctx, &states["proxy"])?;
    }
    if changed("telegram") {
        crate::tg::restore(ctx, &states["telegram"])?;
    }
    if changed("winws") {
        crate::winws::restore_config(ctx, &states["winws"])?;
    }
    if (changed("filters") || game_changed(target, previous))
        && running.iter().any(|g| g == "winws")
    {
        crate::winws::restart_if_running(ctx)?;
    }
    if changed("hosts")
        || (changed("dns")
            && states
                .get("hosts")
                .is_some_and(|s| s["assignments"].as_object().is_some_and(|a| !a.is_empty())))
    {
        crate::hosts::restore_config(ctx, &states["hosts"])?;
    }
    if !edited.is_empty() {
        ensure!(lists::apply_changes(ctx, &edited)? == json!([]), "{BAD}");
    }
    if rollback {
        for group in running {
            if ctx.run(&[group.clone(), "state".into()])?["running"] != true {
                ctx.run(&[group.clone(), "start".into()])?;
            }
        }
    }
    Ok(())
}

pub(super) fn restore(ctx: &Context, id: &str, confirmed: bool) -> Value {
    let mut out = json!({"id":backup::valid_id(id).then_some(id),"restored":[],"backup":null,"errors":[],"rolled_back":false,"rollback_errors":[]});
    let refusal = |key: &str| {
        let mut v = out.clone();
        v["errors"] = json!([ctx.tr(key)]);
        v
    };
    if !confirmed {
        return refusal("msg.backup.confirm_required");
    }
    if crate::trial::guard(ctx, &["config".into(), "restore".into()]).is_err() {
        return refusal("err.trial.busy");
    }
    let Ok(plan) = prepare(ctx, id) else {
        return refusal("msg.backup.prepare_failed");
    };
    if plan.admin && !crate::is_admin() {
        return refusal("msg.backup.admin_required");
    }
    let Ok(saved) = backup::publish(ctx, &plan.before, "restore") else {
        return refusal("msg.backup.prepare_failed");
    };
    out["backup"] = json!(saved.id);
    let _ = backup::prune(ctx);
    backup::suspend_auto(|| {
        if apply(ctx, &plan.target, &plan.before, &plan.running, false).is_ok() {
            out["restored"] = json!(plan.target.sections());
        } else {
            out["errors"] = json!([ctx.tr("msg.backup.apply_failed")]);
            if apply(ctx, &plan.before, &plan.target, &plan.running, true).is_ok() {
                out["rolled_back"] = json!(true);
            } else {
                out["rollback_errors"] = json!([ctx.tr("msg.backup.rollback_failed")]);
            }
        }
    });
    out
}
