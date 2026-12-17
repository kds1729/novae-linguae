# nl-ingest-openapi — API descriptions → Nova Lingua records

`openapi_ingest.py` reads an [OpenAPI 3](https://spec.openapis.org/oas/v3.0.0) JSON description
and emits one **verified** Nova Lingua function record per operation. Unlike the source-code
adapters (`nl-ingest`, `nl-ingest-py/-hs/-ts`), which *lift* a function's body from code, this one
*compiles* a client function from a machine-readable API description: an operation's semantic
content — base URL, HTTP verb, path parameters, request body, auth scheme, documented statuses —
is exactly the surface of a client call, and it maps to a record over the general `http` builtin
([`spec/expressiveness.md`](../../spec/expressiveness.md) GW6) with no hand-authoring.

This is the high-leverage ingestion path for real SDKs: the large service SDKs are themselves
generated from machine-readable service definitions, so the semantic content that matters is the
description, not the generated client plumbing.

## Mapping

| OpenAPI | Nova Lingua |
|---|---|
| `operationId` | record `name_hints` (absent — common in generated specs, e.g. Frankfurter's — the operation is named `<verb>_<path>`, sanitized: `get_latest`, `get_start_date_end_date`) |
| HTTP verb | the `http` method literal, and the effect (`net.read` for GET/HEAD, `net.write` otherwise) |
| `servers[0].url` | the `base` parameter (records stay host-portable; the server url is the example base) |
| path template `/items/{name}` | a `str_concat` URL builder over `base` and the path-parameter variables |
| path parameters | `string` parameters, in template order |
| **required query parameters** (GW10) | record parameters: a string value rides through the **`url_encode`** builtin (RFC 3986 strict — raw concatenation of caller data into a URL is unsound); an `integer` schema becomes an `int` parameter through `to_string`; parameter *names* are spec-time literals, percent-encoded at generation time |
| **required header parameters** (GW10) | `string` parameters, `map_put` into the header map by literal name |
| `requestBody` | a `body` `string` parameter (omitted for bodyless verbs); the single declared non-multipart media type is emitted as a literal `Content-Type` header (gcp proposal 01 — a body without its declared type does not execute against real services; several declared types are noted and none sent). An operation whose **every** declared media type `require`s fields is **refused** (aws-sdk-poc finding 3 — the synthesized `{}` example would contradict the description it was generated from) |
| **multipart-only `requestBody`** | a deterministic form: the boundary is a **spec-time constant** riding in the `Content-Type` literal, part names are description data, and each *required* `string` part (incl. `format: binary`) becomes a caller parameter — framing is literal, only part values are caller data (the `url_encode` split, applied to RFC 2046). Optional parts are omitted with a note |
| **relative-file `$ref`s** (`schemas.json#/…`) | resolved against the spec's own directory; the referenced document's refs resolve against *that* document and the imported subtree comes back fully inlined — pure factoring, byte-identical to the inlined description |
| `security` (Bearer) | an `Authorization: Bearer {{secret:NAME}}` header; operation-level `security: []` = no auth |
| `security` (**apiKey in header**, GW10) | a `<name>: {{secret:NAME}}` header (placeholder name defaults to the scheme key) |
| `security` (**oauth2 clientCredentials**, GW13) | an `Authorization: Bearer {{oauth:NAME}}` header — the record names the identity symbolically; at run time the *validator's* `--oauth NAME=token_url\|client_id\|client_secret` exchanges credentials at the description's token endpoint inside the live effect (token never in the record or trace; replay needs no identity). The adapter's live gate supplies this itself: pass `--oauth-client id:secret` — the tokenUrl comes from the description, never the operator. Every other oauth2 flow refuses — interactive flows need a principal the effect boundary cannot supply |
| **local `$ref`s** (GW10) | resolved (parameters, requestBodies, responses, security schemes, path-item-level shared parameters; cycle-bounded) |
| documented `responses` | the status code the worked example asserts |
| documented 2xx JSON **example** (GW11; `application/json` or any RFC 6839 `+json` subtype — `ld+json`/`geo+json`/`hal+json`, the NWS finding, ingestion-sweep increment 5) | a second **body-projection record** `<opId>Body : … -> Maybe Json` — `parse_json` over the response body, worked example = `Just(<the documented payload>)` |
| documented response **header with an example** (GW16) | a **header-projection record** `<opId><Header> : … -> Maybe string` over `http_full` — the call bound once, status-guarded to the documented response, `map_get` of the lowercase name |
| declared 2xx JSON **schema, no example** (ingestion-sweep increment 2; any `+json` content type, increment 5) | **schema-derived projections**: `<opId>Body : … -> Maybe Json` plus one **typed field projection** per declared property that narrows soundly (`string` -> `Maybe string`, `boolean` -> `Maybe bool`, object/array/untyped -> `Maybe Json`; numeric properties noted, never projected). Materialized only through the **live observation gate** — see below |

Each status record **returns the response `.status`** (an `int`) — the always-deterministic part of
a response. A **body projection** is emitted only where the description itself documents the payload
(a response `example`) *and* a deterministic success example is constructible from the spec alone (a
bodyless `GET` with no path parameters — path parameters name server state the description cannot
promise); anything else gets a printed note. Field access composes in-language via the certified
`json_get`/`json_path` commons records (principle 4 — the adapter exposes the payload as data, it
does not enumerate fields). Applied under grants, a projection's assert is an **`observed` claim**
(trace-conditioned, spec/trace.schema.json): a third party replays it against the recorded trace —
no effect grants, no secrets — which is what makes a verifiable claim about a response body possible
at all (see agent-loop.md §Scope).

**Schema-derived depth** (the real-world case: production descriptions overwhelmingly declare
response *schemas*, not examples — the Frankfurter finding) splits the promise from the value: the
declared schema **licenses** the projections and says what shape the answer must have; it does not
supply a value, so without `--verify-against` nothing is emitted (a printed note, never an invented
example). Under the gate, each projection body runs **once** — the observation becomes its worked
example, trace-attached and offline-replayable — and the observed document is **held to the declared
shape**: required properties present, every declared-type property that is present carries its
declared type (exactly what the projections promise; enum/minProperties/nested constraints are
deliberately out of scope). A description the service does not honor **fails the gate and publishes
nothing**. Numeric properties are noted, never projected: `JNum` carries an int *or* a float, so a
typed numeric promise cannot be narrowed soundly by pattern alone. A response documenting both an
example and a schema takes the example path.

**Operator-supplied observation arguments** (`--observe-arg <opId>.<param>=<value>`, repeatable —
the answer to `evolution/gcp-sdk-poc` open questions 1 and 2) widen the same gate to the case the
constructibility rule excludes: a **path parameter names server state** the description can promise
nothing about, so no worked example is derivable from the spec alone — but the *operator* can name
it. With a binding, the named operation's schema-derived projections materialize through the
ordinary observation gate at the supplied arguments: same single execution, same trace-attached
offline-replayable example, same held-to-the-declared-shape check — and the operator's values are
visible in the record's example, so the artifact says exactly where its knowledge came from
(schema = shape, observation = value, operator = arguments). **Any verb** may be observed: the
operator naming the operation is the safeguard (2026-12-17: the gate was GET-only, which refused
Google's `getIamPolicy`, a POST that only reads). A request body is caller data, so the operator binds
it (`<opId>.body=<json>`) or the observation refuses; a `HEAD` refuses (no body to project); an
unbound path parameter refuses naming what is missing; the record's effect still follows the verb
(a POST is `net.write`); and a binding that touches
nothing — an unknown operationId or unknown parameter — refuses loudly *before* any artifact is
written or any live call is made. (A binding on a GET whose example *was* spec-derivable is simply
consumed: the leaf example takes the operator's arguments and asserts the now-reachable documented
success.) For DELETE the opt-in **`--observe-absent-delete`** (gcp proposal 02) observes the verb's
*effect-free* case instead: a probe GET at the absent name must answer non-2xx — absence as a
checked precondition, something there refuses before any DELETE is issued — then the DELETE runs
once and the example records what *this* service answered, trace-attached. The
rightmost dot before `=` splits opId from param, so Google-Discovery-style dotted operationIds
(`storage.buckets.get.bucket=b1`) bind naturally. Without this, a corpus of path-parameter
operations projects only `.status` — nodes without edges, no value flowing between calls; this is
the gate on dataflow, and therefore on composition.

## Honest refusals

What the language (or determinism) can't carry refuses the operation with a printed reason rather
than generating something subtly wrong: a **URL `$ref`** (no network at ingestion time — the
description must be locally complete), an **absolute-path or directory-escaping file `$ref`** (the
description is the unit of trust; it does not get to read the rest of the filesystem), a
**dangling/cyclic `$ref`**, a **multipart body without declared part properties / without required
parts / with a non-string part** (no spec-time part names, no minimal documented call, or a value
the form cannot carry), **apiKey in query/cookie** (a secret placeholder substitutes only inside a
*header* value at the effect boundary — in a query string the credential would enter the URL, hence
the record and the trace), **HTTP basic** (no base64 builtin), **oauth2/openIdConnect** interactive
flows, **cookie parameters**, a **request body whose every declared media type requires fields**
(aws-sdk-poc finding 3 — no spec-derivable worked example exists; a description also offering an
empty-body-admitting type keeps compiling), a **path-parameterised GET/DELETE documenting no 404**
(finding 11 — see below), and a **parameter name collision**. An *optional* query/header parameter — and an *optional*
multipart part — is omitted with a note: the record is the minimal documented call, never a silent
truncation. A compiled multipart form carries one honest caveat, printed as a note: the boundary is
a spec-time constant, and a part value containing the boundary delimiter line would break framing
(there is no escaping builtin — that contract is the caller's).
[`examples/search-service.openapi.json`](examples/search-service.openapi.json) is the
GW10 reference description exercising all of it (`$ref`-factored components, `?q=&limit=` query
building, a header parameter, apiKey auth, and the compiled multipart upload — live-gated against
the fake service's `POST /upload`, which really parses the form).

## Verified by default

Every generated record is gated through `nl-validator certify` (typecheck / effects / termination /
complexity). With `--verify-against <base-url>` the worked examples are additionally **run** against
a live service — the "gate = examples vs an emulator" step — so a generated record is
verified-by-default exactly like a hand-authored one. The in-repo
[`tooling/fake-service`](../fake-service/) is a reference service to verify against. **Every
documented example runs, mutating verbs included** (a `POST /order` with a documented `200` is
sent, once): point `--verify-against` at an emulator or a sandbox, not at production — the
*observation* gate runs only what the operator names (below), the *example* gate runs everything, because the
documented example is the description's own claim about that call. **`--verify-against` is the
examples' base**: the records' first argument and what every gate calls — the description's own
`servers[0].url` is not called when the two differ (the emulator serves the description's paths at
the base you name; the GraphQL adapter treats its endpoint the same way), and a **relative**
server url (`/api/v3`, resolved by OpenAPI against the description's own location, which a saved
file has lost) is joined onto it; either way a `servers[0] note: …` line says so. Without
`--verify-against` the description's url stands, and a relative one is reported, since nothing can
run live against it. A record whose gate, certification or replay **fails
leaves the output directory** for `<out>/failed/` (record, body, any traces it earned) so
`publish_records.py <out>` never posts it; the run ends with a tally —
`summary: N records materialized of M operations compiled (K skipped); all certified + replayed`,
or `FAILURES above — F gate-failed record(s) moved to <out>/failed (not for publishing)` — and each
record's line ends with its discovery tag (`intent=parse/get-user-by-name-email`), the value
`orchestrate --intent` takes.

For an **effectful** record the live gate is also the trace capture (GW12, replay-checkable
examples): each example runs exactly once — grants and secrets supplied by the operator — must
reproduce its documented result, and the observed effect trace is attached to the example by
`trc_…` content-address (the trace artifact is written alongside the record, re-addressing it).
The adapter then re-checks the examples by **replay with no secrets**: the check any commons
consumer can perform offline — no credentials, no reachable service — with the usual honest scope
(the trace is the publisher's testimony; replay proves the documented result follows from it).

**Large expected values ride by address.** Above `--blob-threshold` JCS-canonical bytes (default
64 KiB) an example's expected value — an observed multi-MB document (the NWS glossary), or an
equally large *documented* example — leaves the record: the example carries a
`result_blob` `{sha256, bytes}` pointer (function-record v0.2) and the value's canonical bytes are
written as a `blob-<sha256>.json` sidecar destined for a node's gate-free `/v0/blobs` store
(`manage.py addblob`), so the record never blows a node's record-size cap. The run report marks such
records `example=BY-ADDRESS(<n> bytes)`, and offline replay resolves the sidecar from the records
directory, sha256-verified.

The sandbox to try all of this against is the in-repo fake service — `examples/item-store.openapi.json`
is its description ([`../fake-service/README.md`](../fake-service/README.md) lists the rest):
start it with `python3 ../fake-service/fake_service.py --port 8878 --log`, then

```
python3 openapi_ingest.py examples/item-store.openapi.json --out /tmp/recs \
    --secret-name api_token --verify-against http://127.0.0.1:8878 --token test-token
```

`--token` binds credentials **per security scheme**: `--token NAME=VALUE` (repeatable, NAME = the
scheme key) gives each scheme its own credential, and a bare `--token VALUE` (at most one) is the
default for every unbound scheme — so a description mixing schemes (apiKey + bearer) live-gates in
one run, each operation authenticating with its own scheme's value. Binding a scheme the
description doesn't declare refuses up front. (This closes the former known limit — one shared
token for all schemes; the old single-value invocation still means what it always did.)

## Faithfulness

The generator's output is not merely *valid*, it is *the same records a human would author*: run
against [`examples/item-store.openapi.json`](examples/item-store.openapi.json) (the description of
the reference fake service), the generated `getItemStatus` and `deleteItem` bodies are
**byte-identical** (same `expr_` content-address) to the hand-authored GW6 records
[`item-status`](../../spec/examples/item-status.v0.2.json) /
[`delete-item`](../../spec/examples/delete-item.v0.2.json) — the description contains their full
semantic content. (`putItem` differed only in the request-body parameter name when this was measured; since the
gcp proposal-01 fix its generated body additionally carries the declared `Content-Type` header
the hand-authored record predates. `healthCheck` — an unauthenticated liveness probe — is
net-new, certified, and published to the commons.)

Reuses [`ingest-common`](../ingest-common/) (the shared BLAKE3+JCS core and body-AST builders), so
its records agree byte-for-byte with every other adapter on canonical form and content-hash.
Requires only `python3` (3.10+) and `nl-validator`: the sibling `tooling/validator/target/release`
build if there is one, else the binary `quickstart.sh` fetched into `.quickstart/`, else the path
in `NL_VALIDATOR`.

## At production scale

[`evolution/gcp-sdk-poc`](../../evolution/gcp-sdk-poc/) reports this adapter run against a whole
cloud API — Google Cloud Storage v1, all **81 operations**, **0 refused** *as the adapter then
stood* (the finding-11 fix below now refuses the path-parameterised GET/DELETEs Discovery
documents no 404 for — the module's finding 13 measures that cost, and proposal 02 recovers the
DELETEs), every record certified, with no modifications to this repository — and a bucket then
provisioned create → verify → delete by executing the generated records. It quantifies where the description layer runs out: the run
licensed **zero** body projections (every GCS response is declared `*/*`, which fails the
parses-as-JSON media-type check before anything else is reached), the constructibility rule *would*
admit **1 of 81** operations even once that is compensated for (so every leaf record projects
`.status` and discards `.body`), the live observation gate cannot be used for mutating verbs without
creating real resources during ingestion, and every record comes out with empty `refinements`
because descriptions carry no pre/postconditions. It also documents the two defects that run
surfaced. Three of those boundaries are since answered in-tree: `--observe-arg` (operator-supplied
observation arguments, any verb since 2026-12-17 — above) takes the constructibility and read-only-gate
limits, so an operation with path parameters projects its declared response body wherever the operator
can name the state; **`--observe-absent-delete`** (gcp proposal 02, accepted) takes the
mutating-verb half of the read-only limit for the one call that is provably effect-free — the
DELETE at a probe-verified-absent name — recovering the verb finding 11's refusal removed; and
the empty-`refinements` boundary is answered at the language layer by
world-state refinements + `check-plan` ([`spec/world-state.md`](../../spec/world-state.md)) —
authored, since descriptions cannot supply them. The `*/*` media-type gate is the boundary that
remains the description's own to fix: a media range promises any type, so it licenses no
parses-as-JSON promise — declare the concrete type (or transform the description to) and the
projections follow.

Two further defects the module's 1,208-record generalisation surfaced are fixed in-tree: a
**path-parameterised GET/DELETE whose description documents no 404 is refused** rather than
compiled with an example asserting a documented success at a deliberately-absent name (finding 11
— false by construction, and `certify` cannot see it because certify does not execute; an
`--observe-arg` binding dissolves the refusal for GET by making the leaf example real — the
operator's arguments, the documented success, live-checked), and **`certify` now
schema-validates the record as its zeroth check** (finding 12 — a record the commons gate would
refuse can no longer report itself certified; the `name_hint` cap also widened 64 → 128, since a
real cloud API's operation names legitimately reach 100 characters).
