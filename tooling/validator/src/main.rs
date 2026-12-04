//! `nl-validator`: reference CLI for validating Novae Linguae artifacts.

use anyhow::{anyhow, bail, Result};
use clap::{Parser, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// CLI-facing artifact-kind selector for `--kind` flags. Mirrors
/// `nl_validator::ArtifactKind`.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum CliKind {
    /// Function record (top-level `fn_<hex>` hash, strips `hash` before hashing).
    FunctionRecord,
    /// Nova Locutio message (top-level `msg_<hex>` hash, strips `hash` and
    /// `signature` before hashing; Ed25519 signature covers the hash).
    Message,
    /// Body expression (top-level `expr_<hex>` hash, nothing stripped).
    Body,
    /// Weights pointer record (top-level `wgt_<hex>` hash, strips `hash` before hashing).
    Weights,
    /// Signed eval attestation (top-level `evl_<hex>` hash, strips `hash` and `signature`;
    /// Ed25519 signature covers the hash).
    EvalAttestation,
    /// Type expression published as a commons artifact (top-level `type_<hex>` hash, strips
    /// `hash`). Never auto-detected — type-node kinds collide with body-expression kinds.
    Type,
    /// Plan published as a commons artifact (top-level `plan_<hex>` hash, strips `hash`;
    /// unsigned — a plan's soundness is recomputable, never testimony).
    Plan,
}

impl From<CliKind> for nl_validator::ArtifactKind {
    fn from(k: CliKind) -> Self {
        match k {
            CliKind::FunctionRecord => Self::FunctionRecord,
            CliKind::Message => Self::Message,
            CliKind::Body => Self::BodyExpression,
            CliKind::Weights => Self::Weights,
            CliKind::EvalAttestation => Self::EvalAttestation,
            CliKind::Type => Self::Type,
            CliKind::Plan => Self::Plan,
        }
    }
}

#[derive(Parser)]
#[command(
    name = "nl-validator",
    version,
    about = "Reference validator/canonicalizer/hasher for Novae Linguae artifacts"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Validate a JSON instance against a JSON Schema (draft 2020-12).
    Validate {
        /// Path to the JSON Schema (e.g. spec/function-record.schema.json)
        schema: PathBuf,
        /// Path to the JSON instance to validate
        record: PathBuf,
    },
    /// JCS-canonicalize a JSON document (RFC 8785). Writes canonical UTF-8 bytes
    /// to stdout with no trailing newline.
    Canonicalize {
        /// Path to the JSON document
        record: PathBuf,
    },
    /// Compute the content-hash of a Novae Linguae artifact. Auto-detects
    /// whether the input is a function record, a Nova Locutio message, or a
    /// body expression — pass `--kind` to override the detection. Strips the
    /// kind-appropriate fields per spec/canonical-serialization.md, JCS-
    /// canonicalizes, and BLAKE3-256 hashes. Prints `<prefix>_<hex>` to
    /// stdout followed by a newline.
    Hash {
        /// Path to the artifact
        record: PathBuf,
        /// Override the artifact-kind auto-detection.
        #[arg(long, value_enum)]
        kind: Option<CliKind>,
    },
    /// Verify an artifact end-to-end. For function records: hash check only.
    /// For Nova Locutio messages: hash check AND Ed25519 signature check.
    /// For body expressions: refused — body expressions don't carry a stored
    /// `hash` field to verify against (use `hash` to compute, compare
    /// externally). Exit code 0 on PASS, 1 on FAIL.
    Verify {
        /// Path to the artifact
        record: PathBuf,
        /// Override the artifact-kind auto-detection.
        #[arg(long, value_enum)]
        kind: Option<CliKind>,
    },
    /// Sign a Nova Locutio message with a deterministic Ed25519 key derived
    /// from the given seed. Sets `from` to the resulting did:nova: DID,
    /// recomputes `hash`, and writes a real Ed25519 signature into the
    /// `signature` field. Writes the signed message to stdout, or back to
    /// the input file when `--in-place` is given.
    Sign {
        /// Path to the message to sign
        record: PathBuf,
        /// Seed string used to derive the signing key deterministically.
        /// Same seed = same key = same signature.
        #[arg(long)]
        seed: String,
        /// Write the signed message back to the input file rather than to
        /// stdout.
        #[arg(long)]
        in_place: bool,
    },
    /// Run well-formedness checks on a Nova Lingua type expression. Catches
    /// what JSON Schema cannot express on its own: type-variable scoping
    /// (vars bound by an enclosing forall), rank-1 polymorphism (no nested
    /// forall), uniqueness of record fields and sum variant tags, and
    /// `apply.ctor` being an actual type constructor.
    CheckType {
        /// Path to the type-expression document
        record: PathBuf,
    },
    /// Print the canonical commons type artifact address for every builtin type (the v0.2
    /// builtin→ref fold, spec/type-expression.schema.json): `<name> <type_…>` per line. The
    /// canonical artifact's content is the builtin node itself, so the address is recomputable
    /// anywhere and a `ref` to it is decidably interchangeable with the builtin spelling.
    CanonicalTypes {
        /// Also write each artifact (`type-builtin-<name>.json`, `hash` field included) into
        /// this directory, ready to publish through a commons node's verify-then-store gate.
        /// (The `builtin` infix keeps `Map`'s file clear of spec/examples' `type-map.json` —
        /// the `map` FUNCTION's type — on case-insensitive filesystems.)
        #[arg(long)]
        emit_dir: Option<PathBuf>,
    },
    /// Run well-formedness checks on a Nova Lingua predicate expression.
    /// Catches what JSON Schema cannot express: arity of known built-in
    /// operators (not/1, and/2, eq/2, foldl/3, …). Unknown ops (content-
    /// address refs, scope variables) are not checked here.
    CheckPredicate {
        /// Path to the predicate-expression document
        record: PathBuf,
    },
    /// Run well-formedness checks on a Nova Lingua value expression. Catches
    /// what JSON Schema cannot express: record field name uniqueness.
    CheckValue {
        /// Path to the value-expression document
        record: PathBuf,
    },
    /// Run well-formedness checks on a Nova Lingua body expression. Catches
    /// what JSON Schema cannot express: lambda parameter name uniqueness, and
    /// literal value well-formedness (`lit.value` must satisfy check-value).
    CheckBody {
        /// Path to the body-expression document
        record: PathBuf,
    },
    /// Evaluate a function record's algebraic `properties[]` against its worked
    /// `examples[]`. Binds `result` and `arg0..argN` from each example and
    /// evaluates each property's predicate three-valued: CONTRADICTED (false on
    /// some example — exit 1), UNVERIFIABLE (needs runtime / re-applying an
    /// unknown function, e.g. map/filter/fold/compose, or a quantifier), or
    /// CONSISTENT (true on ≥1, false on none — not a proof). Exit 0 unless a
    /// property is contradicted.
    CheckProperties {
        /// Path to the function record
        record: PathBuf,
        /// Optional body-expression AST: verify properties by *running* (decides
        /// self / map / filter / fold / compose / apply and forall over the
        /// examples) instead of the static example evaluator.
        #[arg(long)]
        body: Option<PathBuf>,
        /// Additionally run a GENERATIVE pass: sample inputs for each property's quantified
        /// variables, run the body, and report HELD / REFUTED (with a shrunk counterexample) /
        /// UNGENERATABLE. A refuted property fails (exit 1). Deterministic (principle 5); most
        /// useful with --body.
        #[arg(long)]
        generate: bool,
        /// Cases to sample per property when --generate is set.
        #[arg(long, default_value_t = 100)]
        cases: usize,
        /// Directory of records/bodies to resolve `fn_ref`s against, so a COMPOSED body — one that
        /// applies commons functions by content-address — can run under the properties exactly as
        /// `run --records` executes it (a checker record over a vocabulary, say).
        #[arg(long = "records")]
        records: Option<PathBuf>,
        /// With --generate: sample integers ACROSS MAGNITUDES (log-uniform to 2^60, nats non-negative)
        /// instead of enumerating the small bounded domain — the evidence a number-theoretic law
        /// needs (its cases live far above −4..4). Still sampling, never a proof.
        #[arg(long)]
        wide: bool,
    },
    /// Evaluate a Nova Lingua body-expression AST and apply it to zero or more
    /// argument values, printing the resulting value AST. This *executes* the
    /// body (a tree-walking evaluator over the v0.1 body schema: closures,
    /// currying, `case`, `let`, field projection, and a small builtin library
    /// incl. map/filter/fold/compose). See `spec/body-expression.schema.json`.
    Eval {
        /// Path to the body-expression JSON AST.
        body: PathBuf,
        /// Argument value, repeatable, positional order: a value-expression JSON file, inline JSON,
        /// or a surface literal (`10000`, `'[1, 1, 1]'`) — as `orchestrate --arg`.
        #[arg(long = "arg", allow_hyphen_values = true)]
        args: Vec<String>,
        /// Grant an effect the body may perform (e.g. `io.console`, `random`, `fs.read`, `fs.write`,
        /// `net.write@api.example.com` — a grant may be scoped: `@host`, `@host/path/prefix`, or
        /// `fs.read@/dir`, matched segment-aligned at the effect boundary).
        /// Repeatable. An effectful builtin whose effect is not granted is rejected at eval time;
        /// pure bodies need no grants. The performed effects are printed as a trace.
        #[arg(long = "grant")]
        grants: Vec<String>,
        /// Supply a named secret (`NAME=VALUE`) for `{{secret:NAME}}` placeholders in `http` header
        /// values. Substituted only at the effect boundary: the value never enters the trace (the
        /// trace keeps the placeholder) and replay needs no secrets at all. Repeatable.
        #[arg(long = "secret")]
        secrets: Vec<String>,
        /// Supply an OAuth2 client-credentials identity (`NAME=token_url|client_id|client_secret`)
        /// for `{{oauth:NAME}}` placeholders in `http` header values. The access token is fetched
        /// from the token endpoint inside the live effect boundary (cached per evaluation) — like a
        /// secret it never enters a record or the trace, and replay needs no identity. Repeatable.
        #[arg(long = "oauth")]
        oauth: Vec<String>,
        /// Redact an OBSERVED value before it is recorded (`VALUE=PLACEHOLDER`): every occurrence
        /// of VALUE in the trace's details and results, and in the printed result, is replaced by
        /// PLACEHOLDER. The live effect still sees and sends the real value; the recorded
        /// observation never carries it. The outbound mirror of --secret: a secret keeps an
        /// operator value out of the REQUEST record, a redaction keeps a service-assigned value
        /// (an account id, a resource ARN) out of the RESPONSE record. An equal-length placeholder
        /// keeps length-dependent computations consistent; `run` on the record minted from the
        /// redacted trace is the consistency check (replay must reproduce the redacted result).
        /// Repeatable.
        #[arg(long = "redact")]
        redact: Vec<String>,
        /// Replay a recorded effect trace (a trace artifact from --trace-out, or a legacy bare
        /// JSON array): effectful builtins return their recorded results instead of performing
        /// real I/O — deterministic re-execution (P5).
        #[arg(long)]
        replay: Option<PathBuf>,
        /// Write the recorded effect trace here as a first-class trace ARTIFACT ({kind: "trace",
        /// version, ops: [{effect, detail, result}, …]}, spec/trace.schema.json) instead of dumping
        /// events to stderr — feed it back to a later `--replay`, publish it to the commons, or
        /// reference it from an `observed` claim by its trc_… content-address.
        #[arg(long = "trace-out")]
        trace_out: Option<PathBuf>,
        /// Directory of records/bodies to resolve `fn_ref`s against, so a COMPOSED body — one that
        /// applies commons functions by content-address — evaluates (and its trace can be captured)
        /// exactly as `run --records` executes it.
        #[arg(long = "records")]
        records: Option<PathBuf>,
    },
    /// Run a function record's worked `examples[]` through its `body`: bind each
    /// example's args, evaluate the body, and check the result equals the claimed
    /// `result`. Turns the examples into executable tests. Exit 1 if any example
    /// fails (or errors).
    ///
    /// Supply the body with `--body <body.json>`, or with `--records <dir>` to
    /// LINK: resolve the record's `body_hash` from the directory, and resolve any
    /// `fn_ref` arguments to their referenced records' bodies so composites run
    /// end-to-end (e.g. map's example applying `double` by address). Passing BOTH
    /// runs the supplied `--body` while still resolving `fn_ref`s against `--records`
    /// — e.g. grading a hand-written higher-order body whose examples apply a helper.
    Run {
        /// Path to the function record (provides examples).
        record: PathBuf,
        /// Path to the body-expression JSON AST to execute. With --records, the supplied body is run
        /// and fn_refs still resolve against the directory; without it, the body comes from --records.
        #[arg(long)]
        body: Option<PathBuf>,
        /// Directory of records/bodies to link `body_hash` and `fn_ref`s against.
        #[arg(long)]
        records: Option<PathBuf>,
        /// Supply a named secret (`NAME=VALUE`) for `{{secret:NAME}}` placeholders in `http`
        /// header values, so an authenticated record's examples can run. (Effect GRANTS need no
        /// flag here: `run` grants exactly the record's declared `signature.effects` — its
        /// examples are its own tests, and an under-declaring record fails them.) Repeatable.
        #[arg(long = "secret")]
        secrets: Vec<String>,
        /// Supply an OAuth2 client-credentials identity (`NAME=token_url|client_id|client_secret`)
        /// for `{{oauth:NAME}}` placeholders — needed only for LIVE example runs; a trace-carrying
        /// example replays with no identity at all. Repeatable.
        #[arg(long = "oauth")]
        oauth: Vec<String>,
    },
    /// Statically infer a function record's effects from its `body` and check them against the
    /// declared `signature.effects` — the verification counterpart to runtime enforcement (no
    /// execution). Prints SOUND / UNVERIFIABLE (an opaque higher-order/`fn_ref` call could do more) /
    /// UNDER-DECLARED (exit 1 — the body performs an effect the record doesn't declare).
    CheckEffects {
        /// Path to the function record (provides signature.effects).
        record: PathBuf,
        /// Path to the body-expression JSON AST.
        #[arg(long)]
        body: PathBuf,
        /// Directory of records to resolve `fn_ref` callees against, folding in their declared
        /// effects (so a composed body verifies as SOUND rather than reading UNVERIFIABLE).
        #[arg(long)]
        records: Option<PathBuf>,
    },
    /// Type-check a function record's body against its declared `signature.type`
    /// (Hindley-Milner inference; spec/type-expression.schema.json). The second
    /// pillar of "verified by default": confirms the body actually has its
    /// declared type. Exit 1 if ILL-TYPED. The body AST is supplied with `--body`.
    Typecheck {
        /// Path to the function record (provides signature.type).
        record: PathBuf,
        /// Path to the body-expression JSON AST to check.
        #[arg(long)]
        body: PathBuf,
    },
    /// Verify a body satisfies the **refinement implied by its declared type** — currently the `nat`
    /// refinement. A `nat` is a non-negative `int`, which the typechecker erases to `int` and does not
    /// check, so a body declared `… -> nat` that can go negative type-checks clean today. This proves
    /// `∀ params. (∧ nat params ≥ 0) ⟹ body ≥ 0` via the SMT/induction backend. Prints SOUND / VIOLATED
    /// (exit 1 — a counterexample input on which the body goes negative) / UNVERIFIABLE / NOT-APPLICABLE
    /// (the result type is not `nat`). The body AST is supplied with `--body`.
    CheckRefinement {
        /// Path to the function record (provides signature.type).
        record: PathBuf,
        /// Path to the body-expression JSON AST.
        #[arg(long)]
        body: PathBuf,
        /// SMT solver binary to invoke.
        #[arg(long, default_value = "z3")]
        solver: String,
        /// Directory of records/bodies: callees applied by `fn_ref` contribute their CERTIFIED contracts
        /// (proved postconditions, re-derived here) as axioms.
        #[arg(long)]
        records: Option<PathBuf>,
    },
    /// Check a PLAN — a sequence of concrete applications — against the records' declared
    /// **world-state refinements** (`requires`/`ensures` over abstract resources,
    /// spec/world-state.md), BEFORE any effect is performed: each step's requires must be
    /// established by a prior step's ensures or the plan's stated assumptions. Prints the
    /// symbolic execution and PLAN-SOUND (exit 0) / UNVERIFIABLE (a requirement nothing
    /// establishes — state the assumption or reorder; exit 1) / REJECTED (a requirement the
    /// symbolic state contradicts — e.g. use-after-delete; exit 1). Verifies the plan against
    /// the DECLARATIONS — a declaration is the record author's testimony, priced like any other.
    CheckPlan {
        /// Path to the plan JSON ({ "assume": […], "steps": […] }, bare or as a `kind: "plan"`
        /// artifact) — or, with `--node`, a `plan_…` content-address: the plan itself is fetched
        /// from the node and hash-verified locally (plans are commons artifacts,
        /// spec/world-state.md).
        #[arg(long)]
        plan: String,
        /// Directory of records + bodies (the local commons view). Exactly one of `--records`/`--node`.
        #[arg(long)]
        records: Option<PathBuf>,
        /// A LIVE commons node URL: each step's record and body fetched by content-address,
        /// hash-verified locally (the store stays untrusted).
        #[arg(long)]
        node: Option<String>,
        /// Bind an observation PROBE for a resource class (`class=fn_…`, repeatable): a read-only
        /// commons record whose parameters are the class's key parts in order. Each of the plan's
        /// ASSUMPTIONS about that class is then spot-verified by one live call — 2xx = exists,
        /// 404 = absent, anything else inconclusive. A refuted assumption fails the check: the
        /// plan rests on false testimony and must not run. Unprobed assumptions stay testimony,
        /// stated as such.
        #[arg(long)]
        probe: Vec<String>,
        /// Declare a probed class's READINESS (`class=path.to.field=VALUE`, repeatable): the
        /// class's probe then returns the `http` builtin's `{status, body}` record, and a 2xx
        /// whose JSON body carries VALUE at the path is observed `ready` (anything else 2xx is
        /// `exists`). Without a declaration a `ready` assumption cannot be confirmed.
        #[arg(long = "ready-when")]
        ready_when: Vec<String>,
        /// Grant an effect for probe execution (e.g. `net.read@127.0.0.1`). Probes are
        /// observations — read-only by rule; grant only read effects.
        #[arg(long = "grant")]
        grants: Vec<String>,
        /// Supply a named secret (`NAME=VALUE`) for `{{secret:NAME}}` placeholders in a probe's
        /// header values — effect-boundary configuration, never in any artifact.
        #[arg(long = "secret")]
        secrets: Vec<String>,
    },
    /// Verify a record's declared `signature.terminates: always` by **structural** analysis (no solver):
    /// a non-recursive first-order body, or one whose every `self`-call descends `tail^k` of a fixed
    /// parameter, provably halts. Prints SOUND (declared `always`, verified), VERIFIED (provably always
    /// but declared weaker — could be strengthened), or UNVERIFIABLE (declared `always`, not provable
    /// here — a higher-order/opaque callee or a non-structural recursion). Sound and conservative: never a
    /// false `always`. The body AST is supplied with `--body`.
    CheckTermination {
        /// Path to the function record (provides signature.terminates).
        record: PathBuf,
        /// Path to the body-expression JSON AST.
        #[arg(long)]
        body: PathBuf,
        /// Directory of records/bodies: a `fn_ref` callee whose OWN body provably terminates (re-derived
        /// here, never read from its declaration) folds in as a terminating step instead of an opaque call.
        #[arg(long)]
        records: Option<PathBuf>,
    },
    /// Run the STAGED rung alone on a saved instances-only certificate (an `.smt2` file a `prove --smt-out`
    /// or the `NL_EUCLID_DEBUG_DIR` notes wrote): the disjunct eliminations, then the final queries. Prints
    /// the verdict and writes `<file>.staged-final.smt2` / `<file>.staged-steps.smt2` beside it when it
    /// closes. A development aid for the rung — the ladder in `prove` reaches it on its own.
    #[command(hide = true)]
    StageCertificate {
        /// Path to the certificate script.
        certificate: PathBuf,
        /// SMT solver binary.
        #[arg(long, default_value = "z3")]
        solver: String,
    },
    /// Verify a record's declared `signature.complexity` (an `O(…)` upper bound) by **structural** cost
    /// analysis (no solver): it infers a sound upper-bound class from the body — non-recursive first-order
    /// bodies are `O(1)`/`O(n)`, and a structural recursion is solved as a recurrence `T(n) = a·T(n−k) + w`
    /// (one self-call with `O(1)`/`O(n)` per-step work → `O(n)`/`O(n²)`, two+ constant-descent calls →
    /// exponential, a halving descent → `O(log n)`/`O(n log n)`) — then compares it to the declared class.
    /// Prints SOUND (the body is within its declared bound), VERIFIED (provably tighter — the declared bound
    /// could be strengthened), UNVERIFIABLE (declared, but the sound structural bound is worse or the body is
    /// opaque/higher-order), N/A (no complexity declared — the inferred bound is reported), or UNKNOWN.
    /// Sound and conservative: a bound can be verified but never refuted. The body AST is supplied with
    /// `--body`.
    CheckComplexity {
        /// Path to the function record (provides signature.complexity).
        record: PathBuf,
        /// Path to the body-expression JSON AST.
        #[arg(long)]
        body: PathBuf,
        /// Directory of records/bodies: a `fn_ref` callee's own inferred class (re-derived here) is the
        /// cost of applying it, when its arguments are size-bounded by the input.
        #[arg(long)]
        records: Option<PathBuf>,
    },
    /// **Certify** a function record end to end: run every "verified by default" check against the body in
    /// one pass — `typecheck` (type), `check-effects` (effects ⊆ declared), `check-refinement` (the type
    /// `nat` + declared `pre`/`post`), `check-termination` (a declared `terminates: always`), and
    /// `check-complexity` (a declared `complexity` / structured `cost`) — and emit a single verification
    /// verdict. Prints a per-check table; `--json` emits a machine-readable certificate. A record is
    /// **CERTIFIED** unless a check actively *fails* its declaration (ILL-TYPED, an UNDER-DECLARED effect, or
    /// a VIOLATED refinement); conservative UNVERIFIABLE verdicts (a bound/termination the structural
    /// analysis can't confirm) are noted but don't revoke certification. Exit 1 if not certified.
    Certify {
        /// Path to the function record.
        record: PathBuf,
        /// Path to the body-expression JSON AST.
        #[arg(long)]
        body: PathBuf,
        /// Directory of records to resolve `fn_ref` callees against (folds in their declared effects).
        #[arg(long)]
        records: Option<PathBuf>,
        /// SMT solver binary for the refinement check.
        #[arg(long, default_value = "z3")]
        solver: String,
        /// Emit the verification certificate as JSON instead of the human table.
        #[arg(long)]
        json: bool,
        /// Sign the certificate with the deterministic Ed25519 key derived from this seed, producing a
        /// content-addressed, signed **certification** record (a first-class commons artifact). Implies
        /// JSON output. Verify it later with `nl-validator verify`.
        #[arg(long)]
        sign: Option<String>,
        /// Optional ISO-8601 timestamp to stamp into a signed certification (omitted → no timestamp, so the
        /// certificate stays byte-reproducible).
        #[arg(long)]
        timestamp: Option<String>,
    },
    /// Produce a signed **eval attestation** (`evl_…`) about a weights record (spec/weights.md rung 3)
    /// — the weights analogue of `certify --sign`: a certifier's statement of MEASURED capability.
    /// Verifies the weights record's `wgt_` hash first (attest only what you can address), then builds
    /// `{subject, eval, results}` from the supplied descriptor + results JSON and signs it with the
    /// deterministic Ed25519 key derived from the seed. The attestation graph ingests the result as an
    /// `attests-eval` edge; `certified --subject wgt_…` answers whether a trusted certifier attested it.
    AttestWeights {
        /// Path to the weights record (`wgt_…`) being attested.
        record: PathBuf,
        /// Path to the eval descriptor JSON: `{harness, settings?, task_set{sha256?, tasks?, …}}` —
        /// what was measured, precisely enough for an independent re-run.
        #[arg(long)]
        eval: PathBuf,
        /// Path to the measured results JSON (the scores the named harness emitted).
        #[arg(long)]
        results: PathBuf,
        /// Seed for the attesting identity's deterministic Ed25519 key.
        #[arg(long)]
        sign: String,
        /// Optional ISO-8601 timestamp (omitted → no timestamp, so the attestation stays
        /// byte-reproducible).
        #[arg(long)]
        timestamp: Option<String>,
    },
    /// Prove a record's `forall` `properties[]` over the UNBOUNDED domain with an SMT solver — the rung
    /// above bounded `check-properties`. Each property + the function body is translated to SMT-LIB 2
    /// (the Int/Bool fragment); the solver checks the negation of the law. Reports PROVED (unsat — holds
    /// for all inputs), REFUTED (sat — with a counterexample, exit 1), UNKNOWN, UNSUPPORTED (out of the
    /// fragment, e.g. lists/higher-order), or NO-SOLVER. The emitted SMT-LIB is a re-checkable proof
    /// certificate; `--smt-out <dir>` writes one per property.
    Prove {
        /// Path to the function record (provides `properties[]`).
        record: PathBuf,
        /// Body-expression AST of the function under test (required if a property references `self`).
        #[arg(long)]
        body: Option<PathBuf>,
        /// Directory to write each property's SMT-LIB certificate into (created if absent).
        #[arg(long = "smt-out")]
        smt_out: Option<PathBuf>,
        /// Directory of records/bodies: a `fn_ref` callee the body applies becomes an uninterpreted
        /// function under its CERTIFIED contract (its proved postconditions, re-derived here;
        /// `NL_DERIVED_CACHE=1` keeps each derivation on disk between runs, keyed by content address +
        /// validator version — spec/evaluation.md) — modular
        /// verification through content addresses.
        #[arg(long)]
        records: Option<PathBuf>,
        /// SMT solver binary to invoke (must accept SMT-LIB 2 on stdin via `-in`).
        #[arg(long, default_value = "z3")]
        solver: String,
    },
    /// Prove two functions **semantically equivalent** — `∀x. f(x) = g(x)` over the unbounded domain
    /// (the rung above hash equality: behaviorally-identical functions with different content-addresses).
    /// Reuses the property prover: inlines a non-recursive side, or — when both sides recurse — inducts
    /// over the leading list parameter (arity ≤ 2, one spectator threaded through, drawing on the
    /// list-algebra lemma catalog when a step needs it). EQUIVALENT / DISTINCT (with a counterexample,
    /// exit 1) / UNKNOWN / UNSUPPORTED. Any arity ≥ 1 with one side non-recursive, or both-recursive arity ≤ 2.
    Equiv {
        /// Body-expression AST of the first function (a `lambda`).
        #[arg(long = "body-f")]
        body_f: PathBuf,
        /// Body-expression AST of the second function (a `lambda`).
        #[arg(long = "body-g")]
        body_g: PathBuf,
        /// SMT solver binary to invoke.
        #[arg(long, default_value = "z3")]
        solver: String,
    },
    /// Derive a sequential pipeline's **composite metadata** from its stages' signatures (the
    /// "composition opacity" problem): type composability stage-to-stage, the *union* of effects and
    /// capabilities, `always` termination only if every stage is, and the composite complexity —
    /// **precise** (sound under expansion) when every stage carries `cost` metadata, else a coarse max
    /// bound (the `cost-basis` line says which). Each stage is a unary function applied to the previous
    /// stage's result. Exit 1 if not composable.
    Compose {
        /// Function-record files, in pipeline order (`f1 f2 …`; each applied to the previous result).
        #[arg(required = true)]
        records: Vec<PathBuf>,
    },
    /// Goal-directed **assembly** from the commons (spec/agent-loop.md — "assemble, don't write"):
    /// given a GOAL of input→output examples, SEARCH the commons for a pipeline of functions whose
    /// composition reproduces every example (breadth-first, so the shortest pipeline wins; pruned by
    /// `compose`'s type-composability), then VERIFY it — it must `compose`, its synthesized composite
    /// body must run every example through the resolved stages, and with `--require-certified` every
    /// stage must certify. Emits the discovered pipeline and a derived composite record whose body
    /// chains the stages by content-address. With `--node`, a REUSE pre-pass runs first: the goal's
    /// argument/output sorts go to the node as a `type_pattern`, and a statically pure + terminating
    /// candidate that reproduces every example — typically a previously published assembly — is
    /// returned as REUSED (its existing address is the deliverable; nothing new is minted).
    /// Exit 1 if no pipeline within `--max-stages` fits.
    Assemble {
        /// Directory of records + bodies (the local commons view). Exactly one of `--records`/`--node`.
        #[arg(long)]
        records: Option<PathBuf>,
        /// A LIVE commons node URL (e.g. https://nl.1105software.com): the candidate functions are
        /// discovered via the node's `POST /v0/query` and fetched by content-address (every record
        /// and body **re-hashed locally** — the store stays untrusted), then the same search runs.
        #[arg(long)]
        node: Option<String>,
        /// With `--node`: scope the candidate set to functions carrying this intent tag (repeatable,
        /// matched as `any`). Omit to search over ALL of the node's functions.
        #[arg(long)]
        intent: Vec<String>,
        /// With `--node`: cap the candidate set fetched from the node.
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Goal file: `{"examples":[{"input":<value-AST | [primary,aux…]>,"output":<value-AST>}, …]}`.
        #[arg(long, required = true)]
        goal: PathBuf,
        /// Maximum pipeline length to search.
        #[arg(long, default_value_t = 3)]
        max_stages: usize,
        /// Certify every stage before assembling ("assemble only from verified parts"); abort if any
        /// stage isn't certified.
        #[arg(long)]
        require_certified: bool,
        /// SMT solver for the certify step.
        #[arg(long, default_value = "z3")]
        solver: String,
        /// Write the derived composite record here (its `body_hash` addresses the composite body,
        /// written alongside as `<expr_…>.json` so the pipeline runs via `run --records`).
        #[arg(long)]
        emit: Option<PathBuf>,
        /// With `--node`: publish the assembled composite (its record AND self-contained inlined
        /// body) back to the node through the verify-then-store gate — closing the loop, so the
        /// whole becomes a first-class commons artifact others can discover and assemble from.
        #[arg(long)]
        publish: bool,
    },
    /// **Cluster** a directory of function records into behavioral-equivalence classes (the rung above
    /// hash equality), proving `∀x. f(x) = g(x)` pairwise within each signature-shape bucket. Prints each
    /// class of ≥ 2 members with its canonical representative (smallest content-address). Follows
    /// `equiv`: any arity ≥ 1 with one side non-recursive, plus both-recursive pairs of arity ≤ 2.
    Cluster {
        /// Directory of records (and their bodies) — the commons view to cluster.
        #[arg(long)]
        records: PathBuf,
        /// SMT solver binary to invoke.
        #[arg(long, default_value = "z3")]
        solver: String,
    },
    /// Rewrite a body-expression AST to its **canonical normal form** via meaning-preserving rewrites
    /// (α-renaming of bound variables, AC ordering of commutative operators, constant folding, identity
    /// elimination). Two functions with equal normal form are equivalent — decided with no solver. Prints
    /// the normal form (its `expr_` content-address with `--hash`). A canonical artifact per equivalence
    /// class, the rung above picking a representative.
    Normalize {
        /// Body-expression AST (a `lambda` or a bare expression).
        #[arg(long)]
        body: PathBuf,
        /// Print the normal form's `expr_` content-address instead of the JSON.
        #[arg(long)]
        hash: bool,
    },
    /// Nova Locutio agent loop: consume a signed message and emit a signed reply (spec/agent-loop.md).
    /// Handles `request`/`apply` (run the target on the value-expression args → an `assert` whose
    /// `predicate` claim is `eq(target(args…), result)`, self-verifiable by re-running),
    /// `request`/`validate` (typecheck + run the target → `assert` it `verified`, else `reject`),
    /// `request`/`store` (verify the payload's content-address → `ack`/`reject`), `query` (search the
    /// records → `ack` with the matches), `propose` (test-run, then `commit` or `reject`), a received
    /// `commit` (fulfil it → `assert`), and `delegate`/`retract` (`ack`). `apply`/`propose` are
    /// capability-gated: a target declaring required `signature.capabilities` is fulfilled only if the
    /// request presents them, else `reject` `not_authorized`. Threaded by `in_reply_to`, addressed
    /// back to the sender. Prints the signed reply JSON.
    Respond {
        /// Path to the message to answer (a `request`/`query`/`propose`/`commit`/`delegate`/`retract`).
        request: PathBuf,
        /// Directory of records/bodies to resolve the target body and `fn_ref` args against.
        #[arg(long)]
        records: PathBuf,
        /// Seed string used to derive the responder's Ed25519 signing identity.
        #[arg(long)]
        seed: String,
        /// Optional ISO 8601 timestamp for the assert (default: null, keeping the reply
        /// deterministic for a given seed).
        #[arg(long)]
        timestamp: Option<String>,
        /// Grant an effect this responder will perform on a remote sender's behalf (e.g. `net.read`).
        /// Repeatable. Default NONE — the responder fulfils only pure targets; an effectful target is
        /// refused with a signed `reject` (`effect not granted: …`). Grants are measured against the
        /// target's *verified* effect declaration and enforced by the runtime sandbox at perform time.
        /// Granting `net.read` means this machine fetches URLs chosen by remote input — front with
        /// egress controls if that matters (spec/agent-loop.md §Scope). A net grant may be scoped
        /// (`net.write@api.example.com` — any path on the host; `net.write@api.example.com/v0` —
        /// only under that path; `fs.read@/data` — only under that directory), enforced
        /// segment-aligned at the effect boundary.
        #[arg(long)]
        grant: Vec<String>,
        /// Grant an effect ONLY when the message's target function is certified by a certifier
        /// trusted under `--certifier-policy` (a per-function trust-gated grant —
        /// spec/agent-loop.md §Scope). Same grammar as --grant, including scoping. An uncertified
        /// target sees only the unconditional --grant set. Repeatable.
        #[arg(long = "grant-certified", requires = "certifier_policy")]
        grant_certified: Vec<String>,
        /// Local trust policy (JSON — the `certified` command's format) whose trusted certifiers
        /// back --grant-certified.
        #[arg(long = "certifier-policy")]
        certifier_policy: Option<PathBuf>,
        /// Signed attestation/certification messages backing the --grant-certified trust gate
        /// (repeatable).
        #[arg(long = "attestation")]
        attestations: Vec<PathBuf>,
        /// Supply a named secret (`NAME=VALUE`) for `{{secret:NAME}}` placeholders in `http` header
        /// values — effect-boundary configuration, never a language value, never in the trace.
        #[arg(long = "secret")]
        secret: Vec<String>,
        /// Supply an OAuth2 client-credentials identity (`NAME=token_url|client_id|client_secret`)
        /// for `{{oauth:NAME}}` placeholders — the same effect-boundary doctrine as --secret; the
        /// fetched token never enters a record or the trace. Repeatable.
        #[arg(long = "oauth")]
        oauth: Vec<String>,
        /// Where to write the recorded trace artifact when the reply carries an `observed` claim
        /// (an effectful fulfilment). The claim references the trace by `trc_…` content-address;
        /// the artifact itself must accompany the assert or no receiver can replay-verify it.
        #[arg(long = "trace-out")]
        trace_out: Option<PathBuf>,
    },
    /// Autonomous orchestration (spec/agent-loop.md): drive a full `query → propose → commit →
    /// assert → verify` conversation. The orchestrator discovers a commons function by `--intent`,
    /// proposes applying it to the `--arg`s, the responder commits + fulfils, and the orchestrator
    /// verifies the result. Several `--intent`s make a PIPELINE: each starts a stage, the `--arg`s
    /// after it are that stage's, and `_` (or `_1`, `_2`, … for a tuple's components) stands for the
    /// previous stage's result — one run carries the chain. Prints the signed transcript; exit 1 if
    /// it isn't CONFIRMED.
    Orchestrate {
        /// Directory of records/bodies (the commons view). Exactly one of `--records`/`--node`.
        #[arg(long, conflicts_with = "node", required_unless_present = "node")]
        records: Option<PathBuf>,
        /// A LIVE commons node URL (e.g. https://nl.1105software.com): discovery goes through the
        /// node's `POST /v0/query`, and every record/body is fetched by content-address and
        /// **hash-verified locally** — the store stays untrusted (principle 7). Same loop,
        /// network-fed.
        #[arg(long)]
        node: Option<String>,
        /// With `--node`: publish the final signed `assert` (the result claim) back to the node
        /// through its verify-then-store gate, closing the loop.
        #[arg(long, requires = "node")]
        publish: bool,
        /// Intent tag for a pipeline stage (repeatable). Each `--intent` discovers a function by that
        /// intent and starts a STAGE: the `--arg`s that follow it are that stage's arguments; a later
        /// stage with no `--arg` receives the previous stage's result alone. With `--verify`, every
        /// stage is certified, applied and re-verified, and each result is carried into the next
        /// stage by the run itself.
        #[arg(long = "intent")]
        intents: Vec<String>,
        /// Argument value, repeatable, positional order: a value-expression JSON FILE, inline JSON
        /// (`'{"kind":"int","value":10000}'`), or a surface literal (`10000`, `'[1, 1, 1]'`,
        /// `'"text"'` — spec/surface-syntax.md §3). An existing file wins. In a later stage of a
        /// pipeline, `_` is the previous stage's whole result and `_1`, `_2`, … its tuple components
        /// (`--intent math/rational/rat-add --arg 1 --arg 8 --arg 1 --arg 16 --intent
        /// math/rational/rat-mul --arg _1 --arg _2 --arg 1000 --arg 1`).
        #[arg(long = "arg", allow_hyphen_values = true)]
        args: Vec<String>,
        /// Seed for the orchestrator's signing identity (signs query + propose). Optional for a plain
        /// apply (a fixed, documented default identity — the transcript stays deterministic);
        /// REQUIRED with `--publish`, whose claim goes into the commons under that identity.
        #[arg(long)]
        seed: Option<String>,
        /// Seed for the responder's identity (signs the replies).
        #[arg(long, default_value = "novae-linguae-example-responder")]
        responder_seed: String,
        /// Optional ISO 8601 timestamp for the messages (default: null, deterministic per seed).
        #[arg(long)]
        timestamp: Option<String>,
        /// Run the *verified* loop: after discovering the function, certify it, prove its declared
        /// laws and (with `--policy`) trust-gate it before applying. With several `--intent`s every
        /// stage is verified and the chain is this run's (`result:` is the last stage's; the proved
        /// block lists every stage's facts).
        #[arg(long)]
        verify: bool,
        /// Local trust policy (JSON) for the `--verify` trust gate; an untrusted function aborts the run.
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Signed attestation messages backing the trust gate (repeatable).
        #[arg(long = "attestation")]
        attestations: Vec<PathBuf>,
        /// SMT solver for the `--verify` proof step.
        #[arg(long, default_value = "z3")]
        solver: String,
        /// In the `--verify` loop, **certify** the discovered function (every verified-by-default check)
        /// before applying it, and ABORT if it isn't certified — "assemble only from verified parts".
        #[arg(long)]
        require_certified: bool,
        /// With `--verify`: fail the run (NOT-PROVEN) unless EVERY declared law proves. By default
        /// laws are reported — `CONFIRMED` names the proved ones and any "not proved here" — and
        /// the run is decided by certification, the contract and the re-run result.
        #[arg(long, requires = "verify")]
        require_laws: bool,
        /// With `--verify`: the EXPECTED result value (a file, inline JSON or a surface literal, as
        /// `--arg`) — goal-aware
        /// discovery ranking. Candidates whose declared result type cannot produce it are dropped
        /// (the argument-only filter can't split same-argument fits that return different sorts),
        /// and statically pure+terminating candidates are dry-run on the arguments: an exact match
        /// ranks first, a mismatch last. The per-candidate scores land in the `rank` step.
        #[arg(long, requires = "verify")]
        expect: Option<String>,
        /// Grant an effect the responder half of this loop will perform (e.g. `net.read`). Repeatable.
        /// Default NONE (pure-only). The orchestrator's own verify step re-runs under the same grants.
        /// Granting `net.read` means this machine fetches URLs chosen by the discovered function's
        /// arguments — see spec/agent-loop.md §Scope. A net grant may be scoped
        /// (`net.write@api.example.com` — any path on the host; `net.write@api.example.com/v0/things`
        /// — only under that path; `fs.read@/data` — only under that directory), enforced
        /// segment-aligned at the effect boundary.
        #[arg(long)]
        grant: Vec<String>,
        /// Grant an effect ONLY to a target function certified by a certifier trusted under
        /// `--policy` (a per-function trust-gated grant — spec/agent-loop.md §Scope). Same grammar
        /// as --grant, including host/path scoping. Decided per candidate against the attestation
        /// graph and recorded as a `grants` transcript step; an uncertified candidate sees only the
        /// unconditional --grant set (and draws a signed `reject` if it needs more). Repeatable.
        #[arg(long = "grant-certified", requires = "verify", requires = "policy")]
        grant_certified: Vec<String>,
        /// Supply a named secret (`NAME=VALUE`) for `{{secret:NAME}}` placeholders in `http` header
        /// values — effect-boundary configuration, never a language value, never in the trace.
        #[arg(long = "secret")]
        secret: Vec<String>,
        /// Supply an OAuth2 client-credentials identity (`NAME=token_url|client_id|client_secret`)
        /// for `{{oauth:NAME}}` placeholders — same doctrine as --secret. Repeatable.
        #[arg(long = "oauth")]
        oauth: Vec<String>,
        /// With `--verify`: print every step's full detail (candidate scores, merged pairs, every
        /// certify check) instead of one short line per step, functions named by their name hint.
        #[arg(long, requires = "verify")]
        verbose: bool,
    },
    /// Verify a Nova Locutio `assert` by RE-RUNNING its `predicate` claim against the commons:
    /// resolve the claim's content-addressed function(s) from `--records` and evaluate it. The
    /// receiver half of the agent loop — trust nothing, re-execute (principle 3). Exit 0 if the
    /// claim re-runs true (CONFIRMED), 1 if false (REFUTED) or undecidable.
    VerifyClaim {
        /// The `assert` message whose claim to re-run: a path to a JSON file, or (with `--node`) a
        /// bare `msg_…` content-address fetched from the node — the true third-party receiver, who
        /// knows only an address and a node URL.
        assert: String,
        /// Directory of records/bodies to resolve the claim's functions against.
        #[arg(long, conflicts_with = "node", required_unless_present = "node")]
        records: Option<PathBuf>,
        /// A live commons node URL: the assert (when given as an address) and every function/body
        /// the claim references are fetched by content-address and hash-verified locally.
        #[arg(long)]
        node: Option<String>,
        /// Grant an effect the re-run may perform (repeatable; default NONE). An effectful claim
        /// without matching grants is undecidable — it is the signer's testimony, not something this
        /// verifier can CONFIRM by re-execution (spec/agent-loop.md §Scope).
        #[arg(long)]
        grant: Vec<String>,
        /// Supply a named secret (`NAME=VALUE`) for `{{secret:NAME}}` placeholders in `http` header
        /// values, so a granted re-run can authenticate with the verifier's OWN credentials.
        #[arg(long = "secret")]
        secret: Vec<String>,
        /// Supply an OAuth2 client-credentials identity (`NAME=token_url|client_id|client_secret`)
        /// so a granted LIVE re-run can authenticate as the verifier's OWN identity. An `observed`
        /// claim replays from its trace and needs none. Repeatable.
        #[arg(long = "oauth")]
        oauth: Vec<String>,
    },
    /// Prove two commons functions extensionally equivalent and sign the claim: equal canonical
    /// normal forms (solver-free), else the SMT/structural-induction equivalence prover. Refuses to
    /// sign anything the prover didn't close — the signed `assert` (claim kind `equivalent`,
    /// spec/claim-expression.schema.json) is OBJECTIVE: any receiver re-proves it with
    /// `verify-claim`, and the attestation graph ingests it as a symmetric `equivalent-to` edge
    /// pair that discovery uses to collapse equivalence classes.
    AssertEquivalent {
        /// Content-address (`fn_…`) of one function.
        #[arg(long)]
        f: String,
        /// Content-address (`fn_…`) of the other function.
        #[arg(long)]
        g: String,
        /// Directory of records/bodies to resolve the two functions against.
        #[arg(long, conflicts_with = "node", required_unless_present = "node")]
        records: Option<PathBuf>,
        /// A live commons node URL: both records/bodies fetched by content-address, hash-verified.
        #[arg(long)]
        node: Option<String>,
        /// Signing seed for the asserting identity.
        #[arg(long, default_value = "equivalence-asserter")]
        seed: String,
        /// SMT solver for the non-normal-form path.
        #[arg(long, default_value = "z3")]
        solver: String,
        /// Timestamp (RFC 3339 UTC) stamped into the assert.
        #[arg(long)]
        timestamp: Option<String>,
        /// Path to a domain qualifier ({"vars": ["n"], "expr": <ge/gt predicate AST>}): the claim
        /// becomes `∀x. domain(x) ⇒ f(x) = g(x)` — equality ON the stated domain only, proved by
        /// the Int-domain induction. The sound form for guarded numeric recursions whose
        /// full-domain claim would be false (behavior below the guard differs/diverges).
        #[arg(long)]
        domain: Option<PathBuf>,
        /// Write the signed assert to this file (else stdout).
        #[arg(long)]
        out: Option<PathBuf>,
        /// With `--node`: publish the signed assert back through the verify-then-store gate.
        #[arg(long, requires = "node")]
        publish: bool,
    },
    /// Verify a delegation chain (spec/trust-model.md): can `--grantee` wield `--capability` by a chain
    /// of signed `delegate` tokens back to a recognized `--root`? Checks every token's signature,
    /// attenuation (no link widens the grant), expiry (against `--at`), and that the chain reaches a
    /// recognized root. Prints the verified chain + any accumulated conditions. Exit 0 if AUTHORIZED,
    /// 1 if not.
    VerifyDelegation {
        /// The capability the action requires (e.g. `cap:apply/double`).
        #[arg(long)]
        capability: String,
        /// The DID that must end up authorized (the presenter).
        #[arg(long)]
        grantee: String,
        /// A recognized root DID (repeatable): an authority the receiver trusts per local policy.
        #[arg(long = "root")]
        roots: Vec<String>,
        /// Directory of `delegate` message JSON files forming the available token pool. Repeatable.
        #[arg(long = "delegations")]
        delegations: Vec<PathBuf>,
        /// Optional verification instant (RFC 3339 UTC, e.g. `2026-06-08T00:00:00Z`); tokens whose
        /// `expires_at` precedes it are skipped. Omit to ignore expiry.
        #[arg(long)]
        at: Option<String>,
    },
    /// Evaluate trust under a local policy (spec/trust-model.md): is `--subject` trusted, given the
    /// attestation graph built from `--attestations` (signed `assert`/attestation + `retract`
    /// messages)? The reference policy engine spreads trust from the policy's `trusted_roots`, requires
    /// `min_distinct_paths` distinct trusted attesters for the subject (diversity / Sybil mitigation),
    /// honors `distrusts` and retractions, and prunes expired attestations. Exit 0 if TRUSTED.
    EvaluateTrust {
        /// Path to the local policy JSON (`trusted_roots`, `max_depth`, `min_distinct_paths`, …).
        #[arg(long)]
        policy: PathBuf,
        /// Directory/file of attestation + retract messages forming the graph. Repeatable.
        #[arg(long = "attestations")]
        attestations: Vec<PathBuf>,
        /// The agent DID (or artifact address) whose trust to evaluate.
        #[arg(long)]
        subject: String,
        /// Optional domain to scope the query to (matches `trusts-claims-about` attestations).
        #[arg(long)]
        domain: Option<String>,
        /// Optional verification instant (RFC 3339 UTC) for pruning expired attestations.
        #[arg(long)]
        at: Option<String>,
    },
    /// Check whether a **function** (its `fn_…` content-address) is **certified by a certifier the policy
    /// trusts**. Ingests signed certification records (`certify --sign`) — which contribute `certifies`
    /// edges — together with vouch attestations from `--attestations`, builds the trust graph, and reports
    /// whether any of the function's certifiers is itself trusted under `--policy` (a certificate is only as
    /// good as its certifier). The trust-delegation counterpart to running `certify` locally. Exit 0 if
    /// CERTIFIED.
    Certified {
        /// Path to the local policy JSON (`trusted_roots`, …).
        #[arg(long)]
        policy: PathBuf,
        /// Directory/file of certification records + vouch/retract attestations. Repeatable.
        #[arg(long = "attestations")]
        attestations: Vec<PathBuf>,
        /// The function's `fn_…` content-address to check certification for.
        #[arg(long)]
        subject: String,
        /// Optional domain to scope the certifier-trust query to.
        #[arg(long)]
        domain: Option<String>,
        /// Optional verification instant (RFC 3339 UTC).
        #[arg(long)]
        at: Option<String>,
    },
    /// Authorize a capability under a local policy: verify a signed delegation chain back to one of the
    /// policy's `trusted_roots`, then enforce that every condition the chain carries is one the policy
    /// declares it can satisfy (`satisfied_conditions`). Exit 0 if AUTHORIZED. The policy-aware
    /// counterpart to `verify-delegation`.
    Authorize {
        /// Path to the local policy JSON (`trusted_roots`, `satisfied_conditions`, …).
        #[arg(long)]
        policy: PathBuf,
        /// The capability the action requires (e.g. `cap:apply/double`).
        #[arg(long)]
        capability: String,
        /// The DID that must end up authorized (the presenter).
        #[arg(long)]
        grantee: String,
        /// Directory/file of `delegate` tokens forming the available pool. Repeatable.
        #[arg(long = "delegations")]
        delegations: Vec<PathBuf>,
        /// Optional verification instant (RFC 3339 UTC) for expiry checks.
        #[arg(long)]
        at: Option<String>,
    },
    /// Parse a Nova Lingua type-expression surface string into its JSON AST.
    /// Reads the surface string from the `input` argument, or from stdin when
    /// omitted. Writes the AST as pretty JSON to stdout. See
    /// `spec/surface-syntax.md` §1.
    #[cfg(feature = "surface")]
    ParseType {
        /// The surface string (e.g. "forall a. List a -> List a"). If omitted,
        /// the surface string is read from stdin.
        input: Option<String>,
    },
    /// Pretty-print a Nova Lingua type-expression JSON AST back to its canonical
    /// surface string. Reads the AST from a JSON file, or from stdin when the
    /// path is `-`. Writes the surface string to stdout.
    #[cfg(feature = "surface")]
    UnparseType {
        /// Path to the type-expression JSON AST, or `-` for stdin.
        file: PathBuf,
    },
    /// Parse a Nova Lingua value-expression surface string into its JSON AST.
    /// Reads the surface string from the `input` argument, or from stdin when
    /// omitted. Writes the AST as pretty JSON to stdout. See
    /// `spec/surface-syntax.md` §3.
    #[cfg(feature = "surface")]
    ParseValue {
        /// The surface string (e.g. "[1, 2, 3]" or "Some(42)"). If omitted, the
        /// surface string is read from stdin.
        input: Option<String>,
    },
    /// Pretty-print a Nova Lingua value-expression JSON AST back to its canonical
    /// surface string. Reads the AST from a JSON file, or from stdin when the
    /// path is `-`. Writes the surface string to stdout.
    #[cfg(feature = "surface")]
    UnparseValue {
        /// Path to the value-expression JSON AST, or `-` for stdin.
        file: PathBuf,
    },
    /// Parse a Nova Lingua predicate-expression surface string into its JSON
    /// AST. Reads the surface string from the `input` argument, or from stdin
    /// when omitted. Writes the AST as pretty JSON to stdout. See
    /// `spec/surface-syntax.md` §2.
    #[cfg(feature = "surface")]
    ParsePredicate {
        /// The surface string (e.g. "forall xs. length(xs) >= 0"). If omitted,
        /// the surface string is read from stdin.
        input: Option<String>,
    },
    /// Pretty-print a Nova Lingua predicate-expression JSON AST back to its
    /// canonical surface string. Reads the AST from a JSON file, or from stdin
    /// when the path is `-`. Writes the surface string to stdout.
    #[cfg(feature = "surface")]
    UnparsePredicate {
        /// Path to the predicate-expression JSON AST, or `-` for stdin.
        file: PathBuf,
    },
    /// Parse a Nova Lingua body-expression surface string into its JSON AST.
    /// Reads the surface string from the `input` argument, or from stdin when
    /// omitted. Writes the AST as pretty JSON to stdout. See
    /// `spec/surface-syntax.md` §4.
    #[cfg(feature = "surface")]
    ParseBody {
        /// The surface string (e.g. "\\(n: nat) -> n + n"). If omitted, the
        /// surface string is read from stdin.
        input: Option<String>,
    },
    /// Pretty-print a Nova Lingua body-expression JSON AST back to its canonical
    /// surface string. Reads the AST from a JSON file, or from stdin when the
    /// path is `-`. Writes the surface string to stdout.
    #[cfg(feature = "surface")]
    UnparseBody {
        /// Path to the body-expression JSON AST, or `-` for stdin.
        file: PathBuf,
    },
}

/// Parse repeated `--secret NAME=VALUE` flags. The value may itself contain `=`.
fn parse_secrets(raw: &[String]) -> Result<Vec<(String, String)>> {
    raw.iter()
        .map(|s| {
            s.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .ok_or_else(|| anyhow!("--secret expects NAME=VALUE, got `{s}`"))
        })
        .collect()
}

/// Parse repeated `--oauth NAME=token_url|client_id|client_secret` flags (client-credentials
/// identities for `{{oauth:NAME}}` placeholders). `|` separates the three parts — it cannot
/// appear in a URL authority/path or a sane client credential; the secret may contain `=`.
fn parse_oauth(raw: &[String]) -> Result<Vec<(String, nl_validator::OAuthConfig)>> {
    raw.iter()
        .map(|s| {
            let (name, rest) = s
                .split_once('=')
                .ok_or_else(|| anyhow!("--oauth expects NAME=token_url|client_id|client_secret, got `{s}`"))?;
            let mut parts = rest.splitn(3, '|');
            match (parts.next(), parts.next(), parts.next()) {
                (Some(url), Some(id), Some(secret)) if !url.is_empty() && !id.is_empty() => {
                    Ok((name.to_string(), nl_validator::OAuthConfig {
                        token_url: url.to_string(),
                        client_id: id.to_string(),
                        client_secret: secret.to_string(),
                    }))
                }
                _ => Err(anyhow!("--oauth expects NAME=token_url|client_id|client_secret, got `{s}`")),
            }
        })
        .collect()
}

/// The evaluator is a tree walker: a recursion of depth d costs d native frames (several KiB each),
/// and the default 8 MiB main-thread stack aborted the process below 5,000 nested applications
/// (measured on the integer-tier module's trial division). Run the CLI on a thread with a stack
/// sized for `interp::MAX_APPLY_DEPTH`, so that bound — a stated refusal — is what a deep
/// recursion meets, never a stack overflow. The reservation is virtual; only touched pages cost.
fn main() -> ExitCode {
    const STACK_BYTES: usize = nl_validator::interp::EVAL_STACK_BYTES;
    match std::thread::Builder::new().name("nl-validator".into()).stack_size(STACK_BYTES).spawn(real_main) {
        Ok(handle) => handle.join().unwrap_or(ExitCode::FAILURE),
        Err(_) => real_main(),
    }
}

fn real_main() -> ExitCode {
    // The matches as well as the parsed `Cli`: `orchestrate` reads the POSITIONS of its `--intent`
    // and `--arg` occurrences to tell which stage each argument belongs to (`pipeline_stages`).
    let matches = <Cli as clap::CommandFactory>::command().get_matches();
    let cli = match <Cli as clap::FromArgMatches>::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    let (result, print_ok) = match cli.command {
        Commands::Validate { schema, record } => (cmd_validate(&schema, &record), true),
        Commands::Canonicalize { record } => (cmd_canonicalize(&record), false),
        Commands::Hash { record, kind } => (cmd_hash(&record, kind.map(Into::into)), false),
        Commands::Verify { record, kind } => (cmd_verify(&record, kind.map(Into::into)), false),
        Commands::Sign {
            record,
            seed,
            in_place,
        } => (cmd_sign(&record, &seed, in_place), false),
        Commands::CheckType { record } => (cmd_check_type(&record), true),
        Commands::CanonicalTypes { emit_dir } => (cmd_canonical_types(emit_dir.as_ref()), false),
        Commands::CheckPredicate { record } => (cmd_check_predicate(&record), true),
        Commands::CheckValue { record } => (cmd_check_value(&record), true),
        Commands::CheckBody { record } => (cmd_check_body(&record), true),
        Commands::CheckProperties { record, body, generate, cases, records, wide } => {
            (cmd_check_properties(&record, body.as_ref(), generate.then_some(cases), records.as_ref(), wide), true)
        }
        Commands::Eval { body, args, grants, secrets, oauth, redact, replay, trace_out, records } => {
            match parse_secrets(&secrets).and_then(|s| Ok((s, parse_oauth(&oauth)?, parse_redactions(&redact)?))) {
                Ok((s, o, r)) => {
                    nl_validator::set_effect_secrets(s);
                    nl_validator::set_effect_oauth(o);
                    (cmd_eval(&body, &args, &grants, &r, replay.as_ref(), trace_out.as_ref(), records.as_ref()), false)
                }
                Err(e) => (Err(e), false),
            }
        }
        Commands::Run { record, body, records, secrets, oauth } => {
            match parse_secrets(&secrets).and_then(|s| Ok((s, parse_oauth(&oauth)?))) {
                Ok((s, o)) => {
                    nl_validator::set_effect_secrets(s);
                    nl_validator::set_effect_oauth(o);
                    (cmd_run(&record, body.as_ref(), records.as_ref()), false)
                }
                Err(e) => (Err(e), false),
            }
        }
        Commands::CheckEffects { record, body, records } => {
            (cmd_check_effects(&record, &body, records.as_ref()), false)
        }
        Commands::Typecheck { record, body } => (cmd_typecheck(&record, &body), false),
        Commands::CheckRefinement { record, body, solver, records } => (cmd_check_refinement(&record, &body, &solver, records.as_ref()), false),
        Commands::CheckPlan { plan, records, node, probe, ready_when, grants, secrets } => {
            (cmd_check_plan(&plan, records.as_deref(), node.as_deref(), &probe, &ready_when, &grants, &secrets), false)
        }
        Commands::CheckTermination { record, body, records } => (cmd_check_termination(&record, &body, records.as_ref()), false),
        Commands::StageCertificate { certificate, solver } => (cmd_stage_certificate(&certificate, &solver), false),
        Commands::CheckComplexity { record, body, records } => (cmd_check_complexity(&record, &body, records.as_ref()), false),
        Commands::Certify { record, body, records, solver, json, sign, timestamp } => {
            (cmd_certify(&record, &body, records.as_ref(), &solver, json, sign.as_deref(), timestamp.as_deref()), false)
        }
        Commands::AttestWeights { record, eval, results, sign, timestamp } => {
            (cmd_attest_weights(&record, &eval, &results, &sign, timestamp.as_deref()), false)
        }
        Commands::Respond { request, records, seed, timestamp, grant, grant_certified, certifier_policy, attestations, secret, oauth, trace_out } => {
            match parse_secrets(&secret).and_then(|s| Ok((s, parse_oauth(&oauth)?))) {
                Ok((s, o)) => {
                    nl_validator::set_effect_secrets(s);
                    nl_validator::set_effect_oauth(o);
                    (cmd_respond(&request, &records, &seed, timestamp.as_deref(), trace_out.as_ref(), &grant, &grant_certified, certifier_policy.as_ref(), &attestations), false)
                }
                Err(e) => (Err(e), false),
            }
        }
        Commands::Prove { record, body, smt_out, solver, records } => {
            (cmd_prove(&record, body.as_ref(), smt_out.as_ref(), &solver, records.as_ref()), false)
        }
        Commands::Equiv { body_f, body_g, solver } => (cmd_equiv(&body_f, &body_g, &solver), false),
        Commands::Compose { records } => (cmd_compose(&records), false),
        Commands::Assemble { records, node, intent, limit, goal, max_stages, require_certified, solver, emit, publish } => {
            (cmd_assemble(records.as_deref(), node.as_deref(), &intent, limit, &goal, max_stages, require_certified, &solver, emit.as_deref(), publish), false)
        }
        Commands::Cluster { records, solver } => (cmd_cluster(&records, &solver), false),
        Commands::Normalize { body, hash } => (cmd_normalize(&body, hash), false),
        Commands::VerifyClaim { assert, records, node, grant, secret, oauth } => {
            nl_validator::set_effect_grants(grant.iter().cloned());
            match parse_secrets(&secret).and_then(|s| Ok((s, parse_oauth(&oauth)?))) {
                Ok((s, o)) => {
                    nl_validator::set_effect_secrets(s);
                    nl_validator::set_effect_oauth(o);
                    (cmd_verify_claim(&assert, records.as_ref(), node.as_deref()), false)
                }
                Err(e) => (Err(e), false),
            }
        }
        Commands::AssertEquivalent { f, g, records, node, seed, solver, timestamp, domain, out, publish } => {
            (cmd_assert_equivalent(&f, &g, records.as_ref(), node.as_deref(), &seed, &solver, timestamp.as_deref(), domain.as_ref(), out.as_deref(), publish), false)
        }
        Commands::VerifyDelegation { capability, grantee, roots, delegations, at } => {
            (cmd_verify_delegation(&capability, &grantee, &roots, &delegations, at.as_deref()), false)
        }
        Commands::Certified { policy, attestations, subject, domain, at } => {
            (cmd_certified(&policy, &attestations, &subject, domain.as_deref(), at.as_deref()), false)
        }
        Commands::EvaluateTrust { policy, attestations, subject, domain, at } => {
            (cmd_evaluate_trust(&policy, &attestations, &subject, domain.as_deref(), at.as_deref()), false)
        }
        Commands::Authorize { policy, capability, grantee, delegations, at } => {
            (cmd_authorize(&policy, &capability, &grantee, &delegations, at.as_deref()), false)
        }
        Commands::Orchestrate { records, node, publish, intents, args, seed, responder_seed, timestamp, verify, policy, attestations, solver, require_certified, require_laws, expect, grant, grant_certified, secret, oauth, verbose } => {
            nl_validator::set_effect_grants(grant.iter().cloned());
            let seed = match (seed, publish) {
                (Some(s), _) => Ok(s),
                (None, true) => Err(anyhow::anyhow!(
                    "--publish needs --seed <string>: the published claim is signed by that identity, permanently"
                )),
                (None, false) => Ok(DEFAULT_ORCHESTRATOR_SEED.to_string()),
            };
            let stages = pipeline_stages(matches.subcommand_matches("orchestrate"), &intents, &args);
            match stages.and_then(|st| Ok((st, seed?))).and_then(|(st, seed)| parse_secrets(&secret).and_then(|s| Ok((st, seed, s, parse_oauth(&oauth)?)))) {
                Err(e) => (Err(e), false),
                Ok((stages, seed, s, o)) => {
                    nl_validator::set_effect_secrets(s);
                    nl_validator::set_effect_oauth(o);
                    if verify {
                        (cmd_orchestrate_verified(records.as_ref(), node.as_deref(), publish, &stages, &seed, &responder_seed, timestamp.as_deref(), policy.as_ref(), &attestations, &solver, require_certified, require_laws, expect.as_ref(), &grant_certified, verbose), false)
                    } else {
                        (cmd_orchestrate(records.as_ref(), node.as_deref(), publish, &stages, &seed, &responder_seed, timestamp.as_deref()), false)
                    }
                }
            }
        }
        #[cfg(feature = "surface")]
        Commands::ParseType { input } => (cmd_parse_type(input), false),
        #[cfg(feature = "surface")]
        Commands::UnparseType { file } => (cmd_unparse_type(&file), false),
        #[cfg(feature = "surface")]
        Commands::ParseValue { input } => (cmd_parse_value(input), false),
        #[cfg(feature = "surface")]
        Commands::UnparseValue { file } => (cmd_unparse_value(&file), false),
        #[cfg(feature = "surface")]
        Commands::ParsePredicate { input } => (cmd_parse_predicate(input), false),
        #[cfg(feature = "surface")]
        Commands::UnparsePredicate { file } => (cmd_unparse_predicate(&file), false),
        #[cfg(feature = "surface")]
        Commands::ParseBody { input } => (cmd_parse_body(input), false),
        #[cfg(feature = "surface")]
        Commands::UnparseBody { file } => (cmd_unparse_body(&file), false),
    };

    match result {
        Ok(()) => {
            if print_ok {
                eprintln!("OK");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err:#}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_validate(schema: &PathBuf, record: &PathBuf) -> Result<()> {
    let schema_value = nl_validator::read_json(schema)?;
    let instance = nl_validator::read_json(record)?;
    // Cross-file `$ref`s resolve against sibling schema files in the schema's
    // own directory. Schemas with only same-document refs are unaffected.
    let spec_dir = schema.parent().unwrap_or_else(|| Path::new("."));
    nl_validator::validate_with_refs(&schema_value, &instance, spec_dir)
}

fn cmd_canonicalize(record: &PathBuf) -> Result<()> {
    use std::io::Write;
    let value = nl_validator::read_json(record)?;
    let canonical = nl_validator::canonicalize(&value)?;
    std::io::stdout()
        .write_all(&canonical)
        .map_err(|e| anyhow::anyhow!("writing canonical bytes to stdout: {e}"))?;
    Ok(())
}

fn cmd_hash(record: &PathBuf, kind_override: Option<nl_validator::ArtifactKind>) -> Result<()> {
    let value = nl_validator::read_json(record)?;
    let hash = match kind_override {
        Some(k) => nl_validator::hash_artifact_with_kind(&value, k)?,
        None => nl_validator::hash_artifact(&value)?,
    };
    println!("{hash}");
    Ok(())
}

fn cmd_verify(record: &PathBuf, kind_override: Option<nl_validator::ArtifactKind>) -> Result<()> {
    let value = nl_validator::read_json(record)?;
    let kind = match kind_override {
        Some(k) => k,
        None => nl_validator::ArtifactKind::detect(&value)?,
    };

    // Body expressions don't have a stored hash field — refuse verify cleanly.
    if matches!(kind, nl_validator::ArtifactKind::BodyExpression) {
        return Err(anyhow::anyhow!(
            "body expressions have no stored `hash` field to verify against; use `hash` to compute the body's content-hash, then compare externally to whichever `body_hash` field references it"
        ));
    }
    if matches!(kind, nl_validator::ArtifactKind::Trace) {
        return Err(anyhow::anyhow!(
            "traces are self-addressing and have no stored `hash` field; use `hash` to compute the trc_… address, then compare externally to the `observed` claim's `trace` reference"
        ));
    }

    let v = nl_validator::verify_artifact_hash_with_kind(&value, kind)?;

    // Hash check (both artifact kinds have a `hash` field).
    let (hash_pass, hash_line) = match (&v.stored, v.matches) {
        (Some(stored), true) => (true, format!("hash      PASS  {stored}")),
        (Some(stored), false) => (
            false,
            format!(
                "hash      FAIL  mismatch\n  stored:   {stored}\n  computed: {}",
                v.computed
            ),
        ),
        (None, _) => (
            false,
            format!(
                "hash      FAIL  no `hash` field on artifact\n  computed: {}",
                v.computed
            ),
        ),
    };
    println!("{hash_line}");

    // Signature check (signed kinds only).
    let sig_pass = match kind {
        nl_validator::ArtifactKind::FunctionRecord => {
            println!("signature N/A   function records have no signature");
            true
        }
        nl_validator::ArtifactKind::Weights => {
            println!("signature N/A   weights records have no signature (provenance is attested, not signed)");
            true
        }
        nl_validator::ArtifactKind::Type => {
            println!("signature N/A   type artifacts have no signature (pure content)");
            true
        }
        nl_validator::ArtifactKind::Plan => {
            println!("signature N/A   plans have no signature (soundness is recomputable, never testimony)");
            true
        }
        nl_validator::ArtifactKind::Message
        | nl_validator::ArtifactKind::Certification
        | nl_validator::ArtifactKind::EvalAttestation => match nl_validator::verify_signature(&value) {
            Ok(()) => {
                println!("signature PASS");
                true
            }
            Err(e) => {
                println!("signature FAIL  {e:#}");
                false
            }
        },
        nl_validator::ArtifactKind::BodyExpression | nl_validator::ArtifactKind::Trace => {
            unreachable!("body expressions and traces are refused above")
        }
    };

    if hash_pass && sig_pass {
        Ok(())
    } else {
        Err(anyhow::anyhow!("verification failed"))
    }
}

fn cmd_check_type(record: &PathBuf) -> Result<()> {
    let value = nl_validator::read_json(record)?;
    nl_validator::check_type_well_formed(&value)
}

fn cmd_canonical_types(emit_dir: Option<&PathBuf>) -> Result<()> {
    if let Some(dir) = emit_dir {
        std::fs::create_dir_all(dir)?;
    }
    for name in nl_validator::BUILTIN_TYPE_NAMES {
        let addr = nl_validator::canonical_builtin_type_address(name)
            .ok_or_else(|| anyhow!("no canonical address for builtin `{name}`"))?;
        println!("{name} {addr}");
        if let Some(dir) = emit_dir {
            let artifact = serde_json::json!({ "kind": "builtin", "name": name, "hash": addr });
            let path = dir.join(format!("type-builtin-{name}.json"));
            std::fs::write(&path, serde_json::to_string_pretty(&artifact)? + "\n")
                .map_err(|e| anyhow!("writing {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

fn cmd_check_predicate(record: &PathBuf) -> Result<()> {
    let value = nl_validator::read_json(record)?;
    nl_validator::check_predicate_well_formed(&value)
}

fn cmd_check_value(record: &PathBuf) -> Result<()> {
    let value = nl_validator::read_json(record)?;
    nl_validator::check_value_well_formed(&value)
}

fn cmd_check_body(record: &PathBuf) -> Result<()> {
    let value = nl_validator::read_json(record)?;
    nl_validator::check_body_well_formed(&value)
}

fn cmd_check_properties(
    record: &PathBuf,
    body: Option<&PathBuf>,
    generate: Option<usize>,
    records: Option<&PathBuf>,
    wide: bool,
) -> Result<()> {
    let value = nl_validator::read_json(record)?;
    let body = body.map(|p| nl_validator::read_json(p)).transpose()?;
    if let Some(dir) = records {
        // Link: the body (and the laws) may apply commons functions by `fn_ref`.
        nl_validator::set_resolver(nl_validator::build_link_map(dir)?);
    }
    let r = nl_validator::check_properties(&value, body.as_ref(), generate, wide);
    nl_validator::clear_resolver();
    r
}

fn cmd_check_effects(record: &PathBuf, body: &PathBuf, records: Option<&PathBuf>) -> Result<()> {
    let record = nl_validator::read_json(record)?;
    let body = nl_validator::read_json(body)?;
    let map = match records {
        Some(dir) => nl_validator::build_record_map(dir)?,
        None => std::collections::HashMap::new(),
    };
    nl_validator::check_effects(&record, &body, &map)
}

fn cmd_typecheck(record: &PathBuf, body: &PathBuf) -> Result<()> {
    let record = nl_validator::read_json(record)?;
    let body = nl_validator::read_json(body)?;
    println!("{}", nl_validator::typecheck_record(&record, &body)?);
    Ok(())
}

fn cmd_check_plan(
    plan_ref: &str,
    records_dir: Option<&Path>,
    node: Option<&str>,
    probe_flags: &[String],
    ready_flags: &[String],
    grants: &[String],
    secrets: &[String],
) -> Result<()> {
    // The plan itself: a local file, or — plans are commons artifacts (spec/world-state.md) —
    // a `plan_…` content-address fetched from the node and hash-verified locally.
    let plan = if plan_ref.starts_with("plan_") {
        let url = node.ok_or_else(|| {
            anyhow::anyhow!("--plan {plan_ref} is a content-address; fetching it needs --node")
        })?;
        let fetched = nl_validator::commons_client::fetch_artifact(url, plan_ref)?;
        if fetched.get("kind").and_then(|k| k.as_str()) != Some("plan") {
            return Err(anyhow::anyhow!("{plan_ref} is not a plan artifact"));
        }
        fetched
    } else {
        nl_validator::read_json(&PathBuf::from(plan_ref))?
    };
    // Probe bindings: `class=fn_…` — the probe records ride the same commons view.
    let mut probes: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for p in probe_flags {
        let (class, target) = p
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("--probe expects class=fn_…, got `{p}`"))?;
        probes.insert(class.to_string(), target.to_string());
    }
    // Readiness declarations: `class=path.to.field=VALUE` (proposal 01). A declaration for a
    // class with no probe would observe nothing — a malformed binding, refused up front.
    let mut readiness: std::collections::HashMap<String, nl_validator::Readiness> = std::collections::HashMap::new();
    for r in ready_flags {
        let (class, spec) = r
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("--ready-when expects class=path.to.field=VALUE, got `{r}`"))?;
        if !probes.contains_key(class) {
            return Err(anyhow::anyhow!("--ready-when {class}=…: no --probe is bound for class `{class}`"));
        }
        readiness.insert(class.to_string(), nl_validator::Readiness::parse(spec)?);
    }
    let (records, bodies) = match (records_dir, node) {
        (Some(dir), None) => (nl_validator::build_record_map(dir)?, nl_validator::build_link_map(dir)?),
        (None, Some(url)) => {
            // Seed the hash-verified closure walk with the plan's own step targets plus any
            // probe targets — the records and their bodies are all the checker needs.
            let mut targets: Vec<String> = Vec::new();
            for s in plan.get("steps").and_then(|s| s.as_array()).cloned().unwrap_or_default() {
                // An operation step's target, or a wait step's probe target (proposal 03).
                let t = s.get("target").or_else(|| s.pointer("/probe/target")).and_then(|t| t.as_str());
                if let Some(t) = t {
                    if !targets.iter().any(|x| x == t) {
                        targets.push(t.to_string());
                    }
                }
            }
            for t in probes.values() {
                if !targets.iter().any(|x| x == t) {
                    targets.push(t.clone());
                }
            }
            if targets.is_empty() {
                return Err(anyhow::anyhow!("the plan has no steps with `target` addresses"));
            }
            nl_validator::commons_client::maps_from_node_lenient(url, &targets, targets.len() * 8 + 64)?
        }
        _ => return Err(anyhow::anyhow!("supply exactly one of --records / --node")),
    };
    let report = nl_validator::check_plan(&plan, &records, &bodies)?;
    for l in &report.lines {
        println!("{l}");
    }
    // Observation probes: spot-verify the plan's ASSUMPTIONS — the exact place testimony
    // enters — by one read-only call each. Skipped for a symbolically rejected plan (it must
    // not run regardless of what the world says).
    let mut probe_refuted = Vec::new();
    let mut probe_confirmed_all = false;
    if !probes.is_empty() && !matches!(report.outcome, nl_validator::PlanOutcome::Rejected(_)) {
        let parsed = parse_secrets(secrets)?;
        // A probe may be a COMPOSED record (a finder applied by fn_ref): link it through the
        // same records view the plan was checked against, so composition evaluates exactly as
        // `run --records` / `--node` would.
        nl_validator::set_resolver(bodies.clone());
        // The probe's result goes back whole: an int status, or a `{status, body}` record whose
        // body a readiness declaration reads (decided in plan::observe).
        let mut exec = |body: &serde_json::Value, args: &[serde_json::Value]| -> Result<serde_json::Value> {
            nl_validator::set_effect_grants(grants.iter().cloned());
            nl_validator::set_effect_secrets(parsed.clone());
            let result = nl_validator::eval_body(body, args);
            nl_validator::clear_effects();
            result
        };
        let pr = nl_validator::probe_assumptions(&plan, &records, &bodies, &probes, &readiness, &mut exec);
        nl_validator::clear_resolver();
        let pr = pr?;
        for l in &pr.lines {
            println!("{l}");
        }
        probe_confirmed_all = pr.refuted.is_empty() && pr.unconfirmed.is_empty() && !pr.lines.is_empty();
        probe_refuted = pr.refuted;
    }
    if !probe_refuted.is_empty() {
        return Err(anyhow::anyhow!(
            "PROBE-REFUTED  {} assumption(s) contradicted by observation — the plan rests on false testimony, so it must not run: {}",
            probe_refuted.len(),
            probe_refuted.join("; ")
        ));
    }
    match report.outcome {
        nl_validator::PlanOutcome::Sound => {
            println!(
                "PLAN-SOUND   every requirement discharged from assumptions and prior ensures — checked before any effect{}",
                if probe_confirmed_all { " (every assumption confirmed by observation)" } else { "" }
            );
            Ok(())
        }
        nl_validator::PlanOutcome::Unverifiable(msgs) => {
            for m in &msgs {
                println!("UNKNOWN      {m}");
            }
            Err(anyhow::anyhow!(
                "UNVERIFIABLE  {} requirement(s) nothing establishes — the plan did not check, so it must not run",
                msgs.len()
            ))
        }
        nl_validator::PlanOutcome::Rejected(msg) => Err(anyhow::anyhow!("REJECTED     {msg}")),
    }
}

fn cmd_check_refinement(record: &PathBuf, body: &PathBuf, solver: &str, records: Option<&PathBuf>) -> Result<()> {
    use nl_validator::RefinementOutcome;
    let record = nl_validator::read_json(record)?;
    let body = nl_validator::read_json(body)?;
    let maps = linked_maps(records)?;
    let view = maps.as_ref().map(|(r, b)| nl_validator::LinkedView::new(r, b, solver));
    if let Some(v) = &view {
        nl_validator::set_callee_contracts(v.contracts_for_record(&record, &body));
        nl_validator::set_callee_refusals(v.refusals_for(&body));
    }
    let sig_type = record
        .pointer("/signature/type")
        .ok_or_else(|| anyhow::anyhow!("record has no `signature.type`"))?;
    let refinements: Vec<serde_json::Value> =
        record.pointer("/signature/refinements").and_then(|r| r.as_array()).cloned().unwrap_or_default();

    // The phased derivation `certify` and the linked view use (the record's plain-proved laws may
    // enter a post's induction), so all three agree on what is SOUND.
    let nat_positions = nl_validator::nat_param_positions(&record);
    // The record's own declared type and its LINKED measure, as `certify` installs them: the
    // induction rung lowers a recursive body with `self` uninterpreted, and a tuple result
    // (`gi_gcd`'s pair) or a measure that is a callee of several positions (`N(c, d)`, smaller by
    // `gi_rem`'s certified post) is knowable only from the signature and the view. Without them
    // this command refused `gi_gcd`'s divides-both post as "unsupported expression kind `tuple`"
    // while `certify` lowered the same obligation (2026-11-09).
    let prev_ty = nl_validator::set_self_type(Some(sig_type.clone()));
    let prev_measure = view.as_ref().map(|v| nl_validator::set_self_measure(v.self_measure(&body, &nat_positions)));
    let def = view.as_ref().map(|v| move |t: &str| v.callee_def(t));
    let (reports, _) = nl_validator::certify::derive_self_facts(sig_type, &refinements, &nl_validator::certify::law_exprs(&record), &body, &nat_positions, def.as_ref().map(|d| d as &dyn Fn(&str) -> _), solver);
    nl_validator::set_self_type(prev_ty);
    if let Some(p) = prev_measure {
        nl_validator::set_self_measure(p);
    }
    let mut violated = false;
    let mut no_solver = false;
    for r in &reports {
        let line = match &r.outcome {
            RefinementOutcome::Sound => format!("SOUND        {}", r.label),
            RefinementOutcome::Violated(model) => {
                violated = true;
                format!(
                    "VIOLATED     {} — counterexample: {}",
                    r.label,
                    if model.is_empty() { "(model)".into() } else { model.clone() }
                )
            }
            RefinementOutcome::Unverifiable(why) => format!("UNVERIFIABLE {} — {why}", r.label),
            RefinementOutcome::NotApplicable => {
                format!("N/A          {} (no type-implied or declared refinements to check)", r.label)
            }
            RefinementOutcome::NoSolver => {
                no_solver = true;
                format!("NO-SOLVER    `{solver}` not found")
            }
        };
        println!("{line}");
    }
    if no_solver {
        return Err(anyhow::anyhow!("no SMT solver available"));
    }
    if violated {
        return Err(anyhow::anyhow!("a refinement is VIOLATED"));
    }
    Ok(())
}

/// The linked view behind `--records` for the standalone termination/complexity commands.
fn linked_maps(records: Option<&PathBuf>) -> Result<Option<(std::collections::HashMap<String, serde_json::Value>, std::collections::HashMap<String, serde_json::Value>)>> {
    match records {
        Some(dir) => Ok(Some((nl_validator::build_record_map(dir)?, nl_validator::build_link_map(dir)?))),
        None => Ok(None),
    }
}

fn cmd_stage_certificate(certificate: &PathBuf, solver: &str) -> Result<()> {
    let smt = std::fs::read_to_string(certificate).map_err(|e| anyhow::anyhow!("reading {}: {e}", certificate.display()))?;
    let t = std::time::Instant::now();
    match nl_validator::staged::retry_staged(&smt, solver) {
        Some(st) => {
            let base = certificate.display().to_string();
            std::fs::write(format!("{base}.staged-final.smt2"), &st.final_smt)?;
            std::fs::write(format!("{base}.staged-steps.smt2"), &st.steps_smt)?;
            println!("STAGED       closed: {} branch(es), {} conclusion(s) derived, {:.1} s — final and steps written beside the certificate", st.branches, st.derived, t.elapsed().as_secs_f64());
        }
        None => println!("NOT CLOSED   the staged rung did not close this certificate ({:.1} s; set NL_EUCLID_DEBUG_DIR for its notes)", t.elapsed().as_secs_f64()),
    }
    Ok(())
}

fn cmd_check_termination(record: &PathBuf, body: &PathBuf, records: Option<&PathBuf>) -> Result<()> {
    use nl_validator::TerminationOutcome;
    let record = nl_validator::read_json(record)?;
    let body = nl_validator::read_json(body)?;
    let declared = record.pointer("/signature/terminates").and_then(|v| v.as_str()).unwrap_or("unknown");
    let maps = linked_maps(records)?;
    let view = maps.as_ref().map(|(r, b)| nl_validator::LinkedView::new(r, b, "z3"));
    let cb: Option<nl_validator::CalleeTerminates<'_>> = view.as_ref().map(|v| v as nl_validator::CalleeTerminates<'_>);
    match nl_validator::analyze_termination_linked(&body, &nl_validator::nat_param_positions(&record), cb) {
        TerminationOutcome::Always => match declared {
            "always" => println!("SOUND        the body provably always terminates (matches declared `always`)"),
            other => {
                println!("VERIFIED     provably always-terminates — declared `{other}` could be strengthened to `always`")
            }
        },
        TerminationOutcome::Unknown(why) => match declared {
            "always" => println!("UNVERIFIABLE declared `always`, but structural analysis can't prove it: {why}"),
            other => println!("UNKNOWN      not provably terminating ({why}); consistent with declared `{other}`"),
        },
    }
    Ok(())
}

fn cmd_check_complexity(record: &PathBuf, body: &PathBuf, records: Option<&PathBuf>) -> Result<()> {
    let record = nl_validator::read_json(record)?;
    let body = nl_validator::read_json(body)?;
    let maps = linked_maps(records)?;
    let view = maps.as_ref().map(|(r, b)| nl_validator::LinkedView::new(r, b, "z3"));
    let cb: Option<nl_validator::CalleeComplexity<'_>> = view.as_ref().map(|v| v as nl_validator::CalleeComplexity<'_>);
    let result_ty = record.pointer("/signature/type").and_then(|t| {
        let f = if t.get("kind").and_then(|k| k.as_str()) == Some("forall") { t.get("body")? } else { t };
        f.get("result").cloned()
    });
    let inferred = nl_validator::analyze_complexity_typed(&body, result_ty.as_ref(), cb);

    // (1) The flat `signature.complexity` bound.
    let declared = record.pointer("/signature/complexity").and_then(|v| v.as_str());
    println!("{}", time_verdict("complexity", declared, &inferred));

    // (2) The structured `signature.cost`: verify `cost.time` (a time class in the given measure) and
    //     `cost.output_size` (how the result size grows) — the fields `compose` threads through a pipeline.
    if let Some(cost) = record.pointer("/signature/cost") {
        if let Some(t) = cost.get("time").and_then(|t| t.as_str()) {
            let measure = cost.get("measure").and_then(|m| m.as_str()).unwrap_or("size");
            println!("{}", time_verdict(&format!("cost.time ({measure})"), Some(t), &inferred));
        }
        if let Some(os) = cost.get("output_size").and_then(|o| o.as_str()) {
            println!("{}", output_size_verdict(&record, &body, os));
        }
    }
    Ok(())
}

/// Format a time-class verdict line: compare an inferred sound upper bound to a declared `O(…)` class.
fn time_verdict(label: &str, declared: Option<&str>, inferred: &nl_validator::ComplexityOutcome) -> String {
    use nl_validator::ComplexityOutcome;
    match inferred {
        ComplexityOutcome::Opaque(why) => match declared {
            Some(d) => format!("UNVERIFIABLE {label}: declared `{d}`, but structural analysis can't establish a bound: {why}"),
            None => format!("UNKNOWN      {label}: none declared; structural analysis can't infer one: {why}"),
        },
        ComplexityOutcome::Bound(inferred) => {
            let inf = inferred.display();
            match declared {
                None => format!("N/A          {label}: none declared; a sound structural bound is {inf}"),
                Some(d) => match nl_validator::parse_class(d) {
                    None => format!("UNVERIFIABLE {label}: declared `{d}` is not a recognized class; inferred bound is {inf}"),
                    Some(dc) if *inferred == dc => format!("SOUND        {label}: the body is within its declared `{d}` (inferred bound {inf})"),
                    Some(dc) if *inferred < dc => format!("VERIFIED     {label}: provably {inf}, tighter than declared `{d}` — could be strengthened"),
                    Some(_) => format!("UNVERIFIABLE {label}: declared `{d}`, but the sound structural bound is {inf} (worse) — not established"),
                },
            }
        }
    }
}

/// Format an output-size verdict line: compare the inferred result-size growth to a declared `output_size`.
fn output_size_verdict(record: &serde_json::Value, body: &serde_json::Value, declared: &str) -> String {
    use nl_validator::OutputSize;
    let label = "cost.output_size";
    let result_ty = record.pointer("/signature/type").and_then(unwrap_result_type);
    let inferred = match result_ty {
        Some(rt) => nl_validator::analyze_output_size(&rt, body),
        None => OutputSize::Unknown,
    };
    let dec = nl_validator::parse_output_size(declared);
    match (inferred.degree(), dec.degree()) {
        (None, _) => format!("UNVERIFIABLE {label}: declared `{declared}`, but the result-size growth can't be inferred ({})", inferred.label()),
        (_, None) => format!("N/A          {label}: declared `{declared}` (nothing to verify); inferred {}", inferred.label()),
        (Some(i), Some(d)) if i == d => format!("SOUND        {label}: the result is {declared} (inferred {})", inferred.label()),
        (Some(i), Some(d)) if i < d => format!("VERIFIED     {label}: provably {}, tighter than declared `{declared}` — could be strengthened", inferred.label()),
        (Some(_), Some(_)) => format!("UNVERIFIABLE {label}: declared `{declared}`, but the result grows faster ({}) — not established", inferred.label()),
    }
}

/// The result type of a record's `signature.type` (unwrapping a `forall`), for output-size analysis.
fn unwrap_result_type(ty: &serde_json::Value) -> Option<serde_json::Value> {
    let t = if ty.get("kind").and_then(|k| k.as_str()) == Some("forall") { ty.get("body")? } else { ty };
    t.get("result").cloned()
}

fn cmd_certify(
    record: &PathBuf,
    body: &PathBuf,
    records: Option<&PathBuf>,
    solver: &str,
    json: bool,
    sign: Option<&str>,
    timestamp: Option<&str>,
) -> Result<()> {
    let record = nl_validator::read_json(record)?;
    let body = nl_validator::read_json(body)?;
    let (record_map, link_map) = match records {
        Some(dir) => (nl_validator::build_record_map(dir)?, Some(nl_validator::build_link_map(dir)?)),
        None => (std::collections::HashMap::new(), None),
    };
    let cert = nl_validator::certify_record_linked(&record, &body, &record_map, link_map.as_ref(), solver);
    let certified = cert.certified;

    // The certification artifact — the same object whether printed as JSON or signed into a commons record.
    let checks: Vec<serde_json::Value> = cert
        .checks
        .iter()
        .map(|c| serde_json::json!({ "check": c.check, "verdict": c.verdict, "detail": c.detail }))
        .collect();
    let mut cert_json = serde_json::json!({
        "schema_version": "0.2.0",
        "kind": "certification",
        "subject": cert.subject,
        "body_hash": cert.body_hash,
        "checks": checks,
        "certified": certified,
    });
    if let Some(ts) = timestamp {
        cert_json.as_object_mut().unwrap().insert("timestamp".into(), serde_json::Value::String(ts.into()));
    }
    // Per-law results from a complete derivation (spec/certification.schema.json `laws`): which rung
    // proved each law, or UNPROVED — a verified run's scheduling hint. Only a record with laws; a
    // certification without them stays byte-identical to before the field existed.
    if let Some(results) = nl_validator::certify::complete_law_results(&cert, &record, &body, &record_map, link_map.as_ref(), solver) {
        if !results.is_empty() {
            let laws: Vec<serde_json::Value> = results
                .iter()
                .map(|(name, rung)| match rung {
                    // `secs` to a tenth: the proving attempt's cold cost at this certifier's, so a run under a
                    // cap can tell a proof the cap allows from one it never will.
                    Some((r, secs)) => serde_json::json!({ "name": name, "verdict": "PROVED", "rung": r.name(), "secs": (secs * 10.0).round() / 10.0 }),
                    None => serde_json::json!({ "name": name, "verdict": "UNPROVED" }),
                })
                .collect();
            cert_json.as_object_mut().unwrap().insert("laws".into(), serde_json::Value::Array(laws));
        }
    }

    if let Some(seed) = sign {
        // Sign the certification into a content-addressed, verifiable commons artifact.
        use std::io::Write;
        let key = nl_validator::signing_key_from_seed(seed);
        nl_validator::sign_artifact(&mut cert_json, &key, nl_validator::ArtifactKind::Certification)?;
        let pretty = serde_json::to_string_pretty(&cert_json).map_err(|e| anyhow::anyhow!("{e}"))?;
        std::io::stdout().write_all(pretty.as_bytes())?;
        std::io::stdout().write_all(b"\n")?;
    } else if json {
        use std::io::Write;
        let pretty = serde_json::to_string_pretty(&cert_json).map_err(|e| anyhow::anyhow!("{e}"))?;
        std::io::stdout().write_all(pretty.as_bytes())?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        println!("certify {}", cert.subject);
        for c in &cert.checks {
            println!("  {:<22} {:<14} {}", c.check, c.verdict, c.detail);
        }
        println!("  => {}", if certified { "CERTIFIED" } else { "NOT CERTIFIED" });
    }

    if !certified {
        return Err(anyhow::anyhow!("record is NOT certified (a check failed its declaration)"));
    }
    Ok(())
}

fn cmd_attest_weights(
    record: &PathBuf,
    eval: &PathBuf,
    results: &PathBuf,
    seed: &str,
    timestamp: Option<&str>,
) -> Result<()> {
    use std::io::Write;
    // Attest only what you can address: the weights record's wgt_ hash must verify.
    let weights = nl_validator::read_json(record)?;
    let kind = nl_validator::ArtifactKind::detect(&weights)?;
    if kind != nl_validator::ArtifactKind::Weights {
        return Err(anyhow::anyhow!(
            "attest-weights takes a weights record (kind = \"weights\"); got {kind:?}"
        ));
    }
    let v = nl_validator::verify_artifact_hash_with_kind(&weights, kind)?;
    if !v.matches {
        return Err(anyhow::anyhow!(
            "weights record hash does not verify (stored {:?}, computed {}) — refusing to attest",
            v.stored,
            v.computed
        ));
    }
    let subject = v.computed;

    let eval_desc = nl_validator::read_json(eval)?;
    let results_json = nl_validator::read_json(results)?;
    let mut att = serde_json::json!({
        "schema_version": "0.1.0",
        "kind": "eval-attestation",
        "subject": subject,
        "eval": eval_desc,
        "results": results_json,
    });
    if let Some(ts) = timestamp {
        att.as_object_mut().unwrap().insert("timestamp".into(), serde_json::Value::String(ts.into()));
    }
    let key = nl_validator::signing_key_from_seed(seed);
    nl_validator::sign_artifact(&mut att, &key, nl_validator::ArtifactKind::EvalAttestation)?;
    let pretty = serde_json::to_string_pretty(&att).map_err(|e| anyhow::anyhow!("{e}"))?;
    std::io::stdout().write_all(pretty.as_bytes())?;
    std::io::stdout().write_all(b"\n")?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_respond(
    request: &PathBuf,
    records: &PathBuf,
    seed: &str,
    timestamp: Option<&str>,
    trace_out: Option<&PathBuf>,
    grants: &[String],
    grant_certified: &[String],
    certifier_policy: Option<&PathBuf>,
    attestations: &[PathBuf],
) -> Result<()> {
    use std::io::Write;
    let message = nl_validator::read_json(request)?;
    // PER-FUNCTION TRUST-GATED GRANTS: a `--grant-certified` effect applies only when the
    // message's target function is certified by a certifier the operator's policy trusts —
    // decided here, before the responder's static effect gate measures the target against the
    // (effective) granted set. The verdict goes to stderr so the operator sees which set applied.
    let mut effective: Vec<String> = grants.to_vec();
    if !grant_certified.is_empty() {
        let pol_path = certifier_policy.ok_or_else(|| anyhow::anyhow!("--grant-certified requires --certifier-policy"))?;
        let pol = nl_validator::Policy::from_json(&nl_validator::read_json(pol_path)?)?;
        let msgs = load_json_messages(attestations, None)?;
        let graph = nl_validator::AttestationGraph::from_messages(&msgs, timestamp);
        let (open, reason) = match message.pointer("/body/target").and_then(|t| t.as_str()) {
            Some(target) => {
                let v = pol.certification_verdict(&graph, target, None, timestamp);
                (v.certified, format!("`{target}`: {}", v.reason))
            }
            None => (false, "message carries no target function".to_string()),
        };
        if open {
            effective.extend(grant_certified.iter().cloned());
        }
        eprintln!(
            "trust gate {} — {reason}",
            if open { "OPEN (certified-gated grants apply)" } else { "closed (unconditional grants only)" }
        );
    }
    nl_validator::set_effect_grants(effective);
    let link_map = nl_validator::build_link_map(records)?;
    let record_map = nl_validator::build_record_map(records)?;
    let key = nl_validator::signing_key_from_seed(seed);
    let reply = nl_validator::respond_to_message(&message, link_map, record_map, &key, timestamp)?;
    // An effectful fulfilment produced an `observed` claim + its recorded trace. The claim only
    // references the trace by trc_… address — persist the artifact or nobody can replay-verify it.
    if let Some(trace) = nl_validator::take_trace_artifact() {
        let addr = nl_validator::hash_artifact_with_kind(&trace, nl_validator::ArtifactKind::Trace)?;
        match trace_out {
            Some(path) => {
                let pretty = serde_json::to_string_pretty(&trace)
                    .map_err(|e| anyhow::anyhow!("serializing trace artifact: {e}"))?;
                std::fs::write(path, pretty)
                    .map_err(|e| anyhow::anyhow!("writing {}: {e}", path.display()))?;
                eprintln!("trace artifact {addr} written to {}", path.display());
            }
            None => eprintln!(
                "note: the reply's `observed` claim references trace {addr}, which was NOT saved — pass --trace-out <path> to keep the artifact receivers need for replay-verification"
            ),
        }
    }
    let pretty = serde_json::to_string_pretty(&reply)
        .map_err(|e| anyhow::anyhow!("serializing reply: {e}"))?;
    std::io::stdout().write_all(pretty.as_bytes())?;
    std::io::stdout().write_all(b"\n")?;
    Ok(())
}

/// The label note for a certificate that closed through the Euclidean rung (`euclid`).
fn euclid_note(cert: Option<&nl_validator::Certificate>) -> String {
    match cert {
        Some(c) if c.staged.is_some() => {
            let (b, d) = c.staged.unwrap();
            format!(" [STAGED: {d} conclusion(s) drawn by refuting the other disjuncts of contract-law instances one at a time, over {b} branch(es) of the negated goal; the final queries over uninterpreted div/mod]")
        }
        Some(c) if c.stepwise.is_some() && c.smt.contains(nl_validator::gauss::MARKER) => {
            let (v, t) = c.stepwise.unwrap();
            format!(" [EXACT DIVISION through the remainder's contract, STEPWISE: {v} of {t} premises verified separately; the identity, bound and closure lemmas discharged first]")
        }
        Some(c) if c.stepwise.is_some() => {
            let (v, t) = c.stepwise.unwrap();
            format!(" [with the Euclidean-division lemma instantiated at its mod/div terms, STEPWISE: {v} of {t} premises verified separately, the final query over uninterpreted mod/div]")
        }
        Some(c) if c.euclid => " [with the Euclidean-division lemma instantiated at its mod/div terms]".to_string(),
        _ => String::new(),
    }
}

fn cmd_prove(
    record: &PathBuf,
    body: Option<&PathBuf>,
    smt_out: Option<&PathBuf>,
    solver: &str,
    records: Option<&PathBuf>,
) -> Result<()> {
    use nl_validator::ProofOutcome;
    let value = nl_validator::read_json(record)?;
    let body_ast = body.map(|p| nl_validator::read_json(p)).transpose()?;
    // The linked view: callees' certified contracts become axioms for every proof below.
    let maps = linked_maps(records)?;
    let view = maps.as_ref().map(|(r, b)| nl_validator::LinkedView::new(r, b, solver));
    if let (Some(v), Some(b)) = (&view, &body_ast) {
        nl_validator::set_callee_contracts(v.contracts_for_record(&value, b));
        nl_validator::set_callee_refusals(v.refusals_for(b));
    }
    // The view that can compute THIS record's own contract (the self-contract rung below): the
    // linked one, else a one-record view of the record and body in hand.
    let own_maps: Option<(std::collections::HashMap<String, serde_json::Value>, std::collections::HashMap<String, serde_json::Value>)> = match (&maps, &body_ast) {
        (None, Some(b)) => {
            let h = value.get("hash").and_then(|h| h.as_str()).unwrap_or_default().to_string();
            let bh = value.get("body_hash").and_then(|h| h.as_str()).unwrap_or_default().to_string();
            Some(([(h, value.clone())].into_iter().collect(), [(bh, b.clone())].into_iter().collect()))
        }
        _ => None,
    };
    let own_view = own_maps.as_ref().map(|(r, b)| nl_validator::LinkedView::new(r, b, solver));
    let contract_view = view.as_ref().or(own_view.as_ref());
    nl_validator::set_self_type(value.pointer("/signature/type").cloned());
    // The body's measure over the linked view — the measured descent (a callee of several positions,
    // smaller by another callee's post) is visible only there — for the induction rungs below.
    if let (Some(v), Some(b)) = (contract_view, &body_ast) {
        nl_validator::set_self_measure(v.self_measure(b, &nl_validator::nat_param_positions(&value)));
    }
    let props = value.get("properties").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if props.is_empty() {
        println!("no properties to prove");
        return Ok(());
    }
    // The float-domain guard (GW5): the fragment's arithmetic is Int — proving a float-typed
    // record's law over Int semantics would be unsound (associativity is the classic divergence).
    if let Some(ty) = value.pointer("/signature/type") {
        if nl_validator::type_mentions_float(ty) {
            for prop in &props {
                let name = prop.get("name").and_then(|v| v.as_str()).unwrap_or("<unnamed>");
                println!("{name}: UNSUPPORTED  float domain (the proof fragment is Int/Bool/String; IEEE float laws would be mis-proved over Int)");
            }
            return Ok(());
        }
    }
    if let Some(dir) = smt_out {
        std::fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("creating {}: {e}", dir.display()))?;
    }
    let mut refuted = Vec::new();
    let mut no_solver = false;
    for (i, prop) in props.iter().enumerate() {
        let name = prop.get("name").and_then(|v| v.as_str()).unwrap_or("<unnamed>").to_string();
        let expr = prop.get("expr").ok_or_else(|| anyhow::anyhow!("property `{name}` missing `expr`"))?;
        let safe: String = name.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
        let write_cert = |suffix: &str, smt: &str| -> Result<()> {
            if let Some(dir) = smt_out {
                let path = dir.join(format!("{i:02}-{safe}{suffix}.smt2"));
                std::fs::write(&path, smt).map_err(|e| anyhow::anyhow!("writing {}: {e}", path.display()))?;
            }
            Ok(())
        };
        // A certificate the Euclidean rung closed: the lemma(s) it rests on and, stepwise, the
        // premise queries, written beside it so the proof re-checks end to end.
        let write_euclid = |write_cert: &dyn Fn(&str, &str) -> Result<()>, c: &nl_validator::Certificate| -> Result<()> {
            if c.euclid {
                write_cert(".lemma-euclid", nl_validator::euclid::LEMMA_SMT)?;
                write_cert(".lemma-euclid-pos", nl_validator::euclid::LEMMA_SMT_POS)?;
                write_cert(".lemma-euclid-neg", nl_validator::euclid::LEMMA_SMT_NEG)?;
            }
            if c.smt.contains(";; the divisibility rung") {
                write_cert(".lemma-euclid", nl_validator::euclid::LEMMA_SMT)?;
                write_cert(".lemma-euclid-pos", nl_validator::euclid::LEMMA_SMT_POS)?;
                write_cert(".lemma-euclid-neg", nl_validator::euclid::LEMMA_SMT_NEG)?;
                write_cert(".lemma-div-trans", nl_validator::euclid::DIV_TRANS_SMT)?;
                write_cert(".lemma-div-antisym", nl_validator::euclid::DIV_ANTISYM_SMT)?;
                write_cert(".lemma-div-scale", nl_validator::euclid::DIV_SCALE_SMT)?;
                write_cert(".lemma-div-bound", nl_validator::euclid::DIV_BOUND_SMT)?;
            }
            if c.smt.contains(nl_validator::gauss::MARKER) {
                write_cert(".lemma-exact-identity", nl_validator::gauss::LEMMA_IDENTITY_SMT)?;
                write_cert(".lemma-exact-zero", nl_validator::gauss::LEMMA_ZERO_SMT)?;
                write_cert(".lemma-exact-closure", nl_validator::gauss::LEMMA_CLOSURE_SMT)?;
                if let Some(steps) = &c.steps {
                    write_cert(".exact-steps", steps)?;
                }
            } else if let Some(steps) = &c.steps {
                write_cert(".euclid-steps", steps)?;
                write_cert(".lemma-mod-idem", nl_validator::euclid::IDEM_SMT)?;
            }
            Ok(())
        };

        let (outcome, cert) = nl_validator::prove_property_in_domain(
            expr,
            body_ast.as_ref(),
            &nl_validator::nat_param_positions(&value),
            solver,
        );
        if let Some(cert) = &cert {
            write_cert("", &cert.smt)?;
            write_euclid(&write_cert, cert)?;
        }
        // First-order SMT can't reach list/recursion laws — fall back to structural induction
        // (with auxiliary-lemma discovery for laws a single unfold + IH can't close).
        let label = if matches!(outcome, ProofOutcome::Unsupported(_)) {
            use nl_validator::InductionOutcome;
            // Catalog lemma discovery, then theory exploration when the catalog can't close it.
            let (iout, icert) = nl_validator::prove_by_induction_with_exploration(
                expr,
                body_ast.as_ref(),
                solver,
                nl_validator::DEFAULT_LEMMA_DEPTH,
            );
            if let Some(c) = &icert {
                write_cert(".base", &c.base)?;
                write_cert(".step", &c.step)?;
                // Each discovered lemma's own discharge, so the proof tree re-checks end to end.
                for lem in &c.lemmas {
                    write_cert(&format!(".lemma-{}.base", lem.name), &lem.base)?;
                    write_cert(&format!(".lemma-{}.step", lem.name), &lem.step)?;
                }
            }
            match iout {
                InductionOutcome::Proved => {
                    let v = icert.as_ref().map(|c| c.var.as_str()).unwrap_or("?");
                    format!("PROVED       by structural induction on `{v}` (base + step both unsat)")
                }
                InductionOutcome::ProvedWithLemmas(lemmas) => {
                    let v = icert.as_ref().map(|c| c.var.as_str()).unwrap_or("?");
                    format!(
                        "PROVED       by structural induction on `{v}` using lemmas: {}",
                        lemmas.join(", ")
                    )
                }
                // The structural backend inducts on the leading list variable. A law whose recursion
                // measures elsewhere (`pad_to` counts `n` down while consing) is the measure-induction
                // rung's — which lowers lists — so that rung gets its turn before UNKNOWN is final.
                out @ (InductionOutcome::Failed(_) | InductionOutcome::Unknown) => {
                    let nats = nl_validator::nat_param_positions(&value);
                    let (nout, ncert, measure) =
                        nl_validator::prove_by_numeric_induction(expr, body_ast.as_ref(), &nats, solver);
                    if let Some(c) = &ncert {
                        write_cert(".induction", &c.smt)?;
                        write_euclid(&write_cert, c)?;
                    }
                    match (nout, out) {
                        (ProofOutcome::Proved, _) => format!(
                            "PROVED       by induction on `{}` (strong induction over the measure; unsat){}",
                            measure.as_deref().unwrap_or("?"),
                            euclid_note(ncert.as_ref())
                        ),
                        (_, InductionOutcome::Failed(why)) => format!("NOT-PROVED   induction did not close: {why}"),
                        _ => "UNKNOWN      induction step needs a lemma we lack (solver undecided)".to_string(),
                    }
                }
                InductionOutcome::NoSolver => {
                    no_solver = true;
                    format!("NO-SOLVER    `{solver}` not found; obligations emitted, re-check elsewhere")
                }
                // Neither list engine applies: a law about a RECURSIVE function over the integers
                // gets the numeric rung — strong induction over the body's own measure.
                InductionOutcome::Unsupported(why_s) => {
                    let nats = nl_validator::nat_param_positions(&value);
                    let (nout, ncert, measure) =
                        nl_validator::prove_by_numeric_induction(expr, body_ast.as_ref(), &nats, solver);
                    if let Some(c) = &ncert {
                        write_cert(".induction", &c.smt)?;
                        write_euclid(&write_cert, c)?;
                    }
                    match nout {
                        ProofOutcome::Proved => format!(
                            "PROVED       by numeric induction on `{}` (strong induction over the measure; unsat){}",
                            measure.as_deref().unwrap_or("?"),
                            euclid_note(ncert.as_ref())
                        ),
                        ProofOutcome::Unknown => format!(
                            "UNKNOWN      numeric induction on `{}` did not close (the step needs a lemma, or the arithmetic is nonlinear)",
                            measure.as_deref().unwrap_or("?")
                        ),
                        ProofOutcome::NoSolver => {
                            no_solver = true;
                            format!("NO-SOLVER    `{solver}` not found; induction obligation emitted, re-check elsewhere")
                        }
                        // No engine applies: for a recursive body BOTH induction rungs' reasons are
                        // the specific ones (a list recursion's refusal lives in the structural one —
                        // reporting the numeric reason alone hid a lowering gap for a whole module);
                        // otherwise the first-order reason (the more general one).
                        ProofOutcome::Unsupported(why_n) => match &outcome {
                            ProofOutcome::Unsupported(why) if why.contains("body is recursive") => {
                                format!("UNSUPPORTED  recursive body — structural induction: {why_s}; numeric induction: {why_n}")
                            }
                            ProofOutcome::Unsupported(why) => format!("UNSUPPORTED  {why}"),
                            _ => "UNSUPPORTED".to_string(),
                        },
                        _ => match &outcome {
                            ProofOutcome::Unsupported(why) => format!("UNSUPPORTED  {why}"),
                            _ => "UNSUPPORTED".to_string(),
                        },
                    }
                }
            }
        } else {
            match &outcome {
                ProofOutcome::Proved => format!("PROVED       holds for all inputs (unsat negation){}", euclid_note(cert.as_ref())),
                ProofOutcome::Refuted(model) => {
                    refuted.push(name.clone());
                    format!("REFUTED      counterexample: {}", if model.is_empty() { "(model)" } else { model })
                }
                ProofOutcome::Unknown => "UNKNOWN      solver could not decide".to_string(),
                ProofOutcome::NoSolver => {
                    no_solver = true;
                    format!("NO-SOLVER    `{solver}` not found; certificate emitted, re-check elsewhere")
                }
                ProofOutcome::Unsupported(why) => format!("UNSUPPORTED  {why}"),
            }
        };
        // The last rung: a law outside every induction principle may follow from facts already
        // PROVED about the function — its certified contract (posts + laws, re-derived by the
        // linked view), with `self` uninterpreted and the contract instantiated at the law's
        // applications (`isqrt(n·n) = n` from the floor bounds). The record's own address names it;
        // without `--records` the view is the record and body in hand.
        let label = if label.starts_with("PROVED") {
            label
        } else {
            let own = value.get("hash").and_then(|h| h.as_str()).map(String::from);
            let contract = match (&own, contract_view.as_ref()) {
                (Some(h), Some(v)) => v.contract(h),
                _ => None,
            };
            match (own, contract) {
                (Some(h), Some(c)) => {
                    let nats = nl_validator::nat_param_positions(&value);
                    // Never the law under proof itself: the view's phase 3 may have proved it from
                    // the contract already, and a certificate that assumes its own goal is no proof.
                    let mut c = c;
                    c.laws.retain(|l| l != expr);
                    let (sout, scert) = nl_validator::prove_from_self_contract(expr, &h, c.clone(), &nats, solver);
                    if let Some(c) = &scert {
                        write_cert(".contract", &c.smt)?;
                        write_euclid(&write_cert, c)?;
                    }
                    match sout {
                        ProofOutcome::Proved => format!(
                            "PROVED       from self's certified contract (its proved postconditions and laws, instantiated at the law's applications; unsat){}",
                            euclid_note(scert.as_ref())
                        ),
                        // By induction over the same facts: the law assumed at every smaller value
                        // of a nat variable (`binomial`'s symmetry from `pascal`).
                        _ => {
                            let (iout, icert, v) = nl_validator::prove_from_self_contract_by_induction(expr, &h, c, &nats, solver);
                            if let Some(c) = &icert {
                                write_cert(".contract-induction", &c.smt)?;
                            }
                            match iout {
                                ProofOutcome::Proved => format!(
                                    "PROVED       by induction on `{}` from self's certified contract (its other proved laws; unsat)",
                                    v.as_deref().unwrap_or("?")
                                ),
                                _ => label,
                            }
                        }
                    }
                }
                _ => label,
            }
        };
        // And through the callees' DEFINITIONS: a non-recursive law whose truth is an induction
        // inside a callee (`from_digits(b, digits(b, n)) = n` on `n`, through `digits`' recursion).
        let label = match (label.starts_with("PROVED"), contract_view.as_ref(), body_ast.as_ref()) {
            (false, Some(v), Some(b)) => {
                let nats = nl_validator::nat_param_positions(&value);
                let def = |t: &str| v.callee_def(t);
                let (cout, ccert, m) = nl_validator::prove_by_callee_induction(expr, b, &nats, &def, solver);
                if let Some(c) = &ccert {
                    write_cert(".callee-induction", &c.smt)?;
                    write_euclid(&write_cert, c)?;
                }
                match cout {
                    ProofOutcome::Proved => format!(
                        "PROVED       by induction through the callees' definitions, on `{}` (unsat){}",
                        m.as_deref().unwrap_or("?"),
                        euclid_note(ccert.as_ref())
                    ),
                    _ => label,
                }
            }
            _ => label,
        };
        // And a law about a RECURSIVE body re-read as a checker law over the record's own address:
        // `mod_pow(b, e, m) == pow_mod_naive(b, e, m)` inducts through both definitions.
        let label = match (label.starts_with("PROVED"), contract_view.as_ref(), body_ast.as_ref()) {
            (false, Some(v), Some(b)) => {
                let own = value.get("hash").and_then(|h| h.as_str()).map(String::from);
                match own.and_then(|h| v.contract(&h)) {
                    Some(c) => {
                        let nats = nl_validator::nat_param_positions(&value);
                        let def = |t: &str| v.callee_def(t);
                        let started = std::time::Instant::now();
                        let (dout, dcert, m) = nl_validator::prove_self_law_through_definitions(expr, b, c, &nats, &def, solver);
                        if std::env::var("NL_DERIVED_DEBUG").is_ok_and(|v| v == "1") {
                            eprintln!("[self-definition] {name}: {dout:?} on {m:?} in {:.1} s", started.elapsed().as_secs_f64());
                        }
                        if let Some(c) = &dcert {
                            write_cert(".self-definition", &c.smt)?;
                            write_euclid(&write_cert, c)?;
                        }
                        match dout {
                            ProofOutcome::Proved => format!(
                                "PROVED       by induction through its own and the callees' definitions, on `{}` (unsat){}",
                                m.as_deref().unwrap_or("?"),
                                euclid_note(dcert.as_ref())
                            ),
                            _ => label,
                        }
                    }
                    None => label,
                }
            }
            _ => label,
        };
        // And measure induction with the function's OWN certified facts at the instantiated
        // points — its proved postconditions and other proved laws, as the linked view re-derives
        // them: a step that needs a proved fact about `self` (`gcd` divides both of its arguments
        // only because `gcd ≥ 1` is certified; without it the deepest, unconstrained application
        // can be 0 and `mod` by it says nothing). Installed for this one retry, after the view has
        // computed the contract — never while it does.
        let label = match (label.starts_with("PROVED"), body_ast.as_ref()) {
            (false, Some(b)) => {
                let own = value.get("hash").and_then(|h| h.as_str()).map(String::from);
                let contract = match (&own, contract_view.as_ref()) {
                    (Some(h), Some(v)) => v.contract(h),
                    _ => None,
                };
                match contract {
                    Some(mut c) if !c.posts.is_empty() || !c.laws.is_empty() => {
                        c.laws.retain(|l| l != expr); // never the law under proof (see above)
                        let nats = nl_validator::nat_param_positions(&value);
                        let prev = nl_validator::set_self_facts(Some(c));
                        let (nout, ncert, measure) = nl_validator::prove_by_numeric_induction(expr, Some(b), &nats, solver);
                        nl_validator::set_self_facts(prev);
                        if let Some(c) = &ncert {
                            write_cert(".induction-self", &c.smt)?;
                            write_euclid(&write_cert, c)?;
                        }
                        match nout {
                            ProofOutcome::Proved => format!(
                                "PROVED       by numeric induction on `{}` (strong induction over the measure; unsat){}",
                                measure.as_deref().unwrap_or("?"),
                                euclid_note(ncert.as_ref())
                            ),
                            _ => label,
                        }
                    }
                    _ => label,
                }
            }
            _ => label,
        };
        println!("{name}: {label}");
    }
    if !refuted.is_empty() {
        Err(anyhow::anyhow!("properties refuted by SMT counterexample: {}", refuted.join(", ")))
    } else if no_solver {
        Err(anyhow::anyhow!("no SMT solver available — obligations emitted but not discharged"))
    } else {
        Ok(())
    }
}

fn cmd_equiv(body_f: &PathBuf, body_g: &PathBuf, solver: &str) -> Result<()> {
    use nl_validator::EquivVerdict;
    let f = nl_validator::read_json(body_f)?;
    let g = nl_validator::read_json(body_g)?;
    match nl_validator::prove_equivalent(&f, &g, solver) {
        EquivVerdict::Equivalent(lemmas) => {
            if lemmas.is_empty() {
                println!("EQUIVALENT   f ≡ g for all inputs (unsat negation)");
            } else {
                println!("EQUIVALENT   f ≡ g, using lemmas: {}", lemmas.join(", "));
            }
            Ok(())
        }
        EquivVerdict::EquivalentByNormalization => {
            println!("EQUIVALENT   f ≡ g (identical canonical normal form; no solver needed)");
            Ok(())
        }
        EquivVerdict::Distinct(model) => {
            Err(anyhow::anyhow!("DISTINCT     counterexample: {}", if model.is_empty() { "(model)".into() } else { model }))
        }
        EquivVerdict::Unknown => {
            println!("UNKNOWN      could not decide equivalence");
            Ok(())
        }
        EquivVerdict::Unsupported(why) => {
            println!("UNSUPPORTED  {why}");
            Ok(())
        }
        EquivVerdict::NoSolver => Err(anyhow::anyhow!("NO-SOLVER    `{solver}` not found")),
    }
}

fn cmd_normalize(body: &PathBuf, hash: bool) -> Result<()> {
    let b = nl_validator::read_json(body)?;
    let nf = nl_validator::normalize(&b);
    if hash {
        let h = nl_validator::hash_artifact_with_kind(&nf, nl_validator::ArtifactKind::BodyExpression)?;
        println!("{h}");
    } else {
        println!("{}", serde_json::to_string_pretty(&nf)?);
    }
    Ok(())
}

fn cmd_compose(records: &[PathBuf]) -> Result<()> {
    let recs = records.iter().map(|p| nl_validator::read_json(p)).collect::<Result<Vec<_>>>()?;
    let m = nl_validator::compose(&recs);
    let ty = |t: &Option<serde_json::Value>| t.as_ref().map(|v| v.to_string()).unwrap_or_else(|| "?".into());
    if m.composable {
        println!("COMPOSABLE   {}", m.reason);
        // The composite is `(primary, aux…) -> output`; show the auxiliary inputs from multi-arg stages.
        let inputs = if m.extra_input_types.is_empty() {
            ty(&m.input_type)
        } else {
            let mut parts = vec![ty(&m.input_type)];
            parts.extend(m.extra_input_types.iter().map(|t| t.to_string()));
            format!("({})", parts.join(", "))
        };
        println!("  type        {} -> {}", inputs, ty(&m.output_type));
        println!("  effects     {:?}", m.effects);
        println!("  capabilities {:?}", m.capabilities);
        println!("  terminates  {}", m.terminates);
        println!("  complexity  {}", m.complexity);
        println!("  cost-basis  {}", m.complexity_basis);
        Ok(())
    } else {
        Err(anyhow::anyhow!("NOT-COMPOSABLE  {}", m.reason))
    }
}

/// Read a function's ARITY from the `type` field of a commons summary (`?include=summary`), for the
/// arity prune in [`cmd_assemble`]. The node stores `type_str` as the raw v0.1 surface string, or the
/// JSON-serialized v0.2 structured type. We read the structured form reliably (`params.len()`); a
/// non-`fn` structured type is a value (arity 0). Anything we can't confidently parse — including v0.1
/// surface strings — returns `None`, which the caller treats as "keep" (never prune on doubt).
fn type_arity(type_str: &str) -> Option<usize> {
    let mut j: serde_json::Value = serde_json::from_str(type_str).ok()?;
    // A polymorphic type is `forall`-wrapped around the function — unwrap so the arity is still read
    // (otherwise every generic candidate falls through to keep-on-doubt and dodges the prune).
    if j.get("kind").and_then(|k| k.as_str()) == Some("forall") {
        j = match j.get("body") {
            Some(b) => b.clone(),
            None => return None,
        };
    }
    match j.get("kind").and_then(|k| k.as_str()) {
        Some("fn") => j.get("params").and_then(|p| p.as_array()).map(|a| a.len()),
        // A structured type that isn't a function is a plain value — arity 0, never a usable stage.
        Some(_) => Some(0),
        None => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_assemble(
    records_dir: Option<&Path>,
    node: Option<&str>,
    intents: &[String],
    limit: usize,
    goal: &Path,
    max_stages: usize,
    require_certified: bool,
    solver: &str,
    emit: Option<&Path>,
    publish: bool,
) -> Result<()> {
    if publish && node.is_none() {
        return Err(anyhow::anyhow!("--publish requires --node (the node to publish the composite back to)"));
    }
    // Parse the goal FIRST — its argument shape bounds which candidates can ever be a pipeline stage,
    // which lets the live-node fetch prune before paying for per-record + per-body round-trips.
    let goal_v = nl_validator::read_json(goal)?;
    // Each example's `input` is either a single value-AST (a 1-argument goal) or an array of
    // value-ASTs `[primary, aux…]` (a multi-argument goal — the primary is threaded, the rest are
    // the auxiliary pool multi-arg stages draw from).
    let examples: Vec<(Vec<serde_json::Value>, serde_json::Value)> = goal_v
        .get("examples")
        .and_then(|e| e.as_array())
        .ok_or_else(|| anyhow::anyhow!("goal must have an `examples` array"))?
        .iter()
        .map(|ex| {
            let input = ex.get("input").ok_or_else(|| anyhow::anyhow!("example missing `input`"))?;
            let args: Vec<serde_json::Value> = match input {
                serde_json::Value::Array(a) => a.clone(),
                other => vec![other.clone()],
            };
            let output = ex.get("output").cloned().ok_or_else(|| anyhow::anyhow!("example missing `output`"))?;
            Ok((args, output))
        })
        .collect::<Result<_>>()?;
    // A pipeline stage consumes the running value (1) plus (arity−1) auxiliaries drawn from the goal's
    // aux pool, so any usable stage has 1 ≤ arity ≤ aux_count+1. This ceiling is a SOUND prune: an
    // arity-0 (nothing to thread) or over-arity (not enough auxiliaries) function can never appear,
    // whatever the search does.
    let max_usable_arity = examples.iter().map(|(a, _)| a.len().saturating_sub(1)).max().unwrap_or(0) + 1;

    // The commons view: a local directory, or a live node's candidate set (queried by filter,
    // fetched by content-address, every artifact re-hashed locally — the store stays untrusted).
    let (records, bodies) = match (records_dir, node) {
        (Some(dir), None) => (nl_validator::build_record_map(dir)?, nl_validator::build_link_map(dir)?),
        (None, Some(url)) => {
            // REUSE PRE-PASS (gcp-sdk-poc open question 3's loop face): before searching for a
            // pipeline, ask the node for functions already SHAPED like the goal end-to-end — the
            // goal's argument and output sorts as a `type_pattern`, so specificity travels in the
            // query and a previously published assembly is on the capped page even when the broad
            // enumeration below would trim it (the GitHub-scale lesson, applied to assembly).
            // A statically pure + terminating candidate that reproduces EVERY goal example IS the
            // assembly, found rather than rebuilt: its existing address is the deliverable
            // (principle 2 — re-deriving would mint the identical artifact), so nothing is
            // assembled and nothing is published. The pattern narrows, it never decides — a miss
            // falls through to the ordinary search unchanged.
            let pat = nl_validator::discovery_type_pattern(&examples[0].0, Some(&examples[0].1));
            let reuse_filter = serde_json::json!({ "type_pattern": pat, "limit": limit });
            if let Ok(sums) = nl_validator::commons_client::query_summaries(url, &reuse_filter) {
                let hashes: Vec<String> = sums.iter()
                    .filter_map(|s| s.get("hash").and_then(|h| h.as_str()).map(String::from))
                    .collect();
                if !hashes.is_empty() {
                    if let Ok((recs, bods)) =
                        nl_validator::commons_client::maps_from_node_lenient(url, &hashes, hashes.len() * 8 + 64)
                    {
                        for h in &hashes {
                            let Some(rec) = recs.get(h) else { continue };
                            let Some(tier) = nl_validator::record_solves_goal(rec, &recs, &bods, &examples)
                            else {
                                continue;
                            };
                            if require_certified {
                                let Some(body) = rec.pointer("/body_hash").and_then(|b| b.as_str())
                                    .and_then(|bh| bods.get(bh)) else { continue };
                                if !nl_validator::certify_record(rec, body, &recs, solver).certified {
                                    continue;
                                }
                            }
                            let name = rec.pointer("/name_hints/0").and_then(|n| n.as_str()).unwrap_or("fn");
                            println!("REUSED       {name}  {h}");
                            println!("  type        {}", rec.pointer("/signature/type").map(|t| t.to_string()).unwrap_or_default());
                            match tier {
                                nl_validator::GoalMatch::Executed => println!(
                                    "  examples    {}/{} verified by EXECUTION on the goal's arguments",
                                    examples.len(), examples.len()),
                                // Finding 10 (evolution/gcp-sdk-poc): the tier that admits an
                                // EFFECTFUL record — no effect was performed; the goal matched
                                // the record's recorded worked examples, each verified by
                                // offline replay of its trace. Honest scope rides in the label.
                                nl_validator::GoalMatch::Replayed => println!(
                                    "  examples    {}/{} matched by REPLAYED OBSERVATION — the publisher's recorded evidence, verified offline; no effect performed (testimony, priced by your trust policy)",
                                    examples.len(), examples.len()),
                            }
                            if require_certified {
                                println!("  certified   true (re-certified locally)");
                            }
                            println!("  the goal is already solved by a published record — nothing assembled, nothing published (the address is the deliverable)");
                            return Ok(());
                        }
                    }
                }
            }
            // Function records carry no `kind` column, but every one has a `terminates` field
            // (values `always`/`conditional`/`unknown`) that non-function artifacts lack — so this
            // enumerates exactly the commons's functions (v0.1 string-typed and v0.2 structured
            // alike, where a `type_contains` filter would miss the structured ones).
            let mut filter = serde_json::json!({
                "terminates": ["always", "conditional", "unknown"], "limit": limit });
            if !intents.is_empty() {
                filter["intent_tags"] = serde_json::json!({ "any": intents });
            }
            // Summary-first discovery: one `?include=summary` round-trip reads every candidate's
            // signature, then the arity ceiling prunes the unusable ones BEFORE the expensive
            // per-record + per-body fetch. Keep-on-doubt — a candidate whose arity we can't read from
            // its summary stays in, so the prune only ever removes provably-unusable functions.
            let summaries = nl_validator::commons_client::query_summaries(url, &filter)?;
            if summaries.is_empty() {
                return Err(anyhow::anyhow!("the node returned no candidate functions for the filter"));
            }
            let mut viable: Vec<String> = Vec::new();
            let mut pruned = 0usize;
            for s in &summaries {
                let Some(hash) = s.get("hash").and_then(|h| h.as_str()) else { continue };
                let keep = match s.get("type").and_then(|t| t.as_str()).and_then(type_arity) {
                    Some(a) => a >= 1 && a <= max_usable_arity,
                    None => true, // unreadable arity ⇒ keep, never prune on doubt
                };
                if keep { viable.push(hash.to_string()); } else { pruned += 1; }
            }
            if viable.is_empty() {
                return Err(anyhow::anyhow!(
                    "no candidate has a usable arity (1..={max_usable_arity}) for this goal (pruned all {} summaries)",
                    summaries.len()));
            }
            eprintln!(
                "discovered {} candidate(s); arity-pruned {} (unusable at arity 1..={}), fetching {} by content-address…",
                summaries.len(), pruned, max_usable_arity, viable.len());
            // Seed the reference-closure walk with the surviving candidates, fetching each record AND
            // its body, every one hash-verified locally. Lenient: a function whose body the node
            // doesn't serve is skipped, not fatal — it just isn't a candidate.
            nl_validator::commons_client::maps_from_node_lenient(url, &viable, viable.len() * 8 + 64)?
        }
        (Some(_), Some(_)) => return Err(anyhow::anyhow!("supply exactly one of --records / --node")),
        (None, None) => return Err(anyhow::anyhow!("supply one of --records / --node")),
    };

    let assembled = nl_validator::assemble(&records, &bodies, &examples, max_stages, require_certified, solver)?;
    let Some(a) = assembled else {
        return Err(anyhow::anyhow!(
            "NO PIPELINE  no composition of ≤{max_stages} commons functions reproduces the {} example(s)",
            examples.len()
        ));
    };

    let pipeline = if a.stages.is_empty() {
        "(identity — the goal's input already equals its output)".to_string()
    } else {
        a.stages.iter().map(|s| s.name.clone()).collect::<Vec<_>>().join(" → ")
    };
    println!("ASSEMBLED    {}", pipeline);
    for (i, s) in a.stages.iter().enumerate() {
        println!("  stage {}     {}  {}", i + 1, s.name, s.hash);
    }
    let ty = |t: &Option<serde_json::Value>| t.as_ref().map(|v| v.to_string()).unwrap_or_else(|| "?".into());
    let inputs = if a.composite.extra_input_types.is_empty() {
        ty(&a.composite.input_type)
    } else {
        let mut parts = vec![ty(&a.composite.input_type)];
        parts.extend(a.composite.extra_input_types.iter().map(|t| t.to_string()));
        format!("({})", parts.join(", "))
    };
    println!("  type        {} -> {}", inputs, ty(&a.composite.output_type));
    println!("  effects     {:?}", a.composite.effects);
    println!("  terminates  {}", a.composite.terminates);
    println!("  complexity  {}", a.composite.complexity);
    println!("  examples    {}/{} verified through the composite", a.examples_verified, examples.len());
    if require_certified {
        println!("  certified   {} (every stage certifies)", a.certified);
    }
    println!("  composite   {}", a.composite_record["hash"].as_str().unwrap_or("?"));
    // The composite's declared metadata re-proven against its (inlined, self-contained) body.
    let checks = a.composite_checks.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("  ");
    println!("  re-proven   {} against the inlined body  [{}]",
             if a.composite_certified { "CERTIFIED" } else { "NOT certified" }, checks);

    if let Some(dir) = emit {
        std::fs::create_dir_all(dir)?;
        let rh = a.composite_record["hash"].as_str().unwrap();
        std::fs::write(dir.join(format!("{rh}.json")), serde_json::to_string_pretty(&a.composite_record)?)?;
        let bh = a.composite_record["body_hash"].as_str().unwrap();
        std::fs::write(dir.join(format!("{bh}.json")), serde_json::to_string_pretty(&a.composite_body)?)?;
        println!("  emitted     {} + {} -> {}", rh, bh, dir.display());
    }

    // Close the loop: publish the assembled composite (its self-contained inlined body first, so the
    // record's body_hash resolves, then the record) back to the node's verify-then-store gate.
    if publish {
        let url = node.expect("--publish requires --node");
        nl_validator::commons_client::publish_artifact(url, &a.composite_body)?;
        nl_validator::commons_client::publish_artifact(url, &a.composite_record)?;
        println!("  published   composite record + body to {url}  (now discoverable + assemble-able)");
    }
    Ok(())
}

fn cmd_cluster(records: &PathBuf, solver: &str) -> Result<()> {
    let classes = nl_validator::cluster_dir(records, solver)?;
    let multi: Vec<&Vec<String>> = classes.iter().filter(|c| c.len() > 1).collect();
    if multi.is_empty() {
        println!("no equivalence classes found ({} function(s), all distinct)", classes.len());
    } else {
        for class in &multi {
            println!("class (canonical {}):", class[0]);
            for m in class.iter().skip(1) {
                println!("  ≡ {m}");
            }
        }
    }
    println!("{} class(es) over {} function(s)", classes.len(), classes.iter().map(|c| c.len()).sum::<usize>());
    Ok(())
}

fn cmd_verify_claim(assert: &str, records: Option<&PathBuf>, node: Option<&str>) -> Result<()> {
    // The assert is a local file, or — the third-party receiver's case — a bare `msg_…` address
    // fetched (and hash-verified) from the node.
    let assert = if assert.starts_with("msg_") {
        let url = node.ok_or_else(|| anyhow::anyhow!("a msg_… address needs --node to fetch from"))?;
        nl_validator::commons_client::fetch_artifact(url, assert)?
    } else {
        nl_validator::read_json(&PathBuf::from(assert))?
    };
    let link_map = match (records, node) {
        (Some(dir), None) => nl_validator::build_link_map(dir)?,
        (None, Some(url)) => {
            // Resolve everything the claim references from the node, hash-verified.
            let (_, link_map) = nl_validator::commons_client::maps_from_node(
                url,
                &nl_validator::commons_client::seed_addresses(&assert),
            )?;
            link_map
        }
        _ => anyhow::bail!("supply exactly one of --records / --node"),
    };
    let observed = assert.pointer("/body/claim/kind").and_then(|k| k.as_str()) == Some("observed");
    if nl_validator::verify_claim(&assert, link_map)? {
        if observed {
            println!("CONFIRMED  the claim replayed true against its recorded observations (the observations themselves are the signer's testimony)");
        } else {
            println!("CONFIRMED  the claim re-ran true against the commons");
        }
        Ok(())
    } else {
        Err(anyhow::anyhow!("REFUTED  the claim re-ran false"))
    }
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn cmd_assert_equivalent(
    f: &str,
    g: &str,
    records: Option<&PathBuf>,
    node: Option<&str>,
    seed: &str,
    solver: &str,
    timestamp: Option<&str>,
    domain: Option<&PathBuf>,
    out: Option<&Path>,
    publish: bool,
) -> Result<()> {
    if !f.starts_with("fn_") || !g.starts_with("fn_") {
        anyhow::bail!("--f/--g must be fn_… content-addresses");
    }
    if f == g {
        anyhow::bail!("--f and --g are the same address — hash equality already says they are the same function");
    }
    let link_map = match (records, node) {
        (Some(dir), None) => nl_validator::build_link_map(dir)?,
        (None, Some(url)) => {
            let (_, link_map) = nl_validator::commons_client::maps_from_node(url, &[f.to_string(), g.to_string()])?;
            link_map
        }
        _ => anyhow::bail!("supply exactly one of --records / --node"),
    };
    let bf = link_map.get(f).ok_or_else(|| anyhow::anyhow!("cannot resolve `{f}`'s body"))?;
    let bg = link_map.get(g).ok_or_else(|| anyhow::anyhow!("cannot resolve `{g}`'s body"))?;
    // Prove FIRST; only a closed proof gets signed. The claim is objective either way — any
    // receiver re-proves it via `verify-claim` — but an agent must not sign what it hasn't checked.
    // With `--domain`, prove — and sign — exactly the domain-qualified statement.
    let domain_json = domain.map(|p| nl_validator::read_json(p)).transpose()?;
    let verdict = match &domain_json {
        Some(d) => {
            let dom = nl_validator::parse_equiv_domain(d)
                .map_err(|why| anyhow::anyhow!("unsupported --domain: {why}"))?;
            nl_validator::prove_equivalent_on(bf, bg, &dom, solver)
        }
        None => nl_validator::prove_equivalent(bf, bg, solver),
    };
    let method = match verdict {
        nl_validator::EquivVerdict::EquivalentByNormalization => "normal-form",
        nl_validator::EquivVerdict::Equivalent(lemmas) => {
            if !lemmas.is_empty() {
                eprintln!("proved with auxiliary lemma(s): {}", lemmas.join(", "));
            }
            "induction"
        }
        nl_validator::EquivVerdict::Distinct(model) => {
            anyhow::bail!("DISTINCT   counterexample: {model} — refusing to sign a false claim")
        }
        nl_validator::EquivVerdict::Unknown => anyhow::bail!("UNKNOWN    the prover could not close the equivalence — nothing signed"),
        nl_validator::EquivVerdict::Unsupported(why) => anyhow::bail!("UNSUPPORTED  {why} — nothing signed"),
        nl_validator::EquivVerdict::NoSolver => anyhow::bail!("NO-SOLVER  `{solver}` not found (and the normal forms differ)"),
    };
    let key = nl_validator::signing_key_from_seed(seed);
    let to = nl_validator::did_nova_from_pubkey(&key.verifying_key());
    let assert = nl_validator::build_equivalence_assert(f, g, method, domain_json.as_ref(), &to, timestamp, &key)?;
    let addr = assert.get("hash").and_then(|h| h.as_str()).unwrap_or("").to_string();
    match &domain_json {
        Some(_) => println!("EQUIVALENT ON THE STATED DOMAIN proved by {method}; signed assert {addr}"),
        None => println!("EQUIVALENT proved by {method}; signed assert {addr}"),
    }
    let pretty = serde_json::to_string_pretty(&assert)?;
    match out {
        Some(p) => {
            std::fs::write(p, format!("{pretty}\n")).map_err(|e| anyhow::anyhow!("writing {}: {e}", p.display()))?;
            eprintln!("written to {}", p.display());
        }
        None => println!("{pretty}"),
    }
    if publish {
        let resp = nl_validator::commons_client::publish_artifact(node.expect("--publish requires --node"), &assert)?;
        println!("published  {addr} -> node accepted ({})",
                 resp.get("status").and_then(|s| s.as_str()).unwrap_or("stored"));
    }
    Ok(())
}

/// Load JSON messages from a list of paths (each a `.json` file or a directory of them). When
/// `kind_filter` is `Some(k)`, only messages whose `kind` is `k` are kept; `None` keeps all. Directory
/// entries are read in sorted order for determinism.
fn load_json_messages(paths: &[PathBuf], kind_filter: Option<&str>) -> Result<Vec<serde_json::Value>> {
    let mut out = Vec::new();
    for path in paths {
        let mut consider = |p: &Path| -> Result<()> {
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                return Ok(());
            }
            let v = nl_validator::read_json(&p.to_path_buf())?;
            let keep = kind_filter.is_none_or(|k| v.get("kind").and_then(|x| x.as_str()) == Some(k));
            if keep {
                out.push(v);
            }
            Ok(())
        };
        if path.is_dir() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
                .map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .collect();
            entries.sort();
            for p in entries {
                consider(&p)?;
            }
        } else {
            consider(path)?;
        }
    }
    Ok(out)
}

fn cmd_verify_delegation(
    capability: &str,
    grantee: &str,
    roots: &[String],
    delegations: &[PathBuf],
    at: Option<&str>,
) -> Result<()> {
    use std::collections::BTreeSet;
    let tokens = load_json_messages(delegations, Some("delegate"))?;
    let roots: BTreeSet<String> = roots.iter().cloned().collect();
    let verdict = nl_validator::verify_delegation_chain(capability, grantee, &tokens, &roots, at);
    if verdict.authorized {
        println!("AUTHORIZED  {}", verdict.reason);
        for (i, link) in verdict.chain.iter().enumerate() {
            let to = link.grantee.as_deref().unwrap_or("<bearer>");
            println!("  [{i}] {} --({})--> {}", link.granter, link.capability, to);
        }
        if !verdict.conditions.is_empty() {
            println!("  conditions (enforce in policy): {}", verdict.conditions.join("; "));
        }
        Ok(())
    } else {
        Err(anyhow::anyhow!("UNAUTHORIZED  {}", verdict.reason))
    }
}

fn cmd_evaluate_trust(
    policy: &PathBuf,
    attestations: &[PathBuf],
    subject: &str,
    domain: Option<&str>,
    at: Option<&str>,
) -> Result<()> {
    let policy = nl_validator::Policy::from_json(&nl_validator::read_json(policy)?)?;
    let messages = load_json_messages(attestations, None)?; // asserts + retracts
    let graph = nl_validator::AttestationGraph::from_messages(&messages, at);
    let verdict = policy.evaluate_trust(&graph, subject, domain, at);
    let scope = domain.map(|d| format!(" for domain `{d}`")).unwrap_or_default();
    if verdict.trusted {
        println!("TRUSTED      `{subject}`{scope}: {}", verdict.reason);
        Ok(())
    } else {
        Err(anyhow::anyhow!("UNTRUSTED    `{subject}`{scope}: {}", verdict.reason))
    }
}

fn cmd_certified(
    policy: &PathBuf,
    attestations: &[PathBuf],
    subject: &str,
    domain: Option<&str>,
    at: Option<&str>,
) -> Result<()> {
    let policy = nl_validator::Policy::from_json(&nl_validator::read_json(policy)?)?;
    let messages = load_json_messages(attestations, None)?; // certifications + eval attestations + attestations + retracts
    let graph = nl_validator::AttestationGraph::from_messages(&messages, at);
    // A `wgt_…` subject asks the weights question (signed eval attestations, `attests-eval` edges);
    // anything else asks the function question (signed certifications, `certifies` edges).
    let verdict = if subject.starts_with("wgt_") {
        policy.eval_attestation_verdict(&graph, subject, domain, at)
    } else {
        policy.certification_verdict(&graph, subject, domain, at)
    };
    if verdict.certified {
        println!("CERTIFIED    `{subject}`: {}", verdict.reason);
        for c in &verdict.trusted_certifiers {
            println!("  certifier: {c}");
        }
        Ok(())
    } else {
        Err(anyhow::anyhow!("UNCERTIFIED  `{subject}`: {}", verdict.reason))
    }
}

fn cmd_authorize(
    policy: &PathBuf,
    capability: &str,
    grantee: &str,
    delegations: &[PathBuf],
    at: Option<&str>,
) -> Result<()> {
    let policy = nl_validator::Policy::from_json(&nl_validator::read_json(policy)?)?;
    let tokens = load_json_messages(delegations, Some("delegate"))?;
    let verdict = policy.authorize_capability(capability, grantee, &tokens, at);
    if verdict.authorized {
        println!("AUTHORIZED  {}", verdict.reason);
        Ok(())
    } else {
        Err(anyhow::anyhow!("UNAUTHORIZED  {}", verdict.reason))
    }
}

/// Materialize the commons view for the loop: from a local directory, or from a live node by
/// querying each intent for candidate `fn_…` addresses and walking their hash-verified reference
/// closure ([`nl_validator::commons_client::maps_from_node`]). The third value is the node's
/// match order — publication order (the query pages by the node's row id) — which the loop uses
/// only to break a tie between candidates it otherwise scores equal; empty for a local directory.
#[allow(clippy::type_complexity)]
fn commons_view(
    records: Option<&PathBuf>,
    node: Option<&str>,
    intents: &[String],
    type_pattern: Option<&serde_json::Value>,
) -> Result<(
    std::collections::HashMap<String, serde_json::Value>,
    std::collections::HashMap<String, serde_json::Value>,
    Vec<String>,
)> {
    match (records, node) {
        (Some(dir), None) => Ok((nl_validator::build_link_map(dir)?, nl_validator::build_record_map(dir)?, Vec::new())),
        (None, Some(url)) => {
            let mut seeds: Vec<String> = Vec::new();
            for intent in intents {
                // Specificity travels IN the query: the application's argument/result sorts narrow
                // the candidate page server-side (`type_pattern`, commons.md), so the page cap trims
                // a set that is already argument-shaped. A node that predates the filter ignores the
                // unknown field and returns the old (broader) page — strictly no worse.
                let mut filter = serde_json::json!({ "intent_tags": { "any": [intent] }, "limit": 25 });
                if let Some(tp) = type_pattern {
                    filter["type_pattern"] = tp.clone();
                }
                // The equivalence-collapse view: one representative per class of proven-equivalent
                // candidates, so the closure walk never fetches a twin the loop would only merge
                // away again. The server's merge map is an efficiency hint from an untrusted store
                // — the loop's own `collapse` step stays the proof of any merge it acts on.
                let (matched, merges) = nl_validator::commons_client::query_collapsed(url, &filter)?;
                let merged: usize = merges.values().map(|m| m.len()).sum();
                let with_pattern = if type_pattern.is_some() { " + type pattern" } else { "" };
                match merged {
                    0 => eprintln!("node query  intent {intent:?}{with_pattern} -> {} match(es)", matched.len()),
                    n => eprintln!(
                        "node query  intent {intent:?}{with_pattern} -> {} match(es) ({n} proven-equivalent twin(s) collapsed server-side)",
                        matched.len()
                    ),
                }
                seeds.extend(matched);
            }
            // LENIENT closure walk: discovery is a search over a partial, untrusted store — one
            // candidate whose body (or trace, or blob) the node doesn't serve must weaken THAT
            // candidate, not abort the whole run for the other 24 on the page. Real case: v0.1
            // description-tier records carry a SYNTHETIC body_hash (a source fingerprint no stored
            // artifact answers — see nl-ingest-py `_body_hash`), and any record's body may simply
            // not have replicated here yet. The per-candidate gates (signature fit, certify, the
            // apply itself) verify what actually got fetched; strict fetching remains where the
            // specific artifacts ARE the point (verify-claim, assert-equivalent).
            let (record_map, link_map) =
                nl_validator::commons_client::maps_from_node_lenient(url, &seeds, seeds.len() * 8 + 64)?;
            eprintln!("node fetch  {} record(s) + {} linked artifact(s), all hash-verified", record_map.len(),
                      link_map.len().saturating_sub(record_map.len()));
            Ok((link_map, record_map, seeds))
        }
        _ => anyhow::bail!("supply exactly one of --records / --node"),
    }
}

/// With `--publish`, send the run's final signed `assert` (the result claim) back to the node —
/// through its verify-then-store gate, like any other artifact. Any recorded trace artifacts go
/// FIRST: an `observed` claim is unverifiable by a third party who cannot fetch its trace.
fn publish_final_assert(node: &str, steps: &[nl_validator::Step]) -> Result<()> {
    let assert = steps
        .iter()
        .rev()
        .find(|s| s.message.get("kind").and_then(|k| k.as_str()) == Some("assert"))
        .ok_or_else(|| anyhow::anyhow!("no assert step to publish"))?;
    for trace in steps.iter().filter(|s| s.message.get("kind").and_then(|k| k.as_str()) == Some("trace")) {
        let t = nl_validator::commons_client::publish_artifact(node, &trace.message)?;
        let addr = nl_validator::hash_artifact_with_kind(&trace.message, nl_validator::ArtifactKind::Trace)?;
        println!("published  {addr} -> node accepted ({})",
                 t.get("status").and_then(|s| s.as_str()).unwrap_or("stored"));
    }
    let resp = nl_validator::commons_client::publish_artifact(node, &assert.message)?;
    let h = assert.message.get("hash").and_then(|h| h.as_str()).unwrap_or("");
    // The FULL address, deliberately: this line is the handoff — a third party re-verifies with
    // exactly `verify-claim <this address> --node <url>`, so a truncated print is unusable.
    println!("published  {h} -> node accepted ({})",
             resp.get("status").and_then(|s| s.as_str()).unwrap_or("stored"));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// The transcript line for an assert's claimed result: the inline value, or — when the claim
/// carries it by address (`lit_blob`) — the pointer that pins it.
fn assert_result_detail(m: &serde_json::Value) -> String {
    let rhs = m.pointer("/body/claim/expr/args/1");
    let shown = rhs
        .and_then(|r| r.get("value"))
        .map(|v| v.to_string())
        .or_else(|| {
            let r = rhs?;
            if r.get("kind").and_then(|k| k.as_str()) != Some("lit_blob") {
                return None;
            }
            Some(format!(
                "by address sha256={} ({} bytes)",
                r.get("sha256").and_then(|s| s.as_str()).unwrap_or("?"),
                r.get("bytes").and_then(|b| b.as_u64()).unwrap_or(0)
            ))
        })
        .unwrap_or_default();
    format!("result {shown}")
}

/// The orchestrator's identity when `--seed` is omitted (a plain apply, nothing published): fixed
/// and documented, so the transcript stays deterministic (principle 5) and nobody mistakes its
/// signatures for anyone's in particular. A stranger agent (2026-11-02) had to invent a seed to
/// apply a function once.
const DEFAULT_ORCHESTRATOR_SEED: &str = "novae-linguae-default-orchestrator";

/// An `--arg`/`--expect` value: an existing file holding a value expression (JSON), else inline
/// JSON (starts with `{`), else a surface literal (`10000`, `[1, 1, 1]`, `"text"`). A stranger
/// agent wrote two argument files by hand to pass `10000` and `[1, 1, 1]` (2026-11-02).
fn read_value_arg(arg: &str) -> Result<serde_json::Value> {
    let path = std::path::Path::new(arg);
    if path.is_file() {
        return nl_validator::read_json(path);
    }
    let trimmed = arg.trim_start();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).map_err(|e| anyhow::anyhow!("--arg {arg:?}: not a file, and not valid JSON: {e}"));
    }
    nl_validator::surface::parse_value(arg)
        .map_err(|e| anyhow::anyhow!("--arg {arg:?}: not a file, not JSON, and not a surface value literal: {e}"))
}

/// The final `assert`'s result in surface syntax (`[3333, 3333, 3334]`) — the line a reader wants,
/// beside the transcript's value AST.
/// (SOUND posts, all posts) in a `certify` step's checks — the contract the certifier PROVED, not
/// merely declared (a certified record may carry an UNVERIFIABLE post: certification fails only on
/// an actively violated one).
fn post_tally(certify_step: &serde_json::Value) -> (usize, usize) {
    let posts: Vec<&serde_json::Value> = certify_step
        .get("checks")
        .and_then(|c| c.as_array())
        .map(|a| a.iter().filter(|c| c.get("check").and_then(|x| x.as_str()).is_some_and(|x| x.starts_with("refinement:post"))).collect())
        .unwrap_or_default();
    let sound = posts.iter().filter(|c| c.get("verdict").and_then(|v| v.as_str()) == Some("SOUND")).count();
    (sound, posts.len())
}

/// What a CONFIRMED verified run actually vouches for. Stranger 13 read "no property declared to
/// prove" on a function whose three contract posts were all proved at certify time — the old line
/// counted laws only.
fn confirmed_summary(steps: &[nl_validator::Step], certified: Option<bool>, laws: &[(String, bool)]) -> String {
    let mut parts = vec!["trusted".to_string()];
    match certified {
        Some(true) => parts.push("certified".into()),
        Some(false) => parts.push("NOT certified".into()),
        None => {}
    }
    let (sound, total) = steps.iter().rev().find(|s| s.label == "certify").map(|s| post_tally(&s.message)).unwrap_or((0, 0));
    if total > 0 {
        parts.push(if sound == total { format!("contract proved ({total} post(s))") } else { format!("contract {sound} of {total} post(s) proved") });
    }
    // Every law the loop tried: proved ones named together, any it could not prove named apart.
    let proved: Vec<String> = laws.iter().filter(|(_, p)| *p).map(|(n, _)| format!("`{n}`")).collect();
    let open: Vec<String> = laws.iter().filter(|(_, p)| !*p).map(|(n, _)| format!("`{n}`")).collect();
    match proved.len() {
        0 if total == 0 && open.is_empty() => parts.push("no contract or law declared".into()),
        0 => {}
        1 => parts.push(format!("law {} proved", proved[0])),
        _ => parts.push(format!("laws {} proved", proved.join(", "))),
    }
    if !open.is_empty() {
        parts.push(format!("{} not proved here", open.join(", ")));
    }
    parts.push("applied".into());
    format!("{}, and re-verified", parts.join(", "))
}

/// The `proved:` block after `result:` — each fact proved about the result, or the plain statement
/// that the answer rests only on certification and an agreeing re-run.
fn vouched_lines(vouched: &[String]) -> String {
    if vouched.is_empty() {
        return "proved: nothing about this result beyond certification and an agreeing re-run — no post or law of the \
                function constrains it (its correctness rests on the body: `unparse-body`)"
            .to_string();
    }
    let mut out = String::from("proved about this result (read them: a bound is not the value):");
    for v in vouched {
        out.push_str("\n  ");
        out.push_str(v);
    }
    out
}

fn final_result_surface(steps: &[nl_validator::Step]) -> Option<String> {
    let m = &steps.iter().rev().find(|s| s.label.rsplit(':').next() == Some("assert"))?.message;
    let v = m.pointer("/body/claim/expr/args/1/value")?;
    Some(nl_validator::surface::unparse_value(&plain_ints(v)).unwrap_or_else(|_| v.to_string()))
}

/// The value for DISPLAY: every non-negative `int` relabelled `nat`, so the `result:` line prints
/// integers plainly. The canonical surface writes `int(2)` (a bare `2` is a nat) but `-9` bare —
/// stranger 23 (2026-11-04) read `(int(2), (-9, int(47)))` as "mixed forms". Display only: the
/// asserted message keeps the typed value.
fn plain_ints(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(m) => {
            let nonneg_int = m.get("kind").and_then(|k| k.as_str()) == Some("int")
                && m.get("value").is_some_and(|x| !x.to_string().trim_matches('"').starts_with('-'));
            let mut out: serde_json::Map<String, serde_json::Value> =
                m.iter().map(|(k, x)| (k.clone(), plain_ints(x))).collect();
            if nonneg_int {
                out.insert("kind".into(), serde_json::json!("nat"));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(xs) => serde_json::Value::Array(xs.iter().map(plain_ints).collect()),
        other => other.clone(),
    }
}

/// Which stage each `--arg` belongs to, from the command-line POSITIONS of every `--intent` and
/// `--arg`: an argument before the first `--intent` (or when there is one stage) is the first
/// stage's; after that, an argument belongs to the latest `--intent` before it.
fn stage_of_each_arg(intent_positions: &[usize], arg_positions: &[usize]) -> Vec<usize> {
    arg_positions.iter().map(|&a| intent_positions.iter().filter(|&&i| i < a).count().saturating_sub(1)).collect()
}

/// The pipeline's stages from the interleaved `--intent`/`--arg` occurrences ([`stage_of_each_arg`]),
/// `_` / `_k` read as placeholders and every other argument as a value. The original order
/// `--intent a --intent b --arg x` (every argument after the LAST intent, none a placeholder) keeps
/// its meaning: the first stage's arguments, each later stage taking the previous result alone. A
/// later stage whose arguments never name the previous result would silently drop it — refused.
fn pipeline_stages(sub: Option<&clap::ArgMatches>, intents: &[String], args: &[String]) -> Result<Vec<nl_validator::PipelineStage>> {
    use nl_validator::{PipelineStage, StageArg};
    if intents.is_empty() {
        bail!("orchestrate needs at least one --intent");
    }
    let (ip, ap): (Vec<usize>, Vec<usize>) = match sub {
        Some(m) => (
            m.indices_of("intents").map(|i| i.collect()).unwrap_or_default(),
            m.indices_of("args").map(|i| i.collect()).unwrap_or_default(),
        ),
        None => (Vec::new(), Vec::new()),
    };
    let owner: Vec<usize> = if ip.len() == intents.len() && ap.len() == args.len() { stage_of_each_arg(&ip, &ap) } else { vec![0; args.len()] };
    let parsed: Vec<StageArg> = args
        .iter()
        .map(|a| match StageArg::placeholder(a) {
            Some(ph) => Ok(ph),
            None => read_value_arg(a).map(StageArg::Value),
        })
        .collect::<Result<_>>()?;
    let mut stages: Vec<PipelineStage> = intents.iter().map(|i| PipelineStage { intent: i.clone(), args: Vec::new() }).collect();
    let legacy = stages.len() > 1 && !parsed.is_empty() && owner.iter().all(|&k| k == stages.len() - 1) && parsed.iter().all(|a| !a.is_placeholder());
    for (k, a) in owner.into_iter().zip(parsed) {
        stages[if legacy { 0 } else { k }].args.push(a);
    }
    for (k, st) in stages.iter().enumerate().skip(1) {
        if !st.args.is_empty() && !st.args.iter().any(|a| a.is_placeholder()) {
            bail!(
                "stage {k} (`--intent {}`) has arguments but none is the previous stage's result: name it with `_` (the whole result) or `_1`, `_2`, … (its tuple components), or give the stage no --arg to receive the result alone",
                st.intent
            );
        }
    }
    Ok(stages)
}

/// Arguments (or any values) in surface syntax, comma-separated, integers plain.
fn values_surface(vals: &[serde_json::Value]) -> String {
    vals.iter().map(|v| nl_validator::surface::unparse_value(&plain_ints(v)).unwrap_or_else(|_| v.to_string())).collect::<Vec<_>>().join(", ")
}

/// `name(args)` for a stage of a verified pipeline: the function the stage proposed, by name hint.
fn stage_call(sr: &nl_validator::StageRun, names: &std::collections::HashMap<String, String>) -> String {
    let target = sr.run.steps.iter().rev().find(|st| st.label == "propose").and_then(|st| st.message.pointer("/body/target")).and_then(|t| t.as_str()).unwrap_or("?");
    let name = names.get(target).cloned().unwrap_or_else(|| format!("{}…", &target[..target.len().min(11)]));
    format!("{name}({})", values_surface(&sr.args))
}

/// The `proved about this result` block of a multi-stage run: every stage's call, its result, and
/// the facts proved about THAT result — the chain being the run's own, what pins the final value is
/// the last stage's facts over the earlier stages' re-verified results.
fn chain_lines(stages: &[nl_validator::StageRun], names: &std::collections::HashMap<String, String>) -> String {
    let mut out = String::from(
        "proved about this result, stage by stage (the chain is this run's: each stage's arguments are the previous \
         stage's re-verified result, carried here, not copied; read the facts — a bound is not the value):",
    );
    for (i, sr) in stages.iter().enumerate() {
        out.push_str(&format!("\n  stage {i}  {} = {}", stage_call(sr, names), values_surface(sr.result.as_slice())));
        if sr.run.vouched.is_empty() {
            out.push_str("\n    proved: nothing about this stage's result beyond certification and an agreeing re-run");
        }
        for v in &sr.run.vouched {
            out.push_str("\n    ");
            out.push_str(v);
        }
    }
    out
}

fn cmd_orchestrate(
    records: Option<&PathBuf>,
    node: Option<&str>,
    publish: bool,
    stages: &[nl_validator::PipelineStage],
    seed: &str,
    responder_seed: &str,
    timestamp: Option<&str>,
) -> Result<()> {
    let orch = nl_validator::signing_key_from_seed(seed);
    let resp = nl_validator::signing_key_from_seed(responder_seed);
    let intents: Vec<String> = stages.iter().map(|s| s.intent.clone()).collect();
    let (link, recs, _) = commons_view(records, node, &intents, None)?;
    let run = nl_validator::orchestrate_stages_with_maps(link, recs, stages, &orch, &resp, timestamp)?;
    for step in &run.steps {
        let m = &step.message;
        let hash = m.get("hash").and_then(|h| h.as_str()).unwrap_or("");
        let short = &hash[..hash.len().min(18)];
        let kind = step.label.rsplit(':').next().unwrap_or(&step.label);
        let detail = match kind {
            "query" => format!("intent {}", m.pointer("/body/pattern/intent_tags").map(|v| v.to_string()).unwrap_or_default()),
            "ack" => format!("matches {}", m.pointer("/body/result/matches").map(|v| v.to_string()).unwrap_or_default()),
            "propose" => format!("apply {}", m.pointer("/body/target").and_then(|t| t.as_str()).unwrap_or_default()),
            "commit" => format!("commit apply {}", m.pointer("/body/commitment/fn").and_then(|t| t.as_str()).unwrap_or_default()),
            "trace" => format!("{} recorded observation(s)", m.get("ops").and_then(|o| o.as_array()).map(|a| a.len()).unwrap_or(0)),
            "assert" => assert_result_detail(m),
            other => other.to_string(),
        };
        println!("{:>8}  {short}…  {detail}", step.label);
    }
    if run.confirmed {
        println!("CONFIRMED  discovered the function, applied it, and re-verified the result");
        if let Some(r) = final_result_surface(&run.steps) {
            println!("result: {r}");
        }
        if publish {
            publish_final_assert(node.expect("--publish requires --node"), &run.steps)?;
        }
        Ok(())
    } else {
        Err(anyhow::anyhow!("orchestration did not confirm (rejected, or the claim failed to re-run)"))
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_orchestrate_verified(
    records: Option<&PathBuf>,
    node: Option<&str>,
    publish: bool,
    stages: &[nl_validator::PipelineStage],
    seed: &str,
    responder_seed: &str,
    timestamp: Option<&str>,
    policy: Option<&PathBuf>,
    attestations: &[PathBuf],
    solver: &str,
    require_certified: bool,
    require_laws: bool,
    expect: Option<&String>,
    grant_certified: &[String],
    verbose: bool,
) -> Result<()> {
    if stages.is_empty() {
        bail!("--verify needs at least one --intent");
    }
    // The run's wall time goes on the verdict line (stranger 27 timed its runs by hand).
    let started = std::time::Instant::now();
    // A verified run keeps the callee contracts it derives ON BY DEFAULT (opt out with
    // NL_DERIVED_CACHE=0): every entry is a proof this machine made, keyed by content address and
    // validator version, so a second run over the same callees (`rat_add` then `rat_sub`, both over
    // `rat_normalize` and `gcd`) skips their minutes of derivation. Set before any thread exists.
    if std::env::var_os("NL_DERIVED_CACHE").is_none() {
        std::env::set_var("NL_DERIVED_CACHE", "1");
    }
    let orch = nl_validator::signing_key_from_seed(seed);
    let resp = nl_validator::signing_key_from_seed(responder_seed);
    let pol = policy.map(|p| nl_validator::read_json(p).and_then(|j| nl_validator::Policy::from_json(&j))).transpose()?;
    let atts = attestations.iter().map(|p| nl_validator::read_json(p)).collect::<Result<Vec<_>>>()?;
    let exp = expect.map(|a| read_value_arg(a)).transpose()?;
    let multi = stages.len() > 1;
    // Every candidate any stage fetched, named by its first name hint for the compact transcript
    // (`name (fn_1234abcd…)`) and the chain lines.
    let names: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<String, String>>> = Default::default();
    let label = {
        let names = names.clone();
        move |h: &str| -> String {
            let short = &h[..h.len().min(11)];
            match names.borrow().get(h) {
                Some(n) => format!("{n} ({short}…)"),
                None => format!("{short}…"),
            }
        }
    };
    // The commons view PER STAGE: the stage's resolved arguments (and, for the last stage, the
    // expected result) shape its discovery page server-side (commons.md `type_pattern`), and the
    // per-law hints of the candidates it fetched come with it.
    let view = |i: usize, intent: &str, args: &[serde_json::Value]| -> Result<nl_validator::StageView> {
        if multi {
            eprintln!("   stage  {i} of {}: {intent} on ({})", stages.len(), values_surface(args));
        }
        let last = i + 1 == stages.len();
        let pattern = nl_validator::discovery_type_pattern(args, if last { exp.as_ref() } else { None });
        let (link, recs, published) = commons_view(records, node, &[intent.to_string()], Some(&pattern))?;
        names.borrow_mut().extend(recs.iter().filter_map(|(h, r)| Some((h.clone(), r.pointer("/name_hints/0")?.as_str()?.to_string()))));
        let hints = law_hints(node, &recs, &label);
        Ok((link, recs, published, hints))
    };
    // Each stage's transcript prints as the stage completes (a long second stage should not hide
    // the first's result), stage-prefixed when there are several.
    let on_stage = |i: usize, sr: &nl_validator::StageRun| {
        let pfx = if multi { format!("{i}:") } else { String::new() };
        print_verified_steps(&sr.run.steps, &label, verbose, &pfx);
    };
    let pipeline = nl_validator::orchestrate_verified_pipeline(
        stages, view, &orch, &resp, solver, pol.as_ref(), &atts, timestamp, require_certified, exp.clone(), grant_certified, on_stage,
    )?;
    let names = names.borrow();

    // Every law each stage's loop tried, in declaration order. They are REPORTED; only
    // `--require-laws` makes one that did not prove fail the run. Until v0.1.17 the FIRST law gated
    // it: `binomial`, whose first law `symmetry` its own module build leaves open, could never
    // confirm a result it computes and re-runs exactly (stranger 16, 2026-11-03).
    let laws_of = |run: &nl_validator::VerifiedRun| -> Vec<(String, bool)> { run.property.iter().chain(&run.other_laws).cloned().collect() };
    let last = pipeline.stages.last().expect("at least one stage ran");
    let k = pipeline.stages.len() - 1; // the stage the pipeline stopped at
    let at = |i: usize| -> String { if multi { format!("stage {i} (`{}`): ", pipeline.stages[i].intent) } else { String::new() } };
    let open_law: Option<(usize, String)> =
        pipeline.stages.iter().enumerate().find_map(|(i, s)| laws_of(&s.run).into_iter().find(|(_, p)| !*p).map(|(n, _)| (i, n)));
    let property_ok = !require_laws || open_law.is_none();
    let trust_ok = pipeline.stages.iter().all(|s| s.run.trusted != Some(false));
    let certify_ok = !require_certified || pipeline.stages.iter().all(|s| s.run.certified == Some(true));
    if pipeline.confirmed && property_ok && trust_ok && certify_ok {
        if multi {
            // One line per stage — the call, its result, what the stage vouches for — then the
            // pipeline's verdict, the FINAL result, and every stage's proved facts (stranger 30:
            // "each step is CONFIRMED on its own; there is no composed end-to-end proof").
            for (i, sr) in pipeline.stages.iter().enumerate() {
                println!(
                    "stage {i}  {} = {}  — {}",
                    stage_call(sr, &names),
                    values_surface(sr.result.as_slice()),
                    confirmed_summary(&sr.run.steps, sr.run.certified, &laws_of(&sr.run))
                );
            }
            println!(
                "CONFIRMED  {} stages, each discovered, certified, applied and re-verified, every result carried into the next stage by this run (in {:.1} s)",
                pipeline.stages.len(),
                started.elapsed().as_secs_f64()
            );
            println!("result: {}", values_surface(last.result.as_slice()));
            println!("{}", chain_lines(&pipeline.stages, &names));
        } else {
            let laws = laws_of(&last.run);
            println!("CONFIRMED  {} (in {:.1} s)", confirmed_summary(&last.run.steps, last.run.certified, &laws), started.elapsed().as_secs_f64());
            if let Some(r) = final_result_surface(&last.run.steps) {
                println!("result: {r}");
            }
            // CONFIRMED is the same word whether a post pins the value or nothing constrains it
            // (stranger 18: `is_prime`, a pre only); say which facts the answer rests on.
            println!("{}", vouched_lines(&last.run.vouched));
        }
        if publish {
            publish_final_assert(node.expect("--publish requires --node"), &last.run.steps)?;
        }
        Ok(())
    } else if last.run.trusted == Some(false) {
        Err(anyhow::anyhow!("ABORTED    {}the discovered function is not trusted under the policy", at(k)))
    } else if require_certified && last.run.certified != Some(true) {
        Err(anyhow::anyhow!("ABORTED    {}the discovered function is not certified (--require-certified)", at(k)))
    } else if !property_ok {
        // The application still ran and re-verified; show its value, marked as not vouched for —
        // a suppressed value read as a failed run (stranger 10, 2026-11-02).
        if pipeline.confirmed {
            if let Some(r) = final_result_surface(&last.run.steps) {
                println!("result (applied and re-run, but a law is NOT proved): {r}");
            }
        }
        let (i, name) = open_law.unwrap_or_default();
        Err(anyhow::anyhow!("NOT-PROVEN {}the discovered function's own law `{name}` did not prove (--require-laws)", at(i)))
    } else {
        Err(anyhow::anyhow!("{}orchestration did not confirm (rejected, or the claim failed to re-run)", at(k)))
    }
}

/// The transcript of one verified run, one line per step (the full detail behind `--verbose`),
/// each label prefixed with `pfx` (`0:`, `1:`, … in a pipeline).
fn print_verified_steps(steps: &[nl_validator::Step], label: &dyn Fn(&str) -> String, verbose: bool, pfx: &str) {
    for step in steps {
        let m = &step.message;
        if !verbose {
            // One short line per step (stranger 13 piped the full transcript through `tail`); the
            // per-candidate scores, merged pairs and every certify check stay behind --verbose.
            let compact = match step.label.as_str() {
                "ack" => Some(format!("{} match(es)", m.pointer("/body/result/matches").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0))),
                "rank" => {
                    let order: Vec<String> = m.get("scores").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.get("function")?.as_str().map(label)).collect()).unwrap_or_default();
                    Some(format!("{} candidate(s), best first: {}", order.len(), order.join(", ")))
                }
                "collapse" => {
                    let dropped: Vec<String> = m.get("collapsed").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.get("dropped")?.as_str().map(label)).collect()).unwrap_or_default();
                    Some(format!("merged {} proven-equivalent version(s) into the higher-ranked: {}", dropped.len(), dropped.join(", ")))
                }
                "certify" => {
                    let f = m.get("function").and_then(|v| v.as_str()).map(label).unwrap_or_default();
                    let (sound, total) = post_tally(m);
                    let failed: Vec<&str> = m.get("failed").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
                    Some(format!(
                        "{f} certified={}{}{}",
                        m.get("certified").map(|v| v.to_string()).unwrap_or_default(),
                        if total > 0 { format!(", contract {sound}/{total} post(s) proved") } else { String::new() },
                        if failed.is_empty() { String::new() } else { format!(", FAILED {}", failed.join(", ")) }
                    ))
                }
                "propose" => Some(format!("apply {}", m.pointer("/body/target").and_then(|t| t.as_str()).map(label).unwrap_or_default())),
                _ => None,
            };
            if let Some(d) = compact {
                println!("{:>8}  {d}", format!("{pfx}{}", step.label));
                continue;
            }
        }
        let detail = match step.label.as_str() {
            "query" => format!("intent {}", m.pointer("/body/pattern/intent_tags").map(|v| v.to_string()).unwrap_or_default()),
            "ack" => format!("matches {}", m.pointer("/body/result/matches").map(|v| v.to_string()).unwrap_or_default()),
            "trust" => format!("trusted={} — {}", m.get("trusted").map(|v| v.to_string()).unwrap_or_default(), m.get("reason").and_then(|r| r.as_str()).unwrap_or("")),
            "rank" => format!(
                "goal-ordered {} candidate(s): {}",
                m.get("ordered").and_then(|o| o.as_array()).map(|a| a.len()).unwrap_or(0),
                m.get("scores").map(|v| v.to_string()).unwrap_or_default()
            ),
            "collapse" => format!(
                "{} proven-equivalent candidate(s) merged; {} class representative(s) remain — {}",
                m.get("collapsed").and_then(|c| c.as_array()).map(|a| a.len()).unwrap_or(0),
                m.get("kept").and_then(|k| k.as_array()).map(|a| a.len()).unwrap_or(0),
                m.get("collapsed").map(|v| v.to_string()).unwrap_or_default()
            ),
            "certify" => format!(
                "certified={} failed={} checks={}",
                m.get("certified").map(|v| v.to_string()).unwrap_or_default(),
                m.get("failed").map(|v| v.to_string()).unwrap_or_default(),
                m.get("checks").map(|v| v.to_string()).unwrap_or_default()
            ),
            "grants" => format!(
                "trust gate {} for {} — {}",
                if m.get("trust_gate_open").and_then(|v| v.as_bool()).unwrap_or(false) { "OPEN (certified-gated grants apply)" } else { "closed (unconditional grants only)" },
                m.get("function").and_then(|f| f.as_str()).unwrap_or(""),
                m.get("reason").and_then(|r| r.as_str()).unwrap_or("")
            ),
            "prove" => format!("property `{}` proved={}", m.get("property").and_then(|p| p.as_str()).unwrap_or(""), m.get("proved").map(|v| v.to_string()).unwrap_or_default()),
            "propose" => format!("apply {}", m.pointer("/body/target").and_then(|t| t.as_str()).unwrap_or_default()),
            "trace" => format!("{} recorded observation(s)", m.get("ops").and_then(|o| o.as_array()).map(|a| a.len()).unwrap_or(0)),
            "assert" => assert_result_detail(m),
            // A signed reject carries its policy-shaped reason — print it (a bare "reject" line
            // made a granted-but-refused run undiagnosable from the transcript).
            "reject" | "retry" => format!(
                "{} {}",
                m.pointer("/body/code").and_then(|c| c.as_str()).unwrap_or(""),
                m.pointer("/body/reason").and_then(|r| r.as_str()).unwrap_or("")
            ),
            other => other.to_string(),
        };
        println!("{:>8}  {detail}", format!("{pfx}{}", step.label));
    }
}

/// Per-law HINTS from the certifications the node serves (spec/certification.schema.json `laws`;
/// `NL_LAW_HINTS=0` = none): which rung proved each law at the certifier's, or that a complete
/// derivation could not — so the run's capped law attempts go straight to the rung that works and
/// skip the ones that never do. Scheduling, not evidence: every law reported proved, the run proved.
fn law_hints(
    node: Option<&str>,
    recs: &std::collections::HashMap<String, serde_json::Value>,
    label: &dyn Fn(&str) -> String,
) -> std::collections::HashMap<String, nl_validator::certify::LawHints> {
    match node {
        Some(url) if !std::env::var("NL_LAW_HINTS").is_ok_and(|v| v == "0") => {
            let (hints, used) = nl_validator::commons_client::law_hints_from_node(url, &recs);
            for (f, cert) in &used {
                let h = &hints[f];
                let named = |pick: &dyn Fn(&nl_validator::certify::LawHint) -> bool| -> Vec<String> {
                    recs[f]
                        .get("properties")
                        .and_then(|p| p.as_array())
                        .into_iter()
                        .flatten()
                        .filter(|p| p.get("expr").is_some_and(|e| h.get(&nl_validator::certify::law_key(e)).is_some_and(pick)))
                        .filter_map(|p| p.get("name")?.as_str().map(String::from))
                        .collect()
                };
                let unproved = named(&|h| *h == nl_validator::certify::LawHint::Unproved);
                // Proved there, but in longer than this run's cap on one attempt: not attempted either.
                let cap = nl_validator::certify::law_budget();
                let slow = named(&|h| matches!((h, cap), (nl_validator::certify::LawHint::ProvedBy(_, Some(s)), Some(b)) if *s > b.as_secs_f64()));
                let mut skip = String::new();
                if !unproved.is_empty() {
                    skip += &format!("; not attempting {} (unproved there)", unproved.join(", "));
                }
                if !slow.is_empty() {
                    skip += &format!("; not attempting {} (proved there in longer than the {} s cap)", slow.join(", "), cap.map(|b| b.as_secs()).unwrap_or(0));
                }
                eprintln!("    hints  {}: {} law(s) from {}…{skip}", label(f), h.len(), &cert[..cert.len().min(13)]);
            }
            hints
        }
        _ => Default::default(),
    }
}

/// Parse repeated `--redact VALUE=PLACEHOLDER` flags (the value may not be empty; the placeholder
/// may — an empty placeholder deletes the value, which is rarely what a consistent record wants,
/// so it is allowed but not encouraged).
fn parse_redactions(raw: &[String]) -> Result<Vec<(String, String)>> {
    raw.iter()
        .map(|s| {
            let (value, placeholder) = s
                .split_once('=')
                .ok_or_else(|| anyhow!("--redact expects VALUE=PLACEHOLDER, got `{s}`"))?;
            if value.is_empty() {
                return Err(anyhow!("--redact expects a non-empty VALUE, got `{s}`"));
            }
            Ok((value.to_string(), placeholder.to_string()))
        })
        .collect()
}

/// Apply the redaction rules to every string leaf of a JSON value, in place. Rules apply in the
/// order given; a placeholder that itself contains a later rule's value is redacted again (so
/// order the rules from the most specific value to the least).
fn redact_json(v: &mut serde_json::Value, rules: &[(String, String)]) {
    match v {
        serde_json::Value::String(s) => {
            for (value, placeholder) in rules {
                if s.contains(value.as_str()) {
                    *s = s.replace(value.as_str(), placeholder);
                }
            }
        }
        serde_json::Value::Array(xs) => xs.iter_mut().for_each(|x| redact_json(x, rules)),
        serde_json::Value::Object(m) => m.values_mut().for_each(|x| redact_json(x, rules)),
        _ => {}
    }
}

fn cmd_eval(
    body: &PathBuf,
    args: &[String],
    grants: &[String],
    redactions: &[(String, String)],
    replay: Option<&PathBuf>,
    trace_out: Option<&PathBuf>,
    records: Option<&PathBuf>,
) -> Result<()> {
    let body = nl_validator::read_json(body)?;
    // The same value-argument reader as `orchestrate` (a stranger agent found `eval` still wanted
    // files after `orchestrate` stopped, 2026-11-02).
    let argv = args.iter().map(|a| read_value_arg(a)).collect::<Result<Vec<_>>>()?;
    if let Some(dir) = records {
        // Link: a composed body applies commons functions by `fn_ref`; resolve them from the
        // directory so composition evaluates (and traces) like `run --records`.
        nl_validator::set_resolver(nl_validator::build_link_map(dir)?);
    }
    // Effect sandbox: the body may only perform effects in the granted set.
    nl_validator::set_effect_grants(grants.iter().cloned());
    if let Some(rp) = replay {
        let entries = nl_validator::read_json(rp)?;
        // Accept both the bare-array form (legacy --trace-out) and the trace ARTIFACT form
        // ({kind: "trace", version, ops: […]} — spec/trace.schema.json, what --trace-out now writes).
        let arr = entries
            .get("ops")
            .and_then(|o| o.as_array())
            .or_else(|| entries.as_array())
            .ok_or_else(|| anyhow::anyhow!("replay file must be a trace artifact ({{kind: \"trace\", ops: […]}}) or a JSON array of trace entries"))?;
        nl_validator::set_effect_replay(arr.clone());
    }
    let result = nl_validator::eval_body(&body, &argv);
    let mut trace = nl_validator::take_effect_trace();
    nl_validator::clear_effects();
    nl_validator::clear_resolver();
    let mut result = result?;
    if !redactions.is_empty() {
        // Redaction happens AFTER the live effects and BEFORE anything is recorded or printed:
        // the service saw the real values, the observation never carries them. Applied to the
        // trace (details + results) and to the result alike, so a record minted from the pair
        // stays replay-consistent whenever the body treats the redacted value opaquely.
        redact_json(&mut result, redactions);
        trace.iter_mut().for_each(|ev| redact_json(ev, redactions));
    }
    println!("{}", serde_json::to_string_pretty(&result)?);
    if let Some(out) = trace_out {
        // Written as a first-class trace ARTIFACT — self-describing (principle 1), self-addressing
        // as trc_…, publishable to the commons, and referenceable by an `observed` claim.
        let artifact = serde_json::json!({ "kind": "trace", "version": "0.1.0", "ops": trace });
        let addr = nl_validator::hash_artifact_with_kind(&artifact, nl_validator::ArtifactKind::Trace)?;
        let pretty = serde_json::to_string_pretty(&artifact)
            .map_err(|e| anyhow::anyhow!("serializing trace: {e}"))?;
        std::fs::write(out, format!("{pretty}\n")).map_err(|e| anyhow::anyhow!("writing {}: {e}", out.display()))?;
        eprintln!("trace artifact {addr} written to {}", out.display());
    } else if !trace.is_empty() {
        eprintln!("effect trace ({} event{}):", trace.len(), if trace.len() == 1 { "" } else { "s" });
        for ev in &trace {
            eprintln!("  {}", serde_json::to_string(ev)?);
        }
    }
    Ok(())
}

fn cmd_run(record: &PathBuf, body: Option<&PathBuf>, records: Option<&PathBuf>) -> Result<()> {
    let record = nl_validator::read_json(record)?;
    let body = match (body, records) {
        (Some(b), Some(dir)) => {
            // Supplied body, but still resolve `fn_ref` arguments against the directory — so a
            // hand-supplied (or model-written) body whose examples reference commons helpers by
            // address runs end-to-end, exactly as the `--records`-only path does.
            let map = nl_validator::build_link_map(dir)?;
            nl_validator::set_resolver(map);
            nl_validator::read_json(b)?
        }
        (Some(b), None) => nl_validator::read_json(b)?,
        (None, Some(dir)) => {
            // Link: resolve the record's body_hash from the directory, and set the resolver so that
            // fn_ref arguments resolve to their referenced bodies (composition).
            let map = nl_validator::build_link_map(dir)?;
            let bh = record
                .get("body_hash")
                .and_then(|b| b.as_str())
                .ok_or_else(|| anyhow::anyhow!("record has no body_hash to resolve"))?;
            let resolved = map
                .get(bh)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("could not resolve body_hash {bh} from {}", dir.display()))?;
            nl_validator::set_resolver(map);
            resolved
        }
        (None, None) => bail!("provide --body <body.json> or --records <dir> to resolve the body"),
    };
    // Enforce effects: the body may only perform effects the record declares in signature.effects.
    let declared_effects: Vec<String> = record
        .get("signature")
        .and_then(|s| s.get("effects"))
        .and_then(|e| e.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    nl_validator::set_effect_grants(declared_effects);
    let runs = nl_validator::run_examples(&record, &body);
    nl_validator::clear_resolver();
    nl_validator::clear_effects();
    let runs = runs?;
    if runs.is_empty() {
        println!("run: no examples to execute");
        return Ok(());
    }
    let mut failed = 0;
    for r in &runs {
        if r.passed {
            println!("example {:>2}  PASS  {}", r.index, r.got);
        } else {
            failed += 1;
            match &r.error {
                Some(e) => println!("example {:>2}  FAIL  error: {e}", r.index),
                None => println!("example {:>2}  FAIL  got {}  want {}", r.index, r.got, r.expected),
            }
        }
    }
    let passed = runs.len() - failed;
    if failed == 0 {
        println!("run: {passed}/{} examples passed", runs.len());
        Ok(())
    } else {
        Err(anyhow::anyhow!("run: {failed}/{} examples failed", runs.len()))
    }
}

/// Read a raw surface string from the `input` argument, or from stdin when it is
/// `None`. Used by the `parse-*` subcommands, whose input is a surface string,
/// not a JSON file.
#[cfg(feature = "surface")]
fn read_surface_input(input: Option<String>) -> Result<String> {
    match input {
        Some(s) => Ok(s),
        None => {
            use std::io::Read;
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .map_err(|e| anyhow::anyhow!("reading surface string from stdin: {e}"))?;
            Ok(s)
        }
    }
}

/// Read a JSON AST from a file path, or from stdin when the path is `-`. Used by
/// the `unparse-*` subcommands.
#[cfg(feature = "surface")]
fn read_ast_input(file: &Path) -> Result<serde_json::Value> {
    if file.as_os_str() == "-" {
        use std::io::Read;
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| anyhow::anyhow!("reading JSON AST from stdin: {e}"))?;
        serde_json::from_str(&s).map_err(|e| anyhow::anyhow!("parsing JSON AST from stdin: {e}"))
    } else {
        nl_validator::read_json(file)
    }
}

#[cfg(feature = "surface")]
fn cmd_parse_type(input: Option<String>) -> Result<()> {
    let src = read_surface_input(input)?;
    let ast = nl_validator::surface::parse_type(&src).map_err(|e| anyhow::anyhow!("{e}"))?;
    let pretty = serde_json::to_string_pretty(&ast)
        .map_err(|e| anyhow::anyhow!("serializing type AST: {e}"))?;
    println!("{pretty}");
    Ok(())
}

#[cfg(feature = "surface")]
fn cmd_unparse_type(file: &Path) -> Result<()> {
    let value = read_ast_input(file)?;
    let s = nl_validator::surface::unparse_type(&value).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("{s}");
    Ok(())
}

#[cfg(feature = "surface")]
fn cmd_parse_value(input: Option<String>) -> Result<()> {
    let src = read_surface_input(input)?;
    let ast = nl_validator::surface::parse_value(&src).map_err(|e| anyhow::anyhow!("{e}"))?;
    let pretty = serde_json::to_string_pretty(&ast)
        .map_err(|e| anyhow::anyhow!("serializing value AST: {e}"))?;
    println!("{pretty}");
    Ok(())
}

#[cfg(feature = "surface")]
fn cmd_unparse_value(file: &Path) -> Result<()> {
    let value = read_ast_input(file)?;
    let s = nl_validator::surface::unparse_value(&value).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("{s}");
    Ok(())
}

#[cfg(feature = "surface")]
fn cmd_parse_predicate(input: Option<String>) -> Result<()> {
    let src = read_surface_input(input)?;
    let ast = nl_validator::surface::parse_predicate(&src).map_err(|e| anyhow::anyhow!("{e}"))?;
    let pretty = serde_json::to_string_pretty(&ast)
        .map_err(|e| anyhow::anyhow!("serializing predicate AST: {e}"))?;
    println!("{pretty}");
    Ok(())
}

#[cfg(feature = "surface")]
fn cmd_unparse_predicate(file: &Path) -> Result<()> {
    let value = read_ast_input(file)?;
    let s = nl_validator::surface::unparse_predicate(&value).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("{s}");
    Ok(())
}

#[cfg(feature = "surface")]
fn cmd_parse_body(input: Option<String>) -> Result<()> {
    let src = read_surface_input(input)?;
    let ast = nl_validator::surface::parse_body(&src).map_err(|e| anyhow::anyhow!("{e}"))?;
    let pretty =
        serde_json::to_string_pretty(&ast).map_err(|e| anyhow::anyhow!("serializing body AST: {e}"))?;
    println!("{pretty}");
    Ok(())
}

#[cfg(feature = "surface")]
fn cmd_unparse_body(file: &Path) -> Result<()> {
    let value = read_ast_input(file)?;
    let s = nl_validator::surface::unparse_body(&value).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("{s}");
    Ok(())
}

fn cmd_sign(record: &PathBuf, seed: &str, in_place: bool) -> Result<()> {
    use std::io::Write;
    let mut value = nl_validator::read_json(record)?;
    // Refuse to sign anything that isn't a Nova Locutio message — signing a
    // function record or body expression makes no sense in v0.1.
    match nl_validator::ArtifactKind::detect(&value)? {
        nl_validator::ArtifactKind::Message => {}
        nl_validator::ArtifactKind::FunctionRecord => {
            return Err(anyhow::anyhow!(
                "`sign` only applies to Nova Locutio messages; got a function record"
            ));
        }
        nl_validator::ArtifactKind::BodyExpression => {
            return Err(anyhow::anyhow!(
                "`sign` only applies to Nova Locutio messages; got a body expression"
            ));
        }
        nl_validator::ArtifactKind::Certification => {
            return Err(anyhow::anyhow!(
                "a certification is signed by `certify --sign <seed>`, not `sign`"
            ));
        }
        nl_validator::ArtifactKind::Weights => {
            return Err(anyhow::anyhow!(
                "weights records are unsigned — measured capability is attested by `attest-weights --sign <seed>`"
            ));
        }
        nl_validator::ArtifactKind::EvalAttestation => {
            return Err(anyhow::anyhow!(
                "an eval attestation is signed by `attest-weights --sign <seed>`, not `sign`"
            ));
        }
        nl_validator::ArtifactKind::Trace => {
            return Err(anyhow::anyhow!(
                "a trace is unsigned — it is content-addressed evidence referenced by a *signed* `observed` assert"
            ));
        }
        nl_validator::ArtifactKind::Type => {
            return Err(anyhow::anyhow!(
                "a type artifact is unsigned pure content (and is never auto-detected — this arm is unreachable)"
            ));
        }
        nl_validator::ArtifactKind::Plan => {
            return Err(anyhow::anyhow!(
                "a plan is unsigned — its soundness is recomputable by `check-plan`, never testimony"
            ));
        }
    }
    let key = nl_validator::signing_key_from_seed(seed);
    nl_validator::sign_message(&mut value, &key)?;
    let pretty = serde_json::to_string_pretty(&value)
        .map_err(|e| anyhow::anyhow!("serializing signed message: {e}"))?;
    if in_place {
        std::fs::write(record, format!("{pretty}\n"))
            .map_err(|e| anyhow::anyhow!("writing {}: {e}", record.display()))?;
        eprintln!("signed in place: {}", record.display());
    } else {
        std::io::stdout().write_all(pretty.as_bytes())?;
        std::io::stdout().write_all(b"\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod arity_tests {
    use super::type_arity;

    #[test]
    fn reads_arity_from_structured_and_polymorphic_types() {
        // Monomorphic function: 2 params.
        let binary = r#"{"kind":"fn","params":[{"kind":"builtin","name":"nat"},{"kind":"builtin","name":"int"}],"result":{"kind":"builtin","name":"int"}}"#;
        assert_eq!(type_arity(binary), Some(2));
        // Polymorphic (forall-wrapped) function: still 1 — the forall must be unwrapped.
        let poly = r#"{"kind":"forall","vars":["a"],"body":{"kind":"fn","params":[{"kind":"var","name":"a"}],"result":{"kind":"var","name":"a"}}}"#;
        assert_eq!(type_arity(poly), Some(1));
        // A non-function structured type is a value — arity 0 (never a usable stage).
        assert_eq!(type_arity(r#"{"kind":"builtin","name":"int"}"#), Some(0));
        // A v0.1 surface string / unparseable type is unknown — None (caller keeps it, never prunes).
        assert_eq!(type_arity("nat -> int"), None);
    }
}

#[cfg(test)]
mod redaction_tests {
    use super::{parse_redactions, redact_json};

    #[test]
    fn redaction_rewrites_every_string_leaf_and_nothing_else() {
        let rules = parse_redactions(&["776492485702=123456789012".to_string(), "AROA3JSUPBRDL7Y2JM3AZ=AROA00000000000000001".to_string()]).unwrap();
        let mut trace = serde_json::json!({
            "effect": "net.write",
            "detail": { "body": "{\"Identifier\":\"arn:aws:iam::776492485702:role/x\"}", "status": 200 },
            "result": { "kind": "record", "fields": [
                { "name": "body", "value": { "kind": "string", "value": "{\"Arn\":\"arn:aws:iam::776492485702:role/x\",\"RoleId\":\"AROA3JSUPBRDL7Y2JM3AZ\"}" } },
                { "name": "n", "value": { "kind": "int", "value": 776492485702_i64 } }
            ] }
        });
        redact_json(&mut trace, &rules);
        let text = trace.to_string();
        assert!(!text.contains("776492485702:role"), "the account id is gone from every string leaf");
        assert!(text.contains("arn:aws:iam::123456789012:role/x"));
        assert!(text.contains("AROA00000000000000001") && !text.contains("AROA3JSUPBRDL7Y2JM3AZ"));
        // Numbers are not strings: a numeric leaf is left alone (redaction is a text rule over
        // observed text, never a reinterpretation of values).
        assert_eq!(trace["result"]["fields"][1]["value"]["value"], 776492485702_i64);
        assert_eq!(trace["detail"]["status"], 200);
    }

    #[test]
    fn redaction_flags_must_name_a_value() {
        assert!(parse_redactions(&["novalue".to_string()]).is_err());
        assert!(parse_redactions(&["=placeholder".to_string()]).is_err());
        // The placeholder may legitimately contain `=`; only the first one splits.
        let r = parse_redactions(&["a=b=c".to_string()]).unwrap();
        assert_eq!(r, vec![("a".to_string(), "b=c".to_string())]);
    }
}

#[cfg(test)]
mod value_arg_tests {
    use super::{confirmed_summary, read_value_arg, stage_of_each_arg, Cli};
    use clap::Parser;

    /// `--arg -22` is a value, not a flag (stranger 16 needed `--arg=-22`).
    #[test]
    fn a_negative_arg_is_a_value() {
        let cli = Cli::try_parse_from(["nl-validator", "orchestrate", "--node", "http://n", "--intent", "x", "--arg", "-22", "--arg", "7"]);
        assert!(cli.is_ok(), "{:?}", cli.err());
        let cli = Cli::try_parse_from(["nl-validator", "eval", "b.json", "--arg", "-1"]);
        assert!(cli.is_ok(), "{:?}", cli.err());
    }
    use serde_json::json;

    fn certify_step(verdicts: &[&str]) -> nl_validator::Step {
        let mut checks = vec![json!({ "check": "typecheck", "verdict": "WELL-TYPED" })];
        checks.extend(verdicts.iter().enumerate().map(|(i, v)| json!({ "check": format!("refinement:post[{i}]"), "verdict": v })));
        nl_validator::Step { label: "certify".into(), message: json!({ "certified": true, "checks": checks }) }
    }

    /// CONFIRMED names what was proved: the certified contract's posts (counted SOUND, not merely
    /// declared) and the law, if any (2026-11-02: stranger 13 read "no property declared to prove"
    /// on a function whose three posts had all been proved).
    #[test]
    fn confirmed_names_the_proved_contract_and_law() {
        let all = [certify_step(&["SOUND", "SOUND", "SOUND"])];
        assert_eq!(confirmed_summary(&all, Some(true), &[]),
                   "trusted, certified, contract proved (3 post(s)), applied, and re-verified");
        let partial = [certify_step(&["SOUND", "UNVERIFIABLE"])];
        assert_eq!(confirmed_summary(&partial, Some(true), &[("roundtrip".to_string(), true)]),
                   "trusted, certified, contract 1 of 2 post(s) proved, law `roundtrip` proved, applied, and re-verified");
        assert_eq!(confirmed_summary(&[certify_step(&[])], Some(true), &[]),
                   "trusted, certified, no contract or law declared, applied, and re-verified");
    }

    /// Every law is named, not just the first (stranger 15: `isqrt`'s proved floor bound was its
    /// SECOND law, so the transcript never said the answer was the floor).
    #[test]
    fn confirmed_names_every_law_and_any_left_open() {
        let s = [certify_step(&["SOUND", "SOUND"])];
        let laws = [("square_root_of_square".to_string(), true), ("floor_bounds".to_string(), true), ("associative".to_string(), false)];
        assert_eq!(confirmed_summary(&s, Some(true), &laws),
                   "trusted, certified, contract proved (2 post(s)), laws `square_root_of_square`, `floor_bounds` proved, \
                    `associative` not proved here, applied, and re-verified");
        // An open FIRST law no longer hides the rest (stranger 16: `binomial`'s `symmetry`).
        let laws = [("symmetry".to_string(), false), ("pascal".to_string(), false), ("choose_zero".to_string(), true), ("beyond_n".to_string(), true)];
        assert_eq!(confirmed_summary(&[certify_step(&["SOUND"])], Some(true), &laws),
                   "trusted, certified, contract proved (1 post(s)), laws `choose_zero`, `beyond_n` proved, \
                    `symmetry`, `pascal` not proved here, applied, and re-verified");
    }

    /// Which stage each `--arg` belongs to, from the positions of the flags on the command line
    /// (stranger 30, 2026-11-08: a pipeline's later stages need arguments of their own).
    #[test]
    fn each_arg_belongs_to_the_latest_intent_before_it() {
        // --arg 21 --intent a --intent b            → stage 0 gets 21, stage 1 nothing (the old form)
        assert_eq!(stage_of_each_arg(&[3, 5], &[1]), vec![0]);
        // --intent a --arg 1 --arg 8 --intent b --arg _ --arg 16
        assert_eq!(stage_of_each_arg(&[1, 7], &[3, 5, 9, 11]), vec![0, 0, 1, 1]);
        // --intent a --intent b --arg x                → the last stage by position (legacy: moved to stage 0)
        assert_eq!(stage_of_each_arg(&[1, 3], &[5]), vec![1]);
        // one stage: everything is its
        assert_eq!(stage_of_each_arg(&[9], &[1, 3, 5, 7]), vec![0, 0, 0, 0]);
    }

    /// After `result:`, the facts the answer rests on — or, plainly, that none constrains it
    /// (stranger 18: `is_prime`, a pre only, CONFIRMED in the same words as a specified function).
    #[test]
    fn the_proved_block_lists_the_facts_or_says_there_are_none() {
        let none = crate::vouched_lines(&[]);
        assert!(none.starts_with("proved: nothing about this result beyond certification"), "{none}");
        let some = crate::vouched_lines(&["post  result >= 0 && result < m".to_string(), "law exact  forall k d. self(k * d, d) == k".to_string()]);
        assert_eq!(some, "proved about this result (read them: a bound is not the value):\n  post  result >= 0 && result < m\n  law exact  forall k d. self(k * d, d) == k");
    }

    /// `--arg`/`--expect` take a file, inline JSON, or a surface literal (2026-11-02: a stranger
    /// agent wrote two files by hand to pass `10000` and `[1, 1, 1]`).
    #[test]
    fn a_value_arg_is_a_file_inline_json_or_a_surface_literal() {
        assert_eq!(read_value_arg("10000").unwrap(), json!({"kind": "nat", "value": 10000}));
        assert_eq!(read_value_arg("int(-5)").unwrap(), json!({"kind": "int", "value": -5}));
        assert_eq!(read_value_arg("[1, 2]").unwrap()["elems"].as_array().unwrap().len(), 2);
        assert_eq!(read_value_arg("\"hi\"").unwrap(), json!({"kind": "string", "value": "hi"}));
        assert_eq!(read_value_arg(r#"{"kind":"int","value":7}"#).unwrap(), json!({"kind": "int", "value": 7}));
        let dir = std::env::temp_dir().join(format!("nl-value-arg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("v.json");
        std::fs::write(&file, r#"{"kind":"bool","value":true}"#).unwrap();
        assert_eq!(read_value_arg(file.to_str().unwrap()).unwrap(), json!({"kind": "bool", "value": true}));
        std::fs::remove_dir_all(&dir).unwrap();
        let err = read_value_arg("ten thousand").unwrap_err().to_string();
        assert!(err.contains("not a file, not JSON"), "{err}");
        assert!(read_value_arg("{not json").is_err());
    }
}
