//! The kitchen: executes a checked plan (evolution/gcp-provisioning-poc design/algorithms.md
//! section 5 step 8; proposal 03 for wait steps).
//!
//! It runs only a PLAN-SOUND plan with no assumptions left unobserved, wave by wave. An operation
//! step renders its run-time arguments from earlier steps' outputs, runs through the ordinary
//! evaluator and effect boundary, and extracts its declared outputs from the JSON response. A
//! wait step polls its probe at the declared interval until the declared state is observed, or
//! fails as `wait-timeout` after its limit. The first failure stops the run: steps already in the
//! failing wave finish on their own (they are independent by construction), no later wave starts.
//!
//! Idempotence (decided 2026-12-03): an operation step that carries a `precheck` probes each
//! resource it would create before the call. All absent: the call runs. All present with every
//! `match` setting equal: the step is skipped, done, and its outputs are read from the probe's
//! answer at the same paths. Anything else stops the run by name (`config-mismatch`,
//! `precheck-unobservable`); the kitchen never changes an existing resource.
//!
//! Secrets (proposal 05): a `Secret` argument or a `{{secret}}` placeholder becomes the symbolic
//! `{{secret:<name>}}` the effect boundary substitutes only inside the live call — so the value
//! never enters a record, a trace, an output or this report. One secret per serving (the label's
//! prefix), generated when first needed and dropped when the run ends.
//!
//! Credentials (2026-12-15): a 401 or 403 answer anywhere (an operation, a precheck, a wait's
//! probe) fails the step at once as `credentials-rejected`. No step expects one, and a wait would
//! otherwise read it as "not yet" and poll with bad credentials until its limit.
//!
//! Running (2026-12-15): steps of one wave run concurrently, up to `World::parallel` at a time
//! (1 = one after another, as before). The stop rule is unchanged: after a wave with a failure no
//! later wave starts. Each step reports a start and an end event as it happens, so a person or an
//! agent can follow a run. When the world says the run was interrupted, no further step starts and
//! a wait in progress fails as `interrupted`; the report, and so the receipt, still gets written.

use crate::plan::{observe_with, Readiness};
use anyhow::{anyhow, Result};
use serde_json::{json, Value as J};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// How one step ended.
#[derive(Clone, Debug, PartialEq)]
pub enum StepStatus {
    Done,
    Failed(String),
    NotStarted,
}

#[derive(Clone, Debug)]
pub struct StepOutcome {
    pub index: usize,
    pub label: String,
    pub status: StepStatus,
    /// One human line: the call's status, or the wait's observations.
    pub detail: String,
}

pub struct RunReport {
    pub steps: Vec<StepOutcome>,
    /// label -> output name -> value expression, for every step that produced outputs.
    pub outputs: BTreeMap<String, BTreeMap<String, J>>,
}

impl RunReport {
    pub fn ok(&self) -> bool {
        self.steps.iter().all(|s| s.status == StepStatus::Done)
    }
    pub fn first_failure(&self) -> Option<&StepOutcome> {
        self.steps.iter().find(|s| matches!(s.status, StepStatus::Failed(_)))
    }
}

/// What the kitchen needs from the world, injected so the logic is testable without a service:
/// `call(body, args, secrets)` performs one application through the effect boundary (secrets are
/// the `{{secret:NAME}}` values in force for it); `sleep(seconds)` paces a wait; `secret()`
/// generates a value; `event` hears each step start and end; `interrupted()` says the operator
/// stopped the run; `init_thread()` prepares a worker thread (the effect boundary's state is
/// per thread); `parallel` is how many steps of a wave may run at once. All shared across worker
/// threads, so every hook is `Sync`.
pub struct World<'a> {
    pub call: &'a (dyn Fn(&J, &[J], &[(String, String)]) -> Result<J> + Sync),
    pub sleep: &'a (dyn Fn(u64) + Sync),
    pub secret: &'a (dyn Fn() -> String + Sync),
    pub event: &'a (dyn Fn(&Event) + Sync),
    pub interrupted: &'a (dyn Fn() -> bool + Sync),
    pub init_thread: &'a (dyn Fn() + Sync),
    pub parallel: usize,
}

fn no_event(_: &Event) {}
fn never_interrupted() -> bool {
    false
}
fn no_init() {}

impl<'a> World<'a> {
    /// A world with the three essential hooks; no events, never interrupted, one step at a time.
    pub fn new(
        call: &'a (dyn Fn(&J, &[J], &[(String, String)]) -> Result<J> + Sync),
        sleep: &'a (dyn Fn(u64) + Sync),
        secret: &'a (dyn Fn() -> String + Sync),
    ) -> Self {
        World { call, sleep, secret, event: &no_event, interrupted: &never_interrupted, init_thread: &no_init, parallel: 1 }
    }
}

/// A step starting or ending, as it happens. `phase`: `start`, `done`, `skipped` or `failed`.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub index: usize,
    pub label: String,
    pub phase: &'static str,
    pub detail: String,
}

/// A status the class declares as meaning absent (2026-12-17: Cloud SQL answers 403, not 404, for a
/// database of a deleted instance), checked before a 401/403 is taken as refused credentials. Honoured
/// by pre-checks and by waits for absence only: a wait for `exists` or `ready` that is answered 403 is
/// refused credentials (2026-12-21: a missing permission otherwise read as "not created yet" and the
/// run waited out the probe's limit).
pub fn absent_status(decl: &J, result: &J) -> Option<i64> {
    let s = auth_rejected(result).or_else(|| decode_result(result).0)?;
    decl.get("absent_on").and_then(|a| a.as_array()).is_some_and(|a| a.iter().any(|x| x.as_i64() == Some(s))).then_some(s)
}

/// The status of a call that refused its credentials (401 unauthenticated, 403 forbidden).
pub fn auth_rejected(result: &J) -> Option<i64> {
    match decode_result(result).0 {
        Some(s @ (401 | 403)) => Some(s),
        _ => None,
    }
}

fn credentials_rejected(l: &str, name: &str, status: i64) -> anyhow::Error {
    anyhow!("credentials-rejected: {l} — {name} answered {status}; no step expects it (check the run's credentials and permissions)")
}

fn serving_of(label: &str) -> &str {
    label.split('/').next().unwrap_or(label)
}

fn secret_name(label: &str) -> String {
    format!("serving-{}", serving_of(label))
}

/// A generated secret: 32 characters from the OS's randomness, alphanumeric.
pub fn os_secret() -> String {
    use rand_core::{OsRng, RngCore};
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(32);
    while out.len() < 32 {
        let b = (OsRng.next_u32() & 0xff) as usize;
        if b < 248 {
            // 248 = 4 × 62: reject the tail so every character is equally likely.
            out.push(ALPHABET[b % 62] as char);
        }
    }
    out
}

fn scalar_text(v: &J) -> Result<String> {
    match v.get("kind").and_then(|k| k.as_str()) {
        Some("string") => Ok(v.get("value").and_then(|s| s.as_str()).unwrap_or("").to_string()),
        Some("int") | Some("nat") | Some("bool") => Ok(v.get("value").map(|x| x.to_string()).unwrap_or_default()),
        _ => Err(anyhow!("an output used in a template must be a scalar, got {v}")),
    }
}

fn json_escape(s: &str) -> String {
    let q = serde_json::to_string(s).unwrap_or_default();
    q[1..q.len() - 1].to_string()
}

/// Render one argument for the live call: plain values as themselves; `Later` from an earlier
/// output; `LaterJson` with its placeholders filled; `Secret` as the symbolic placeholder.
fn render_arg(a: &J, label: &str, outputs: &BTreeMap<String, BTreeMap<String, J>>, uses_secret: &mut bool) -> Result<J> {
    render_arg_kept(a, label, outputs, &BTreeMap::new(), uses_secret, &mut Vec::new())
}

/// The secret store's name for a secret output (2026-12-17).
fn kept_name(r: &str) -> String {
    format!("output-{r}")
}

/// `render_arg`, with the run's secret outputs: a `{{<label>.<output>}}` naming one renders as a
/// `{{secret:…}}` placeholder (the value never enters the args, the plan or the receipt) and its
/// name is added to `needed`, so the call has it in force.
fn render_arg_kept(
    a: &J,
    label: &str,
    outputs: &BTreeMap<String, BTreeMap<String, J>>,
    kept: &BTreeMap<String, String>,
    uses_secret: &mut bool,
    needed: &mut Vec<String>,
) -> Result<J> {
    let lookup = |r: &str| -> Result<J> {
        let (l, o) = r.rsplit_once('.').ok_or_else(|| anyhow!("{label}: `{r}` is not <label>.<output>"))?;
        outputs
            .get(l)
            .and_then(|m| m.get(o))
            .cloned()
            .ok_or_else(|| anyhow!("missing-output: {label} needs {r}, which no completed step produced"))
    };
    match crate::plan::run_time_tag(a) {
        None => Ok(a.clone()),
        Some("Later") => {
            let r = a.pointer("/payload/value").and_then(|v| v.as_str()).unwrap_or("");
            if kept.contains_key(&kept_name(r)) {
                return Err(anyhow!("{label}: `{r}` is a secret output; it can be used only inside a JSON body"));
            }
            lookup(r)
        }
        Some("Secret") => {
            *uses_secret = true;
            Ok(json!({ "kind": "string", "value": format!("{{{{secret:{}}}}}", secret_name(label)) }))
        }
        Some(_) => {
            let t = a.pointer("/payload/value").and_then(|v| v.as_str()).unwrap_or("");
            let mut out = String::new();
            let mut rest = t;
            while let Some(i) = rest.find("{{") {
                out.push_str(&rest[..i]);
                rest = &rest[i + 2..];
                let j = rest.find("}}").ok_or_else(|| anyhow!("{label}: unterminated placeholder in a LaterJson template"))?;
                let inner = &rest[..j];
                if kept.contains_key(&kept_name(inner)) {
                    out.push_str(&format!("{{{{secret:{}}}}}", kept_name(inner)));
                    needed.push(kept_name(inner));
                } else if inner == "secret" {
                    *uses_secret = true;
                    out.push_str(&format!("{{{{secret:{}}}}}", secret_name(label)));
                } else if inner == "secret|base64" {
                    *uses_secret = true;
                    out.push_str(&format!("{{{{secret:{}|base64}}}}", secret_name(label)));
                } else {
                    out.push_str(&json_escape(&scalar_text(&lookup(inner)?)?));
                }
                rest = &rest[j + 2..];
            }
            out.push_str(rest);
            Ok(json!({ "kind": "string", "value": out }))
        }
    }
}

/// A call's result in the three shapes operations return: an int status; the `http` builtin's
/// `{status, body}` record; a `Maybe` (Nothing = failure, Just payload = a JSON body). Returns
/// (status for the report, success, JSON response body if any).
fn decode_result(r: &J) -> (Option<i64>, bool, Option<J>) {
    match r.get("kind").and_then(|k| k.as_str()) {
        Some("int") | Some("nat") => {
            let s = r.get("value").and_then(|v| v.as_i64());
            (s, matches!(s, Some(200..=299)), None)
        }
        Some("record") => {
            let fields = r.get("fields").and_then(|f| f.as_array()).cloned().unwrap_or_default();
            let field = |n: &str| fields.iter().find(|f| f.get("name").and_then(|x| x.as_str()) == Some(n)).and_then(|f| f.get("value")).cloned();
            let s = field("status").and_then(|v| v.get("value").and_then(|x| x.as_i64()));
            let body = field("body")
                .and_then(|v| v.get("value").and_then(|x| x.as_str()).map(String::from))
                .and_then(|t| serde_json::from_str::<J>(&t).ok());
            (s, matches!(s, Some(200..=299)), body)
        }
        Some("variant") => match r.get("tag").and_then(|t| t.as_str()) {
            Some("Just") => {
                let p = r.get("payload").cloned().unwrap_or(J::Null);
                let body = match p.get("kind").and_then(|k| k.as_str()) {
                    Some("string") => p.get("value").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str(t).ok()),
                    _ => crate::interp::value_to_plain_json(&p),
                };
                (None, true, body)
            }
            _ => (None, false, None),
        },
        _ => (None, false, None),
    }
}

fn json_scalar_value(v: &J) -> Option<J> {
    match v {
        J::String(s) => Some(json!({ "kind": "string", "value": s })),
        J::Bool(b) => Some(json!({ "kind": "bool", "value": b })),
        J::Number(n) if n.is_i64() => Some(json!({ "kind": "int", "value": n.as_i64() })),
        _ => None,
    }
}

fn walk<'a>(doc: &'a J, path: &[J]) -> Option<&'a J> {
    let mut cur = doc;
    for seg in path {
        cur = match (cur, seg) {
            (J::Object(m), J::String(k)) => m.get(k)?,
            (J::Array(xs), J::Number(i)) => xs.get(i.as_u64()? as usize)?,
            (J::Array(xs), J::String(k)) => xs.get(k.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn readiness_of(ready_when: &J) -> Result<Readiness> {
    let path = ready_when
        .get("path")
        .and_then(|p| p.as_array())
        .ok_or_else(|| anyhow!("ready_when has no path"))?
        .iter()
        .map(|s| match s {
            J::String(x) => x.clone(),
            other => other.to_string(),
        })
        .collect();
    let equals = scalar_text(ready_when.get("equals").ok_or_else(|| anyhow!("ready_when has no equals"))?)?;
    Ok(Readiness { path, equals })
}

fn resolve_body<'a>(target: &str, records: &BTreeMap<String, J>, bodies: &'a BTreeMap<String, J>) -> Result<(String, &'a J)> {
    let record = records.get(target).ok_or_else(|| anyhow!("record {target} not in the commons view"))?;
    let name = record.pointer("/name_hints/0").and_then(|s| s.as_str()).unwrap_or(target).to_string();
    let body = record
        .pointer("/body_hash")
        .and_then(|b| b.as_str())
        .and_then(|bh| bodies.get(bh))
        .ok_or_else(|| anyhow!("body of {name} not in the commons view"))?;
    Ok((name, body))
}

/// Execute a plan. Refuses (an error, before any effect) a plan that is not PLAN-SOUND, or that
/// rests on assumptions the caller has not observed (`assumptions_observed`: the provisioning
/// command probes every assumption before it calls the kitchen).
pub fn run_plan(
    plan: &J,
    records: &std::collections::HashMap<String, J>,
    bodies: &std::collections::HashMap<String, J>,
    assumptions_observed: bool,
    world: &World,
) -> Result<RunReport> {
    let report = crate::check_plan(plan, records, bodies)?;
    match report.outcome {
        crate::PlanOutcome::Sound => {}
        crate::PlanOutcome::Unverifiable(m) => return Err(anyhow!("refused: the plan is UNVERIFIABLE ({})", m.join("; "))),
        crate::PlanOutcome::Rejected(m) => return Err(anyhow!("refused: the plan is REJECTED ({m})")),
    }
    if !assumptions_observed && plan.get("assume").and_then(|a| a.as_array()).map(|a| !a.is_empty()).unwrap_or(false) {
        return Err(anyhow!("refused: the plan rests on assumptions — they must be observed first (nl-provision provision probes them)"));
    }
    let records: BTreeMap<String, J> = records.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let bodies: BTreeMap<String, J> = bodies.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let steps = plan.get("steps").and_then(|s| s.as_array()).cloned().unwrap_or_default();
    let waves: Vec<Vec<usize>> = match plan.get("waves").and_then(|w| w.as_array()) {
        Some(w) => w.iter().map(|x| x.as_array().map(|a| a.iter().filter_map(|i| i.as_u64().map(|i| i as usize)).collect()).unwrap_or_default()).collect(),
        None => (0..steps.len()).map(|i| vec![i]).collect(),
    };
    let label = |i: usize| -> String {
        steps[i].get("label").and_then(|l| l.as_str()).map(String::from).unwrap_or_else(|| format!("step-{}", i + 1))
    };

    let mut outcomes: Vec<StepOutcome> =
        (0..steps.len()).map(|i| StepOutcome { index: i, label: label(i), status: StepStatus::NotStarted, detail: String::new() }).collect();
    let mut outputs: BTreeMap<String, BTreeMap<String, J>> = BTreeMap::new();
    let secrets: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

    // One step, start to end, with its two events. Steps of a wave never read each other's
    // outputs (a data dependency puts them in different waves), so `outputs` is read-only here.
    let run_one = |i: usize, outputs: &BTreeMap<String, BTreeMap<String, J>>| -> (usize, Result<(String, BTreeMap<String, J>)>) {
        let step = &steps[i];
        let l = label(i);
        (world.event)(&Event { index: i, label: l.clone(), phase: "start", detail: String::new() });
        let result = if step.get("kind").and_then(|k| k.as_str()) == Some("wait") {
            run_wait(step, i, &l, &records, &bodies, world)
        } else {
            run_op(step, i, &l, &records, &bodies, outputs, &secrets, world)
        };
        let (phase, detail) = match &result {
            Ok((d, _)) if d.starts_with("skipped") => ("skipped", d.clone()),
            Ok((d, _)) => ("done", d.clone()),
            Err(e) => ("failed", e.to_string()),
        };
        (world.event)(&Event { index: i, label: l, phase, detail });
        (i, result)
    };

    for wave in waves {
        if (world.interrupted)() {
            break;
        }
        let results: Vec<(usize, Result<(String, BTreeMap<String, J>)>)> = if world.parallel > 1 && wave.len() > 1 {
            let next = AtomicUsize::new(0);
            let done = Mutex::new(Vec::new());
            let shared = &outputs;
            std::thread::scope(|scope| -> Result<()> {
                for _ in 0..world.parallel.min(wave.len()) {
                    std::thread::Builder::new().stack_size(WORKER_STACK_BYTES).spawn_scoped(scope, || {
                        (world.init_thread)();
                        loop {
                            let k = next.fetch_add(1, Ordering::SeqCst);
                            if k >= wave.len() || (world.interrupted)() {
                                break;
                            }
                            let r = run_one(wave[k], shared);
                            done.lock().unwrap_or_else(|p| p.into_inner()).push(r);
                        }
                    })?;
                }
                Ok(())
            })?;
            done.into_inner().unwrap_or_else(|p| p.into_inner())
        } else {
            let mut v = Vec::new();
            for &i in &wave {
                if (world.interrupted)() {
                    break;
                }
                v.push(run_one(i, &outputs));
            }
            v
        };
        for (i, result) in results {
            match result {
                Ok((detail, mut outs)) => {
                    // A secret output (2026-12-17: a key read from Secret Manager) goes to the run's
                    // secret store only: never into `outputs`, so never into the receipt.
                    for o in steps[i].get("outputs").and_then(|o| o.as_array()).cloned().unwrap_or_default() {
                        if o.get("secret").and_then(|v| v.as_bool()) == Some(true) {
                            let n = o.get("name").and_then(|n| n.as_str()).unwrap_or("");
                            if let Some(v) = outs.remove(n) {
                                let text = scalar_text(&v).unwrap_or_default();
                                secrets.lock().unwrap_or_else(|p| p.into_inner()).insert(kept_name(&format!("{}.{n}", outcomes[i].label)), text);
                            }
                        }
                    }
                    if !outs.is_empty() {
                        outputs.insert(outcomes[i].label.clone(), outs);
                    }
                    outcomes[i].status = StepStatus::Done;
                    outcomes[i].detail = detail;
                }
                Err(e) => {
                    outcomes[i].status = StepStatus::Failed(e.to_string());
                    outcomes[i].detail = e.to_string();
                }
            }
        }
        if outcomes.iter().any(|o| matches!(o.status, StepStatus::Failed(_))) {
            break;
        }
    }
    drop(secrets); // the run is over; the values go with it
    Ok(RunReport { steps: outcomes, outputs })
}

/// A worker thread's stack. Operation bodies are shallow (an HTTP call and a little JSON); the
/// evaluator's deep-recursion budget is for proofs and generated cases, not for these.
const WORKER_STACK_BYTES: usize = 64 << 20;

fn run_op(
    step: &J,
    idx: usize,
    l: &str,
    records: &BTreeMap<String, J>,
    bodies: &BTreeMap<String, J>,
    outputs: &BTreeMap<String, BTreeMap<String, J>>,
    secrets: &Mutex<BTreeMap<String, String>>,
    world: &World,
) -> Result<(String, BTreeMap<String, J>)> {
    let target = step.get("target").and_then(|t| t.as_str()).ok_or_else(|| anyhow!("{l}: no target"))?;
    let (name, body) = resolve_body(target, records, bodies)?;
    if let Some(pe) = step.get("policy_edit") {
        return run_policy_edit(step, pe, idx, l, &name, body, records, bodies, world);
    }
    let mut uses_secret = false;
    let kept: BTreeMap<String, String> = secrets.lock().unwrap_or_else(|p| p.into_inner()).iter().filter(|(k, _)| k.starts_with("output-")).map(|(k, v)| (k.clone(), v.clone())).collect();
    let mut needed = Vec::new();
    // Rendered now, used only if the step must call: a step whose resource already stands is
    // skipped even when an input it would need is unknown this run (a token minted only once).
    let rendered = step
        .get("args")
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|a| render_arg_kept(a, l, outputs, &kept, &mut uses_secret, &mut needed))
        .collect::<Result<Vec<J>>>();
    let mut in_force: Vec<(String, String)> = needed.iter().filter_map(|n| kept.get(n).map(|v| (n.clone(), v.clone()))).collect();
    if uses_secret {
        // One value per serving, shared by that serving's steps even when they run concurrently.
        let n = secret_name(l);
        let v = secrets.lock().unwrap_or_else(|p| p.into_inner()).entry(n.clone()).or_insert_with(|| (world.secret)()).clone();
        in_force.push((n, v));
    }
    // A failure after the request may have been sent is repeated only where repeating is safe
    // (2026-12-17): a create whose pre-check runs again first (it finds what an earlier attempt
    // made), a delete (an earlier attempt's success answers 404), a step declared idempotent.
    let refs = step.get("refinements").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    let is_delete = !refs.is_empty() && refs.iter().all(|r| r.get("kind").and_then(|k| k.as_str()) == Some("ensures") && r.get("state").and_then(|k| k.as_str()) == Some("absent"));
    let has_precheck = step.get("precheck").and_then(|p| p.as_array()).is_some_and(|p| !p.is_empty());
    let repeatable = has_precheck || is_delete || step.get("idempotent").and_then(|v| v.as_bool()) == Some(true);
    // A serving's generated secret must be all old or all new (2026-12-17: a run that stopped after storing
    // a password, re-run, stored nothing new and gave the ConfigMap a fresh password). A step that would use
    // a fresh value where an earlier run's is kept, or the reverse, stops the run.
    let split = |mine: &str, other: &str| -> Result<()> {
        if !uses_secret {
            return Ok(());
        }
        let n = secret_name(l);
        let mut m = secrets.lock().unwrap_or_else(|p| p.into_inner());
        if m.contains_key(&format!("#{other}:{n}")) {
            return Err(anyhow!(
                "secret-split: {l} — {n}'s generated secret was kept from an earlier run by one step and made anew by another; scrub this serving and provision again"
            ));
        }
        m.insert(format!("#{mine}:{n}"), String::new());
        Ok(())
    };
    let mut attempt = 1;
    loop {
        if let Some(found) = precheck(step, idx, l, records, bodies, world)? {
            if attempt == 1 {
                split("kept", "fresh")?;
            }
            let outs = read_outputs(step, l, &name, Some(&found.1), " (skipped: read from the probe)")?;
            let after = if attempt > 1 { format!(" (attempt {attempt}: an earlier attempt made it)") } else { String::new() };
            return Ok((format!("skipped — {} exists and matches{after}", found.0), outs));
        }
        if attempt == 1 {
            split("fresh", "kept")?;
        }
        let args = match &rendered {
            Ok(a) => a,
            Err(e) => return Err(anyhow!("{e:#}")),
        };
        let called = (world.call)(body, args, &in_force);
        report_network_retries(world, idx, l);
        let why = match called {
            Err(e) => match crate::interp::transient_network(&e) {
                Some(t) if t.sent && repeatable && attempt < crate::interp::NETWORK_ATTEMPTS => e.to_string(),
                _ => return Err(e),
            },
            Ok(result) => {
                if let Some(s) = auth_rejected(&result) {
                    return Err(credentials_rejected(l, &name, s));
                }
                let (status, ok, doc) = decode_result(&result);
                let shown = status.map(|s| s.to_string()).unwrap_or_else(|| "a value".into());
                let note = if attempt > 1 { format!(" (attempt {attempt})") } else { String::new() };
                if ok {
                    let outs = read_outputs(step, l, &name, doc.as_ref(), "")?;
                    return Ok((format!("{name} answered {shown}{note}"), outs));
                }
                if attempt > 1 && is_delete && status == Some(404) {
                    return Ok((format!("{name} answered 404{note}: already absent (an earlier attempt deleted it)"), BTreeMap::new()));
                }
                // 409 on a create with a pre-check (2026-12-17): Cloud SQL answers 409 both for "exists" and
                // for "another operation is in progress on the instance". The pre-check, run again first,
                // tells them apart; the wait between attempts is longer, to outlast that other operation.
                let busy = status == Some(409) && has_precheck && attempt < CONFLICT_ATTEMPTS;
                if !(busy || (transient_status(status) && repeatable && attempt < crate::interp::NETWORK_ATTEMPTS)) {
                    return Err(anyhow!("step-failed: {l} ({name}) answered {shown}{note}"));
                }
                format!("answered {shown}")
            }
        };
        retry_event(world, idx, l, attempt, &why);
        step_sleep(world, attempt);
        attempt += 1;
    }
}

/// One IAM binding added to or removed from a policy (2026-12-17): read the policy, change that
/// member only, write it back with the policy's `etag`. A write that loses to a concurrent change
/// (409) or meets a transient failure reads again and retries, so another writer's bindings are
/// never overwritten and the step is safe to repeat.
#[allow(clippy::too_many_arguments)]
fn run_policy_edit(
    step: &J,
    pe: &J,
    idx: usize,
    l: &str,
    name: &str,
    body: &J,
    records: &BTreeMap<String, J>,
    bodies: &BTreeMap<String, J>,
    world: &World,
) -> Result<(String, BTreeMap<String, J>)> {
    let text = |k: &str| pe.get(k).and_then(|v| v.get("value").or(Some(v))).and_then(|v| v.as_str()).map(String::from);
    let (role, member) = (text("role").ok_or_else(|| anyhow!("{l}: policy_edit has no role"))?, text("member").ok_or_else(|| anyhow!("{l}: policy_edit has no member"))?);
    let add = match text("action").as_deref() {
        Some("add") => true,
        Some("remove") => false,
        other => return Err(anyhow!("{l}: policy_edit action {other:?} is not add/remove")),
    };
    let read_target = pe.pointer("/read/target").and_then(|t| t.as_str()).ok_or_else(|| anyhow!("{l}: policy_edit has no read target"))?;
    let (read_name, read_body) = resolve_body(read_target, records, bodies)?;
    let read_args: Vec<J> = pe.pointer("/read/args").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    let mut args: Vec<J> = step.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    args.pop(); // the `{{policy-edit}}` placeholder: the body is built below
    let what = format!("{member} in {role}");
    let mut attempt = 1;
    loop {
        let read = read_retrying(world, idx, l, read_body, &read_args)?;
        if let Some(s) = auth_rejected(&read) {
            return Err(credentials_rejected(l, &read_name, s));
        }
        let mut policy = crate::plan::document_of(&read).ok_or_else(|| anyhow!("policy-unreadable: {l} ({read_name}) returned no policy"))?;
        let holds = crate::plan::policy_holds(&policy, &role, &member);
        if holds == add {
            let state = if add { "already holds it" } else { "already absent" };
            return Ok((format!("skipped — {what}: {state}"), BTreeMap::new()));
        }
        edit_policy(&mut policy, &role, &member, add);
        // Most APIs take `{"policy": …}`; Cloud Storage takes the policy itself (`envelope: none`).
        let doc = if pe.get("envelope").and_then(|e| e.as_str()) == Some("none") { policy.clone() } else { json!({ "policy": policy }) };
        let new_body = json!({ "kind": "string", "value": doc.to_string() });
        let mut call_args = args.clone();
        call_args.push(new_body);
        let called = (world.call)(body, &call_args, &[]);
        report_network_retries(world, idx, l);
        let why = match called {
            Err(e) => match crate::interp::transient_network(&e) {
                Some(_) if attempt < crate::interp::NETWORK_ATTEMPTS => e.to_string(),
                _ => return Err(e),
            },
            Ok(result) => {
                if let Some(s) = auth_rejected(&result) {
                    return Err(credentials_rejected(l, name, s));
                }
                let (status, ok, _) = decode_result(&result);
                let shown = status.map(|s| s.to_string()).unwrap_or_else(|| "a value".into());
                let note = if attempt > 1 { format!(" (attempt {attempt})") } else { String::new() };
                if ok {
                    return Ok((format!("{name} answered {shown}{note}: {} {what}", if add { "added" } else { "removed" }), BTreeMap::new()));
                }
                // 409: the policy changed since it was read (its etag); read again.
                if !((transient_status(status) || status == Some(409)) && attempt < crate::interp::NETWORK_ATTEMPTS) {
                    return Err(anyhow!("step-failed: {l} ({name}) answered {shown}{note}"));
                }
                format!("answered {shown}")
            }
        };
        retry_event(world, idx, l, attempt, &why);
        step_sleep(world, attempt);
        attempt += 1;
    }
}

/// Add `member` to `role`'s unconditional binding (making the binding if there is none), or take it
/// out (dropping a binding left with no members). Every other binding, the etag and the version stay.
fn edit_policy(policy: &mut J, role: &str, member: &str, add: bool) {
    let obj = match policy.as_object_mut() {
        Some(o) => o,
        None => return,
    };
    let bindings = obj.entry("bindings").or_insert_with(|| json!([]));
    let Some(bs) = bindings.as_array_mut() else { return };
    let plain = |b: &J| b.get("role").and_then(|r| r.as_str()) == Some(role) && b.get("condition").is_none_or(|c| c.is_null());
    if add {
        match bs.iter_mut().find(|b| plain(b)) {
            Some(b) => {
                if let Some(ms) = b.get_mut("members").and_then(|m| m.as_array_mut()) {
                    ms.push(json!(member));
                } else {
                    b["members"] = json!([member]);
                }
            }
            None => bs.push(json!({ "role": role, "members": [member] })),
        }
    } else {
        for b in bs.iter_mut().filter(|b| plain(b)) {
            if let Some(ms) = b.get_mut("members").and_then(|m| m.as_array_mut()) {
                ms.retain(|m| m.as_str() != Some(member));
            }
        }
        bs.retain(|b| !plain(b) || b.get("members").and_then(|m| m.as_array()).is_some_and(|m| !m.is_empty()));
    }
}

/// Attempts for a create that answered 409 while its resource is still absent (another operation in
/// progress): backoff 1, 2, 4 … 32 s, about two and a half minutes in all.
const CONFLICT_ATTEMPTS: u32 = 10;

/// Statuses a client repeats (Google's retry guidance): request timeout, too many requests, and
/// the server errors that say "try again".
fn transient_status(s: Option<i64>) -> bool {
    matches!(s, Some(408 | 429 | 500 | 502 | 503 | 504))
}

/// The transport's own retries during the last call, as `retry` events.
fn report_network_retries(world: &World, idx: usize, l: &str) {
    for line in crate::interp::take_network_retries() {
        (world.event)(&Event { index: idx, label: l.to_string(), phase: "retry", detail: line });
    }
}

fn retry_event(world: &World, idx: usize, l: &str, attempt: u32, why: &str) {
    let detail = format!("attempt {attempt}/{} failed: {why}; trying again", crate::interp::NETWORK_ATTEMPTS);
    (world.event)(&Event { index: idx, label: l.to_string(), phase: "retry", detail });
}

fn step_sleep(world: &World, attempt: u32) {
    (world.sleep)(crate::interp::backoff_ms(attempt).div_ceil(1000));
}

/// One read through the effect boundary (a probe, a document, a settled read), repeated after a
/// transient network failure or a 408/429/5xx answer (2026-12-17). A read changes nothing, so
/// repeating it is always safe. The last attempt's result stands.
pub fn read_retrying(world: &World, idx: usize, l: &str, body: &J, args: &[J]) -> Result<J> {
    let mut attempt = 1;
    loop {
        let r = (world.call)(body, args, &[]);
        report_network_retries(world, idx, l);
        // A failure before sending has already had the transport's attempts: it stands (2026-12-17: an
        // unreachable endpoint made every probe take 25 connect timeouts).
        let why = match &r {
            Err(e) if crate::interp::transient_network(e).is_some_and(|t| t.sent) => e.to_string(),
            Ok(v) if transient_status(decode_result(v).0) => format!("answered {}", decode_result(v).0.unwrap_or(0)),
            _ => return r,
        };
        if attempt >= crate::interp::NETWORK_ATTEMPTS {
            return r;
        }
        retry_event(world, idx, l, attempt, &why);
        step_sleep(world, attempt);
        attempt += 1;
    }
}

/// A step's declared outputs, read from a JSON document (the call's response, or the probe's
/// answer for a skipped step).
fn read_outputs(step: &J, l: &str, name: &str, doc: Option<&J>, note: &str) -> Result<BTreeMap<String, J>> {
    let mut outs = BTreeMap::new();
    for o in step.get("outputs").and_then(|o| o.as_array()).cloned().unwrap_or_default() {
        let oname = o.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let path = o.get("path").and_then(|p| p.as_array()).cloned().unwrap_or_default();
        // A secret output of a step skipped as standing is simply unknown (2026-12-17: a minted token is
        // returned only once). A later step that needs it fails by name, as `missing-output`.
        if !note.is_empty() && o.get("secret").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let doc = doc.ok_or_else(|| anyhow!("output-missing: {l} ({name}) declares output `{oname}` but returned no JSON body{note}"))?;
        let v = walk(doc, &path)
            .and_then(json_scalar_value)
            .ok_or_else(|| anyhow!("output-missing: {l} ({name}) response has no scalar at {}{note}", J::Array(path.clone())))?;
        outs.insert(oname.to_string(), v);
    }
    Ok(outs)
}

/// The resource of a pre-check, for report lines: `class(key, ...)`.
fn render_resource(r: &J) -> String {
    let class = r.get("class").and_then(|c| c.as_str()).unwrap_or("?");
    let key: Vec<String> = r
        .get("key")
        .and_then(|k| k.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|p| p.pointer("/value/value").map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).unwrap_or_else(|| p.to_string()))
        .collect();
    format!("{class}({})", key.join(", "))
}

/// Probe what a create step would make. `None`: everything absent, run the call. `Some((what,
/// answer))`: everything present and matching, skip the step (the first probe's JSON answer feeds
/// its outputs). Anything else is a named failure.
fn precheck(step: &J, idx: usize, l: &str, records: &BTreeMap<String, J>, bodies: &BTreeMap<String, J>, world: &World) -> Result<Option<(String, J)>> {
    let checks = step.get("precheck").and_then(|p| p.as_array()).cloned().unwrap_or_default();
    if checks.is_empty() {
        return Ok(None);
    }
    let (mut present, mut absent) = (Vec::new(), Vec::new());
    let mut first_doc: Option<J> = None;
    for c in &checks {
        let what = render_resource(c.get("resource").unwrap_or(&J::Null));
        let target = c.pointer("/probe/target").and_then(|t| t.as_str()).ok_or_else(|| anyhow!("{l}: a precheck has no probe"))?;
        let (pname, pbody) = resolve_body(target, records, bodies)?;
        let args: Vec<J> = c.pointer("/probe/args").and_then(|a| a.as_array()).cloned().unwrap_or_default();
        let result = read_retrying(world, idx, l, pbody, &args)?;
        if let Some(s) = absent_status(c, &result) {
            absent.push(format!("{what} ({s})"));
            continue;
        }
        if let Some(s) = auth_rejected(&result) {
            return Err(credentials_rejected(l, &pname, s));
        }
        let (status, seen) = match c.get("member_of").and_then(crate::plan::member_of) {
            Some((role, member)) => crate::plan::observe_member(&result, &role, &member),
            None => observe_with(&result, None, exists_path(c).as_deref())?,
        };
        match seen {
            Some("absent") => absent.push(what),
            Some(_) => {
                // The settings are read from the resource's document when the class declares a
                // document read (2026-12-15); otherwise from the probe's own answer.
                let doc = match c.get("document") {
                    Some(d) => read_document(d, idx, l, records, bodies, world)?,
                    None => decode_result(&result).2,
                }
                .unwrap_or(J::Null);
                for m in c.get("match").and_then(|m| m.as_array()).cloned().unwrap_or_default() {
                    let path = m.get("path").and_then(|p| p.as_array()).cloned().unwrap_or_default();
                    let want = m.get("equals").cloned().unwrap_or(J::Null);
                    let got = walk(&doc, &path).cloned();
                    if got.as_ref() != Some(&want) {
                        return Err(anyhow!(
                            "config-mismatch: {l} — {what} exists, but {} is {}, the dish specifies {want}; delete it to let the run create it",
                            J::Array(path),
                            got.map(|g| g.to_string()).unwrap_or_else(|| "absent".into())
                        ));
                    }
                }
                if first_doc.is_none() {
                    first_doc = Some(doc);
                }
                present.push(what);
            }
            None => return Err(anyhow!("precheck-unobservable: {l} — {pname} answered {status} for {what}")),
        }
    }
    match (present.is_empty(), absent.is_empty()) {
        (true, _) => Ok(None),
        (false, true) => Ok(Some((present.join(", "), first_doc.unwrap_or(J::Null)))),
        (false, false) => Err(anyhow!(
            "config-mismatch: {l} — {} exist(s) but {} do(es) not; the step makes them together",
            present.join(", "),
            absent.join(", ")
        )),
    }
}

/// The listing path of a wait step or precheck (`exists_when.path`), if declared.
fn exists_path(v: &J) -> Option<Vec<J>> {
    v.get("exists_when").and_then(|e| e.get("path")).and_then(|p| p.as_array()).cloned()
}

/// Read a resource's document (`{target, args}`: a record answering `Maybe Json` or `{status, body}`).
fn read_document(d: &J, idx: usize, l: &str, records: &BTreeMap<String, J>, bodies: &BTreeMap<String, J>, world: &World) -> Result<Option<J>> {
    let target = d.get("target").and_then(|t| t.as_str()).ok_or_else(|| anyhow!("{l}: a document read has no target"))?;
    let (name, body) = resolve_body(target, records, bodies)?;
    let args: Vec<J> = d.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    let result = read_retrying(world, idx, l, body, &args)?;
    if let Some(s) = auth_rejected(&result) {
        return Err(credentials_rejected(l, &name, s));
    }
    Ok(crate::plan::document_of(&result))
}

fn run_wait(step: &J, idx: usize, l: &str, records: &BTreeMap<String, J>, bodies: &BTreeMap<String, J>, world: &World) -> Result<(String, BTreeMap<String, J>)> {
    let until = step.get("until").and_then(|u| u.as_str()).unwrap_or("");
    let target = step.pointer("/probe/target").and_then(|t| t.as_str()).ok_or_else(|| anyhow!("{l}: wait has no probe"))?;
    let (name, body) = resolve_body(target, records, bodies)?;
    let args: Vec<J> = step.pointer("/probe/args").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    let readiness = match step.get("ready_when") {
        Some(rw) => Some(readiness_of(rw)?),
        None => None,
    };
    let interval = step.get("interval_seconds").and_then(|v| v.as_u64()).unwrap_or(15).max(1);
    let limit = step.get("limit_seconds").and_then(|v| v.as_u64()).unwrap_or(0);
    let resource = step.get("resource").cloned().unwrap_or(J::Null);
    let mut waited = 0u64;
    let mut polls = 0u32;
    let poll = || -> Result<(i64, Option<&'static str>)> {
        let result = read_retrying(world, idx, l, body, &args)?;
        if until == "absent" {
            if let Some(s) = absent_status(step, &result) {
                return Ok((s, Some("absent")));
            }
        }
        if let Some(s) = auth_rejected(&result) {
            return Err(credentials_rejected(l, &name, s));
        }
        if let Some((role, member)) = step.get("member_of").and_then(crate::plan::member_of) {
            return Ok(crate::plan::observe_member(&result, &role, &member));
        }
        let (status, mut observed) = observe_with(&result, readiness.as_ref(), exists_path(step).as_deref())?;
        // Readiness read from the resource's document (2026-12-15): the probe says it exists, the
        // document says whether it is usable.
        if until == "ready" && observed == Some("exists") {
            if let (Some(d), Some(r)) = (step.get("document"), readiness.as_ref()) {
                if read_document(d, idx, l, records, bodies, world)?.is_some_and(|doc| r.holds(&doc.to_string())) {
                    observed = Some("ready");
                }
            }
        }
        // The settled read (2026-12-16): a resource that reads ready while work still runs
        // against it (a Compute Engine network during its insert) is not ready yet. A read that
        // answers nothing is not settled.
        if until == "ready" && observed == Some("ready") {
            if let Some(s) = step.get("settled") {
                let absent: Vec<J> = s.get("absent").and_then(|a| a.as_array()).cloned().unwrap_or_default();
                if !read_document(s, idx, l, records, bodies, world)?.is_some_and(|doc| !crate::plan::path_present(&doc, &absent)) {
                    observed = Some("exists");
                }
            }
        }
        Ok((status, observed))
    };
    loop {
        polls += 1;
        // A poll the network failed even after its retries is a poll with no answer (2026-12-17):
        // the wait goes on within its limit.
        let (status, observed) = match poll() {
            Ok(v) => v,
            Err(e) if crate::interp::transient_network(&e).is_some() => {
                (world.event)(&Event { index: idx, label: l.to_string(), phase: "retry", detail: format!("poll {polls} had no answer: {e}; the wait goes on") });
                (0, None)
            }
            Err(e) => return Err(e),
        };
        let reached = match until {
            "ready" => observed == Some("ready"),
            "absent" => observed == Some("absent"),
            _ => return Err(anyhow!("{l}: unknown until `{until}`")),
        };
        if reached {
            return Ok((format!("{name}: {until} after {polls} poll(s), {waited}s"), BTreeMap::new()));
        }
        if waited + interval > limit {
            return Err(anyhow!(
                "wait-timeout: {l} — {} not {until} within {limit}s ({polls} poll(s); last answer {status}, observed {})",
                resource,
                observed.unwrap_or("nothing")
            ));
        }
        (world.sleep)(interval);
        waited += interval;
        if (world.interrupted)() {
            return Err(anyhow!("interrupted: {l} — the run was stopped during the wait ({polls} poll(s), {waited}s; last answer {status})"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU64};
    use std::sync::Arc;

    fn s(v: &str) -> J {
        json!({ "kind": "string", "value": v })
    }
    fn http(status: i64, body: &str) -> J {
        json!({ "kind": "record", "fields": [
            { "name": "body", "value": s(body) }, { "name": "status", "value": { "kind": "int", "value": status } } ] })
    }

    /// Records whose bodies are `lambda(p0..pn) -> var name` — the test's `call` dispatches on the
    /// body's returned var to know which operation ran.
    fn op(name: &str, n: usize, records: &mut HashMap<String, J>, bodies: &mut HashMap<String, J>) -> String {
        op_with(name, n, "net.write", records, bodies)
    }
    /// The same, declaring `effect` (a settled read must declare only `net.read`).
    fn op_with(name: &str, n: usize, effect: &str, records: &mut HashMap<String, J>, bodies: &mut HashMap<String, J>) -> String {
        let params: Vec<J> = (0..n).map(|i| json!({ "name": format!("p{i}") })).collect();
        let body = json!({ "kind": "lambda", "params": params, "body": { "kind": "var", "name": name } });
        let bh = crate::hash_artifact_with_kind(&body, crate::ArtifactKind::BodyExpression).unwrap();
        let mut rec = json!({
            "schema_version": "0.2.0", "hash": "fn_".to_string() + &"0".repeat(64), "name_hints": [name],
            "signature": { "type": { "kind": "fn", "params": (0..n).map(|_| json!({ "kind": "builtin", "name": "string" })).collect::<Vec<_>>(),
                                     "result": { "kind": "builtin", "name": "int" } },
                           "refinements": [], "effects": [effect], "capabilities": [], "terminates": "always" },
            "examples": [], "intent_tags": [], "derived_from": J::Null, "supersedes": J::Null, "body_hash": bh });
        let h = crate::hash_artifact_with_kind(&rec, crate::ArtifactKind::FunctionRecord).unwrap();
        rec["hash"] = json!(h.clone());
        records.insert(h.clone(), rec);
        bodies.insert(bh, body);
        h
    }
    fn res(class: &str, key: &str) -> J {
        json!({ "class": class, "key": [{ "kind": "lit", "value": s(key) }] })
    }

    struct Fixture {
        records: HashMap<String, J>,
        bodies: HashMap<String, J>,
        create: String,
        get: String,
        user: String,
    }
    fn fixture() -> Fixture {
        let (mut records, mut bodies) = (HashMap::new(), HashMap::new());
        let create = op("create", 2, &mut records, &mut bodies);
        let get = op("get", 1, &mut records, &mut bodies);
        let user = op("user", 2, &mut records, &mut bodies);
        Fixture { records, bodies, create, get, user }
    }

    /// create(db) -> wait ready -> user(db, LaterJson with the create's link and a secret).
    fn the_plan(f: &Fixture, limit: i64) -> J {
        json!({ "kind": "plan", "schema_version": "0.1.0", "assume": [],
          "steps": [
            { "label": "s1/create", "target": f.create, "args": [s("proj"), s(r#"{"name":"db"}"#)],
              "refinements": [{ "kind": "ensures", "resource": res("db", "db"), "state": "exists" }],
              "outputs": [{ "name": "link", "path": ["selfLink"] }] },
            { "kind": "wait", "label": "wait/db/db", "resource": res("db", "db"), "until": "ready",
              "probe": { "target": f.get, "args": [s("db")] }, "ready_when": { "path": ["state"], "equals": s("RUNNABLE") },
              "interval_seconds": 5, "limit_seconds": limit },
            { "label": "s1/user", "target": f.user,
              "args": [s("db"), { "kind": "variant", "tag": "LaterJson", "payload": s(r#"{"db":"{{s1/create.link}}","password":"{{secret}}"}"#) }],
              "refinements": [{ "kind": "requires", "resource": res("db", "db"), "state": "ready" }] } ],
          "waves": [[0], [1], [2]] })
    }

    /// Three independent creates (a, b, c) in one wave, each with a secret, then nothing else.
    fn wide_plan(f: &Fixture) -> J {
        let step = |sid: &str, name: &str| {
            json!({ "label": format!("{sid}/create"), "target": f.create,
                    "args": [s("proj"), { "kind": "variant", "tag": "LaterJson", "payload": s(&format!(r#"{{"name":"{name}","password":"{{{{secret}}}}"}}"#)) }],
                    "refinements": [{ "kind": "ensures", "resource": res("db", name), "state": "exists" }] })
        };
        json!({ "kind": "plan", "schema_version": "0.1.0", "assume": [],
          "steps": [step("s1", "a"), step("s2", "b"), step("s3", "c")], "waves": [[0, 1, 2]] })
    }

    fn which(body: &J) -> String {
        body.pointer("/body/name").and_then(|n| n.as_str()).unwrap_or("").to_string()
    }

    fn quiet_sleep(_: u64) {}
    fn fixed_secret() -> String {
        "x".to_string()
    }

    #[test]
    fn runs_waves_waits_until_ready_and_threads_outputs_and_secrets() {
        let f = fixture();
        let calls: Arc<Mutex<Vec<(String, Vec<J>, Vec<(String, String)>)>>> = Arc::new(Mutex::new(vec![]));
        let polls = Arc::new(AtomicU64::new(0));
        let (c2, p2) = (calls.clone(), polls.clone());
        let call = move |body: &J, args: &[J], sec: &[(String, String)]| -> Result<J> {
            let w = which(body);
            c2.lock().unwrap().push((w.clone(), args.to_vec(), sec.to_vec()));
            Ok(match w.as_str() {
                "create" => http(200, r#"{"selfLink":"https://x/db"}"#),
                "get" => {
                    if p2.fetch_add(1, Ordering::SeqCst) + 1 < 3 { http(200, r#"{"state":"PENDING_CREATE"}"#) } else { http(200, r#"{"state":"RUNNABLE"}"#) }
                }
                _ => http(200, "{}"),
            })
        };
        let slept = Arc::new(AtomicU64::new(0));
        let s2 = slept.clone();
        let sleep = move |n: u64| {
            s2.fetch_add(n, Ordering::SeqCst);
        };
        let secret = || "TOPSECRET".to_string();
        let w = World::new(&call, &sleep, &secret);
        let rep = run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert_eq!(polls.load(Ordering::SeqCst), 3);
        assert_eq!(slept.load(Ordering::SeqCst), 10, "two intervals of 5s between three polls");
        let calls = calls.lock().unwrap();
        let (_, uargs, usec) = calls.iter().find(|(w, _, _)| w == "user").unwrap();
        let body = uargs[1]["value"].as_str().unwrap();
        assert!(body.contains(r#""db":"https://x/db""#), "{body}");
        assert!(body.contains("{{secret:serving-s1}}") && !body.contains("TOPSECRET"), "the value never enters the args: {body}");
        assert_eq!(usec, &vec![("serving-s1".to_string(), "TOPSECRET".to_string())], "but is in force for the call");
        assert_eq!(rep.outputs["s1/create"]["link"], s("https://x/db"));
    }

    #[test]
    fn a_wait_that_never_sees_ready_times_out_by_name_and_stops_the_run() {
        let f = fixture();
        let call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(if which(body) == "create" { http(200, r#"{"selfLink":"l"}"#) } else { http(200, r#"{"state":"PENDING_CREATE"}"#) })
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let rep = run_plan(&the_plan(&f, 12), &f.records, &f.bodies, false, &w).unwrap();
        assert!(!rep.ok());
        let fail = rep.first_failure().unwrap();
        assert_eq!(fail.label, "wait/db/db");
        assert!(fail.detail.starts_with("wait-timeout"), "{}", fail.detail);
        assert_eq!(rep.steps[2].status, StepStatus::NotStarted, "no later wave starts");
    }

    #[test]
    fn a_failed_call_stops_the_run_and_names_the_step() {
        let f = fixture();
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> { Ok(http(409, r#"{"error":"exists"}"#)) };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let rep = run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &w).unwrap();
        let fail = rep.first_failure().unwrap();
        assert_eq!(fail.label, "s1/create");
        assert!(fail.detail.contains("409"));
        assert_eq!(rep.steps[1].status, StepStatus::NotStarted);
    }

    #[test]
    fn refuses_unsound_plans_and_plans_with_assumptions_before_any_effect() {
        let f = fixture();
        let touched = AtomicBool::new(false);
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            touched.store(true, Ordering::SeqCst);
            Ok(http(200, "{}"))
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        // Drop the wait: the user step's `ready` is then unverifiable.
        let mut p = the_plan(&f, 900);
        p["steps"].as_array_mut().unwrap().remove(1);
        p["waves"] = json!([[0], [1]]);
        assert!(run_plan(&p, &f.records, &f.bodies, false, &w).err().unwrap().to_string().contains("UNVERIFIABLE"));
        let mut p = the_plan(&f, 900);
        p["assume"] = json!([{ "resource": res("net", "n"), "state": "exists" }]);
        assert!(run_plan(&p, &f.records, &f.bodies, false, &w).err().unwrap().to_string().contains("assumptions"));
        assert!(!touched.load(Ordering::SeqCst));
    }

    #[test]
    fn a_missing_output_is_a_named_failure() {
        let f = fixture();
        let call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(if which(body) == "create" { json!({ "kind": "int", "value": 200 }) } else { http(200, r#"{"state":"RUNNABLE"}"#) })
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let rep = run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.first_failure().unwrap().detail.starts_with("output-missing"));
    }

    // ------------------------------------------------------------ credentials rejected (401/403)

    #[test]
    fn a_401_inside_a_wait_fails_at_once_not_at_the_limit() {
        let f = fixture();
        let polls = AtomicU64::new(0);
        let call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            if which(body) == "create" {
                return Ok(http(200, r#"{"selfLink":"l"}"#));
            }
            polls.fetch_add(1, Ordering::SeqCst);
            Ok(http(401, r#"{"error":"unauthenticated"}"#))
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let rep = run_plan(&the_plan(&f, 3600), &f.records, &f.bodies, false, &w).unwrap();
        let fail = rep.first_failure().unwrap();
        assert_eq!(fail.label, "wait/db/db");
        assert!(fail.detail.starts_with("credentials-rejected") && fail.detail.contains("401"), "{}", fail.detail);
        assert_eq!(polls.load(Ordering::SeqCst), 1, "one poll, not a wait to the limit");
    }

    #[test]
    fn a_403_on_an_operation_is_named_credentials_rejected() {
        let f = fixture();
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> { Ok(http(403, r#"{"error":"forbidden"}"#)) };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let rep = run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &w).unwrap();
        let fail = rep.first_failure().unwrap();
        assert_eq!(fail.label, "s1/create");
        assert!(fail.detail.starts_with("credentials-rejected") && fail.detail.contains("403"), "{}", fail.detail);
    }

    // ------------------------------------------------------------ progress events

    #[test]
    fn every_step_reports_its_start_and_end_as_it_happens() {
        let f = fixture();
        let call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(if which(body) == "create" { http(200, r#"{"selfLink":"l"}"#) } else { http(200, r#"{"state":"RUNNABLE"}"#) })
        };
        let events: Mutex<Vec<(String, &'static str)>> = Mutex::new(vec![]);
        let hear = |e: &Event| events.lock().unwrap().push((e.label.clone(), e.phase));
        let mut w = World::new(&call, &quiet_sleep, &fixed_secret);
        w.event = &hear;
        let rep = run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        let ev = events.lock().unwrap().clone();
        assert_eq!(
            ev,
            vec![
                ("s1/create".to_string(), "start"),
                ("s1/create".to_string(), "done"),
                ("wait/db/db".to_string(), "start"),
                ("wait/db/db".to_string(), "done"),
                ("s1/user".to_string(), "start"),
                ("s1/user".to_string(), "done"),
            ]
        );
    }

    #[test]
    fn a_failed_step_reports_failed_with_its_reason() {
        let f = fixture();
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> { Ok(http(409, "{}")) };
        let events: Mutex<Vec<Event>> = Mutex::new(vec![]);
        let hear = |e: &Event| events.lock().unwrap().push(e.clone());
        let mut w = World::new(&call, &quiet_sleep, &fixed_secret);
        w.event = &hear;
        run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &w).unwrap();
        let ev = events.lock().unwrap().clone();
        assert_eq!(ev.len(), 2, "the later waves never start: {ev:?}");
        assert_eq!(ev[1].phase, "failed");
        assert!(ev[1].detail.contains("409"));
    }

    // ------------------------------------------------------------ interruption

    #[test]
    fn an_interrupt_during_a_wait_fails_it_and_starts_nothing_later() {
        let f = fixture();
        let stop = AtomicBool::new(false);
        let call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(if which(body) == "create" { http(200, r#"{"selfLink":"l"}"#) } else { http(200, r#"{"state":"PENDING_CREATE"}"#) })
        };
        // The operator presses Ctrl-C while the wait sleeps.
        let sleep = |_: u64| stop.store(true, Ordering::SeqCst);
        let interrupted = || stop.load(Ordering::SeqCst);
        let mut w = World::new(&call, &sleep, &fixed_secret);
        w.interrupted = &interrupted;
        let rep = run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &w).unwrap();
        assert_eq!(rep.steps[0].status, StepStatus::Done, "the create that ran is recorded as done");
        assert!(rep.steps[1].detail.starts_with("interrupted"), "{}", rep.steps[1].detail);
        assert_eq!(rep.steps[2].status, StepStatus::NotStarted);
    }

    #[test]
    fn an_interrupt_before_a_wave_starts_nothing() {
        let f = fixture();
        let touched = AtomicBool::new(false);
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            touched.store(true, Ordering::SeqCst);
            Ok(http(200, "{}"))
        };
        let interrupted = || true;
        let mut w = World::new(&call, &quiet_sleep, &fixed_secret);
        w.interrupted = &interrupted;
        let rep = run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.steps.iter().all(|s| s.status == StepStatus::NotStarted));
        assert!(!touched.load(Ordering::SeqCst));
    }

    // ------------------------------------------------------------ concurrency

    #[test]
    fn steps_of_a_wave_run_at_the_same_time_up_to_the_limit() {
        let f = fixture();
        let running = AtomicU64::new(0);
        let peak = AtomicU64::new(0);
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(150));
            running.fetch_sub(1, Ordering::SeqCst);
            Ok(http(200, "{}"))
        };
        let mut w = World::new(&call, &quiet_sleep, &fixed_secret);
        w.parallel = 2;
        let rep = run_plan(&wide_plan(&f), &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert_eq!(peak.load(Ordering::SeqCst), 2, "two at once, never three");
        w.parallel = 3;
        peak.store(0, Ordering::SeqCst);
        let t = std::time::Instant::now();
        let rep = run_plan(&wide_plan(&f), &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.ok());
        assert_eq!(peak.load(Ordering::SeqCst), 3);
        assert!(t.elapsed() < std::time::Duration::from_millis(400), "three 150 ms calls overlapped: {:?}", t.elapsed());
    }

    #[test]
    fn concurrent_steps_each_get_their_servings_secret_and_the_init_hook() {
        let f = fixture();
        let seen: Mutex<Vec<(String, String)>> = Mutex::new(vec![]);
        let call = |_: &J, _: &[J], sec: &[(String, String)]| -> Result<J> {
            seen.lock().unwrap().extend(sec.iter().cloned());
            Ok(http(200, "{}"))
        };
        let n = AtomicU64::new(0);
        let secret = || format!("v{}", n.fetch_add(1, Ordering::SeqCst));
        let inits = AtomicU64::new(0);
        let init = || {
            inits.fetch_add(1, Ordering::SeqCst);
        };
        let mut w = World::new(&call, &quiet_sleep, &secret);
        w.parallel = 3;
        w.init_thread = &init;
        let rep = run_plan(&wide_plan(&f), &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.ok());
        let mut names: Vec<String> = seen.lock().unwrap().iter().map(|(k, _)| k.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["serving-s1", "serving-s2", "serving-s3"]);
        let mut values: Vec<String> = seen.lock().unwrap().iter().map(|(_, v)| v.clone()).collect();
        values.sort();
        values.dedup();
        assert_eq!(values.len(), 3, "one secret per serving");
        assert_eq!(inits.load(Ordering::SeqCst), 3, "every worker thread is prepared");
    }

    #[test]
    fn a_failure_in_a_concurrent_wave_lets_its_siblings_finish_and_stops_later_waves() {
        let f = fixture();
        let mut p = wide_plan(&f);
        // A fourth step in a later wave that must not start.
        p["steps"].as_array_mut().unwrap().push(json!({ "label": "s4/create", "target": f.create, "args": [s("proj"), s(r#"{"name":"d"}"#)],
            "refinements": [{ "kind": "ensures", "resource": res("db", "d"), "state": "exists" }] }));
        p["waves"] = json!([[0, 1, 2], [3]]);
        let call = |_: &J, args: &[J], _: &[(String, String)]| -> Result<J> {
            let body = args[1]["value"].as_str().unwrap_or("");
            Ok(if body.contains(r#""name":"b""#) { http(400, "{}") } else { http(200, "{}") })
        };
        let mut w = World::new(&call, &quiet_sleep, &fixed_secret);
        w.parallel = 3;
        let rep = run_plan(&p, &f.records, &f.bodies, false, &w).unwrap();
        assert_eq!(rep.steps[0].status, StepStatus::Done);
        assert!(matches!(rep.steps[1].status, StepStatus::Failed(_)));
        assert_eq!(rep.steps[2].status, StepStatus::Done);
        assert_eq!(rep.steps[3].status, StepStatus::NotStarted);
    }

    // ------------------------------------------------------------ prechecks

    /// One create step with a pre-check on db(db): probe `get`, which must show tier = small.
    fn precheck_plan(f: &Fixture) -> J {
        json!({ "kind": "plan", "schema_version": "0.1.0", "assume": [],
          "steps": [
            { "label": "s1/create", "target": f.create, "args": [s("proj"), s(r#"{"name":"db","tier":"small"}"#)],
              "refinements": [{ "kind": "ensures", "resource": res("db", "db"), "state": "exists" }],
              "outputs": [{ "name": "link", "path": ["selfLink"] }],
              "precheck": [{ "resource": res("db", "db"), "probe": { "target": f.get, "args": [s("db")] },
                             "match": [{ "path": ["tier"], "equals": "small" }] }] } ],
          "waves": [[0]] })
    }

    fn run_precheck(f: &Fixture, get_answer: J) -> (RunReport, Vec<String>) {
        let calls: Mutex<Vec<String>> = Mutex::new(vec![]);
        let call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            let w = which(body);
            calls.lock().unwrap().push(w.clone());
            Ok(if w == "get" { get_answer.clone() } else { http(200, r#"{"selfLink":"https://x/new"}"#) })
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let rep = run_plan(&precheck_plan(f), &f.records, &f.bodies, false, &w).unwrap();
        let c = calls.lock().unwrap().clone();
        (rep, c)
    }

    #[test]
    fn precheck_absent_creates() {
        let f = fixture();
        let (rep, calls) = run_precheck(&f, http(404, r#"{"error":"not found"}"#));
        assert!(rep.ok(), "{:?}", rep.steps);
        assert_eq!(calls, vec!["get".to_string(), "create".into()]);
        assert_eq!(rep.outputs["s1/create"]["link"], s("https://x/new"));
    }

    #[test]
    fn precheck_present_and_matching_skips_and_reads_outputs_from_the_probe() {
        let f = fixture();
        let (rep, calls) = run_precheck(&f, http(200, r#"{"selfLink":"https://x/old","tier":"small","state":"RUNNABLE"}"#));
        assert!(rep.ok(), "{:?}", rep.steps);
        assert_eq!(calls, vec!["get".to_string()], "no create call");
        assert!(rep.steps[0].detail.starts_with("skipped"), "{}", rep.steps[0].detail);
        assert_eq!(rep.outputs["s1/create"]["link"], s("https://x/old"));
    }

    #[test]
    fn precheck_present_and_different_stops_by_name() {
        let f = fixture();
        let (rep, calls) = run_precheck(&f, http(200, r#"{"selfLink":"https://x/old","tier":"large"}"#));
        let fail = rep.first_failure().unwrap();
        assert_eq!(fail.label, "s1/create");
        assert!(fail.detail.starts_with("config-mismatch") && fail.detail.contains("\"large\"") && fail.detail.contains("\"small\""), "{}", fail.detail);
        assert_eq!(calls, vec!["get".to_string()], "never touches the existing resource");
    }

    #[test]
    fn precheck_unobservable_stops_by_name() {
        let f = fixture();
        let (rep, _) = run_precheck(&f, http(500, r#"{"error":"backend"}"#));
        assert!(rep.first_failure().unwrap().detail.starts_with("precheck-unobservable"));
    }

    #[test]
    fn precheck_refused_credentials_stop_as_credentials_rejected() {
        let f = fixture();
        let (rep, calls) = run_precheck(&f, http(403, r#"{"error":"forbidden"}"#));
        assert!(rep.first_failure().unwrap().detail.starts_with("credentials-rejected"));
        assert_eq!(calls, vec!["get".to_string()]);
    }

    // ------------------------------------------------------------ document reads (commons record shapes)

    /// The `Maybe Json` a commons `…getbody` record returns on a 200, in the evaluator's encoding.
    fn just_doc(fields: &[(&str, &str)]) -> J {
        let entries: Vec<J> = fields.iter().map(|(k, v)| json!({ "key": k, "value": { "kind": "variant", "tag": "JStr", "payload": s(v) } })).collect();
        json!({ "kind": "variant", "tag": "Just", "payload": { "kind": "variant", "tag": "JObj", "payload": { "kind": "map", "entries": entries } } })
    }
    fn nothing() -> J {
        json!({ "kind": "variant", "tag": "None" })
    }
    fn int(n: i64) -> J {
        json!({ "kind": "int", "value": n })
    }

    #[test]
    fn a_wait_reads_readiness_from_the_document_when_the_probe_is_status_only() {
        let mut f = fixture();
        let body = op("body", 1, &mut f.records, &mut f.bodies);
        let mut p = the_plan(&f, 900);
        p["steps"][1]["document"] = json!({ "target": body, "args": [s("db")] });
        let reads = AtomicU64::new(0);
        let call = |b: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(match which(b).as_str() {
                "create" | "user" => int(200),
                "get" => int(200),
                "body" => {
                    if reads.fetch_add(1, Ordering::SeqCst) < 2 { just_doc(&[("state", "PENDING_CREATE")]) } else { just_doc(&[("state", "RUNNABLE")]) }
                }
                _ => int(500),
            })
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        // The create's `link` output cannot come from an int answer: drop it for this record shape.
        p["steps"][0].as_object_mut().unwrap().remove("outputs");
        p["steps"][2]["args"][1] = json!({ "kind": "variant", "tag": "LaterJson", "payload": s(r#"{"password":"{{secret}}"}"#) });
        let rep = run_plan(&p, &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert_eq!(reads.load(Ordering::SeqCst), 3, "ready on the third document read");
    }

    #[test]
    fn a_precheck_matches_settings_and_reads_outputs_from_the_document() {
        let mut f = fixture();
        let body = op("body", 1, &mut f.records, &mut f.bodies);
        let mut p = precheck_plan(&f);
        p["steps"][0]["precheck"][0]["document"] = json!({ "target": body, "args": [s("db")] });
        let calls: Mutex<Vec<String>> = Mutex::new(vec![]);
        let call = |b: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            let w = which(b);
            calls.lock().unwrap().push(w.clone());
            Ok(match w.as_str() {
                "get" => int(200),
                "body" => just_doc(&[("tier", "small"), ("selfLink", "https://x/old")]),
                _ => int(200),
            })
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let rep = run_plan(&p, &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert!(rep.steps[0].detail.starts_with("skipped"), "{}", rep.steps[0].detail);
        assert_eq!(rep.outputs["s1/create"]["link"], s("https://x/old"));
        assert_eq!(calls.lock().unwrap().clone(), vec!["get".to_string(), "body".into()], "no create call");
    }

    #[test]
    fn a_resource_seen_through_a_listing_is_absent_when_its_path_is_gone() {
        let mut f = fixture();
        let list = op("list", 1, &mut f.records, &mut f.bodies);
        let del = op("del", 1, &mut f.records, &mut f.bodies);
        let plan = json!({ "kind": "plan", "schema_version": "0.1.0", "assume": [],
            "steps": [
                { "label": "s1/conn-delete", "target": del, "args": [s("net")],
                  "refinements": [{ "kind": "ensures", "resource": res("psa-connection", "net"), "state": "absent" }] },
                { "kind": "wait", "label": "wait/psa-connection/net", "resource": res("psa-connection", "net"), "until": "absent",
                  "probe": { "target": list, "args": [s("net")] }, "exists_when": { "path": ["connections", "0"] },
                  "interval_seconds": 5, "limit_seconds": 60 } ],
            "waves": [[0], [1]] });
        let polls = AtomicU64::new(0);
        let call = |b: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(match which(b).as_str() {
                "del" => int(200),
                "list" => {
                    if polls.fetch_add(1, Ordering::SeqCst) < 1 {
                        json!({ "kind": "variant", "tag": "Just", "payload": s(r#"{"connections":[{"peering":"servicenetworking-googleapis-com"}]}"#) })
                    } else {
                        json!({ "kind": "variant", "tag": "Just", "payload": s("{}") })
                    }
                }
                _ => int(500),
            })
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let rep = run_plan(&plan, &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert_eq!(polls.load(Ordering::SeqCst), 2, "absent once the listing no longer shows it");
    }

    // ------------------------------------------------------------ settled reads (2026-12-16)

    /// The document-readiness plan with a settled read: ready only when `items` is absent from
    /// the operations list.
    fn settled_plan(f: &mut Fixture, limit: i64, effect: &str) -> J {
        let body = op("body", 1, &mut f.records, &mut f.bodies);
        let ops = op_with("ops", 1, effect, &mut f.records, &mut f.bodies);
        let mut p = the_plan(f, limit);
        p["steps"][1]["document"] = json!({ "target": body, "args": [s("db")] });
        p["steps"][1]["settled"] = json!({ "target": ops, "args": [s("targetLink = \"https://x/db\" AND status != DONE")], "absent": ["items"] });
        p["steps"][0].as_object_mut().unwrap().remove("outputs");
        p["steps"][2]["args"][1] = json!({ "kind": "variant", "tag": "LaterJson", "payload": s(r#"{"password":"{{secret}}"}"#) });
        p
    }

    #[test]
    fn a_wait_stays_short_of_ready_while_work_still_runs_against_the_resource() {
        let mut f = fixture();
        let p = settled_plan(&mut f, 900, "net.read");
        let reads = AtomicU64::new(0);
        let call = |b: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(match which(b).as_str() {
                // The document reads ready at once, as a Compute Engine network does mid-insert.
                "body" => just_doc(&[("state", "RUNNABLE")]),
                "ops" => {
                    if reads.fetch_add(1, Ordering::SeqCst) < 2 {
                        json!({ "kind": "variant", "tag": "Just", "payload": s(r#"{"items":[{"status":"RUNNING"}]}"#) })
                    } else {
                        json!({ "kind": "variant", "tag": "Just", "payload": s("{}") })
                    }
                }
                _ => int(200),
            })
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let rep = run_plan(&p, &f.records, &f.bodies, false, &w).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert_eq!(reads.load(Ordering::SeqCst), 3, "ready on the third operations read, when `items` is gone");
        assert!(rep.steps[1].detail.contains("after 3 poll(s)"), "{}", rep.steps[1].detail);
    }

    #[test]
    fn a_settled_read_answering_none_is_not_settled() {
        let mut f = fixture();
        let p = settled_plan(&mut f, 12, "net.read");
        let call = |b: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(match which(b).as_str() {
                "body" => just_doc(&[("state", "RUNNABLE")]),
                "ops" => nothing(),
                _ => int(200),
            })
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let rep = run_plan(&p, &f.records, &f.bodies, false, &w).unwrap();
        let fail = rep.first_failure().unwrap();
        assert!(fail.detail.starts_with("wait-timeout") && fail.detail.contains("observed exists"), "{}", fail.detail);
    }

    #[test]
    fn the_check_refuses_a_settled_read_that_writes_or_names_no_path() {
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> { Ok(int(200)) };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        let mut f = fixture();
        let p = settled_plan(&mut f, 900, "net.write");
        let e = run_plan(&p, &f.records, &f.bodies, false, &w).err().unwrap().to_string();
        assert!(e.contains("a settled read must only read"), "{e}");
        let mut f = fixture();
        let mut p = settled_plan(&mut f, 900, "net.read");
        p["steps"][1]["settled"]["absent"] = json!([]);
        let e = run_plan(&p, &f.records, &f.bodies, false, &w).err().unwrap().to_string();
        assert!(e.contains("needs `absent`"), "{e}");
    }

    #[test]
    fn a_document_probe_answering_none_is_no_observation() {
        assert_eq!(crate::plan::observe_with(&nothing(), None, None).unwrap(), (0, None));
        assert_eq!(crate::plan::observe_with(&just_doc(&[("state", "READY")]), None, None).unwrap().1, Some("exists"));
    }

    #[test]
    fn os_secrets_are_32_alphanumerics_and_differ() {
        let (a, b) = (os_secret(), os_secret());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, b);
    }

    // ------------------------------------------------------------ retries (2026-12-17)

    fn sent_blip() -> anyhow::Error {
        anyhow::Error::new(crate::interp::TransientNetwork { sent: true, message: "reading response: connection reset".into() })
    }

    fn one_step(step: J) -> J {
        json!({ "kind": "plan", "schema_version": "0.1.0", "assume": [], "steps": [step], "waves": [[0]] })
    }

    fn events_world<'a>(call: &'a (dyn Fn(&J, &[J], &[(String, String)]) -> Result<J> + Sync), events: &'a (dyn Fn(&Event) + Sync)) -> World<'a> {
        World { call, sleep: &quiet_sleep, secret: &fixed_secret, event: events, interrupted: &never_interrupted, init_thread: &no_init, parallel: 1 }
    }

    #[test]
    fn a_create_cut_off_after_sending_checks_again_and_skips_what_it_made() {
        let f = fixture();
        let creates = AtomicU64::new(0);
        let gets = AtomicU64::new(0);
        let call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            match which(body).as_str() {
                "create" => {
                    creates.fetch_add(1, Ordering::SeqCst);
                    Err(sent_blip())
                }
                // Absent before the first attempt; present (made by it) on the check before the second.
                _ => Ok(if gets.fetch_add(1, Ordering::SeqCst) == 0 { http(404, "{}") } else { http(200, r#"{"selfLink":"l"}"#) }),
            }
        };
        let seen: Mutex<Vec<Event>> = Mutex::new(vec![]);
        let ev = |e: &Event| seen.lock().unwrap().push(e.clone());
        let step = json!({ "label": "s1/create", "target": f.create, "args": [s("proj"), s("{}")],
            "refinements": [{ "kind": "ensures", "resource": res("db", "db"), "state": "exists" }],
            "precheck": [{ "resource": res("db", "db"), "probe": { "target": f.get, "args": [s("db")] } }] });
        let rep = run_plan(&one_step(step), &f.records, &f.bodies, false, &events_world(&call, &ev)).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert_eq!(creates.load(Ordering::SeqCst), 1, "the create is not sent twice");
        assert!(rep.steps[0].detail.contains("an earlier attempt made it"), "{}", rep.steps[0].detail);
        assert!(seen.lock().unwrap().iter().any(|e| e.phase == "retry" && e.detail.contains("attempt 1/5")), "the retry is reported");
    }

    #[test]
    fn a_write_with_no_precheck_is_not_repeated_after_sending() {
        let f = fixture();
        let n = AtomicU64::new(0);
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            n.fetch_add(1, Ordering::SeqCst);
            Err(sent_blip())
        };
        let step = json!({ "label": "s1/user", "target": f.user, "args": [s("db"), s("{}")], "refinements": [] });
        let rep = run_plan(&one_step(step), &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(!rep.ok());
        assert_eq!(n.load(Ordering::SeqCst), 1, "its effect on a repeat is unknown");
        assert!(rep.steps[0].detail.contains("connection reset"), "{}", rep.steps[0].detail);
    }

    #[test]
    fn an_idempotent_write_is_repeated_after_a_503_and_a_400_is_not() {
        let f = fixture();
        let n = AtomicU64::new(0);
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(if n.fetch_add(1, Ordering::SeqCst) == 0 { http(503, "{}") } else { http(200, "{}") })
        };
        let step = json!({ "label": "s1/policy", "target": f.user, "args": [s("db"), s("{}")], "refinements": [], "idempotent": true });
        let rep = run_plan(&one_step(step.clone()), &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert!(rep.steps[0].detail.contains("answered 200 (attempt 2)"), "{}", rep.steps[0].detail);

        let m = AtomicU64::new(0);
        let bad = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            m.fetch_add(1, Ordering::SeqCst);
            Ok(http(400, "{}"))
        };
        let rep = run_plan(&one_step(step), &f.records, &f.bodies, false, &World::new(&bad, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(!rep.ok());
        assert_eq!(m.load(Ordering::SeqCst), 1, "an answer, not a blip");
    }

    #[test]
    fn a_repeated_delete_that_answers_404_counts_as_done() {
        let f = fixture();
        let n = AtomicU64::new(0);
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            if n.fetch_add(1, Ordering::SeqCst) == 0 { Err(sent_blip()) } else { Ok(http(404, "{}")) }
        };
        let step = json!({ "label": "s1/delete", "target": f.get, "args": [s("db")],
            "refinements": [{ "kind": "ensures", "resource": res("db", "db"), "state": "absent" }] });
        let rep = run_plan(&one_step(step), &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert!(rep.steps[0].detail.contains("already absent"), "{}", rep.steps[0].detail);
    }

    #[test]
    fn a_read_the_transport_already_retried_is_not_retried_again() {
        let f = fixture();
        let n = AtomicU64::new(0);
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            n.fetch_add(1, Ordering::SeqCst);
            Err(anyhow::Error::new(crate::interp::TransientNetwork { sent: false, message: "connect: timed out (after 5 attempts)".into() }))
        };
        let w = World::new(&call, &quiet_sleep, &fixed_secret);
        assert!(read_retrying(&w, 0, "x", &json!({}), &[]).is_err());
        assert_eq!(n.load(Ordering::SeqCst), 1);
        let _ = f;
    }

    #[test]
    fn five_failures_in_a_row_stand_with_the_attempts_shown() {
        let f = fixture();
        let n = AtomicU64::new(0);
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            n.fetch_add(1, Ordering::SeqCst);
            Ok(http(503, "{}"))
        };
        let step = json!({ "label": "s1/policy", "target": f.user, "args": [s("db"), s("{}")], "refinements": [], "idempotent": true });
        let rep = run_plan(&one_step(step), &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(!rep.ok());
        assert_eq!(n.load(Ordering::SeqCst), 5);
        assert!(rep.steps[0].detail.contains("answered 503 (attempt 5)"), "{}", rep.steps[0].detail);
    }

    #[test]
    fn a_wait_poll_the_network_drops_is_a_poll_with_no_answer() {
        let f = fixture();
        let n = AtomicU64::new(0);
        // The first poll fails all five of its reads; the next poll answers ready.
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            if n.fetch_add(1, Ordering::SeqCst) < 5 { Err(sent_blip()) } else { Ok(http(200, r#"{"state":"RUNNABLE"}"#)) }
        };
        let seen: Mutex<Vec<Event>> = Mutex::new(vec![]);
        let ev = |e: &Event| seen.lock().unwrap().push(e.clone());
        let step = json!({ "kind": "wait", "label": "wait/db/db", "resource": res("db", "db"), "until": "ready",
            "probe": { "target": f.get, "args": [s("db")] }, "ready_when": { "path": ["state"], "equals": s("RUNNABLE") },
            "interval_seconds": 5, "limit_seconds": 60 });
        let mut plan = one_step(step);
        plan["assume"] = json!([{ "resource": res("db", "db"), "state": "exists" }]);
        let rep = run_plan(&plan, &f.records, &f.bodies, true, &events_world(&call, &ev)).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert!(rep.steps[0].detail.contains("after 2 poll(s)"), "{}", rep.steps[0].detail);
        assert!(seen.lock().unwrap().iter().any(|e| e.detail.contains("had no answer")), "reported");
    }

    #[test]
    fn a_base64_secret_placeholder_names_the_servings_secret_with_the_encoding() {
        let mut uses = false;
        let a = json!({ "kind": "variant", "tag": "LaterJson", "payload": s(r#"{"payload":{"data":"{{secret|base64}}"}}"#) });
        let out = render_arg(&a, "s12/secret-version", &BTreeMap::new(), &mut uses).unwrap();
        assert!(uses);
        assert_eq!(out, s(r#"{"payload":{"data":"{{secret:serving-s12|base64}}"}}"#));
    }

    // ------------------------------------------------------------ IAM bindings (2026-12-17)

    fn policy_step(f: &Fixture, action: &str) -> J {
        json!({ "label": "s14/bind", "target": f.user, "args": [s("proj"), { "kind": "variant", "tag": "LaterJson", "payload": s("{{policy-edit}}") }],
                "refinements": [{ "kind": "ensures", "resource": res("project-binding", "x"), "state": if action == "add" { "exists" } else { "absent" } }],
                "policy_edit": { "read": { "target": f.get, "args": [s("proj")] }, "action": action,
                                 "role": s("roles/owner"), "member": s("serviceAccount:a@p") } })
    }

    fn just(doc: &J) -> J {
        json!({ "kind": "variant", "tag": "Just", "payload": s(&doc.to_string()) })
    }

    #[test]
    fn adding_a_binding_keeps_every_other_binding_and_the_etag() {
        let f = fixture();
        let written: Mutex<Vec<J>> = Mutex::new(vec![]);
        let call = |body: &J, args: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(match which(body).as_str() {
                "get" => just(&json!({ "version": 1, "etag": "E1", "bindings": [
                    { "role": "roles/viewer", "members": ["user:x@y"] },
                    { "role": "roles/owner", "members": ["user:o@y"], "condition": { "expression": "true" } } ] })),
                _ => {
                    written.lock().unwrap().push(serde_json::from_str(args[1]["value"].as_str().unwrap()).unwrap());
                    http(200, "{}")
                }
            })
        };
        let rep = run_plan(&one_step(policy_step(&f, "add")), &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        let w = written.lock().unwrap();
        let p = &w[0]["policy"];
        assert_eq!(p["etag"], "E1");
        assert_eq!(p["bindings"].as_array().unwrap().len(), 3, "viewer and the conditional owner stay; a plain owner binding is added: {p}");
        assert!(crate::plan::policy_holds(p, "roles/owner", "serviceAccount:a@p"));
        assert!(crate::plan::policy_holds(p, "roles/viewer", "user:x@y"));
    }

    #[test]
    fn a_member_already_holding_the_role_is_not_written_again() {
        let f = fixture();
        let writes = AtomicU64::new(0);
        let call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(match which(body).as_str() {
                "get" => just(&json!({ "etag": "E", "bindings": [{ "role": "roles/owner", "members": ["serviceAccount:a@p"] }] })),
                _ => {
                    writes.fetch_add(1, Ordering::SeqCst);
                    http(200, "{}")
                }
            })
        };
        let rep = run_plan(&one_step(policy_step(&f, "add")), &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.ok());
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        assert!(rep.steps[0].detail.contains("already holds it"), "{}", rep.steps[0].detail);
    }

    #[test]
    fn a_write_that_loses_to_a_concurrent_change_reads_again() {
        let f = fixture();
        let reads = AtomicU64::new(0);
        let written: Mutex<Vec<J>> = Mutex::new(vec![]);
        let call = |body: &J, args: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(match which(body).as_str() {
                "get" => {
                    // The second read sees someone else's new binding and a new etag.
                    let n = reads.fetch_add(1, Ordering::SeqCst);
                    if n == 0 { just(&json!({ "etag": "E1", "bindings": [] })) }
                    else { just(&json!({ "etag": "E2", "bindings": [{ "role": "roles/editor", "members": ["user:z@y"] }] })) }
                }
                _ => {
                    let b: J = serde_json::from_str(args[1]["value"].as_str().unwrap()).unwrap();
                    let stale = b["policy"]["etag"] == "E1";
                    written.lock().unwrap().push(b);
                    if stale { http(409, "{}") } else { http(200, "{}") }
                }
            })
        };
        let rep = run_plan(&one_step(policy_step(&f, "add")), &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        let w = written.lock().unwrap();
        assert_eq!(w.len(), 2);
        assert!(crate::plan::policy_holds(&w[1]["policy"], "roles/editor", "user:z@y"), "the other writer's binding survives");
        assert!(rep.steps[0].detail.contains("(attempt 2)"), "{}", rep.steps[0].detail);
    }

    #[test]
    fn removing_a_binding_takes_out_only_that_member() {
        let f = fixture();
        let written: Mutex<Vec<J>> = Mutex::new(vec![]);
        let call = |body: &J, args: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(match which(body).as_str() {
                "get" => just(&json!({ "etag": "E", "bindings": [
                    { "role": "roles/owner", "members": ["serviceAccount:a@p", "user:o@y"] },
                    { "role": "roles/viewer", "members": ["serviceAccount:a@p"] } ] })),
                _ => {
                    written.lock().unwrap().push(serde_json::from_str(args[1]["value"].as_str().unwrap()).unwrap());
                    http(200, "{}")
                }
            })
        };
        let rep = run_plan(&one_step(policy_step(&f, "remove")), &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        let p = &written.lock().unwrap()[0]["policy"];
        assert!(!crate::plan::policy_holds(p, "roles/owner", "serviceAccount:a@p"));
        assert!(crate::plan::policy_holds(p, "roles/owner", "user:o@y"));
        assert!(crate::plan::policy_holds(p, "roles/viewer", "serviceAccount:a@p"), "the same member in another role stays");
    }

    #[test]
    fn a_conditional_binding_does_not_count_as_holding_the_role() {
        let doc = json!({ "bindings": [{ "role": "roles/owner", "members": ["user:a@b"], "condition": { "expression": "false" } }] });
        assert!(!crate::plan::policy_holds(&doc, "roles/owner", "user:a@b"));
        assert_eq!(crate::plan::observe_member(&just(&doc), "roles/owner", "user:a@b").1, Some("absent"));
        let doc = json!({ "bindings": [{ "role": "roles/owner", "members": ["user:a@b"] }] });
        assert_eq!(crate::plan::observe_member(&just(&doc), "roles/owner", "user:a@b").1, Some("ready"));
    }

    #[test]
    fn a_secret_kept_by_one_step_and_made_anew_by_another_stops_the_run() {
        let f = fixture();
        // Step 1 stores the secret and already stands (skipped); step 2 would use a fresh one.
        let call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(if which(body) == "get" { http(200, "{}") } else { http(200, "{}") })
        };
        let store = json!({ "label": "s1/store", "target": f.create, "args": [s("p"), { "kind": "variant", "tag": "LaterJson", "payload": s(r#"{"data":"{{secret}}"}"#) }],
            "refinements": [{ "kind": "ensures", "resource": res("db", "stored"), "state": "exists" }],
            "precheck": [{ "resource": res("db", "stored"), "probe": { "target": f.get, "args": [s("stored")] } }] });
        let usee = json!({ "label": "s1/use", "target": f.user, "args": [s("db"), { "kind": "variant", "tag": "LaterJson", "payload": s(r#"{"pw":"{{secret}}"}"#) }],
            "refinements": [] });
        let plan = json!({ "kind": "plan", "schema_version": "0.1.0", "assume": [], "steps": [store, usee], "waves": [[0], [1]] });
        let rep = run_plan(&plan, &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(!rep.ok());
        assert!(rep.first_failure().unwrap().detail.starts_with("secret-split"), "{:?}", rep.steps);
    }

    #[test]
    fn a_secret_output_reaches_the_call_but_never_the_report() {
        let f = fixture();
        let seen: Mutex<Vec<(Vec<J>, Vec<(String, String)>)>> = Mutex::new(vec![]);
        let call = |body: &J, args: &[J], sec: &[(String, String)]| -> Result<J> {
            Ok(match which(body).as_str() {
                "get" => http(200, r#"{"payload":{"data":"S0VZ"}}"#),
                _ => {
                    seen.lock().unwrap().push((args.to_vec(), sec.to_vec()));
                    http(200, "{}")
                }
            })
        };
        let read = json!({ "label": "s1/read", "target": f.get, "args": [s("k")], "refinements": [],
                           "outputs": [{ "name": "key", "path": ["payload", "data"], "secret": true }] });
        let write = json!({ "label": "s1/write", "target": f.user,
                            "args": [s("db"), { "kind": "variant", "tag": "LaterJson", "payload": s(r#"{"data":{"k":"{{s1/read.key}}"}}"#) }],
                            "refinements": [] });
        let plan = json!({ "kind": "plan", "schema_version": "0.1.0", "assume": [], "steps": [read, write], "waves": [[0], [1]] });
        let rep = run_plan(&plan, &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        let seen = seen.lock().unwrap();
        let body = seen[0].0[1]["value"].as_str().unwrap();
        assert!(body.contains("{{secret:output-s1/read.key}}") && !body.contains("S0VZ"), "{body}");
        assert_eq!(seen[0].1, vec![("output-s1/read.key".to_string(), "S0VZ".to_string())]);
        assert!(!rep.outputs.contains_key("s1/read"), "{:?}", rep.outputs);
    }

    #[test]
    fn a_status_the_class_declares_absent_ends_a_wait_for_absence() {
        let f = fixture();
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> { Ok(http(403, "{}")) };
        let step = json!({ "kind": "wait", "label": "wait/db/db/absent", "resource": res("db", "db"), "until": "absent",
            "probe": { "target": f.get, "args": [s("db")] }, "absent_on": [403], "interval_seconds": 5, "limit_seconds": 60 });
        let mut plan = one_step(step.clone());
        plan["assume"] = json!([{ "resource": res("db", "db"), "state": "exists" }]);
        let rep = run_plan(&plan, &f.records, &f.bodies, true, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        // Without the declaration a 403 is refused credentials.
        let mut bare = step;
        bare.as_object_mut().unwrap().remove("absent_on");
        let mut plan = one_step(bare);
        plan["assume"] = json!([{ "resource": res("db", "db"), "state": "exists" }]);
        let rep = run_plan(&plan, &f.records, &f.bodies, true, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.first_failure().unwrap().detail.contains("credentials"), "{:?}", rep.steps);
    }

    #[test]
    fn a_status_the_class_declares_absent_is_refused_credentials_in_a_wait_for_ready() {
        let f = fixture();
        let polls = AtomicU64::new(0);
        let call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            polls.fetch_add(1, Ordering::SeqCst);
            Ok(http(403, "{}"))
        };
        let step = json!({ "kind": "wait", "label": "wait/db/db", "resource": res("db", "db"), "until": "ready",
            "probe": { "target": f.get, "args": [s("db")] }, "ready_when": { "path": ["state"], "equals": s("RUNNABLE") },
            "absent_on": [403], "interval_seconds": 5, "limit_seconds": 600 });
        let mut plan = one_step(step);
        plan["assume"] = json!([{ "resource": res("db", "db"), "state": "exists" }]);
        let rep = run_plan(&plan, &f.records, &f.bodies, true, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.first_failure().unwrap().detail.contains("credentials"), "{:?}", rep.steps);
        assert_eq!(polls.load(Ordering::SeqCst), 1, "failed on the first answer, not at the limit");
    }

    #[test]
    fn a_create_answering_409_while_absent_is_tried_again_and_skipped_once_it_stands() {
        let f = fixture();
        let creates = AtomicU64::new(0);
        let gets = AtomicU64::new(0);
        let call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(match which(body).as_str() {
                "create" => {
                    // Busy twice (another operation in progress), then accepted.
                    if creates.fetch_add(1, Ordering::SeqCst) < 2 { http(409, "{}") } else { http(200, "{}") }
                }
                _ => {
                    gets.fetch_add(1, Ordering::SeqCst);
                    http(404, "{}")
                }
            })
        };
        let step = json!({ "label": "s1/create", "target": f.create, "args": [s("proj"), s("{}")],
            "refinements": [{ "kind": "ensures", "resource": res("db", "db"), "state": "exists" }],
            "precheck": [{ "resource": res("db", "db"), "probe": { "target": f.get, "args": [s("db")] } }] });
        let rep = run_plan(&one_step(step), &f.records, &f.bodies, false, &World::new(&call, &quiet_sleep, &fixed_secret)).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert_eq!(creates.load(Ordering::SeqCst), 3);
        assert_eq!(gets.load(Ordering::SeqCst), 3, "the pre-check runs before every attempt");
    }
}

