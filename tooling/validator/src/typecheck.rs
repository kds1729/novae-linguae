//! Type checker for Nova Lingua function bodies (spec/type-expression.schema.json +
//! body-expression.schema.json). The second pillar of "verified by default" (principle 3): until now
//! a record could *declare* a type and nothing checked the body actually has it. This infers the
//! body's type and unifies it with the declared signature.
//!
//! A compact Hindley-Milner core: lexical environment, fresh unification variables, union-find
//! substitution with the occurs check, builtins as polymorphic schemes (instantiated fresh per use),
//! and let kept monomorphic (honest simplification). The declared signature's `forall` variables are
//! **skolemized** to rigid constants, so the body must be genuinely polymorphic — a body that only
//! works at one instance is correctly rejected.
//!
//! Scope / honesty: `nat` is normalized to `int` here (a `nat` is a non-negative `int`); the HM core does
//! not check the non-negativity refinement — that is the separate `check-refinement` pass
//! ([`crate::refine`]), which proves a `nat`-result body stays `≥ 0` via the SMT backend. Sum/`variant`
//! types and `ref` (named-type-by-address) are treated
//! opaquely — `case` arms over them are checked structurally but their payload types are inferred as
//! fresh variables rather than resolved. Effects/refinements are out of scope (separate concerns).

use anyhow::{anyhow, bail, Result};
use serde_json::Value as J;
use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet};

/// An inference type. `Con` covers scalars (`int`/`bool`/…), `List` (one arg), skolems (`$a`), and
/// opaque sums/refs; `Fun` is an uncurried arrow matching the `fn` type AST.
#[derive(Clone, Debug)]
enum Ty {
    Var(u32),
    Con(String, Vec<Ty>),
    Fun(Vec<Ty>, Box<Ty>),
    Tup(Vec<Ty>),
    Rec(BTreeMap<String, Ty>),
}

fn con(name: &str) -> Ty {
    Ty::Con(name.to_string(), vec![])
}

struct Infer {
    subst: HashMap<u32, Ty>,
    next: u32,
    /// Variables constrained to be *numeric* — they may unify only with `int`/`float` (or another
    /// variable, which then also becomes numeric). Backs the arithmetic operators (int OR float).
    numeric: HashSet<u32>,
    /// Positions a `secret` may never reach (proposal 05 of evolution/gcp-provisioning-poc): the
    /// payload of a variant (which the opaque `Sum` would otherwise erase) and the parameters of
    /// the builtins that would reveal or compare it (`print`, `panic`, `eq`, `neq`). Checked once
    /// inference is done, against the fully resolved types.
    no_secret: Vec<(Ty, String)>,
}

impl Infer {
    fn new() -> Self {
        Infer { subst: HashMap::new(), next: 0, numeric: HashSet::new(), no_secret: Vec::new() }
    }

    fn fresh(&mut self) -> Ty {
        let v = self.next;
        self.next += 1;
        Ty::Var(v)
    }

    /// A fresh *numeric* variable: it may unify only with `int`, `float`, or another (then-also-numeric)
    /// variable — so an arithmetic operator works over either numeric type but not over a non-number.
    fn fresh_numeric(&mut self) -> Ty {
        let v = self.next;
        self.next += 1;
        self.numeric.insert(v);
        Ty::Var(v)
    }

    /// Follow variable bindings one level (shallow).
    fn resolve(&self, t: &Ty) -> Ty {
        match t {
            Ty::Var(v) => match self.subst.get(v) {
                Some(u) => self.resolve(u),
                None => t.clone(),
            },
            _ => t.clone(),
        }
    }

    /// Fully resolve a type for display / final inspection.
    fn zonk(&self, t: &Ty) -> Ty {
        match self.resolve(t) {
            Ty::Con(n, args) => Ty::Con(n, args.iter().map(|a| self.zonk(a)).collect()),
            Ty::Fun(ps, r) => Ty::Fun(ps.iter().map(|p| self.zonk(p)).collect(), Box::new(self.zonk(&r))),
            Ty::Tup(xs) => Ty::Tup(xs.iter().map(|x| self.zonk(x)).collect()),
            Ty::Rec(m) => Ty::Rec(m.iter().map(|(k, v)| (k.clone(), self.zonk(v))).collect()),
            other => other,
        }
    }

    fn occurs(&self, v: u32, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Var(u) => u == v,
            Ty::Con(_, args) => args.iter().any(|a| self.occurs(v, a)),
            Ty::Fun(ps, r) => ps.iter().any(|p| self.occurs(v, p)) || self.occurs(v, &r),
            Ty::Tup(xs) => xs.iter().any(|x| self.occurs(v, x)),
            Ty::Rec(m) => m.values().any(|x| self.occurs(v, x)),
        }
    }

    fn bind(&mut self, v: u32, t: &Ty) -> Result<()> {
        if let Ty::Var(u) = t {
            if *u == v {
                return Ok(());
            }
        }
        if self.occurs(v, t) {
            bail!("infinite type: variable occurs in {}", show(&self.zonk(t)));
        }
        // A numeric variable accepts only `int`/`float`; binding it to another variable propagates the
        // constraint, and binding it to anything else (bool, a list, a function, …) is a type error.
        if self.numeric.contains(&v) {
            match t {
                Ty::Var(u) => {
                    self.numeric.insert(*u);
                }
                Ty::Con(n, args) if args.is_empty() && (n == "int" || n == "float") => {}
                _ => bail!(
                    "type mismatch: an arithmetic operator needs a numeric type (int or float), got {}",
                    show(&self.zonk(t))
                ),
            }
        }
        self.subst.insert(v, t.clone());
        Ok(())
    }

    fn unify(&mut self, a: &Ty, b: &Ty) -> Result<()> {
        let (a, b) = (self.resolve(a), self.resolve(b));
        match (&a, &b) {
            (Ty::Var(v), _) => self.bind(*v, &b),
            (_, Ty::Var(v)) => self.bind(*v, &a),
            (Ty::Con(n1, a1), Ty::Con(n2, a2)) => {
                if n1 != n2 || a1.len() != a2.len() {
                    bail!("type mismatch: {} vs {}", show(&self.zonk(&a)), show(&self.zonk(&b)));
                }
                for (x, y) in a1.iter().zip(a2) {
                    self.unify(x, y)?;
                }
                Ok(())
            }
            (Ty::Fun(p1, r1), Ty::Fun(p2, r2)) => {
                if p1.len() != p2.len() {
                    bail!("function arity mismatch: {} vs {}", show(&self.zonk(&a)), show(&self.zonk(&b)));
                }
                for (x, y) in p1.iter().zip(p2) {
                    self.unify(x, y)?;
                }
                self.unify(r1, r2)
            }
            (Ty::Tup(x), Ty::Tup(y)) => {
                if x.len() != y.len() {
                    bail!("tuple width mismatch: {} vs {}", show(&self.zonk(&a)), show(&self.zonk(&b)));
                }
                for (p, q) in x.iter().zip(y) {
                    self.unify(p, q)?;
                }
                Ok(())
            }
            (Ty::Rec(x), Ty::Rec(y)) => {
                if x.len() != y.len() || x.keys().ne(y.keys()) {
                    bail!("record field mismatch: {} vs {}", show(&self.zonk(&a)), show(&self.zonk(&b)));
                }
                for (k, v) in x {
                    self.unify(v, &y[k])?;
                }
                Ok(())
            }
            _ => bail!("type mismatch: {} vs {}", show(&self.zonk(&a)), show(&self.zonk(&b))),
        }
    }
}

fn show(t: &Ty) -> String {
    match t {
        Ty::Var(v) => format!("?{v}"),
        Ty::Con(n, args) if args.is_empty() => n.clone(),
        Ty::Con(n, args) => format!("{n}({})", args.iter().map(show).collect::<Vec<_>>().join(", ")),
        Ty::Fun(ps, r) => format!("({}) -> {}", ps.iter().map(show).collect::<Vec<_>>().join(", "), show(r)),
        Ty::Tup(xs) => format!("({})", xs.iter().map(show).collect::<Vec<_>>().join(", ")),
        Ty::Rec(m) => format!(
            "{{{}}}",
            m.iter().map(|(k, v)| format!("{k}: {}", show(v))).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// Convert a type-expression AST to an inference type. Free / forall-bound type variables become
/// rigid skolem constants (`$name`), so a declared polymorphic type is checked, not instantiated.
fn ast_to_ty(t: &J) -> Result<Ty> {
    let kind = t.get("kind").and_then(|k| k.as_str()).ok_or_else(|| anyhow!("type missing kind: {t}"))?;
    Ok(match kind {
        "var" => Ty::Con(format!("${}", t["name"].as_str().ok_or_else(|| anyhow!("type var name"))?), vec![]),
        "builtin" => {
            let n = t["name"].as_str().ok_or_else(|| anyhow!("builtin name"))?;
            // nat ≡ int in this checker; Json is a sum type, and sum types are opaque `Sum`
            // at the HM level throughout — a declared `Json` must unify with variant
            // construction/patterns and with parse_json's result.
            con(match n {
                "nat" => "int",
                "Json" => "Sum",
                _ => n,
            })
        }
        "ref" => Ty::Con(format!("ref:{}", t["target"].as_str().unwrap_or("?")), vec![]),
        "forall" => ast_to_ty(&t["body"])?, // vars become rigid via the `var` rule above
        "fn" => {
            let params = t["params"].as_array().ok_or_else(|| anyhow!("fn params"))?.iter().map(ast_to_ty).collect::<Result<Vec<_>>>()?;
            Ty::Fun(params, Box::new(ast_to_ty(&t["result"])?))
        }
        "apply" => {
            let ctor = t["ctor"].as_str_name().unwrap_or_else(|| "App".to_string());
            // A nominal `Maybe T` / `Result T E` application IS a sum type, and sum types are
            // opaque `Sum` at the HM level throughout (like `Json` and the structural `sum`
            // kind above) — so a declared `-> Maybe int` unifies with variant construction and
            // the Maybe-producing builtins (`map_get`, `parse_int`), exactly as the equivalent
            // structural-sum declaration already did. Payload checking stays the example /
            // refinement gates' job, as for every other sum-typed declaration.
            if ctor == "Maybe" || ctor == "Result" {
                return Ok(con("Sum"));
            }
            let args = t["args"].as_array().ok_or_else(|| anyhow!("apply args"))?.iter().map(ast_to_ty).collect::<Result<Vec<_>>>()?;
            Ty::Con(ctor, args)
        }
        "tuple" => Ty::Tup(t["elems"].as_array().ok_or_else(|| anyhow!("tuple elems"))?.iter().map(ast_to_ty).collect::<Result<Vec<_>>>()?),
        "record" => {
            let mut m = BTreeMap::new();
            for f in t["fields"].as_array().ok_or_else(|| anyhow!("record fields"))? {
                m.insert(f["name"].as_str().ok_or_else(|| anyhow!("field name"))?.to_string(), ast_to_ty(&f["type"])?);
            }
            Ty::Rec(m)
        }
        "sum" => con("Sum"), // opaque: variant payloads not resolved here
        other => bail!("unknown type kind: {other}"),
    })
}

// Tiny helper: the `apply.ctor` is itself a type node (usually a builtin like List).
trait CtorName {
    fn as_str_name(&self) -> Option<String>;
}
impl CtorName for J {
    fn as_str_name(&self) -> Option<String> {
        match self.get("kind")?.as_str()? {
            "builtin" => Some(self.get("name")?.as_str()?.to_string()),
            "var" => Some(format!("${}", self.get("name")?.as_str()?)),
            "ref" => Some(format!("ref:{}", self.get("target")?.as_str()?)),
            _ => None,
        }
    }
}

/// Type of a literal value-expression. List element types are unified.
fn lit_ty(v: &J, inf: &mut Infer) -> Result<Ty> {
    let kind = v.get("kind").and_then(|k| k.as_str()).ok_or_else(|| anyhow!("value kind"))?;
    Ok(match kind {
        "bool" => con("bool"),
        "int" | "nat" => con("int"),
        "float" => con("float"),
        "string" => con("string"),
        "bytes" => con("bytes"),
        "unit" => con("unit"),
        "list" => {
            let e = inf.fresh();
            for el in v["elems"].as_array().ok_or_else(|| anyhow!("list elems"))? {
                let et = lit_ty(el, inf)?;
                inf.unify(&e, &et)?;
            }
            Ty::Con("List".into(), vec![e])
        }
        "tuple" => Ty::Tup(v["elems"].as_array().ok_or_else(|| anyhow!("tuple elems"))?.iter().map(|e| lit_ty(e, inf)).collect::<Result<Vec<_>>>()?),
        "record" => {
            let mut m = BTreeMap::new();
            for f in v["fields"].as_array().ok_or_else(|| anyhow!("record fields"))? {
                m.insert(f["name"].as_str().ok_or_else(|| anyhow!("field name"))?.to_string(), lit_ty(&f["value"], inf)?);
            }
            Ty::Rec(m)
        }
        "variant" => con("Sum"),       // opaque
        "fn_ref" => inf.fresh(),         // target type not resolved here
        "map" => {
            let e = inf.fresh();
            for entry in v["entries"].as_array().ok_or_else(|| anyhow!("map entries"))? {
                let et = lit_ty(&entry["value"], inf)?;
                inf.unify(&e, &et)?;
            }
            Ty::Con("Map".into(), vec![con("string"), e])
        }
        other => bail!("unknown value kind in literal: {other}"),
    })
}

/// Polymorphic type scheme of a builtin, instantiated with fresh variables. `None` if not a builtin.
fn builtin_scheme(name: &str, inf: &mut Infer) -> Option<Ty> {
    let list = |t: Ty| Ty::Con("List".into(), vec![t]);
    Some(match name {
        // Numeric over int OR float (a fresh numeric variable threads input and output).
        "add" | "sub" | "mul" | "min" | "max" => {
            let a = inf.fresh_numeric();
            Ty::Fun(vec![a.clone(), a.clone()], Box::new(a))
        }
        "neg" | "abs" => {
            let a = inf.fresh_numeric();
            Ty::Fun(vec![a.clone()], Box::new(a))
        }
        // Numeric like add/mul (GW5): int keeps euclidean semantics, float is IEEE — both partial
        // at a zero divisor (the evaluator guards the float path so Infinity/NaN can't be produced).
        "div" | "mod" => {
            let a = inf.fresh_numeric();
            Ty::Fun(vec![a.clone(), a.clone()], Box::new(a))
        }
        // Total int -> float widening (GW5). IEEE nearest-even beyond 2^53 — deterministic.
        "to_float" => Ty::Fun(vec![con("int")], Box::new(con("float"))),
        // Effectful builtins (effects tracked at eval, not in this checker): `print : forall a. a ->
        // unit`, `rand : int -> int`.
        "print" => {
            let a = inf.fresh();
            Ty::Fun(vec![a], Box::new(con("unit")))
        }
        "rand" => Ty::Fun(vec![con("int")], Box::new(con("int"))),
        // Proposal 05: a credential generated inside the run (effect `random`), and the one way to
        // use it — its reference, which the effect boundary resolves inside the live call.
        "gen_secret" => Ty::Fun(vec![con("int")], Box::new(con("secret"))),
        "secret_ref" => Ty::Fun(vec![con("secret")], Box::new(con("string"))),
        "now" => {
            let a = inf.fresh();
            Ty::Fun(vec![a], Box::new(con("int")))
        }
        "sleep" => Ty::Fun(vec![con("int")], Box::new(con("unit"))),
        "panic" => {
            let (a, b) = (inf.fresh(), inf.fresh());
            Ty::Fun(vec![a], Box::new(b)) // diverges: a -> b
        }
        "read_file" => Ty::Fun(vec![con("string")], Box::new(con("string"))),
        "write_file" => Ty::Fun(vec![con("string"), con("string")], Box::new(con("unit"))),
        "http_get" => Ty::Fun(vec![con("string")], Box::new(con("string"))),
        "http_post" => Ty::Fun(vec![con("string"), con("string")], Box::new(con("string"))),
        // The general request (GW6): http(method, url, headers, body) -> {status, body}. The
        // record result is what a mutating workflow verifies against (`.status`).
        "http" => {
            let mut resp = BTreeMap::new();
            resp.insert("status".to_string(), con("int"));
            resp.insert("body".to_string(), con("string"));
            Ty::Fun(
                vec![con("string"), con("string"), Ty::Con("Map".into(), vec![con("string"), con("string")]), con("string")],
                Box::new(Ty::Rec(resp)),
            )
        }
        // The header-preserving request (GW14): same call, response headers survive as a
        // `Map string string` — what a Location-driven workflow projects from.
        "http_full" => {
            let str_map = Ty::Con("Map".into(), vec![con("string"), con("string")]);
            let mut resp = BTreeMap::new();
            resp.insert("status".to_string(), con("int"));
            resp.insert("headers".to_string(), str_map.clone());
            resp.insert("body".to_string(), con("string"));
            Ty::Fun(vec![con("string"), con("string"), str_map, con("string")], Box::new(Ty::Rec(resp)))
        }
        "spawn" => Ty::Fun(vec![con("string"), list(con("string"))], Box::new(con("string"))),
        // `replicate : forall a. int -> a -> List a` — the heap-allocating builtin (effect `alloc`).
        "replicate" => {
            let a = inf.fresh();
            Ty::Fun(vec![con("int"), a.clone()], Box::new(list(a)))
        }
        "lt" | "le" | "gt" | "ge" => {
            let a = inf.fresh_numeric();
            Ty::Fun(vec![a.clone(), a], Box::new(con("bool")))
        }
        "and" | "or" | "xor" => Ty::Fun(vec![con("bool"), con("bool")], Box::new(con("bool"))),
        "not" => Ty::Fun(vec![con("bool")], Box::new(con("bool"))),
        "eq" | "neq" => {
            let a = inf.fresh();
            Ty::Fun(vec![a.clone(), a], Box::new(con("bool")))
        }
        "id" => {
            let a = inf.fresh();
            Ty::Fun(vec![a.clone()], Box::new(a))
        }
        "length" => {
            let a = inf.fresh();
            Ty::Fun(vec![list(a)], Box::new(con("int")))
        }
        "null" => {
            let a = inf.fresh();
            Ty::Fun(vec![list(a)], Box::new(con("bool")))
        }
        "head" | "last" => {
            let a = inf.fresh();
            Ty::Fun(vec![list(a.clone())], Box::new(a))
        }
        "tail" | "init" | "reverse" => {
            let a = inf.fresh();
            Ty::Fun(vec![list(a.clone())], Box::new(list(a)))
        }
        "cons" => {
            let a = inf.fresh();
            Ty::Fun(vec![a.clone(), list(a.clone())], Box::new(list(a)))
        }
        "append" | "concat" => {
            let a = inf.fresh();
            Ty::Fun(vec![list(a.clone()), list(a.clone())], Box::new(list(a)))
        }
        // String operations (spec/expressiveness.md phase 1). All monomorphic over `string`;
        // `str_length` returns `int` like `length` (`nat` is erased at the HM level and its
        // non-negativity is `check-refinement`'s job); `parse_int` returns the opaque `Sum`,
        // matching how variant construction and structural sum types are typed.
        "str_concat" => Ty::Fun(vec![con("string"), con("string")], Box::new(con("string"))),
        "str_length" => Ty::Fun(vec![con("string")], Box::new(con("int"))),
        "str_contains" => Ty::Fun(vec![con("string"), con("string")], Box::new(con("bool"))),
        // GW4 tier-2 pulls: code-point order + untailored lowercase (spec/expressiveness.md).
        "str_lt" => Ty::Fun(vec![con("string"), con("string")], Box::new(con("bool"))),
        "str_lower" => Ty::Fun(vec![con("string")], Box::new(con("string"))),
        // GW10 pull: RFC 3986 percent-encoding (query/path values built by str_concat are unsound raw).
        "url_encode" => Ty::Fun(vec![con("string")], Box::new(con("string"))),
        "str_split" => Ty::Fun(vec![con("string"), con("string")], Box::new(list(con("string")))),
        "str_join" => Ty::Fun(vec![con("string"), list(con("string"))], Box::new(con("string"))),
        // Numeric (GW5): one rendering concept — canonical decimal for int, the JCS/ECMAScript
        // Number-to-String rendering for float (the same rendering the hashing layer uses).
        "to_string" => {
            let a = inf.fresh_numeric();
            Ty::Fun(vec![a], Box::new(con("string")))
        }
        "parse_int" => Ty::Fun(vec![con("string")], Box::new(con("Sum"))),
        "map" => {
            let (a, b) = (inf.fresh(), inf.fresh());
            Ty::Fun(vec![Ty::Fun(vec![a.clone()], Box::new(b.clone())), list(a)], Box::new(list(b)))
        }
        "filter" => {
            let a = inf.fresh();
            Ty::Fun(vec![Ty::Fun(vec![a.clone()], Box::new(con("bool"))), list(a.clone())], Box::new(list(a)))
        }
        "foldl" => {
            let (a, b) = (inf.fresh(), inf.fresh());
            Ty::Fun(vec![Ty::Fun(vec![b.clone(), a.clone()], Box::new(b.clone())), b.clone(), list(a)], Box::new(b))
        }
        "foldr" => {
            let (a, b) = (inf.fresh(), inf.fresh());
            Ty::Fun(vec![Ty::Fun(vec![a.clone(), b.clone()], Box::new(b.clone())), b.clone(), list(a)], Box::new(b))
        }
        "compose" => {
            let (a, b, c) = (inf.fresh(), inf.fresh(), inf.fresh());
            Ty::Fun(vec![Ty::Fun(vec![b.clone()], Box::new(c.clone())), Ty::Fun(vec![a.clone()], Box::new(b)), a], Box::new(c))
        }
        "apply" => {
            let (a, b) = (inf.fresh(), inf.fresh());
            Ty::Fun(vec![Ty::Fun(vec![a.clone()], Box::new(b.clone())), a], Box::new(b))
        }
        "fst" => {
            let (a, b) = (inf.fresh(), inf.fresh());
            Ty::Fun(vec![Ty::Tup(vec![a.clone(), b])], Box::new(a))
        }
        "snd" => {
            let (a, b) = (inf.fresh(), inf.fresh());
            Ty::Fun(vec![Ty::Tup(vec![a, b.clone()])], Box::new(b))
        }
        "nil" => {
            let a = inf.fresh();
            list(a)
        }
        // Map operations (spec/expressiveness.md phase 2): string keys, polymorphic values. The
        // `Map` type constructor is already in the type-schema vocabulary; `map_get` returns the
        // opaque `Sum` like every Maybe-producing builtin.
        "map_empty" => {
            let a = inf.fresh();
            Ty::Con("Map".into(), vec![con("string"), a])
        }
        "map_put" => {
            let a = inf.fresh();
            let m = Ty::Con("Map".into(), vec![con("string"), a.clone()]);
            Ty::Fun(vec![con("string"), a, m.clone()], Box::new(m))
        }
        "map_get" => {
            let a = inf.fresh();
            Ty::Fun(vec![con("string"), Ty::Con("Map".into(), vec![con("string"), a])], Box::new(con("Sum")))
        }
        "map_del" => {
            let a = inf.fresh();
            let m = Ty::Con("Map".into(), vec![con("string"), a]);
            Ty::Fun(vec![con("string"), m.clone()], Box::new(m))
        }
        "map_size" => {
            let a = inf.fresh();
            Ty::Fun(vec![Ty::Con("Map".into(), vec![con("string"), a])], Box::new(con("int")))
        }
        "map_keys" => {
            let a = inf.fresh();
            Ty::Fun(vec![Ty::Con("Map".into(), vec![con("string"), a])], Box::new(list(con("string"))))
        }
        // JSON-as-data (spec/expressiveness.md phase 3). `Json` is a sum type, and sum types are
        // opaque `Sum` at the HM level throughout — so parse_json's Maybe-of-Json and render_json's
        // Json parameter both read as `Sum`.
        "parse_json" => Ty::Fun(vec![con("string")], Box::new(con("Sum"))),
        "render_json" => Ty::Fun(vec![con("Sum")], Box::new(con("string"))),
        _ => return None,
    })
}

type Env = HashMap<String, Ty>;

fn infer(expr: &J, env: &Env, inf: &mut Infer) -> Result<Ty> {
    let kind = expr.get("kind").and_then(|k| k.as_str()).ok_or_else(|| anyhow!("expr kind: {expr}"))?;
    match kind {
        "var" => {
            let name = expr["name"].as_str().ok_or_else(|| anyhow!("var name"))?;
            if let Some(t) = env.get(name) {
                Ok(t.clone())
            } else if let Some(t) = builtin_scheme(name, inf) {
                // Wherever these builtins are used — applied or passed as a value — their
                // parameters may not be a `secret`.
                if matches!(name, "print" | "panic" | "eq" | "neq") {
                    if let Ty::Fun(ps, _) = &t {
                        for p in ps {
                            inf.no_secret.push((p.clone(), format!("an argument of `{name}`")));
                        }
                    }
                }
                Ok(t)
            } else {
                bail!("unbound variable in body: {name}")
            }
        }
        "lit" => lit_ty(&expr["value"], inf),
        "lambda" => {
            let mut env2 = env.clone();
            let mut params = vec![];
            for p in expr["params"].as_array().ok_or_else(|| anyhow!("lambda params"))? {
                let name = p["name"].as_str().ok_or_else(|| anyhow!("param name"))?.to_string();
                let ty = match p.get("type") {
                    Some(ann) => ast_to_ty(ann)?,
                    None => inf.fresh(),
                };
                env2.insert(name, ty.clone());
                params.push(ty);
            }
            let body = infer(&expr["body"], &env2, inf)?;
            Ok(Ty::Fun(params, Box::new(body)))
        }
        "app" => {
            let ft = infer(&expr["fn"], env, inf)?;
            let args = expr["args"].as_array().ok_or_else(|| anyhow!("app args"))?.iter().map(|a| infer(a, env, inf)).collect::<Result<Vec<_>>>()?;
            apply_ty(ft, args, inf)
        }
        "let" => {
            let vt = infer(&expr["value"], env, inf)?;
            let mut env2 = env.clone();
            env2.insert(expr["name"].as_str().ok_or_else(|| anyhow!("let name"))?.to_string(), vt);
            infer(&expr["body"], &env2, inf)
        }
        "case" => {
            let st = infer(&expr["scrutinee"], env, inf)?;
            let result = inf.fresh();
            for arm in expr["arms"].as_array().ok_or_else(|| anyhow!("case arms"))? {
                let mut env2 = env.clone();
                pattern_ty(&arm["pattern"], &st, &mut env2, inf)?;
                let at = infer(&arm["body"], &env2, inf)?;
                inf.unify(&at, &result)?;
            }
            Ok(result)
        }
        "field" => {
            let rt = infer(&expr["record"], env, inf)?;
            let name = expr["name"].as_str().ok_or_else(|| anyhow!("field name"))?;
            match inf.resolve(&rt) {
                Ty::Rec(m) => m.get(name).cloned().ok_or_else(|| anyhow!("record has no field {name}")),
                other => bail!("field projection on a non-record type: {}", show(&inf.zonk(&other))),
            }
        }
        "variant" => {
            // Variant construction. Sum types are opaque (`Sum`), matching how a literal variant value is
            // typed and how the `case` arms / `variant` patterns treat them. The payload expression is still
            // inferred so type errors inside it are caught, but it does not constrain the result.
            if let Some(p) = expr.get("payload") {
                let pt = infer(p, env, inf)?;
                inf.no_secret.push((pt, "a variant payload".into()));
            }
            Ok(con("Sum"))
        }
        "tuple" => {
            // Tuple construction: the product of its element types, in order (a real structural
            // type, unlike the opaque `Sum` — the elements are heterogeneous and positionally known).
            let elems = expr["elems"]
                .as_array()
                .ok_or_else(|| anyhow!("tuple elems"))?
                .iter()
                .map(|e| infer(e, env, inf))
                .collect::<Result<Vec<_>>>()?;
            Ok(Ty::Tup(elems))
        }
        other => bail!("unknown expression kind: {other}"),
    }
}

/// Apply a function type to argument types, supporting currying and over-application.
fn apply_ty(ft: Ty, mut args: Vec<Ty>, inf: &mut Infer) -> Result<Ty> {
    if args.is_empty() {
        return Ok(ft);
    }
    match inf.resolve(&ft) {
        Ty::Fun(params, result) => {
            let n = params.len().min(args.len());
            for (p, a) in params.iter().zip(args.iter()).take(n) {
                inf.unify(p, a)?;
            }
            if args.len() < params.len() {
                Ok(Ty::Fun(params[args.len()..].to_vec(), result))
            } else {
                let extra = args.split_off(params.len());
                apply_ty(*result, extra, inf)
            }
        }
        Ty::Var(_) => {
            // Unknown callee: constrain it to a function of the given arguments.
            let result = inf.fresh();
            inf.unify(&ft, &Ty::Fun(args.clone(), Box::new(result.clone())))?;
            Ok(result)
        }
        other => bail!("applying a non-function type: {}", show(&inf.zonk(&other))),
    }
}

/// Check a pattern against the scrutinee type, adding its bindings to `env`.
fn pattern_ty(pat: &J, scrut: &Ty, env: &mut Env, inf: &mut Infer) -> Result<()> {
    let kind = pat.get("kind").and_then(|k| k.as_str()).ok_or_else(|| anyhow!("pattern kind"))?;
    match kind {
        "wildcard" => Ok(()),
        "bind" => {
            env.insert(pat["name"].as_str().ok_or_else(|| anyhow!("bind name"))?.to_string(), scrut.clone());
            Ok(())
        }
        "lit" => {
            let lt = lit_ty(&pat["value"], inf)?;
            inf.unify(&lt, scrut)
        }
        "variant" => {
            // Opaque sum: don't constrain the scrutinee; a payload pattern binds to a fresh type.
            if let Some(p) = pat.get("payload") {
                let fresh = inf.fresh();
                pattern_ty(p, &fresh, env, inf)?;
            }
            Ok(())
        }
        "tuple" => {
            // Destructure a product: unify the scrutinee with a tuple of fresh element types, then
            // check each sub-pattern against its element (so `(x, y)` on a `(int, bool)` binds
            // `x : int`, `y : bool` — a real typed destructure, not the opaque-sum treatment).
            let pats = pat["elems"].as_array().ok_or_else(|| anyhow!("tuple pattern elems"))?;
            let elems: Vec<Ty> = (0..pats.len()).map(|_| inf.fresh()).collect();
            inf.unify(scrut, &Ty::Tup(elems.clone()))?;
            for (p, et) in pats.iter().zip(elems.iter()) {
                pattern_ty(p, et, env, inf)?;
            }
            Ok(())
        }
        other => bail!("unknown pattern kind: {other}"),
    }
}

/// Verdict text and ok/err for a body checked against a declared type.
pub fn typecheck(declared: &J, body: &J) -> Result<String> {
    let mut inf = Infer::new();
    // A `ref` to a canonical builtin type artifact IS the builtin (the v0.2 fold) — normalize
    // before conversion so it doesn't land as an opaque nominal `ref:<hash>`.
    let declared = crate::fold_canonical_type_refs(declared);
    let dt = ast_to_ty(&declared)?;
    // Bind `self` to the declared (skolemized) function type so a self-recursive body type-checks:
    // a recursive call shares the function's own rigid type. Monomorphic recursion only — `self` is a
    // single monotype, not re-generalized — which is exactly what these records need.
    let mut env = Env::new();
    env.insert("self".to_string(), dt.clone());
    secret_positions(&declared).map_err(|e| anyhow!("ILL-TYPED: {e}"))?;
    match check(body, &dt, &env, &mut inf) {
        Ok(()) => {
            for (t, what) in &inf.no_secret {
                if contains_secret(&inf.zonk(t)) {
                    return Err(anyhow!("ILL-TYPED: a `secret` may not be {what} — a secret is only passed to a `secret` parameter, bound by `let`, or referenced with `secret_ref`"));
                }
            }
            Ok(format!("WELL-TYPED  {}", show(&inf.zonk(&dt))))
        }
        Err(e) => Err(anyhow!("ILL-TYPED: body does not match declared {} — {e}", show(&inf.zonk(&dt)))),
    }
}

fn contains_secret(t: &Ty) -> bool {
    match t {
        Ty::Con(n, args) => n == "secret" || args.iter().any(contains_secret),
        Ty::Fun(ps, r) => ps.iter().any(contains_secret) || contains_secret(r),
        Ty::Tup(xs) => xs.iter().any(contains_secret),
        Ty::Rec(m) => m.values().any(contains_secret),
        Ty::Var(_) => false,
    }
}

/// Is `builtin secret` anywhere in this type AST? Read on the AST, not the inference type,
/// because `Maybe secret` folds to the opaque `Sum` there and would hide it.
fn ast_mentions_secret(t: &J) -> bool {
    match t {
        J::Object(m) => {
            (m.get("kind").and_then(|k| k.as_str()) == Some("builtin") && m.get("name").and_then(|n| n.as_str()) == Some("secret"))
                || m.values().any(ast_mentions_secret)
        }
        J::Array(xs) => xs.iter().any(ast_mentions_secret),
        _ => false,
    }
}

/// The declared signature's rule for `secret` (proposal 05): a parameter may BE a secret; nothing
/// may return one or carry one inside a structure — a function returning a secret would hand the
/// value to whoever called it, and a secret inside a list or record is one projection from out.
fn secret_positions(declared: &J) -> Result<()> {
    let body = if declared.get("kind").and_then(|k| k.as_str()) == Some("forall") { &declared["body"] } else { declared };
    if body.get("kind").and_then(|k| k.as_str()) != Some("fn") {
        if ast_mentions_secret(body) {
            bail!("a value of a type containing `secret` cannot be declared — a secret exists only inside a run");
        }
        return Ok(());
    }
    if ast_mentions_secret(&body["result"]) {
        bail!("a function may not return a `secret` (or a structure containing one)");
    }
    for p in body["params"].as_array().cloned().unwrap_or_default() {
        let bare = p.get("kind").and_then(|k| k.as_str()) == Some("builtin") && p.get("name").and_then(|n| n.as_str()) == Some("secret");
        if !bare && ast_mentions_secret(&p) {
            bail!("a parameter may be a `secret` but not carry one inside a structure or function type");
        }
    }
    Ok(())
}

/// Check an expression against an EXPECTED type (bidirectional checking mode). For a lambda checked
/// against a function type, bind as many leading parameters as the lambda *has* to the declared parameter
/// types, then check the (possibly still-function) body against the residual arrow type — recursively.
/// This makes the typechecker agree with the parser + evaluator, which curry uniformly: `f x y` parses as
/// `(f x) y`, multi-arg functions partially apply, and an N-ary arrow `(a,b)->c` is the same as its
/// curried form `a->(b->c)`. So a multi-binder lambda (`\a b -> …`), a curried lambda (`\a -> \b -> …`),
/// and a function-returning body (`\x -> add x`) all check against a flat multi-arg declared type — each
/// of which the evaluator runs identically. Without this, the curried/nested lambda type
/// (`(?)->(?)->?`) clashes by arity with the flat declared type (`(a,b)->c`). Anything that isn't a
/// lambda-against-a-function-type falls back to inference + unification (the standard rule), so
/// ill-typed and non-lambda bodies are still rejected exactly as before.
fn check(expr: &J, expected: &Ty, env: &Env, inf: &mut Infer) -> Result<()> {
    if expr.get("kind").and_then(|k| k.as_str()) == Some("lambda") {
        if let Ty::Fun(dparams, dret) = inf.resolve(expected) {
            if let Some(params) = expr.get("params").and_then(|p| p.as_array()) {
                let k = params.len();
                if (1..=dparams.len()).contains(&k) {
                    let mut env2 = env.clone();
                    for (p, pt) in params.iter().zip(dparams.iter()) {
                        let name = p["name"].as_str().ok_or_else(|| anyhow!("param name"))?.to_string();
                        env2.insert(name, pt.clone());
                    }
                    let residual = if k == dparams.len() { *dret } else { Ty::Fun(dparams[k..].to_vec(), dret) };
                    return check(&expr["body"], &residual, &env2, inf);
                }
            }
        }
    }
    let t = infer(expr, env, inf)?;
    inf.unify(&t, expected)
}

/// Check a function record's `signature.type` against its `body`.
pub fn typecheck_record(record: &J, body: &J) -> Result<String> {
    let declared = record
        .get("signature")
        .and_then(|s| s.get("type"))
        .ok_or_else(|| anyhow!("record has no signature.type"))?;
    typecheck(declared, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    fn load(name: &str) -> J {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/examples").join(name);
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn double_is_well_typed() {
        let record = load("double.v0.2.json");
        let body = load("body-double.json");
        assert!(typecheck_record(&record, &body).is_ok());
    }

    #[test]
    fn canonical_type_refs_typecheck_as_their_builtins() {
        // `int` spelled as a ref to its canonical type artifact (the v0.2 builtin→ref fold) must
        // check exactly like the builtin spelling — before the fold it became the opaque nominal
        // `ref:<hash>`, which can't unify with the arithmetic body.
        let int_ref =
            json!({ "kind": "ref", "target": crate::canonical_builtin_type_address("int").unwrap() });
        let declared = json!({ "kind": "fn", "params": [int_ref.clone()], "result": int_ref });
        let body = json!({ "kind": "lambda", "params": [ { "name": "n" } ], "body": {
            "kind": "app", "fn": { "kind": "var", "name": "add" },
            "args": [ { "kind": "var", "name": "n" }, { "kind": "var", "name": "n" } ] } });
        typecheck(&declared, &body).unwrap();

        // A NON-canonical ref stays an opaque nominal type: the same body must NOT check.
        let opaque = json!({ "kind": "ref", "target": format!("type_{}", "cd".repeat(32)) });
        let declared = json!({ "kind": "fn", "params": [opaque.clone()], "result": opaque });
        assert!(typecheck(&declared, &body).is_err());
    }

    #[test]
    fn self_recursive_record_is_well_typed() {
        // `self` is bound to the declared signature, so a recursive body type-checks: the recursive
        // `self(tail xs)` call shares the function's own type. (Previously failed: unbound variable self.)
        let record = load("length.json");
        let body = load("body-length.json");
        assert!(typecheck_record(&record, &body).is_ok(), "recursive length should type-check");
    }

    #[test]
    fn is_zero_against_nat_to_bool() {
        let body = load("body-is-zero.json");
        let ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "nat" }],
                         "result": { "kind": "builtin", "name": "bool" } });
        assert!(typecheck(&ty, &body).is_ok(), "is-zero : nat -> bool");
    }

    #[test]
    fn wrong_declared_type_is_rejected() {
        // body-double is nat->nat; claiming nat->bool must fail.
        let body = load("body-double.json");
        let ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "nat" }],
                         "result": { "kind": "builtin", "name": "bool" } });
        assert!(typecheck(&ty, &body).is_err());
    }

    #[test]
    fn polymorphic_identity_checks_and_monomorphic_rejected() {
        // \x -> x  against  forall a. a -> a   (well-typed)
        let idbody = json!({ "kind": "lambda", "params": [{ "name": "x" }], "body": { "kind": "var", "name": "x" } });
        let poly = json!({ "kind": "forall", "vars": ["a"],
            "body": { "kind": "fn", "params": [{ "kind": "var", "name": "a" }], "result": { "kind": "var", "name": "a" } } });
        assert!(typecheck(&poly, &idbody).is_ok());

        // \x -> add(x, x)  against  forall a. a -> a  must FAIL (the skolem `a` is not numeric).
        let dbl = json!({ "kind": "lambda", "params": [{ "name": "x" }],
            "body": { "kind": "app", "fn": { "kind": "var", "name": "add" },
                      "args": [{ "kind": "var", "name": "x" }, { "kind": "var", "name": "x" }] } });
        assert!(typecheck(&poly, &dbl).is_err());
    }

    #[test]
    fn reverse_via_last_and_init_typechecks() {
        // The `cons (last xs) (self (init xs))` reverse against `forall a. List a -> List a`: last : List a
        // -> a, init : List a -> List a, so the body is well-typed now that both are builtins.
        let list_a = json!({ "kind": "apply", "ctor": { "kind": "builtin", "name": "List" }, "args": [{ "kind": "var", "name": "a" }] });
        let ty = json!({ "kind": "forall", "vars": ["a"],
            "body": { "kind": "fn", "params": [list_a.clone()], "result": list_a } });
        let app = |fnj: serde_json::Value, args: serde_json::Value| json!({ "kind": "app", "fn": fnj, "args": args });
        let v = |n: &str| json!({ "kind": "var", "name": n });
        let body = json!({ "kind": "lambda", "params": [{ "name": "xs" }], "body": {
            "kind": "case",
            "scrutinee": app(v("null"), json!([v("xs")])),
            "arms": [
                { "pattern": { "kind": "lit", "value": { "kind": "bool", "value": true } }, "body": v("nil") },
                { "pattern": { "kind": "lit", "value": { "kind": "bool", "value": false } },
                  "body": app(v("cons"), json!([app(v("last"), json!([v("xs")])),
                                                app(v("self"), json!([app(v("init"), json!([v("xs")]))]))])) }] } });
        assert!(typecheck(&ty, &body).is_ok(), "reverse via last/init should type-check as List a -> List a");
    }

    #[test]
    fn string_builtins_typecheck() {
        let app = |fnj: serde_json::Value, args: serde_json::Value| json!({ "kind": "app", "fn": fnj, "args": args });
        let v = |n: &str| json!({ "kind": "var", "name": n });
        let string_ty = json!({ "kind": "builtin", "name": "string" });
        let int_ty = json!({ "kind": "builtin", "name": "int" });
        // The GW2 shape: \xs -> str_join(", ", map(to_string, xs)) : List int -> string.
        let list_int = json!({ "kind": "apply", "ctor": { "kind": "builtin", "name": "List" }, "args": [int_ty] });
        let ty = json!({ "kind": "fn", "params": [list_int], "result": string_ty });
        let body = json!({ "kind": "lambda", "params": [{ "name": "xs" }],
            "body": app(v("str_join"), json!([
                { "kind": "lit", "value": { "kind": "string", "value": ", " } },
                app(v("map"), json!([v("to_string"), v("xs")]))])) });
        assert!(typecheck(&ty, &body).is_ok(), "str_join(\", \", map(to_string, xs)) : List int -> string");
        // parse_int : string -> Sum unifies with a declared structural Maybe-int result.
        let sum = json!({ "kind": "sum", "variants": [
            { "tag": "Just", "type": { "kind": "builtin", "name": "int" } }, { "tag": "None" }] });
        let pty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "string" }], "result": sum });
        let pbody = json!({ "kind": "lambda", "params": [{ "name": "s" }],
            "body": app(v("parse_int"), json!([v("s")])) });
        assert!(typecheck(&pty, &pbody).is_ok(), "parse_int : string -> Maybe int (structural sum)");
        // And a misuse is rejected: str_length of an int is ill-typed.
        let bad_ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "int" }],
                             "result": { "kind": "builtin", "name": "int" } });
        let bad = json!({ "kind": "lambda", "params": [{ "name": "n" }],
            "body": app(v("str_length"), json!([v("n")])) });
        assert!(typecheck(&bad_ty, &bad).is_err(), "str_length(int) must be rejected");
    }

    #[test]
    fn map_builtins_typecheck() {
        let app = |fnj: serde_json::Value, args: serde_json::Value| json!({ "kind": "app", "fn": fnj, "args": args });
        let v = |n: &str| json!({ "kind": "var", "name": n });
        let string_ty = json!({ "kind": "builtin", "name": "string" });
        let int_ty = json!({ "kind": "builtin", "name": "int" });
        let map_ty = json!({ "kind": "apply", "ctor": { "kind": "builtin", "name": "Map" },
                             "args": [string_ty, int_ty.clone()] });
        // The config-lookup shape: \m -> map_get "k" m : Map string int -> Maybe int (structural sum).
        let sum = json!({ "kind": "sum", "variants": [
            { "tag": "Just", "type": { "kind": "builtin", "name": "int" } }, { "tag": "None" }] });
        let get_ty = json!({ "kind": "fn", "params": [map_ty.clone()], "result": sum });
        let get_body = json!({ "kind": "lambda", "params": [{ "name": "m" }],
            "body": app(v("map_get"), json!([
                { "kind": "lit", "value": { "kind": "string", "value": "k" } }, v("m")])) });
        assert!(typecheck(&get_ty, &get_body).is_ok(), "map_get : Map string int -> Maybe int");
        // Building from map_empty: \x -> map_put "a" x map_empty : int -> Map string int.
        let put_ty = json!({ "kind": "fn", "params": [int_ty], "result": map_ty });
        let put_body = json!({ "kind": "lambda", "params": [{ "name": "x" }],
            "body": app(v("map_put"), json!([
                { "kind": "lit", "value": { "kind": "string", "value": "a" } }, v("x"), v("map_empty")])) });
        assert!(typecheck(&put_ty, &put_body).is_ok(), "map_put onto map_empty : int -> Map string int");
        // Misuse rejected: a map value can't flow into a list op.
        let bad_ty = json!({ "kind": "fn", "params": [map_ty],
                             "result": { "kind": "builtin", "name": "int" } });
        let bad = json!({ "kind": "lambda", "params": [{ "name": "m" }],
            "body": app(v("length"), json!([v("m")])) });
        assert!(typecheck(&bad_ty, &bad).is_err(), "length(Map) must be rejected");
    }

    #[test]
    fn curried_application_of_a_multiarg_param_typechecks() {
        // A hand-written recursive foldr against `forall a b. (a -> b -> b) -> b -> List a -> b`.
        // The body applies the 2-arg parameter `f` via juxtaposition `f x y`, which the parser builds as
        // curried application `(f x) y`. The checker must accept this (partial application of a multi-arg
        // function) rather than pinning `f` to a 1-arg function and reporting an arity mismatch — the
        // evaluator curries it and the body runs, so the typechecker has to agree.
        let ty = json!({ "kind": "forall", "vars": ["a", "b"], "body": {
            "kind": "fn", "params": [
                { "kind": "fn", "params": [{ "kind": "var", "name": "a" }, { "kind": "var", "name": "b" }],
                  "result": { "kind": "var", "name": "b" } },
                { "kind": "var", "name": "b" },
                { "kind": "apply", "ctor": { "kind": "builtin", "name": "List" }, "args": [{ "kind": "var", "name": "a" }] }],
            "result": { "kind": "var", "name": "b" } } });
        let app = |fnj: serde_json::Value, args: serde_json::Value| json!({ "kind": "app", "fn": fnj, "args": args });
        let v = |n: &str| json!({ "kind": "var", "name": n });
        let body = json!({ "kind": "lambda",
            "params": [{ "name": "f" }, { "name": "z" }, { "name": "xs" }],
            "body": {
                "kind": "case",
                "scrutinee": app(v("null"), json!([v("xs")])),
                "arms": [
                    { "pattern": { "kind": "lit", "value": { "kind": "bool", "value": true } }, "body": v("z") },
                    { "pattern": { "kind": "lit", "value": { "kind": "bool", "value": false } },
                      "body": app(
                          app(v("f"), json!([app(v("head"), json!([v("xs")]))])),
                          json!([app(app(app(v("self"), json!([v("f")])), json!([v("z")])),
                                     json!([app(v("tail"), json!([v("xs")]))]))])) }] } });
        assert!(typecheck(&ty, &body).is_ok(), "hand-recursive foldr should typecheck under currying");
    }

    #[test]
    fn curried_and_partial_lambdas_check_against_flat_arrow() {
        // A flat 2-arg arrow type. The parser/evaluator treat `int -> int -> int` and its curried forms
        // identically; the checker must too.
        let ty = json!({ "kind": "fn",
            "params": [{ "kind": "builtin", "name": "int" }, { "kind": "builtin", "name": "int" }],
            "result": { "kind": "builtin", "name": "int" } });
        // Curried lambda: \a -> \b -> add a b
        let curried = json!({ "kind": "lambda", "params": [{ "name": "a" }], "body":
            { "kind": "lambda", "params": [{ "name": "b" }], "body":
                { "kind": "app", "fn": { "kind": "var", "name": "add" },
                  "args": [{ "kind": "var", "name": "a" }, { "kind": "var", "name": "b" }] } } });
        assert!(typecheck(&ty, &curried).is_ok(), "curried lambda should check against a flat arrow");
        // Function-returning body: \x -> add x  (partial application of a builtin)
        let partial = json!({ "kind": "lambda", "params": [{ "name": "x" }], "body":
            { "kind": "app", "fn": { "kind": "var", "name": "add" }, "args": [{ "kind": "var", "name": "x" }] } });
        assert!(typecheck(&ty, &partial).is_ok(), "function-returning body should check against a flat arrow");
        // Soundness guard: too MANY binders for the declared arity must still be rejected.
        let three = json!({ "kind": "lambda",
            "params": [{ "name": "a" }, { "name": "b" }, { "name": "c" }],
            "body": { "kind": "var", "name": "a" } });
        assert!(typecheck(&ty, &three).is_err(), "more binders than the declared arity must be rejected");
    }

    #[test]
    fn variant_construction_against_a_sum_type() {
        // \a b -> case b == 0 of { true => None; false => Just(a / b) } : int -> int -> [Just(int) None].
        // Sum types are opaque, so the constructed variant unifies with the declared sum result.
        let body = json!({ "kind": "lambda", "params": [{ "name": "a" }, { "name": "b" }], "body": {
            "kind": "case",
            "scrutinee": { "kind": "app", "fn": { "kind": "var", "name": "eq" },
                "args": [{ "kind": "var", "name": "b" }, { "kind": "lit", "value": { "kind": "int", "value": 0 } }] },
            "arms": [
                { "pattern": { "kind": "lit", "value": { "kind": "bool", "value": true } },
                  "body": { "kind": "variant", "tag": "None" } },
                { "pattern": { "kind": "lit", "value": { "kind": "bool", "value": false } },
                  "body": { "kind": "variant", "tag": "Just",
                    "payload": { "kind": "app", "fn": { "kind": "var", "name": "div" },
                        "args": [{ "kind": "var", "name": "a" }, { "kind": "var", "name": "b" }] } } }] } });
        let sum = json!({ "kind": "sum", "variants": [
            { "tag": "Just", "type": { "kind": "builtin", "name": "int" } }, { "tag": "None" }] });
        let ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "int" }, { "kind": "builtin", "name": "int" }],
                         "result": sum });
        assert!(typecheck(&ty, &body).is_ok(), "safe-div : int -> int -> Maybe int");
        // A type error *inside* the payload is still caught: `Just(not(a))` needs `a : bool`, clashing with int.
        let bad = json!({ "kind": "lambda", "params": [{ "name": "a" }], "body": {
            "kind": "variant", "tag": "Just",
            "payload": { "kind": "app", "fn": { "kind": "var", "name": "add" },
                "args": [{ "kind": "var", "name": "a" },
                    { "kind": "app", "fn": { "kind": "var", "name": "not" }, "args": [{ "kind": "var", "name": "a" }] }] } } });
        let bad_ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "int" }], "result": sum });
        assert!(typecheck(&bad_ty, &bad).is_err(), "a payload type error is not hidden by the opaque Sum");
    }

    #[test]
    fn tuple_construction_and_destructure_typecheck() {
        // \a b -> case (a+b, a-b) of (s,d) => s*d : (int,int) -> int — the tuple destructure binds
        // typed elements (s:int, d:int) and the result is int.
        let body = json!({ "kind": "lambda", "params": [{ "name": "a" }, { "name": "b" }], "body": {
            "kind": "case",
            "scrutinee": { "kind": "tuple", "elems": [
                { "kind": "app", "fn": { "kind": "var", "name": "add" },
                  "args": [{ "kind": "var", "name": "a" }, { "kind": "var", "name": "b" }] },
                { "kind": "app", "fn": { "kind": "var", "name": "sub" },
                  "args": [{ "kind": "var", "name": "a" }, { "kind": "var", "name": "b" }] }] },
            "arms": [{ "pattern": { "kind": "tuple", "elems": [
                { "kind": "bind", "name": "s" }, { "kind": "bind", "name": "d" }] },
                "body": { "kind": "app", "fn": { "kind": "var", "name": "mul" },
                    "args": [{ "kind": "var", "name": "s" }, { "kind": "var", "name": "d" }] } }] } });
        let ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "int" }, { "kind": "builtin", "name": "int" }],
                         "result": { "kind": "builtin", "name": "int" } });
        assert!(typecheck(&ty, &body).is_ok(), "tuple destructure binds typed elements");
        // A tuple RESULT type checks structurally: \n -> (n, neg n) : int -> (int, int).
        let mk = json!({ "kind": "lambda", "params": [{ "name": "n" }], "body": {
            "kind": "tuple", "elems": [
                { "kind": "var", "name": "n" },
                { "kind": "app", "fn": { "kind": "var", "name": "neg" }, "args": [{ "kind": "var", "name": "n" }] }] } });
        let mk_ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "int" }],
            "result": { "kind": "tuple", "elems": [{ "kind": "builtin", "name": "int" }, { "kind": "builtin", "name": "int" }] } });
        assert!(typecheck(&mk_ty, &mk).is_ok(), "tuple construction is a structural product type");
        // Element types are NOT erased: using a tuple element at the wrong type is caught.
        let bad_ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "int" }],
            "result": { "kind": "tuple", "elems": [{ "kind": "builtin", "name": "int" }, { "kind": "builtin", "name": "bool" }] } });
        assert!(typecheck(&bad_ty, &mk).is_err(), "(int, int) is not (int, bool) — elements are typed, not opaque");
    }

    #[test]
    fn nominal_maybe_application_erases_to_sum() {
        // GW8 (real ingested code): the adapters declare optional results NOMINALLY —
        // `apply(Maybe, [int])`, from a Python `-> int | None` — not as a structural sum. The
        // nominal application must erase to the same opaque `Sum`, so a search loop's
        // Just/None-constructing body and a bare map_get body both check against it.
        let maybe_int = json!({ "kind": "apply", "ctor": { "kind": "builtin", "name": "Maybe" },
                                "args": [{ "kind": "builtin", "name": "int" }] });
        let body = json!({ "kind": "lambda", "params": [{ "name": "q" }], "body": {
            "kind": "case", "scrutinee": { "kind": "var", "name": "q" },
            "arms": [
                { "pattern": { "kind": "variant", "tag": "Just", "payload": { "kind": "bind", "name": "n" } },
                  "body": { "kind": "variant", "tag": "Just",
                    "payload": { "kind": "app", "fn": { "kind": "var", "name": "add" },
                        "args": [{ "kind": "var", "name": "n" }, { "kind": "lit", "value": { "kind": "int", "value": 1 } }] } } },
                { "pattern": { "kind": "variant", "tag": "None" }, "body": { "kind": "variant", "tag": "None" } }] } });
        let ty = json!({ "kind": "fn", "params": [maybe_int], "result": maybe_int });
        assert!(typecheck(&ty, &body).is_ok(), "bump : Maybe int -> Maybe int (nominal Maybe)");
        // The erasure is to Sum, not to a free var: a Maybe-typed value is still not an int.
        let misuse = json!({ "kind": "lambda", "params": [{ "name": "q" }],
            "body": { "kind": "app", "fn": { "kind": "var", "name": "add" },
                      "args": [{ "kind": "var", "name": "q" }, { "kind": "lit", "value": { "kind": "int", "value": 1 } }] } });
        let misuse_ty = json!({ "kind": "fn", "params": [maybe_int], "result": { "kind": "builtin", "name": "int" } });
        assert!(typecheck(&misuse_ty, &misuse).is_err(), "Maybe int is not int");
    }

    #[test]
    fn declared_json_builtin_erases_to_sum() {
        // json_get : string -> Json -> [Just(Json) | None] — a declared `Json` param must unify
        // with variant patterns on the body side (both erase to the opaque `Sum`).
        let body = json!({ "kind": "lambda", "params": [{ "name": "k" }, { "name": "j" }], "body": {
            "kind": "case", "scrutinee": { "kind": "var", "name": "j" },
            "arms": [
                { "pattern": { "kind": "variant", "tag": "JObj", "payload": { "kind": "bind", "name": "m" } },
                  "body": { "kind": "app", "fn": { "kind": "app", "fn": { "kind": "var", "name": "map_get" },
                      "args": [{ "kind": "var", "name": "k" }] }, "args": [{ "kind": "var", "name": "m" }] } },
                { "pattern": { "kind": "wildcard" }, "body": { "kind": "variant", "tag": "None" } }] } });
        let ty = json!({ "kind": "fn",
            "params": [{ "kind": "builtin", "name": "string" }, { "kind": "builtin", "name": "Json" }],
            "result": { "kind": "sum", "variants": [
                { "tag": "Just", "type": { "kind": "builtin", "name": "Json" } }, { "tag": "None" }] } });
        assert!(typecheck(&ty, &body).is_ok(), "json_get : string -> Json -> Maybe Json");
        // A declared Json param used as an int is still a type error (Sum ≠ int).
        let misuse = json!({ "kind": "lambda", "params": [{ "name": "j" }],
            "body": { "kind": "app", "fn": { "kind": "var", "name": "add" },
                      "args": [{ "kind": "var", "name": "j" }, { "kind": "lit", "value": { "kind": "int", "value": 1 } }] } });
        let misuse_ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "Json" }],
                                "result": { "kind": "builtin", "name": "int" } });
        assert!(typecheck(&misuse_ty, &misuse).is_err(), "Json is not int — the erasure is to Sum, not to a free var");
    }

    #[test]
    fn arithmetic_is_numeric_over_int_and_float() {
        // \x -> mul(x, x) checks at BOTH float -> float and int -> int (numeric operators, not int-only).
        let body = json!({ "kind": "lambda", "params": [{ "name": "x" }],
            "body": { "kind": "app", "fn": { "kind": "var", "name": "mul" },
                      "args": [{ "kind": "var", "name": "x" }, { "kind": "var", "name": "x" }] } });
        let ty = |n: &str| json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": n }],
                                   "result": { "kind": "builtin", "name": n } });
        assert!(typecheck(&ty("float"), &body).is_ok(), "mul over float : float -> float");
        assert!(typecheck(&ty("int"), &body).is_ok(), "mul over int : int -> int");
        // Comparisons take numeric args too: \x -> gt(x, x) at float -> bool.
        let cmp = json!({ "kind": "lambda", "params": [{ "name": "x" }],
            "body": { "kind": "app", "fn": { "kind": "var", "name": "gt" },
                      "args": [{ "kind": "var", "name": "x" }, { "kind": "var", "name": "x" }] } });
        let cmp_ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "float" }],
                             "result": { "kind": "builtin", "name": "bool" } });
        assert!(typecheck(&cmp_ty, &cmp).is_ok(), "gt over float : float -> bool");
    }

    #[test]
    fn arithmetic_operator_rejects_non_number() {
        // \b -> add(b, b)  against  bool -> bool — `add` needs int or float, so this is ill-typed.
        let body = json!({ "kind": "lambda", "params": [{ "name": "b" }],
            "body": { "kind": "app", "fn": { "kind": "var", "name": "add" },
                      "args": [{ "kind": "var", "name": "b" }, { "kind": "var", "name": "b" }] } });
        let bool_ty = json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": "bool" }],
                              "result": { "kind": "builtin", "name": "bool" } });
        assert!(typecheck(&bool_ty, &body).is_err(), "add over bool must be rejected");
    }

    #[test]
    fn float_report_primitives_typecheck_gw5() {
        let app1 = |f: &str, x: &str| json!({ "kind": "lambda", "params": [{ "name": x }],
            "body": { "kind": "app", "fn": { "kind": "var", "name": f }, "args": [{ "kind": "var", "name": x }] } });
        let fnty = |p: &str, r: &str| json!({ "kind": "fn", "params": [{ "kind": "builtin", "name": p }],
                                              "result": { "kind": "builtin", "name": r } });
        // to_float : int -> float — and only int -> float.
        assert!(typecheck(&fnty("int", "float"), &app1("to_float", "n")).is_ok());
        assert!(typecheck(&fnty("float", "float"), &app1("to_float", "n")).is_err(), "to_float takes an int");
        // to_string is numeric: int -> string AND float -> string, but never bool -> string.
        assert!(typecheck(&fnty("int", "string"), &app1("to_string", "n")).is_ok());
        assert!(typecheck(&fnty("float", "string"), &app1("to_string", "x")).is_ok());
        assert!(typecheck(&fnty("bool", "string"), &app1("to_string", "b")).is_err(), "to_string needs a number");
        // div/mod are numeric like add/mul: float -> float -> float now checks.
        let div2 = json!({ "kind": "lambda", "params": [{ "name": "x" }, { "name": "y" }],
            "body": { "kind": "app", "fn": { "kind": "var", "name": "div" },
                      "args": [{ "kind": "var", "name": "x" }, { "kind": "var", "name": "y" }] } });
        let ty2 = |n: &str| json!({ "kind": "fn",
            "params": [{ "kind": "builtin", "name": n }, { "kind": "builtin", "name": n }],
            "result": { "kind": "builtin", "name": n } });
        assert!(typecheck(&ty2("float"), &div2).is_ok(), "div over float : (float, float) -> float");
        assert!(typecheck(&ty2("int"), &div2).is_ok(), "div over int unchanged");
    }

    #[test]
    fn map_typechecks_via_higher_order_builtin() {
        // \(f, xs) -> map(f, xs) : forall a b. (a->b) -> List a -> List b
        let body = json!({ "kind": "lambda",
            "params": [{ "name": "f" }, { "name": "xs" }],
            "body": { "kind": "app", "fn": { "kind": "var", "name": "map" },
                      "args": [{ "kind": "var", "name": "f" }, { "kind": "var", "name": "xs" }] } });
        let ty = load("type-map.json");
        assert!(typecheck(&ty, &body).is_ok(), "map body should match its polymorphic type");
    }

    // ---- proposal 05 (gcp-provisioning-poc): `secret` ------------------------------------------

    fn b(n: &str) -> J {
        json!({ "kind": "builtin", "name": n })
    }
    fn var(n: &str) -> J {
        json!({ "kind": "var", "name": n })
    }
    fn call(f: &str, args: Vec<J>) -> J {
        json!({ "kind": "app", "fn": var(f), "args": args })
    }
    fn lam(ps: &[&str], body: J) -> J {
        json!({ "kind": "lambda", "params": ps.iter().map(|p| json!({ "name": p })).collect::<Vec<_>>(), "body": body })
    }
    fn arrow(ps: Vec<J>, r: J) -> J {
        json!({ "kind": "fn", "params": ps, "result": r })
    }
    fn int(n: i64) -> J {
        json!({ "kind": "lit", "value": { "kind": "int", "value": n } })
    }

    #[test]
    fn a_secret_is_passed_bound_and_referenced() {
        // \s -> secret_ref(s)
        assert!(typecheck(&arrow(vec![b("secret")], b("string")), &lam(&["s"], call("secret_ref", vec![var("s")]))).is_ok());
        // \n -> let s = gen_secret(n) in secret_ref(s)
        let body = lam(&["n"], json!({ "kind": "let", "name": "s", "value": call("gen_secret", vec![var("n")]),
                                       "body": call("secret_ref", vec![var("s")]) }));
        assert!(typecheck(&arrow(vec![b("int")], b("string")), &body).is_ok());
        // An operation taking a credential parameter: \(user, password) -> str_concat(user, secret_ref(password))
        let body = lam(&["u", "p"], call("str_concat", vec![var("u"), call("secret_ref", vec![var("p")])]));
        assert!(typecheck(&arrow(vec![b("string"), b("secret")], b("string")), &body).is_ok());
    }

    #[test]
    fn a_secret_is_not_a_string() {
        let body = lam(&["s"], call("str_concat", vec![var("s"), json!({ "kind": "lit", "value": { "kind": "string", "value": "x" } })]));
        assert!(typecheck(&arrow(vec![b("secret")], b("string")), &body).is_err());
        assert!(typecheck(&arrow(vec![b("secret")], b("int")), &lam(&["s"], call("str_length", vec![var("s")]))).is_err());
    }

    #[test]
    fn nothing_returns_a_secret() {
        let gen = lam(&["n"], call("gen_secret", vec![var("n")]));
        assert!(typecheck(&arrow(vec![b("int")], b("secret")), &gen).unwrap_err().to_string().contains("may not return"));
        let list_secret = json!({ "kind": "apply", "ctor": b("List"), "args": [b("secret")] });
        assert!(typecheck(&arrow(vec![b("int")], list_secret.clone()), &lam(&["n"], call("nil", vec![]))).is_err());
        let maybe_secret = json!({ "kind": "apply", "ctor": b("Maybe"), "args": [b("secret")] });
        assert!(typecheck(&arrow(vec![b("int")], maybe_secret), &lam(&["n"], json!({ "kind": "variant", "tag": "None" }))).is_err(),
            "Maybe folds to Sum, but the declaration is read on the AST");
        assert!(typecheck(&arrow(vec![list_secret], b("int")), &lam(&["xs"], call("length", vec![var("xs")]))).is_err(),
            "a parameter may be a secret, not carry one");
    }

    #[test]
    fn a_secret_is_never_printed_compared_or_hidden_in_a_variant() {
        let mk = |inner: J| lam(&["n"], json!({ "kind": "let", "name": "s", "value": call("gen_secret", vec![var("n")]), "body": inner }));
        let unit = b("unit");
        let e = typecheck(&arrow(vec![b("int")], unit.clone()), &mk(call("print", vec![var("s")]))).unwrap_err().to_string();
        assert!(e.contains("argument of `print`"), "{e}");
        assert!(typecheck(&arrow(vec![b("int")], b("bool")), &mk(call("eq", vec![var("s"), var("s")]))).is_err());
        assert!(typecheck(&arrow(vec![b("int")], b("bool")), &mk(call("neq", vec![var("s"), var("s")]))).is_err());
        assert!(typecheck(&arrow(vec![b("int")], b("int")), &mk(call("panic", vec![var("s")]))).is_err());
        // Passed as a value, not applied: apply(print, s).
        assert!(typecheck(&arrow(vec![b("int")], unit.clone()), &mk(call("apply", vec![var("print"), var("s")]))).is_err());
        // Hidden in a variant, whose type erases to Sum.
        let json_ty = b("Json");
        let e = typecheck(&arrow(vec![b("int")], json_ty), &mk(json!({ "kind": "variant", "tag": "JStr", "payload": var("s") }))).unwrap_err().to_string();
        assert!(e.contains("variant payload"), "{e}");
        // The ordinary uses of those builtins are untouched.
        assert!(typecheck(&arrow(vec![b("int")], b("bool")), &lam(&["n"], call("eq", vec![var("n"), int(1)]))).is_ok());
        assert!(typecheck(&arrow(vec![b("int")], unit), &lam(&["n"], call("print", vec![var("n")]))).is_ok());
    }
}
