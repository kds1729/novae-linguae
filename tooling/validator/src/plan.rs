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
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Ground {
    pub(crate) class: String,
    pub(crate) key: Vec<J>,
}

impl Ground {
    pub(crate) fn render(&self) -> String {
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

pub(crate) fn lambda_params(body: &J) -> Option<Vec<String>> {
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

/// The run-time argument forms a plan step may carry (proposals 02 and 05): `Later` names an
/// earlier step's output (`<label>.<output>`), `LaterJson` is a JSON body template whose
/// `{{<label>.<output>}}` / `{{secret}}` placeholders the kitchen fills, `Secret` is a value
/// generated inside the run. The checker treats them as opaque: a world key may never read one.
pub fn run_time_tag(arg: &J) -> Option<&str> {
    if arg.get("kind").and_then(|k| k.as_str()) != Some("variant") {
        return None;
    }
    match arg.get("tag").and_then(|t| t.as_str()) {
        Some(t @ ("Later" | "LaterJson" | "Secret")) => Some(t),
        _ => None,
    }
}

/// The argument a key part reads: by parameter NAME (`var`, `body-field` with `param`, the record
/// form) or by POSITION (`arg`, `body-field` with `arg`, the plan-overlay form of proposal 04).
fn key_arg<'a>(part: &J, params: &[String], args: &'a [J], by_name: &str) -> Result<(String, &'a J)> {
    if let Some(i) = part.get("arg").and_then(|i| i.as_u64()).or_else(|| part.get("index").and_then(|i| i.as_u64())) {
        let i = i as usize;
        let a = args.get(i).ok_or_else(|| anyhow!("world resource key reads argument {i}, but the step has {}", args.len()))?;
        return Ok((format!("argument {i}"), a));
    }
    let name = part.get(by_name).and_then(|n| n.as_str()).unwrap_or("");
    let pos = params
        .iter()
        .position(|p| p == name)
        .ok_or_else(|| anyhow!("world resource key names `{name}`, not a parameter"))?;
    let a = args.get(pos).ok_or_else(|| anyhow!("argument {pos} missing"))?;
    Ok((format!("`{name}`"), a))
}

/// Instantiate a declared resource at a step's actual arguments: `var`/`arg` key parts substitute
/// the argument, `lit` parts stand as themselves, `body-field` reads a top-level scalar of a JSON
/// body argument. Errors (not verdicts): a key naming an unknown parameter, or reading a value
/// known only at run time, is a malformed declaration, not a world question.
pub(crate) fn ground(resource: &J, params: &[String], args: &[J]) -> Result<Ground> {
    let class = resource
        .get("class")
        .and_then(|c| c.as_str())
        .ok_or_else(|| anyhow!("world resource has no class"))?
        .to_string();
    let mut key = Vec::new();
    for part in resource.get("key").and_then(|k| k.as_array()).cloned().unwrap_or_default() {
        match part.get("kind").and_then(|k| k.as_str()) {
            Some("var") | Some("arg") => {
                let (what, a) = key_arg(&part, params, args, "name")?;
                if let Some(tag) = run_time_tag(a) {
                    return Err(anyhow!("key-not-literal: the resource key reads {what}, a {tag} value known only at run time"));
                }
                key.push(a.clone());
            }
            Some("lit") => {
                key.push(part.get("value").cloned().ok_or_else(|| anyhow!("lit key part has no value"))?);
            }
            // Finding 9 (evolution/gcp-sdk-poc): the REST creation idiom names the new resource
            // INSIDE the request body, so a create's `ensures` needs a key part read from a
            // top-level field of a JSON body parameter. Grounded from the step's LITERAL
            // argument — the checker parses the plan's own concrete data, never runtime values —
            // and anything that cannot ground (non-string arg, unparseable JSON, absent field,
            // non-scalar field, a run-time placeholder) is a malformed plan/declaration pair: an
            // error, not a verdict. A `LaterJson` template grounds from its literal fields.
            Some("body-field") => {
                let fname = part.get("field").and_then(|f| f.as_str()).unwrap_or("");
                let (pname, arg) = key_arg(&part, params, args, "param")?;
                let text = match run_time_tag(arg) {
                    Some("LaterJson") => arg.pointer("/payload/value").and_then(|v| v.as_str()),
                    Some(tag) => return Err(anyhow!("key-not-literal: {pname} is a {tag} value — a body-field key needs a JSON body")),
                    None => (arg.get("kind").and_then(|k| k.as_str()) == Some("string"))
                        .then(|| arg.get("value").and_then(|v| v.as_str()))
                        .flatten(),
                }
                .ok_or_else(|| anyhow!("{pname} is not a string argument — a body-field key needs a JSON body literal"))?;
                let doc: J = serde_json::from_str(text)
                    .map_err(|_| anyhow!("the plan's {pname} argument is not JSON — the body-field key `{fname}` cannot ground"))?;
                let v = doc
                    .get(fname)
                    .ok_or_else(|| anyhow!("the plan's {pname} argument carries no field `{fname}` — the resource this call is declared to affect is unnamed"))?;
                let encoded = match v {
                    J::String(x) if x.contains("{{") => {
                        return Err(anyhow!("key-not-literal: field `{fname}` of {pname} is a run-time placeholder ({x})"))
                    }
                    J::String(x) => serde_json::json!({ "kind": "string", "value": x }),
                    J::Bool(x) => serde_json::json!({ "kind": "bool", "value": x }),
                    J::Number(n) if n.is_i64() => {
                        serde_json::json!({ "kind": "int", "value": n.as_i64() })
                    }
                    _ => {
                        return Err(anyhow!(
                            "field `{fname}` of {pname} is not a scalar — a resource key must be"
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

/// The resource document a probe answered with: the body of a `{status, body}` record, or the
/// payload of a `Just` (the `Maybe Json` a commons `…getbody` record returns on a 200). `None`
/// for an int status, a `None` variant, or a body that is not JSON.
pub fn document_of(result: &J) -> Option<J> {
    match result.get("kind").and_then(|k| k.as_str()) {
        Some("record") => {
            let fields = result.get("fields").and_then(|f| f.as_array())?;
            let body = fields.iter().find(|f| f.get("name").and_then(|x| x.as_str()) == Some("body"))?.get("value")?;
            serde_json::from_str(body.get("value")?.as_str()?).ok()
        }
        Some("variant") if result.get("tag").and_then(|t| t.as_str()) == Some("Just") => {
            let p = result.get("payload")?;
            match p.get("kind").and_then(|k| k.as_str()) {
                // A JSON body as a string, or one field's value (a commons `get<field>` record's
                // `Maybe string`): then that value is the document, read with an empty path.
                Some("string") => {
                    let t = p.get("value")?.as_str()?;
                    Some(serde_json::from_str(t).unwrap_or_else(|_| J::String(t.to_string())))
                }
                Some("bool") | Some("int") | Some("nat") => p.get("value").cloned(),
                _ => crate::interp::value_to_plain_json(p),
            }
        }
        _ => None,
    }
}

/// Whether `path` (object keys, or array indices as decimal segments) leads somewhere in `doc`.
/// An IAM policy document holds `member` in `role` (2026-12-17): a binding with that role and no
/// condition lists the member. A conditional binding does not count: it grants only sometimes.
pub fn policy_holds(doc: &J, role: &str, member: &str) -> bool {
    doc.get("bindings").and_then(|b| b.as_array()).is_some_and(|bs| {
        bs.iter().any(|b| {
            b.get("role").and_then(|r| r.as_str()) == Some(role)
                && b.get("condition").is_none_or(|c| c.is_null())
                && b.get("members").and_then(|m| m.as_array()).is_some_and(|ms| ms.iter().any(|m| m.as_str() == Some(member)))
        })
    })
}

/// A `member_of` declaration's role and member, once grounded (`{"role": <string value>, "member":
/// <string value>}`).
pub fn member_of(m: &J) -> Option<(String, String)> {
    let text = |k: &str| m.get(k).and_then(|v| v.get("value").or(Some(v))).and_then(|v| v.as_str()).map(String::from);
    Some((text("role")?, text("member")?))
}

/// Observe one IAM binding through its policy document: `ready` when the member holds the role,
/// `absent` when the policy reads without it, no observation when the policy does not read.
pub fn observe_member(result: &J, role: &str, member: &str) -> (i64, Option<&'static str>) {
    match document_of(result) {
        Some(doc) if policy_holds(&doc, role, member) => (200, Some("ready")),
        Some(_) => (200, Some("absent")),
        None => (0, None),
    }
}

pub fn path_present(doc: &J, path: &[J]) -> bool {
    let mut cur = doc;
    for seg in path {
        let next = match (cur, seg) {
            (J::Object(m), J::String(k)) => m.get(k),
            (J::Array(xs), J::Number(i)) => i.as_u64().and_then(|i| xs.get(i as usize)),
            (J::Array(xs), J::String(k)) => k.parse::<usize>().ok().and_then(|i| xs.get(i)),
            _ => None,
        };
        match next {
            Some(n) => cur = n,
            None => return false,
        }
    }
    true
}

/// Decide what one probe call observed. A probe returns either an int status (the v0.1 form) or
/// the `http` builtin's `{status, body}` record. 2xx = `exists` — or `ready` when the class
/// declares readiness and the body shows it; 404 = `absent`; anything else is not a world
/// observation (`None`). Returns the status too, for report lines.
///
/// A probe may also return a `Maybe Json` (2026-12-15: the shape of the commons `…getbody`
/// records, which answer `Just` the document on a 200 and `None` otherwise). `Just` is a 200 with
/// that document; `None` is no observation (it does not say why the read failed). With
/// `exists_when` (a path), the resource is observed through a listing: it exists when the path is
/// present in the document, and is absent when it is not.
pub fn observe_with(result: &J, readiness: Option<&Readiness>, exists_when: Option<&[J]>) -> Result<(i64, Option<&'static str>)> {
    if result.get("kind").and_then(|k| k.as_str()) == Some("variant") {
        return Ok(match document_of(result) {
            None => (0, None),
            Some(doc) => {
                if exists_when.is_some_and(|p| !path_present(&doc, p)) {
                    (200, Some("absent"))
                } else if readiness.is_some_and(|r| r.holds(&doc.to_string())) {
                    (200, Some("ready"))
                } else {
                    (200, Some("exists"))
                }
            }
        });
    }
    let (status, observed) = observe(result, readiness)?;
    if let (Some(path), Some("exists" | "ready")) = (exists_when, observed) {
        if let Some(doc) = document_of(result) {
            if !path_present(&doc, path) {
                return Ok((status, Some("absent")));
            }
        }
    }
    Ok((status, observed))
}

/// Decide what one probe call observed (see `observe_with`; this is the int / `{status, body}` form).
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

pub(crate) fn world_refinements(record: &J) -> Vec<J> {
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

/// One step's world contract, resolved: who it is (for report lines) and its grounded
/// requires/ensures, in declaration order.
struct StepContract {
    name: String,
    requires: Vec<(Ground, String)>,
    ensures: Vec<(Ground, String)>,
}

fn split_refinements(
    refs: &[J],
    params: &[String],
    args: &[J],
    n: usize,
    name: &str,
    c: &mut StepContract,
) -> Result<()> {
    for r in refs {
        let kind = r.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        if kind != "requires" && kind != "ensures" {
            continue;
        }
        let g = ground(
            r.get("resource").ok_or_else(|| anyhow!("step {n}: {kind} has no resource"))?,
            params,
            args,
        )
        .map_err(|e| anyhow!("step {n} ({name}): {e}"))?;
        let state = known_state(r.get("state").and_then(|s| s.as_str()).unwrap_or(""), &format!("step {n}: {name} {kind}"))?;
        if kind == "requires" {
            c.requires.push((g, state));
        } else {
            c.ensures.push((g, state));
        }
    }
    Ok(())
}

fn positive_int(step: &J, field: &str, n: usize) -> Result<i64> {
    step.get(field)
        .and_then(|v| v.as_i64())
        .filter(|v| *v >= 1)
        .ok_or_else(|| anyhow!("wait step {n}: `{field}` must be a positive integer"))
}

/// Resolve one plan step to its contract. An operation step's contract is its record's world
/// refinements plus the step's own `refinements` overlay (proposal 04: refinements authored in a
/// recipe and grounded at expansion). A wait step (proposal 03) is symbolically
/// `requires (resource, exists)` then `ensures (resource, ready)` for `until: ready`, and just
/// `ensures (resource, absent)` for `until: absent` (a delete may already have finished).
fn step_contract(
    step: &J,
    n: usize,
    records: &HashMap<String, J>,
    bodies: &HashMap<String, J>,
) -> Result<StepContract> {
    let resolve = |target: &str, what: &str| -> Result<(String, Vec<String>, J)> {
        let record = records
            .get(target)
            .ok_or_else(|| anyhow!("step {n}: {what}record {target} not in the commons view"))?;
        let name = record.pointer("/name_hints/0").and_then(|s| s.as_str()).unwrap_or(target).to_string();
        let body = record
            .pointer("/body_hash")
            .and_then(|b| b.as_str())
            .and_then(|bh| bodies.get(bh))
            .ok_or_else(|| anyhow!("step {n}: body of {name} not in the commons view"))?;
        let params = lambda_params(body).ok_or_else(|| anyhow!("step {n}: body of {name} is not a lambda"))?;
        Ok((name, params, record.clone()))
    };

    if step.get("kind").and_then(|k| k.as_str()) == Some("wait") {
        let resource = step.get("resource").ok_or_else(|| anyhow!("wait step {n} has no resource"))?;
        let g = ground(resource, &[], &[]).map_err(|e| anyhow!("wait step {n}: {e} (a wait names a ground resource)"))?;
        let until = step.get("until").and_then(|u| u.as_str()).unwrap_or("");
        if until != "ready" && until != "absent" {
            return Err(anyhow!("wait step {n}: `until` must be ready or absent, got `{until}`"));
        }
        let probe = step.get("probe").ok_or_else(|| anyhow!("wait step {n} has no probe"))?;
        let target = probe.get("target").and_then(|t| t.as_str()).ok_or_else(|| anyhow!("wait step {n}: probe has no target"))?;
        let (pname, params, _) = resolve(target, "probe ")?;
        let pargs = probe.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default();
        if params.len() != pargs.len() {
            return Err(anyhow!("wait step {n}: probe {pname} takes {} argument(s), the step supplies {}", params.len(), pargs.len()));
        }
        if let Some(a) = pargs.iter().find(|a| run_time_tag(a).is_some()) {
            return Err(anyhow!("wait step {n}: probe argument {a} is known only at run time — a wait's probe must be literal"));
        }
        if until == "ready" && step.get("ready_when").is_none() && step.get("member_of").is_none() {
            return Err(anyhow!("wait step {n}: a wait until ready needs `ready_when` (which field means usable) or `member_of` (an IAM binding)"));
        }
        // The resource's document, read for `ready_when` (2026-12-15), and the settled read
        // (2026-12-16): each held to the probe's rules.
        let read = |what: &str, d: &J| -> Result<J> {
            let dt = d.get("target").and_then(|t| t.as_str()).ok_or_else(|| anyhow!("wait step {n}: {what} has no target"))?;
            let (dname, dparams, drec) = resolve(dt, &format!("{what} "))?;
            let dargs = d.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default();
            if dparams.len() != dargs.len() {
                return Err(anyhow!("wait step {n}: {what} {dname} takes {} argument(s), the step supplies {}", dparams.len(), dargs.len()));
            }
            if let Some(a) = dargs.iter().find(|a| run_time_tag(a).is_some()) {
                return Err(anyhow!("wait step {n}: {what} argument {a} is known only at run time — a wait's {what} must be literal"));
            }
            Ok(drec)
        };
        if let Some(doc) = step.get("document") {
            read("document", doc)?;
        }
        if let Some(s) = step.get("settled") {
            if until != "ready" {
                return Err(anyhow!("wait step {n}: a settled read belongs to a wait until ready"));
            }
            let srec = read("settled read", s)?;
            let effects: Vec<&str> = srec.pointer("/signature/effects").and_then(|e| e.as_array()).map(|e| e.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
            if effects.iter().any(|e| *e != "net.read") {
                return Err(anyhow!("wait step {n}: a settled read must only read, its record declares effects {effects:?}"));
            }
            if s.get("absent").and_then(|a| a.as_array()).is_none_or(|a| a.is_empty()) {
                return Err(anyhow!("wait step {n}: a settled read needs `absent` (the path present while work still runs)"));
            }
        }
        let interval = positive_int(step, "interval_seconds", n)?;
        let limit = positive_int(step, "limit_seconds", n)?;
        let name = format!("wait({pname}, every {interval}s, at most {limit}s)");
        let mut c = StepContract { name, requires: vec![], ensures: vec![] };
        if until == "ready" {
            c.requires.push((g.clone(), "exists".into()));
        }
        c.ensures.push((g, until.to_string()));
        return Ok(c);
    }

    let target = step.get("target").and_then(|t| t.as_str()).ok_or_else(|| anyhow!("step {n} has no target"))?;
    let args: Vec<J> = step.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    let (name, params, record) = resolve(target, "")?;
    if params.len() != args.len() {
        return Err(anyhow!("step {n}: {name} takes {} argument(s), the plan supplies {}", params.len(), args.len()));
    }
    let mut c = StepContract { name: name.clone(), requires: vec![], ensures: vec![] };
    split_refinements(&world_refinements(&record), &params, &args, n, &name, &mut c)?;
    let overlay = step.get("refinements").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    split_refinements(&overlay, &params, &args, n, &name, &mut c)?;
    Ok(c)
}

/// The plan's waves: indices into `steps`, which must be the waves flattened in order. Absent,
/// every step is its own wave — exactly the v0.1 sequential semantics.
fn plan_waves(plan: &J, nsteps: usize) -> Result<Vec<Vec<usize>>> {
    let Some(w) = plan.get("waves") else {
        return Ok((0..nsteps).map(|i| vec![i]).collect());
    };
    let waves: Vec<Vec<usize>> = w
        .as_array()
        .ok_or_else(|| anyhow!("`waves` must be an array of arrays of step indices"))?
        .iter()
        .map(|wave| {
            wave.as_array()
                .filter(|a| !a.is_empty())
                .ok_or_else(|| anyhow!("each wave must be a non-empty array of step indices"))?
                .iter()
                .map(|i| i.as_u64().map(|i| i as usize).ok_or_else(|| anyhow!("a wave entry must be a step index")))
                .collect::<Result<Vec<usize>>>()
        })
        .collect::<Result<_>>()?;
    let flat: Vec<usize> = waves.iter().flatten().copied().collect();
    if flat != (0..nsteps).collect::<Vec<_>>() {
        return Err(anyhow!("`waves` must be the steps' indices 0..{nsteps} in order, grouped (got {flat:?})"));
    }
    Ok(waves)
}

/// Check a plan — `{ "assume": [ {resource, state}… ], "steps": [ … ], "waves"?: [[…]…] }` —
/// against the declared world refinements. See the module doc and spec/world-state.md.
///
/// With `waves`, steps in one wave may run CONCURRENTLY, so each is checked against the state at
/// the START of its wave: a requirement met only by a same-wave step's ensures is a REJECTED
/// ordering (concurrent steps cannot depend on each other), and two same-wave steps ensuring
/// different states of one resource are REJECTED as a race. Without `waves` every step is its own
/// wave, which is the sequential v0.1 check unchanged.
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
    let waves = plan_waves(plan, steps.len())?;
    let waved = plan.get("waves").is_some();

    for (w, wave) in waves.iter().enumerate() {
        if waved {
            lines.push(format!("wave {w}       steps {}", wave.iter().map(|i| (i + 1).to_string()).collect::<Vec<_>>().join(", ")));
        }
        let contracts: Vec<(usize, StepContract)> = wave
            .iter()
            .map(|&i| step_contract(&steps[i], i + 1, records, bodies).map(|c| (i + 1, c)))
            .collect::<Result<_>>()?;

        // Requires: against the state at the start of the wave.
        for (n, c) in &contracts {
            let (n, name) = (*n, c.name.as_str());
            for (g, want) in &c.requires {
                let want = want.as_str();
                match world.get(g) {
                    Some((have, origin)) if satisfies(have, want) => {
                        let via = if have == want { String::new() } else { format!(" — it is {have}, and {have} implies {want}") };
                        lines.push(format!("step {n}       {name} requires {} = {want}  ✓ ({origin}){via}", g.render()));
                        continue;
                    }
                    _ => {}
                }
                // Not met at the start of the wave. If a step IN THIS WAVE would meet it, the
                // ordering is wrong: concurrent steps cannot depend on each other.
                if let Some((m, other)) = contracts
                    .iter()
                    .find(|(m, oc)| *m != n && oc.ensures.iter().any(|(eg, es)| eg == g && satisfies(es, want)))
                {
                    let msg = format!(
                        "step {n}: {name} requires {} = {want}, which only step {m} ({}) in the same wave establishes — steps in one wave run concurrently and cannot depend on each other",
                        g.render(),
                        other.name
                    );
                    lines.push(format!("step {n}       {name} requires {} = {want}  ✗ SAME-WAVE DEPENDENCY on step {m}", g.render()));
                    return Ok(PlanReport { lines, outcome: PlanOutcome::Rejected(msg) });
                }
                match world.get(g) {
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
                        let msg = format!("step {n}: {name} requires {} = {want}, but it is {have} ({origin})", g.render());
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
        }

        // Ensures: a race if two steps of the wave leave one resource in different states.
        let mut after: Vec<(Ground, String, usize, String)> = Vec::new();
        for (n, c) in &contracts {
            for (g, state) in &c.ensures {
                if let Some((_, s0, m, nm)) = after.iter().find(|(eg, s0, m, _)| eg == g && s0 != state && *m != *n) {
                    let msg = format!(
                        "step {n}: {} ensures {} = {state} while step {m} ({nm}) in the same wave ensures {s0} — concurrent steps race on one resource",
                        c.name,
                        g.render()
                    );
                    lines.push(format!("step {n}       {} ensures  {} = {state}  ✗ RACE with step {m}", c.name, g.render()));
                    return Ok(PlanReport { lines, outcome: PlanOutcome::Rejected(msg) });
                }
                lines.push(format!("step {n}       {} ensures  {} = {state}", c.name, g.render()));
                after.push((g.clone(), state.clone(), *n, c.name.clone()));
            }
        }
        for (g, state, n, name) in after {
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

    // ---- proposals 02–04: overlays, wait steps, run-time arguments, waves --------------------

    fn op(target: &str, args: Vec<J>, refs: Vec<J>) -> J {
        json!({ "target": target, "args": args, "refinements": refs })
    }
    fn wait(class: &str, key: &str, until: &str, probe: &str) -> J {
        json!({ "kind": "wait", "resource": { "class": class, "key": [lit(key)] }, "until": until,
                "probe": { "target": probe, "args": [s(key)] },
                "ready_when": { "path": ["state"], "equals": s("RUNNABLE") },
                "interval_seconds": 1, "limit_seconds": 30 })
    }
    fn lres(class: &str, key: &str) -> J {
        json!({ "class": class, "key": [lit(key)] })
    }
    fn later_json(t: &str) -> J {
        json!({ "kind": "variant", "tag": "LaterJson", "payload": s(t) })
    }

    /// Operations with NO refinements of their own (the ingested case: 81 of 81) — every contract
    /// comes from the plan's overlay.
    fn bare(r: &mut HashMap<String, J>, b: &mut HashMap<String, J>) -> (String, String, String) {
        (rec2("insert", vec![], r, b), rec("consume", vec![], r, b), rec("get", vec![], r, b))
    }

    #[test]
    fn overlay_refinements_carry_the_contract_of_bare_operations() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (ins, consume, _get) = bare(&mut r, &mut b);
        let p = json!({ "steps": [
            op(&ins, vec![s("proj"), s(r#"{"name":"db"}"#)],
               vec![ensures(json!({ "class": "db", "key": [{ "kind": "body-field", "arg": 1, "field": "name" }] }), "exists")]),
            op(&consume, vec![s("db")], vec![requires(json!({ "class": "db", "key": [{ "kind": "arg", "index": 0 }] }), "exists")]),
        ]});
        let rep = check_plan(&p, &r, &b).unwrap();
        assert!(matches!(rep.outcome, PlanOutcome::Sound), "{:?}", rep.lines);
        // Without the overlay the same plan says nothing — sound only vacuously; with only the
        // consumer's overlay it is unverifiable.
        let p = json!({ "steps": [
            op(&ins, vec![s("proj"), s(r#"{"name":"db"}"#)], vec![]),
            op(&consume, vec![s("db")], vec![requires(lres("db", "db"), "exists")]),
        ]});
        assert!(matches!(check_plan(&p, &r, &b).unwrap().outcome, PlanOutcome::Unverifiable(_)));
    }

    #[test]
    fn a_wait_step_establishes_ready_and_the_plan_is_sound() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (ins, consume, get) = bare(&mut r, &mut b);
        let create = op(&ins, vec![s("proj"), s(r#"{"name":"db"}"#)], vec![ensures(lres("db", "db"), "exists")]);
        let user = op(&consume, vec![s("db")], vec![requires(lres("db", "db"), "ready")]);
        let p = json!({ "steps": [create.clone(), wait("db", "db", "ready", &get), user.clone()] });
        let rep = check_plan(&p, &r, &b).unwrap();
        assert!(matches!(rep.outcome, PlanOutcome::Sound), "{:?}", rep.lines);
        // A wait on a resource nothing created: its own requires (exists) is unknown.
        let p = json!({ "steps": [wait("db", "db", "ready", &get), user] });
        assert!(matches!(check_plan(&p, &r, &b).unwrap().outcome, PlanOutcome::Unverifiable(_)));
        // until: absent needs nothing first (the delete may be done already).
        let p = json!({ "steps": [wait("db", "db", "absent", &get)] });
        assert!(matches!(check_plan(&p, &r, &b).unwrap().outcome, PlanOutcome::Sound));
    }

    #[test]
    fn malformed_wait_steps_are_errors() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (_ins, _consume, get) = bare(&mut r, &mut b);
        let mut w = wait("db", "db", "ready", &get);
        w.as_object_mut().unwrap().remove("ready_when");
        assert!(check_plan(&json!({ "steps": [w] }), &r, &b).is_err(), "ready without ready_when");
        let mut w = wait("db", "db", "ready", &get);
        w["probe"]["args"] = json!([{ "kind": "variant", "tag": "Later", "payload": s("s1/x.y") }]);
        assert!(check_plan(&json!({ "steps": [w] }), &r, &b).is_err(), "run-time probe argument");
        let mut w = wait("db", "db", "warm", &get);
        w["until"] = json!("warm");
        assert!(check_plan(&json!({ "steps": [w] }), &r, &b).is_err(), "unknown until");
        let mut w = wait("db", "db", "absent", &get);
        w["limit_seconds"] = json!(0);
        assert!(check_plan(&json!({ "steps": [w] }), &r, &b).is_err(), "zero limit");
        let mut w = wait("db", "db", "absent", &get);
        w["probe"]["args"] = json!([]);
        assert!(check_plan(&json!({ "steps": [w] }), &r, &b).is_err(), "probe arity");
    }

    #[test]
    fn keys_never_read_run_time_values() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (ins, consume, _get) = bare(&mut r, &mut b);
        // A key over a Later argument is an error, not a verdict.
        let p = json!({ "steps": [op(&consume, vec![json!({ "kind": "variant", "tag": "Later", "payload": s("s1/net.self-link") })],
                                     vec![requires(json!({ "class": "db", "key": [{ "kind": "arg", "index": 0 }] }), "exists")])] });
        assert!(check_plan(&p, &r, &b).is_err());
        // A LaterJson template grounds from its literal fields …
        let p = json!({ "steps": [op(&ins, vec![s("proj"), later_json(r#"{"name":"db","network":"{{s1/net.self-link}}"}"#)],
                                     vec![ensures(json!({ "class": "db", "key": [{ "kind": "body-field", "arg": 1, "field": "name" }] }), "exists")])] });
        assert!(matches!(check_plan(&p, &r, &b).unwrap().outcome, PlanOutcome::Sound));
        // … never from a placeholder field.
        let p = json!({ "steps": [op(&ins, vec![s("proj"), later_json(r#"{"name":"{{s1/x.y}}"}"#)],
                                     vec![ensures(json!({ "class": "db", "key": [{ "kind": "body-field", "arg": 1, "field": "name" }] }), "exists")])] });
        assert!(check_plan(&p, &r, &b).is_err());
    }

    #[test]
    fn waves_check_each_step_against_the_start_of_its_wave() {
        let (mut r, mut b) = (HashMap::new(), HashMap::new());
        let (ins, consume, _get) = bare(&mut r, &mut b);
        let create = op(&ins, vec![s("proj"), s(r#"{"name":"db"}"#)], vec![ensures(lres("db", "db"), "exists")]);
        let other = op(&ins, vec![s("proj"), s(r#"{"name":"b"}"#)], vec![ensures(lres("bucket", "b"), "exists")]);
        let reader = op(&consume, vec![s("db")], vec![requires(lres("db", "db"), "exists")]);
        // create ‖ other, then reader: sound.
        let p = json!({ "steps": [create.clone(), other.clone(), reader.clone()], "waves": [[0, 1], [2]] });
        let rep = check_plan(&p, &r, &b).unwrap();
        assert!(matches!(rep.outcome, PlanOutcome::Sound), "{:?}", rep.lines);
        // create ‖ reader: the reader depends on a concurrent step — REJECTED, though the
        // flattened sequence alone would have passed.
        let p = json!({ "steps": [create.clone(), reader.clone()], "waves": [[0, 1]] });
        match check_plan(&p, &r, &b).unwrap().outcome {
            PlanOutcome::Rejected(m) => assert!(m.contains("same wave"), "{m}"),
            _ => panic!("same-wave dependency must reject"),
        }
        assert!(matches!(check_plan(&json!({ "steps": [create.clone(), reader.clone()] }), &r, &b).unwrap().outcome, PlanOutcome::Sound));
        // Two concurrent steps leaving one resource in different states race.
        let delete = op(&consume, vec![s("db")], vec![ensures(lres("db", "db"), "absent")]);
        let p = json!({ "steps": [create.clone(), delete], "waves": [[0, 1]] });
        match check_plan(&p, &r, &b).unwrap().outcome {
            PlanOutcome::Rejected(m) => assert!(m.contains("race"), "{m}"),
            _ => panic!("a race must reject"),
        }
        // Waves that are not the steps in order are malformed.
        assert!(check_plan(&json!({ "steps": [create.clone(), other.clone()], "waves": [[1], [0]] }), &r, &b).is_err());
        assert!(check_plan(&json!({ "steps": [create, other], "waves": [[0]] }), &r, &b).is_err());
    }
}
