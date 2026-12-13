//! Selection policy, independent of OS, process ownership and the disk journal.
use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) use crate::config::STEPS;
const CANARY: [&str; 3] = ["ya.ru", "example.com", "microsoft.com"];

#[derive(Debug, Serialize, Clone)]
pub(super) struct Service {
    pub name: String,
    pub targets: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Probe {
    pub status: String,
    pub ms: Option<f64>,
}

impl Probe {
    fn good(&self) -> bool {
        self.status == "ok"
    }
    fn reason(&self) -> &'static str {
        match self.status.as_str() {
            "http" | "challenge" => "http",
            "blocked" => "dpi",
            "denied" => "geo",
            "dns" => "dns",
            _ => "error",
        }
    }
}

pub(super) trait Prober: Sync {
    fn batch(&self, domains: &[&str]) -> Result<Vec<Probe>>;
    fn checkpoint(&self) -> Result<()> {
        Ok(())
    }
}

pub(super) trait Ops: Prober {
    fn progress(&mut self, event: Value) -> Result<()>;
    fn candidates(&self, step: &str, plain_dns: bool, names: &[String]) -> Result<Vec<String>>;
    fn skip(&self, step: &str) -> Option<&'static str>;
    fn begin_step(&mut self, step: &str) -> Result<()>;
    fn apply(&mut self, step: &str, candidate: &str, names: &[String]) -> Result<()>;
    fn restore_step(&mut self, step: &str) -> Result<()>;
}

#[derive(Clone, Debug, Serialize)]
struct Row {
    ok: bool,
    covered: usize,
    total: usize,
    reasons: BTreeSet<&'static str>,
    ms: Option<f64>,
    targets: Vec<Value>,
}

#[derive(Clone, Debug, Serialize)]
struct Measurement {
    services: BTreeMap<String, Row>,
    canary: BTreeMap<&'static str, bool>,
}

fn median(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut v: Vec<_> = values.filter(|m| m.is_finite() && *m >= 0.0).collect();
    v.sort_by(f64::total_cmp);
    let mid = v.len() / 2;
    Some(v.get(mid)?.midpoint(v[(v.len() - 1) / 2]))
}

fn measure(ops: &impl Prober, services: &[Service], rounds: usize) -> Result<Measurement> {
    let domains = services
        .iter()
        .flat_map(|s| s.targets.iter().map(String::as_str))
        .chain(CANARY)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut runs = vec![vec![]; domains.len()];
    for _ in 0..rounds {
        ops.checkpoint()?;
        let results = ops.batch(&domains)?;
        ensure!(results.len() == domains.len(), "Missing probe result");
        for (row, probe) in runs.iter_mut().zip(results) {
            row.push(probe);
        }
    }
    ops.checkpoint()?;
    let checked: BTreeMap<_, _> = domains
        .into_iter()
        .zip(runs.into_iter().map(|runs| {
            let status = runs
                .iter()
                .find(|r| !r.good())
                .unwrap_or(&runs[0])
                .status
                .clone();
            let ms = median(runs.iter().filter(|r| r.good()).filter_map(|r| r.ms));
            Probe { status, ms }
        }))
        .collect();
    let canary = CANARY.into_iter().map(|d| (d, checked[d].good())).collect();
    let services = services
        .iter()
        .map(|s| {
            let checks = s.targets.iter().map(|d| &checked[d.as_str()]);
            let covered = checks.clone().filter(|r| r.good()).count();
            let reasons = checks
                .clone()
                .filter(|r| !r.good())
                .map(Probe::reason)
                .collect();
            let ms = median(checks.clone().filter(|r| r.good()).filter_map(|r| r.ms));
            let targets = s
                .targets
                .iter()
                .zip(checks)
                .map(|(domain, p)| json!({"domain":domain,"status":p.status,"ms":p.ms}))
                .collect();
            (
                s.name.clone(),
                Row {
                    ok: covered == s.targets.len(),
                    covered,
                    total: s.targets.len(),
                    reasons,
                    ms,
                    targets,
                },
            )
        })
        .collect();
    Ok(Measurement { services, canary })
}

pub(super) fn diagnose(ops: &impl Prober, services: &[Service]) -> Result<Value> {
    let m = measure(ops, services, 1)?;
    let rows = services
        .iter()
        .map(|s| {
            let mut row = json!(m.services[&s.name]);
            row["name"] = json!(s.name);
            row
        })
        .collect::<Vec<_>>();
    Ok(json!({"services":rows, "offline":!m.online(), "canary":m.canary}))
}

impl Measurement {
    fn online(&self) -> bool {
        self.canary.values().any(|ok| *ok)
    }

    fn reject(&self, initial: &Self, previous: &Self) -> Option<&'static str> {
        if initial.canary.iter().any(|(d, ok)| *ok && !self.canary[d]) {
            Some("canary")
        } else if previous
            .services
            .iter()
            .any(|(s, row)| row.ok && !self.services[s].ok)
        {
            Some("protected")
        } else {
            None
        }
    }

    fn score(&self, goal: &[String]) -> Score {
        let fixed = goal
            .iter()
            .filter(|s| self.services[*s].ok)
            .cloned()
            .collect::<Vec<_>>();
        let count = goal.iter().map(|s| self.services[s].covered).sum();
        let ms = median(goal.iter().filter_map(|s| self.services[s].ms)).unwrap_or(f64::INFINITY);
        Score { fixed, count, ms }
    }
}

struct Score {
    fixed: Vec<String>,
    count: usize,
    ms: f64,
}
impl Score {
    fn coverage(&self) -> (usize, usize) {
        (self.fixed.len(), self.count)
    }
    fn beats(&self, other: &Self) -> bool {
        self.coverage() > other.coverage()
            || (self.coverage() == other.coverage() && self.ms < other.ms)
    }
}

#[derive(Default)]
pub(super) struct Plan {
    pub smart: bool,
    pub benchmark: bool,
    pub steps: Vec<&'static str>,
    pub memory: Value,
    pub hints: Value,
    pub exclude: Value,
}

impl Plan {
    fn rounds(&self) -> usize {
        if self.smart && !self.benchmark { 3 } else { 1 }
    }
    fn order(&self, step: &str, goal: &[String], candidates: Vec<String>) -> Vec<String> {
        let mut ordered = vec![];
        let remembered = goal.iter().map(|s| &self.memory[s]);
        let hints = goal
            .iter()
            .flat_map(|s| self.hints[s].as_array().into_iter().flatten());
        let priority = remembered
            .chain(hints)
            .filter(|v| v["kind"] == step)
            .filter_map(|v| v["id"].as_str());
        for id in priority.chain(candidates.iter().map(String::as_str)) {
            if candidates.iter().any(|c| c == id)
                && !ordered.iter().any(|c| c == id)
                && !self.exclude[step]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|v| v == id))
            {
                ordered.push(id.to_owned());
            }
        }
        ordered
    }
}

struct Search<'a> {
    plan: &'a Plan,
    services: &'a [Service],
    before: Measurement,
    state: Measurement,
    fixes: Value,
    steps: Vec<Value>,
}

impl Search<'_> {
    fn search(
        &mut self,
        ops: &mut impl Ops,
        step: &str,
        goal: &[String],
    ) -> Result<(usize, Option<String>, Vec<String>)> {
        let plain_dns = goal
            .iter()
            .any(|s| self.state.services[s].reasons.contains("dns"));
        let candidates = self
            .plan
            .order(step, goal, ops.candidates(step, plain_dns, goal)?);
        if candidates.is_empty() {
            return Ok((0, None, vec![]));
        }
        let baseline = self.state.score(goal);
        // During per-list hosts tuning, probing other unavailable lists adds
        // repeated timeouts without affecting the score. Probe the current
        // goals and every already working service, then recheck all on commit.
        let protected_and_goals = self
            .services
            .iter()
            .filter(|s| self.state.services[&s.name].ok || goal.contains(&s.name))
            .cloned()
            .collect::<Vec<_>>();
        let mut best: Option<(String, Score, Measurement)> = None;
        let mut tried = 0;
        ops.begin_step(step)?;
        for (index, candidate) in candidates.iter().enumerate() {
            ops.checkpoint()?;
            ops.progress(json!({"type":"candidate","step":step,"candidate":candidate,"index":index,"total":candidates.len()}))?;
            tried += 1;
            if ops.apply(step, candidate, goal).is_err() {
                ops.checkpoint()?;
                // Avoid copying process stderr (credentials / URLs) into the public journal.
                ops.progress(json!({"type":"result","step":step,"candidate":candidate,"error":"apply_failed"}))?;
                continue;
            }
            let m = measure(ops, &protected_and_goals, self.plan.rounds())?;
            let rejected = m.reject(&self.before, &self.state);
            let score = m.score(goal);
            ops.progress(
                json!({"type":"result","step":step,"candidate":candidate,"fixed":score.fixed,
                "covered":score.count,"ms":score.ms,"rejected":rejected}),
            )?;
            if self.plan.benchmark || rejected.is_some() || score.coverage() <= baseline.coverage()
            {
                continue;
            }
            let all = score.fixed.len() == goal.len();
            if best.as_ref().is_none_or(|(_, old, _)| score.beats(old)) {
                best = Some((candidate.clone(), score, m));
            }
            if !self.plan.smart && all {
                break;
            }
        }
        ops.checkpoint()?;
        if let Some((id, _, m)) = best {
            let improved = goal
                .iter()
                .filter(|s| m.services[*s].covered > self.state.services[*s].covered)
                .cloned()
                .collect::<Vec<_>>();
            // Always recheck the *committed* subset; some services may have worked
            // only because another service's list was also temporarily selected.
            ops.apply(step, &id, &improved)?;
            let verified = measure(ops, self.services, self.plan.rounds())?;
            let score = verified.score(goal);
            if verified.reject(&self.before, &self.state).is_none()
                && score.coverage() > baseline.coverage()
            {
                for s in &score.fixed {
                    self.fixes[s] = json!({"kind":step,"id":id});
                }
                self.state = verified;
                return Ok((tried, Some(id), score.fixed));
            }
        }
        ops.restore_step(step)?;
        Ok((tried, None, vec![]))
    }

    fn step(&mut self, ops: &mut impl Ops, step: &str, goal: Vec<String>) -> Result<Value> {
        if goal.is_empty() {
            return Ok(json!({"step":step,"skipped":"not_needed"}));
        }
        if let Some(reason) = ops.skip(step) {
            return Ok(json!({"step":step,"skipped":reason}));
        }
        if step == "hosts" {
            let mut tried = 0;
            let mut chosen = json!({});
            for service in goal {
                if self.state.services[&service].ok {
                    continue;
                }
                let (n, winner, _) = self.search(ops, step, std::slice::from_ref(&service))?;
                tried += n;
                if let Some(id) = winner {
                    chosen[&service] = json!(id)
                }
            }
            if tried == 0 {
                return Ok(json!({"step":step,"skipped":"no_candidates"}));
            }
            if chosen == json!({}) {
                chosen = Value::Null;
            }
            return Ok(json!({"step":step,"chosen":chosen,"tried":tried}));
        }
        let (tried, chosen, fixed) = self.search(ops, step, &goal)?;
        if tried == 0 {
            return Ok(json!({"step":step,"skipped":"no_candidates"}));
        }
        Ok(json!({"step":step,"chosen":chosen,"fixed":fixed,"tried":tried}))
    }

    fn finish(&self, after: &Measurement) -> Value {
        let offline = !self.before.online();
        let proxy_tried = self
            .steps
            .iter()
            .any(|s| s["step"] == "proxy" && s["skipped"].is_null());
        let rows=self.services.iter().map(|s| {
            let name=&s.name;
            let result=&after.services[name];
            let mut row=json!({"name":name,"before":self.before.services[name],"after":result,"fix":self.fixes[name]});
            if !result.ok {
                row["hint"]=json!(if offline {"offline"}
                    else if result.reasons.contains("geo") && !proxy_tried {"need_proxy"}
                    else if result.reasons.contains("dns") {"dns"}
                    else {"nothing_helped"});
            }
            row
        }).collect::<Vec<_>>();
        json!({"benchmark":self.plan.benchmark,"mode":if self.plan.smart {"smart"} else {"fast"},"offline":offline,
            "before":self.before,"after":after,"services":rows,"steps":self.steps,"fixes":self.fixes})
    }
}

pub(super) fn tune(ops: &mut impl Ops, services: &[Service], plan: &Plan) -> Result<Value> {
    ops.progress(json!({"type":"phase","phase":"diagnose"}))?;
    let before = measure(ops, services, plan.rounds())?;
    let mut search = Search {
        plan,
        services,
        state: before.clone(),
        before,
        fixes: json!({}),
        steps: vec![],
    };
    if !search.before.online() {
        return Ok(search.finish(&search.before));
    }
    for step in &plan.steps {
        let mut goal = services
            .iter()
            .map(|s| &s.name)
            .filter(|s| {
                !search.state.services[*s].ok
                    && search.state.services[*s]
                        .reasons
                        .iter()
                        .any(|r| *r != "http")
            })
            .cloned()
            .collect::<Vec<_>>();
        if plan.benchmark {
            goal = services.iter().map(|s| s.name.clone()).collect();
        }
        if goal.is_empty() {
            break;
        }
        if *step == "strategy" && !plan.benchmark && plan.steps.len() > 1 {
            goal.retain(|s| {
                search.state.services[s]
                    .reasons
                    .iter()
                    .any(|r| matches!(*r, "dpi" | "error" | "geo"))
            });
        }
        ops.progress(json!({"type":"phase","phase":step}))?;
        let row = search.step(ops, step, goal)?;
        search.steps.push(row);
    }
    ops.progress(json!({"type":"phase","phase":"verify"}))?;
    let after = measure(ops, services, plan.rounds())?;
    if search.steps.iter().any(|s| !s["chosen"].is_null()) {
        ensure!(
            after.reject(&search.before, &search.state).is_none(),
            "verification_failed"
        );
    }
    Ok(search.finish(&after))
}
