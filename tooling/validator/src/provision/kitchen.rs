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

use crate::plan::{observe, Readiness};
use anyhow::{anyhow, Result};
use serde_json::{json, Value as J};
use std::collections::BTreeMap;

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
/// the `{{secret:NAME}}` values in force for it); `sleep(seconds)` paces a wait.
pub struct World<'a> {
    pub call: &'a mut dyn FnMut(&J, &[J], &[(String, String)]) -> Result<J>,
    pub sleep: &'a mut dyn FnMut(u64),
    pub secret: &'a mut dyn FnMut() -> String,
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
        Some("Later") => lookup(a.pointer("/payload/value").and_then(|v| v.as_str()).unwrap_or("")),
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
                if inner == "secret" {
                    *uses_secret = true;
                    out.push_str(&format!("{{{{secret:{}}}}}", secret_name(label)));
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
    world: &mut World,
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
    let mut secrets: BTreeMap<String, String> = BTreeMap::new();

    for wave in waves {
        for i in wave {
            let step = &steps[i];
            let l = label(i);
            let result = if step.get("kind").and_then(|k| k.as_str()) == Some("wait") {
                run_wait(step, &l, &records, &bodies, world)
            } else {
                run_op(step, &l, &records, &bodies, &outputs, &mut secrets, world)
            };
            match result {
                Ok((detail, outs)) => {
                    if !outs.is_empty() {
                        outputs.insert(l.clone(), outs);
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

fn run_op(
    step: &J,
    l: &str,
    records: &BTreeMap<String, J>,
    bodies: &BTreeMap<String, J>,
    outputs: &BTreeMap<String, BTreeMap<String, J>>,
    secrets: &mut BTreeMap<String, String>,
    world: &mut World,
) -> Result<(String, BTreeMap<String, J>)> {
    let target = step.get("target").and_then(|t| t.as_str()).ok_or_else(|| anyhow!("{l}: no target"))?;
    let (name, body) = resolve_body(target, records, bodies)?;
    if let Some(found) = precheck(step, l, records, bodies, world)? {
        let outs = read_outputs(step, l, &name, Some(&found.1), " (skipped: read from the probe)")?;
        return Ok((format!("skipped — {} exists and matches", found.0), outs));
    }
    let mut uses_secret = false;
    let args = step
        .get("args")
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|a| render_arg(a, l, outputs, &mut uses_secret))
        .collect::<Result<Vec<J>>>()?;
    let mut in_force = Vec::new();
    if uses_secret {
        let n = secret_name(l);
        let v = secrets.entry(n.clone()).or_insert_with(|| (world.secret)()).clone();
        in_force.push((n, v));
    }
    let result = (world.call)(body, &args, &in_force)?;
    let (status, ok, doc) = decode_result(&result);
    let shown = status.map(|s| s.to_string()).unwrap_or_else(|| "a value".into());
    if !ok {
        return Err(anyhow!("step-failed: {l} ({name}) answered {shown}"));
    }
    let outs = read_outputs(step, l, &name, doc.as_ref(), "")?;
    Ok((format!("{name} answered {shown}"), outs))
}

/// A step's declared outputs, read from a JSON document (the call's response, or the probe's
/// answer for a skipped step).
fn read_outputs(step: &J, l: &str, name: &str, doc: Option<&J>, note: &str) -> Result<BTreeMap<String, J>> {
    let mut outs = BTreeMap::new();
    for o in step.get("outputs").and_then(|o| o.as_array()).cloned().unwrap_or_default() {
        let oname = o.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let path = o.get("path").and_then(|p| p.as_array()).cloned().unwrap_or_default();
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
fn precheck(step: &J, l: &str, records: &BTreeMap<String, J>, bodies: &BTreeMap<String, J>, world: &mut World) -> Result<Option<(String, J)>> {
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
        let result = (world.call)(pbody, &args, &[])?;
        let (status, seen) = observe(&result, None)?;
        match seen {
            Some("absent") => absent.push(what),
            Some(_) => {
                let doc = decode_result(&result).2.unwrap_or(J::Null);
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

fn run_wait(step: &J, l: &str, records: &BTreeMap<String, J>, bodies: &BTreeMap<String, J>, world: &mut World) -> Result<(String, BTreeMap<String, J>)> {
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
    loop {
        polls += 1;
        let result = (world.call)(body, &args, &[])?;
        let (status, observed) = observe(&result, readiness.as_ref())?;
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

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
        let params: Vec<J> = (0..n).map(|i| json!({ "name": format!("p{i}") })).collect();
        let body = json!({ "kind": "lambda", "params": params, "body": { "kind": "var", "name": name } });
        let bh = crate::hash_artifact_with_kind(&body, crate::ArtifactKind::BodyExpression).unwrap();
        let mut rec = json!({
            "schema_version": "0.2.0", "hash": "fn_".to_string() + &"0".repeat(64), "name_hints": [name],
            "signature": { "type": { "kind": "fn", "params": (0..n).map(|_| json!({ "kind": "builtin", "name": "string" })).collect::<Vec<_>>(),
                                     "result": { "kind": "builtin", "name": "int" } },
                           "refinements": [], "effects": ["net.write"], "capabilities": [], "terminates": "always" },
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

    fn which(body: &J) -> String {
        body.pointer("/body/name").and_then(|n| n.as_str()).unwrap_or("").to_string()
    }

    #[test]
    fn runs_waves_waits_until_ready_and_threads_outputs_and_secrets() {
        let f = fixture();
        let calls: Rc<RefCell<Vec<(String, Vec<J>, Vec<(String, String)>)>>> = Rc::new(RefCell::new(vec![]));
        let polls = Rc::new(RefCell::new(0));
        let (c2, p2) = (calls.clone(), polls.clone());
        let mut call = move |body: &J, args: &[J], sec: &[(String, String)]| -> Result<J> {
            let w = which(body);
            c2.borrow_mut().push((w.clone(), args.to_vec(), sec.to_vec()));
            Ok(match w.as_str() {
                "create" => http(200, r#"{"selfLink":"https://x/db"}"#),
                "get" => {
                    *p2.borrow_mut() += 1;
                    if *p2.borrow() < 3 { http(200, r#"{"state":"PENDING_CREATE"}"#) } else { http(200, r#"{"state":"RUNNABLE"}"#) }
                }
                _ => http(200, "{}"),
            })
        };
        let slept = Rc::new(RefCell::new(0u64));
        let s2 = slept.clone();
        let mut sleep = move |n: u64| *s2.borrow_mut() += n;
        let mut secret = || "TOPSECRET".to_string();
        let mut w = World { call: &mut call, sleep: &mut sleep, secret: &mut secret };
        let rep = run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &mut w).unwrap();
        assert!(rep.ok(), "{:?}", rep.steps);
        assert_eq!(*polls.borrow(), 3);
        assert_eq!(*slept.borrow(), 10, "two intervals of 5s between three polls");
        let calls = calls.borrow();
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
        let mut call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(if which(body) == "create" { http(200, r#"{"selfLink":"l"}"#) } else { http(200, r#"{"state":"PENDING_CREATE"}"#) })
        };
        let mut sleep = |_: u64| {};
        let mut secret = || "x".to_string();
        let mut w = World { call: &mut call, sleep: &mut sleep, secret: &mut secret };
        let rep = run_plan(&the_plan(&f, 12), &f.records, &f.bodies, false, &mut w).unwrap();
        assert!(!rep.ok());
        let fail = rep.first_failure().unwrap();
        assert_eq!(fail.label, "wait/db/db");
        assert!(fail.detail.starts_with("wait-timeout"), "{}", fail.detail);
        assert_eq!(rep.steps[2].status, StepStatus::NotStarted, "no later wave starts");
    }

    #[test]
    fn a_failed_call_stops_the_run_and_names_the_step() {
        let f = fixture();
        let mut call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> { Ok(http(409, r#"{"error":"exists"}"#)) };
        let mut sleep = |_: u64| {};
        let mut secret = || "x".to_string();
        let mut w = World { call: &mut call, sleep: &mut sleep, secret: &mut secret };
        let rep = run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &mut w).unwrap();
        let fail = rep.first_failure().unwrap();
        assert_eq!(fail.label, "s1/create");
        assert!(fail.detail.contains("409"));
        assert_eq!(rep.steps[1].status, StepStatus::NotStarted);
    }

    #[test]
    fn refuses_unsound_plans_and_plans_with_assumptions_before_any_effect() {
        let f = fixture();
        let mut touched = false;
        let mut call = |_: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            touched = true;
            Ok(http(200, "{}"))
        };
        let mut sleep = |_: u64| {};
        let mut secret = || "x".to_string();
        let mut w = World { call: &mut call, sleep: &mut sleep, secret: &mut secret };
        // Drop the wait: the user step's `ready` is then unverifiable.
        let mut p = the_plan(&f, 900);
        p["steps"].as_array_mut().unwrap().remove(1);
        p["waves"] = json!([[0], [1]]);
        assert!(run_plan(&p, &f.records, &f.bodies, false, &mut w).err().unwrap().to_string().contains("UNVERIFIABLE"));
        let mut p = the_plan(&f, 900);
        p["assume"] = json!([{ "resource": res("net", "n"), "state": "exists" }]);
        assert!(run_plan(&p, &f.records, &f.bodies, false, &mut w).err().unwrap().to_string().contains("assumptions"));
        drop(w);
        assert!(!touched);
    }

    #[test]
    fn a_missing_output_is_a_named_failure() {
        let f = fixture();
        let mut call = |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            Ok(if which(body) == "create" { json!({ "kind": "int", "value": 200 }) } else { http(200, r#"{"state":"RUNNABLE"}"#) })
        };
        let mut sleep = |_: u64| {};
        let mut secret = || "x".to_string();
        let mut w = World { call: &mut call, sleep: &mut sleep, secret: &mut secret };
        let rep = run_plan(&the_plan(&f, 900), &f.records, &f.bodies, false, &mut w).unwrap();
        assert!(rep.first_failure().unwrap().detail.starts_with("output-missing"));
    }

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
        let calls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(vec![]));
        let c2 = calls.clone();
        let mut call = move |body: &J, _: &[J], _: &[(String, String)]| -> Result<J> {
            let w = which(body);
            c2.borrow_mut().push(w.clone());
            Ok(if w == "get" { get_answer.clone() } else { http(200, r#"{"selfLink":"https://x/new"}"#) })
        };
        let mut sleep = |_: u64| {};
        let mut secret = || "x".to_string();
        let mut w = World { call: &mut call, sleep: &mut sleep, secret: &mut secret };
        let rep = run_plan(&precheck_plan(f), &f.records, &f.bodies, false, &mut w).unwrap();
        drop(w);
        let c = calls.borrow().clone();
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
        let (rep, _) = run_precheck(&f, http(403, r#"{"error":"forbidden"}"#));
        assert!(rep.first_failure().unwrap().detail.starts_with("precheck-unobservable"));
    }

    #[test]
    fn os_secrets_are_32_alphanumerics_and_differ() {
        let (a, b) = (os_secret(), os_secret());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, b);
    }
}
