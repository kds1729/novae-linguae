# Phase 3 — the prototype against the fake service

- **Status:** gate met 2026-12-02 (`gate.py`: the worked example provisions, scrubs, and audits clean).
- **Provenance:** built on upstream `2f7ce30` (end of phase 2) plus this phase's commits; records built with
  `--base http://127.0.0.1:18878`; validator and prover tests under the release-pinned z3 4.16.0.

Phase 3 had two parts (charter section 10): build the five layer-1 proposals into the language, then run
the worked example end to end with no cloud. Both are done.

## What was built

| Where | What |
|---|---|
| `spec/world-state.md`, `spec/plan.schema.json`, `nl-validator check-plan` | Proposal 01 (`ready`, with `ready` implies `exists`; `--ready-when` for probes); proposals 02–04's plan forms: refinement overlays, wait steps, the `Later`/`LaterJson`/`Secret` run-time arguments, and waves checked against the state at the start of each wave. |
| `spec/type-expression.schema.json`, `spec/expressiveness.md`, the type checker and evaluator | Proposal 05: the `secret` type, `gen_secret`, `secret_ref`. |
| `tooling/validator/src/provision/`, the **`nl-provision`** binary | Everything provisioning-specific, in its own binary on the validator's library (the author's direction, 2026-12-02): `plan` (the planner, proposal 02), `run-plan` (the kitchen, proposal 03's run time), `provision`, `scrub`, `audit`. |
| `tooling/fake-service` | The CLOUD surface: a small GCP-shaped resource API that enforces what makes ordering matter (references on create, dependents on delete, pending and deleting states, a password that must match a stored secret version). |
| `prototype/build.py` | The worked example over that API: 25 operation records with executable bodies (each validated, type-checked and run live by `nl-validator`), 5 port types, 4 kinds, 4 dishes and recipes, the needs list, the production profile, the plate, the instance. Deterministic. |
| `prototype/gate.py` | The phase-3 gate as eight checked scenarios (below). |

## Reproduce

```
cargo build --release --manifest-path tooling/validator/Cargo.toml
<venv>/bin/python -I evolution/gcp-provisioning-poc/prototype/build.py     # blake3, rfc8785, jsonschema
python3 -I evolution/gcp-provisioning-poc/prototype/gate.py                # needs port 18878 free
```

`gate.py` starts its own fake service, works in `prototype/run/` (ignored by git), and checks:

1. **provision** → PROVISIONED: coverage, the instance check, a 6-wave plan with one wait (the database until
   RUNNABLE), PLAN-SOUND, every step done.
2. **audit** while it stands → LEFTOVER naming all ten recorded resources.
3. **scrub** → SCRUBBED: 12 waves, dependents first, every delete followed by a wait until absent.
4. **audit** → CLEAN: every recorded resource answers 404.
5. **scrub again** → nothing left to delete (R20: idempotent).
6. a foreign network with other settings takes the instance's network name → **provision stops** by name
   (`config-mismatch: s1/net-insert`, R13c) with a partial receipt.
7. **scrub the partial receipt** → removes the secret and the bucket the run made, and **leaves the foreign
   network standing** (R31).
8. **audit the partial receipt** → CLEAN.
9. the foreign network removed, **provision**, then **provision again with the same instance** → the second
   run skips every resource that exists with the dish's settings (R13c) and is PROVISIONED.
10. **scrub** the second run's receipt → SCRUBBED; **audit** → CLEAN.

The secret path is checked by the fake itself: the database user's create succeeds only if its password
equals the payload of a version stored in the secret service and no `{{…}}` placeholder reached the wire.
So one generated value reached both calls, substituted only at the effect boundary. The plan, the receipt
and the run report carry only `{{secret}}` / `Secret` / `{{secret:serving-s2}}`.

## Findings

Each is a fact the phase-2 design did not have. The fixes are in the tree.

1. **A cascade-deleted class needs an observation too.** With waits after deletes, scrub of the
   design-phase worked example stops `no-readiness-declaration: sql-user`: the instance delete declares the
   user absent, and no recipe said how to observe a user. Every class a retire step ensures absent needs a
   probe; the prototype's recipes carry one for each.
2. **Scrub must cover failed servings, bounded by the receipt.** `design/algorithms.md` section 7 scrubs
   servings with status `provisioned` only, so a run that stopped part-way would leave what it did make
   standing. Covering failed servings naively is worse: a run that failed on a name collision would have its
   scrub delete the pre-existing resource it collided with. As built, scrub covers `provisioned` and
   `failed` servings, skips a retire step whose deletes are already observed absent (idempotence), and
   **leaves out** a step that would delete a resource that stands but that the receipt never recorded.
   Scenario 7 is the regression.
3. **A soft hint must cover the wait that observes its step.** "Retire serving A before serving B" has to
   mean A's resources are confirmed gone before B starts, not that A's delete call returned: the fake
   refuses to delete a private-service connection while a deleting database still uses it. The planner
   extends a hint from a step to the waits after it.
4. **The design-phase plan records dropped each step's refinements**, so `check-plan` could not have graded
   them (ingested operations carry none). The planner keeps the overlay on every step.
5. **`function-record.v0.2.schema.json` carries its own copy of the builtin type enum**, and the commons
   node pins the canonical builtin addresses. Both needed `secret`. Without the node's entry its parity test
   against `nl-validator canonical-types` would have failed.
6. **A readiness declaration needs its own pace.** The recipe schema had only `limit_seconds`; the planner
   defaulted to a 15-second interval. `interval_seconds` is now an optional field.

## Idempotent provisioning (2026-12-03)

Added after the gate was first met (R13b amended, R13c, R31 amended); scenarios 6, 9 and 10 exercise it.

| Where | What |
|---|---|
| `design/schemas/recipe.schema.json` | A readiness declaration may carry `match`: the settings (`path`, `equals`) an existing resource of the class must have to count as the dish's. Only settings the dish specifies. |
| `spec/plan.schema.json`, `nl-provision` expansion | Each create step gets a `precheck` per resource it ensures `exists` whose class declares a probe: the probe with the resource's key, and the grounded `match` list. Not read by the checker. |
| `tooling/validator/src/provision/kitchen.rs` | Before the call: all absent → the call runs; all present and matching → the step is skipped, its outputs read from the probe's answer; otherwise `config-mismatch` (or `precheck-unobservable`) stops the run by name. An existing resource is never changed. |
| `prototype/build.py` | The network dish sets `routingMode` and its readiness declares `match` on it, so a foreign network under the instance's name is told apart from the dish's own. |

A class with no `match` declaration skips any existing resource under the name unexamined; a class with no
probe keeps the earlier behaviour (the create runs, and a collision stops the run).

## Not in the prototype

These are layer-2 and layer-3 parts the phase-3 gate does not need. Each refuses by name where it would
apply, and none is silently assumed.

- Composite dishes (components) and carried servings: `unsupported: …` before any effect.
- The menu, the selector, test provisioning and provisioning attestations: the plate is given, not
  selected; no attestation is written.
- The policy layer (R24–R27): the only boundary is the operator's grants.
- Receipts and plans are published by writing them into the records directory, not to a commons node.
