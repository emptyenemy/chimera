//! Emergency shutdown. The caller has already authorized the system action.
//! Work directly with the owners so a broken snapshot, or a guard on a
//! half-completed trial, cannot prevent the remaining recovery steps.
use super::{Context, Result, Value, bail, ensure, json, mask};

fn reset_adapters(
    ctx: &Context,
    indices: &[u32],
    mut reset: impl FnMut(u32) -> Result<()>,
) -> Result<()> {
    let mut failed = Vec::new();
    let mut first = None;
    for &index in indices {
        if let Err(e) = reset(index) {
            failed.push(index.to_string());
            first.get_or_insert(e);
        }
    }
    if let Some(e) = first {
        bail!(
            "{}",
            ctx.trn("err.panic.dns", failed.len())
                .replace("{adapters}", &failed.join(", "))
                .replace("{error}", &e.to_string())
        );
    }
    Ok(())
}

fn reset_dns(ctx: &Context) -> Result<()> {
    // An unconfirmed DNS trial may have saved settings predating Chimera.
    // Try restoring that first; still attempt all tracked adapters if it fails.
    let trial = crate::dns::shutdown(ctx);
    let indices = crate::dns::changed_adapters(ctx)?;
    if !indices.is_empty() {
        // NetworkManager authorizes users through polkit on Linux.
        #[cfg(windows)]
        ensure!(crate::is_admin(), "{}", ctx.tr("err.admin.dns_reset"));
        reset_adapters(ctx, &indices, |i| {
            crate::dns::run(ctx, &["dns".into(), "reset".into(), i.to_string()]).map(drop)
        })?;
    }
    trial
}

fn perform(ctx: &Context, step: &str) -> Result<()> {
    match step {
        "autotune" => crate::fix::abandon(ctx),
        "trial" => crate::trial::abandon(ctx),
        "service" => crate::system::stop_if_running(ctx),
        "winws" => crate::winws::shutdown(ctx),
        "proxy" => crate::proxy::shutdown(ctx),
        "tg" => crate::tg::shutdown(ctx),
        "hosts" => {
            ensure!(crate::is_admin(), "{}", ctx.tr("err.admin.hosts"));
            crate::hosts::run(ctx, &["hosts".into(), "off".into()]).map(drop)
        }
        "dns" => reset_dns(ctx),
        _ => bail!("Unknown recovery step"),
    }
}

fn report(autotune: bool, trial: bool, mut run: impl FnMut(&str) -> Result<()>) -> Value {
    let mut steps = Vec::new();
    let mut failed = 0;
    for step in [
        "autotune", "trial", "service", "winws", "proxy", "tg", "hosts", "dns",
    ] {
        if (step == "autotune" && !autotune) || (step == "trial" && !trial) {
            continue;
        }
        steps.push(match run(step) {
            Ok(()) => json!({"step":step,"ok":true}),
            Err(err) => {
                failed += 1;
                json!({"step":step,"ok":false,"error":mask(&err.to_string())})
            }
        });
    }
    json!({"steps":steps,"failed":failed})
}

pub(super) fn panic_all(ctx: &Context) -> Value {
    let _guard = crate::mutation_lock().lock();
    report(crate::fix::active(ctx), crate::trial::busy(ctx), |name| {
        perform(ctx, name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_steps_run_even_if_a_module_fails() {
        let mut called = vec![];
        let result = report(true, true, |step| {
            called.push(step.to_string());
            if step == "winws" || step == "proxy" {
                bail!("vless://private@server")
            }
            Ok(())
        });
        assert_eq!(
            called,
            [
                "autotune", "trial", "service", "winws", "proxy", "tg", "hosts", "dns"
            ]
        );
        assert_eq!(result["failed"], 2);
        assert_eq!(result["steps"][3]["ok"], false);
        assert_eq!(result["steps"][7]["ok"], true);
        assert!(!result.to_string().contains("private"));
        assert_eq!(
            report(false, false, |_| Ok(()))["steps"]
                .as_array()
                .unwrap()
                .len(),
            6
        );
    }
    #[test]
    fn only_reset_tracked_adapters_and_continue_after_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Context::new(tmp.path().to_owned());
        let mut called = vec![];
        let result = reset_adapters(&ctx, &[3, 7, 10], |i| {
            called.push(i);
            ensure!(i == 7, "missing");
            Ok(())
        });
        assert_eq!(called, [3, 7, 10]);
        let message = result.unwrap_err().to_string();
        assert!(message.contains("3, 10") && message.contains("missing"));
    }
}
