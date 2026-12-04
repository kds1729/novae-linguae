//! `nl_validator`: library for validating Novae Linguae artifacts against
//! their JSON Schemas.
//!
//! This is the reference implementation. Other implementations of the
//! validator MUST produce identical pass/fail decisions for any valid
//! schema/instance pair; the conformance vectors at `spec/conformance/` are
//! the contract that pins this across implementations.
//!
//! This crate provides well-formedness checks for all four expression
//! sub-languages: type (`check_type_well_formed`), predicate
//! (`check_predicate_well_formed`), value (`check_value_well_formed`), and body
//! (`check_body_well_formed`).

use anyhow::{anyhow, bail, Context, Result};
use jsonschema::{Retrieve, Uri};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Surface syntax: parsers and pretty-printers for the Nova Lingua expression
/// sub-languages (see `spec/surface-syntax.md`). Gated behind the `surface`
/// feature (on by default).
#[cfg(feature = "surface")]
pub mod surface;

mod eval;
pub use eval::{check_properties, evaluate_property, Verdict};

pub mod proptest;

pub mod prove;
pub use prove::{
    build_certificate, build_certificate_in_domain, prove_by_callee_induction, prove_by_numeric_induction, prove_from_self_contract, prove_from_self_contract_by_induction, prove_self_law_through_definitions, prove_property, prove_property_in_domain,
    set_callee_contracts, set_callee_refusals, set_self_facts, set_self_measure, set_self_type, sort_of_type, type_mentions_float, CalleeContract,
    Certificate, ProofOutcome, Sort,
};
/// The Euclidean rung: residue normal forms of a certificate's `mod`/`div` terms as instances
/// of the division-uniqueness lemma (a retry on UNKNOWN in every proof ladder).
pub mod euclid;
pub mod ground;
/// The exact-division rung for the Gaussian integers (divisibility through a certified remainder's contract).
pub mod gauss;
/// The staged rung: disjunct elimination over contract-law instances, the final query over opaque
/// witnesses (uniqueness of lowest terms).
pub mod staged;

pub mod lemmas;
pub mod explore;

pub mod induct;
pub use induct::{
    build_induction, prove_by_induction, prove_by_induction_with_exploration,
    prove_by_induction_with_lemmas, prove_equiv_by_induction, InductionCertificate, InductionOutcome,
    LemmaCertificate, DEFAULT_LEMMA_DEPTH,
};

pub mod normalize;
pub use normalize::{normal_equivalent, normalize};

pub mod equiv;
pub use equiv::{parse_equiv_domain, prove_equivalent, prove_equivalent_on, EquivDomain, EquivVerdict};

pub mod compose;
pub use compose::{compose, CompositionMetadata};

pub mod cluster;
pub use cluster::{cluster, cluster_dir};

pub mod refine;
pub use refine::{check_nat_refinement, check_refinements, RefinementOutcome, RefinementReport};

pub mod terminate;
pub use terminate::{
    analyze_termination, analyze_termination_linked, analyze_termination_typed, induction_measure, induction_measure_linked,
    nat_param_positions, CalleeTerminates, LinkedTermination, Measure, MeasuredBy, MeasuredPost, TerminationOutcome,
};

pub mod complexity;
pub use complexity::{
    analyze_complexity, analyze_complexity_linked, analyze_complexity_typed, analyze_output_size, analyze_output_size_linked, component_preserve, component_shrink, parse_class, parse_output_size, CalleeComplexity, Class, ComplexityOutcome, LinkedCallees,
    OutputSize,
};

pub mod certify;
pub use certify::{certify_record, certify_record_linked, CertCheck, Certification, LinkedView};

pub mod effects;
pub use effects::{check_effects, infer_effects};

pub mod interp;
pub use interp::{
    clear_effects, clear_resolver, current_effect_grants, eval_body, run_examples, runtime_verdict,
    self_fn_from_body, set_effect_grants, set_effect_oauth, set_effect_replay, set_effect_secrets,
    set_resolver, take_effect_trace, ExampleRun, OAuthConfig,
};

pub mod typecheck;
pub use typecheck::{typecheck, typecheck_record};

pub mod seal;

pub mod delegation;
pub use delegation::{capability_covers, verify_delegation_chain, ChainLink, ChainVerdict};

pub mod attestation;
pub use attestation::{Attestation, AttestationGraph};

pub mod policy;
pub use policy::{CapabilityVerdict, CertificationVerdict, Policy, TrustVerdict};

pub mod commons_client;
pub mod respond;
pub use respond::{
    build_equivalence_assert, respond_to_message, respond_to_message_with_trust, respond_to_request,
    take_trace_artifact, verify_claim, TrustPolicy,
};

pub mod orchestrate;
pub use orchestrate::{
    asserted_result, discovery_type_pattern, orchestrate, orchestrate_stages_with_maps, orchestrate_verified, orchestrate_verified_pipeline,
    orchestrate_verified_with_maps, orchestrate_verified_with_order, orchestrate_verified_hinted, orchestrate_with_maps, resolve_stage_args,
    PipelineStage, StageArg, StageRun, StageView, VerifiedPipeline,
    Run, Step, VerifiedRun,
};

pub mod assemble;
pub use assemble::{assemble, record_solves_goal, Assembled, GoalMatch, Stage};
pub mod plan;
pub mod provision;
pub use plan::{check_plan, probe_assumptions, PlanOutcome, PlanReport, ProbeReport, Readiness};

/// Read and parse a UTF-8 JSON file from disk.
pub fn read_json(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text)
        .with_context(|| format!("parsing JSON from {}", path.display()))
}

/// Validate a JSON instance against a JSON Schema 2020-12 schema.
///
/// Resolves only same-document (`#/...`) references. For schemas that reference
/// sibling schema files (cross-file `$ref`), use [`validate_with_refs`].
///
/// Returns `Ok(())` on success. On failure, returns an error whose display
/// form contains every validation error, one per line, with instance-path
/// pointers.
pub fn validate(schema: &Value, instance: &Value) -> Result<()> {
    let validator = jsonschema::draft202012::new(schema)
        .map_err(|e| anyhow!("compiling schema: {e}"))?;
    collect_errors(&validator, instance)
}

/// Validate against a schema that may contain cross-file `$ref`s into the
/// Novae Linguae schema namespace (`https://novae-linguae.org/spec/...`).
///
/// References are resolved by [`LocalSchemaRetriever`] against `spec_dir`: the
/// logical schema identifier's filename component is looked up as a sibling
/// file there. Schemas without external references validate identically to
/// [`validate`] — the retriever is simply never consulted.
pub fn validate_with_refs(schema: &Value, instance: &Value, spec_dir: &Path) -> Result<()> {
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .with_retriever(LocalSchemaRetriever {
            spec_dir: spec_dir.to_path_buf(),
        })
        .build(schema)
        .map_err(|e| anyhow!("compiling schema: {e}"))?;
    collect_errors(&validator, instance)
}

/// Run a built validator over an instance and fold any errors into a single
/// human-readable `anyhow` error.
fn collect_errors(validator: &jsonschema::Validator, instance: &Value) -> Result<()> {
    let errors: Vec<String> = validator
        .iter_errors(instance)
        .map(|e| format!("  - at {}: {}", e.instance_path, e))
        .collect();

    if errors.is_empty() {
        Ok(())
    } else {
        let count = errors.len();
        Err(anyhow!(
            "validation failed ({} error{}):\n{}",
            count,
            if count == 1 { "" } else { "s" },
            errors.join("\n")
        ))
    }
}

/// Logical base of every Novae Linguae schema `$id` — e.g.
/// `https://novae-linguae.org/spec/v0.1/type-expression.schema.json`. Schemas
/// identify themselves by this stable namespace rather than by filesystem path,
/// so the commons stays location-independent; cross-file `$ref`s resolve
/// against the referring schema's `$id` into this same namespace.
const SCHEMA_ID_BASE: &str = "https://novae-linguae.org/spec/";

/// Resolves cross-file schema `$ref`s from a local `spec/` directory.
///
/// A reference resolves to a URI like
/// `https://novae-linguae.org/spec/v0.2/function-record.schema.json`. Schema
/// files live flat in `spec/`, but a schema that was revised in a later version
/// carries that version as a filename infix (`function-record.v0.2.schema.json`,
/// `message.v0.2.schema.json`) while unchanged schemas stay flat
/// (`type-expression.schema.json`). So this retriever maps a `vX.Y/<name>.schema.json`
/// URI to `<spec_dir>/<name>.vX.Y.schema.json` when that file exists, and falls
/// back to the flat `<spec_dir>/<name>.schema.json` otherwise — so a `v0.2`
/// reference reaches the v0.2 schema, not the v0.1 one.
struct LocalSchemaRetriever {
    spec_dir: PathBuf,
}

impl Retrieve for LocalSchemaRetriever {
    fn retrieve(
        &self,
        uri: &Uri<&str>,
    ) -> std::result::Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        let s = uri.as_str();
        let rest = s.strip_prefix(SCHEMA_ID_BASE).ok_or_else(|| {
            format!(
                "cannot resolve external $ref `{s}`: only Novae Linguae schema URIs under `{SCHEMA_ID_BASE}` resolve locally"
            )
        })?;
        // Split into the version segment (`v0.2`) and the bare filename, then prefer the version-infixed
        // schema file (`<name>.v0.2.schema.json`) over the flat one — falling back to flat for schemas
        // that were not revised in that version.
        let (version, file) = match rest.rsplit_once('/') {
            Some((dir, f)) => (dir.rsplit('/').next().filter(|v| v.starts_with('v')), f),
            None => (None, rest),
        };
        if file.is_empty() {
            return Err(format!("cannot resolve external $ref `{s}`: no schema filename in the URI").into());
        }
        let mut candidates: Vec<String> = Vec::new();
        if let (Some(v), Some(stem)) = (version, file.strip_suffix(".schema.json")) {
            candidates.push(format!("{stem}.{v}.schema.json"));
        }
        candidates.push(file.to_string());
        let path = candidates.iter().map(|c| self.spec_dir.join(c)).find(|p| p.exists()).ok_or_else(|| {
            format!("resolving $ref `{s}`: none of {candidates:?} found under {}", self.spec_dir.display())
        })?;
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("resolving $ref `{s}` -> {}: {e}", path.display()))?;
        let value = serde_json::from_str(&text)
            .map_err(|e| format!("parsing referenced schema {}: {e}", path.display()))?;
        Ok(value)
    }
}

/// JCS-canonicalize a JSON value to UTF-8 bytes per RFC 8785.
///
/// This is the canonical-form bytes referred to throughout
/// `spec/canonical-serialization.md`. The output:
/// - sorts all object keys lexicographically by UTF-16 code unit;
/// - contains no whitespace between tokens;
/// - is UTF-8 with no byte-order mark and no trailing newline;
/// - uses ECMAScript number serialization rules per JCS §3.2.2.3.
///
/// This function does NOT remove any fields. Field-removal-before-hashing
/// (e.g. stripping `hash` and `signature` for messages) is the caller's
/// responsibility, performed before invoking `canonicalize`.
pub fn canonicalize(value: &Value) -> Result<Vec<u8>> {
    serde_jcs::to_vec(value).map_err(|e| anyhow!("JCS canonicalization failed: {e}"))
}

// ---- artifact kind detection and field stripping ----

/// Identifies what kind of Novae Linguae artifact a JSON value represents.
/// Determines which fields to strip before hashing and which prefix to use
/// when rendering the resulting hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    FunctionRecord,
    Message,
    BodyExpression,
    /// A signed **certification** record — a certifier's attestation that a function record passed every
    /// "verified by default" check (`certify --sign`). Hashed and signed like a message.
    Certification,
    /// A **weights pointer** record (spec/weights.md): identity + provenance for model weights whose
    /// blobs live on ordinary static hosting, verified client-side against the record's per-file sha256.
    /// Unsigned, hashed like a function record.
    Weights,
    /// A signed **eval attestation** (`attest-weights --sign`) — a certifier's measured-capability
    /// statement about a weights record; the weights analogue of a certification. Hashed and signed
    /// like a message.
    EvalAttestation,
    /// A recorded **effect trace** (spec/trace.schema.json): the ordered `{effect, detail, result}`
    /// observations of one effectful run, wrapped as `{kind: "trace", version, ops: […]}`. Hashless
    /// and self-addressing like a body expression — the whole artifact IS the hashed content — so an
    /// `observed` claim can reference it by `trc_…` address and any verifier can replay against it.
    Trace,
    /// A **type expression** published as a commons artifact (`type_…` — what a type AST's `ref`
    /// nodes target). Hash-carrying like a function record (strips `hash`). NOT auto-detectable:
    /// several type-node kinds (`var`, `tuple`, `record`) collide with body-expression kinds, so a
    /// type artifact is always hashed/verified with an EXPLICIT `--kind type` (the node's gate keys
    /// on the `type_` address prefix instead).
    Type,
    /// A **plan** published as a commons artifact (spec/world-state.md, `plan_…`): the
    /// `{kind: "plan", assume, steps}` a `check-plan` decides, made content-addressed so a
    /// checked plan is fetchable, re-decidable, and citable by address — anyone can re-run the
    /// symbolic check against the same declarations and reach the same verdict. Unsigned and
    /// hash-carrying (strips `hash`): a plan's soundness is recomputable, never testimony.
    Plan,
}

impl ArtifactKind {
    /// Fields stripped from the artifact before JCS-canonicalizing and hashing,
    /// per `spec/canonical-serialization.md`. Body expressions have no embedded
    /// `hash` field — the whole expression IS what gets hashed.
    fn strip_fields(self) -> &'static [&'static str] {
        match self {
            ArtifactKind::FunctionRecord
            | ArtifactKind::Weights
            | ArtifactKind::Type
            | ArtifactKind::Plan => &["hash"],
            ArtifactKind::Message | ArtifactKind::Certification | ArtifactKind::EvalAttestation => {
                &["hash", "signature"]
            }
            ArtifactKind::BodyExpression | ArtifactKind::Trace => &[],
        }
    }

    /// Content-address prefix used when rendering the hash.
    pub fn prefix(self) -> &'static str {
        match self {
            ArtifactKind::FunctionRecord => "fn",
            ArtifactKind::Message => "msg",
            ArtifactKind::BodyExpression => "expr",
            ArtifactKind::Certification => "cert",
            ArtifactKind::Weights => "wgt",
            ArtifactKind::EvalAttestation => "evl",
            ArtifactKind::Trace => "trc",
            ArtifactKind::Type => "type",
            ArtifactKind::Plan => "plan",
        }
    }

    /// Auto-detect the artifact kind from the JSON shape.
    ///
    /// - A *Nova Locutio* message has a top-level `kind` field whose value is
    ///   one of the v0.1 speech acts.
    /// - A body expression has a top-level `kind` field whose value is one of
    ///   the v0.1 body-expression kinds (`var`, `lit`, `app`, `let`, `lambda`,
    ///   `case`, `field`).
    /// - A function record does not have a `kind` field but has both
    ///   `signature` and `body_hash`.
    ///
    /// Type expressions and predicate expressions overlap with body-expression
    /// on some kind names (e.g. `var`, `app`) but are not independently
    /// hashable in v0.1 — they live as embedded sub-trees of function records.
    /// At this layer, those kinds are assumed to be body expressions; pass an
    /// explicit kind to `hash_artifact_with_kind` if you need otherwise.
    pub fn detect(value: &Value) -> Result<Self> {
        let obj = value
            .as_object()
            .ok_or_else(|| anyhow!("expected JSON object at top level"))?;

        if let Some(kind_str) = obj.get("kind").and_then(|v| v.as_str()) {
            const SPEECH_ACTS: &[&str] = &[
                "request", "assert", "query", "propose", "commit", "retract", "delegate", "ack",
                "reject",
            ];
            if SPEECH_ACTS.contains(&kind_str) {
                return Ok(ArtifactKind::Message);
            }
            if kind_str == "certification" {
                return Ok(ArtifactKind::Certification);
            }
            if kind_str == "weights" {
                return Ok(ArtifactKind::Weights);
            }
            if kind_str == "eval-attestation" {
                return Ok(ArtifactKind::EvalAttestation);
            }
            if kind_str == "trace" {
                return Ok(ArtifactKind::Trace);
            }
            if kind_str == "plan" {
                return Ok(ArtifactKind::Plan);
            }
            // The nine body-expression kinds (spec/body-expression.schema.json) — incl. the
            // construction forms `variant`/`tuple` a bare 0-argument body can top out at.
            const BODY_KINDS: &[&str] = &[
                "var", "lit", "app", "let", "lambda", "case", "field", "variant", "tuple",
            ];
            if BODY_KINDS.contains(&kind_str) {
                return Ok(ArtifactKind::BodyExpression);
            }
            return Err(anyhow!(
                "cannot auto-detect artifact kind from top-level `kind` = `{kind_str}`. Not a Nova Locutio speech act and not a body-expression kind. A TYPE expression is hashable with an explicit `--kind type` (its node kinds collide with body-expression kinds, so it is never auto-detected); predicate expressions are not independently hashable at this layer in v0.1."
            ));
        }

        if obj.contains_key("signature") && obj.contains_key("body_hash") {
            return Ok(ArtifactKind::FunctionRecord);
        }

        Err(anyhow!(
            "could not detect artifact kind from JSON shape — expected a function record (has 'signature' and 'body_hash'), a Nova Locutio message (top-level `kind` is a speech act), or a body expression (top-level `kind` is one of var/lit/app/let/lambda/case/field)"
        ))
    }
}

/// Return a copy of `value` with the fields stripped that would be removed
/// before hashing for the given artifact kind.
pub fn strip_for_hash(value: &Value, kind: ArtifactKind) -> Value {
    match value {
        Value::Object(map) => {
            let mut cloned = map.clone();
            for field in kind.strip_fields() {
                cloned.remove(*field);
            }
            Value::Object(cloned)
        }
        _ => value.clone(),
    }
}

// ---- BLAKE3-256 hashing ----

/// BLAKE3-256 hash of arbitrary bytes. Returns the 32 raw bytes of the digest.
pub fn blake3_hash(bytes: &[u8]) -> [u8; 32] {
    *blake3::hash(bytes).as_bytes()
}

/// Render a 32-byte hash as `<prefix>_<64 lowercase hex chars>`.
pub fn format_hash(prefix: &str, hash: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(prefix.len() + 1 + 64);
    out.push_str(prefix);
    out.push('_');
    for byte in hash {
        write!(out, "{:02x}", byte).expect("writing to String is infallible");
    }
    out
}

/// sha256 of arbitrary bytes as 64 lowercase hex chars — the blob-store addressing scheme
/// (`GET /v0/blobs/{sha256}`, spec/commons.md): weights blobs and by-address example values
/// (`examples[].result_blob`). Distinct from the BLAKE3 record namespace by design — blobs are
/// opaque bytes outside the JCS pipeline (spec/weights.md).
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    use std::fmt::Write;
    for byte in digest {
        write!(out, "{:02x}", byte).expect("writing to String is infallible");
    }
    out
}

/// Compute the content-hash of an artifact end-to-end, with the given kind:
/// strip the kind-appropriate fields, JCS-canonicalize, BLAKE3-256, and format
/// with the kind's prefix. Returns e.g. `fn_<hex>`, `msg_<hex>`, `expr_<hex>`.
pub fn hash_artifact_with_kind(value: &Value, kind: ArtifactKind) -> Result<String> {
    let stripped = strip_for_hash(value, kind);
    let canonical = canonicalize(&stripped)?;
    let hash = blake3_hash(&canonical);
    Ok(format_hash(kind.prefix(), &hash))
}

/// Compute the content-hash of an artifact, auto-detecting its kind from the
/// JSON shape. See `ArtifactKind::detect` for the detection rules.
pub fn hash_artifact(value: &Value) -> Result<String> {
    let kind = ArtifactKind::detect(value)?;
    hash_artifact_with_kind(value, kind)
}

/// Build an address → body-AST link map from a directory of records / body-expression files, for
/// composition and the agent loop (`run --records`, `respond --records`).
///
/// A body-expression file (top-level `kind` is one of the seven body kinds) is indexed by its own
/// `expr_…` content-address. A function record (`hash` starts `fn_`) whose `body_hash` resolves to
/// one of those bodies is additionally indexed by its `fn_…` address. So both a record's `body_hash`
/// and a `fn_ref` to the record itself resolve to the same body — that's what lets composites run
/// end-to-end (principle 4: assemble from existing records).
pub fn build_link_map(dir: &Path) -> Result<std::collections::HashMap<String, Value>> {
    use std::collections::HashMap;
    // The nine body-expression kinds (spec/body-expression.schema.json). `variant`/`tuple` are the
    // construction forms a 0-argument function's *bare* body can top out at (`\-> Just(3)`,
    // `\-> (a, b)`) — omitting them left such bodies unindexed and thus unresolvable.
    const BODY_KINDS: [&str; 9] =
        ["lambda", "var", "lit", "app", "let", "case", "field", "variant", "tuple"];
    let mut bodies_by_expr: HashMap<String, Value> = HashMap::new();
    let mut records = vec![];
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        // A `blob-<sha256>.json` sidecar: the JCS-canonical value-expression bytes of a by-address
        // example value (`examples[].result_blob`). Verified against the sha256 its name claims on
        // load — same hash-is-the-truth boundary as fetching it from a node's blob store — and
        // indexed under `blob_<sha256>` so `run_examples` resolves it like a trace reference.
        let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if let Some(hex) = fname.strip_prefix("blob-").and_then(|s| s.strip_suffix(".json")) {
            if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
                let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
                let digest = sha256_hex(&bytes);
                if digest != hex {
                    bail!("blob sidecar {} hashes to sha256 {digest}, not the {hex} its name claims — refusing the corrupted blob", path.display());
                }
                let v: Value = serde_json::from_slice(&bytes)
                    .with_context(|| format!("blob sidecar {} is not JSON (a result_blob carries value-expression bytes)", path.display()))?;
                bodies_by_expr.insert(format!("blob_{hex}"), v);
                continue;
            }
        }
        let v = read_json(&path)?;
        let is_record = v.get("hash").and_then(|h| h.as_str()).is_some_and(|h| h.starts_with("fn_"));
        if is_record {
            records.push(v);
        } else if v.get("kind").and_then(|k| k.as_str()).is_some_and(|k| BODY_KINDS.contains(&k)) {
            let addr = hash_artifact_with_kind(&v, ArtifactKind::BodyExpression)?;
            bodies_by_expr.insert(addr, v);
        } else if v.get("kind").and_then(|k| k.as_str()) == Some("trace") {
            // A recorded effect trace, indexed by its trc_… self-address so an `observed` claim's
            // trace reference resolves the same way a body reference does.
            let addr = hash_artifact_with_kind(&v, ArtifactKind::Trace)?;
            bodies_by_expr.insert(addr, v);
        }
    }
    let mut map = bodies_by_expr.clone();
    for r in records {
        if let (Some(h), Some(bh)) = (r["hash"].as_str(), r.get("body_hash").and_then(|b| b.as_str())) {
            if let Some(b) = bodies_by_expr.get(bh) {
                map.insert(h.to_string(), b.clone());
            }
        }
    }
    Ok(map)
}

/// Build an address → function-record map from a directory (every `fn_…`-hashed JSON file). Backs
/// the agent loop's `validate` (resolve the target's record for typecheck/run) and `query` (the
/// searchable record set).
pub fn build_record_map(dir: &Path) -> Result<std::collections::HashMap<String, Value>> {
    use std::collections::HashMap;
    let mut map: HashMap<String, Value> = HashMap::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let v = read_json(&path)?;
        if let Some(h) = v.get("hash").and_then(|h| h.as_str()).filter(|h| h.starts_with("fn_")) {
            map.insert(h.to_string(), v);
        }
    }
    Ok(map)
}

// ---- canonical builtin type artifacts (the v0.2 builtin→ref fold) ----

/// The closed v0.1 builtin type vocabulary (spec/type-expression.schema.json).
pub const BUILTIN_TYPE_NAMES: [&str; 15] = [
    "bool", "int", "nat", "float", "string", "bytes", "unit", "never", "List", "Maybe", "Result",
    "Map", "Set", "Json", "secret",
];

/// The canonical commons type artifact for a builtin is **the builtin node itself** — hashing
/// `{"kind":"builtin","name":"int"}` with `--kind type` gives the primitive its stable commons
/// address ("v0.2+ will likely fold these into 'ref' once the primitives have stable hashes in
/// the commons", spec/type-expression.schema.json). Because the definition is deterministic, the
/// address is recomputable locally: `ref`-to-canonical-artifact and the builtin spelling are
/// decidably interchangeable without a store lookup.
///
/// Returns the canonical `type_…` address → builtin-name map, computed once.
pub fn canonical_builtin_type_targets() -> &'static std::collections::HashMap<String, &'static str>
{
    static MAP: std::sync::OnceLock<std::collections::HashMap<String, &'static str>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        BUILTIN_TYPE_NAMES
            .iter()
            .map(|name| {
                let node = serde_json::json!({ "kind": "builtin", "name": name });
                let addr = hash_artifact_with_kind(&node, ArtifactKind::Type)
                    .expect("a builtin node always canonicalizes");
                (addr, *name)
            })
            .collect()
    })
}

/// The canonical `type_…` address of one builtin's type artifact.
pub fn canonical_builtin_type_address(name: &str) -> Option<String> {
    if !BUILTIN_TYPE_NAMES.contains(&name) {
        return None;
    }
    let node = serde_json::json!({ "kind": "builtin", "name": name });
    hash_artifact_with_kind(&node, ArtifactKind::Type).ok()
}

/// The builtin name a single type node denotes: a `builtin` node's own name, or the builtin a
/// `ref`-to-canonical-artifact folds to. Non-canonical refs and every other node kind are `None`.
pub fn builtin_type_name(ty: &Value) -> Option<&'static str> {
    match ty.get("kind").and_then(|k| k.as_str()) {
        Some("builtin") => {
            let n = ty.get("name")?.as_str()?;
            BUILTIN_TYPE_NAMES.iter().find(|b| **b == n).copied()
        }
        Some("ref") => {
            let target = ty.get("target")?.as_str()?;
            canonical_builtin_type_targets().get(target).copied()
        }
        _ => None,
    }
}

/// Fold every `ref` to a canonical builtin type artifact back into the builtin node, recursively —
/// the local normal form for v0.2 type ASTs. Consumers apply this at the boundary where a
/// `signature.type` enters, so their structural walkers (which key on `{"kind":"builtin",…}`)
/// treat the two spellings identically: the HM typechecker, the coarse sort filter, the
/// float-domain prover guard, the `nat` recognizers, shape bucketing, and output-size analysis.
/// Non-canonical refs (user-defined types) are left opaque, exactly as before.
pub fn fold_canonical_type_refs(ty: &Value) -> Value {
    match ty {
        Value::Object(map) => {
            if map.get("kind").and_then(|k| k.as_str()) == Some("ref") {
                if let Some(name) = map
                    .get("target")
                    .and_then(|t| t.as_str())
                    .and_then(|t| canonical_builtin_type_targets().get(t))
                {
                    return serde_json::json!({ "kind": "builtin", "name": name });
                }
            }
            Value::Object(map.iter().map(|(k, v)| (k.clone(), fold_canonical_type_refs(v))).collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(fold_canonical_type_refs).collect()),
        _ => ty.clone(),
    }
}

// ---- hash verification ----

/// Result of comparing an artifact's stored `hash` field to its recomputed
/// content-hash.
#[derive(Debug, Clone)]
pub struct HashVerification {
    /// The hash recorded in the artifact's `hash` field, if any. `None` means
    /// the artifact had no `hash` field at all.
    pub stored: Option<String>,
    /// The hash computed from the artifact's current contents.
    pub computed: String,
    /// True iff a stored hash existed and equals the computed hash.
    pub matches: bool,
}

/// Verify an artifact's stored `hash` against its recomputed content-hash,
/// using the supplied kind.
pub fn verify_artifact_hash_with_kind(
    value: &Value,
    kind: ArtifactKind,
) -> Result<HashVerification> {
    let stored = value
        .get("hash")
        .and_then(|v| v.as_str())
        .map(String::from);
    let computed = hash_artifact_with_kind(value, kind)?;
    let matches = stored.as_deref() == Some(computed.as_str());
    Ok(HashVerification {
        stored,
        computed,
        matches,
    })
}

/// Verify an artifact's stored `hash` against its recomputed content-hash,
/// auto-detecting the kind from the JSON shape.
pub fn verify_artifact_hash(value: &Value) -> Result<HashVerification> {
    let kind = ArtifactKind::detect(value)?;
    verify_artifact_hash_with_kind(value, kind)
}

// ---- Ed25519 signing and verification (Nova Locutio messages) ----

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};

/// Derive a deterministic Ed25519 signing key from a seed string. The seed is
/// BLAKE3-hashed to 32 bytes which become the secret-key scalar. Identical
/// seeds always produce identical keypairs — useful for reproducible
/// examples, harmless as a security matter when the seed itself is public.
pub fn signing_key_from_seed(seed: &str) -> SigningKey {
    let h = blake3_hash(seed.as_bytes());
    SigningKey::from_bytes(&h)
}

/// Format an Ed25519 verifying key as `did:nova:<64-hex>`, the v0.1 DID method
/// for Novae Linguae. The 64 hex chars are the raw 32-byte Ed25519 public key,
/// which lets a receiver extract the public key from the DID without any
/// resolver lookup.
pub fn did_nova_from_pubkey(pubkey: &VerifyingKey) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity("did:nova:".len() + 64);
    s.push_str("did:nova:");
    for byte in pubkey.as_bytes() {
        write!(s, "{:02x}", byte).expect("writing to String is infallible");
    }
    s
}

/// Parse a `did:nova:<64-hex>` DID and extract its embedded Ed25519 verifying
/// key. Other DID methods (e.g. `did:key:`) are not supported in v0.1.
pub fn pubkey_from_did_nova(did: &str) -> Result<VerifyingKey> {
    let suffix = did
        .strip_prefix("did:nova:")
        .ok_or_else(|| anyhow!("v0.1 only supports did:nova: DIDs; got {did}"))?;
    if suffix.len() != 64 {
        return Err(anyhow!(
            "did:nova suffix must be 64 hex chars, got {} chars in {did}",
            suffix.len()
        ));
    }
    let mut bytes = [0u8; 32];
    for i in 0..32 {
        bytes[i] = u8::from_str_radix(&suffix[i * 2..i * 2 + 2], 16)
            .map_err(|e| anyhow!("invalid hex in DID {did}: {e}"))?;
    }
    VerifyingKey::from_bytes(&bytes)
        .map_err(|e| anyhow!("DID does not encode a valid Ed25519 public key: {e}"))
}

/// Encode an Ed25519 signature as `ed25519:<base64>`.
pub fn format_signature(sig: &Signature) -> String {
    use base64::Engine;
    let engine = base64::engine::general_purpose::STANDARD;
    format!("ed25519:{}", engine.encode(sig.to_bytes()))
}

/// Parse an `ed25519:<base64>` signature string into an Ed25519 signature.
pub fn parse_signature(s: &str) -> Result<Signature> {
    use base64::Engine;
    let b64 = s
        .strip_prefix("ed25519:")
        .ok_or_else(|| anyhow!("signature must start with 'ed25519:': {s}"))?;
    let engine = base64::engine::general_purpose::STANDARD;
    let bytes = engine
        .decode(b64)
        .map_err(|e| anyhow!("invalid base64 in signature: {e}"))?;
    if bytes.len() != 64 {
        return Err(anyhow!(
            "Ed25519 signature must be 64 bytes; got {}",
            bytes.len()
        ));
    }
    let arr: [u8; 64] = bytes
        .try_into()
        .map_err(|_| anyhow!("signature byte conversion failed"))?;
    Ok(Signature::from_bytes(&arr))
}

/// Sign a Nova Locutio message in place. Sets:
/// 1. `from` to the `did:nova:<hex>` of the signing key's public key.
/// 2. `hash` to BLAKE3-256(canonical(msg − {hash, signature})), prefixed `msg_`.
/// 3. `signature` to ed25519:<base64-of-Ed25519(canonical(msg − {signature}))>.
///
/// The hash is included in what is signed, so signature also covers the hash.
/// Both transformations operate on the same JSON object; the caller passes a
/// mutable reference.
pub fn sign_message(value: &mut Value, signing_key: &SigningKey) -> Result<()> {
    sign_artifact(value, signing_key, ArtifactKind::Message)
}

/// Sign a signable artifact (a message or a certification) in place, using the artifact kind's hash
/// prefix. Same convention as [`sign_message`]: sets `from` to the signer's `did:nova:` DID, `hash` to
/// `BLAKE3(canonical(v − {hash, signature}))` with the kind's prefix, and `signature` to
/// `ed25519:<base64(Ed25519(canonical(v − {signature})))>` (so the signature covers the hash).
pub fn sign_artifact(value: &mut Value, signing_key: &SigningKey, kind: ArtifactKind) -> Result<()> {
    let pubkey = signing_key.verifying_key();
    let did = did_nova_from_pubkey(&pubkey);

    // Set `from` to match the signing identity.
    let obj = value
        .as_object_mut()
        .ok_or_else(|| anyhow!("expected JSON object at top level"))?;
    obj.insert("from".to_string(), Value::String(did));

    // Compute and set `hash` = BLAKE3(canonical(v − {hash, signature})), with the kind's prefix.
    let mut for_hash = Value::Object(obj.clone());
    if let Some(map) = for_hash.as_object_mut() {
        map.remove("hash");
        map.remove("signature");
    }
    let canonical_h = canonicalize(&for_hash)?;
    let h = blake3_hash(&canonical_h);
    let hash_str = format_hash(kind.prefix(), &h);
    obj.insert("hash".to_string(), Value::String(hash_str));

    // Compute and set `signature` = Ed25519(canonical(msg − {signature})).
    // The hash field IS included in the signed bytes.
    let mut for_sig = Value::Object(obj.clone());
    if let Some(map) = for_sig.as_object_mut() {
        map.remove("signature");
    }
    let canonical_s = canonicalize(&for_sig)?;
    let sig = signing_key.sign(&canonical_s);
    obj.insert("signature".to_string(), Value::String(format_signature(&sig)));

    Ok(())
}

/// Verify the Ed25519 signature on a message. Extracts the public key from the
/// `from` DID, recomputes canonical(msg − {signature}), and checks the
/// signature against the public key.
pub fn verify_signature(value: &Value) -> Result<()> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("expected JSON object at top level"))?;

    let from = obj
        .get("from")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("message has no `from` field"))?;
    let pubkey = pubkey_from_did_nova(from)
        .context("resolving public key from `from` DID")?;

    let sig_str = obj
        .get("signature")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("message has no `signature` field"))?;
    let signature = parse_signature(sig_str).context("parsing `signature` field")?;

    let mut for_sig = Value::Object(obj.clone());
    if let Some(map) = for_sig.as_object_mut() {
        map.remove("signature");
    }
    let signed_bytes = canonicalize(&for_sig)?;

    pubkey
        .verify(&signed_bytes, &signature)
        .map_err(|e| anyhow!("Ed25519 signature verification failed: {e}"))
}

// ---- well-formedness checks for type expressions ----

/// Check well-formedness of a Nova Lingua type expression. Validates rules
/// that JSON Schema cannot express on its own:
///
/// - **Type-variable scoping**: every `var` is bound by an enclosing `forall`.
/// - **Rank-1 polymorphism**: `forall` appears only at the outermost position
///   of a type, never nested inside function-argument positions or other
///   inner positions.
/// - **Uniqueness within `record.fields`**: field names are unique.
/// - **Uniqueness within `sum.variants`**: variant tags are unique.
/// - **`apply.ctor` kind compatibility**: the ctor must itself be a `var`,
///   `ref`, `builtin`, or `apply` (chained partial application). Concrete
///   types like `fn`, `tuple`, `record`, `sum` are not type constructors and
///   cannot appear in `ctor` position.
///
/// Does NOT re-check anything JSON Schema already enforces. Run `validate`
/// against `type-expression.schema.json` first; this is the second pass.
pub fn check_type_well_formed(value: &Value) -> Result<()> {
    check_type_node(value, &[], true)
}

fn check_type_node(value: &Value, bound_vars: &[String], allow_forall: bool) -> Result<()> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("type expression must be a JSON object"))?;
    let kind = obj
        .get("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("type expression is missing the `kind` field"))?;

    match kind {
        "var" => {
            let name = obj
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("`var` is missing `name`"))?;
            if !bound_vars.iter().any(|v| v == name) {
                return Err(anyhow!(
                    "type variable `{name}` is not bound by any enclosing forall (in scope: [{}])",
                    bound_vars.join(", ")
                ));
            }
        }
        "ref" | "builtin" => {
            // Leaves; no recursion needed. JSON Schema has already validated
            // the shape and any enum constraints.
        }
        "forall" => {
            if !allow_forall {
                return Err(anyhow!(
                    "forall is only allowed at the outermost position of a type (rank-1 polymorphism, v0.1)"
                ));
            }
            let vars = obj
                .get("vars")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`forall` is missing `vars`"))?;
            let mut new_bound: Vec<String> = bound_vars.to_vec();
            for v in vars {
                let name = v
                    .as_str()
                    .ok_or_else(|| anyhow!("`forall.vars[]` entries must be strings"))?;
                new_bound.push(name.to_string());
            }
            let body = obj
                .get("body")
                .ok_or_else(|| anyhow!("`forall` is missing `body`"))?;
            // Forall body cannot contain another forall in v0.1.
            check_type_node(body, &new_bound, false)?;
        }
        "fn" => {
            let params = obj
                .get("params")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`fn` is missing `params`"))?;
            for p in params {
                check_type_node(p, bound_vars, false)?;
            }
            let result = obj
                .get("result")
                .ok_or_else(|| anyhow!("`fn` is missing `result`"))?;
            check_type_node(result, bound_vars, false)?;
        }
        "apply" => {
            let ctor = obj
                .get("ctor")
                .ok_or_else(|| anyhow!("`apply` is missing `ctor`"))?;
            let ctor_kind = ctor
                .as_object()
                .and_then(|o| o.get("kind"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("`apply.ctor` must be a type expression with a `kind`"))?;
            match ctor_kind {
                "var" | "ref" | "builtin" | "apply" => {}
                other => {
                    return Err(anyhow!(
                        "`apply.ctor` must be of kind var | ref | builtin | apply; got `{other}` (kind `{other}` is not a type constructor)"
                    ));
                }
            }
            check_type_node(ctor, bound_vars, false)?;
            let args = obj
                .get("args")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`apply` is missing `args`"))?;
            for a in args {
                check_type_node(a, bound_vars, false)?;
            }
        }
        "tuple" => {
            let elems = obj
                .get("elems")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`tuple` is missing `elems`"))?;
            for e in elems {
                check_type_node(e, bound_vars, false)?;
            }
        }
        "record" => {
            let fields = obj
                .get("fields")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`record` is missing `fields`"))?;
            let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for f in fields {
                let name = f
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("`record.fields[]` entries must have `name`"))?;
                if !seen.insert(name) {
                    return Err(anyhow!("record field `{name}` appears more than once"));
                }
                let ty = f
                    .get("type")
                    .ok_or_else(|| anyhow!("`record.fields[].type` is required"))?;
                check_type_node(ty, bound_vars, false)?;
            }
        }
        "sum" => {
            let variants = obj
                .get("variants")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`sum` is missing `variants`"))?;
            let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for v in variants {
                let tag = v
                    .get("tag")
                    .and_then(|x| x.as_str())
                    .ok_or_else(|| anyhow!("`sum.variants[]` entries must have `tag`"))?;
                if !seen.insert(tag) {
                    return Err(anyhow!("sum variant tag `{tag}` appears more than once"));
                }
                if let Some(t) = v.get("type") {
                    check_type_node(t, bound_vars, false)?;
                }
            }
        }
        other => {
            return Err(anyhow!(
                "unknown type-expression kind `{other}` (expected one of: var, ref, builtin, forall, fn, apply, tuple, record, sum)"
            ));
        }
    }
    Ok(())
}

// ---- well-formedness checks for predicate expressions ----

/// Check well-formedness of a Nova Lingua predicate expression. Validates
/// rules that JSON Schema cannot express on its own:
///
/// - **Arity of known built-in operators**: each operator in the closed v0.1
///   vocabulary (`not`, `and`, `eq`, `length`, `foldl`, etc.) must be applied
///   to the expected number of arguments. Unknown ops — content-address
///   references like `fn_<hex>` and names resolved from the enclosing scope —
///   are not checked here; their arity is the verifier's responsibility.
/// - **Structural recursion**: nested predicate nodes must themselves be
///   well-formed.
///
/// Does NOT re-check anything JSON Schema already enforces (field presence,
/// type constraints, `uniqueItems` on `forall`/`exists` vars). Run `validate`
/// against `predicate-expression.schema.json` first; this is the second pass.
pub fn check_predicate_well_formed(value: &Value) -> Result<()> {
    check_predicate_node(value)
}

/// v0.1 closed built-in operator vocabulary with expected arities.
/// Ops absent from this table (content-address refs, scope vars) skip the
/// arity check.
static PREDICATE_OP_ARITIES: &[(&str, usize)] = &[
    ("nil", 0),
    ("not", 1),
    ("neg", 1),
    ("length", 1),
    ("head", 1),
    ("tail", 1),
    ("id", 1),
    ("and", 2),
    ("or", 2),
    ("implies", 2),
    ("iff", 2),
    ("eq", 2),
    ("neq", 2),
    ("lt", 2),
    ("le", 2),
    ("gt", 2),
    ("ge", 2),
    ("add", 2),
    ("sub", 2),
    ("mul", 2),
    ("div", 2),
    ("mod", 2),
    ("cons", 2),
    ("map", 2),
    ("filter", 2),
    ("compose", 2),
    ("foldl", 3),
    ("foldr", 3),
];

fn check_predicate_node(value: &Value) -> Result<()> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("predicate expression must be a JSON object"))?;
    let kind = obj
        .get("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("predicate expression missing `kind` field"))?;

    match kind {
        "var" | "lit" => {}
        "app" => {
            let op = obj
                .get("op")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("`app` missing `op`"))?;
            let args = obj
                .get("args")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`app` missing `args`"))?;
            if let Some(&(_, expected)) =
                PREDICATE_OP_ARITIES.iter().find(|(name, _)| *name == op)
            {
                if args.len() != expected {
                    return Err(anyhow!(
                        "built-in op `{op}` expects {expected} argument(s), got {}",
                        args.len()
                    ));
                }
            }
            for arg in args {
                check_predicate_node(arg)?;
            }
        }
        "forall" | "exists" => {
            let body = obj
                .get("body")
                .ok_or_else(|| anyhow!("`{kind}` missing `body`"))?;
            check_predicate_node(body)?;
        }
        // The sum eliminator, in a predicate as in a body (the same node shape): the scrutinee
        // and every arm's body are predicates; patterns are the body-expression pattern kinds.
        "case" => {
            let scrutinee = obj
                .get("scrutinee")
                .ok_or_else(|| anyhow!("`case` missing `scrutinee`"))?;
            check_predicate_node(scrutinee)?;
            let arms = obj
                .get("arms")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`case` missing `arms`"))?;
            if arms.is_empty() {
                return Err(anyhow!("`case` needs at least one arm"));
            }
            for arm in arms {
                let pat_kind = arm.get("pattern").and_then(|p| p.get("kind")).and_then(|k| k.as_str());
                if !matches!(pat_kind, Some("wildcard" | "bind" | "variant" | "lit" | "tuple")) {
                    return Err(anyhow!("`case` arm pattern must be a wildcard, bind, variant, lit or tuple pattern"));
                }
                let body = arm.get("body").ok_or_else(|| anyhow!("`case` arm missing `body`"))?;
                check_predicate_node(body)?;
            }
        }
        other => {
            return Err(anyhow!(
                "unknown predicate-expression kind `{other}` (expected: var, lit, lit_blob, app, forall, exists, case)"
            ));
        }
    }
    Ok(())
}

// ---- well-formedness checks for value expressions ----

/// Check well-formedness of a Nova Lingua value expression. Validates rules
/// that JSON Schema cannot express on its own:
///
/// - **Record field name uniqueness**: `record.fields[*].name` values must be
///   unique within a single record (JSON Schema `uniqueItems` cannot enforce
///   uniqueness across a sub-key).
/// - **Structural recursion**: nested value nodes (list/tuple elements,
///   record field values, variant payloads) must themselves be well-formed.
///
/// Does NOT re-check anything JSON Schema already enforces. Run `validate`
/// against `value-expression.schema.json` first; this is the second pass.
pub fn check_value_well_formed(value: &Value) -> Result<()> {
    check_value_node(value)
}

fn check_value_node(value: &Value) -> Result<()> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("value expression must be a JSON object"))?;
    let kind = obj
        .get("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("value expression missing `kind` field"))?;

    match kind {
        "bool" | "int" | "nat" | "float" | "string" | "bytes" | "unit" | "fn_ref" => {}
        "list" => {
            let elems = obj
                .get("elems")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`list` missing `elems`"))?;
            for elem in elems {
                check_value_node(elem)?;
            }
        }
        "tuple" => {
            let elems = obj
                .get("elems")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`tuple` missing `elems`"))?;
            for elem in elems {
                check_value_node(elem)?;
            }
        }
        "record" => {
            let fields = obj
                .get("fields")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`record` missing `fields`"))?;
            let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for field in fields {
                let name = field
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("`record.fields[]` entry missing `name`"))?;
                if !seen.insert(name) {
                    return Err(anyhow!("record field `{name}` appears more than once"));
                }
                let val = field
                    .get("value")
                    .ok_or_else(|| anyhow!("`record.fields[].value` is required"))?;
                check_value_node(val)?;
            }
        }
        "variant" => {
            if let Some(payload) = obj.get("payload") {
                check_value_node(payload)?;
            }
        }
        "map" => {
            // Keys must be unique AND sorted (code-point order): sortedness is part of the
            // CANONICAL form — equal maps must serialize (and hash) identically, so an
            // out-of-order entry list is ill-formed, not merely unconventional.
            let entries = obj
                .get("entries")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`map` missing `entries`"))?;
            let mut prev: Option<&str> = None;
            for entry in entries {
                let key = entry
                    .get("key")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("`map.entries[]` entry missing string `key`"))?;
                match prev {
                    Some(p) if p == key => {
                        return Err(anyhow!("map key `{key}` appears more than once"));
                    }
                    Some(p) if p > key => {
                        return Err(anyhow!(
                            "map entries not in canonical order: `{key}` after `{p}` (sort by key, code-point order)"
                        ));
                    }
                    _ => {}
                }
                prev = Some(key);
                let val = entry
                    .get("value")
                    .ok_or_else(|| anyhow!("`map.entries[].value` is required"))?;
                check_value_node(val)?;
            }
        }
        other => {
            return Err(anyhow!(
                "unknown value-expression kind `{other}` (expected: bool, int, nat, float, string, bytes, unit, list, tuple, record, variant, fn_ref, map)"
            ));
        }
    }
    Ok(())
}

// ---- well-formedness checks for body expressions ----

/// Check well-formedness of a Nova Lingua body expression. Validates rules
/// that JSON Schema cannot express on its own:
///
/// - **Lambda parameter name uniqueness**: `lambda.params[*].name` values must
///   be unique within a single lambda (JSON Schema cannot enforce key-uniqueness
///   across array elements).
/// - **Structural recursion into sub-expressions**: `app.fn`, `app.args[]`,
///   `let.value`, `let.body`, `lambda.body`, `case.scrutinee`, case arm bodies
///   and patterns, and `field.record` must themselves be well-formed.
/// - **Literal value well-formedness**: `lit.value` and `pat_lit.value` must
///   satisfy `check_value_well_formed`.
///
/// Does NOT check variable scoping (that requires the enclosing function's
/// parameter list) or pattern exhaustiveness (that requires the scrutinee's
/// type). Run `validate` against `body-expression.schema.json` first; this is
/// the second pass.
pub fn check_body_well_formed(value: &Value) -> Result<()> {
    check_body_node(value)
}

fn check_body_node(value: &Value) -> Result<()> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("body expression must be a JSON object"))?;
    let kind = obj
        .get("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("body expression missing `kind` field"))?;

    match kind {
        "var" => {}
        "lit" => {
            let val = obj
                .get("value")
                .ok_or_else(|| anyhow!("`lit` missing `value`"))?;
            check_value_well_formed(val)?;
        }
        "app" => {
            let fn_expr = obj
                .get("fn")
                .ok_or_else(|| anyhow!("`app` missing `fn`"))?;
            check_body_node(fn_expr)?;
            let args = obj
                .get("args")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`app` missing `args`"))?;
            for arg in args {
                check_body_node(arg)?;
            }
        }
        "let" => {
            let value_expr = obj
                .get("value")
                .ok_or_else(|| anyhow!("`let` missing `value`"))?;
            check_body_node(value_expr)?;
            let body_expr = obj
                .get("body")
                .ok_or_else(|| anyhow!("`let` missing `body`"))?;
            check_body_node(body_expr)?;
        }
        "lambda" => {
            let params = obj
                .get("params")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`lambda` missing `params`"))?;
            let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for param in params {
                let name = param
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("`lambda.params[]` entry missing `name`"))?;
                if !seen.insert(name) {
                    return Err(anyhow!("lambda parameter `{name}` appears more than once"));
                }
            }
            let body_expr = obj
                .get("body")
                .ok_or_else(|| anyhow!("`lambda` missing `body`"))?;
            check_body_node(body_expr)?;
        }
        "case" => {
            let scrutinee = obj
                .get("scrutinee")
                .ok_or_else(|| anyhow!("`case` missing `scrutinee`"))?;
            check_body_node(scrutinee)?;
            let arms = obj
                .get("arms")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`case` missing `arms`"))?;
            for arm in arms {
                let pattern = arm
                    .get("pattern")
                    .ok_or_else(|| anyhow!("`case` arm missing `pattern`"))?;
                check_pattern_node(pattern)?;
                let arm_body = arm
                    .get("body")
                    .ok_or_else(|| anyhow!("`case` arm missing `body`"))?;
                check_body_node(arm_body)?;
            }
        }
        "field" => {
            let record = obj
                .get("record")
                .ok_or_else(|| anyhow!("`field` missing `record`"))?;
            check_body_node(record)?;
        }
        "variant" => {
            // Variant CONSTRUCTION with an optional computed-payload EXPRESSION (`Just(a / b)`) —
            // the expression-level counterpart of the `variant` value kind.
            obj.get("tag")
                .and_then(|t| t.as_str())
                .ok_or_else(|| anyhow!("`variant` expression missing string `tag`"))?;
            if let Some(payload) = obj.get("payload") {
                check_body_node(payload)?;
            }
        }
        "tuple" => {
            // Tuple CONSTRUCTION with computed-element EXPRESSIONS (`(f a, g b)`), ≥2 elements —
            // the expression-level counterpart of the `tuple` value kind.
            let elems = obj
                .get("elems")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`tuple` expression missing `elems` array"))?;
            if elems.len() < 2 {
                return Err(anyhow!("`tuple` expression needs at least two elements"));
            }
            for e in elems {
                check_body_node(e)?;
            }
        }
        other => {
            return Err(anyhow!(
                "unknown body-expression kind `{other}` (expected: var, lit, app, let, lambda, case, field, variant, tuple)"
            ));
        }
    }
    Ok(())
}

fn check_pattern_node(value: &Value) -> Result<()> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("pattern must be a JSON object"))?;
    let kind = obj
        .get("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("pattern missing `kind` field"))?;

    match kind {
        "wildcard" | "bind" => {}
        "variant" => {
            if let Some(payload) = obj.get("payload") {
                check_pattern_node(payload)?;
            }
        }
        "lit" => {
            let val = obj
                .get("value")
                .ok_or_else(|| anyhow!("`lit` pattern missing `value`"))?;
            check_value_well_formed(val)?;
        }
        "tuple" => {
            let elems = obj
                .get("elems")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("`tuple` pattern missing `elems` array"))?;
            if elems.len() < 2 {
                return Err(anyhow!("`tuple` pattern needs at least two elements"));
            }
            for e in elems {
                check_pattern_node(e)?;
            }
        }
        other => {
            return Err(anyhow!(
                "unknown pattern kind `{other}` (expected: wildcard, bind, variant, lit, tuple)"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod link_map_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bare_variant_and_tuple_bodies_are_body_expressions() {
        // A 0-argument function's *bare* body can top out at `variant`/`tuple` (`\-> None`,
        // `\-> (1, 2)`). These must auto-detect as body expressions and hash — a regression for the
        // BODY_KINDS lists that omitted them (leaving such bodies undetectable/unindexed).
        let variant = json!({ "kind": "variant", "tag": "None" });
        let tuple = json!({ "kind": "tuple", "elems": [
            { "kind": "lit", "value": { "kind": "int", "value": 1 } },
            { "kind": "lit", "value": { "kind": "int", "value": 2 } }] });
        assert!(matches!(ArtifactKind::detect(&variant).unwrap(), ArtifactKind::BodyExpression));
        assert!(matches!(ArtifactKind::detect(&tuple).unwrap(), ArtifactKind::BodyExpression));
        assert!(hash_artifact(&variant).is_ok());
        assert!(hash_artifact(&tuple).is_ok());
    }

    #[test]
    fn build_link_map_indexes_a_bare_variant_body() {
        // A record whose body is a bare `variant` (a 0-argument `Maybe`-returning function) must be
        // indexed by build_link_map under both the body address and the fn address.
        let body = json!({ "kind": "variant", "tag": "None" });
        let bh = hash_artifact_with_kind(&body, ArtifactKind::BodyExpression).unwrap();
        // A per-content directory name avoids collisions without a clock/RNG (unavailable in tests).
        let dir = std::env::temp_dir().join(format!("nl_linkmap_{}", &bh[5..21]));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut rec = json!({ "schema_version": "0.2.0", "hash": "fn_".to_string() + &"0".repeat(64),
            "name_hints": ["nothing"],
            "signature": { "type": { "kind": "fn", "params": [], "result":
                { "kind": "apply", "ctor": { "kind": "builtin", "name": "Maybe" }, "args": [{ "kind": "var", "name": "a" }] } },
                "refinements": [], "effects": [], "capabilities": [], "terminates": "always" },
            "examples": [{ "args": [], "result": { "kind": "variant", "tag": "None" } }],
            "intent_tags": [], "derived_from": Value::Null, "supersedes": Value::Null, "body_hash": bh });
        let h = hash_artifact_with_kind(&rec, ArtifactKind::FunctionRecord).unwrap();
        rec["hash"] = json!(h);
        std::fs::write(dir.join(format!("{bh}.json")), body.to_string()).unwrap();
        std::fs::write(dir.join(format!("{h}.json")), rec.to_string()).unwrap();
        let map = build_link_map(&dir).unwrap();
        assert!(map.contains_key(&bh), "bare-variant body indexed by its expr address");
        assert!(map.contains_key(&h), "…and aliased under the fn address, so a fn_ref resolves");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_link_map_indexes_a_verified_blob_sidecar() {
        // A `blob-<sha256>.json` sidecar (a by-address example value, `examples[].result_blob`) is
        // indexed under `blob_<sha256>` after its bytes verify against the name's digest.
        let value = json!({ "kind": "int", "value": 10 });
        let bytes = canonicalize(&value).unwrap();
        let sha = sha256_hex(&bytes);
        let dir = std::env::temp_dir().join(format!("nl_blobmap_{}", &sha[..16]));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("blob-{sha}.json")), &bytes).unwrap();
        let map = build_link_map(&dir).unwrap();
        assert_eq!(map.get(&format!("blob_{sha}")), Some(&value), "blob indexed under blob_<sha256>");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_link_map_refuses_a_corrupted_blob_sidecar() {
        // The sha256 in the sidecar's name is the security boundary: content that hashes elsewhere
        // is refused outright, not indexed under a lying name.
        let sha = "ab".repeat(32);
        let dir = std::env::temp_dir().join(format!("nl_blobbad_{}", &sha[..16]));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("blob-{sha}.json")), b"{\"kind\":\"int\",\"value\":10}").unwrap();
        let err = build_link_map(&dir).unwrap_err().to_string();
        assert!(err.contains("refusing the corrupted blob"), "got: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
