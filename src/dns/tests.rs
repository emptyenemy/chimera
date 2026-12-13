use super::*;
use std::cell::{Cell, RefCell};

#[derive(Default)]
struct Fake {
    restored: RefCell<Vec<(u32, Value)>>,
    fail: Cell<bool>,
    slot: Cell<u32>,
}
impl Backend for Fake {
    fn capture(&self, index: u32) -> Result<Value> {
        Ok(json!({"static":index==7,"dns":["192.0.2.1"],"slot":self.slot.get()}))
    }
    fn apply(&self, _index: u32, _before: &Value, ips: &[IpAddr], _doh: &str) -> Result<bool> {
        ensure!(!self.fail.get(), "test error");
        assert_eq!(ips.len(), 2);
        self.slot.set(self.slot.get() + 1);
        Ok(false)
    }
    fn reset(&self, _index: u32, _before: &Value) -> Result<()> {
        Ok(())
    }
    fn restore(&self, index: u32, previous: &Value) -> Result<()> {
        ensure!(!self.fail.get(), "test error");
        self.restored.borrow_mut().push((index, previous.clone()));
        Ok(())
    }
}
fn provider() -> Value {
    json!({"id":"test","servers":["192.0.2.5"],"ipv6":["2001:db8::1"],"doh":"https://dns.example/query?private=1"})
}

fn fixture() -> (tempfile::TempDir, Context, Runtime, Fake) {
    let temp = tempfile::tempdir().unwrap();
    let ctx = Context::new(temp.path().to_owned());
    (temp, ctx, Runtime::default(), Fake::default())
}

#[test]
fn expiry_is_monotonic_and_keeps_original_snapshot() {
    let (_temp, ctx, mut state, backend) = fixture();
    let result = state.apply(&backend, &ctx, 3, provider(), Some(0)).unwrap();
    assert_eq!(result["trial"]["seconds_left"], 5);
    assert!(!result.to_string().contains("private"));
    let first = state.pending[0].expires;
    let second = state
        .apply(&backend, &ctx, 3, provider(), Some(1000))
        .unwrap();
    assert_eq!(second["trial"]["seconds_left"], 120);
    assert_eq!(second["trial"]["previous"]["slot"], 0);
    assert_eq!(changed_adapters(&ctx).unwrap(), [3]);
    assert_eq!(
        state.revert(&backend, &ctx, None, Some(first)).unwrap(),
        json!({"reverted":[]})
    );
    let later = state.pending[0].expires;
    assert_eq!(
        state.revert(&backend, &ctx, None, Some(later)).unwrap(),
        json!({"reverted":[3]})
    );
    assert!(changed_adapters(&ctx).unwrap().is_empty());
    assert_eq!(backend.restored.borrow()[0].1["slot"], 0);
    assert!(state.pending.is_empty());
}

#[test]
fn confirmation_and_revert_are_independent_and_idempotent() {
    let (_temp, ctx, mut state, backend) = fixture();
    for index in [3, 7] {
        state
            .apply(&backend, &ctx, index, provider(), Some(15))
            .unwrap();
    }
    assert_eq!(state.confirm(Some(3)), json!({"confirmed":[3]}));
    assert_eq!(state.confirm(Some(3)), json!({"confirmed":[]}));
    state.revert(&backend, &ctx, None, None).unwrap();
    state.revert(&backend, &ctx, None, None).unwrap();
    assert_eq!(changed_adapters(&ctx).unwrap(), [3]);
    assert_eq!(backend.restored.borrow().len(), 1);
    assert_eq!(backend.restored.borrow()[0].1["static"], true);
}

#[test]
fn failed_changes_are_recoverable() {
    let (_temp, ctx, mut state, backend) = fixture();
    backend.fail.set(true);
    assert!(
        state
            .apply(&backend, &ctx, 3, provider(), Some(20))
            .is_err()
    );
    assert!(state.pending.is_empty());
    backend.fail.set(false);
    state.apply(&backend, &ctx, 3, provider(), None).unwrap();
    state
        .apply(&backend, &ctx, 3, provider(), Some(20))
        .unwrap();
    backend.fail.set(true);
    assert!(state.revert(&backend, &ctx, None, None).is_err());
    assert_eq!(state.pending.len(), 1);
    backend.fail.set(false);
    state.revert(&backend, &ctx, None, None).unwrap();
    assert_eq!(changed_adapters(&ctx).unwrap(), [3]);
    state.reset(&backend, &ctx, 3).unwrap();
    assert!(changed_adapters(&ctx).unwrap().is_empty());
}

#[test]
fn rejects_injection_before_backend_actions() {
    let (_temp, ctx, mut state, backend) = fixture();
    for bad in ["3; echo", "0", "-1", "99999999999"] {
        assert!(adapter(bad).is_err());
    }
    let mut invalid = provider();
    invalid["servers"] = json!(["1.2.3.4'; echo"]);
    assert!(state.apply(&backend, &ctx, 3, invalid, None).is_err());
    assert_eq!(backend.slot.get(), 0);
}

#[test]
fn supports_flag_placement_but_never_skips_unknown_arguments() {
    let args = ["--seconds", "25", "7", "test"].map(String::from);
    assert_eq!(apply_args(&args, true).unwrap(), (7, "test", Some(25)));
    assert!(apply_args(&args, false).is_err());
    assert!(apply_args(&["7", "test", "--other"].map(String::from), true).is_err());
}

#[test]
fn stop_requires_a_recording() {
    let (_temp, ctx, _, _) = fixture();
    assert!(run(&ctx, &["dns", "record-stop"].map(String::from)).is_err());
}

#[test]
fn cli_probe_config_reloads_the_previous_partial_update() {
    let (_temp, ctx, _, _) = fixture();
    let run = |words: &[&str]| {
        ctx.run(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>())
            .unwrap()
    };
    run(&["dns", "probe-config", "--bypass", "пример.рф, EXAMPLE.NET"]);
    run(&["dns", "probe-config", "--ad", ""]);
    assert_eq!(
        run(&["dns", "probe-config"]),
        json!({"bypass":["xn--e1afmkfd.xn--p1ai","example.net"],"ad":""})
    );
}
