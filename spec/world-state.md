# World-state refinements and plan checking (v0.1)

The fourth open question of [`evolution/gcp-sdk-poc`](../evolution/gcp-sdk-poc/): an effectful
record's real contract is about the **world**, not its arguments. `PUT /items/{name}` guarantees
the item exists afterward; `DELETE` guarantees it is gone; a cloud operation *requires a VPC and
guarantees a subnet*. Value refinements (`pre`/`post` over parameters and `result`) cannot say any
of this — and without it, an agent cannot check a multi-step plan before performing any effect.
This spec adds the smallest vocabulary that can: two refinement kinds over an abstract resource
state, and a symbolic plan checker that discharges them **before anything runs**.

## The vocabulary

A function record's `signature.refinements[]` may carry, alongside the value refinements,
**world-state refinements** ([`function-record.v0.2.schema.json`](function-record.v0.2.schema.json)
`$defs/world_refinement`):

```json
{ "kind": "requires", "resource": { "class": "item", "key": [ { "kind": "var", "name": "name" } ] }, "state": "exists" }
{ "kind": "ensures",  "resource": { "class": "item", "key": [ { "kind": "var", "name": "name" } ] }, "state": "absent" }
```

- **`requires`** — what must be true of the external system for the call's documented success
  behavior; **`ensures`** — what the call leaves true.
- A **resource** is a `class` (free lowercase-kebab convention, like intent tags — `item`,
  `bucket`, `vpc`, `subnet`) plus a **key**: parameters of the function (by name — the body's
  lambda binders, the same convention `check-refinement` uses for value refinements), literal
  values, and/or **body fields**. Instantiating the key at a call's actual arguments **grounds**
  the resource: `item(name)` applied at `name = "widget"` is the ground resource
  `item("widget")`. An empty key names a class-wide singleton.
- A **`body-field` key part** (`{ "kind": "body-field", "param": "body", "field": "name" }`) reads
  a top-level scalar field of a JSON request-body parameter — earned by
  [`evolution/gcp-sdk-poc` finding 9](../evolution/gcp-sdk-poc/findings.md): the REST creation
  idiom names the new resource *inside* the body (9 of 9 GCS creates), so without this a create's
  `ensures` — exactly the clause a lifecycle plan needs — was inexpressible and the correct plan
  could only come back unverifiable. It grounds at **plan-check time from the step's literal
  argument**: the checker parses the plan's own concrete data, never runtime values, so
  decidability is untouched — and a grounded `bucket(body.name)` is the *same* resource as a later
  step's parameter-keyed `bucket(bucket)`, which is what lets the create discharge the read. A
  body argument that is not a JSON object carrying the field is a malformed plan/declaration pair:
  an **error**, never a verdict (the resource the call is declared to affect would be unnamed).
- **`state`** is `exists`, `absent`, or `ready`. `exists`/`absent` were the whole v0.1
  vocabulary and cover create/verify/delete lifecycles and requires-a-VPC/guarantees-a-subnet.
  **`ready`** (earned by [`evolution/gcp-provisioning-poc`](../evolution/gcp-provisioning-poc/)
  proposal 01) means the resource exists **and is usable**: a database instance RUNNABLE, a
  certificate ACTIVE, a peering ESTABLISHED. It has one axiom: **`ready` implies `exists`**. The
  driver: a managed database's create call returns while the instance is still provisioning, and
  a service started against it fails. With only `exists`, a plan that starts the service right
  after the create would check sound and fail at run time, or pass one day and fail the next.
  Attribute states (a replica caught up) were considered and not added: every case examined is
  the readiness of a resource of its own class. Richer state (attributes, quantities, ownership)
  stays future vocabulary, earned by a driver.

## Plan checking (`nl-validator check-plan`)

A **plan** is a sequence of concrete applications, plus what the planner is willing to assume
about the initial world:

```json
{
  "assume": [
    { "resource": { "class": "item", "key": [ { "kind": "lit", "value": { "kind": "string", "value": "widget" } } ] },
      "state": "absent" }
  ],
  "steps": [
    { "target": "fn_…", "args": [ { "kind": "string", "value": "http://…" }, { "kind": "string", "value": "widget" }, … ] },
    …
  ]
}
```

`check-plan --plan <file-or-plan_address> (--records <dir> | --node <url>)` resolves each step's
record (and body, for the parameter names), instantiates its world refinements at the step's
arguments, and **symbolically executes** the sequence over a ground-resource state map:

- a step's `requires` must be satisfied by the current symbolic state — established by an earlier
  step's `ensures`, or by a stated assumption. A requirement the state **contradicts** rejects the
  plan (`REJECTED`, exit 1, naming the step, the resource, and where the contradicting state came
  from). A requirement the state says **nothing** about is collected as `UNKNOWN` — the plan is
  `UNVERIFIABLE`, never silently passed (state the missing assumption or reorder the plan);
- a step's `ensures` updates the symbolic state (later ensures overwrite earlier ones — the world
  moves; a later `exists` therefore leaves readiness unestablished again);
- a plan whose every requirement discharges is `PLAN-SOUND`.

**Satisfaction with `ready`.** A requirement of `exists` is met by a known `exists` or `ready`; a
requirement of `ready` only by a known `ready`; `absent` only by `absent`. A `ready` requirement
on a resource known only to **exist** is `UNKNOWN`, not a contradiction: the resource may well
become usable, but nothing in the plan establishes that it has. The plan is `UNVERIFIABLE`, and
the report names readiness as what is missing. `ready` against `absent`, either way round, is a
contradiction and rejects. An `ensures (g, ready)` is written by a step that observes readiness
(a wait step) or by an operation whose documented success already means usable (rare, and stated
by its author). A state outside the vocabulary is a malformed declaration: an error, never a
verdict.

Ground resources compare by class + canonical key values, so `item("widget")` and `item("gone")`
never collide. Steps' argument counts are checked against the record's parameters; value
refinements (`pre`/`post`) are out of the plan checker's scope (they are `check-refinement`'s,
per record).

## Plans built from recipes (proposals 02–04 of `evolution/gcp-provisioning-poc`)

Four additive extensions let a plan be **derived** (by a planner, from authored contracts) rather
than written by hand. A plan using none of them is a v0.1 plan and decides exactly as before.

- **Refinement overlays.** Ingested operations carry no world refinements (81 of 81 in the
  gcp-sdk-poc measurement); the contracts live in whatever composes them (a recipe). An operation
  step may therefore carry its own `refinements`: requires/ensures checked **in addition to** the
  target record's. Their key parts are `lit`, `arg` (`{"kind": "arg", "index": i}`, a positional
  argument) or `body-field` with `arg` in place of `param`. The operation's record stays what its
  API description says; the overlay is the composer's declaration, priced by whoever attests the
  composition.
- **Run-time arguments.** Some argument values exist only once earlier steps have run (a
  server-assigned link) or only inside the run (a generated credential). A step may carry the
  variant `Later` (payload: `"<label>.<output>"`), `LaterJson` (payload: a JSON body template with
  `{{<label>.<output>}}` and `{{secret}}` placeholders) or `Secret`. They count toward arity and
  are otherwise opaque: a world key that would read one is an error (`key-not-literal`), never a
  verdict. A `body-field` key grounds from a `LaterJson` template's **literal** fields, so a
  create whose body also carries a placeholder still names its resource. Operation steps may
  carry a `label` and `outputs` (`{name, path}` into the JSON response) for the executor; the
  checker does not read them.
- **Wait steps.** `{ "kind": "wait", "resource", "until": "ready" | "absent", "probe": {target,
  args}, "ready_when"?: {path, equals}, "interval_seconds", "limit_seconds" }` is the **only**
  observation inside a plan, declared at plan time. Symbolically, `until: ready` is
  `requires (resource, exists)` then `ensures (resource, ready)`, and `until: absent` is just
  `ensures (resource, absent)`. At run time the executor polls the probe every `interval_seconds`
  until the declared field holds (or the probe answers 404, for `absent`), and fails the step as
  `wait-timeout` after `limit_seconds`. The plan is therefore PLAN-SOUND *conditionally on its
  waits completing in time*; a timeout is a named failure, never a silent pass. The probe must
  resolve, match its arity, and take only literal arguments; a wait until `ready` must say which
  field means usable (`ready_when`).
- **Waves.** An optional `waves` groups step indices; `steps` must be the waves flattened in
  order. Steps in one wave may run **concurrently**, so each is checked against the state at the
  **start** of its wave. A requirement that only a same-wave step establishes is `REJECTED` (a
  same-wave dependency), and so are two same-wave steps ensuring different states of one resource
  (a race). Without `waves` every step is its own wave: the sequential check unchanged.

## Honest grading — what is verified, what is testimony

The plan check verifies **the plan against the declarations**: given what the records declare
about the world, the sequence is consistent, before any effect is performed. It never verifies
**the declarations against the world** — a `requires`/`ensures` is the record author's stated
contract, exactly as trustworthy as its author, priced through the attestation/certification
machinery like every other claim, and exposed by the effectful run itself when false (the
create → verify → delete exit gates are precisely such contracts holding live). `certify` treats
world refinements as declarations outside the SMT checker's scope (`check-refinement` reports
them as checked-elsewhere, the `inv` precedent); they never silently pass as proved.

## Plans as commons artifacts (`plan_…`)

A plan wrapped as `{ "kind": "plan", "schema_version": "0.1.0", "hash": "plan_…", assume, steps }`
is an ordinary commons artifact ([`plan.schema.json`](plan.schema.json)): content-addressed
(BLAKE3 over the JCS-canonical form with `hash` stripped), admitted through the node's
verify-then-store gate, fetchable by address, and **re-decidable by anyone** —
`check-plan --plan plan_… --node <url>` fetches the plan itself hash-verified, resolves its step
targets from the same node, and re-runs the symbolic check. Plans are deliberately **unsigned**:
a plan's soundness is recomputable from the referenced records' declared contracts, never
testimony — what would be signed is an *endorsement* of running it, which stays with the ordinary
speech acts. `check-plan` also still accepts a local file, bare (`{assume, steps}`) or wrapped.
(The earlier sketch of a plan riding *inside* a `propose`/`commit` body is subsumed: a message
can now cite a checked plan by its `plan_…` address.)

## Observation probes (`check-plan --probe`)

An **assumption is the exact place testimony enters** a plan check — and it is spot-verifiable.
`check-plan --probe <class>=<fn_…>` (repeatable, with `--grant`/`--secret` for the effect
boundary) binds a resource class to a **probe**: an ordinary read-only commons record whose
parameters are the class's key parts, in order. Each assumption about a probed class is then
verified by one live call, decided by the absent-name convention's own status split — **2xx =
`exists`, 404 = `absent`, anything else inconclusive** (an auth failure or a throttle is an
access fact, not a world observation). A confirmed assumption is reported as OBSERVED; a
**refuted** one fails the check (`PROBE-REFUTED`, exit 1 — the plan rests on false testimony and
must not run, whatever the symbolic verdict was); inconclusive and unprobed assumptions stay
testimony, stated as such. Probes never rescue an UNVERIFIABLE plan (they check what the plan
*states*, not what it forgot to state) and are skipped for a symbolically REJECTED one (it must
not run regardless of what the world says). A probe may itself be a COMPOSED record (a finder
applied by `fn_ref`): the checker links probe bodies through the same records view the plan was
checked against (2026-10-17, measured on the aws-ecosystem-poc probes — every Cloud Control probe
composes the vocabulary's finders). Note the method rule: over an awsJson/JSON-RPC surface every
call is a POST, so a probe's declared effect is `net.write` even though what it DOES is a read;
"read-only" is then the operator's declaration (the grant), not the effect name — the same
measurement `nl-ingest-smithy --readonly` records.

**Observing `ready`.** Existence is decided by status alone; usability is not, so it needs a
declaration. `check-plan --ready-when <class>=<path.to.field>=<VALUE>` declares, for a probed
class, which field of the probe's JSON response body carries which value when the resource is
usable (`--ready-when sql-instance=state=RUNNABLE`). The class's probe then returns the `http`
builtin's `{status, body}` record instead of a bare status: a 2xx whose body carries the value is
observed `ready`, any other 2xx `exists`, 404 `absent`. A string field compares by its text, a
number or bool by its JSON rendering; a path segment that is a decimal number indexes an array.
Observations are judged by the same satisfaction rule as requirements: an observed `ready`
confirms an `exists` assumption, and an observed `exists` refutes a `ready` one (the plan assumed
a usable resource that is not usable now). A `ready` assumption about a class with **no**
declaration cannot be confirmed: the read shows the resource exists, never that it is usable, so
the assumption stays testimony and is stated as such. A declaration for a class with no probe is
refused. Where shared readiness declarations live in the commons is a later, driver-gated step;
the gcp-provisioning-poc carries them in its recipe records.

**An audit is a plan of assumptions and no steps.** Stating every resource a teardown ensured
absent as an `absent` assumption and probing it decides, in-language, whether the world is clean
(every assumption OBSERVED) or names the leftover (PROBE-REFUTED) — the aws-ecosystem-poc
teardown audit (62 assumptions over 28 classes). `check-plan` accepts the zero-step local form;
the plan SCHEMA requires at least one step, so an audit is not yet publishable as a `plan_`
artifact (a monotone loosening, pending a driver).

## Deliberately out of v0.1

- **Ingestion** — API descriptions carry no pre/postconditions (the gcp-sdk-poc measurement:
  81 of 81 records with empty refinements), so the OpenAPI adapter honestly derives none. World
  refinements are authored, or come from richer future description formats.
- **Richer state** than `exists`/`absent`/`ready`, conditional contracts (a `DELETE`'s 404-vs-204 split),
  and quantified resources ("some bucket") — future vocabulary, driver-gated.
- **General mid-plan probing** — probes verify the *initial* world (the assumptions); observing
  intermediate states would interleave reads with the plan's own effects, a different discipline.
  The one exception is the declared wait step above, whose effect on the symbolic state is
  exactly its declared `ensures`.
