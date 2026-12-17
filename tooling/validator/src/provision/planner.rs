//! The planner (evolution/gcp-provisioning-poc proposal 02; design/algorithms.md section 6).
//!
//! `check-plan` verifies an order it is given; the planner produces one. Its input is a set of
//! operation steps with GROUNDED world refinements (the expansion of a plate's recipes), the
//! readiness declarations of the classes involved, and optional extra edges (soft hints). Its
//! output is a plan: `assume` (every requirement no step satisfies), `steps` (the waves
//! flattened), and `waves`. It inserts a wait step where a `ready` requirement is met only by an
//! `exists`, and — for scrub — after every delete when asked.
//!
//! The planner never decides soundness: its plan goes to `check-plan`, whose verdict is the only
//! one that licenses a run. It is deterministic — the same input gives a byte-identical plan, so
//! a plan is a reproducible content-addressed artifact and two parties compare addresses.

use crate::plan::{ground, satisfies, Ground};
use anyhow::{anyhow, Result};
use serde_json::{json, Value as J};
use std::collections::{BTreeMap, BTreeSet};

/// The planner's input: `{ "steps": [...], "readiness": [...], "edges": [[from, to]...] }`.
///
/// - a step is `{label, target, args, refinements, outputs?}` — `label` unique, conventionally
///   `<serving>/<step>`; refinements are ground (`lit`) or positional (`arg`, `body-field` by
///   `arg`), as in a plan overlay;
/// - a readiness declaration is `{class, serving?, probe, args, ready_when, limit_seconds,
///   interval_seconds?}`, whose `args` are value expressions or `{"kind": "resource-key",
///   "index": i}` (the i-th key part of the resource waited on). A declaration with `serving`
///   applies to resources ensured by that serving's steps (its placement may differ); one without
///   applies to the class everywhere;
/// - an edge is an extra ordering (a soft hint): it may add an order, never satisfy a requirement.
pub struct PlanInput {
    pub steps: Vec<J>,
    pub readiness: Vec<J>,
    pub edges: Vec<(String, String)>,
    /// Scrub: follow every delete (an `ensures (g, absent)`) with a wait until absent, and attach
    /// later `requires (g, absent)` to the wait — the observed fact, not the declared one.
    pub wait_absent: bool,
    /// Provision (2026-12-16): follow every create no later step waits on with a final wait until
    /// ready, so a run ends only when everything it made is usable (a class with no readiness
    /// declaration gets none, and the report says so).
    pub wait_ready_all: bool,
}

impl PlanInput {
    pub fn from_json(v: &J, wait_absent: bool, wait_ready_all: bool) -> Result<PlanInput> {
        let arr = |k: &str| v.get(k).and_then(|x| x.as_array()).cloned().unwrap_or_default();
        let steps = arr("steps");
        if steps.is_empty() {
            return Err(anyhow!("the planner's input has no steps"));
        }
        let edges = arr("edges")
            .iter()
            .map(|e| {
                let a = e.get(0).and_then(|x| x.as_str());
                let b = e.get(1).and_then(|x| x.as_str());
                match (a, b) {
                    (Some(a), Some(b)) => Ok((a.to_string(), b.to_string())),
                    _ => Err(anyhow!("an edge is [from-label, to-label], got {e}")),
                }
            })
            .collect::<Result<_>>()?;
        Ok(PlanInput { steps, readiness: arr("readiness"), edges, wait_absent, wait_ready_all })
    }
}

/// What the planner produced: the plan record (no hash yet) and a report, one line per decision.
pub struct Planned {
    pub plan: J,
    pub lines: Vec<String>,
}

fn label_of(step: &J, i: usize) -> Result<String> {
    step.get("label")
        .and_then(|l| l.as_str())
        .map(String::from)
        .ok_or_else(|| anyhow!("planner step {i} has no label — the planner orders by label"))
}

/// The `<label>` references inside a step's run-time arguments: `Later` payloads
/// (`<label>.<output>`) and `{{<label>.<output>}}` placeholders in `LaterJson` templates. Each is a
/// data edge from the producing step (algorithms.md section 6, step 4).
pub fn data_dependencies(step: &J) -> Vec<String> {
    let mut out = BTreeSet::new();
    for a in step.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default() {
        match crate::plan::run_time_tag(&a) {
            Some("Later") => {
                if let Some(p) = a.pointer("/payload/value").and_then(|v| v.as_str()) {
                    if let Some((l, _)) = p.rsplit_once('.') {
                        out.insert(l.to_string());
                    }
                }
            }
            Some("LaterJson") => {
                let t = a.pointer("/payload/value").and_then(|v| v.as_str()).unwrap_or("");
                let mut rest = t;
                while let Some(i) = rest.find("{{") {
                    rest = &rest[i + 2..];
                    let Some(j) = rest.find("}}") else { break };
                    let inner = &rest[..j];
                    if let Some((l, _)) = inner.rsplit_once('.') {
                        if inner != "secret" {
                            out.insert(l.to_string());
                        }
                    }
                    rest = &rest[j + 2..];
                }
            }
            _ => {}
        }
    }
    out.into_iter().collect()
}

fn lit_key(g: &Ground) -> J {
    json!({ "class": g.class, "key": g.key.iter().map(|v| json!({ "kind": "lit", "value": v })).collect::<Vec<_>>() })
}

/// The grounded (requires, ensures) of one step's overlay. Positional parts ground against the
/// step's own arguments; a `var` part names nothing here (the planner has no parameter names) and
/// is an error.
fn contract(step: &J, label: &str) -> Result<(Vec<(Ground, String)>, Vec<(Ground, String)>)> {
    let args: Vec<J> = step.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    let (mut req, mut ens) = (vec![], vec![]);
    for r in step.get("refinements").and_then(|r| r.as_array()).cloned().unwrap_or_default() {
        let g = ground(r.get("resource").ok_or_else(|| anyhow!("{label}: a refinement has no resource"))?, &[], &args)
            .map_err(|e| anyhow!("{label}: {e}"))?;
        let st = r.get("state").and_then(|s| s.as_str()).unwrap_or("").to_string();
        if !crate::plan::STATES.contains(&st.as_str()) {
            return Err(anyhow!("{label}: unknown world state `{st}`"));
        }
        match r.get("kind").and_then(|k| k.as_str()) {
            Some("requires") => req.push((g, st)),
            Some("ensures") => ens.push((g, st)),
            other => return Err(anyhow!("{label}: refinement kind {other:?} is not requires/ensures")),
        }
    }
    Ok((req, ens))
}

/// The serving a label belongs to: the part before the first `/`.
fn serving_of(label: &str) -> &str {
    label.split('/').next().unwrap_or(label)
}

fn readiness_for<'a>(decls: &'a [J], class: &str, serving: &str) -> Option<&'a J> {
    let cls = |d: &&J| d.get("class").and_then(|c| c.as_str()) == Some(class);
    decls
        .iter()
        .filter(cls)
        .find(|d| d.get("serving").and_then(|s| s.as_str()) == Some(serving))
        .or_else(|| decls.iter().filter(cls).find(|d| d.get("serving").is_none()))
}

/// A readiness declaration's probe arguments with `resource-key` parts filled from `g`'s key.
pub(crate) fn key_args(args: &[J], g: &Ground) -> Result<Vec<J>> {
    args.iter().map(|a| key_arg(a, &g.key).map_err(|e| anyhow!("readiness of `{}` ({}): {e}", g.class, g.render()))).collect()
}

/// One readiness argument for a resource with key `key`: a `resource-key` is that key part; a
/// `concat` holding key parts (2026-12-16: an operations-list filter naming the resource) is
/// joined into one string; anything else is already ground.
pub(crate) fn key_arg(a: &J, key: &[J]) -> Result<J> {
    match a.get("kind").and_then(|k| k.as_str()) {
        Some("resource-key") => {
            let i = a.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
            key.get(i).cloned().ok_or_else(|| anyhow!("reads key part {i}, but the key has {}", key.len()))
        }
        Some("concat") => {
            let mut text = String::new();
            for p in a.get("parts").and_then(|p| p.as_array()).cloned().unwrap_or_default() {
                let v = key_arg(&p, key)?;
                match v.get("value") {
                    Some(J::String(s)) => text.push_str(s),
                    Some(x @ (J::Number(_) | J::Bool(_))) => text.push_str(&x.to_string()),
                    _ => return Err(anyhow!("a concat part must be a scalar, got {v}")),
                }
            }
            Ok(json!({ "kind": "string", "value": text }))
        }
        _ => Ok(a.clone()),
    }
}

/// A declaration's settled read (2026-12-16), grounded for `g`: `{target, args, absent}`, if
/// declared. The resource is ready only while `absent` is missing from this read's document
/// (no operation still running against it).
pub(crate) fn settled_for(decl: &J, g: &Ground) -> Result<Option<J>> {
    let Some(s) = decl.get("settled") else { return Ok(None) };
    let target = s.get("probe").or_else(|| s.get("target")).cloned().unwrap_or(J::Null);
    let args = key_args(&s.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default(), g)?;
    Ok(Some(json!({ "target": target, "args": args, "absent": s.get("absent").cloned().unwrap_or(J::Null) })))
}

/// A declaration's IAM membership test (2026-12-17), grounded for `g`: `{role, member}` as string
/// values, if declared.
pub(crate) fn member_of_for(decl: &J, g: &Ground) -> Result<Option<J>> {
    let Some(m) = decl.get("member_of") else { return Ok(None) };
    let part = |k: &str| key_arg(m.get(k).unwrap_or(&J::Null), &g.key).map_err(|e| anyhow!("readiness of `{}` ({}): member_of: {e}", g.class, g.render()));
    Ok(Some(json!({ "role": part("role")?, "member": part("member")? })))
}

/// A declaration's document read (2026-12-15), grounded for `g`: `{target, args}`, if declared.
pub(crate) fn document_for(decl: &J, g: &Ground) -> Result<Option<J>> {
    let Some(d) = decl.get("document") else { return Ok(None) };
    let target = d.get("probe").or_else(|| d.get("target")).cloned().unwrap_or(J::Null);
    let args = key_args(&d.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default(), g)?;
    Ok(Some(json!({ "target": target, "args": args })))
}

/// Build a wait step for ground resource `g` from its class's readiness declaration.
fn wait_step(g: &Ground, until: &str, decl: &J, label: &str) -> Result<J> {
    let probe = decl.get("probe").and_then(|p| p.as_str()).ok_or_else(|| anyhow!("readiness of `{}` has no probe", g.class))?;
    let args = key_args(&decl.get("args").and_then(|a| a.as_array()).cloned().unwrap_or_default(), g)?;
    let limit = decl.get("limit_seconds").and_then(|v| v.as_i64()).ok_or_else(|| anyhow!("readiness of `{}` has no limit_seconds", g.class))?;
    let interval = decl.get("interval_seconds").and_then(|v| v.as_i64()).unwrap_or(15);
    let mut w = json!({
        "kind": "wait", "label": label, "resource": lit_key(g), "until": until,
        "probe": { "target": probe, "args": args },
        "interval_seconds": interval, "limit_seconds": limit,
    });
    if let Some(m) = member_of_for(decl, g)? {
        // An IAM binding: the membership test is both its readiness and its absence.
        w["member_of"] = m;
    } else if until == "ready" {
        w["ready_when"] = decl.get("ready_when").cloned().ok_or_else(|| anyhow!("readiness of `{}` has no ready_when", g.class))?;
        if let Some(eq) = decl.pointer("/ready_when/equals") {
            w["ready_when"]["equals"] = key_arg(eq, &g.key).map_err(|e| anyhow!("readiness of `{}` ({}): ready_when: {e}", g.class, g.render()))?;
        }
        if let Some(d) = document_for(decl, g)? {
            w["document"] = d;
        }
        if let Some(s) = settled_for(decl, g)? {
            w["settled"] = s;
        }
    }
    if let Some(e) = decl.get("exists_when") {
        w["exists_when"] = e.clone();
    }
    if let Some(a) = decl.get("absent_on") {
        w["absent_on"] = a.clone();
    }
    Ok(w)
}

fn render_key(g: &Ground) -> String {
    g.key
        .iter()
        .map(|v| v.get("value").and_then(|x| x.as_str()).map(String::from).unwrap_or_else(|| v.to_string()))
        .collect::<Vec<_>>()
        .join(",")
}

/// Plan the steps. See the module doc and algorithms.md section 6; named failures:
/// `duplicate-label`, `ambiguous-ensures`, `no-readiness-declaration`, `unknown-edge`,
/// `dependency-cycle`.
pub fn plan(input: &PlanInput) -> Result<Planned> {
    let mut lines = Vec::new();
    // Nodes: label -> step JSON (operation steps first; wait steps added as created).
    let mut nodes: BTreeMap<String, J> = BTreeMap::new();
    let mut contracts: BTreeMap<String, (Vec<(Ground, String)>, Vec<(Ground, String)>)> = BTreeMap::new();
    for (i, s) in input.steps.iter().enumerate() {
        let l = label_of(s, i)?;
        if nodes.contains_key(&l) {
            return Err(anyhow!("duplicate-label: `{l}` names two steps"));
        }
        contracts.insert(l.clone(), contract(s, &l)?);
        nodes.insert(l, s.clone());
    }
    let mut edges: BTreeSet<(String, String)> = BTreeSet::new();
    let mut assume: Vec<(Ground, String)> = Vec::new();

    // Who ensures what (operation steps only). Deterministic: BTreeMap order.
    let ensurers = |g: &Ground, pred: &dyn Fn(&str) -> bool, except: &str| -> Vec<(String, String)> {
        contracts
            .iter()
            .filter(|(l, _)| l.as_str() != except)
            .flat_map(|(l, (_, ens))| ens.iter().filter(|(eg, es)| eg == g && pred(es)).map(move |(_, es)| (l.clone(), es.clone())))
            .collect()
    };

    // Scrub: a wait until absent after every delete.
    let mut absent_waits: Vec<(Ground, String)> = Vec::new();
    if input.wait_absent {
        let mut seen: Vec<Ground> = Vec::new();
        for (l, (_, ens)) in &contracts {
            for (g, st) in ens {
                if st != "absent" || seen.contains(g) {
                    continue;
                }
                let deleters = ensurers(g, &|s| s == "absent", "");
                if deleters.len() > 1 {
                    return Err(anyhow!(
                        "ambiguous-ensures: {} is ensured absent by {} — two steps claim one resource",
                        g.render(),
                        deleters.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join(" and ")
                    ));
                }
                let decl = readiness_for(&input.readiness, &g.class, serving_of(l))
                    .ok_or_else(|| anyhow!("no-readiness-declaration: class `{}` (needed to observe {} absent)", g.class, g.render()))?;
                let wl = format!("wait/{}/{}/absent", g.class, render_key(g));
                nodes.insert(wl.clone(), wait_step(g, "absent", decl, &wl)?);
                edges.insert((l.clone(), wl.clone()));
                lines.push(format!("wait   {wl}  after {l} (observe the delete)"));
                absent_waits.push((g.clone(), wl));
                seen.push(g.clone());
            }
        }
    }

    let mut ready_waits: Vec<(Ground, String)> = Vec::new();
    for (t, (req, _)) in contracts.clone() {
        for (g, want) in req {
            // Absent, observed: attach to the wait, not the delete.
            if want == "absent" {
                if let Some((_, wl)) = absent_waits.iter().find(|(wg, _)| *wg == g) {
                    edges.insert((wl.clone(), t.clone()));
                    lines.push(format!("edge   {wl} -> {t}  ({} = absent, observed)", g.render()));
                    continue;
                }
            }
            let cands = ensurers(&g, &|s| satisfies(s, &want), &t);
            if cands.len() > 1 {
                return Err(anyhow!(
                    "ambiguous-ensures: {t} requires {} = {want}, ensured by {} — two steps claim one resource",
                    g.render(),
                    cands.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join(" and ")
                ));
            }
            if let Some((e, _)) = cands.first() {
                edges.insert((e.clone(), t.clone()));
                lines.push(format!("edge   {e} -> {t}  ({} = {want})", g.render()));
                continue;
            }
            if want == "ready" {
                let creators = ensurers(&g, &|s| s == "exists", &t);
                if creators.len() > 1 {
                    return Err(anyhow!(
                        "ambiguous-ensures: {} is created by {}",
                        g.render(),
                        creators.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join(" and ")
                    ));
                }
                if let Some((e, _)) = creators.first() {
                    let wl = match ready_waits.iter().find(|(wg, _)| *wg == g) {
                        Some((_, wl)) => wl.clone(),
                        None => {
                            let decl = readiness_for(&input.readiness, &g.class, serving_of(e)).ok_or_else(|| {
                                anyhow!("no-readiness-declaration: class `{}` ({t} requires {} = ready; {e} only creates it)", g.class, g.render())
                            })?;
                            let wl = format!("wait/{}/{}", g.class, render_key(&g));
                            nodes.insert(wl.clone(), wait_step(&g, "ready", decl, &wl)?);
                            edges.insert((e.clone(), wl.clone()));
                            lines.push(format!("wait   {wl}  after {e} (until ready)"));
                            ready_waits.push((g.clone(), wl.clone()));
                            wl
                        }
                    };
                    edges.insert((wl.clone(), t.clone()));
                    lines.push(format!("edge   {wl} -> {t}  ({} = ready, observed)", g.render()));
                    continue;
                }
            }
            if !assume.iter().any(|(ag, aw)| *ag == g && *aw == want) {
                lines.push(format!("assume {} = {want}  (no step establishes it; {t} requires it)", g.render()));
                assume.push((g, want));
            }
        }
    }

    // Provision: a final wait until ready for every create nothing else waits on.
    if input.wait_ready_all {
        for (l, (_, ens)) in &contracts {
            for (g, st) in ens {
                if st != "exists" || ready_waits.iter().any(|(wg, _)| wg == g) || !ensurers(g, &|s| s == "ready", "").is_empty() {
                    continue;
                }
                let Some(decl) = readiness_for(&input.readiness, &g.class, serving_of(l)) else {
                    lines.push(format!("nowait {}  after {l} (no readiness declaration for class `{}`)", g.render(), g.class));
                    continue;
                };
                let wl = format!("wait/{}/{}", g.class, render_key(g));
                nodes.insert(wl.clone(), wait_step(g, "ready", decl, &wl)?);
                edges.insert((l.clone(), wl.clone()));
                lines.push(format!("wait   {wl}  after {l} (until ready, final)"));
                ready_waits.push((g.clone(), wl));
            }
        }
    }

    // Data edges from run-time arguments, then soft hints.
    for (l, s) in nodes.clone() {
        for dep in data_dependencies(&s) {
            if !nodes.contains_key(&dep) {
                return Err(anyhow!("unknown-edge: {l} reads an output of `{dep}`, which is not a step"));
            }
            edges.insert((dep.clone(), l.clone()));
            lines.push(format!("data   {dep} -> {l}"));
        }
    }
    // A hint from a step also covers the waits that observe it: "retire A before B" means A's
    // resources are confirmed gone before B starts, not merely that A's delete call returned.
    let waits_after: BTreeMap<String, Vec<String>> = edges
        .iter()
        .filter(|(_, w)| w.starts_with("wait/") && nodes.get(w).and_then(|n| n.get("kind")).and_then(|k| k.as_str()) == Some("wait"))
        .fold(BTreeMap::new(), |mut m, (a, w)| {
            m.entry(a.clone()).or_insert_with(Vec::new).push(w.clone());
            m
        });
    for (a, b) in &input.edges {
        if !nodes.contains_key(a) || !nodes.contains_key(b) {
            return Err(anyhow!("unknown-edge: hint {a} -> {b} names a step that does not exist"));
        }
        edges.insert((a.clone(), b.clone()));
        lines.push(format!("hint   {a} -> {b}"));
        for w in waits_after.get(a).cloned().unwrap_or_default() {
            if &w != b {
                edges.insert((w.clone(), b.clone()));
                lines.push(format!("hint   {w} -> {b}  (the wait observing {a})"));
            }
        }
    }

    // Waves: Kahn's algorithm; within a wave, label order.
    let mut placed: BTreeSet<String> = BTreeSet::new();
    let mut waves: Vec<Vec<String>> = Vec::new();
    while placed.len() < nodes.len() {
        let wave: Vec<String> = nodes
            .keys()
            .filter(|n| !placed.contains(*n))
            .filter(|n| edges.iter().filter(|(_, b)| b == *n).all(|(a, _)| placed.contains(a)))
            .cloned()
            .collect();
        if wave.is_empty() {
            let stuck: Vec<&String> = nodes.keys().filter(|n| !placed.contains(*n)).collect();
            return Err(anyhow!("dependency-cycle among {}", stuck.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
        }
        placed.extend(wave.iter().cloned());
        waves.push(wave);
    }
    let flat: Vec<String> = waves.iter().flatten().cloned().collect();
    let index: BTreeMap<&String, usize> = flat.iter().enumerate().map(|(i, l)| (l, i)).collect();
    for (k, w) in waves.iter().enumerate() {
        lines.push(format!("wave {k}  {}", w.join(", ")));
    }
    let steps: Vec<J> = flat.iter().map(|l| nodes[l].clone()).collect();
    let plan = json!({
        "kind": "plan",
        "schema_version": "0.1.0",
        "assume": assume.iter().map(|(g, s)| json!({ "resource": lit_key(g), "state": s })).collect::<Vec<_>>(),
        "steps": steps,
        "waves": waves.iter().map(|w| w.iter().map(|l| index[l]).collect::<Vec<_>>()).collect::<Vec<_>>(),
    });
    Ok(Planned { plan, lines })
}

/// Address a plan: `plan_` over the JCS form with `hash` stripped (spec/world-state.md).
pub fn with_hash(mut plan: J) -> Result<J> {
    let h = crate::hash_artifact_with_kind(&plan, crate::ArtifactKind::Plan)?;
    plan["hash"] = json!(h);
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> J {
        json!({ "kind": "string", "value": v })
    }
    fn res(class: &str, key: &str) -> J {
        json!({ "class": class, "key": [{ "kind": "lit", "value": s(key) }] })
    }
    fn r(kind: &str, class: &str, key: &str, st: &str) -> J {
        json!({ "kind": kind, "resource": res(class, key), "state": st })
    }
    fn step(label: &str, args: Vec<J>, refs: Vec<J>) -> J {
        json!({ "label": label, "target": format!("fn_{}", "a".repeat(64)), "args": args, "refinements": refs })
    }
    fn readiness(class: &str) -> J {
        json!({ "class": class, "probe": format!("fn_{}", "b".repeat(64)), "args": [s("proj"), { "kind": "resource-key", "index": 0 }],
                "ready_when": { "path": ["state"], "equals": s("RUNNABLE") }, "limit_seconds": 900 })
    }
    fn input(steps: Vec<J>, readiness: Vec<J>) -> PlanInput {
        PlanInput { steps, readiness, edges: vec![], wait_absent: false, wait_ready_all: false }
    }
    fn wave_labels(p: &Planned) -> Vec<Vec<String>> {
        let steps = p.plan["steps"].as_array().unwrap();
        p.plan["waves"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w.as_array().unwrap().iter().map(|i| steps[i.as_u64().unwrap() as usize]["label"].as_str().unwrap().to_string()).collect())
            .collect()
    }

    #[test]
    fn a_ready_requirement_met_only_by_a_create_gets_a_wait() {
        let steps = vec![
            step("s2/user", vec![], vec![r("requires", "sql", "db", "ready")]),
            step("s2/create", vec![], vec![r("ensures", "sql", "db", "exists")]),
            step("s1/net", vec![], vec![r("ensures", "net", "n", "exists")]),
        ];
        let p = plan(&input(steps, vec![readiness("sql")])).unwrap();
        assert_eq!(
            wave_labels(&p),
            vec![vec!["s1/net".to_string(), "s2/create".into()], vec!["wait/sql/db".into()], vec!["s2/user".into()]]
        );
        let w = &p.plan["steps"][2];
        assert_eq!(w["kind"], "wait");
        assert_eq!(w["probe"]["args"][1], s("db"), "resource-key substituted");
        assert_eq!(w["limit_seconds"], 900);
        assert!(p.plan["assume"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_settled_read_with_the_key_inside_a_concat_grounds_per_resource() {
        let key = json!({ "kind": "resource-key", "index": 0 });
        let mut rd = readiness("net");
        rd["settled"] = json!({ "probe": format!("fn_{}", "c".repeat(64)),
            "args": [s("proj"), { "kind": "concat", "parts": [s("(targetLink = \"https://x/networks/"), key, s("\") AND (status != DONE)")] }],
            "absent": ["items"] });
        let steps = vec![
            step("s1/net", vec![], vec![r("ensures", "net", "vpc", "exists")]),
            step("s1/subnet", vec![], vec![r("requires", "net", "vpc", "ready")]),
        ];
        let p = plan(&input(steps, vec![rd])).unwrap();
        let w = &p.plan["steps"][1];
        assert_eq!(w["kind"], "wait");
        assert_eq!(w["settled"]["args"][1], s("(targetLink = \"https://x/networks/vpc\") AND (status != DONE)"));
        assert_eq!(w["settled"]["absent"], json!(["items"]));
        // A key part beyond the resource's key is a named failure, not a guess.
        let bad = json!({ "kind": "concat", "parts": [s("x/"), { "kind": "resource-key", "index": 3 }] });
        assert!(key_arg(&bad, &[s("vpc")]).err().unwrap().to_string().contains("key part 3"));
    }

    #[test]
    fn a_ready_when_naming_the_resource_grounds_per_resource() {
        let mut rd = readiness("topic");
        rd["ready_when"] = json!({ "path": ["name"], "equals": { "kind": "concat", "parts": [s("projects/p/topics/"), { "kind": "resource-key", "index": 0 }] } });
        let steps = vec![
            step("s1/t", vec![], vec![r("ensures", "topic", "events", "exists")]),
            step("s1/sub", vec![], vec![r("requires", "topic", "events", "ready")]),
        ];
        let p = plan(&input(steps, vec![rd])).unwrap();
        assert_eq!(p.plan["steps"][1]["ready_when"]["equals"], s("projects/p/topics/events"));
    }

    #[test]
    fn final_waits_cover_every_create_nothing_else_waits_on() {
        let steps = vec![
            step("s1/net", vec![], vec![r("ensures", "net", "vpc", "exists")]),
            step("s1/subnet", vec![], vec![r("requires", "net", "vpc", "ready"), r("ensures", "net", "sub", "exists")]),
            step("s1/tag", vec![], vec![r("ensures", "tag", "t", "exists")]),
        ];
        // Off: only the required wait.
        let p = plan(&input(steps.clone(), vec![readiness("net")])).unwrap();
        assert_eq!(wave_labels(&p), vec![vec!["s1/net".to_string(), "s1/tag".into()], vec!["wait/net/vpc".into()], vec!["s1/subnet".into()]]);
        // On: the subnet gets a final wait; the network keeps its one wait; `tag` has no declaration.
        let mut i = input(steps, vec![readiness("net")]);
        i.wait_ready_all = true;
        let p = plan(&i).unwrap();
        assert_eq!(
            wave_labels(&p),
            vec![vec!["s1/net".to_string(), "s1/tag".into()], vec!["wait/net/vpc".into()], vec!["s1/subnet".into()], vec!["wait/net/sub".into()]]
        );
        assert!(p.lines.iter().any(|l| l.starts_with("nowait") && l.contains("tag")), "{:?}", p.lines);
    }

    #[test]
    fn the_plan_it_produces_checks_sound_with_waves() {
        // Over real records (bare, ingested-style), so check_plan can grade the planner's output.
        let mut records = std::collections::HashMap::new();
        let mut bodies = std::collections::HashMap::new();
        let mut mk = |name: &str, n: usize| -> String {
            let params: Vec<J> = (0..n).map(|i| json!({ "name": format!("p{i}") })).collect();
            let body = json!({ "kind": "lambda", "params": params, "body": { "kind": "var", "name": "p0" } });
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
        };
        let (op1, op2) = (mk("op1", 1), mk("op2", 2));
        let sp = |label: &str, t: &str, args: Vec<J>, refs: Vec<J>| {
            json!({ "label": label, "target": t, "args": args, "refinements": refs })
        };
        let steps = vec![
            sp("s1/create", &op1, vec![s("db")], vec![r("ensures", "sql", "db", "exists")]),
            sp("s1/user", &op1, vec![s("db")], vec![r("requires", "sql", "db", "ready"), r("ensures", "user", "db", "exists")]),
            sp("s2/svc", &op2, vec![s("svc"), json!({ "kind": "variant", "tag": "Later", "payload": s("s1/create.ip") })],
               vec![r("requires", "sql", "db", "ready")]),
        ];
        let mut rd = readiness("sql");
        rd["probe"] = json!(op2);
        let p = plan(&input(steps, vec![rd])).unwrap();
        let rep = crate::check_plan(&p.plan, &records, &bodies).unwrap();
        assert!(matches!(rep.outcome, crate::PlanOutcome::Sound), "{:?}\n{:?}", rep.lines, p.lines);
        assert_eq!(wave_labels(&p), vec![vec!["s1/create".to_string()], vec!["wait/sql/db".into()], vec!["s1/user".into(), "s2/svc".into()]]);
    }

    #[test]
    fn unmet_requirements_become_assumptions_once() {
        let steps = vec![
            step("a/x", vec![], vec![r("requires", "net", "n", "exists")]),
            step("a/y", vec![], vec![r("requires", "net", "n", "exists")]),
        ];
        let p = plan(&input(steps, vec![])).unwrap();
        assert_eq!(p.plan["assume"].as_array().unwrap().len(), 1);
        assert_eq!(wave_labels(&p), vec![vec!["a/x".to_string(), "a/y".into()]]);
    }

    #[test]
    fn named_failures() {
        // Two creators of one resource.
        let steps = vec![
            step("a/x", vec![], vec![r("ensures", "net", "n", "exists")]),
            step("a/y", vec![], vec![r("ensures", "net", "n", "exists")]),
            step("a/z", vec![], vec![r("requires", "net", "n", "exists")]),
        ];
        assert!(plan(&input(steps, vec![])).err().unwrap().to_string().starts_with("ambiguous-ensures"));
        // A ready requirement with no declaration.
        let steps = vec![
            step("a/x", vec![], vec![r("ensures", "sql", "db", "exists")]),
            step("a/z", vec![], vec![r("requires", "sql", "db", "ready")]),
        ];
        assert!(plan(&input(steps, vec![])).err().unwrap().to_string().starts_with("no-readiness-declaration"));
        // A cycle.
        let steps = vec![
            step("a/x", vec![], vec![r("requires", "p", "1", "exists"), r("ensures", "q", "1", "exists")]),
            step("a/y", vec![], vec![r("requires", "q", "1", "exists"), r("ensures", "p", "1", "exists")]),
        ];
        assert!(plan(&input(steps, vec![])).err().unwrap().to_string().starts_with("dependency-cycle"));
        // A data reference to no step.
        let steps = vec![step("a/x", vec![json!({ "kind": "variant", "tag": "Later", "payload": s("a/ghost.out") })], vec![])];
        assert!(plan(&input(steps, vec![])).err().unwrap().to_string().starts_with("unknown-edge"));
        // Duplicate labels.
        let steps = vec![step("a/x", vec![], vec![]), step("a/x", vec![], vec![])];
        assert!(plan(&input(steps, vec![])).err().unwrap().to_string().starts_with("duplicate-label"));
    }

    #[test]
    fn scrub_waits_after_each_delete_and_orders_through_the_wait() {
        let steps = vec![
            step("s1/net-delete", vec![], vec![r("requires", "conn", "n", "absent"), r("ensures", "net", "n", "absent")]),
            step("s1/conn-delete", vec![], vec![r("ensures", "conn", "n", "absent")]),
        ];
        let mut i = input(steps, vec![readiness("conn"), readiness("net")]);
        i.wait_absent = true;
        let p = plan(&i).unwrap();
        assert_eq!(
            wave_labels(&p),
            vec![
                vec!["s1/conn-delete".to_string()],
                vec!["wait/conn/n/absent".into()],
                vec!["s1/net-delete".into()],
                vec!["wait/net/n/absent".into()]
            ]
        );
    }

    #[test]
    fn data_dependencies_read_later_and_template_placeholders() {
        let st = json!({ "args": [
            { "kind": "variant", "tag": "Later", "payload": s("s1/net.self-link") },
            { "kind": "variant", "tag": "LaterJson", "payload": s(r#"{"a":"{{s2/x.y}}","p":"{{secret}}","b":"{{s1/net.self-link}}"}"#) },
            s("plain") ] });
        assert_eq!(data_dependencies(&st), vec!["s1/net".to_string(), "s2/x".into()]);
    }

    #[test]
    fn deterministic() {
        let mk = || {
            input(
                vec![
                    step("s2/user", vec![], vec![r("requires", "sql", "db", "ready")]),
                    step("s2/create", vec![], vec![r("ensures", "sql", "db", "exists")]),
                ],
                vec![readiness("sql")],
            )
        };
        let a = with_hash(plan(&mk()).unwrap().plan).unwrap();
        let b = with_hash(plan(&mk()).unwrap().plan).unwrap();
        assert_eq!(a, b);
        assert!(a["hash"].as_str().unwrap().starts_with("plan_"));
    }
}
