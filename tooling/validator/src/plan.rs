//! World-state plan checking (spec/world-state.md — evolution/gcp-sdk-poc open question 4).
//!
//! An effectful record's real contract is about the WORLD: `put_item` ensures `item(name)`
//! exists, `delete_item` ensures it is absent, a cloud operation requires a VPC and guarantees a
//! subnet. Those contracts are `requires`/`ensures` refinements over an abstract resource
//! (function-record.v0.2.schema.json `$defs/world_refinement`), and this module discharges them
//! for a PLAN — a sequence of concrete applications — by symbolic execution over a ground-resource
//! state map, so a multi-step effectful plan is checked BEFORE any effect is performed.
//!
//! Honest grading: the check verifies the plan against the DECLARATIONS, never the declarations
//! against the world — a `requires`/`ensures` is the record author's stated contract, priced like
//! any other testimony (and exposed by the effectful run itself when false). Three-valued by
//! construction: a requirement the symbolic state CONTRADICTS rejects the plan; one the state
//! says NOTHING about makes it unverifiable (state the assumption or reorder), never a silent
//! pass; only a plan whose every requirement discharges is sound.

use anyhow::{anyhow, Result};
use serde_json::Value as J;
use std::collections::HashMap;

/// A ground resource: class + key values instantiated at a step's actual arguments.
#[derive(Clone, PartialEq)]
struct Ground {
    class: String,
    key: Vec<J>,
}

impl Ground {
    fn render(&self) -> String {
        let parts: Vec<String> = self.key.iter().map(crate::plan::render_value).collect();
        format!("{}({})", self.class, parts.join(", "))
    }
}

/// A compact human rendering of a value expression for report lines.
fn render_value(v: &J) -> String {
    match v.get("kind").and_then(|k| k.as_str()) {
        Some("string") => format!("{:?}", v.get("value").and_then(|s| s.as_str()).unwrap_or("")),
        Some("int") | Some("nat") | Some("bool") | Some("float") => {
            v.get("value").map(|x| x.to_string()).unwrap_or_default()
        }
        _ => v.to_string(),
    }
}

/// How the plan check came out.
pub enum PlanOutcome {
    /// Every requirement discharged from assumptions and prior ensures.
    Sound,
    /// No contradiction, but at least one requirement the symbolic state says nothing about.
    Unverifiable(Vec<String>),
    /// A requirement the symbolic state contradicts — the plan must not run.
    Rejected(String),
}

pub struct PlanReport {
    /// One line per checked requirement / applied ensure, in plan order.
    pub lines: Vec<String>,
    pub outcome: PlanOutcome,
}

fn lambda_params(body: &J) -> Option<Vec<String>> {
    if body.get("kind").and_then(|k| k.as_str()) != Some("lambda") {
        return None;
    }
    Some(
        body.get("params")?
            .as_array()?
            .iter()
            .filter_map(|p| p.get("name").and_then(|n| n.as_str()).map(String::from))
            .collect(),
    )
}

/// Instantiate a declared resource at a step's actual arguments: `var` key parts substitute the
/// argument at the parameter's position, `lit` parts stand as themselves. Errors (not verdicts):
/// a key naming an unknown parameter is a malformed declaration, not a world question.
fn ground(resource: &J, params: &[String], args: &[J]) -> Result<Ground> {
    let class = resource
        .get("class")
        .and_then(|c| c.as_str())
        .ok_or_else(|| anyhow!("world resource has no class"))?
        .to_string();
    let mut key = Vec::new();
    for part in resource.get("key").and_then(|k| k.as_array()).cloned().unwrap_or_default() {
        match part.get("kind").and_then(|k| k.as_str()) {
            Some("var") => {
                let name = part.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let pos = params
                    .iter()
                    .position(|p| p == name)
                    .ok_or_else(|| anyhow!("world resource key names `{name}`, not a parameter"))?;
                key.push(args.get(pos).cloned().ok_or_else(|| anyhow!("argument {pos} missing"))?);
            }
            Some("lit") => {
                key.push(part.get("value").cloned().ok_or_else(|| anyhow!("lit key part has no value"))?);
            }
            // Finding 9 (evolution/gcp-sdk-poc): the REST creation idiom names the new resource
            // INSIDE the request body, so a create's `ensures` needs a key part read from a
            // top-level field of a JSON body parameter. Grounded from the step's LITERAL
            // argument — the checker parses the plan's own concrete data, never runtime values —
            // and anything that cannot ground (non-string arg, unparseable JSON, absent field,
            // non-scalar field) is a malformed plan/declaration pair: an error, not a verdict.
            Some("body-field") => {
                let pname = part.get("param").and_then(|n| n.as_str()).unwrap_or("");
                let fname = part.get("field").and_then(|f| f.as_str()).unwrap_or("");
                let pos = params
                    .iter()
                    .position(|p| p == pname)
                    .ok_or_else(|| anyhow!("world resource key reads body field `{fname}` of `{pname}`, not a parameter"))?;
                let arg = args.get(pos).ok_or_else(|| anyhow!("argument {pos} missing"))?;
                let s = (arg.get("kind").and_then(|k| k.as_str()) == Some("string"))
                    .then(|| arg.get("value").and_then(|v| v.as_str()))
                    .flatten()
                    .ok_or_else(|| anyhow!("`{pname}` is not a string argument — a body-field key needs a JSON body literal"))?;
                let doc: J = serde_json::from_str(s)
                    .map_err(|_| anyhow!("the plan's `{pname}` argument is not JSON — the body-field key `{fname}` cannot ground"))?;
                let v = doc
                    .get(fname)
                    .ok_or_else(|| anyhow!("the plan's `{pname}` argument carries no field `{fname}` — the resource this call is declared to affect is unnamed"))?;
                let encoded = match v {
                    J::String(x) => serde_json::json!({ "kind": "string", "value": x }),
                    J::Bool(x) => serde_json::json!({ "kind": "bool", "value": x }),
                    J::Number(n) if n.is_i64() => {
                        serde_json::json!({ "kind": "int", "value": n.as_i64() })
                    }
                    _ => {
                        return Err(anyhow!(
                            "field `{fname}` of `{pname}` is not a scalar — a resource key must be"
                        ))
                    }
                };
                key.push(encoded);
            }
            other => return Err(anyhow!("unsupported world key part kind {other:?}")),
        }
    }
    Ok(Ground { class, key })
}

/// The world-state vocabulary (spec/world-state.md): `exists`, `absent`, and — since the
/// gcp-provisioning-poc's proposal 01 — `ready`, with one axiom: **`ready` implies `exists`**. A
/// `ready` resource exists and is usable (a database RUNNABLE, a certificate ACTIVE).
pub const STATES: [&str; 3] = ["exists", "absent", "ready"];

fn known_state(s: &str, what: &str) -> Result<String> {
    if STATES.contains(&s) {
        Ok(s.to_string())
    } else {
        Err(anyhow!("{what}: unknown world state `{s}` (the vocabulary is exists | absent | ready)"))
    }
}

/// Does a resource known to be `have` meet a requirement of `want`? Equal states do, and
/// `ready` meets `exists` (the axiom). Nothing else: `exists` does NOT meet `ready` — existence
/// says nothing about usability.
pub fn satisfies(have: &str, want: &str) -> bool {
    have == want || (have == "ready" && want == "exists")
}

/// A class's readiness declaration (proposal 01): which field of the probe's response body, at
/// which path, carries which value when the resource is usable — a database's `state` equal to
/// `RUNNABLE`. Declared per resource class by whoever binds the probe; never inferred.
#[derive(Clone, Debug)]
pub struct Readiness {
    /// Path into the JSON response body: object keys, or array indices as decimal segments.
    pub path: Vec<String>,
    /// The scalar the field must equal: a JSON string compares by its text, a number or bool by
    /// its JSON rendering.
    pub equals: String,
}

impl Readiness {
    /// Parse the CLI form `path.to.field=VALUE` (the class is split off by the caller).
    pub fn parse(spec: &str) -> Result<Readiness> {
        let (path, equals) = spec
            .split_once('=')
            .ok_or_else(|| anyhow!("a readiness declaration is `path.to.field=VALUE`, got `{spec}`"))?;
        let path: Vec<String> = path.split('.').map(String::from).collect();
        if path.iter().any(|p| p.is_empty()) {
            return Err(anyhow!("readiness path `{}` has an empty segment", path.join(".")));
        }
        Ok(Readiness { path, equals: equals.to_string() })
    }

    /// Does this response body declare the resource ready? A body that is not JSON, or lacks the
    /// field, or carries another value, is NOT ready — the read succeeded, so it is `exists`.
    pub fn holds(&self, body: &str) -> bool {
        let Ok(doc) = serde_json::from_str::<J>(body) else { return false };
        let mut cur = &doc;
        for seg in &self.path {
            let next = match cur {
                J::Object(m) => m.get(seg),
                J::Array(xs) => seg.parse::<usize>().ok().and_then(|i| xs.get(i)),
                _ => None,
            };
            match next {
                Some(n) => cur = n,
                None => return false,
            }
        }
        match cur {
            J::String(s) => *s == self.equals,
            J::Number(_) | J::Bool(_) => cur.to_string() == self.equals,
            _ => false,
        }
    }
}

/// Decide what one probe call observed. A probe returns either an int status (the v0.1 form) or
/// the `http` builtin's `{status, body}` record. 2xx = `exists` — or `ready` when the class
/// declares readiness and the body shows it; 404 = `absent`; anything else is not a world
/// observation (`None`). Returns the status too, for report lines.
pub fn observe(result: &J, readiness: Option<&Readiness>) -> Result<(i64, Option<&'static str>)> {
    let (status, body) = match result.get("kind").and_then(|k| k.as_str()) {
        Some("int") | Some("nat") => (result.get("value").and_then(|v| v.as_i64()), None),
        Some("record") => {
            let fields = result.get("fields").and_then(|f| f.as_array()).cloned().unwrap_or_default();
            let field = |n: &str| fields.iter().find(|f| f.get("name").and_then(|x| x.as_str()) == Some(n)).and_then(|f| f.get("value")).cloned();
            let status = field("status").and_then(|v| v.get("value").and_then(|x| x.as_i64()));
            let body = field("body").and_then(|v| v.get("value").and_then(|x| x.as_str()).map(String::from));
            (status, body)
        }
        _ => (None, None),
    };
    let status = status.ok_or_else(|| {
        anyhow!("a probe must return an int status or a {{status, body}} record, got {result}")
    })?;
    let observed = match status {
        200..=299 => match (readiness, body.as_deref()) {
            (Some(r), Some(b)) if r.holds(b) => Some("ready"),
            _ => Some("exists"),
        },
        404 => Some("absent"),
        _ => None,
    };
    Ok((status, observed))
}

/// The symbolic world: each ground resource's state plus WHERE that state came from (an
/// assumption or a step's ensure) — provenance makes every verdict line auditable.
struct World {
    entries: Vec<(Ground, String, String)>, // (resource, state, origin)
}

impl World {
    fn get(&self, g: &Ground) -> Option<(&str, &str)> {
        self.entries.iter().find(|(e, _, _)| e == g).map(|(_, s, o)| (s.as_str(), o.as_str()))
    }
    fn set(&mut self, g: Ground, state: String, origin: String) {
        if let Some(e) = self.entries.iter_mut().find(|(e, _, _)| *e == g) {
            e.1 = state;
            e.2 = origin;
        } else {
            self.entries.push((g, state, origin));
        }
    }
}

fn world_refinements(record: &J) -> Vec<J> {
    record
        .pointer("/signature/refinements")
        .and_then(|r| r.as_array())
        .map(|rs| {
            rs.iter()
                .filter(|r| {
                    matches!(r.get("kind").and_then(|k| k.as_str()), Some("requires") | Some("ensures"))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// Check a plan — `{ "assume": [ {resource, state}… ], "steps": [ {target, args}… ] }` — against
/// the records' declared world refinements. See the module doc for the semantics.
pub fn check_plan(
    plan: &J,
    records: &HashMap<String, J>,
    bodies: &HashMap<String, J>,
) -> Result<PlanReport> {
    let mut world = World { entries: Vec::new() };
    let mut lines = Vec::new();
    let mut unknowns = Vec::new();

    for (i, a) in plan.get("assume").and_then(|a| a.as_array()).cloned().unwrap_or_default().iter().enumerate() {
        let resource = a.get("resource").ok_or_else(|| anyhow!("assumption {i} has no resource"))?;
        // An assumption's key must be ground already — a `var` names nothing here.
        let g = ground(resource, &[], &[])
            .map_err(|e| anyhow!("assumption {i}: {e} (assumption keys must be literals)"))?;
        let state = a
            .get("state")
            .and_then(|s| s.as_str())
            .ok_or_else(|| anyhow!("assumption {i} has no state"))?;
        let state = known_state(state, &format!("assumption {i}"))?;
        lines.push(format!("assume       {} = {}", g.render(), state));
        world.set(g, state, "the plan's stated assumption".into());
    }

    let steps = plan
        .get("steps")
        .and_then(|s| s.as_array())
        .ok_or_else(|| anyhow!("plan must have a `steps` array"))?;
    for (i, step) in steps.iter().enumerate() {
        let n = i + 1;
        let target = step
            .get("target")
            .and_then(|t| t.as_str())
            .ok_or_else(|| anyhow!("step {n} has no target"))?;
        let args: Vec<J> = step.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default();
        let record = records
            .get(target)
            .ok_or_else(|| anyhow!("step {n}: record {target} not in the commons view"))?;
        let name = record.pointer("/name_hints/0").and_then(|s| s.as_str()).unwrap_or(target);
        let body = record
            .pointer("/body_hash")
            .and_then(|b| b.as_str())
            .and_then(|bh| bodies.get(bh))
            .ok_or_else(|| anyhow!("step {n}: body of {name} not in the commons view"))?;
        let params = lambda_params(body).ok_or_else(|| anyhow!("step {n}: body of {name} is not a lambda"))?;
        if params.len() != args.len() {
            return Err(anyhow!("step {n}: {name} takes {} argument(s), the plan supplies {}", params.len(), args.len()));
        }

        let refs = world_refinements(record);
        // All requires first (against the state BEFORE this step), then all ensures.
        for r in refs.iter().filter(|r| r.get("kind").and_then(|k| k.as_str()) == Some("requires")) {
            let g = ground(r.get("resource").ok_or_else(|| anyhow!("step {n}: requires has no resource"))?, &params, &args)?;
            let want = known_state(
                r.get("state").and_then(|s| s.as_str()).unwrap_or(""),
                &format!("step {n}: {name} requires"),
            )?;
            let want = want.as_str();
            match world.get(&g) {
                Some((have, origin)) if satisfies(have, want) => {
                    let via = if have == want { String::new() } else { format!(" — it is {have}, and {have} implies {want}") };
                    lines.push(format!("step {n}       {name} requires {} = {want}  ✓ ({origin}){via}", g.render()));
                }
                // Existence is established but readiness is not: not a contradiction (the
                // resource may well become usable), not a discharge either — unverifiable, so
                // the missing wait step is named instead of silently assumed (proposal 01).
                Some((have, origin)) if have == "exists" && want == "ready" => {
                    let msg = format!(
                        "step {n}: {name} requires {} = ready, but only exists is established ({origin}) — nothing establishes readiness (insert a wait step, or state the assumption)",
                        g.render()
                    );
                    lines.push(format!("step {n}       {name} requires {} = ready  ? UNKNOWN — exists ({origin}), readiness not established", g.render()));
                    unknowns.push(msg);
                }
                Some((have, origin)) => {
                    let msg = format!(
                        "step {n}: {name} requires {} = {want}, but it is {have} ({origin})",
                        g.render()
                    );
                    lines.push(format!("step {n}       {name} requires {} = {want}  ✗ CONTRADICTED — it is {have} ({origin})", g.render()));
                    return Ok(PlanReport { lines, outcome: PlanOutcome::Rejected(msg) });
                }
                None => {
                    let msg = format!(
                        "step {n}: {name} requires {} = {want} — nothing establishes it (state the assumption or reorder the plan)",
                        g.render()
                    );
                    lines.push(format!("step {n}       {name} requires {} = {want}  ? UNKNOWN", g.render()));
                    unknowns.push(msg);
                }
            }
        }
        for r in refs.iter().filter(|r| r.get("kind").and_then(|k| k.as_str()) == Some("ensures")) {
            let g = ground(r.get("resource").ok_or_else(|| anyhow!("step {n}: ensures has no resource"))?, &params, &args)?;
            let state = known_state(
                r.get("state").and_then(|s| s.as_str()).unwrap_or(""),
                &format!("step {n}: {name} ensures"),
            )?;
            lines.push(format!("step {n}       {name} ensures  {} = {state}", g.render()));
            world.set(g, state, format!("step {n} ({name})"));
        }
    }

    let outcome = if unknowns.is_empty() {
        PlanOutcome::Sound
    } else {
        PlanOutcome::Unverifiable(unknowns)
    };
    Ok(PlanReport { lines, outcome })
}

/// What probing the plan's assumptions found.
pub struct ProbeReport {
    /// One line per assumption, in plan order.
    pub lines: Vec<String>,
    /// Assumptions a probe CONTRADICTED — the plan rests on false testimony and must not run.
    pub refuted: Vec<String>,
    /// Assumptions no probe could decide (no probe bound for the class, or an inconclusive
    /// status) — they stay testimony, stated as such.
    pub unconfirmed: Vec<String>,
}

/// Spot-verify the plan's ASSUMPTIONS by observation (spec/world-state.md — the "observation
/// probes" rung). An assumption is the exact place testimony enters a plan check: `check_plan`
/// prices it like any other declaration, and this upgrades it — or refutes it — by a read-only
/// call. A **probe** is an ordinary commons record bound per resource CLASS by the operator
/// (`class -> fn_…`): its parameters are the class's key parts in order, and its observed
/// status decides the state by the absent-name convention — 2xx = exists, 404 = absent,
/// anything else inconclusive (an auth failure or a throttle is not a world observation).
/// A class with a `readiness` declaration (proposal 01) is observed `ready` when the 2xx body
/// shows the declared field value, `exists` otherwise; a `ready` assumption about a class with no
/// declaration cannot be confirmed (existence is observable, usability is not) and stays
/// testimony. `exec` performs one read-only application (body, args) -> the probe's result value
/// (an int status, or a `{status, body}` record); injecting it keeps the decision logic testable
/// without a live service.
pub fn probe_assumptions(
    plan: &J,
    records: &HashMap<String, J>,
    bodies: &HashMap<String, J>,
    probes: &HashMap<String, String>,
    readiness: &HashMap<String, Readiness>,
    exec: &mut dyn FnMut(&J, &[J]) -> Result<J>,
) -> Result<ProbeReport> {
    let mut lines = Vec::new();
    let mut refuted = Vec::new();
    let mut unconfirmed = Vec::new();
    for (i, a) in
        plan.get("assume").and_then(|a| a.as_array()).cloned().unwrap_or_default().iter().enumerate()
    {
        let resource = a.get("resource").ok_or_else(|| anyhow!("assumption {i} has no resource"))?;
        let g = ground(resource, &[], &[])
            .map_err(|e| anyhow!("assumption {i}: {e} (assumption keys must be literals)"))?;
        let want = known_state(
            a.get("state").and_then(|s| s.as_str()).ok_or_else(|| anyhow!("assumption {i} has no state"))?,
            &format!("assumption {i}"),
        )?;
        let want = want.as_str();
        let Some(target) = probes.get(&g.class) else {
            lines.push(format!(
                "probe        {} = {want}  — no probe bound for class `{}`; the assumption stays testimony",
                g.render(),
                g.class
            ));
            unconfirmed.push(format!("{} = {want} (unprobed)", g.render()));
            continue;
        };
        let record = records
            .get(target)
            .ok_or_else(|| anyhow!("probe for class `{}`: record {target} not in the commons view", g.class))?;
        let name = record.pointer("/name_hints/0").and_then(|s| s.as_str()).unwrap_or(target);
        let body = record
            .pointer("/body_hash")
            .and_then(|b| b.as_str())
            .and_then(|bh| bodies.get(bh))
            .ok_or_else(|| anyhow!("probe for class `{}`: body of {name} not in the commons view", g.class))?;
        let params = lambda_params(body)
            .ok_or_else(|| anyhow!("probe for class `{}`: body of {name} is not a lambda", g.class))?;
        if params.len() != g.key.len() {
            return Err(anyhow!(
                "probe for class `{}`: {name} takes {} argument(s) but the class's key has {} part(s) — a probe's parameters must be the key, in order",
                g.class,
                params.len(),
                g.key.len()
            ));
        }
        let declared = readiness.get(&g.class);
        let result = exec(body, &g.key)?;
        let (status, observed) = observe(&result, declared)?;
        match observed {
            // Readiness is unobservable without a declaration: the read can show the resource
            // exists, never that it is usable — the `ready` assumption stays testimony.
            Some("exists") if want == "ready" && declared.is_none() => {
                lines.push(format!(
                    "probe        {} = ready  ? EXISTS ONLY ({name} answered {status}) — class `{}` declares no readiness, so usability is not observable; the assumption stays testimony",
                    g.render(),
                    g.class
                ));
                unconfirmed.push(format!("{} = ready (no readiness declared for `{}`)", g.render(), g.class));
            }
            Some(o) if satisfies(o, want) => {
                lines.push(format!(
                    "probe        {} = {want}  ✓ OBSERVED ({name} answered {status}) — the assumption is confirmed",
                    g.render()
                ));
            }
            Some(o) => {
                lines.push(format!(
                    "probe        {} = {want}  ✗ REFUTED ({name} answered {status} = {o}) — the assumption is false",
                    g.render()
                ));
                refuted.push(format!(
                    "{} was assumed {want} but the probe observed {o} ({name} answered {status})",
                    g.render()
                ));
            }
            None => {
                lines.push(format!(
                    "probe        {} = {want}  ? INCONCLUSIVE ({name} answered {status} — not a world observation); the assumption stays testimony",
                    g.render()
                ));
                unconfirmed.push(format!("{} = {want} (probe inconclusive: {status})", g.render()));
            }
        }
    }
    Ok(ProbeReport { lines, refuted, unconfirmed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn s(v: &str) -> J {
        json!({ "kind": "string", "value": v })
    }

    /// A record named `name` over one string parameter `x`, with the given world refinements.
    fn rec(name: &str, refs: Vec<J>, records: &mut HashMap<String, J>, bodies: &mut HashMap<String, J>) -> String {
        let body = json!({ "kind": "lambda", "params": [{ "name": "x" }],
            "body": { "kind": "var", "name": "x" } });
        let bh = crate::hash_artifact_with_kind(&body, crate::ArtifactKind::BodyExpression).unwrap();
        let mut r = json!({
            "schema_version": "0.2.0", "hash": "fn_".to_string() + &"0".repeat(64),
            "name_hints": [name],
            "signature": { "type": { "kind": "fn", "params": [{ "kind": "builtin", "name": "string" }],
                                     "result": { "kind": "builtin", "name": "int" } },
                           "refinements": refs, "effects": ["net.write"], "capabilities": [],
                           "terminates": "always" },
            "examples": [], "intent_tags": [], "derived_from": J::Null, "supersedes": J::Null,
            "body_hash": bh });
        let h = crate::hash_artifact_with_kind(&r, crate::ArtifactKind::FunctionRecord).unwrap();
        r["hash"] = json!(h.clone());
        records.insert(h.clone(), r);
        bodies.insert(bh, body);
        h
    }

    fn item(kpart: J) -> J {
        json!({ "class": "item", "key": [kpart] })
    }
    fn var_x() -> J {
        json!({ "kind": "var", "name": "x" })
    }
    fn lit(v: &str) -> J {
        json!({ "kind": "lit", "value": s(v) })
    }
    fn requires(resource: J, state: &str) -> J {
        json!({ "kind": "requires", "resource": resource, "state": state })
    }
    fn ensures(resource: J, state: &str) -> J {
        json!({ "kind": "ensures", "resource": resource, "state": state })
    }

    fn trio(records: &mut HashMap<String, J>, bodies: &mut HashMap<String, J>) -> (String, String, String) {
        let put = rec("put_item", vec![ensures(item(var_x()), "exists")], records, bodies);
        let get = rec("item_status", vec![requires(item(var_x()), "exists")], records, bodies);
        let del = rec("delete_item",
                      vec![requires(item(var_x()), "exists"), ensures(item(var_x()), "absent")],
                      records, bodies);
        (put, get, del)
    }

    fn plan(assume: Vec<J>, steps: Vec<(&str, &str)>) -> J {
        json!({ "assume": assume,
                "steps": steps.iter().map(|(t, a)| json!({ "target": t, "args": [s(a)] }))
                              .collect::<Vec<_>>() })
    }

    #[test]
    fn lifecycle_plan_is_sound() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (put, get, del) = trio(&mut r, &mut b);
        // create -> verify -> delete: every requires discharged by a prior ensures.
        let p = plan(vec![], vec![(&put, "w"), (&get, "w"), (&del, "w")]);
        let rep = check_plan(&p, &r, &b).unwrap();
        assert!(matches!(rep.outcome, PlanOutcome::Sound), "{:?}", rep.lines);
    }

    #[test]
    fn use_after_delete_is_rejected_before_any_effect() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (put, get, del) = trio(&mut r, &mut b);
        let p = plan(vec![], vec![(&put, "w"), (&del, "w"), (&get, "w")]);
        let rep = check_plan(&p, &r, &b).unwrap();
        match rep.outcome {
            PlanOutcome::Rejected(msg) => {
                assert!(msg.contains("step 3"), "{msg}");
                assert!(msg.contains("absent"), "{msg}");
            }
            _ => panic!("use-after-delete must reject: {:?}", rep.lines),
        }
    }

    #[test]
    fn unestablished_requirement_is_unverifiable_never_silent() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (_put, get, _del) = trio(&mut r, &mut b);
        // A bare read: nothing says the item exists — unverifiable, not sound, not rejected.
        let p = plan(vec![], vec![(&get, "w")]);
        let rep = check_plan(&p, &r, &b).unwrap();
        match rep.outcome {
            PlanOutcome::Unverifiable(msgs) => assert!(msgs[0].contains("nothing establishes")),
            _ => panic!("must be unverifiable: {:?}", rep.lines),
        }
        // The same plan under the assumption discharges.
        let p = plan(
            vec![json!({ "resource": item(lit("w")), "state": "exists" })],
            vec![(&get, "w")],
        );
        assert!(matches!(check_plan(&p, &r, &b).unwrap().outcome, PlanOutcome::Sound));
    }

    #[test]
    fn ground_resources_never_collide_across_keys() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (put, get, _del) = trio(&mut r, &mut b);
        // Creating "a" establishes item("a"), not item("b") — the read of "b" stays unknown.
        let p = plan(vec![], vec![(&put, "a"), (&get, "b")]);
        let rep = check_plan(&p, &r, &b).unwrap();
        assert!(matches!(rep.outcome, PlanOutcome::Unverifiable(_)), "{:?}", rep.lines);
    }

    #[test]
    fn later_ensures_overwrite_earlier_state() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (put, get, del) = trio(&mut r, &mut b);
        // delete then re-create then read: the re-create's ensures supersedes the delete's.
        let p = plan(
            vec![json!({ "resource": item(lit("w")), "state": "exists" })],
            vec![(&del, "w"), (&put, "w"), (&get, "w")],
        );
        let rep = check_plan(&p, &r, &b).unwrap();
        assert!(matches!(rep.outcome, PlanOutcome::Sound), "{:?}", rep.lines);
    }

    /// A record over (container, body) — the REST creation shape: the new resource's name
    /// travels INSIDE the JSON body argument (finding 9).
    fn rec2(name: &str, refs: Vec<J>, records: &mut HashMap<String, J>, bodies: &mut HashMap<String, J>) -> String {
        let body = json!({ "kind": "lambda",
            "params": [{ "name": "container" }, { "name": "body" }],
            "body": { "kind": "var", "name": "container" } });
        let bh = crate::hash_artifact_with_kind(&body, crate::ArtifactKind::BodyExpression).unwrap();
        let mut r = json!({
            "schema_version": "0.2.0", "hash": "fn_".to_string() + &"0".repeat(64),
            "name_hints": [name],
            "signature": { "type": { "kind": "fn",
                                     "params": [{ "kind": "builtin", "name": "string" },
                                                { "kind": "builtin", "name": "string" }],
                                     "result": { "kind": "builtin", "name": "int" } },
                           "refinements": refs, "effects": ["net.write"], "capabilities": [],
                           "terminates": "always" },
            "examples": [], "intent_tags": [], "derived_from": J::Null, "supersedes": J::Null,
            "body_hash": bh });
        let h = crate::hash_artifact_with_kind(&r, crate::ArtifactKind::FunctionRecord).unwrap();
        r["hash"] = json!(h.clone());
        records.insert(h.clone(), r);
        bodies.insert(bh, body);
        h
    }

    fn body_field(param: &str, field: &str) -> J {
        json!({ "kind": "body-field", "param": param, "field": field })
    }

    #[test]
    fn create_names_its_resource_in_the_body_and_the_lifecycle_discharges() {
        // Finding 9 (evolution/gcp-sdk-poc): `insert(container, body)` creates the resource
        // NAMED IN the body — `ensures bucket(body.name) exists` was inexpressible, so the
        // correct create -> verify plan could only come back UNVERIFIABLE. With a body-field
        // key it grounds from the plan's literal body argument, and the same ground resource
        // discharges a later step's parameter-keyed requires.
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let ins = rec2("insert", vec![ensures(
            json!({ "class": "bucket", "key": [body_field("body", "name")] }), "exists")],
            &mut r, &mut b);
        let get = rec("get", vec![requires(
            json!({ "class": "bucket", "key": [var_x()] }), "exists")], &mut r, &mut b);
        let p = json!({ "steps": [
            { "target": ins, "args": [s("proj"), s("{\"name\": \"nl-demo\"}")] },
            { "target": get, "args": [s("nl-demo")] },
        ]});
        let rep = check_plan(&p, &r, &b).unwrap();
        assert!(matches!(rep.outcome, PlanOutcome::Sound), "{:?}", rep.lines);
        // A DIFFERENT name in the body does not discharge the read — unknown, never silent.
        let p = json!({ "steps": [
            { "target": ins, "args": [s("proj"), s("{\"name\": \"other\"}")] },
            { "target": get, "args": [s("nl-demo")] },
        ]});
        assert!(matches!(check_plan(&p, &r, &b).unwrap().outcome, PlanOutcome::Unverifiable(_)));
    }

    #[test]
    fn malformed_declarations_are_errors_not_verdicts() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        // A key naming a non-parameter is a broken declaration.
        let bad = rec("bad", vec![ensures(json!({ "class": "item",
            "key": [{ "kind": "var", "name": "nope" }] }), "exists")], &mut r, &mut b);
        let p = plan(vec![], vec![(&bad, "w")]);
        assert!(check_plan(&p, &r, &b).is_err());
        // An arity mismatch likewise.
        let (put, _, _) = trio(&mut r, &mut b);
        let p = json!({ "steps": [{ "target": put, "args": [] }] });
        assert!(check_plan(&p, &r, &b).is_err());
    }

    #[test]
    fn ungroundable_body_field_is_an_error_not_a_verdict() {
        // A body-field key that cannot ground from the plan's literal body argument — not
        // JSON, or the field absent — is a malformed plan/declaration pair: an error, never a
        // silent verdict (the resource the call is declared to affect would be unnamed).
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let ins = rec2("insert", vec![ensures(
            json!({ "class": "bucket", "key": [body_field("body", "name")] }), "exists")],
            &mut r, &mut b);
        let p = json!({ "steps": [{ "target": ins, "args": [s("proj"), s("not json")] }] });
        assert!(check_plan(&p, &r, &b).is_err());
        let p = json!({ "steps": [{ "target": ins, "args": [s("proj"), s("{\"other\": 1}")] }] });
        assert!(check_plan(&p, &r, &b).is_err());
    }

    fn st(n: i64) -> J {
        json!({ "kind": "int", "value": n })
    }

    fn probes_for(class: &str, target: &str) -> HashMap<String, String> {
        let mut m = HashMap::new();
        m.insert(class.to_string(), target.to_string());
        m
    }

    #[test]
    fn probe_confirms_a_true_assumption() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (_put, get, _del) = trio(&mut r, &mut b);
        let p = plan(vec![json!({ "resource": item(lit("w")), "state": "exists" })], vec![]);
        let rep = probe_assumptions(&p, &r, &b, &probes_for("item", &get), &HashMap::new(), &mut |_, args| {
            assert_eq!(args.len(), 1, "probe args are the resource key, in order");
            Ok(st(200))
        })
        .unwrap();
        assert!(rep.refuted.is_empty() && rep.unconfirmed.is_empty(), "{:?}", rep.lines);
        assert!(rep.lines[0].contains("OBSERVED"), "{:?}", rep.lines);
    }

    #[test]
    fn probe_refutes_a_false_assumption() {
        // The whole point: an assumption is testimony, and a 404 at the assumed-existing
        // resource proves it false BEFORE any effect runs on top of it.
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (_put, get, _del) = trio(&mut r, &mut b);
        let p = plan(vec![json!({ "resource": item(lit("w")), "state": "exists" })], vec![]);
        let rep =
            probe_assumptions(&p, &r, &b, &probes_for("item", &get), &HashMap::new(), &mut |_, _| Ok(st(404))).unwrap();
        assert_eq!(rep.refuted.len(), 1, "{:?}", rep.lines);
        assert!(rep.refuted[0].contains("assumed exists") && rep.refuted[0].contains("absent"));
    }

    #[test]
    fn inconclusive_and_unprobed_assumptions_stay_testimony() {
        // A 403 is an auth fact, not a world observation — and a class with no probe bound
        // was never observed at all. Neither refutes; both are STATED as testimony.
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (_put, get, _del) = trio(&mut r, &mut b);
        let p = plan(
            vec![
                json!({ "resource": item(lit("w")), "state": "exists" }),
                json!({ "resource": { "class": "unprobed", "key": [lit("k")] }, "state": "absent" }),
            ],
            vec![],
        );
        let rep =
            probe_assumptions(&p, &r, &b, &probes_for("item", &get), &HashMap::new(), &mut |_, _| Ok(st(403))).unwrap();
        assert!(rep.refuted.is_empty());
        assert_eq!(rep.unconfirmed.len(), 2, "{:?}", rep.lines);
        assert!(rep.lines[0].contains("INCONCLUSIVE"));
        assert!(rep.lines[1].contains("no probe bound"));
    }

    #[test]
    fn probe_arity_mismatch_is_an_error_not_a_verdict() {
        // A probe's parameters must BE the class's key, in order — a mismatch is a malformed
        // binding, never a world question.
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (_put, get, _del) = trio(&mut r, &mut b);
        let p = plan(
            vec![json!({ "resource": { "class": "pair", "key": [lit("a"), lit("b")] },
                         "state": "exists" })],
            vec![],
        );
        assert!(probe_assumptions(&p, &r, &b, &probes_for("pair", &get), &HashMap::new(), &mut |_, _| Ok(st(200)))
            .is_err());
    }

    // ---- proposal 01 (gcp-provisioning-poc): `ready`, with `ready` implies `exists` ----------

    /// The worked example's shape: create ensures exists; a wait observes ready; a consumer
    /// requires ready; a reader requires only exists.
    fn ready_quartet(r: &mut HashMap<String, J>, b: &mut HashMap<String, J>) -> (String, String, String, String) {
        let create = rec("sql_create", vec![ensures(item(var_x()), "exists")], r, b);
        let await_ready = rec("await_ready", vec![requires(item(var_x()), "exists"), ensures(item(var_x()), "ready")], r, b);
        let user = rec("user_insert", vec![requires(item(var_x()), "ready")], r, b);
        let read = rec("sql_get", vec![requires(item(var_x()), "exists")], r, b);
        (create, await_ready, user, read)
    }

    #[test]
    fn ready_meets_exists_and_the_waited_plan_is_sound() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (create, await_ready, user, read) = ready_quartet(&mut r, &mut b);
        let p = plan(vec![], vec![(&create, "db"), (&await_ready, "db"), (&user, "db"), (&read, "db")]);
        let rep = check_plan(&p, &r, &b).unwrap();
        assert!(matches!(rep.outcome, PlanOutcome::Sound), "{:?}", rep.lines);
        assert!(rep.lines.iter().any(|l| l.contains("ready implies exists")), "{:?}", rep.lines);
    }

    #[test]
    fn exists_does_not_meet_ready_so_the_unwaited_plan_is_unverifiable() {
        // The proposal's driver verdict: without the wait the plan is UNVERIFIABLE — not sound
        // (the database may not be usable yet), not rejected (it may become usable).
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (create, _await, user, _read) = ready_quartet(&mut r, &mut b);
        let p = plan(vec![], vec![(&create, "db"), (&user, "db")]);
        match check_plan(&p, &r, &b).unwrap().outcome {
            PlanOutcome::Unverifiable(m) => assert!(m[0].contains("readiness"), "{m:?}"),
            _ => panic!("exists must not discharge ready"),
        }
    }

    #[test]
    fn ready_and_absent_contradict_each_other() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (_c, _a, user, _read) = ready_quartet(&mut r, &mut b);
        let p = plan(vec![json!({ "resource": item(lit("db")), "state": "absent" })], vec![(&user, "db")]);
        assert!(matches!(check_plan(&p, &r, &b).unwrap().outcome, PlanOutcome::Rejected(_)));
        let gone = rec("needs_gone", vec![requires(item(var_x()), "absent")], &mut r, &mut b);
        let p = plan(vec![json!({ "resource": item(lit("db")), "state": "ready" })], vec![(&gone, "db")]);
        assert!(matches!(check_plan(&p, &r, &b).unwrap().outcome, PlanOutcome::Rejected(_)));
    }

    #[test]
    fn a_ready_assumption_discharges_both_ready_and_exists() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (_c, _a, user, read) = ready_quartet(&mut r, &mut b);
        let p = plan(vec![json!({ "resource": item(lit("db")), "state": "ready" })], vec![(&user, "db"), (&read, "db")]);
        assert!(matches!(check_plan(&p, &r, &b).unwrap().outcome, PlanOutcome::Sound));
    }

    #[test]
    fn a_later_exists_overwrites_ready() {
        // The world moves: a step that only ensures exists (an update that may restart the
        // resource) leaves readiness unestablished again.
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (create, _a, user, _read) = ready_quartet(&mut r, &mut b);
        let p = plan(vec![json!({ "resource": item(lit("db")), "state": "ready" })], vec![(&create, "db"), (&user, "db")]);
        assert!(matches!(check_plan(&p, &r, &b).unwrap().outcome, PlanOutcome::Unverifiable(_)));
    }

    #[test]
    fn an_unknown_state_is_an_error_not_a_verdict() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let odd = rec("odd", vec![requires(item(var_x()), "warm")], &mut r, &mut b);
        assert!(check_plan(&plan(vec![], vec![(&odd, "w")]), &r, &b).is_err());
        let (put, _, _) = trio(&mut r, &mut b);
        let p = plan(vec![json!({ "resource": item(lit("w")), "state": "warm" })], vec![(&put, "w")]);
        assert!(check_plan(&p, &r, &b).is_err());
    }

    fn http_result(status: i64, body: &str) -> J {
        json!({ "kind": "record", "fields": [
            { "name": "body", "value": s(body) },
            { "name": "status", "value": { "kind": "int", "value": status } } ] })
    }

    fn runnable() -> HashMap<String, Readiness> {
        let mut m = HashMap::new();
        m.insert("item".to_string(), Readiness::parse("state=RUNNABLE").unwrap());
        m
    }

    #[test]
    fn readiness_holds_reads_the_declared_field() {
        let r = Readiness::parse("status.conditions.0.ok=true").unwrap();
        assert!(r.holds(r#"{"status":{"conditions":[{"ok":true}]}}"#));
        assert!(!r.holds(r#"{"status":{"conditions":[{"ok":false}]}}"#));
        assert!(!r.holds(r#"{"status":{}}"#));
        assert!(!r.holds("not json"));
        let n = Readiness::parse("replicas=3").unwrap();
        assert!(n.holds(r#"{"replicas":3}"#));
        assert!(Readiness::parse("noequals").is_err());
        assert!(Readiness::parse("a..b=x").is_err());
    }

    #[test]
    fn probe_observes_ready_from_the_declared_field() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (_p, get, _d) = trio(&mut r, &mut b);
        let ready = plan(vec![json!({ "resource": item(lit("db")), "state": "ready" })], vec![]);
        let exists = plan(vec![json!({ "resource": item(lit("db")), "state": "exists" })], vec![]);
        let probes = probes_for("item", &get);
        // RUNNABLE: a ready assumption is confirmed, and so is an exists one (ready implies exists).
        for p in [&ready, &exists] {
            let rep = probe_assumptions(p, &r, &b, &probes, &runnable(), &mut |_, _| Ok(http_result(200, r#"{"state":"RUNNABLE"}"#))).unwrap();
            assert!(rep.refuted.is_empty() && rep.unconfirmed.is_empty(), "{:?}", rep.lines);
        }
        // PENDING_CREATE: exists is confirmed; ready is REFUTED — the plan assumed a usable
        // resource that is not usable now.
        let pending = |_: &J, _: &[J]| Ok(http_result(200, r#"{"state":"PENDING_CREATE"}"#));
        let rep = probe_assumptions(&exists, &r, &b, &probes, &runnable(), &mut { pending }).unwrap();
        assert!(rep.refuted.is_empty() && rep.unconfirmed.is_empty(), "{:?}", rep.lines);
        let rep = probe_assumptions(&ready, &r, &b, &probes, &runnable(), &mut { pending }).unwrap();
        assert_eq!(rep.refuted.len(), 1, "{:?}", rep.lines);
        // 404: a ready assumption is refuted outright.
        let rep = probe_assumptions(&ready, &r, &b, &probes, &runnable(), &mut |_, _| Ok(http_result(404, ""))).unwrap();
        assert_eq!(rep.refuted.len(), 1, "{:?}", rep.lines);
    }

    #[test]
    fn a_ready_assumption_without_a_declaration_stays_testimony() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (_p, get, _d) = trio(&mut r, &mut b);
        let ready = plan(vec![json!({ "resource": item(lit("db")), "state": "ready" })], vec![]);
        let rep = probe_assumptions(&ready, &r, &b, &probes_for("item", &get), &HashMap::new(),
            &mut |_, _| Ok(http_result(200, r#"{"state":"RUNNABLE"}"#))).unwrap();
        assert!(rep.refuted.is_empty(), "{:?}", rep.lines);
        assert_eq!(rep.unconfirmed.len(), 1, "{:?}", rep.lines);
        assert!(rep.lines[0].contains("declares no readiness"), "{:?}", rep.lines);
    }

    #[test]
    fn a_probe_result_that_is_neither_status_nor_record_is_an_error() {
        assert!(observe(&s("200"), None).is_err());
        assert_eq!(observe(&st(204), None).unwrap(), (204, Some("exists")));
        assert_eq!(observe(&st(503), None).unwrap(), (503, None));
    }
}
