# Expressiveness v0.4 — from proof of concept to practical functionality

**Status: phases 1–3 DONE (plan adopted 2026-07-04; the "Missing" inventory below is that
date's snapshot).** The build-out arcs — verification, prover, trust,
commons, agent loop, and the model arc — are complete or at documented frontiers. The wall
between *demonstration* and *tool* is now the expressible fragment itself: the languages can
verify, certify, discover, and apply functions end to end, but the functions a practical agent
needs mostly cannot be written yet. This document records what grows, why, in what order, and
what each addition must pay.

Priority decision: expressiveness first; deeper ingestion fidelity follows it (the adapters can
only lift what the language can express); adoption-telling follows working practical
functionality. Crypto audit is out of scope.

## Method: pull, don't push

Two standing principles govern every addition:

1. **Workflow-pulled.** A primitive enters the language only when a *golden workflow* — a
   concrete, end-to-end task a practical agent would run — demands it. No feature lists, no
   speculative generality. This is the discipline that added `last`/`init` (a model's correct
   algorithm demanded them) and declined `error`/`^`/`!!` (totality by design).
2. **The verified-by-default tax is the gate.** Every primitive lands across the *whole*
   semantic core or does not land at all: evaluator, typechecker, effect inference, termination,
   complexity/cost classes, and an honest answer in the prover (in-fragment, or UNSUPPORTED —
   never silently unprovable). Plus surface syntax, the eval conventions prompt, and eventually
   corpus families and ingestion mappings. If an addition can't pay the tax, it waits.

Totality is preserved throughout: partial operations return `Maybe`/`Result`, never trap.
Determinism is preserved throughout: every new operation's semantics is exact and
platform-independent (principle 5).

## Where the fragment stands (verified 2026-07-04)

Already in place, and further along than the "Int/Bool/List research core" reputation suggests:

- **Carrier types**: string values exist end to end (value schema, surface literals, evaluator
  `Val::Str`, typechecker `string`, JCS canonicalization) — and the *type* vocabulary already
  reserves `string`, `bytes`, `Map`, `Set` (closed enum in
  [`type-expression.schema.json`](type-expression.schema.json)), so growth needs **no schema
  version bump**.
- **Real effects**: `fs.read`/`fs.write`, TLS-capable `net.read`/`net.write`,
  `process.spawn`, all capability-gated, traced, and replayable — the I/O side of practical
  functionality already works, and its builtins already consume and produce strings.
- **Sum types** (`Maybe`/`Result` with computed payloads), records (construction + field
  projection), pairs, higher-order composition, `fn_ref` assembly from the commons.

Missing — the actual wall:

- **String *operations*: none.** A string can be created, passed, printed, written, compared —
  not built, measured, searched, or taken apart. (`concat` in the builtin table is a list-append
  alias.) Nearly every practical agent task touches text; today text is opaque.
- **Dynamic key–value data: none.** Records are static-shaped; there is no map/dict.
- **JSON-as-data: none.** The language's canonical form *is* JSON, but a JSON payload (an HTTP
  response, a config) cannot be inspected from inside the language.
- `bytes` and `Set` are reserved words with no operations; no workflow has pulled them yet.

## Golden workflows

Three concrete tasks define "practical". Each must eventually run **end to end through the
existing machinery**: written as records, typechecked, effect-checked, certified, published,
discovered by intent, trust-ranked, applied, and re-verified — nothing bespoke.

- **GW1 — fetch → extract → transform.** `http_get` a URL, isolate a field from the textual
  body (split/contains), parse it (`parse_int`), transform it numerically, return the result.
  The canonical "agent retrieves and uses external data".
- **GW2 — compute → format → report.** Fold over a list of numbers, render a human- or
  agent-readable summary string (`to_string`, `str_concat`/`str_join`), `write_file` or
  `print` it. The canonical "agent produces an artifact".
- **GW3 — dispatch on message content.** Split a small command string, compare its head
  against known commands (string equality in `case`), apply the matching `fn_ref`. The
  canonical "agent routes work based on text" — and the bridge toward Nova Locutio payloads
  that are themselves manipulable.

## Phase 1 — strings (the minimal total set)

Seven builtins, all pure, all total, all deterministic. Names are `str_`-prefixed (except the
two conversions) to keep the vocabulary orthogonal to the list ops:

| builtin | type | semantics decisions |
|---|---|---|
| `str_concat` | `(string, string) → string` | |
| `str_length` | `string → nat` | counts **Unicode scalar values** (not bytes, not graphemes) — exact and platform-independent |
| `str_contains` | `(needle: string, s: string) → bool` | substring test, **pattern-first** (like `str_split`/`str_join` — so `str_contains(x)` partially applies to a predicate usable with `filter`); empty needle → `true` |
| `str_split` | `(sep: string, s: string) → List string` | **separator-first** (Haskell `splitOn`); splits keeping empties (`str_split(",", "a,,b")` → `["a","","b"]`); separator absent → `[s]`; empty separator → one singleton per scalar value; total |
| `str_join` | `(sep: string, xs: List string) → string` | separator-interleaved concatenation (Haskell `intercalate`); `str_join(sep, str_split(sep, s)) = s` for non-empty `sep` |
| `to_string` | `int → string` | canonical decimal (the JCS integer rendering) |
| `parse_int` | `string → Maybe int` | accepts exactly canonical decimal with optional leading `-` (no leading zeros, no `-0`, no whitespace/`+`); anything else, or overflow past the evaluator's integer range (i128) → `None`. **Totality via Maybe** — the pattern that replaces `error`. Round-trips: `parse_int(to_string(n)) = Just(n)`, and `to_string(m) = s` whenever `parse_int(s) = Just(m)` |

Deliberately excluded from phase 1 (each waits for a workflow to pull it): string ordering
(`lt` on strings — locale/collation rabbit hole; `eq`/`neq` already work structurally),
case conversion (Unicode tailoring), regex (determinism is satisfiable but the vocabulary is
huge), slicing/indexing (partial or Maybe-heavy; split covers the workflows), float formatting.
*(GW4 — the sorted-report workflow, below — later pulled exactly two: `str_lt`, code-point
order sidestepping collation entirely, and `str_lower`, the untailored default mapping. GW5 —
the numeric report — later pulled the rendering half of float formatting: `to_float`, numeric
`div`/`mod`, and numeric `to_string` emitting the JCS canonical rendering. Regex, slicing,
`parse_float`, and format control remain excluded.)*

**The tax, itemized** (template: the `last`/`init` commit `6a5cbc3`):

- `interp.rs` — 7 builtins, pure (auto-covered by effect inference via `builtin_arity`).
- `typecheck.rs` — monomorphic signatures above; `parse_int` returns the existing `Maybe` type.
- `terminate.rs` — first-order terminating ops (no recursion introduced).
- `complexity.rs` — cost classes: all classified **O(n)** (conservative; `str_concat`,
  `str_join` are output-linear, which also feeds `output_size` soundly).
- `prove.rs` — recognized as out-of-Int-fragment (like list ops): a law over them reads
  UNSUPPORTED, never mis-typed. Inductive string lemmas are **explicitly deferred** (strings
  are morally `List char`; if a workflow ever needs proved string laws, that is the encoding).
  *(Superseded same-day: the prover gained a **string fragment** — `str_concat`/`str_length`/
  `str_contains` map onto the solver's native string theory, `self` parameter sorts are inferred
  from body usage, and string laws PROVE over the unbounded domain; `equiv` decides
  string-function equivalence and `check-refinement` proves `string → nat` results ≥ 0.
  `str_split`/`str_join` stay out (no theory counterpart), and `to_string`/`parse_int`
  deliberately do NOT map onto `str.from_int`/`str.to_int` — the solver's negative-number
  semantics differ from ours, so the mapping would be unsound.)*
- Surface syntax — string literals already lex/parse/unparse; only the builtin name set grows.
- `spec/evaluation.md` + the eval harness conventions prompt — document the seven.
- Tests: per-builtin eval, typecheck, the split/join inverse property, parse_int edge cases
  (empty, `-`, overflow), plus a GW-shaped integration test.

**Phase-1 exit gate:** all existing tests green; GW1 and GW2 authored as real records that
typecheck, effect-check, run with granted effects (and replay), and **certify**; GW1
discovered and applied via `orchestrate --verify`.

**Phase 1: DONE (2026-07-04).** The seven builtins are live across the whole semantic core
(evaluator, typechecker, effects, termination, complexity, prover fragment guard, surface
syntax, eval conventions). The exit gate ran end to end:

- Records [`examples/csv-second-int.v0.2.json`](examples/csv-second-int.v0.2.json) and
  [`examples/double-second-field.v0.2.json`](examples/double-second-field.v0.2.json) (GW1) and
  [`examples/render-csv.v0.2.json`](examples/render-csv.v0.2.json) (GW2) validate, run all
  their examples, and **certify** — the two first-order ones fully SOUND including termination
  and `O(n)` complexity, `render_csv` with the honest higher-order UNVERIFIABLEs.
- The effectful GW1 leg ran against a live HTTP server: `\url -> case parse_int (head (tail
  (str_split "," (http_get url)))) of { Just(n) => n + n; None => int(0) }` under
  `--grant net.read` fetched `"id,21,ok"` and returned 42, recorded a trace, and **replayed
  to the same 42 with no grant and no I/O**.
- The agent loop closed over it: `orchestrate --intent parse` discovered
  `double_second_field` by intent, and `--verify --require-certified` certified it before
  applying — query → ack → certify → propose → commit → assert 42 → CONFIRMED.

En-route fix the gate surfaced: the termination/complexity analyzers only recognized builtins
at the head of *flat* applications, so surface-parsed (curried) bodies read as "opaque callee"
— UNVERIFIABLE for any juxtaposed multi-argument application. Both analyzers now flatten the
curried spine (`((f a) b)` → `f(a, b)`, including curried `self`-calls), which is what turned
the GW1 records' termination/complexity from UNVERIFIABLE into SOUND. Surface-authored and
AST-authored bodies now analyze identically.

## Phase 2 — maps (dynamic key–value data)

Pulled by the config/lookup halves of GW1/GW3 and by JSON (phase 3). Minimal set over
`Map string a` (string keys only until something pulls polymorphic keys):
`map_empty`, `map_put`, `map_get : … → Maybe a`, `map_del`, `map_keys : … → List string`,
`map_size`. Representation is an ordered map (the evaluator already uses `BTreeMap` for
records), so canonical serialization and deterministic iteration come for free — the same
choice that makes records canonical. The `Map` type constructor already exists in the schema
vocabulary. Tax as phase 1, plus a canonical JSON value encoding for map values.

**Phase 2: DONE (2026-07-04).** The six operations are live across the whole core (all six of
the phase-1 layers, plus the pieces strings didn't need):

- A **`map` value kind** in `value-expression.schema.json` (and the `ve_map` mirror inlined in
  `function-record.v0.2.schema.json`; the message schema picks it up by cross-file `$ref`):
  `{kind: "map", entries: [{key, value}…]}` with **canonical form = unique keys sorted in
  code-point order**, enforced by the well-formedness checker (an out-of-order entry list is
  *ill-formed*, so equal maps always hash equal). No schema version bump — `Map` was already
  in the type vocabulary.
- Surface value syntax `map {"k" => v, …}` / `map {}` (the keyword prefix keeps `{}`
  unambiguously a record), round-tripping canonically; `Map string int` already parsed as a
  type. Bodies need no map literal — construction is `map_put` chains from `map_empty`.
- Totality: `map_get` returns `Maybe`, absent-key `map_del` is a no-op — no error path
  anywhere, same discipline as `parse_int`.
- Exit-gate record [`examples/config-port.v0.2.json`](examples/config-port.v0.2.json)
  (`config_port : Map string int → int` — `case map_get "port" m of {Just(p) => p;
  None => int(8080)}`, the GW3 config-lookup idiom): validates, runs its examples over real
  map values (incl. the empty map), and **certifies fully SOUND** — typecheck, effects,
  termination, `O(n)` complexity — through the curried-spine analyzers phase 1 fixed.

## Phase 3 — JSON-as-data

The thesis-aligned capstone: the language's own canonical form becomes manipulable *from
inside*. One sum type `Json` (`JNull | JBool bool | JNum int/float | JStr string |
JList (List Json) | JObj (Map string Json)`) — expressible in the *existing* variant system
once maps exist — plus two builtins: `parse_json : string → Maybe Json` and
`render_json : Json → string` (JCS-canonical, so `render ∘ parse` is canonicalization).
This turns GW1 from "split the body text" into "parse the body, project the field" — the
practical form of the workflow. No new type-system machinery: it is a library-shaped sum type
with two total conversions.

**Phase 3: DONE (2026-07-04).** `parse_json : string → Maybe Json` and `render_json : Json →
string` are live across the core (same six layers), with `Json` exactly the planned sum over
the existing variants — nothing new in the type system, patterns, or serialization:

- `parse_json` is total via `Maybe` (malformed text → `None`; duplicate object keys last-wins);
  `render_json` emits **JCS-canonical** text via the validator's own canonicalizer, so
  `render_json ∘ parse_json` *is* canonicalization — verified in-tree
  (`{ "b" : [1, true, null] , "a": "x" }` renders `{"a":"x","b":[1,true,null]}`).
- Field projection is ordinary nested `case`: exit-gate record
  [`examples/json-port.v0.2.json`](examples/json-port.v0.2.json) (`json_port : string → int` —
  `case parse_json s of { Just(JObj(m)) => case map_get "port" m of { Just(JNum(p)) => p;
  _ => int(8080) }; _ => int(8080) }`) validates, runs 4/4 examples (real JSON, missing field,
  mistyped field, garbage — all total), and **certifies fully SOUND**, authored entirely in
  surface syntax with a canonical round-trip.
- GW1's practical form now composes end to end from existing parts: `http_get` (phase 0) →
  `parse_json` (phase 3) → `map_get` (phase 2) → `case` — an agent fetches a JSON API response
  and uses a field, verified by default at every layer.

**Nested projection (2026-07-05): real APIs nest objects, and the path idiom is now in the
commons — as ordinary certified functions, not new builtins.**
[`examples/json-get.v0.2.json`](examples/json-get.v0.2.json) (`json_get : string → Json →
Maybe Json`, one `case` on `JObj` + `map_get`) and
[`examples/json-path.v0.2.json`](examples/json-path.v0.2.json) (`json_path : List string →
Json → Maybe Json`, structural recursion over the key path; any miss — absent key, non-object,
leftover path — is `None`, the empty path is `Just`) both **certify fully SOUND**
(typecheck / effects / termination / complexity `O(n)` resp. `O(n²)`). Their signatures are the
first to *mention* `Json`: the type-expression vocabulary gained a nominal, nullary `Json`
builtin (the subject of `parse_json`/`render_json`; it erases to the opaque `Sum` at the HM
level like every sum type). Demonstrated against a live API: `http_get` (traced, replayable) →
`parse_json` → `json_path ["owner", "login"]` projects a nested field out of a real GitHub
response, and the replay reproduces the live run byte-for-byte with no network grant.
Both are published to the live commons with signed certifications, and the verified remote
agent loop closes over them: `orchestrate --node … --intent json --verify --require-certified`
discovers both, disambiguates **by signature** (the coarse argument-fit filter learned the
string/float/Map/Json sorts en route — before that it proposed the wrong candidate and the
responder rejected at apply time), certifies, applies, publishes the assert, and an
independent `verify-claim` re-confirms it from the address alone.

**GW4 — the sorted report (2026-07-05): the first tier-2 pull.** A real workflow — *fetch a
contributors endpoint, case-fold the logins, sort them, render a report* — pulled exactly two of
the deliberately-excluded phase-1 builtins and no more: **`str_lt : (string, string) → bool`**
(strict lexicographic order over Unicode scalar values — **the same order canonical map keys
already use**, so the core has one ordering; explicitly not a collation; maps onto SMT-LIB
`str.<`, so ordering laws prove) and **`str_lower : string → string`** (the Unicode *default*,
untailored lowercase — deterministic, locale-independent; out of the prover fragment, no theory
counterpart). Regex, slicing, and float formatting stay unpulled — the workflow didn't need them.
Everything above the two builtins is **in-language certified records**
([`examples/insert-sorted.v0.2.json`](examples/insert-sorted.v0.2.json) — the one genuinely
recursive piece; [`examples/sort-strings.v0.2.json`](examples/sort-strings.v0.2.json) —
insertion sort as a `foldr` over `insert_sorted` by `fn_ref`, *assemble don't write*;
[`examples/logins-of.v0.2.json`](examples/logins-of.v0.2.json);
[`examples/contributors-report.v0.2.json`](examples/contributors-report.v0.2.json) — the pure
parse→project→lower→sort→join pipeline; and the one effectful leg
[`examples/fetch-contributors-report.v0.2.json`](examples/fetch-contributors-report.v0.2.json),
declared `net.read`). All five **certify** and are published to Arca with signed certifications.
The end-to-end run exercised the whole recent arc at once: the responder **refused** the
effectful function without a grant (`effect not granted: [net.read]`), fulfilled it under
`--grant net.read` against the live GitHub API, a grantless `verify-claim` correctly reported
the claim **undecidable** (an effectful assert is testimony) while a granted one re-fetched and
**CONFIRMED**, and the remote loop
(`orchestrate --node … --intent io --grant net.read --verify --require-certified --publish`)
discovered, certified, applied, and published the live sorted report.

**GW5 — the numeric report (2026-07-06): the smallest tier-2 pull.** A real workflow — *take a
numeric series, compute count/mean/max, render a stats line* (the float-precise half of GW2) —
pulled **one new builtin and two signature generalizations**, and no more:
**`to_float : int → float`** (total; IEEE-754 nearest-even for magnitudes beyond 2⁵³ — a
deterministic rounding, documented rather than hidden), **`div`/`mod` lifted to
numeric-polymorphic** (the evaluator could already divide floats — the surface the type system
refused; the lift adds the missing **zero-divisor guard on the float path**, so `Infinity`/`NaN`
— unrepresentable in canonical JCS — cannot be produced; float `div`/`mod` stay partial-at-zero
exactly like their int forms), and **`to_string` lifted to numeric-polymorphic** (the float arm
emits the **JCS / ECMAScript Number-to-String canonical rendering** the hashing layer already
uses — `to_string(3.0) = "3"`, `to_string(3.25) = "3.25"` — one rendering everywhere; non-finite
inputs are refused, not rendered). `parse_float`, rounding, and formatting *control* (precision,
padding) stay unpulled — the workflow didn't need them. The pull also **paid down a latent
soundness gap as its prover-tax line item**: `prove`/`check-refinement`/`equiv` inferred SMT
sorts from body usage with an Int default and never read the declared type, so a float-typed
record carrying an arithmetic law (e.g. associativity — true over ℤ, false over IEEE floats)
would have been "PROVED" over the wrong domain; all three now **guard on `float` in the declared
signature** and report UNSUPPORTED/UNVERIFIABLE — honest, never mis-proved. Everything above the
primitives is in-language certified records:
[`examples/mean-of.v0.2.json`](examples/mean-of.v0.2.json) (`List float → Maybe float` —
**totality via Maybe**: the empty series has no mean, so the division-by-zero case is
unrepresentable rather than guarded), [`examples/stat-line.v0.2.json`](examples/stat-line.v0.2.json)
(`(string, float) → string`, the `label=value` renderer), and
[`examples/stats-report.v0.2.json`](examples/stats-report.v0.2.json) (`List float → string` —
total: the empty series reports `count=0`; `count` renders integrally through `to_float` because
the canonical rendering of a whole float has no fraction). All three certify and are published
to Arca with signed certifications; the corpus grows curated rows + combinatorial family #45 so
the new operations have training shapes from day one (the pinned every-builtin-needs-a-shape
lesson, applied preemptively like #43).

**GW6 — the authed mutating call (2026-07-07): the general HTTP core.** A real workflow —
*create a resource on an authenticated service, verify it exists, delete it, verify it's gone* —
pulled **one builtin and two effect-boundary mechanisms**, and no more. The builtin is
**`http : (string, string, Map string string, string) → {status: int, body: string}`**
(method, url, headers, body): one general request covering the whole verb surface, whose
**effect is decided by the method** — `net.read` for GET/HEAD, `net.write` for every other verb —
so a mutating call is gated by the mutating grant even through the one builtin (the effects
walker refines a literal method to exactly the side performed; a dynamic method is
conservatively both), and whose **record result carries the status** — the thing the workflow
verifies against, which `http_get`'s body-only result could never express. The two mechanisms:
**host-scoped grants** (`--grant net.write@api.example.com` — enforced at the effect boundary
where the URL is known; a bare grant still means any host, a scoped grant refuses every other
host by name) and **secret placeholders** (`{{secret:NAME}}` in a header value, substituted from
operator-supplied `--secret NAME=VALUE` only inside the live effect — records, asserts, and
traces are public content-addressed artifacts, so a credential never exists as a language value:
the wire sees it, the trace keeps the placeholder, and **replay needs no secrets at all**; a
verifier re-running an authenticated claim authenticates with its *own* secrets). The exit gate
runs against an in-repo **reference fake service**
([`tooling/fake-service/fake_service.py`](../tooling/fake-service/fake_service.py) — stdlib-only,
in-memory, client-chosen names so nothing is server-assigned, Bearer-auth required so the gate
exercises the secret path). Everything above the builtin is in-language certified records:
[`examples/put-item.v0.2.json`](examples/put-item.v0.2.json) /
[`examples/item-status.v0.2.json`](examples/item-status.v0.2.json) /
[`examples/delete-item.v0.2.json`](examples/delete-item.v0.2.json) (the three verbs, each
declaring exactly its side of the net split — certify shows `effects SOUND` per-verb), and
[`examples/item-roundtrip.v0.2.json`](examples/item-roundtrip.v0.2.json) (`(string, string,
string) → bool` — the whole create→verify→delete→verify-gone cycle as one **total, self-cleaning
predicate**, which is what makes an effectful claim about it re-runnable at all). All four
certify and are published with signed certifications. Demonstrated end to end: the responder
**refused** the roundtrip without grants; the remote loop (`orchestrate --node … --intent
predicate --verify --require-certified --publish --grant net.read@127.0.0.1 --grant
net.write@127.0.0.1 --secret api_token=…`) discovered it among twenty candidates, disambiguated
by signature, certified, applied it live → `true`, published the assert; a grantless
`verify-claim` correctly reported the claim **undecidable** (an effectful assert is testimony);
and a granted one **re-ran the whole cycle live and CONFIRMED**. `run` needed no new grant flag —
it already grants exactly the record's declared effects (its examples are its own tests) — only
`--secret`. Wire-format details deliberately unpulled at the time: response headers, redirects,
query-parameter encoding, multipart bodies — no workflow had needed them (GW10 has since pulled
query-parameter encoding, GW14 response headers + in-language redirects, and 2026-07-12 multipart
bodies — every wire-format detail named here is now carried).

**GW7 — records from an API description (2026-07-07): ingestion at the description layer.** With
the general `http` core in place, a **machine-readable API description is an ingestion source**:
each operation (a path × method) has a well-defined surface — base URL, verb, path parameters,
request body, auth scheme, documented statuses — which is exactly the semantic content of a
client function, so it compiles to a record over `http` with no hand-authoring. The new adapter
[`tooling/nl-ingest-openapi`](../tooling/nl-ingest-openapi/) reads an OpenAPI 3 description (the
neutral exemplar) and emits one **verified** record per operation: `operationId → name_hints`,
verb → the method literal and the effect, `servers[0].url → base` parameter, the path template →
a `str_concat` URL builder, path params → string parameters, `requestBody` → a `body` parameter,
Bearer `security` → an `{{secret:NAME}}` auth header, documented `responses` → the status the
worked example asserts. Each record returns the response `.status` (the deterministic part;
body projection waits for observed-claims). Every one is gated through `certify`, and with
`--verify-against <base-url>` its examples are **run** against a live service (the "gate =
examples vs an emulator" step) — verified-by-default exactly like a hand-authored record. The
exit gate runs against the in-repo reference fake service, whose description is
[`examples/item-store.openapi.json`](../tooling/nl-ingest-openapi/examples/item-store.openapi.json).
**The faithfulness result:** the generated `getItemStatus` and `deleteItem` bodies are
**byte-identical** (same `expr_` address) to the hand-authored GW6 `item_status` / `delete_item`
records — the description contains their full semantic content, so machine generation reproduces
what a human wrote. The net-new `health_check` (an unauthenticated liveness probe, the no-auth /
no-params / no-body case) certifies, is published to Arca, and closes the remote loop:
`orchestrate --node … --intent io/network/http --verify --require-certified --publish --grant
net.read@127.0.0.1` discovered it among five candidates, disambiguated **by signature** (the only
arity-1 one), applied it live → status 200, published the assert; a grantless `verify-claim`
reported it undecidable (testimony) and a granted one re-ran it live and CONFIRMED. Wire-format
depth (response headers, `$ref` schema resolution, query/multipart encoding, non-Bearer auth)
stayed unpulled — the description-to-record path, not full OpenAPI coverage, was the pull
(GW10 has since pulled `$ref` resolution, query/header parameters, and apiKey auth; GW13
client-credentials OAuth; GW14 response headers).

**GW3 — dispatch on message content (2026-07-07): the zero-pull workflow.** The last of the
three original golden workflows — *split a command string, compare its head against known
commands, apply the matching function* — pulled **no new builtins at all**: `str_split` (phase
1), string equality as a `case` over **string-literal patterns** (the `lit` pattern kind the
schema always had), `parse_int`'s `Maybe` for the argument, and direct **application of an
`fn_ref` literal** (the assemble-don't-write primitive that `sort_strings` passes to `foldr`,
here in function position). [`examples/dispatch-command.v0.2.json`](examples/dispatch-command.v0.2.json)
(`dispatch_command : string → Maybe int`) routes `"double 21"` / `"negate 7"` / `"square 6"` to
the commons functions [`double`](examples/double.v0.2.json), [`negate`](examples/negate.v0.2.json),
and [`square`](examples/square.v0.2.json) **by content-address**, and is total: an unknown
command, a missing argument, or an unparseable argument is `None`, never an error. It
**certifies** (typecheck/effects sound; termination/complexity conservatively UNVERIFIABLE
through the opaque `fn_ref` callees, exactly like `sort_strings`) and is published to Arca with
a signed certification. The intent-tag vocabulary gained a blessed **`dispatch/<…>`** category
(`dispatch/command`, `dispatch/variant`) so routers stay discoverable by intent. Demonstrated
end to end against the live node: `orchestrate --node … --intent dispatch --verify
--require-certified --publish` discovered the router, hash-verified the four-record closure
(router + all three callees + bodies), certified it, applied it to `"square 6"` → `Just 36`,
published the assert, and an independent `verify-claim` re-confirmed the claim from the message
address alone. This is the bridge the workflow was designed to be: the dispatch table is
ordinary data (a `case` over strings) and the dispatched-to behavior is ordinary commons
content — the shape a Nova Locutio payload router takes when the payload itself picks the
function. The corpus follow-through landed the same day (curated rows `toggle_on` /
`signal_step` / `cmd_of` / `arg_of` / `run_command` — eval 380 → 390, oracle 390/390 — plus
combinatorial family #46, the string-scrutinee/literal-pattern shapes nothing else taught), and
**paid down a latent round-trip hole as its tax line item**: the pretty-printer emits a
non-negative `int`-kind literal *pattern* as `int(N)`, but the pattern parser rejected that
form (the expression-position twin was fixed long ago), so any `case` over typed int literals
unparsed to a surface its own parser refused — caught by the oracle gate on the new rows, fixed
in the parser with a regression test.

**GW8 — real code into the commons (2026-07-09): ingestion is the workflow.** GW1–7 exercised
hand-authored or description-generated records; GW8 closes the remaining gap — **ordinary
source code** becoming certified, discoverable, trusted commons artifacts with no authoring
step. The target is [`examples/inventory.py`](examples/inventory.py): a small, fully-annotated,
doctested Python inventory module written in exactly the idioms the statement subset now covers
— the bare `d.get(k)` Maybe, `is None` narrowing, a Maybe-returning search loop, plain/guarded
accumulator loops, and a nested flatten. `nl-ingest-py --v2 --emit-dir` lifts all six functions
to records with **nominal `Maybe int` signatures and variant-encoded examples** (a `None`
argument arrives as the `None` variant; a present result as `Just(…)`), **all six certify**,
and `seed_certifications.py` publishes records + signed certifications to Arca. Confirmed
end to end against the live node: semantic search ranks an inventory record first for a
stock-level query; `GET /v0/records/{fn}/certifications` serves the cert; a consumer's own
`nl-validator certified` verdict under a policy trusting the certifier returns **CERTIFIED**;
and the record resolved by hash runs its examples against the ingested body. **The workflow
paid for itself immediately (the GW3 pattern):** the first certify run exposed a typechecker
asymmetry — a *declared* structural-sum result unified with variant-constructing bodies, but
the **nominal `apply(Maybe, [int])`** the adapters emit did not (it never erased to the opaque
`Sum`), so Maybe-*producing* ingested records were ill-typed while Maybe-*consuming* ones
passed. Fixed in `ast_to_ty` (nominal `Maybe`/`Result` applications now erase to `Sum`, the
same rule as `Json` and the structural `sum` kind) with a regression test — the kind of hole
only real ingested records could surface.

**GW10 — description depth (2026-07-10): query strings pull `url_encode`.** GW7 compiled the
description-to-record path with wire-format depth left unpulled; GW10 is the workflow that needs
it — a real search endpoint (`GET /search?q=<term>&limit=<n>`, apiKey-authed, `$ref`-factored
components). The pull is **`url_encode : string → string`**, RFC 3986 *strict* percent-encoding
(unreserved characters pass; every other UTF-8 byte becomes `%XX` uppercase hex — the strictest
form, safe in any URL component): building a query string by raw `str_concat` over caller data
is **unsound** (a space or `&` in the value changes the request), and percent-encoding needs
per-character access the language deliberately lacks, so it enters as a builtin and pays the
verified-by-default tax (evaluator; typecheck `string → string`; the terminate/complexity
first-order linear classes; prover string-**sort** inference but OUT of the SMT fragment, like
`str_lower` — no theory counterpart, so laws over it read UNSUPPORTED, never mis-proved; proptest
string generation). [`tooling/nl-ingest-openapi`](../tooling/nl-ingest-openapi/) gained the
depth: local `#/…` **`$ref` resolution** (parameters, requestBodies, responses, security
schemes, path-item-level shared parameters — cycle-bounded; an external or dangling reference
refuses the operation), **required query parameters** as record parameters (a string value rides
through `url_encode`; an `integer` schema becomes an `int` parameter through `to_string` —
digits are unreserved; parameter *names* are spec-time literals, percent-encoded at generation
time), **required header parameters** (`map_put` by literal name, variable value), and
**apiKey-in-header auth** (`<name>: {{secret:NAME}}`, the placeholder name defaulting to the
scheme key). The refusal boundary is explicit and tested: an *optional* query/header parameter
is omitted with a printed note (the record is the minimal documented call — never a silent
truncation); a multipart-only request body (no deterministic boundary construction — since
narrowed 2026-07-12: multipart now COMPILES with a spec-time boundary constant, and only
no-part-properties / no-required-parts / non-string-part forms refuse; the compiled
`uploadArchive` is in production same day — record + body + example trace + signed cert on Arca
(`fn_10e89106…`), a third-party consumer fetching by address alone replays the multipart POST
offline, grantless/secretless/service-dead → 201),
apiKey-in-query/cookie (a secret placeholder substitutes only inside a *header* value at the
effect boundary — in a query string the credential would enter the URL, hence the record and the
trace), HTTP basic (no base64 builtin), and oauth2/openIdConnect flows all refuse the operation
with a reason. Exit gate: the reference fake service grew the GW10 surface (`/search` +
`/version` under `X-Api-Key`, 400 on an unencoded request target), and the worked example's
query value is deliberately `"hello world"` — the documented 200 **proves the encoding ran**.
`searchitems` (`(string, string, int) → int`) and `getversion` certify and are published to Arca
with signed certifications; the remote loop closed in production (`orchestrate --node … --intent
io/network/http --verify --require-certified --publish --grant net.read@127.0.0.1 --secret
api_key=…` — discovered among seven candidates, disambiguated **by signature** as the only
arity-3, certified, applied live → 200, assert published), a grantless `verify-claim` reported
it undecidable (testimony), and a granted one re-ran it live and CONFIRMED. **Faithfulness
held**: the item-store description regenerates byte-identical bodies through the widened
adapter. Corpus follow-through same day: curated `url_funcs` rows (`encode_term` / `query_of` /
`param_pair` / `search_url` / `encode_all` — eval 390 → 394, oracle 394/394) plus combinatorial
family **#49** (near-bare encodes, single/chained query pairs, int params via `to_string`, the
join-encoded list; corpus19 = 3,195 specs, 0 drops; ftdata19 staged). Residual description
depth — response headers/redirects, multipart, non-local `$ref`s, oauth flows — stays refused,
awaiting a workflow (GW13 has since pulled the client-credentials OAuth flow, GW14 response
headers + in-language redirects, and 2026-07-12 multipart bodies + relative-file `$ref`s; only
the interactive OAuth flows — and URL/escaping refs — remain refused).

**Ingestion sweep, first increment (2026-07-12, same day): a real-world API description
enters the commons.** Every prior description-layer record came from the in-repo reference
descriptions; the sweep's first real target is the **Frankfurter API** (open-source ECB
foreign-exchange rates — public, unauthenticated, a genuinely useful primitive for agents).
Its production OpenAPI 3.1 description compiles **5/5 operations** on first contact — path
parameters (`/{date}`, `/{start_date}..{end_date}`) included — all five certify, and records
+ bodies + signed certifications are on Arca (`fn_35611a01…` `get_currencies` et al.). Two
findings worth their ink: (1) **real-world descriptions document schemas, not examples** —
Frankfurter declares response schemas but no response examples, so the example-conditioned
depth (GW11 body projections, GW12 live-gated traces) honestly refuses and the compiled
records are status-projections; schema-derived depth is a named future pull, *not* silently
faked from a schema the service never promised as a value (pulled by the second increment
below, same day — the value comes from an observation, the schema only licenses and checks it). (2) **Content-address dedup
crossed the fake/real boundary**: `get_latest`'s compiled body hashes identically to the
reference item-store's `getlatest` (`expr_6cf3240c…` — same `GET {base}/latest` status
projection), so the node already had it — two unrelated descriptions, one artifact. The
loop closed live against the real API: `orchestrate --node … --intent query/lookup --expect
200 --grant net.read@api.frankfurter.dev` ranked 7 candidates, applied `get_latest` against
the live ECB service → CONFIRMED, published the observed assert (`msg_bf0dd092…` +
`trc_3a861566…`), and a grantless, secretless `verify-claim` replays it — the commons' first
third-party-checkable claim about a **real production service**. Residuals for the sweep's
next increments: schema-derived response depth (the examples gap above — closed by the
second increment below, same day), the 57 v0.1
surface-typed stdlib records (uncertifiable as-is; `--v2` re-ingestion needs annotated
sources — the measured stdlib boundary says the pull is annotated *library* code, not
CPython), and scale-out to a large description (e.g. GitHub's ~900-operation description —
not yet attempted at the time; the then-current hesitation, that it would publish hundreds of
*thin* status-projections, expired when schema-derived depth landed).

**Ingestion sweep, second increment (2026-07-12): schema-derived response depth — the
examples gap closes.** The first increment's finding was that real-world descriptions
declare response **schemas, not examples**, so the example-conditioned depth (GW11 body
projections, GW16 header projections) honestly refused and Frankfurter's records stayed thin
status-projections. The closure splits the description's promise from the observation's
value, one per doctrine: **a declared 2xx object schema licenses the projections** —
`<opId>Body : … → Maybe Json` plus one typed field projection per declared property that
narrows *soundly* (`string` → `Maybe string` via a `JStr` case, `boolean` → `Maybe bool` via
`JBool`, `object`/`array`/untyped → the raw sub-document as `Maybe Json`; **numeric
properties are noted, never projected** — `JNum` carries an int *or* a float, so a typed
numeric promise cannot be narrowed by pattern alone) — while **the live observation gate
supplies the value** the schema never promised: the records exist only under
`--verify-against` (a v0.2 record needs ≥1 example, and a schema gives nothing honest to put
there), where one execution becomes the worked example, trace-attached and offline-replayable
(the GW12 shape one rung deeper), and the observed document is **held to the declared
shape** — required properties present, declared types match, exactly what the projections
promise and nothing deeper. A description the service does not honor — a required property
it never answers, a type it lies about — **fails the gate and publishes nothing** (both
refusals locked in tests against the in-repo fake service). A response documenting both an
example and a schema takes the example path (spec-time value, no gate needed); the schema
path exists for the example-less reality. Production, against the live ECB service:
**Frankfurter's `ratesOnDate`/`currencies` schemas compile to 5 typed projections**
(`get_latestBody`/`Base`/`Date`/`Rates`, `get_currenciesBody`; `amount` skipped as numeric,
`currencies` map-shaped → whole-document only), all observed, schema-checked, certified, and
on Arca with traces — and the 5 re-gated base records **supersede** the first increment's
ungated ones, because the gate immediately caught a real error: `_example_for` preferred a
documented 404 for *every* GET, but a **no-path-param** GET has no absent-name to reach it —
`get_latest`'s published example asserted a 404 the parameterless call can never produce
(fixed: the minimal call asserts the documented success; path-param GETs keep the
absent-name 404). Two content-address moments worth their ink: the field projections'
observation trace hashes to `trc_3a861566…` — **the same artifact the first increment's
observed assert published**, one observation shared by address across records and sessions —
and the whole-loop close (`orchestrate --node … --intent parse --expect 'Just "EUR"' --grant
net.read@api.frankfurter.dev`) ranked 23 matches down to 8, applied a schema-derived
projection live → CONFIRMED, published `msg_e7757a5b…` + `trc_a8679efc…`, and a grantless,
secretless `verify-claim` by address replays it. Honest note on that rank: all 8 survivors
are effectful (never dry-run — verify-before-run), so fetch order picked
`get_currenciesBody` over the `Maybe string` fits — the same designed boundary the
goal-aware section below records. No corpus change (the GW7 rationale: the narrowing shapes
are family #40's `case parse_json → JObj → map_get →` variant-case, the status-guarded call
family #47/#50's).

**Ingestion sweep, third increment (2026-07-12, same session): the v0.1 tier measured — types
from stubs, examples by execution.** The 57 v0.1 surface-typed stdlib records (the commons'
oldest holdings, 0% certifiable) named `--v2` re-ingestion as their fix, and the measured
boundary said the pull needed *annotated sources*. The closure applies the second increment's
license/observe split to **source code**, with a third source completing the assembly:
**the type comes from the ecosystem's description layer** (`--stubs` — typeshed's `.pyi` grafts
parameter/return annotations onto unannotated source defs, positionally; source annotations
win, `@overload` sets are dropped rather than picked from), **the body comes from the source**
(the existing statement-subset lifting), and **the example comes from a sanctioned execution**
(`--exec-examples` — a fully-annotated, effect-free, lifted, doctest-less function runs once
per type-synthesized argument set, two fixed deterministic palettes, and the real function's
answers become the worked examples; a documented doctest always wins, a hang refuses under a
2s alarm, and `panic` is tolerated only where the body raise-totalized — a raising run IS the
`None`-case example). The faithfulness gate is the point: `run`/`certify` hold the **lifted
body** to the **observed** answers, so a lifting that disagrees with CPython's real semantics
fails rather than publishes — and the published example values are the source's true IEEE
arithmetic (`rgb_to_yiq(0.5, 0.5, 0.5)` = `(0.49999999999999994, 2.6090241078691177e-17, …)`,
which the lifted body reproduces bit-for-bit, 2/2). Production: **`colorsys.rgb_to_yiq` is the
tier's certifiable slice** — stub-typed, source-bodied, execution-observed, certified, and on
Arca (`fn_30fb6b15…`) **superseding its v0.1 twin** (`fn_59b0d6da…`). The rest of the tier is
now *boundary, not backlog*, measured per-function: 10 **body-no-type** (base64's nine lift
but typeshed honestly types them `ReadableBuffer` — a buffer-protocol alias the language does
not carry — and `string.capwords`' stub is genuinely polymorphic, a TypeVar that determines no
value), 10 **doctest-no-body** (statistics — real documented examples over bodies the subset
cannot lift: generators, raising validation), 36 **no-body** (classes, IO, comprehension and
multi-assignment shapes). Adapter tests 35 → 44. The sweep's remaining increment is
large-description scale-out — taken up the same session, below.

**Ingestion sweep, fourth increment (2026-07-12, same session): GitHub-scale — 1,196
operations, zero refusals, and the finding that discovery precision is the scale
bottleneck.** GitHub's production REST description (13 MB, 790 paths, **1,196 operations** —
the largest real-world OpenAPI document in common circulation) compiles in one run:
**1,377 records, 1,377/1,377 certify, zero skipped operations, 95 s wall** including the
per-record certify subprocesses. The honest-refusal machinery never had to fire on the
operations themselves; it spoke entirely through notes: 1,045 optional parameters omitted
(minimal documented calls), 836 declared response schemas not projected (path-parameter
GETs — no spec-constructible success call), 44 non-object response documents, 15 numeric
properties (the JNum narrowing refusal), and Link/Location **header projections generated
from documented examples** on the list endpoints — GitHub documents its pagination header,
so the description layer meets GW15's in-language pagination walkers. 20 operations carry
123 schema-derived pendings; the **live-gated slice** (the parameterless public GETs
`/meta`, `/emojis`, `/rate_limit` — ~25 unauthenticated calls, within GitHub's 60/hr)
materialized **25 records — 3 base + 22 schema-derived projections, including the first
`Maybe bool` field projection in production** (`meta/getVerifiablePasswordAuthentication`),
all observed, schema-checked, certified, offline-replayed, and published to Arca with
bodies + traces + signed certs. Two trace-economy notes: every `/meta` observation
deduplicated to ONE `trc_b2a04ce1…` across all nineteen `/meta`-family records, while `/rate_limit`'s
observations are each their own artifact — its body counts the requests made to it, so
distinct observations are the honest outcome, not a dedup failure. The loop closed
(`orchestrate --intent parse --expect 'Just false' --grant net.read@api.github.com` →
CONFIRMED, `msg_191d5743…` published, grantless `verify-claim` by address replays it) —
and the close IS the finding: the rank held **10 same-sort effectful candidates it could
not split** (never dry-run; every adapter-generated projection carries the same four
intent tags; the coarse expect-sort keeps `Maybe Json` fits for a `Just bool` goal since a
bool is a JSON value at sort level), so fetch order applied the *Frankfurter* currencies
projection against GitHub's base URL — an honest `None` (404), truthfully asserted and
replayable, but a wrong-goal first pick. Compilation scales; **the named residual is
discovery precision**: adapter-generated records need distinguishing intent tags (the GW3
blessed-tag precedent, applied at generation time) and/or orchestrate needs a name-affinity
input, and the expect-sort could be tightened to distinguish variant payload encodings
(`Just false` is never literally produced by a `Maybe Json` body).

**Ingestion sweep, fifth increment (2026-07-13): the National Weather Service — and the `+json`
finding.** The next real-world description is the NWS API (`api.weather.gov` — US government
weather data, public, unauthenticated beyond a required `User-Agent`, genuinely useful to
agents): OpenAPI **3.1**, 66 paths / **66 operations, 66/66 compile and certify** on first
contact, zero refused operations (notes: 169 undocumented response headers honestly not
projected, 99 optional-param omissions, 49 path-param GETs whose declared schemas can't gate).
Its `User-Agent` requirement is *documented as an apiKey security scheme*, so the doctrine
carries it with no new machinery — generated records hold a `{{secret:userAgent}}` placeholder
and the operator supplies the value at run time; traces keep the placeholder. **The finding**:
NWS serves every response as `application/ld+json` — the schema-derived path knew only
`application/json`, so at first contact the projections stayed silent. Production APIs
overwhelmingly serve JSON under RFC 6839 structured-syntax suffixes (`ld+json`, `geo+json`,
`hal+json`), and the `+json` suffix IS the parses-as-JSON promise `parse_json` needs — the
adapter now accepts any `+json` subtype (parameters tolerated; non-JSON types still license
nothing; test both ways, adapter tests 36 → 37). Re-gated live against the real service, the
3-op parameterless slice (`/glossary`, `/alerts/types`, `/alerts/active/count` — a polite
handful of real calls) materialized **12 records — 3 base + 9 schema-derived projections**, all
observed, schema-checked, certified, offline-replayable; trace economy held (ONE observation
trace per operation, shared by address across its projections). Published to Arca: 10 records +
12 certifications + bodies + 3 traces — and the two that did NOT store are the increment's
residual finding: `glossaryBody`/`glossaryGlossary` embed the observed multi-MB glossary
document in their worked examples and drew the store gate's **413** (the node caps request
size) — **observed-value size is a real boundary**; the principled rung is value-by-address
(the gate-free blob store already exists for weights), a named future pull, not a workaround.
(Closed the same day: `examples[].result_blob` + the claim-layer `lit_blob` — both glossary
records live on Arca by address, and the exact loop that 413'd published; see the v0.2 record
and predicate-expression schemas.)
Loop closed in production with the precise generated tag AND a GW17 path-scoped grant
composing: `orchestrate --node … --intent query/lookup/glossary --expect 200 --verify
--require-certified --grant net.read@api.weather.gov/glossary --secret userAgent=…` → **1
match, 2 artifacts fetched, applied live, CONFIRMED**, assert published (`msg_a3ed8839…`;
`trc_2e755474…` deduplicating across its second publishing event), and a grantless, secretless
`verify-claim` by bare address replays it CONFIRMED. The canonical iteration records
(`nth`/`range_from`/`range`, the statement-subset pull) went to Arca the same session with
signed certifications — commons inhabitants like any other. No corpus change (the shapes are
#40/#47/#50's).

**Discovery precision closed (2026-07-12, same session).** Both remedies landed the same
night, and diagnosing them surfaced a third force: the failing broad query had returned
**25 matches for ~30 parse-tagged holdings — the node's discovery-cost cap** — and the
right candidate hadn't even made the returned page, so no rank could have saved it.
(1) **The expect-sort now carries variant payload depth** ([agent-loop.md](agent-loop.md)):
a `Just false` goal requires a declared Just-arm whose payload type matches the payload's
sort, so `Maybe Json` fits drop — they answer `Just (JBool false)`, a different value — while
a caller who states the Json encoding keeps them, and only them. On the exact failing
command this turns the wrong-goal apply into an **honest non-confirm** (all the capped
page's fits correctly drop). (2) **Every adapter-generated record now carries one extending
intent tag** — `<lead>/<its-hyphenated-name>`, e.g.
`parse/meta-get-verifiable-password-authentication` — the GW3 blessed-tag move applied at
generation time (the tag-grammar's 64-char bound is honored by *omission*, never
truncation; the node's verify-then-store gate rejected the first, snake_case attempt with a
422 — the schema doing its job). The retagged GitHub slice supersedes the morning's, and
the demo is the whole point: the **precise query** (`--intent
parse/meta-get-verifiable-password-authentication --expect 'Just false'`) returns **1
match, fetches 4 artifacts (the broad query fetched 61), certifies, applies, and answers
`Just false` — the stated goal — CONFIRMED** (`msg_25e507b9…`, grantless `verify-claim` by
address replays it; the observation trace is `trc_b2a04ce1…` for the third time — one
`/meta` observation, shared by address across three publishing events). Precise tags also
compose with the discovery-cost cap instead of fighting it: specificity moves from the
truncated result page into the query itself.

**Goal-aware discovery in production (2026-07-12): the GW16 skip becomes unnecessary.** GW16
had to *skip discovery* — Arca holds a dozen `(string, string)` fits (status lookups, deleters,
builders, a predicate, the α-equivalent twins) that no argument-signature filter can split — and
the candidate-retry mechanism could only make the blind walk survivable, not smart. With
`--expect` (goal-aware ranking, [agent-loop.md](agent-loop.md)) the same blind command now
discovers correctly on the first pick, demonstrated against production: the baseline run
(`orchestrate --node … --intent io/network/http --verify --require-certified --arg <base> --arg
<body> --grant net.write@127.0.0.1 --secret api_token=…`) ranked **12 signature-compatible
candidates all neutral** (effectful bodies are never dry-run — verify-before-run — and the broad
intent gives no tag/name signal), burned two signed `reject`s on `net.read` fits, and reached a
Location-builder third **by hash order** — right answer, by luck. Adding `--expect
'Just "/things/th_38f2ad4dabfe"'` (the content-derived id is *computable in advance* — the GW14
server-assigned-identity design paying off) extended the signature filter to the **result
position**: 12 candidates → 4 (every int-status and bool fit dropped before any propose — exactly
the ones that had drawn rejects or would have confidently confirmed a wrong-goal result),
`createThingLocation` proposed first, **zero retries**, applied live → CONFIRMED, the observed
assert published (`msg_46dff4e1…` + `trc_696b4bf0…`); a grantless, secretless `verify-claim` by
address **with the service killed** replays it CONFIRMED. The `rank` step records the whole
ordering in the transcript, so the first-pick is auditable, not oracular. Two honest notes: the
survivors include the `Maybe Json` body-projections (a `string` payload *is* a JSON value at the
coarse-sort level), and among the four the winner is still hash-order — both α-twins are correct
(equal normal forms), so the tie is harmless here; splitting same-sort effectful survivors would
need dry-run, which verify-before-run forbids — the designed boundary, not a gap.

**GW16 — description-layer response headers (2026-07-11, same day): the GW7 move applied to
GW14.** With `http_full` in the language, a header the API description *documents* is
compilable knowledge: [`nl-ingest-openapi`](../tooling/nl-ingest-openapi/) now reads
`responses[].headers`, and a header declared **with a documented example** on the status the
worked example asserts yields a header-projection record **`<opId><Header> : … → Maybe
string`** — the call bound once (projecting two fields off two calls would perform the effect
twice), status-guarded to exactly the documented response, `map_get` of the **lowercase** name
(the canonical decode). A declared header *without* an example is noted and refused — a promise
the description does not make (the reference description's `X-Request-Id` exercises this). The
reference item-store description grew the GW14 surface (`createThing` — POST, 201 +
`Location: /things/th_44136fa355b3`, the content-derived id for the documented `"{}"` body —
and `getLatest`, the 307 whose `Location` is a redirect target), and the live gate (GW12)
*proves the documented example is what the service really answers* — each example runs once,
must reproduce, and carries its trace. **The faithfulness result, one rung above GW7's
byte-identity:** the generated `createThingLocation` and the hand-authored GW14 `create_thing`
differ only in a parameter name (`body` vs `v`), so their **canonical normal forms coincide**
(`normalize --hash` → the same `expr_cc4ddae9…`) — α-equivalence, decided solver-free: the
description holds the hand-written workflow record's full semantics. (The GW7 byte-identity
also still holds: `getItemStatus` regenerates as `expr_19ea0b5f…` through the widened adapter.)
Production: the four net-new records + bodies + example traces + signed certs are on Arca; a
signed `apply` request addressed to `createThingLocation` **by content-address** was fulfilled
live under grants (`respond` — discovery was deliberately skipped: Arca now holds several
`(string, string)` fits including the α-equivalent hand-authored twin, which no
argument-signature filter can split), yielding the observed assert `msg_54361c9d…` +
`trc_42025dcf…`; a grantless, secretless `verify-claim` by address with the service killed
replays it CONFIRMED. No corpus change (the description layer isn't corpus material — the
header-consumption shapes are already family #50, the GW7 rationale). Residual: multipart
bodies, non-local `$ref`s, interactive OAuth flows — unchanged (multipart + relative-file
`$ref`s since pulled, 2026-07-12; interactive flows remain the honest boundary).

**GW15 — pagination (2026-07-11, same day): the Link header is data, and the zero-pull proves
it.** GW14's design bet — exposing headers makes the header-driven wire idioms *in-language
code* — gets its proof on the very next workflow: *fetch every page of a collection by following
the RFC 8288 `Link` header*, and the pull is **zero new builtins** (the second zero-pull after
GW3). A `Link` value (`</list?page=2>; rel="next", …`) is a STRING, and parsing it composes
already-taught pieces: [`examples/link-target.v0.2.json`](examples/link-target.v0.2.json)
(the URL between `<`/`>` of one segment — split/tail/head with null guards, total through
`Maybe`), [`examples/next-link.v0.2.json`](examples/next-link.v0.2.json) (`filter` with an
inline `str_contains` lambda over the comma-split segments picks the `rel="next"` one — page 2's
header deliberately carries `rel="prev"` FIRST, so substring-matching the whole value would be
wrong), [`examples/next-of.v0.2.json`](examples/next-of.v0.2.json) (the response-level
projection over `http_full`'s headers map), and
[`examples/fetch-pages.v0.2.json`](examples/fetch-pages.v0.2.json) (`(string, string, nat) →
List string` — the depth-bounded walk that collects each page's body and follows `next_of`;
`net.read` only; the last page has no `rel="next"`, so the walk ends by ABSENCE, not by
exhausting its bound). The chain composes **by content-address** (`fetch_pages` → `next_of` →
`next_link` → `link_target`, each an `fn_ref` — assemble, don't write), which surfaced one real
tooling gap, promptly closed: `eval` gained `--records`, so a *composed* body can have its
trace captured exactly as `run --records` executes it (and `seed_certifications.py` now passes
the records directory through to `certify`, so a composed record's effects certify SOUND — the
pure callees fold in — instead of UNVERIFIABLE-by-unresolved-callee). All four records certify
and are on Arca with signed certifications; `fetch_pages`' examples carry traces and replay
offline (service dead). The remote loop closed in production: `orchestrate --node … --intent
query/pages --verify --require-certified --publish` fetched the record **and its whole fn_ref
chain** by content-address (hash-verified), certified it, walked the three live pages →
the full body list, and published the observed assert (`msg_c6860072…` + `trc_f52d8643…`); a
grantless `verify-claim` by address with the service killed replays it CONFIRMED. Corpus
follow-through same day: curated `link_funcs` rows (`link_target` / `segments_with` /
`first_with` — eval 404 → 410, oracle 410/410) plus combinatorial family **#51**
(segment-filter shapes: the split-then-filter-with-a-lambda composite and its null-guarded
head/count variants, which no other family emitted — `str_contains` only ever appeared as a
bare predicate; corpus21 = 3,218 specs, 0 drops; ftdata21 staged). Pagination, like redirects,
is now a *library* concern — the builtin surface didn't move.

**GW14 — response headers (2026-07-11): server-assigned identity pulls `http_full`, and
redirects stay in-language.** The GW6 fake service deliberately used CLIENT-chosen names because
the real REST idiom — *POST, and the server tells you where the resource lives* — was
inexpressible: the `Location` answer arrives in a response HEADER, and `http`'s
`{status, body}` result drops headers on the floor. Changing `http`'s result shape was a
non-starter (that shape is baked into certified records, observed asserts, and exact-consumption
traces already published — a shape change silently re-semantics content-addressed artifacts), so
the pull is a SECOND general request builtin,
**`http_full : (string, string, Map string string, string) → {status: int, headers: Map string
string, body: string}`** — the same wire call (same method-decided effect split, host-scoped
grants, secret/oauth placeholders; the effects walker refines its literal methods identically)
with the response headers surviving as a canonical map: names lowercased (HTTP names are
case-insensitive; lowercase is what `str_lt`'s code-point order sorts sanely), values
OWS-trimmed, duplicates comma-joined in arrival order. **Redirects are deliberately NOT builtin
machinery**: exposing headers makes redirect-following ordinary in-language code — as are
pagination (`Link`), caching (`ETag`), and rate limiting (`Retry-After`) later — so the builtin
returns a 3xx as-is. Everything above the builtin is certified records:
[`examples/location-of.v0.2.json`](examples/location-of.v0.2.json) (the pure header projection —
`map_get "location" r.headers`, absence is `None` not an error),
[`examples/create-thing.v0.2.json`](examples/create-thing.v0.2.json) (POST → `Just` the assigned
Location on 201), [`examples/follow-redirect.v0.2.json`](examples/follow-redirect.v0.2.json)
(**bounded** recursive following — `nat` depth, 301/302/303/307/308 with a `location` present,
else the response's own status; `net.read` only), and
[`examples/thing-roundtrip.v0.2.json`](examples/thing-roundtrip.v0.2.json) (`(string, string) →
bool` — POST → project Location → GET it (status + body must match) → DELETE → verify-gone: the
self-cleaning predicate whose middle leg is REACHABLE ONLY by reading a header). The fake
service grew the GW14 surface: `POST /things` assigns `th_<sha256(body)[:12]>` — genuinely
server-chosen yet deterministic, so runs replay byte-identically — answering 201 +
`Location`, plus `GET /latest` → 307 → `/health` (the one-hop redirect). All four records
certify (the per-verb effect split reads SOUND through `http_full`) and are published to Arca
with signed certifications; their effectful examples carry **traces** (GW12), so `run` checks
them offline — verified with the service dead. The remote loop closed in production:
`orchestrate --node … --intent predicate --verify --require-certified --publish` discovered
`thing_roundtrip` among 21 candidates (the only two-string-argument predicate), certified it,
applied it live → `true`, and published the observed assert
(`msg_c190883f…` + `trc_84829263…`); a grantless, secretless `verify-claim` by address **with
the service killed** replays it CONFIRMED (GW11 scope: deterministic consequence of the
publisher's observations). Corpus follow-through same day: curated `header_funcs` rows
(`location_of` / `header_of` / `header_or` / `is_redirect` / `next_url` — eval 394 → 404, oracle
404/404) plus combinatorial family **#50** (near-bare `.headers`-then-`map_get` chains,
Maybe-cased defaults, presence predicates, status-guarded Location lookups, base-joins; corpus20
= 3,211 specs, 0 drops; ftdata20 staged). Residual wire-format depth: multipart bodies,
non-local `$ref`s, interactive OAuth flows — still refused, awaiting a workflow (the first two
since pulled, 2026-07-12).

**GW13 — OAuth2 client-credentials (2026-07-11, same day): the largest refused auth style joins
the effect-boundary doctrine.** Real machine-to-machine APIs overwhelmingly authenticate by
OAuth2 client-credentials, and GW10 refused all of OAuth2. The apparent collision — a
runtime-fetched token is *data*, and credentials must never be data — dissolves the same way
secrets did: the record carries only a **symbolic identity** (`Authorization: Bearer
{{oauth:NAME}}`), the operator supplies `--oauth NAME=token_url|client_id|client_secret`
(available on eval/run/respond/orchestrate/verify-claim), and the token exchange (RFC 6749 §4.4,
form-encoded, values percent-encoded by the same RFC 3986 encoder behind `url_encode`) happens
**inside the live effect boundary** — cached per evaluation, never a language value, never in a
record, never in a trace, so replay needs no identity at all. The token-endpoint round-trip is
credential *machinery*, untraced for the same reason a TLS handshake is, and operator-opted by
naming the endpoint. **Client-credentials is deliberately the only flow carried**: every other
OAuth2 flow (authorizationCode, implicit, password) needs an interactive principal the effect
boundary cannot supply — the adapter refuses them by name, tested. Exit gate: the fake service
grew a `/token` endpoint whose issued bearer is DISTINCT from the static one (a passing gate
proves a real exchange happened, not a replayed secret); the reports-service description compiles
`getReportSummary` + its body projection, both certify, pass the live gate with traces attached,
and replay offline with no service, no secrets, and no identity — while the `authorizationCode`
operation refuses honestly. Composes with GW11/GW12 out of the box: the oauth-authed record's
observed asserts and trace-carried examples are third-party-checkable like any other.

**GW12 — replay-checkable examples (2026-07-11, same day): the observed-claim move, applied to
records.** GW11 made effectful *asserts* third-party-checkable; a record's worked *examples* had
the identical problem — an effectful example could only be checked live (grants + secrets + a
reachable service), so a commons consumer fetching `put_item` took its examples on faith. The
pull is one optional field: an example may carry `trace: trc_…` (the same first-class trace
artifact), and `run` checks such an example by **replay** — the trace resolves through the same
link map that resolves `fn_ref`s (local `build_link_map` and the node crawl both already index
traces since GW11), effects served from the record, **no grants, no secrets, no live service**,
exact consumption required. Emission is the OpenAPI adapter's live gate restructured: for an
effectful record each example runs exactly ONCE (previously the gate could double-execute a
mutating example), must reproduce its documented result, and its observed trace is attached —
re-addressing the record — after which the adapter re-checks the examples by secretless replay,
proving the consumer's offline check works before publishing. Pure examples never carry traces
(the offline generation path is byte-stable — faithfulness held). Honest scope unchanged from
GW11: a replayed PASS = the documented result follows deterministically from the publisher's
recorded observations. Additive schema field, no existing hash moves.

**GW11 — observed claims (2026-07-11): effectful asserts become replay-verifiable, and the
description layer projects response bodies.** Two prior milestones pointed at the same missing
piece: GW6 left an effectful assert as the signer's *testimony* (grantless `verify-claim` =
undecidable, the honest verdict), and GW7 deliberately returned only the response `.status`
because a claim about a body was unverifiable words. The pull is at the *message* layer, not the
language: the **`observed` claim kind** (claim-expression.schema.json) — the ordinary result
predicate *conditioned on the run's recorded effect trace* by content-address — plus the **trace
as a first-class commons artifact** (`spec/trace.schema.json`, `trc_…`, hashless and
self-addressing like a body; the node gates and serves it like one). The machinery was already
sufficient: replay bypasses grants by construction, matches effects by name and sequence, and
traces keep `{{secret:NAME}}` placeholders — so `verify-claim` on an `observed` claim resolves
the trace (locally or over the node, hash-verified) and **replays the computation with no effect
grants and no secrets**, requiring exact trace consumption (a leftover or mismatched observation
fails the claim rather than confirming a prefix). The honest scope is stated everywhere:
replay-CONFIRMED = *the result follows deterministically from the recorded observations*; the
observations themselves remain testimony, priced by the trust model. Purity stays observable — a
pure fulfilment emits the plain `predicate` claim, byte-identical to before. The unblocked GW7
residual landed the same day: the OpenAPI adapter emits **body-projection records** — an
operation whose documented 2xx response carries an `application/json` **example** (spec-time
knowledge of the payload) yields `<opId>Body : … → Maybe Json`, `parse_json` over the response
body, worked example `Just(<the documented payload>)`, emitted only where a deterministic
success example is constructible from the spec alone (a bodyless GET without path parameters);
field access composes in-language via the certified `json_get`/`json_path` records (principle 4
— expose the payload as data, never enumerate fields). Exit gate: `getversionbody` certifies and
its example passes live; applied under `--grant net.read@127.0.0.1 --secret api_key=…` it yields
an `observed` assert of `Just(JObj({version: JStr "1.0.0"}))` whose trace keeps the placeholder —
and a verifier with **no grants and no secrets** replays it CONFIRMED. No new language surface,
no new corpus family (the message layer isn't corpus material; parse/projection shapes are
already families #40/#47). Residual: `observed` claims for `orchestrate`'s multi-stage pipelines
carry one trace per stage (built); trust-gated grants and path constraints were the last
designed-not-built residual — closed by GW17 (2026-07-13, below).

**GW17 — operator hardening on an untrusted commons (2026-07-13): trust-gated grants and path
constraints, the named residual, built.** The scenario the residual always implied: an operator
runs the loop against an open commons holding functions of mixed provenance, and wants to state
*both* "I perform `net.read` only on behalf of code someone I trust has certified" *and* "and
only against this service path" — the two variables of the standing SSRF-shaped caveat, bounded
independently. Two pieces, one enforcement rule. **Path-scoped grants**: the grant scope grammar
extends past the host — `--grant net.write@api.example.com/v0/things` — and fs grants scope by
directory the same way (`fs.read@/data`); the runtime scope is `host[/path]` for net and the
file path for fs, matched SEGMENT-ALIGNED at the effect boundary (`/v0` covers `/v0/things`,
never `/v0things`; query/fragment/port stripped), one rule for host, host+path, and fs scoping —
and the legacy `http_get`/`http_post`/`read_file`/`write_file` builtins now carry scopes too (a
host-scoped grant previously never satisfied them, a gap the unification closed). **Per-function
trust-gated grants**: `--grant-certified <effect[@scope]>` (on `respond` and `orchestrate
--verify`, requiring the policy that gives "certified" meaning) counts toward a target's
effective grant set only when `certification_verdict` says a certifier the operator's policy
trusts has certified that function — the *third-party* verdict, deliberately distinct from the
loop's own local certify step (local certification proves the declared metadata honest; it
cannot tell the operator whether anyone they trust vouches for the code). The per-candidate
decision lands in the transcript as a `grants` step (unconditional set, gated set, gate
open/closed, reason) — auditable like `rank`. Exit gate, live against the fake service: the same
`orchestrate --verify` command over `spec/examples` with `--grant-certified
net.read@127.0.0.1/items` and a vouched-but-uncertified `item_status` drew the policy-shaped
reject with the gate recorded **closed** ("no certification found"); adding one signed
certification from a policy-trusted certifier flipped the gate **OPEN** and the run applied live
→ observed 404 assert + trace → **CONFIRMED**; re-scoping the same certified grant to
`…@127.0.0.1/reports` kept the gate open but the effect boundary refused the call (a signed
reject again — policy, not breakage), and the eval-level error names the offending scope
verbatim. The spec's old skepticism ("they discriminate on the wrong variable") resolved into
the design: trust-gating discriminates on the function, path-scoping on the arguments — they
compose precisely because neither substitutes for the other (spec/agent-loop.md §Scope). No new
language surface, no schema change, no corpus material (grants are operator configuration, not
bodies).

**GW18 — a description format that is not OpenAPI-shaped (2026-08-27): GraphQL, the second
description-layer adapter, and the zero-pull that closed its one builtin question.** Every
description-layer result so far went through `nl-ingest-openapi` — Discovery→Swagger→OpenAPI
(gcp) and Smithy→OpenAPI (aws) both landed there unchanged, so "format-plural" had only been
tested on formats that *are* OpenAPI after a projection. A GraphQL introspection schema describes
**types**, not operations (no verbs, paths, statuses or documented values), and the client
composes the request as a *document*. [`tooling/nl-ingest-graphql`](../tooling/nl-ingest-graphql/)
compiles one **observation-gated projection** per root `Query` field (`data.<field>`, `Maybe Json`)
plus one typed projection per scalar leaf of an object result (`String`/`ID`/enum → `Maybe string`,
`Boolean` → `Maybe bool`; numerics noted, never projected — the `JNum` rule), the selection set
derived deterministically (argument-free scalar leaves, objects to `--select-depth`). The one
place a new builtin looked necessary — encoding caller data into the document/JSON variables,
the exact unsoundness GW10 pulled `url_encode` for — is closed by **composition**: the document
is a spec-time literal (percent-encoded at generation time, as a query-parameter *name* is) and
the variables are a `Json` **value** (`JObj (map_put "code" (JStr code) map_empty)`) serialized
by `render_json`, so caller data never meets a `str_concat` (a zero-pull, GW15's kind). Three
things the format changes are carried honestly: the **transport is undeclared** (`--transport
get|post`, the operator's fact; `GET` → `net.read`, `POST` → `net.write` by the method rule —
examined and *kept*: the effect is what the evaluator performs, "query" is testimony), **nothing
is spec-derivable** (200 for success, absent name and validation failure alike; no leaf status
record exists, the whole corpus is an observation — `--observe-arg` is the only value channel
for a parameterised field, and an *optional* argument bound by the operator is *included*,
since a schema whose arguments are all nullable may still require one — AniList's 400
"requires at least 1 argument", inexpressible in the description), and **absence is a value**
(`Just JNull` at an absent name where the server spells it so; AniList answers 404 instead, and
the gate records what *this* server does). The gate learned one thing an emulator can never
teach — a public service counts requests: 142 projections were 142 calls and AniList answered
429 — so **one live call per distinct document serves every sibling projection by
`eval --replay`** of its trace (same observation, same `trc_` address), failures shared, `--pace`
between calls. Measured 2026-08-27 ([`evolution/graphql-poc`](../evolution/graphql-poc/)):
Countries 6 root fields → 21 records from 6 calls, all certified + offline-replayed, the
249-country list by address (338 KB); Rick & Morty 9 → 27 from 9 calls at depth 2 (depth 1
refuses 3 — a paginated API's data sits one object down); AniList (POST-only) 27 query roots +
29 mutations → 23 compiled, 142 licensed, 37 materialized from 20 paced calls, every remaining
failure description-level. Unions refuse (inline fragments = the next rung); mutations refuse
by rule (the world-state site for GraphQL, unmeasured). The doctrine transferred intact; the
code did not — the unit of reuse is the doctrine and `ingest-common`, not the OpenAPI adapter.

**GW19 — the protocol most of AWS speaks (2026-10-06): Smithy models with the `awsJson` protocols,
the third description-layer adapter, and the rejected call as a mutating verb's effect-free
case.** The `aws-sdk-poc` route (Smithy → `smithy-cli` OpenAPI projection → `nl-ingest-openapi`)
exists only for `restJson1` services; ECS, ECR, Cloud Map, Global Accelerator and Cloud Control
speak **awsJson1_0/1_1** — one endpoint, every operation a `POST`, the operation in the
`X-Amz-Target` header, JSON in and out — and the projection fails on them outright. [`tooling/
nl-ingest-smithy`](../tooling/nl-ingest-smithy/) reads the JSON AST directly (operations reached
through the service and its resource tree) and compiles one record per operation as
`(base, input: Json) → int` plus, for a read observed at a success, the output document and its
typed top-level members (the GraphQL leaf rules). Three facts shape it. (1) **The input is one
`Json` parameter**: a provisioning call's members are mostly optional, so the "minimal documented
call" would be useless; `render_json input` is the body (the GW18 zero-pull reused), and the
model's `required` members become a *contract* rather than a parameter list. (2) **The effect is
`net.write`, measured, not assumed**: the method rule classes every awsJson call as a write, and
the `readonly` trait that could refine it is unreliable in the models themselves — ECS marks 29 of
77 operations, the other four services mark **none** — so a trait the description may omit
licenses nothing about the effect; it (or an operator's `--readonly <glob>` declaration) licenses
only *observing* an operation and the `query/lookup` tag. (3) **Nothing is spec-derivable**
(success is always 200; the validation error is not modeled), so every record is an observation —
and the model decides *which call* is observed: readonly + no required member → `{}` is valid,
expect 200; **any operation with a required member → `{}` violates the description's own
contract, so the service must reject it before acting** — expect a non-2xx with an error
`__type`, record that status. That second row is the constructive half aws-sdk-poc finding 3
lacked: `CreateService {}` costs nothing, changes nothing, and proves the record speaks the
protocol — the proposal-02 move (`DELETE` at the absent name) carried to creates. A 2xx to `{}`
fails loudly as a lying description (for a mutating verb: an effect may have occurred). What
remains refused is honest: a mutating operation with **no** required member (`CreateCluster`,
whose empty input really does create a cluster) has no effect-free call; `--observe-effect
<Op>.input=<json>` is the explicit opt-in that performs it once as the example, and
`--observe-arg` observes a readonly operation at real server state. Measured offline on the five
models (`aws/api-models-aws` 7eb6ab98): ECS 72/77 plan (106 records licensed), Global
Accelerator 51/56, Cloud Control 7/8, ECR 46/58, Cloud Map 27/30 — every refusal an unmarked read
or a valid-empty-input mutator. Live against the in-repo fake service's `/rpc`: all four rows of
the table observed, a required-violating `PutItem {}` verified to change nothing, two lying
services failing the gate with the stated reasons. The live half ran the same day
([`evolution/aws-ecosystem-poc`](../evolution/aws-ecosystem-poc/)): 258 records gated against five
real services from 221 calls with nothing created, and then a whole two-region ecosystem (network,
IAM, ECS on EC2, blue/green load balancing, Postgres primary + cross-region replica, an
accelerator, CloudFront) provisioned, canary-deployed, and torn down through 96 hand-authored
records over this adapter's vocabulary, sequenced in `check-plan`-verified plans. Three language
pulls came out of it: `sleep` (a bounded `time` effect, so a poll over an asynchronous control
plane can pace itself), `{{secret:NAME}}` placeholders in request **bodies** (RDS takes the
master password in its payload), and a 60 s evaluator HTTP timeout (control planes are slow).

- **Corpus/model arc**: string (then map, then Json) combinatorial families through the verify
  gate; retrain the reference tiers; the broaden→retrain→measure loop is documented and cheap.
- **Ingestion**: map source-language string/dict idioms onto the new builtins in
  `nl_body.py` (+ the Rust/Haskell/TS adapters) — this is where "deeper ingestion fidelity"
  resumes, now with somewhere to land.
  *Strings: DONE for the Python adapter (2026-07-04).* A known-string inference rooted in
  `str`-annotated parameters drives the type-dependent translations a syntactic adapter can't
  otherwise decide: `+` → `str_concat`, `len` → `str_length`, `s.split(sep)` → `str_split(sep,
  s)` (receiver/argument swap onto the separator-first builtin), `sep.join(xs)` → `str_join`,
  `in` → `str_contains`, `str(n)` → `to_string`, and **f-strings** (`f"n={n}"` →
  `str_concat("n=", to_string(n))`; conversions/format specs honestly out of subset).
  Demonstrated end to end: a 6-function module (concat, split-count, rejoin, membership,
  labeling) plus an f-string function ingest to executable bodies that run 14/14 doctest-mined
  examples. Unannotated code keeps its numeric/list reading; a wrong guess fails the example
  gate rather than shipping wrong. *TypeScript too:* a `: string` parameter annotation roots the
  same inference through the shared expression translator, with the TS-native spellings mapped —
  `s.split(sep)`, the array-order `xs.join(sep)` (separator still lands first), `s.includes(x)` →
  `str_contains`, `String(n)` → `to_string`, and `+`-concatenation.
  *Dicts: the TOTAL subset is DONE for Python (2026-07-04).* A `dict`/`dict[...]`/`Mapping[...]`
  annotation roots a known-dict inference: `d.get(k, default)` → `case map_get(k, d) of {Just(v)
  => v; None => default}`, `k in d` → the has-key case, `len(d)` → `map_size`,
  `sorted(d)`/`sorted(d.keys())` → `map_keys` (sound precisely because `map_keys` is sorted).
  Dict example values encode as the `map` value kind when the signature expects `Map …` (or the
  keys aren't identifier-shaped); identifier-keyed dicts without a Map expectation keep the
  historical record encoding, so existing ingested hashes are stable. Demonstrated: a 4-function
  config module runs 8/8 doctest examples over real map values. **Deliberately out of subset:**
  `d[k]` (raises). *(The bare 1-arg `d.get(k)` was originally excluded pending the `None`↔`Maybe`
  example-mapping decision; that decision was taken 2026-07-09 — see the boundary entry below —
  and the bare get is now in subset as `map_get`'s Maybe.)* The Haskell body subset
  (flat token applications, no method calls) has no string/dict surface to map yet.
  *Rust too (2026-07-05):* the Rust adapter's own lifter roots a known-string inference in
  `&str`/`String` parameter types — `+` → `str_concat`, `s.len()` → `str_length` (bytes vs
  scalars agree on ASCII; a non-ASCII doc-test fails the gate), `s.contains(x)` →
  `str_contains(x, s)`, `s.is_empty()` → `str_length = 0`, `n.to_string()` → `to_string` (and
  the identity on an already-string receiver). `format!` (a macro) and iterator-returning
  `.split()` stay out of subset. Verified by hash equality: four doc-tested Rust functions emit
  exactly the expected translated body addresses, and the lifted bodies evaluate correctly.
  *Rust tuples + Option/Result (2026-07-09):* the Rust body lifter gained tuple construction
  `(a, b)` and variant construction — Rust's `Some(e)`/`None` become Nova's canonical `Just`/`None`
  (the `Maybe` constructors every builtin — `map_get`/`parse_int`/`parse_json` — produces, so a
  Rust-ingested optional matches a Nova-computed one and a Python-ingested one), `Ok`/`Err` shared.
  This also **fixed a latent cross-adapter inconsistency**: the Rust value layer had been encoding
  a doctest `Some(3)` as a `Some`-tagged variant, which no Nova `Maybe` operation ever produces —
  now `Just(3)`. So `add_sub` (`-> (i64, i64)`) and `bump` (`-> Option<i64>`) ingest to records with
  a `(int, int)` / `Maybe int` type and a tuple / `Just` example.
  *Rust statement subset (2026-07-10):* the Rust lifter left single-expression bodies behind — a
  `block_to_body` statement translator (mirroring the Python adapter's) brings it to `if`/`else`
  (→ `case` on the bool; Rust conditions are statically boolean, so no truthiness guard is needed),
  `let` bindings (plain, annotated `let x: T = e`, and tuple-unpacking `let (x, y) = e` → a one-arm
  `case`), and `match` (→ `case`, with `Some`→`Just`/`None`/`Ok`/`Err`/literal/wildcard/binder/tuple
  patterns; arm guards and or-patterns stay out). Verified by execution: `sign` (nested if/else),
  `abs_diff` (let + if), and `unwrap_or` (match on an `Option`) lift, wrap in a lambda over their
  parameters, and evaluate correctly against their doctest values.
  *Rust iterator chains (2026-07-10):* Rust's *idiomatic* way to work a collection is the functional
  iterator chain, which maps directly onto Nova's `map`/`filter`/`foldl` — more natural than an
  imperative loop. The lifter now translates `xs.iter().map(|x| e).collect()` → `map(\x -> e, xs)`,
  `.filter(|&x| p)` → `filter`, `.fold(init, |acc, x| e)` → `foldl`, `.sum()`/`.product()` → the
  numeric-identity fold, `.rev()` → `reverse`, `.count()`/`.len()` → `length`, with the adapter
  methods (`iter`/`into_iter`/`cloned`/`copied`/`collect`/`by_ref`) transparent and deref (`*x`) /
  reference closure params (`|&x|`) stripped (Nova has no references). `sum_squares`
  (`map(|x| x*x).sum()`) and `positives` (`filter(…).cloned().collect()`) ingest, and the map/filter/
  sum/fold/rev forms all evaluate correctly against their examples.
  *Rust accumulator `for` loop (2026-07-10):* the imperative counterpart — `let mut acc = init;
  for x in src { acc <op>= e }` (or `acc = update`) → `let acc = foldl(\acc x -> update, acc, src)`,
  the same shape the Python translator produces (single-statement loop body; `+=`/`-=`/`*=`/`/=`/`%=`
  and string `+=`). `sum` and `prod` lift and evaluate to 10 / 24. With this the Rust lifter reaches
  the Python adapter's fidelity for the common single-body shapes; the honest residuals it shares
  with Python (or that are Rust-specific) are `while`, guarded/append/nested loop variants, and
  tuple-destructuring loop targets — future increments if a target needs them.
  *Rust bodies are now runnable (2026-07-10):* the lifter's output is **lambda-wrapped over the
  parameters** — the canonical runnable form the Python adapter emits — instead of a bare
  free-variable expression, so `nl-validator run`/`certify` can apply the mined examples. `nl-ingest
  --emit-dir <dir>` writes each record as `<fn_hash>.json` and each lifted body as `<expr_hash>.json`
  (the Python adapter's `--emit-dir` counterpart), so a Rust module's records execute end to end.
  Demonstrated by an in-process **executable-corpus test** over a nine-function sample
  ([`tooling/validator/fixtures/sample_ingest.rs`](../tooling/validator/fixtures/sample_ingest.rs) —
  spanning if/let/match, iterator chains, an accumulator for-loop, tuple return, and an `Option`):
  every function ingests, its body lifts, its `body_hash` matches that body, and its doctest examples
  evaluate to the mined results. (This moved every Rust body_hash — the pre-existing bare form was a
  v0.1-era artifact from before executable bodies; no committed record depended on it.)
  *Statement subset widened (2026-07-07):* the honest 9/57-stdlib finding is a control-flow gap
  (real library code is multi-statement, not single-expression), and the two most common loop
  shapes the single-statement translator couldn't reach are now in: a **guarded accumulator**
  `for x in xs: if c: acc <op>= e` → a `foldl` whose step is `case c of true => acc <op> e; false
  => acc` (sum-of-positives, count-matching), and a **list-building loop** `out = []; for x in
  src: out.append(e)` → `out = map(\x -> e, src)` (with a guard, `map` over `filter`; append onto
  the prior accumulator, so `append(nil, L) = L` makes a `[]`-seed collapse cleanly), plus **list
  literals** (`[]` → `nil`) as the seed. All reuse existing builtins (`foldl`/`map`/`filter`/
  `append`/`cons`), no evaluator change, and — a load-bearing invariant — the unguarded
  single-statement fold's output is unchanged, so no previously-ingested hash moves. Ten sample
  functions (the original five + `sum_positives`/`count_evens`/`doubled`/`keep_positive`/
  `squares_of_evens`) ingest and run against their doctests. Honest residuals still out of subset:
  multi-accumulator loops (a tuple accumulator), early-`return`-in-a-loop (search/`any` — a fold
  can't short-circuit), `while`, tuple-unpacking `for`, nested loops.
  *Search loops (2026-07-09):* early-`return`-in-a-loop — the top residual, and the ubiquitous
  find/`any` idiom — is now in. A fold indeed can't short-circuit, but in a **pure total**
  language the short-circuit is unobservable, so find-first *is* `head` of the guarded sublist:
  `for x in xs: if c: return e` (+ the block after the loop as the not-found branch) →
  `let hits = filter(\x -> c, xs) in case null(hits) of true => <after-loop>; false =>
  let x = head(hits) in e`. Existing builtins only; the `hits` binder is freshened past any
  colliding name; a tail that *reads* the loop variable after the loop (bound to the last
  element in Python, unbound here) is refused rather than silently mistranslated. Three more
  sample functions (`first_negative`/`contains`/`double_first_even`, thirteen total) ingest and
  run against their doctests. Residuals now: multi-accumulator loops (a tuple accumulator),
  `while` (non-structural), tuple-unpacking `for`, nested loops.
  *Multi-accumulator loops (2026-07-09):* the "needs a tuple accumulator" residual falls to the
  same purity argument — the body language has no record/tuple *construction*, but **independent**
  accumulator statements don't need one: `for x in xs: s += e1; c += e2` → one `foldl` per
  accumulator (`let s = foldl(…s…) in let c = foldl(…c…) in …`), since re-walking the list N
  times is unobservable in a pure total language. Exactness is guarded, not assumed: an update or
  the loop guard reading *another* accumulator (which in Python sees a mid-loop value no separate
  fold reproduces), or the same accumulator twice, is refused. Two more sample functions
  (`sum_minus_count`/`even_sum_and_count`, fifteen total) ingest and run against their doctests.
  Residuals now: *dependent* multi-accumulator loops (those genuinely need in-language record
  construction), `while` (non-structural), tuple-unpacking `for`, nested loops.
  *Nested list-building loops (2026-07-09):* the flatten/flatMap idiom
  `for x in xss: for i in <inner(x)>: out.append(e)` → a `foldl` of per-row appends,
  `out = foldl(\out x -> append(out, map(\i -> e, [filter] inner)), out, xss)` — inner guard
  filters the row's batch, outer guard filters the outer source, seed is the accumulator's prior
  value so the `[]` seed still collapses. Refused: the element/guards *reading* the accumulator
  mid-loop (a fold step sees only its own batch, not Python's growing list). The
  read-the-loop-variable-after-the-loop honesty guard was also hoisted to cover **all** loop
  shapes (previously only the search loop refused it; the accumulator/append shapes silently
  dropped Python's last-element binding). Two more sample functions (`flatten`/`evens_of_rows`,
  seventeen total) ingest and run against their doctests. Residuals now: *dependent*
  multi-accumulator loops, `while` (non-structural), tuple-unpacking `for`, deeper loop nesting
  (three levels) and nested loops whose inner statement is not an append.
  *Where the boundary actually is (2026-07-09, measured):* a survey over six pure-leaning stdlib
  modules (87 public functions: statistics/bisect/heapq/textwrap/string/operator) found the loop
  widenings unlock **zero** stdlib functions — real stdlib bodies fall out of subset *earlier*, on
  partiality (`raise`, ~9), truthiness `if`s (~7), `is None` (~23 uses — the `None`↔`Maybe`
  boundary decision, still not taken), tuple assignment, subscripting, and `while`. The one
  operator gap worth closing was Python `//` (14 uses): it now maps to the same Euclidean `div` as
  `/` — floored and Euclidean division agree whenever the divisor is positive, and a wrong guess
  fails the example gate, the contract the `%` → `mod` mapping already carries (lifts
  `operator.floordiv`/`ifloordiv`, 20→22 of 87). **Conclusion: the statement-subset thread is at
  its honest boundary** — textbook loop idioms are fully covered (seventeen-function executable
  corpus), and the remaining stdlib gap is not control flow but partiality and the `Maybe`
  boundary, i.e. language-design decisions, not translator work.
  *The `None`↔`Maybe` boundary — DECIDED and implemented (2026-07-09).* The design decision the
  dict phase deferred is now taken, rooted (like the string/dict inferences) in **annotations**:
  - **Values.** Under a `Maybe T` expectation (an `Optional[T]` / `T | None` / `Union[…, None]`
    annotation, which the type mapper already sends to `Maybe T`), the Python value `None`
    encodes as the nullary `None` variant and any other value as `Just(<encoded at T>)` — Python
    never wraps its optionals, so the wrapping is exactly what the annotation declares. Without
    a Maybe expectation `None` keeps its historical `unit` encoding (hash stability).
  - **Consuming.** Optional-annotated parameters root a known-Maybe inference (threaded through
    `let`s like strs/dicts, including a `let` bound to a bare `d.get(k)`). The Python narrowing
    idiom `if x is None: …` / `if x is not None: …` becomes a `case` on the Maybe whose
    non-None arm **rebinds x to the Just payload** — Python's type narrowing made explicit —
    and a None arm that *reads* x (it IS None there; the translation has no binding for it) is
    refused rather than silently wrong. `is`-tests outside the narrowing shape stay out.
  - **Producing.** In a function annotated `-> Optional[T]`, every returned value is wrapped at
    the boundary: `return None` → the `None` variant, an already-Maybe expression (a known-Maybe
    name, a bare `d.get(k)`) passes through unwrapped, anything else → `Just(…)`. This composes
    with the loop shapes: a **search loop returning a Maybe** (`for x in xs: if c: return x` /
    `return None`) is the find-idiom in its total form, and the bare 1-arg `d.get(k)` (→
    `map_get`) is now in subset, flowing to Maybe positions.
  Four sample functions (`or_default`/`bump`/`lookup_qty`/`find_big`, twenty-one total) ingest
  and run against their doctests — variant-encoded `None` arguments and `Just`-wrapped results
  execute end to end. (A `None` *result* honestly has no doctest form — the REPL prints nothing —
  so None-return arms are exercised by variant-`None` arguments and the unit tests instead.)
  Note the surveyed stdlib set does NOT move: its `is None` uses sit in unannotated,
  raise-partial functions — the boundary unlocks *annotated* real code; `raise`-partiality
  totalization is the remaining (bigger) design frontier.
  *Raise-totalization (2026-07-09, same day):* that frontier is now taken too, on the producing
  side of the same boundary. A function that `raise`s ingests as a **derived-total record**:
  the lifted body treats `raise` as the `None` outcome (the guard shape `if c: raise
  ValueError(…)` becomes the None arm), returns Just-wrap, and the adapter wraps the declared
  result in `Maybe` — the type IS the transform — and drops the now-untrue inferred `panic`
  effect. `Maybe` over `Result T string` deliberately: an error *message* is rarely actionable
  for an agent, would put prose inside canonical equality, and `parse_int`/`safe_div` set the
  no-reason-payload precedent. Two honest refusals: an `-> Optional[T]` function that ALSO
  raises (collapsing a returned `None` and a raise into one Maybe would silently merge two
  distinct outcomes) and `raise` inside a loop body (not a supported loop shape). The missing
  doctest form falls out for free: **a `Traceback` doctest IS the None-case example** —
  under a Maybe-wrapped result it encodes as the `None` variant and runs like any other
  example. `per_unit` (guard-raise integer division; twenty-two-function executable corpus)
  ingests with declared `Maybe int`, effects `[]`, a Just(3) example AND a runnable None
  example from its traceback doctest — and **certifies**. The surveyed stdlib set still does
  not move (its raising functions also use truthiness / kwargs / tuple targets / `try`), so
  the measured boundary is unchanged in aggregate: totalization serves clean, annotated
  guard-raise code — the kind agents and modern libraries write.
  *In-language tuples (2026-07-09):* the last statement-subset residual that was a genuine
  *language* gap (not a translation choice) — **dependent multi-accumulator loops need a tuple
  accumulator**, and there was no tuple construction/destructure in the body language. Pulled it:
  a `tuple` construction body node (computed elements) and a `tuple` *pattern* (positional
  destructure) across the whole verified-by-default stack (evaluator, HM typechecker — a real
  structural product, not the opaque `Sum`; effects; surface `(a, b)`; schema; well-formedness).
  Types and values already had tuples (`Ty::Tup`/`Val::Tuple`/`fst`/`snd`); this closed the two
  missing halves. Three Python idioms now ingest: **tuple return** `return (a, b)`, **tuple-unpacking
  assignment** `x, y = e` (→ a one-arm `case` over a tuple pattern), and — the payoff — the
  **dependent multi-accumulator loop**: `for x in xs: s += x; g -= s` (the gap update reads the
  just-updated sum, which N separate folds can't reproduce) threads ONE `foldl` over a tuple
  accumulator, updating the components in source order inside the step. `add_sub`/`swap_diff`/
  `running_gap` (twenty-five-function executable corpus) ingest, run, and **certify**.
  *Tuple-unpacking `for` (2026-07-09, same day):* `for (k, v) in pairs: …` — the loop-element
  destructure, the last tuple residual — now works across **every** loop shape (accumulator,
  guarded, append, nested, search, multi-accumulator). A fresh element variable is the fold/map
  binder, and each lambda body that reads the element is wrapped in a `case _elt of (k, v) => …`
  destructure — so dict-iteration idioms (`for (k, v) in items: total += v`) lift uniformly.
  `sum_values`/`keys_over` (twenty-seven-function corpus) ingest, run, and certify; each shape was
  verified bit-for-bit against its Python reference. Residuals now are the honest tail: `while`
  (non-structural), a tuple-unpacking *inner* loop target, and deeper loop nesting.
  *Truthiness (2026-07-10):* the next design decision from the measured boundary, taken the same
  annotation-rooted way. A Python test position (`if x:`, a loop guard) over a NON-bool desugars
  only where an annotation **proves** the type — the falsy set is type-dependent, so guessing is
  mistranslation: `str` → `x != ""`, `int` → `x != 0`, `list`/`Sequence` → `not (null x)`,
  `dict` → `map_size x != 0`. `not` and `and`/`or` recurse over mixed truthy/boolean operands
  (strict connectives instead of Python's short-circuit — the established purity argument), and
  provenness threads through rebinding like every other known set (a name rebound to an unproven
  value refuses a later truthy test rather than desugaring with the wrong falsy set). Two
  deliberate exclusions: **`Optional` truthiness is refused** — `if x:` over a Maybe conflates
  `None` with a falsy payload, and the `is None` narrowing idiom is the precise form the subset
  already has — and **ternary tests stay boolean-only** (truthiness is a statement-position
  feature; the expression translator keeps the old rule). `label_of`/`batch_size`/`scaled`/
  `ready` (thirty-one-function executable corpus) ingest, run, and certify, each verified
  bit-for-bit against Python semantics incl. mixed `and`-chains and a truthy loop guard. The
  measured stdlib boundary is UNMOVED (22 of 87) — as with raise-totalization, the stdlib's
  truthy tests sit in *unannotated* functions (and co-occur with `while`/`try`/kwargs), so
  truthiness serves clean annotated code, the kind agents and modern libraries write. The
  remaining design frontier from the survey is now subscripting (`d[k]`/`xs[i]` — partiality
  again) and `while` — *both taken 2026-07-13, below*.
  *Subscripting and the counting `while` (2026-07-13):* the survey's last two design frontiers,
  taken together because they share one move — **counted iteration and list indexing are
  IN-LANGUAGE, not builtins** (the `json_get` precedent): `nth : forall a. (int, List a) →
  Maybe a`, `range_from : (int, nat) → List int`, and `range : (int, int) → List int` are
  ordinary certified commons records in `spec/examples`, self-recursive, pure, composing by
  content-address (`range` applies `range_from` by `fn_ref`; `nth` even certifies
  termination-SOUND, see below). No new primitive, and no second value-driven allocator to
  undermine `replicate`'s deliberate `alloc` gate — a body wanting `range`-shaped data applies a
  record like any other assembly, and ingested bodies do exactly that (adapters bundle the
  canonical records into their emit dir so `run --records` links; the pinned hashes live in
  `ingest-common/nl_canon.py` and a drifted spec/examples fails loudly).
  **Subscript READS are partiality, so they ride the raise-totalization boundary**: a function
  reading `d[k]`/`xs[i]` (annotation-proven roots only) Maybe-totalizes — `d[k]` → `map_get`,
  `xs[i]` → the canonical `nth` by fn_ref, the idiomatic literal `xs[-1]` → a null-guarded
  `last` — with a `let`-bound read binding the Just payload and short-circuiting the miss to
  the function's None outcome, a returned read passing through unwrapped (the bare-`d.get(k)`
  rule), and a `KeyError`/`IndexError` Traceback doctest as the runnable None example.
  Negative non-literal indices deliberately diverge (None, not Python's tail-indexing — the
  `//`→`div` honesty contract); `-> Optional[T]` plus a subscript stays refused (two None
  sources would merge); an unproven root refuses. **Subscript STORES are total**: `d[k] = v`
  is the `map_put` rebind — no totalization, and the dict-building loop follows for free.
  **The counting `while` desugars to the `for` machinery over an applied `range`**:
  `while i < n: …; i += 1` (and `<=`, and the descending `>`/`>=` with `i -= 1`, iterating
  exactly Python's values via a reversed range) — unit step last, counter assigned nowhere
  else, bound loop-invariant, anything else refused (termination has no witness, never
  approximated) — after which every existing loop shape (accumulators, guards, appends,
  search) applies unchanged; `for i in range(a, b)` falls out of the same translation.
  `item_at`/`port_of`/`last_of`/`set_flag`/`sum_below`/`fall`/`squares_upto`
  (thirty-eight-function executable corpus) ingest, run their doctests through the linked
  canonical records, and **all certify**. En route the termination checker got both **wider
  and sounder**: it now proves `tail`-descent at ANY fixed argument position (`nth` descends
  position 2 — previously only the first argument counted), and it no longer accepts a
  descent that feeds a *different* position (`self(tail(xs), xs)` — an infinite loop the old
  first-arg check wrongly certified as terminating; caught while proving `nth`, regression
  tests both ways). The measured stdlib boundary is UNMOVED (22 of 87) — the stdlib's
  subscripts and whiles co-occur with `try`/kwargs/non-counting guards (bisect's `while lo <
  hi` halves, honestly out) — so the frontier serves clean annotated code, the kind agents
  write. The survey's design-frontier list is, for the first time, **empty**: what remains
  out of subset is out by honest refusal (non-counting whiles, `try`, kwargs, classes), not
  by a pending design decision.
- **Commons**: publish the golden-workflow records and their certifications to Arca; they are
  the first *practical* inhabitants of the commons.

## The `secret` type (pulled by `evolution/gcp-provisioning-poc`, proposal 05, 2026-12-02)

**The driver.** Where a cloud resource accepts a credential only as a supplied value (a database
user's password), the value must pass through a provisioning run exactly once: generated, written
to the cloud's secret service, set on the resource. Without a type, "it was never written
anywhere" is an audit claim about the executor's code. With one, it follows from the type checker.

- **The type.** `secret` is an atomic builtin type (`{"kind": "builtin", "name": "secret"}`,
  canonical artifact `type_4e137fbc…`). There is deliberately **no value-expression kind** for it,
  so no example, receipt, plan or claim can carry one.
- **Introduction.** `gen_secret : int → secret` (effect `random`; length 16 to 256). The value is
  drawn from the OS's randomness and stored **only** in the effect boundary's secret table, under
  a fresh name `gen-N`. What the program holds, and what a trace records as the result, is the
  reference `{{secret:gen-N}}`.
- **Use.** `secret_ref : secret → string` yields that reference: the one way to put a secret into
  a request. The `http` builtins resolve `{{secret:NAME}}` in headers and bodies only inside the
  live call (the operator-secret mechanism, now also fed by `gen_secret`). Otherwise a secret may
  be passed to a `secret` parameter and bound by `let`, and nothing else: it is not a `string`
  (so `str_concat`, `str_length` and friends reject it by type).
- **Restrictions the checker adds** (`typecheck.rs`). A signature may not return a secret or
  carry one inside a structure or function type, though a parameter may *be* one. These rules
  are read on the type AST, because `Maybe secret` would otherwise fold to the opaque `Sum`.
  Inside a body, a secret may not be a variant payload (which would hide it in a `Sum`), nor an
  argument of `print`, `panic`, `eq` or `neq`, whether those are applied directly or passed as
  values (`apply(print, s)`).
- **Surface syntax.** `secret` is a reserved atomic type name.

## Sequencing and non-goals

Order: **1 → 2 → 3**, with phase 4 items interleaved opportunistically (corpus families can
trail each phase). Each phase merges only through its exit gate (tests + golden workflow(s)
end to end + certify).

Non-goals for v0.4: bytes/Set operations, string *collation* (code-point `str_lt` was pulled by
GW4; locale collation stays out), regex, Unicode case *tailoring* (untailored `str_lower` was
pulled by GW4), float *parsing* and format *control* (canonical float *rendering* was pulled by
GW5 — `to_string` emits the one JCS rendering; precision/padding/`parse_float` stay out),
polymorphic map keys, mutation of any kind, and any primitive no
golden workflow demands. The tie-breaker remains AI-efficiency, not human ergonomics.
