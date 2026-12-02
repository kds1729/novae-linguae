# Proposal 02 — a deterministic planner that `check-plan` grades

- **Status:** absorbed (2026-12-02). Proposed 2026-11-12; accepted on the author's go for phase 3 and built
  the same day.
- **As built.** The planner is `nl-provision plan`, not `nl-validator plan`: on the author's direction
  (2026-12-02) everything provisioning-specific lives in a separate binary, `nl-provision`, built on the
  validator's library; `check-plan` and the plan format stay in `nl-validator`. Input `{steps, readiness,
  edges?}`; data edges are derived from the steps' `Later`/`LaterJson` arguments; `--wait-absent` (scrub)
  follows every delete with a wait until absent and orders later `requires absent` through the wait. The plan's
  operation steps keep their `refinements` overlay so `check-plan` can grade it (the design-phase plan records
  dropped them). Named failures: `duplicate-label`, `ambiguous-ensures`, `no-readiness-declaration`,
  `unknown-edge`, `dependency-cycle`. On the worked example's own expanded steps it reproduces `build.py`'s
  waves exactly: six provisioning waves with the one wait, six scrub waves.
- **Finding (from the cross-check).** With `--wait-absent`, scrub of the worked example stops
  `no-readiness-declaration: sql-user`: the instance delete declares the database user absent (the cascade),
  and no recipe says how to observe a `sql-user`. Every class a retire step ensures absent needs a probe
  declaration; the phase-3 recipes carry one for each.
- **Module:** [`gcp-provisioning-poc`](../../README.md)
- **Addresses:** deferred item 10, gap 2 (decision 34); charter R15.
- **Changes:** a new validator command, `nl-validator plan`, producing a `plan_` artifact from a set of
  steps with grounded world refinements; `plan.schema.json` gains an optional `waves` field (the wave
  structure beside the flat `steps`). `check-plan` is unchanged.
- **Blast radius:** additive. Existing plans have no `waves` and decide exactly as before.

## The change

`check-plan` verifies an order it is given; nothing in the language produces one. The planner does:

- **Input:** a set of steps, each `(id, target fn_, args, refinements)` with every world key already
  grounded to literals; the readiness declarations of the classes involved (proposal 01); optional data
  edges (producer → consumer) and optional soft-hint edges.
- **Output:** a plan `{assume, steps, waves}`: `assume` lists every requires no step satisfies; `waves`
  groups steps that may run concurrently; `steps` is the waves flattened, the sequence `check-plan`
  executes symbolically.
- **Procedure:** the one stated in [`../algorithms.md`](../algorithms.md) section 6: satisfaction edges from
  ensures to requires (with `ready` implying `exists`); a wait step inserted where a `ready` requirement is
  met only by an `exists`; data edges; Kahn's algorithm into waves; ties broken by `(serving id, step id)`;
  two steps ensuring the same resource is an error (`ambiguous-ensures`); a cycle is an error.
- **Determinism:** the same inputs give byte-identical plans, so a plan is a reproducible content-addressed
  artifact and two parties can compare addresses instead of plans.

The planner never decides soundness. Its output goes to `check-plan`, whose verdict is the only one that
licenses a run. A soft hint is an edge, never a satisfaction.

## Why

The module's provisioning command must run only a fully resolved, verified plan (principle 2, R15). Without a
planner, the order would be hand-written in each recipe, which makes the order an assumption of the author
rather than a consequence of the declared contracts, and makes composition fragile: a composite's steps
interleave with its components' steps in an order no author wrote. Deriving the order from requires/ensures
is what lets dishes compose freely (decision 17) while every run is still checked.

## Driver case

Worked example: four servings expand to ten operation steps, and the planner inserts one wait step. It
produces six waves: the network, the secret and the bucket in parallel; the peering address range and the
secret version; the private-service connection; the database instance; the wait until the instance is
RUNNABLE; the replica, the database user and the container service in parallel. `check-plan` grades the flat
sequence PLAN-SOUND with an empty assumption list (`worked-example/addresses.md`, planner output).

## Honest grading

A plan is a claim about the declared contracts, never about the world (spec/world-state.md). The planner
adds nothing to that: it arranges declarations; `check-plan` checks them; probes test the assumptions; the
run tests the declarations.
