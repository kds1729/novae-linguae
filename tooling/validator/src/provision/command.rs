//! The provisioning command, scrub and audit (evolution/gcp-provisioning-poc design/algorithms.md
//! sections 2, 5 and 7; charter R13–R20).
//!
//! `provision(N, L, I)` takes exactly three content addresses — a needs list, a plate, an
//! instance — and derives everything else from the records they reference: coverage, the
//! instance check, expansion of every serving's recipe into grounded steps, the plan, the check,
//! the kitchen, the receipt. `scrub(K)` takes one, a provisioning receipt, and tears down what it
//! records in reverse dependency order, confirming every resource gone. `audit(K)` probes every
//! resource K recorded and reports any that still stand.
//!
//! Nothing here chooses, searches or substitutes: a missing or mismatched record stops the run by
//! name before any effect (principle 1). Prototype scope (phase 3): dishes without components,
//! no carried servings, no policy layer beyond the caller's grants.
//!
//! A dry run (`Env::dry_run`) goes as far as the check and the observation of every assumption
//! (reads only), lists the steps it would run, and stops: no effect, no receipt. `scrub` may
//! leave named servings standing (`keep`); the check then refuses any delete that still depends
//! on them, and the scrub receipt records them as `kept`.

use super::kitchen::{self, RunReport, StepStatus};
use super::planner;
use crate::interp::{decode_value, eval_predicate_env, Val};
use crate::plan::{ground, observe_with, Readiness};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value as J};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

// ---------------------------------------------------------------------------- records

/// Every record in a directory, by content address, each address re-derived on load (a record
/// whose address does not match its content is refused: the store is untrusted).
pub struct Library {
    pub all: HashMap<String, J>,
    pub fns: HashMap<String, J>,
    pub bodies: HashMap<String, J>,
}

/// The address of a design-layer record: `<prefix>_` + BLAKE3 over the JCS form with `hash`
/// (and, for signed records, `signature`) removed — the same rule as every commons artifact.
pub fn address_of(prefix: &str, obj: &J) -> Result<String> {
    let mut o = obj.clone();
    if let Some(m) = o.as_object_mut() {
        m.remove("hash");
        if prefix == "patt" || prefix == "stmt" {
            m.remove("signature");
        }
    }
    Ok(format!("{prefix}_{}", blake3::hash(&crate::canonicalize(&o)?).to_hex()))
}

pub fn with_address(prefix: &str, mut obj: J) -> Result<J> {
    let h = address_of(prefix, &obj)?;
    obj["hash"] = json!(h);
    Ok(obj)
}

const DESIGN_PREFIXES: [&str; 11] = ["kind", "dish", "rcp", "needs", "prof", "plate", "inst", "rcpt", "patt", "stmt", "type"];

impl Library {
    pub fn load(dir: &Path) -> Result<Library> {
        let mut all = HashMap::new();
        for entry in std::fs::read_dir(dir).map_err(|e| anyhow!("reading {}: {e}", dir.display()))? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let v = crate::read_json(&path)?;
            let Some(h) = v.get("hash").and_then(|h| h.as_str()).map(String::from) else { continue };
            let prefix = h.split('_').next().unwrap_or("");
            if DESIGN_PREFIXES.contains(&prefix) && prefix != "type" {
                let want = address_of(prefix, &v)?;
                if want != h {
                    bail!("address-mismatch: {} claims {h} but its content addresses to {want}", path.display());
                }
            }
            all.insert(h, v);
        }
        Ok(Library { all, fns: crate::build_record_map(dir)?, bodies: crate::build_link_map(dir)? })
    }

    pub fn get(&self, addr: &str, prefix: &str) -> Result<&J> {
        if !addr.starts_with(&format!("{prefix}_")) {
            bail!("not-a-{prefix}: `{addr}` is not a {prefix}_ address");
        }
        self.all.get(addr).ok_or_else(|| anyhow!("unresolved: {addr} is not in the records directory"))
    }
}

fn arr(v: &J, k: &str) -> Vec<J> {
    v.get(k).and_then(|x| x.as_array()).cloned().unwrap_or_default()
}
fn st(v: &J, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}
fn sv(s: &str) -> J {
    json!({ "kind": "string", "value": s })
}

// ---------------------------------------------------------------------------- serving context

/// One serving, resolved: its dish and recipe, its literal names and placement from the instance.
struct Serving {
    id: String,
    dish_addr: String,
    recipe_addr: String,
    dish: J,
    recipe: J,
    names: BTreeMap<String, String>,
    derived: BTreeMap<(String, String), String>,
    placement: J,
}

/// The plate's wires as (input serving, input port) -> (output serving, output port).
type WireMap = BTreeMap<(String, String), (String, String)>;

fn wire_map(plate: &J) -> Result<WireMap> {
    let mut m = WireMap::new();
    for w in arr(plate, "wires") {
        let i = (w.pointer("/input/serving").and_then(|x| x.as_str()).unwrap_or("").to_string(), w.pointer("/input/port").and_then(|x| x.as_str()).unwrap_or("").to_string());
        let o = (w.pointer("/output/serving").and_then(|x| x.as_str()).unwrap_or("").to_string(), w.pointer("/output/port").and_then(|x| x.as_str()).unwrap_or("").to_string());
        if let Some(prev) = m.get(&i) {
            if *prev != o {
                bail!("wire-conflict: input {}.{} is bound twice", i.0, i.1);
            }
        }
        m.insert(i, o);
    }
    Ok(m)
}

fn servings(lib: &Library, plate: &J, instance: &J) -> Result<Vec<Serving>> {
    let inst: BTreeMap<String, J> = arr(instance, "servings").into_iter().map(|s| (st(&s, "id"), s)).collect();
    let mut out = Vec::new();
    for s in arr(plate, "servings") {
        let id = st(&s, "id");
        if s.get("carried").is_some() {
            bail!("unsupported: serving {id} is carried — carried servings are not in the phase-3 prototype");
        }
        let dish_addr = st(&s, "dish");
        let dish = lib.get(&dish_addr, "dish")?.clone();
        let recipe_addr = st(&dish, "recipe");
        let recipe = lib.get(&recipe_addr, "rcp")?.clone();
        if !arr(&recipe, "components").is_empty() {
            bail!("unsupported: dish {dish_addr} has components — composite dishes are not in the phase-3 prototype");
        }
        let is = inst.get(&id).ok_or_else(|| anyhow!("instance-incomplete: the instance has no serving {id}"))?;
        let mut names = BTreeMap::new();
        let mut derived = BTreeMap::new();
        for e in arr(is, "names") {
            let path: Vec<String> = arr(&e, "path").iter().filter_map(|p| p.as_str().map(String::from)).collect();
            let key = path.join(".");
            let value = st(&e, "value");
            match e.get("suffix").and_then(|x| x.as_str()) {
                Some(suf) => {
                    derived.insert((key, suf.to_string()), value);
                }
                None => {
                    if names.insert(key.clone(), value).is_some() {
                        bail!("instance-incomplete: serving {id} names `{key}` twice");
                    }
                }
            }
        }
        out.push(Serving { id, dish_addr, recipe_addr, dish, recipe, names, derived, placement: is.get("placement").cloned().unwrap_or(json!({})) });
    }
    if inst.len() != out.len() {
        bail!("instance-incomplete: the instance has {} servings, the plate {}", inst.len(), out.len());
    }
    Ok(out)
}

// ---------------------------------------------------------------------------- coverage (section 2)

fn bindings_of(provides: &J) -> Result<BTreeMap<String, Val>> {
    let mut m = BTreeMap::new();
    for f in arr(provides, "fields") {
        m.insert(st(&f, "name"), decode_value(f.get("value").ok_or_else(|| anyhow!("provides field without a value"))?)?);
    }
    Ok(m)
}

fn holds(pred: &J, b: &BTreeMap<String, Val>) -> bool {
    matches!(eval_predicate_env(pred, b, &None), Some(Val::Bool(true)))
}

/// R14: every need covered by exactly one serving whose dish is of the need's kind and satisfies
/// need ∧ profile; every serving covers a need; sharing only where the profile permits; every
/// plate wire type-checked; every dish wire input bound exactly once; every need wire realized.
fn coverage(lib: &Library, needs: &J, plate: &J, profile: &J, servs: &[Serving]) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    let by_id: BTreeMap<&str, &Serving> = servs.iter().map(|s| (s.id.as_str(), s)).collect();
    let cov: Vec<(String, String)> = arr(plate, "coverage").iter().map(|c| (st(c, "need"), st(c, "serving"))).collect();
    let mut serving_of_need = BTreeMap::new();
    let mut needs_of_serving: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for need in arr(needs, "needs") {
        let name = st(&need, "name");
        let hits: Vec<&(String, String)> = cov.iter().filter(|(n, _)| *n == name).collect();
        if hits.len() != 1 {
            bail!("coverage-failed: need `{name}` is covered by {} servings (exactly one is required)", hits.len());
        }
        let sid = hits[0].1.clone();
        let s = by_id.get(sid.as_str()).ok_or_else(|| anyhow!("coverage-failed: need `{name}` names serving {sid}, not on the plate"))?;
        let kind = st(&need, "of_kind");
        if st(&s.dish, "of_kind") != kind {
            bail!("coverage-failed: need `{name}` is of kind {kind}, serving {sid}'s dish is of {}", st(&s.dish, "of_kind"));
        }
        lib.get(&kind, "kind")?;
        let b = bindings_of(s.dish.get("provides").unwrap_or(&J::Null))?;
        if !holds(need.get("constraints").unwrap_or(&json!({ "kind": "lit", "value": true })), &b) {
            bail!("coverage-failed: serving {sid}'s dish does not satisfy need `{name}`");
        }
        for c in arr(profile, "constraints").iter().filter(|c| st(c, "of_kind") == kind) {
            if !holds(c.get("predicate").unwrap_or(&J::Null), &b) {
                bail!("coverage-failed: serving {sid}'s dish does not satisfy the profile `{}` for need `{name}`", st(profile, "name"));
            }
        }
        lines.push(format!("covered   {name} by {sid} (need ∧ profile hold on the dish's provides)"));
        needs_of_serving.entry(sid.clone()).or_default().push(name.clone());
        serving_of_need.insert(name, sid);
    }
    for s in servs {
        match needs_of_serving.get(&s.id) {
            None => bail!("coverage-failed: serving {} covers no need", s.id),
            Some(ns) if ns.len() > 1 && arr(profile, "sharing").is_empty() => {
                bail!("sharing-not-permitted: serving {} covers {} — the profile permits no sharing", s.id, ns.join(", "))
            }
            _ => {}
        }
    }
    let wires = wire_map(plate)?;
    let canon = |t: &J| crate::canonicalize(t).unwrap_or_default();
    for ((isid, iport), (osid, oport)) in &wires {
        let is = by_id.get(isid.as_str()).ok_or_else(|| anyhow!("wire-type-mismatch: wire into unknown serving {isid}"))?;
        let os = by_id.get(osid.as_str()).ok_or_else(|| anyhow!("wire-type-mismatch: wire from unknown serving {osid}"))?;
        let it = arr(is.dish.get("inputs").unwrap_or(&J::Null), "wires").into_iter().find(|w| st(w, "name") == *iport).ok_or_else(|| anyhow!("wire-type-mismatch: {isid} has no input port `{iport}`"))?;
        let ot = arr(&os.dish, "outputs").into_iter().find(|w| st(w, "name") == *oport).ok_or_else(|| anyhow!("wire-type-mismatch: {osid} has no output port `{oport}`"))?;
        if canon(&it["type"]) != canon(&ot["type"]) {
            bail!("wire-type-mismatch: {osid}.{oport} does not have the type of {isid}.{iport}");
        }
        lines.push(format!("wire      {osid}.{oport} -> {isid}.{iport} (types equal)"));
    }
    for s in servs {
        for w in arr(s.dish.get("inputs").unwrap_or(&J::Null), "wires") {
            if !wires.contains_key(&(s.id.clone(), st(&w, "name"))) {
                bail!("wire-unbound: serving {}'s input port `{}` is not wired", s.id, st(&w, "name"));
            }
        }
    }
    let pw = arr(plate, "wires");
    for need in arr(needs, "needs") {
        let name = st(&need, "name");
        for w in arr(&need, "wires") {
            let (role, to) = (st(&w, "role"), st(&w, "to"));
            let ok = pw.iter().any(|p| {
                st(p, "need") == name && st(p, "role") == role && st(p, "to") == to
                    && p.pointer("/output/serving").and_then(|x| x.as_str()) == serving_of_need.get(&to).map(|s| s.as_str())
                    && p.pointer("/input/serving").and_then(|x| x.as_str()) == serving_of_need.get(&name).map(|s| s.as_str())
            });
            if !ok {
                bail!("wire-unrealized: need `{name}` {role} `{to}` has no plate wire between their servings");
            }
        }
    }
    Ok(lines)
}

// ---------------------------------------------------------------------------- instance check

fn collect_derives(v: &J, out: &mut Vec<(String, String)>) {
    match v {
        J::Object(m) => {
            if m.get("kind").and_then(|k| k.as_str()) == Some("derive") {
                out.push((m.get("from").and_then(|x| x.as_str()).unwrap_or("").into(), m.get("suffix").and_then(|x| x.as_str()).unwrap_or("").into()));
            }
            m.values().for_each(|x| collect_derives(x, out));
        }
        J::Array(xs) => xs.iter().for_each(|x| collect_derives(x, out)),
        _ => {}
    }
}

/// R13a: every name input has exactly one literal name, every derived name equals its fixed
/// derivation, every placement input is supplied. The command derives nothing; it checks.
fn instance_check(servs: &[Serving]) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    for s in servs {
        let inputs = s.dish.get("inputs").cloned().unwrap_or(json!({}));
        for n in arr(&inputs, "names") {
            let n = st(&n, "name");
            if !s.names.contains_key(&n) {
                bail!("instance-incomplete({}, {n}): no literal name", s.id);
            }
        }
        let mut ds = Vec::new();
        collect_derives(&s.recipe, &mut ds);
        ds.sort();
        ds.dedup();
        for (from, suffix) in ds {
            let top = s.names.get(&from).ok_or_else(|| anyhow!("instance-incomplete({}, {from}): derived from a name the instance lacks", s.id))?;
            let got = s.derived.get(&(from.clone(), suffix.clone())).ok_or_else(|| anyhow!("instance-incomplete({}, {from}{suffix}): the derived name is not written out", s.id))?;
            if *got != format!("{top}{suffix}") {
                bail!("instance-derivation-mismatch({}, {from}{suffix}): the instance says `{got}`, the recipe derives `{top}{suffix}`", s.id);
            }
        }
        for p in arr(&inputs, "placements") {
            let name = st(&p, "name");
            let v = s.placement.get(&name).ok_or_else(|| anyhow!("instance-incomplete({}, {name}): placement not supplied", s.id))?;
            if let Some(c) = p.get("count").and_then(|c| c.as_u64()) {
                if v.as_array().map(|a| a.len() as u64) != Some(c) {
                    bail!("instance-incomplete({}, {name}): {c} placements required", s.id);
                }
            }
        }
        lines.push(format!("instance  {} names and placements complete; derived names match", s.id));
    }
    Ok(lines)
}

// ---------------------------------------------------------------------------- expansion (section 5 step 5)

/// Where `wire` and `operation-output` bindings get their values: at provisioning time, from
/// steps that have not run yet (a `Later`); at scrub time, from the provisioning receipt.
enum Source<'a> {
    Plan,
    Receipt(&'a BTreeMap<String, BTreeMap<String, J>>),
    /// Scrub (2026-12-18): from the receipt where it records the output; otherwise a `Later` the
    /// scrub fills by repeating the read that produces it (a run that stopped before that read).
    Scrub(&'a BTreeMap<String, BTreeMap<String, J>>),
}

struct Expander<'a> {
    by_id: BTreeMap<String, &'a Serving>,
    wires: WireMap,
    source: Source<'a>,
}

/// A scalar value as text, for a `concat` part.
fn scalar_string(v: &J) -> Result<String> {
    Ok(match v.get("kind").and_then(|k| k.as_str()) {
        Some("string") => st(v, "value"),
        Some("int") | Some("nat") | Some("bool") => v["value"].to_string(),
        _ => bail!("a concat part must be a scalar, got {:?}", v.get("kind")),
    })
}

fn plain(v: &J) -> Result<J> {
    Ok(match v.get("kind").and_then(|k| k.as_str()) {
        Some("string") => json!(st(v, "value")),
        Some("int") | Some("nat") => v["value"].clone(),
        Some("bool") => v["value"].clone(),
        Some("list") => J::Array(arr(v, "elems").iter().map(plain).collect::<Result<_>>()?),
        _ => bail!("a value of kind {:?} cannot go into a JSON body", v.get("kind")),
    })
}

impl<'a> Expander<'a> {
    fn serving(&self, sid: &str) -> Result<&'a Serving> {
        self.by_id.get(sid).copied().ok_or_else(|| anyhow!("no serving {sid}"))
    }

    /// The producer's output binding for this serving's wire input `name`, field `field`.
    fn wire_source(&self, sid: &str, name: &str, field: &str) -> Result<(String, J)> {
        let (osid, oport) = self.wires.get(&(sid.to_string(), name.to_string())).ok_or_else(|| anyhow!("wire-unbound: {sid}.{name}"))?;
        let os = self.serving(osid)?;
        let out = arr(&os.recipe, "outputs").into_iter().find(|o| st(o, "name") == *oport).ok_or_else(|| anyhow!("{osid}'s recipe has no output `{oport}`"))?;
        let from = out.get("from").cloned().unwrap_or(J::Null);
        let fb = if from.get("kind").and_then(|k| k.as_str()) == Some("record") {
            from.pointer(&format!("/fields/{field}")).cloned().ok_or_else(|| anyhow!("{osid}.{oport} has no field `{field}`"))?
        } else {
            from
        };
        Ok((osid.clone(), fb))
    }

    /// A binding grounded to a literal value, or `None` if it is known only at kitchen time.
    fn ground(&self, sid: &str, b: &J) -> Result<Option<J>> {
        let s = self.serving(sid)?;
        Ok(match b.get("kind").and_then(|k| k.as_str()) {
            Some("lit") => Some(b["value"].clone()),
            Some("input") => {
                let n = st(b, "name");
                if let Some(v) = s.names.get(&n) {
                    Some(sv(v))
                } else {
                    match s.placement.get(&n) {
                        Some(J::String(x)) => Some(sv(x)),
                        Some(J::Array(xs)) => Some(json!({ "kind": "list", "elems": xs.iter().map(|x| sv(x.as_str().unwrap_or(""))).collect::<Vec<_>>() })),
                        _ => bail!("binding-unresolved({sid}): no name or placement `{n}`"),
                    }
                }
            }
            Some("input-at") => {
                let n = st(b, "name");
                let i = b.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                Some(sv(s.placement.get(&n).and_then(|p| p.get(i)).and_then(|x| x.as_str()).ok_or_else(|| anyhow!("binding-unresolved({sid}): placement {n}[{i}]"))?))
            }
            Some("derive") => {
                let k = (st(b, "from"), st(b, "suffix"));
                Some(sv(s.derived.get(&k).ok_or_else(|| anyhow!("binding-unresolved({sid}): derived name {}{}", k.0, k.1))?))
            }
            Some("wire") => {
                let (osid, fb) = self.wire_source(sid, &st(b, "name"), &st(b, "field"))?;
                self.ground(&osid, &fb)?
            }
            // The serving's generated secret is known only in the kitchen, and only there (2026-12-17).
            Some("secret") => None,
            Some("operation-output") => match &self.source {
                Source::Plan => None,
                Source::Receipt(outs) => Some(
                    outs.get(&format!("{sid}/{}", st(b, "operation")))
                        .and_then(|m| m.get(&st(b, "output")))
                        .cloned()
                        .ok_or_else(|| anyhow!("binding-unresolved({sid}): the receipt records no {}.{}", st(b, "operation"), st(b, "output")))?,
                ),
                Source::Scrub(outs) => outs.get(&format!("{sid}/{}", st(b, "operation"))).and_then(|m| m.get(&st(b, "output"))).cloned(),
            },
            // Text joined from parts (2026-12-15): references a cloud API wants as one string,
            // `global/networks/<name>`, built from names and literals. Grounds when every part does.
            Some("concat") => {
                let mut text = String::new();
                for part in arr(b, "parts") {
                    match self.ground(sid, &part)? {
                        Some(v) => text.push_str(&scalar_string(&v)?),
                        None => return Ok(None),
                    }
                }
                Some(sv(&text))
            }
            Some("record") => {
                let mut fields = Vec::new();
                let m = b.get("fields").and_then(|f| f.as_object()).cloned().unwrap_or_default();
                for (k, fb) in m {
                    match self.ground(sid, &fb)? {
                        Some(v) => fields.push(json!({ "name": k, "value": v })),
                        None => return Ok(None),
                    }
                }
                Some(json!({ "kind": "record", "fields": fields }))
            }
            other => bail!("binding kind {other:?} cannot ground here"),
        })
    }

    /// A `concat` with a kitchen-time part, as a template: grounded parts as text, the rest as
    /// `{{<label>.<output>}}` placeholders the kitchen fills.
    fn concat_template(&self, sid: &str, b: &J) -> Result<String> {
        let mut text = String::new();
        for part in arr(b, "parts") {
            // A generated secret inside text (2026-12-17: a config file holding a password).
            if part.get("kind").and_then(|k| k.as_str()) == Some("secret") {
                text.push_str(if part.get("encoding").and_then(|e| e.as_str()) == Some("base64") { "{{secret|base64}}" } else { "{{secret}}" });
                continue;
            }
            match self.ground(sid, &part)? {
                Some(v) => text.push_str(&scalar_string(&v)?),
                None => text.push_str(&format!("{{{{{}}}}}", self.later_ref(sid, &part)?)),
            }
        }
        Ok(text)
    }

    /// `<label>.<output>` for a binding known only at kitchen time.
    fn later_ref(&self, sid: &str, b: &J) -> Result<String> {
        match b.get("kind").and_then(|k| k.as_str()) {
            Some("operation-output") => Ok(format!("{sid}/{}.{}", st(b, "operation"), st(b, "output"))),
            Some("wire") => {
                let (osid, fb) = self.wire_source(sid, &st(b, "name"), &st(b, "field"))?;
                self.later_ref(&osid, &fb)
            }
            other => bail!("binding {other:?} has no kitchen-time source"),
        }
    }

    fn render_json(&self, sid: &str, b: &J) -> Result<J> {
        Ok(match b.get("kind").and_then(|k| k.as_str()) {
            Some("json") => {
                let mut m = serde_json::Map::new();
                for (k, v) in b.get("fields").and_then(|f| f.as_object()).cloned().unwrap_or_default() {
                    m.insert(k, self.render_json(sid, &v)?);
                }
                J::Object(m)
            }
            Some("json-list") => J::Array(arr(b, "items").iter().map(|x| self.render_json(sid, x)).collect::<Result<_>>()?),
            // The base64 of a value built at kitchen time (2026-12-17): its text between the boundary's
            // marks. Known at plan time, it is encoded here.
            Some("base64") => {
                let inner = b.get("of").cloned().unwrap_or(J::Null);
                let text = match inner.get("kind").and_then(|k| k.as_str()) {
                    Some("json") | Some("json-list") => serde_json::to_string(&self.render_json(sid, &inner)?)?,
                    _ => match self.render_json(sid, &inner)? {
                        J::String(t) => t,
                        other => other.to_string(),
                    },
                };
                if text.contains("{{") {
                    json!(format!("{}{text}{}", crate::interp::B64_OPEN, crate::interp::B64_CLOSE))
                } else {
                    use base64::Engine;
                    json!(base64::engine::general_purpose::STANDARD.encode(text.as_bytes()))
                }
            }
            Some("secret") if b.get("encoding").and_then(|e| e.as_str()) == Some("base64") => json!("{{secret|base64}}"),
            Some("secret") => json!("{{secret}}"),
            Some("concat") => match self.ground(sid, b)? {
                Some(v) => plain(&v)?,
                None => json!(self.concat_template(sid, b)?),
            },
            _ => match self.ground(sid, b)? {
                Some(v) => plain(&v)?,
                None => json!(format!("{{{{{}}}}}", self.later_ref(sid, b)?)),
            },
        })
    }

    fn arg(&self, sid: &str, b: &J) -> Result<J> {
        Ok(match b.get("kind").and_then(|k| k.as_str()) {
            Some("json") | Some("json-list") => {
                let text = serde_json::to_string(&self.render_json(sid, b)?)?;
                if text.contains("{{") {
                    json!({ "kind": "variant", "tag": "LaterJson", "payload": sv(&text) })
                } else {
                    sv(&text)
                }
            }
            Some("secret") => json!({ "kind": "variant", "tag": "Secret" }),
            Some("concat") => match self.ground(sid, b)? {
                Some(v) => v,
                None => json!({ "kind": "variant", "tag": "LaterJson", "payload": sv(&self.concat_template(sid, b)?) }),
            },
            _ => match self.ground(sid, b)? {
                Some(v) => v,
                None => json!({ "kind": "variant", "tag": "Later", "payload": sv(&self.later_ref(sid, b)?) }),
            },
        })
    }

    /// A refinement's key part: names and wires ground to `lit`; positional parts pass through
    /// (the checker and planner ground them from the step's arguments).
    fn key_part(&self, sid: &str, p: &J) -> Result<J> {
        match p.get("kind").and_then(|k| k.as_str()) {
            Some("lit") | Some("body-field") | Some("arg") => Ok(p.clone()),
            _ => match self.ground(sid, p)? {
                Some(v) => Ok(json!({ "kind": "lit", "value": v })),
                None => bail!("key-not-literal({sid}): a resource key reads a value known only at kitchen time"),
            },
        }
    }

    fn step(&self, sid: &str, s: &J) -> Result<J> {
        let args = arr(s, "args").iter().map(|b| self.arg(sid, b)).collect::<Result<Vec<_>>>()?;
        let refs = arr(s, "refinements")
            .iter()
            .map(|r| {
                let key = arr(r.get("resource").unwrap_or(&J::Null), "key").iter().map(|p| self.key_part(sid, p)).collect::<Result<Vec<_>>>()?;
                Ok(json!({ "kind": r["kind"], "resource": { "class": r.pointer("/resource/class").cloned().unwrap_or(J::Null), "key": key }, "state": r["state"] }))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut out = json!({ "label": format!("{sid}/{}", st(s, "id")), "target": s["target"], "args": args, "refinements": refs });
        if let Some(o) = s.get("outputs") {
            out["outputs"] = o.clone();
        }
        if s.get("idempotent").and_then(|v| v.as_bool()) == Some(true) {
            out["idempotent"] = J::Bool(true);
        }
        // One IAM binding added to or removed from a policy (2026-12-17): the kitchen reads the
        // policy, changes that member only, and writes it back as the call's last argument.
        if let Some(pe) = s.get("policy_edit") {
            let read_args = arr(pe.get("read").unwrap_or(&J::Null), "args").iter().map(|b| self.arg(sid, b)).collect::<Result<Vec<_>>>()?;
            let literal = |k: &str| -> Result<J> {
                self.ground(sid, pe.get(k).unwrap_or(&J::Null))?.ok_or_else(|| anyhow!("policy-edit({sid}): `{k}` must be known at plan time"))
            };
            out["policy_edit"] = json!({
                "read": { "target": pe.pointer("/read/target").cloned().unwrap_or(J::Null), "args": read_args },
                "action": pe.get("action").cloned().unwrap_or(J::Null),
                "role": literal("role")?, "member": literal("member")?,
            });
            if let Some(e) = pe.get("envelope") {
                out["policy_edit"]["envelope"] = e.clone();
            }
            out["args"].as_array_mut().expect("args").push(json!({ "kind": "variant", "tag": "LaterJson", "payload": sv("{{policy-edit}}") }));
        }
        Ok(out)
    }

    /// A readiness argument: a `resource-key` stays for the planner to fill per resource, and so
    /// does a `concat` holding one (2026-12-16), with its other parts grounded now; anything else
    /// is an ordinary argument.
    fn readiness_arg(&self, sid: &str, b: &J) -> Result<J> {
        let is_key = |p: &J| p.get("kind").and_then(|k| k.as_str()) == Some("resource-key");
        match b.get("kind").and_then(|k| k.as_str()) {
            Some("resource-key") => Ok(b.clone()),
            Some("concat") if arr(b, "parts").iter().any(is_key) => {
                let parts = arr(b, "parts")
                    .iter()
                    .map(|p| {
                        if is_key(p) {
                            Ok(p.clone())
                        } else {
                            self.ground(sid, p)?.ok_or_else(|| anyhow!("readiness-concat({sid}): a part beside the resource key is known only at kitchen time"))
                        }
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(json!({ "kind": "concat", "parts": parts }))
            }
            _ => self.arg(sid, b),
        }
    }

    fn readiness(&self, sid: &str) -> Result<Vec<J>> {
        let s = self.serving(sid)?;
        arr(&s.recipe, "readiness")
            .iter()
            .map(|r| {
                let args = arr(r, "args").iter().map(|b| self.readiness_arg(sid, b)).collect::<Result<Vec<_>>>()?;
                let mut d = json!({ "class": r["class"], "serving": sid, "probe": r["probe"], "args": args, "ready_when": r["ready_when"], "limit_seconds": r["limit_seconds"] });
                // A `ready_when` naming the resource (2026-12-16): its `equals` is a binding,
                // grounded like the probe's args (key parts stay for the planner). Any binding, not
                // only a concat (2026-12-17): a whole-value input, e.g. a secret's resource name.
                if let Some(eq) = r
                    .pointer("/ready_when/equals")
                    .filter(|e| matches!(e.get("kind").and_then(|k| k.as_str()), Some("concat" | "input" | "derive" | "lit")))
                {
                    d["ready_when"]["equals"] = self.readiness_arg(sid, eq)?;
                }
                if let Some(i) = r.get("interval_seconds") {
                    d["interval_seconds"] = i.clone();
                }
                // The resource's document read and the listing path (2026-12-15), grounded like the probe.
                if let Some(doc) = r.get("document") {
                    let dargs = arr(doc, "args").iter().map(|b| self.readiness_arg(sid, b)).collect::<Result<Vec<_>>>()?;
                    d["document"] = json!({ "probe": doc["probe"], "args": dargs });
                }
                // The settled read (2026-12-16): no work still running against the resource.
                if let Some(s) = r.get("settled") {
                    let sargs = arr(s, "args").iter().map(|b| self.readiness_arg(sid, b)).collect::<Result<Vec<_>>>()?;
                    d["settled"] = json!({ "probe": s["probe"], "args": sargs, "absent": s["absent"] });
                }
                if let Some(e) = r.get("exists_when") {
                    d["exists_when"] = e.clone();
                }
                if let Some(a) = r.get("absent_on") {
                    d["absent_on"] = a.clone();
                }
                // An IAM binding's readiness (2026-12-17): the member holds the role in the policy
                // the probe reads. Role and member are usually the resource's key parts.
                if let Some(m) = r.get("member_of") {
                    d["member_of"] = json!({ "role": self.readiness_arg(sid, &m["role"])?, "member": self.readiness_arg(sid, &m["member"])? });
                }
                // The settings an existing resource must have to count as this dish's (decided
                // 2026-12-03): each `equals` grounds to a literal at plan time.
                let matches = arr(r, "match")
                    .iter()
                    .map(|m| {
                        let v = self.ground(sid, m.get("equals").unwrap_or(&J::Null))?.ok_or_else(|| {
                            anyhow!("match-not-literal({sid}): a `match` of class `{}` reads a value known only at kitchen time", st(r, "class"))
                        })?;
                        Ok(json!({ "path": m["path"], "equals": plain(&v)? }))
                    })
                    .collect::<Result<Vec<_>>>()?;
                if !matches.is_empty() {
                    d["match"] = J::Array(matches);
                }
                Ok(d)
            })
            .collect()
    }
}

/// The pre-check of a create step (decided 2026-12-03: provisioning is idempotent): for each
/// resource the step ensures `exists` whose class declares a probe, the probe with the resource's
/// key substituted and the settings it must match. The kitchen probes before the call: absent,
/// it creates; present and matching, it skips the step; present and different, it stops by name.
fn prechecks(step: &J, decls: &[J], sid: &str) -> Result<Vec<J>> {
    let args = arr(step, "args");
    let mut out = Vec::new();
    for r in arr(step, "refinements").iter().filter(|r| st(r, "kind") == "ensures" && st(r, "state") == "exists") {
        let g = ground(r.get("resource").unwrap_or(&J::Null), &[], &args)?;
        let Some(decl) = decl_for(decls, &g.class, Some(sid)) else { continue };
        let probe_args = planner::key_args(&arr(decl, "args"), &g)?;
        let mut pc = json!({
            "resource": { "class": g.class, "key": g.key.iter().map(|v| json!({ "kind": "lit", "value": v })).collect::<Vec<_>>() },
            "probe": { "target": decl["probe"], "args": probe_args },
            "match": decl.get("match").cloned().unwrap_or(json!([])),
        });
        if let Some(d) = planner::document_for(decl, &g)? {
            pc["document"] = d;
        }
        if let Some(e) = decl.get("exists_when") {
            pc["exists_when"] = e.clone();
        }
        if let Some(m) = planner::member_of_for(decl, &g)? {
            pc["member_of"] = m;
        }
        if let Some(a) = decl.get("absent_on") {
            pc["absent_on"] = a.clone();
        }
        out.push(pc);
    }
    Ok(out)
}

fn expander<'a>(servs: &'a [Serving], plate: &J, source: Source<'a>) -> Result<Expander<'a>> {
    Ok(Expander { by_id: servs.iter().map(|s| (s.id.clone(), s)).collect(), wires: wire_map(plate)?, source })
}

// ---------------------------------------------------------------------------- the world

/// What the command needs from outside: the kitchen's world, a probe caller for observations,
/// and a clock for receipts.
pub struct Env<'a> {
    pub world: kitchen::World<'a>,
    pub now: &'a mut dyn FnMut() -> String,
    /// Plan, check and observe, list what would run, and stop before any effect.
    pub dry_run: bool,
}

/// The world's call, as observations use it.
type Call<'a> = dyn Fn(&J, &[J], &[(String, String)]) -> Result<J> + Sync + 'a;

/// Observe one resource through its class's readiness declaration (a probe with the resource's
/// key substituted). Returns the observed state, or `None` when the answer is not a world fact.
/// With a settled read (2026-12-16), a resource that reads ready while work still runs against it
/// is observed `exists`.
fn observe_resource(lib: &Library, decl: &J, key: &[J], call: &Call) -> Result<(i64, Option<&'static str>)> {
    let (status, seen) = observe_unsettled(lib, decl, key, call)?;
    if let (Some("ready"), Some(s)) = (seen, decl.get("settled")) {
        let (_, sbody) = lib_body(lib, &st(s, "probe"), "settled read")?;
        let sargs = arr(s, "args").iter().map(|a| planner::key_arg(a, key)).collect::<Result<Vec<_>>>()?;
        let absent = arr(s, "absent");
        let settled = crate::plan::document_of(&call(sbody, &sargs, &[])?).is_some_and(|d| !crate::plan::path_present(&d, &absent));
        if !settled {
            return Ok((status, Some("exists")));
        }
    }
    Ok((status, seen))
}

/// A record and its body from the run's records directory.
fn lib_body<'a>(lib: &'a Library, name: &str, what: &str) -> Result<(&'a J, &'a J)> {
    let rec = lib.fns.get(name).ok_or_else(|| anyhow!("{what} {name} not in the records directory"))?;
    let body = rec.pointer("/body_hash").and_then(|b| b.as_str()).and_then(|b| lib.bodies.get(b)).ok_or_else(|| anyhow!("{what} {name}: body missing"))?;
    Ok((rec, body))
}

fn observe_unsettled(lib: &Library, decl: &J, key: &[J], call: &Call) -> Result<(i64, Option<&'static str>)> {
    let probe = st(decl, "probe");
    let (rec, body) = lib_body(lib, &probe, "probe")?;
    let args = arr(decl, "args").iter().map(|a| planner::key_arg(a, key)).collect::<Result<Vec<_>>>()?;
    let equals = decl.pointer("/ready_when/equals").map(|e| planner::key_arg(e, key)).transpose()?;
    let readiness = decl.get("ready_when").map(|rw| Readiness {
        path: arr(rw, "path").iter().map(|p| p.as_str().map(String::from).unwrap_or_else(|| p.to_string())).collect(),
        equals: equals
            .as_ref()
            .and_then(|e| e.get("value"))
            .map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))
            .unwrap_or_default(),
    });
    let r = call(body, &args, &[])?;
    if let Some(s) = kitchen::absent_status(decl, &r) {
        return Ok((s, Some("absent")));
    }
    if let Some(s) = kitchen::auth_rejected(&r) {
        let name = rec.pointer("/name_hints/0").and_then(|n| n.as_str()).unwrap_or(&probe);
        bail!("credentials-rejected: observing with {name} answered {s}; no observation expects it (check the run's credentials and permissions)");
    }
    if let Some((role, member)) = planner::member_of_for(decl, &crate::plan::Ground { class: st(decl, "class"), key: key.to_vec() })?.as_ref().and_then(crate::plan::member_of) {
        return Ok(crate::plan::observe_member(&r, &role, &member));
    }
    let exists_when = decl.get("exists_when").and_then(|e| e.get("path")).and_then(|p| p.as_array()).cloned();
    let (status, seen) = observe_with(&r, readiness.as_ref(), exists_when.as_deref())?;
    // Readiness read from the resource's document, when the class declares one (2026-12-15).
    if let (Some("exists"), Some(doc), Some(rd)) = (seen, decl.get("document"), readiness.as_ref()) {
        let (_, dbody) = lib_body(lib, &st(doc, "probe"), "document probe")?;
        let dargs = arr(doc, "args").iter().map(|a| planner::key_arg(a, key)).collect::<Result<Vec<_>>>()?;
        if let Some(d) = crate::plan::document_of(&call(dbody, &dargs, &[])?) {
            if rd.holds(&d.to_string()) {
                return Ok((status, Some("ready")));
            }
        }
    }
    Ok((status, seen))
}

fn decl_for<'a>(decls: &'a [J], class: &str, sid: Option<&str>) -> Option<&'a J> {
    decls.iter().find(|d| st(d, "class") == class && sid.map(|s| st(d, "serving") == s).unwrap_or(true))
}

fn report_status(s: &StepStatus) -> &'static str {
    match s {
        StepStatus::Done => "done",
        StepStatus::Failed(_) => "FAILED",
        StepStatus::NotStarted => "not-started",
    }
}

/// The resources a set of plan steps ensured, as receipt entries (later states overwrite
/// earlier; a completed wait until ready upgrades `exists` to `ready`).
fn ensured(plan: &J, rep: &RunReport, sid: &str) -> Result<Vec<J>> {
    let steps = arr(plan, "steps");
    let mut out: Vec<(String, Vec<J>, String)> = Vec::new();
    fn put(out: &mut Vec<(String, Vec<J>, String)>, class: String, key: Vec<J>, state: String) {
        if let Some(e) = out.iter_mut().find(|(c, k, _)| *c == class && *k == key) {
            e.2 = state;
        } else {
            out.push((class, key, state));
        }
    }
    for (i, s) in steps.iter().enumerate() {
        if rep.steps[i].status != StepStatus::Done {
            continue;
        }
        let label = st(s, "label");
        if s.get("kind").and_then(|k| k.as_str()) == Some("wait") {
            let g = ground(s.get("resource").unwrap_or(&J::Null), &[], &[])?;
            if out.iter().any(|(c, k, _)| *c == g.class && *k == g.key) {
                put(&mut out, g.class, g.key, st(s, "until"));
            }
            continue;
        }
        if label.split('/').next() != Some(sid) {
            continue;
        }
        let args = arr(s, "args");
        for r in arr(s, "refinements").iter().filter(|r| st(r, "kind") == "ensures") {
            let g = ground(r.get("resource").unwrap_or(&J::Null), &[], &args)?;
            put(&mut out, g.class, g.key, st(r, "state"));
        }
    }
    Ok(out.into_iter().map(|(c, k, s)| json!({ "class": c, "key": k, "state": s })).collect())
}

fn serving_status(plan: &J, rep: &RunReport, sid: &str) -> &'static str {
    let mine: Vec<&StepStatus> = arr(plan, "steps")
        .iter()
        .enumerate()
        .filter(|(_, s)| st(s, "label").split('/').next() == Some(sid))
        .map(|(i, _)| &rep.steps[i].status)
        .collect();
    if mine.iter().all(|s| **s == StepStatus::Done) {
        "provisioned"
    } else if mine.iter().all(|s| **s == StepStatus::NotStarted) {
        "not-started"
    } else {
        "failed"
    }
}

/// What a provisioning or scrub run produced: the records to publish and a report.
pub struct Outcome {
    pub lines: Vec<String>,
    pub plan: J,
    pub receipt: J,
    pub ok: bool,
}

/// Check the plan, observe its assumptions, and run it — or, in a dry run, list what would run
/// and return no report.
fn run_checked(lib: &Library, planned: J, env: &mut Env, lines: &mut Vec<String>, decls: &[J]) -> Result<(J, Option<RunReport>)> {
    let plan = planner::with_hash(planned)?;
    let rep = crate::check_plan(&plan, &lib.fns, &lib.bodies)?;
    match &rep.outcome {
        crate::PlanOutcome::Sound => lines.push(format!("check     PLAN-SOUND  {}", st(&plan, "hash"))),
        crate::PlanOutcome::Unverifiable(m) => bail!("UNVERIFIABLE: {} — the plan did not check, nothing ran", m.join("; ")),
        crate::PlanOutcome::Rejected(m) => bail!("REJECTED: {m} — nothing ran"),
    }
    // Every assumption is observed before the first step, or the run does not start (R15, §5.7).
    let assume = arr(&plan, "assume");
    for a in &assume {
        let g = ground(a.get("resource").unwrap_or(&J::Null), &[], &[])?;
        let want = st(a, "state");
        let decl = decl_for(decls, &g.class, None).ok_or_else(|| anyhow!("assumption-unobservable: {} = {want} (no probe declared for `{}`)", g.render(), g.class))?;
        let (status, seen) = observe_resource(lib, decl, &g.key, &|b: &J, a: &[J], _: &[(String, String)]| kitchen::read_retrying(&env.world, 0, &g.render(), b, a))?;
        match seen {
            Some(o) if crate::plan::satisfies(o, &want) => lines.push(format!("observed  {} = {want} ({status})", g.render())),
            Some(o) => bail!("PROBE-REFUTED: {} was assumed {want} but is {o} — nothing ran", g.render()),
            None => bail!("assumption-unobservable: {} = {want} (the probe answered {status}) — nothing ran", g.render()),
        }
    }
    if env.dry_run {
        for s in arr(&plan, "steps").iter() {
            let what = if s.get("kind").and_then(|k| k.as_str()) == Some("wait") {
                format!("wait until {}", st(s, "until"))
            } else {
                lib.fns.get(&st(s, "target")).and_then(|r| r.pointer("/name_hints/0")).and_then(|n| n.as_str()).unwrap_or("").to_string()
            };
            lines.push(format!("{:<12}{:<52}{}", "would-run", st(s, "label"), what));
        }
        return Ok((plan, None));
    }
    let run = kitchen::run_plan(&plan, &lib.fns, &lib.bodies, true, &env.world)?;
    for s in &run.steps {
        lines.push(format!("{:<12}{:<52}{}", report_status(&s.status), s.label, s.detail));
    }
    Ok((plan, Some(run)))
}

/// What a dry run hands back: the checked plan and the report lines, no receipt.
fn dry_outcome(mut lines: Vec<String>, plan: J) -> Outcome {
    lines.push("DRY-RUN      nothing ran; no receipt".into());
    Outcome { lines, plan, receipt: J::Null, ok: true }
}

// ---------------------------------------------------------------------------- provision (section 5)

pub fn provision(lib: &Library, needs_addr: &str, plate_addr: &str, inst_addr: &str, env: &mut Env) -> Result<Outcome> {
    let needs = lib.get(needs_addr, "needs")?;
    let plate = lib.get(plate_addr, "plate")?;
    let instance = lib.get(inst_addr, "inst")?;
    if st(plate, "needs_list") != needs_addr {
        bail!("inputs-mismatched: plate {plate_addr} pins needs list {}, not {needs_addr}", st(plate, "needs_list"));
    }
    if st(instance, "plate") != plate_addr {
        bail!("inputs-mismatched: instance {inst_addr} was generated for plate {}, not {plate_addr}", st(instance, "plate"));
    }
    let profile = lib.get(&st(plate, "profile"), "prof")?;
    let started = (env.now)();
    let mut lines = vec![format!("provision {} generation {}", st(instance, "lineage"), instance["generation"])];
    let servs = servings(lib, plate, instance)?;
    lines.extend(coverage(lib, needs, plate, profile, &servs)?);
    lines.extend(instance_check(&servs)?);

    let ex = expander(&servs, plate, Source::Plan)?;
    let mut steps = Vec::new();
    let mut decls = Vec::new();
    for s in &servs {
        decls.extend(ex.readiness(&s.id)?);
    }
    for s in &servs {
        for op in arr(&s.recipe, "operations") {
            let mut step = ex.step(&s.id, &op)?;
            let pc = prechecks(&step, &decls, &s.id)?;
            if !pc.is_empty() {
                step["precheck"] = J::Array(pc);
            }
            steps.push(step);
        }
    }
    let planned = planner::plan(&planner::PlanInput { steps, readiness: decls.clone(), edges: vec![], wait_absent: false, wait_ready_all: true })?;
    for l in planned.lines.iter().filter(|l| l.starts_with("wave") || l.starts_with("wait") || l.starts_with("assume")) {
        lines.push(format!("plan      {l}"));
    }
    let (plan, run) = run_checked(lib, planned.plan, env, &mut lines, &decls)?;
    let Some(run) = run else { return Ok(dry_outcome(lines, plan)) };

    let mut rs = Vec::new();
    for s in &servs {
        let status = serving_status(&plan, &run, &s.id);
        let mut e = json!({ "id": s.id, "dish": s.dish_addr, "recipe": s.recipe_addr, "status": status });
        if status == "provisioned" {
            let rx = expander(&servs, plate, Source::Receipt(&run.outputs))?;
            let outs = arr(&s.recipe, "outputs")
                .iter()
                .map(|o| {
                    let v = rx.ground(&s.id, o.get("from").unwrap_or(&J::Null))?.ok_or_else(|| anyhow!("output {} did not ground", st(o, "name")))?;
                    Ok(json!({ "port": st(o, "name"), "value": v }))
                })
                .collect::<Result<Vec<_>>>()?;
            e["outputs"] = J::Array(outs);
        }
        e["resources"] = J::Array(ensured(&plan, &run, &s.id)?);
        rs.push(e);
    }
    let receipt = with_address(
        "rcpt",
        json!({
            "kind": "receipt", "schema_version": "0.1.0", "receipt_kind": "provisioning",
            "plate": plate_addr, "instance": inst_addr, "lineage": instance["lineage"], "generation": instance["generation"],
            "plan": plan["hash"], "supersedes": J::Null, "servings": rs,
            "cleanup_manifest": plate.get("cleanup_manifest").cloned().unwrap_or(json!([])),
            "started": started, "finished": (env.now)(),
        }),
    )?;
    let ok = run.ok();
    lines.push(match run.first_failure() {
        None => format!("PROVISIONED  receipt {}", st(&receipt, "hash")),
        Some(f) => format!("STOPPED      {} — partial receipt {}", f.detail, st(&receipt, "hash")),
    });
    Ok(Outcome { lines, plan, receipt, ok })
}

// ---------------------------------------------------------------------------- scrub (section 7)

/// The step outputs a provisioning receipt implies, keyed like the kitchen's (`<sid>/<op>`), for
/// retire bindings that read an operation output. Rebuilt from the recipe's output bindings.
fn receipt_step_outputs(receipt: &J, servs: &[Serving]) -> BTreeMap<String, BTreeMap<String, J>> {
    let mut m: BTreeMap<String, BTreeMap<String, J>> = BTreeMap::new();
    for rs in arr(receipt, "servings") {
        let sid = st(&rs, "id");
        let Some(s) = servs.iter().find(|s| s.id == sid) else { continue };
        for o in arr(&rs, "outputs") {
            let Some(rout) = arr(&s.recipe, "outputs").into_iter().find(|x| st(x, "name") == st(&o, "port")) else { continue };
            let from = rout.get("from").cloned().unwrap_or(J::Null);
            let mut visit = |b: &J, v: &J| {
                if st(b, "kind") == "operation-output" {
                    m.entry(format!("{sid}/{}", st(b, "operation"))).or_default().insert(st(b, "output"), v.clone());
                }
            };
            if st(&from, "kind") == "record" {
                for f in arr(&o["value"], "fields") {
                    if let Some(b) = from.pointer(&format!("/fields/{}", st(&f, "name"))) {
                        visit(b, &f["value"]);
                    }
                }
            } else {
                visit(&from, &o["value"]);
            }
        }
    }
    m
}

/// A retire step that reads an output the receipt does not record (2026-12-18: a run stopped after
/// creating a Grafana policy, before reading its id back): the scrub repeats the read that produces
/// it. Only a read: an operation whose record declares no effect but `net.read` (a create would make what the
/// scrub is deleting; any other write would be repeated).
fn repeat_reads(ex: &Expander, fns: &HashMap<String, J>, steps: &mut Vec<J>, lines: &mut Vec<String>) -> Result<()> {
    let mut i = 0;
    while i < steps.len() {
        for dep in planner::data_dependencies(&steps[i]) {
            if steps.iter().any(|s| st(s, "label") == dep) {
                continue;
            }
            let (dsid, op) = dep.split_once('/').ok_or_else(|| anyhow!("binding-unresolved: `{dep}` names no step"))?;
            let s = ex.serving(dsid)?;
            let o = arr(&s.recipe, "operations")
                .into_iter()
                .find(|o| st(o, "id") == op)
                .ok_or_else(|| anyhow!("binding-unresolved({dsid}): the receipt records no output of {op}, and the recipe has no operation {op}"))?;
            let effects: Vec<String> = fns
                .get(&st(&o, "target"))
                .and_then(|r| r.pointer("/signature/effects"))
                .and_then(|e| e.as_array())
                .map(|e| e.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_else(|| vec!["unknown".into()]);
            if arr(&o, "refinements").iter().any(|r| st(r, "kind") == "ensures") || effects.iter().any(|e| e != "net.read") {
                bail!("binding-unresolved({dsid}): the receipt records no output of {op}, and {op} is not a read the scrub can repeat");
            }
            lines.push(format!("read      {dep} — repeated: the receipt records none of its outputs"));
            steps.push(ex.step(dsid, &o)?);
        }
        i += 1;
    }
    Ok(())
}

pub fn scrub(lib: &Library, receipt_addr: &str, keep: &[String], env: &mut Env) -> Result<Outcome> {
    let k = lib.get(receipt_addr, "rcpt")?;
    if st(k, "receipt_kind") != "provisioning" {
        bail!("not-a-provisioning-receipt: {receipt_addr} is a {} receipt", st(k, "receipt_kind"));
    }
    let plate = lib.get(&st(k, "plate"), "plate")?;
    let instance = lib.get(&st(k, "instance"), "inst")?;
    let started = (env.now)();
    let mut lines = vec![format!("scrub     {} generation {} from {receipt_addr}", st(k, "lineage"), k["generation"])];
    let servs = servings(lib, plate, instance)?;
    for rs in arr(k, "servings") {
        let s = servs.iter().find(|s| s.id == st(&rs, "id")).ok_or_else(|| anyhow!("receipt serving {} is not on its plate", st(&rs, "id")))?;
        if st(&rs, "dish") != s.dish_addr {
            bail!("receipt-mismatch: serving {} stood as {}, the plate pins {}", s.id, st(&rs, "dish"), s.dish_addr);
        }
    }
    for sid in keep {
        if !arr(k, "servings").iter().any(|s| st(s, "id") == *sid) {
            bail!("keep-unknown: {sid} is not a serving of {receipt_addr}");
        }
        lines.push(format!("keep      {sid} — left standing"));
    }
    let todo: Vec<String> = arr(k, "servings")
        .iter()
        .filter(|s| matches!(st(s, "status").as_str(), "provisioned" | "failed"))
        .map(|s| st(s, "id"))
        .filter(|sid| !keep.contains(sid))
        .collect();
    let outs = receipt_step_outputs(k, &servs);
    let ex = expander(&servs, plate, Source::Scrub(&outs))?;
    let mut decls = Vec::new();
    for s in &servs {
        decls.extend(ex.readiness(&s.id)?);
    }

    // Which retire steps run. Idempotence (R20): a step all of whose deletes are already observed
    // gone is skipped. The knowledge boundary (R31): a step that would delete a resource which
    // stands but which this receipt never recorded is LEFT OUT — a run that failed on a name
    // collision must not have its scrub delete the pre-existing resource it collided with.
    let recorded: Vec<(String, crate::plan::Ground)> = arr(k, "servings")
        .iter()
        .flat_map(|s| arr(s, "resources").into_iter().map(move |r| (st(s, "id"), r)))
        .map(|(sid, r)| {
            let key: Vec<J> = arr(&r, "key").iter().map(|v| json!({ "kind": "lit", "value": v })).collect();
            Ok((sid, ground(&json!({ "class": r["class"], "key": key }), &[], &[])?))
        })
        .collect::<Result<_>>()?;
    let mut steps = Vec::new();
    let mut held_back: Vec<String> = Vec::new(); // servings whose recorded resources a left-out step would have deleted
    for sid in &todo {
        let s = ex.serving(sid)?;
        for r in arr(&s.recipe, "retire") {
            let step = ex.step(sid, &r)?;
            let args = arr(&step, "args");
            let mut standing = Vec::new();
            let mut foreign = Vec::new();
            let mut any = false;
            for e in arr(&step, "refinements").iter().filter(|e| st(e, "kind") == "ensures" && st(e, "state") == "absent") {
                any = true;
                let g = ground(e.get("resource").unwrap_or(&J::Null), &[], &args)?;
                let decl = decl_for(&decls, &g.class, Some(sid)).ok_or_else(|| anyhow!("no-readiness-declaration: class `{}`", g.class))?;
                if observe_resource(lib, decl, &g.key, &|b: &J, a: &[J], _: &[(String, String)]| kitchen::read_retrying(&env.world, 0, &g.render(), b, a))?.1 != Some("absent") {
                    if !recorded.iter().any(|(rs, rg)| rs == sid && *rg == g) {
                        foreign.push(g.render());
                    }
                    standing.push(g);
                }
            }
            if any && standing.is_empty() {
                lines.push(format!("skip      {} — already absent", st(&step, "label")));
            } else if !foreign.is_empty() {
                lines.push(format!("leave     {} — {} stands but this receipt never recorded it", st(&step, "label"), foreign.join(", ")));
                if standing.len() > foreign.len() {
                    held_back.push(sid.clone());
                }
            } else {
                steps.push(step);
            }
        }
    }

    repeat_reads(&ex, &lib.fns, &mut steps, &mut lines)?;

    // Cross-serving order, reversed: a serving that required another's resource retires first.
    // Only the create steps' resource keys matter here, and those ground from names, never from
    // kitchen outputs — so expand in plan mode (a failed serving recorded no outputs).
    let px = expander(&servs, plate, Source::Plan)?;
    let mut prov = Vec::new();
    for s in &servs {
        for op in arr(&s.recipe, "operations") {
            prov.push((s.id.clone(), px.step(&s.id, &op)?));
        }
    }
    let gset = |s: &J, kind: &str| -> Result<Vec<crate::plan::Ground>> {
        let args = arr(s, "args");
        arr(s, "refinements").iter().filter(|r| st(r, "kind") == kind).map(|r| ground(r.get("resource").unwrap_or(&J::Null), &[], &args)).collect()
    };
    let mut deps: Vec<(String, String)> = Vec::new();
    for (a, sa) in &prov {
        for g in gset(sa, "requires")? {
            for (b, sb) in &prov {
                if a != b && gset(sb, "ensures")?.contains(&g) && !deps.contains(&(a.clone(), b.clone())) {
                    deps.push((a.clone(), b.clone()));
                }
            }
        }
    }
    let labels_of = |sid: &str| -> Vec<String> { steps.iter().map(|s| st(s, "label")).filter(|l| l.split('/').next() == Some(sid)).collect() };
    let mut edges = Vec::new();
    for (dependent, provider) in &deps {
        for a in labels_of(dependent) {
            for b in labels_of(provider) {
                edges.push((a.clone(), b));
            }
        }
    }

    let mut scrubbed_all = true;
    if steps.is_empty() && env.dry_run {
        lines.push("plan      nothing left to delete".into());
        return Ok(dry_outcome(lines, J::Null));
    }
    let (scrub_plan, statuses): (J, BTreeMap<String, bool>) = if steps.is_empty() {
        lines.push("plan      nothing left to delete".into());
        (J::Null, todo.iter().map(|s| (s.clone(), true)).collect())
    } else {
        let planned = planner::plan(&planner::PlanInput { steps, readiness: decls.clone(), edges, wait_absent: true, wait_ready_all: false })?;
        for l in planned.lines.iter().filter(|l| l.starts_with("wave")) {
            lines.push(format!("plan      {l}"));
        }
        let (plan, run) = run_checked(lib, planned.plan, env, &mut lines, &decls)?;
        let Some(run) = run else { return Ok(dry_outcome(lines, plan)) };
        let steps = arr(&plan, "steps");
        let mut ok: BTreeMap<String, bool> = todo.iter().map(|s| (s.clone(), true)).collect();
        for (i, s) in steps.iter().enumerate() {
            if run.steps[i].status != StepStatus::Done {
                scrubbed_all = false;
                if let Some(sid) = st(s, "label").split('/').next().filter(|x| ok.contains_key(*x)) {
                    ok.insert(sid.to_string(), false);
                }
            }
        }
        if !run.ok() {
            scrubbed_all = false;
        }
        (plan, ok)
    };
    let plan_hash = scrub_plan.get("hash").cloned().unwrap_or(J::Null);
    let mut statuses = statuses;
    for sid in held_back {
        statuses.insert(sid, false);
        scrubbed_all = false;
    }

    let rs: Vec<J> = arr(k, "servings")
        .iter()
        .map(|s| {
            let sid = st(s, "id");
            if keep.contains(&sid) {
                return json!({ "id": sid, "dish": s["dish"], "recipe": s["recipe"], "status": "kept", "resources": s.get("resources").cloned().unwrap_or(json!([])) });
            }
            let done = statuses.get(&sid).copied();
            let status = match done {
                Some(true) => "scrubbed",
                Some(false) => "remaining",
                None => "scrubbed", // never provisioned: nothing stands
            };
            let res: Vec<J> = arr(s, "resources").iter().map(|r| json!({ "class": r["class"], "key": r["key"], "state": if status == "scrubbed" { "absent" } else { "exists" } })).collect();
            json!({ "id": sid, "dish": s["dish"], "recipe": s["recipe"], "status": status, "resources": res })
        })
        .collect();
    let kind = if scrubbed_all { "scrub" } else { "partial-scrub" };
    let receipt = with_address(
        "rcpt",
        json!({
            "kind": "receipt", "schema_version": "0.1.0", "receipt_kind": kind,
            "plate": k["plate"], "instance": k["instance"], "lineage": k["lineage"], "generation": k["generation"],
            "plan": if plan_hash.is_null() { k["plan"].clone() } else { plan_hash.clone() },
            "supersedes": receipt_addr, "servings": rs, "cleanup_manifest": json!([]),
            "started": started, "finished": (env.now)(),
        }),
    )?;
    lines.push(format!("{}  receipt {}", if scrubbed_all { "SCRUBBED" } else { "PARTIAL-SCRUB" }, st(&receipt, "hash")));
    Ok(Outcome { lines, plan: scrub_plan, receipt, ok: scrubbed_all })
}

// ---------------------------------------------------------------------------- audit

/// Probe every resource a provisioning receipt recorded; CLEAN when every one answers absent.
pub fn audit(lib: &Library, receipt_addr: &str, env: &mut Env) -> Result<(Vec<String>, Vec<String>)> {
    let k = lib.get(receipt_addr, "rcpt")?;
    let plate = lib.get(&st(k, "plate"), "plate")?;
    let instance = lib.get(&st(k, "instance"), "inst")?;
    let servs = servings(lib, plate, instance)?;
    let ex = expander(&servs, plate, Source::Plan)?;
    let mut lines = Vec::new();
    let mut leftovers = Vec::new();
    for rs in arr(k, "servings") {
        let sid = st(&rs, "id");
        let decls = ex.readiness(&sid)?;
        // Classes the recipe retires. A resource it never retires (an enabled service API, which
        // scrub deliberately leaves on) is kept by design, not a leftover (2026-12-15).
        let retired: Vec<String> = servs
            .iter()
            .find(|s| s.id == sid)
            .map(|s| {
                arr(&s.recipe, "retire")
                    .iter()
                    .flat_map(|r| arr(r, "refinements"))
                    .filter(|r| st(r, "kind") == "ensures" && st(r, "state") == "absent")
                    .map(|r| r.pointer("/resource/class").and_then(|c| c.as_str()).unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default();
        for r in arr(&rs, "resources") {
            let g = ground(&json!({ "class": r["class"], "key": arr(&r, "key").iter().map(|v| json!({ "kind": "lit", "value": v })).collect::<Vec<_>>() }), &[], &[])?;
            if !retired.contains(&g.class) {
                lines.push(format!("audit     {}  kept by design (its recipe never retires a `{}`)", g.render(), g.class));
                continue;
            }
            let Some(decl) = decl_for(&decls, &g.class, Some(&sid)) else {
                lines.push(format!("audit     {}  ? no probe declared — not observable", g.render()));
                leftovers.push(format!("{} (unobservable)", g.render()));
                continue;
            };
            let (status, seen) = observe_resource(lib, decl, &g.key, &|b: &J, a: &[J], _: &[(String, String)]| kitchen::read_retrying(&env.world, 0, &g.render(), b, a))?;
            if seen == Some("absent") {
                lines.push(format!("audit     {}  absent ({status})", g.render()));
            } else {
                lines.push(format!("audit     {}  ✗ STILL {} ({status})", g.render(), seen.unwrap_or("unobservable")));
                leftovers.push(g.render());
            }
        }
    }
    Ok((lines, leftovers))
}

/// RFC 3339 UTC, second precision, from the system clock (no date crate needed).
pub fn utc_now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days (H. Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_now_is_rfc3339() {
        let t = utc_now();
        assert_eq!(t.len(), 20, "{t}");
        assert!(t.ends_with('Z') && t.as_bytes()[10] == b'T');
    }

    #[test]
    fn addresses_strip_hash_and_signature() {
        let a = json!({ "kind": "x", "v": 1 });
        let mut b = a.clone();
        b["hash"] = json!("dish_whatever");
        assert_eq!(address_of("dish", &a).unwrap(), address_of("dish", &b).unwrap());
        let mut c = a.clone();
        c["signature"] = json!("sig");
        assert_eq!(address_of("patt", &a).unwrap(), address_of("patt", &c).unwrap());
        assert_ne!(address_of("dish", &a).unwrap(), address_of("dish", &c).unwrap(), "unsigned kinds hash their signature field");
    }

    /// One serving `s1` with name `network` = `vpc` and placement `project` = `p1`.
    fn one_serving() -> Serving {
        Serving {
            id: "s1".into(), dish_addr: String::new(), recipe_addr: String::new(), dish: J::Null, recipe: J::Null,
            names: BTreeMap::from([("network".to_string(), "vpc".to_string())]), derived: BTreeMap::new(),
            placement: json!({ "project": "p1" }),
        }
    }
    fn lit(v: &str) -> J {
        json!({ "kind": "lit", "value": sv(v) })
    }
    fn input(n: &str) -> J {
        json!({ "kind": "input", "name": n })
    }

    #[test]
    fn a_concat_grounds_from_its_parts_and_waits_for_a_kitchen_time_one() {
        let s = one_serving();
        let x = Expander { by_id: BTreeMap::from([("s1".to_string(), &s)]), wires: WireMap::new(), source: Source::Plan };
        let c = json!({ "kind": "concat", "parts": [lit("projects/"), input("project"), lit("/global/networks/"), input("network")] });
        assert_eq!(x.ground("s1", &c).unwrap(), Some(sv("projects/p1/global/networks/vpc")));
        assert_eq!(x.arg("s1", &c).unwrap(), sv("projects/p1/global/networks/vpc"));
        // A part known only at kitchen time: no ground value, and the argument is a template.
        let later = json!({ "kind": "concat", "parts": [lit("x/"), { "kind": "operation-output", "operation": "net-insert", "output": "link" }] });
        assert_eq!(x.ground("s1", &later).unwrap(), None);
        assert_eq!(x.arg("s1", &later).unwrap(), json!({ "kind": "variant", "tag": "LaterJson", "payload": sv("x/{{s1/net-insert.link}}") }));
        // A generated secret inside text (a config file's password): a placeholder the kitchen fills.
        let pw = json!({ "kind": "concat", "parts": [lit("requirepass "), { "kind": "secret", "generate": { "length": 32 } }, lit("\n")] });
        assert_eq!(x.ground("s1", &pw).unwrap(), None);
        assert_eq!(x.arg("s1", &pw).unwrap(), json!({ "kind": "variant", "tag": "LaterJson", "payload": sv("requirepass {{secret}}\n") }));
    }

    #[test]
    fn a_readiness_concat_keeps_its_resource_key_and_grounds_the_rest() {
        let s = one_serving();
        let x = Expander { by_id: BTreeMap::from([("s1".to_string(), &s)]), wires: WireMap::new(), source: Source::Plan };
        let key = json!({ "kind": "resource-key", "index": 0 });
        let c = json!({ "kind": "concat", "parts": [lit("projects/"), input("project"), lit("/global/networks/"), key] });
        assert_eq!(
            x.readiness_arg("s1", &c).unwrap(),
            json!({ "kind": "concat", "parts": [sv("projects/"), sv("p1"), sv("/global/networks/"), key] })
        );
        // Then grounded per resource.
        assert_eq!(planner::key_arg(&x.readiness_arg("s1", &c).unwrap(), &[sv("vpc")]).unwrap(), sv("projects/p1/global/networks/vpc"));
        // Beside the key, a kitchen-time part cannot be waited on.
        let later = json!({ "kind": "concat", "parts": [key, { "kind": "operation-output", "operation": "o", "output": "x" }] });
        assert!(x.readiness_arg("s1", &later).err().unwrap().to_string().starts_with("readiness-concat"));
    }

    #[test]
    fn a_readiness_equals_that_is_a_whole_input_is_grounded() {
        // A run, 2026-12-17: a bare input reached the kitchen unground and stopped the run.
        let mut s = one_serving();
        s.recipe = json!({ "readiness": [
            { "class": "network", "probe": "fn_get", "args": [input("project")], "limit_seconds": 60,
              "ready_when": { "path": ["name"], "equals": input("network") } },
            { "class": "subnet", "probe": "fn_get", "args": [], "limit_seconds": 60,
              "ready_when": { "path": ["state"], "equals": sv("READY") } } ] });
        let x = Expander { by_id: BTreeMap::from([("s1".to_string(), &s)]), wires: WireMap::new(), source: Source::Plan };
        let decls = x.readiness("s1").unwrap();
        assert_eq!(decls[0]["ready_when"]["equals"], sv("vpc"));
        assert_eq!(decls[1]["ready_when"]["equals"], sv("READY"), "a scalar stays as written");
    }

    #[test]
    fn a_scrub_repeats_the_read_whose_output_the_receipt_lacks() {
        // A run, 2026-12-17: it stopped after creating a Grafana policy, before reading its id.
        let out = |op: &str| json!({ "kind": "operation-output", "operation": op, "output": "id" });
        let mut s = one_serving();
        s.recipe = json!({ "operations": [
            { "id": "policy-create", "target": "create", "args": [input("network")],
              "refinements": [{ "kind": "ensures", "resource": { "class": "policy", "key": [input("network")] }, "state": "exists" }] },
            { "id": "policy-read", "target": "list", "args": [input("network")], "outputs": [{ "name": "id", "path": ["id"] }],
              "refinements": [{ "kind": "requires", "resource": { "class": "policy", "key": [input("network")] }, "state": "ready" }] },
            { "id": "token-create", "target": "mint", "args": [out("policy-read")], "outputs": [{ "name": "id", "path": ["id"] }],
              "refinements": [{ "kind": "ensures", "resource": { "class": "token", "key": [input("network")] }, "state": "exists" }] },
            { "id": "action", "target": "post", "args": [], "outputs": [{ "name": "id", "path": ["id"] }], "refinements": [] } ] });
        let outs = BTreeMap::new();
        let x = Expander { by_id: BTreeMap::from([("s1".to_string(), &s)]), wires: WireMap::new(), source: Source::Scrub(&outs) };
        let delete = |op: &str| json!({ "id": format!("{op}-delete"), "target": "delete", "args": [out(op)], "refinements": [] });
        let effects = |e: &[&str]| json!({ "signature": { "effects": e } });
        let fns = HashMap::from([("list".to_string(), effects(&["net.read"])), ("mint".to_string(), effects(&["net.write"])),
                                 ("post".to_string(), effects(&["net.read", "net.write"]))]);
        // An output the receipt lacks is a run-time argument, and the read that produces it joins the plan.
        let mut steps = vec![x.step("s1", &delete("policy-read")).unwrap()];
        assert_eq!(steps[0]["args"][0], json!({ "kind": "variant", "tag": "Later", "payload": sv("s1/policy-read.id") }));
        let mut lines = Vec::new();
        repeat_reads(&x, &fns, &mut steps, &mut lines).unwrap();
        assert_eq!(steps.iter().map(|s| st(s, "label")).collect::<Vec<_>>(), vec!["s1/policy-read-delete", "s1/policy-read"]);
        // Never a create: it would make what the scrub deletes.
        let mut steps = vec![x.step("s1", &delete("token-create")).unwrap()];
        assert!(repeat_reads(&x, &fns, &mut steps, &mut lines).err().unwrap().to_string().contains("not a read the scrub can repeat"));
        // Nor a write that declares no resource (2026-12-18 review: an action POST): its record's effects decide.
        let mut steps = vec![x.step("s1", &delete("action")).unwrap()];
        assert!(repeat_reads(&x, &fns, &mut steps, &mut lines).err().unwrap().to_string().contains("not a read the scrub can repeat"));
        // An output the receipt records is used as recorded.
        let outs = BTreeMap::from([("s1/policy-read".to_string(), BTreeMap::from([("id".to_string(), sv("p-42"))]))]);
        let x = Expander { by_id: BTreeMap::from([("s1".to_string(), &s)]), wires: WireMap::new(), source: Source::Scrub(&outs) };
        assert_eq!(x.step("s1", &delete("policy-read")).unwrap()["args"][0], sv("p-42"));
    }

    #[test]
    fn predicates_decide_coverage_on_provides() {
        let provides = json!({ "kind": "record", "fields": [
            { "name": "major", "value": { "kind": "nat", "value": 15 } },
            { "name": "ha", "value": { "kind": "bool", "value": true } } ] });
        let b = bindings_of(&provides).unwrap();
        let ge15 = json!({ "kind": "app", "op": "ge", "args": [{ "kind": "var", "name": "major" }, { "kind": "lit", "value": 15 }] });
        let ge16 = json!({ "kind": "app", "op": "ge", "args": [{ "kind": "var", "name": "major" }, { "kind": "lit", "value": 16 }] });
        let ha = json!({ "kind": "app", "op": "eq", "args": [{ "kind": "var", "name": "ha" }, { "kind": "lit", "value": true }] });
        assert!(holds(&ge15, &b));
        assert!(!holds(&ge16, &b));
        assert!(holds(&ha, &b));
    }
}
