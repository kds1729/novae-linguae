#!/usr/bin/env python3
"""Phase-3 prototype records (gcp-provisioning-poc): the worked example's web service, over the fake
service's CLOUD surface instead of Google Cloud.

Writes every record the provisioning command reads — operation records with real, executable bodies
(the `http` builtin against tooling/fake-service), port types, kinds, four dishes with their recipes,
the needs list, the production profile, the plate and the instance — computes their content
addresses (BLAKE3 over JCS, as nl-validator does), validates the design records against
design/schemas/ and the operation records with `nl-validator validate` + `typecheck`, and prints
the three addresses the provisioning command takes.

Run:  <venv>/bin/python -I build.py [--base http://127.0.0.1:18878] [--validator <nl-validator>]
      (needs blake3, rfc8785, jsonschema; the same venv as design/worked-example/build.py)
Out:  records/  (deterministic: the same --base gives byte-identical records)

Differences from the design-phase worked example, all deliberate: three servings' worth of GCP
detail is collapsed onto the fake API (one URL shape, one auth header); the AlloyDB dish is left out
(the plate does not choose it, and the selector is not part of phase 3); every class a retire step
ensures absent carries a readiness declaration (the planner's `no-readiness-declaration: sql-user`
finding); the database endpoint names its instance, so a consumer can require the instance ready.
"""
import argparse, json, pathlib, subprocess, sys
import blake3, rfc8785
from jsonschema import Draft202012Validator
from referencing import Registry, Resource

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[2]
SCHEMAS = HERE.parent / 'design' / 'schemas'
SPEC = ROOT / 'spec'
ap = argparse.ArgumentParser()
ap.add_argument('--base', default='http://127.0.0.1:18878')
ap.add_argument('--validator', default=str(ROOT / 'tooling/validator/target/release/nl-validator'))
ap.add_argument('--out', default=str(HERE / 'records'))
A = ap.parse_args()
OUT = pathlib.Path(A.out)
OUT.mkdir(parents=True, exist_ok=True)
for f in OUT.glob('*.json'):
    f.unlink()

def canon(o): return rfc8785.dumps(o)
def addr(prefix, o): return f"{prefix}_{blake3.blake3(canon({k: v for k, v in o.items() if k != 'hash'})).hexdigest()}"

def load(p): return json.loads(pathlib.Path(p).read_text())
module_schemas = {p.name: load(p) for p in SCHEMAS.glob('*.schema.json')}
spec_schemas = {n: load(SPEC / n) for n in ['type-expression.schema.json', 'predicate-expression.schema.json',
                                             'value-expression.schema.json', 'function-record.v0.2.schema.json']}
reg = Registry()
for name, sch in {**module_schemas, **spec_schemas}.items():
    reg = reg.with_resource(sch['$id'], Resource.from_contents(sch)).with_resource(name, Resource.from_contents(sch))
validators = {n: Draft202012Validator(s, registry=reg) for n, s in {**module_schemas, **spec_schemas}.items()}
def validate(obj, schema):
    errs = sorted(validators[schema].iter_errors(obj), key=lambda e: list(e.path))
    if errs:
        e = errs[0]
        sys.exit(f"SCHEMA FAIL {schema} at {'/'.join(map(str, e.path))}: {e.message[:400]}")

def write(name, obj):
    (OUT / f"{name}.json").write_text(json.dumps(obj, indent=1, ensure_ascii=False) + "\n")

def emit(name, prefix, obj, schema):
    obj = dict(obj); obj['hash'] = addr(prefix, obj)
    validate(obj, schema); write(name, obj)
    return obj['hash']

# ---------------------------------------------------------------- value and type constructors
def S(v): return {"kind": "string", "value": v}
def N(v): return {"kind": "nat", "value": v}
def B(v): return {"kind": "bool", "value": v}
def V(tag): return {"kind": "variant", "tag": tag}
def REC(**f): return {"kind": "record", "fields": [{"name": k, "value": v} for k, v in sorted(f.items())]}
def T(n): return {"kind": "builtin", "name": n}
def T_REC(**f): return {"kind": "record", "fields": [{"name": k, "type": v} for k, v in sorted(f.items())]}
def T_SUM(*tags): return {"kind": "sum", "variants": [{"tag": t} for t in tags]}

# ---------------------------------------------------------------- operation records (executable)
def var(n): return {"kind": "var", "name": n}
def lit(v): return {"kind": "lit", "value": v}
def app(f, *args):
    e = var(f)
    for a in args:  # curried, as the parser emits
        e = {"kind": "app", "fn": e, "args": [a]}
    return e
def concat(*parts):
    e = parts[0]
    for p in parts[1:]:
        e = app('str_concat', e, p)
    return e

# Every operation record carries one example, OBSERVED against the fake service: a call that
# changes nothing (a read or delete of a resource that never existed, a create with an unnamed
# body) and that the service answers deterministically. `nl-validator run` then re-checks it live.
import socket, time, urllib.request, urllib.error, atexit
_host, _port = A.base.split('//')[1].split(':')
def _listening():
    with socket.socket() as so:
        return so.connect_ex((_host, int(_port))) == 0
if not _listening():
    _svc = subprocess.Popen([sys.executable, '-I', str(ROOT / 'tooling/fake-service/fake_service.py'), '--port', _port],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    atexit.register(_svc.terminate)
    for _ in range(50):
        if _listening(): break
        time.sleep(0.1)
def observe(method, url, body):
    req = urllib.request.Request(url, data=body.encode() if body else None, method=method,
                                 headers={'Authorization': 'Bearer test-token', 'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(req) as r:
            return r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()

HEADERS = app('map_put', lit(S('Authorization')), lit(S('Bearer {{secret:cloud_token}}')),
              app('map_put', lit(S('Content-Type')), lit(S('application/json')), var('map_empty')))
RESULT = T_REC(status=T('int'), body=T('string'))
OPS = {}

def emit_op(name, method, path, params, body=None, secret_param=None):
    """An operation over the fake CLOUD surface: `base` + /cloud/v1/projects/{project}/<path>.
    `path` is a list of literal segments and parameter names (prefixed `$`). `body` is a body
    parameter name, or a callable building the body expression (for a secret parameter)."""
    ps = ['base', 'project'] + params
    url = [var('base'), lit(S('/cloud/v1/projects/')), var('project')]
    for seg in path:
        url += [lit(S('/')), var(seg[1:]) if seg.startswith('$') else lit(S(seg))]
    b = body(var) if callable(body) else (var(body) if body else lit(S('')))
    expr = {"kind": "lambda", "params": [{"name": p} for p in ps], "body": app('http', lit(S(method)), concat(*url), HEADERS, b)}
    eh = f"expr_{blake3.blake3(canon(expr)).hexdigest()}"
    write(f"body-{name}", expr)
    types = [T('secret') if p == secret_param else T('string') for p in ps]
    ex_vals = {p: ('{}' if p == body else 'x' if p == secret_param else 'never-created') for p in params}
    ex_vals.update(base=A.base, project='example')
    ex_url = f"{A.base}/cloud/v1/projects/example" + ''.join('/' + (ex_vals[g[1:]] if g.startswith('$') else g) for g in path)
    ex_body = '{"payload":{"data":"x"}}' if callable(body) else ('{}' if body else '')
    status, text = observe(method, ex_url, ex_body)
    example = {"args": [S(ex_vals[p]) for p in ps],
               "result": {"kind": "record", "fields": [{"name": "body", "value": S(text)}, {"name": "status", "value": {"kind": "int", "value": status}}]}}
    hint = ''.join('_' + c.lower() if c.isupper() else c for c in name)  # name hints are snake_case
    rec = {"schema_version": "0.2.0", "name_hints": [hint],
           "signature": {"type": {"kind": "fn", "params": types, "result": RESULT}, "refinements": [],
                         "effects": ["net.read" if method == 'GET' else "net.write"], "capabilities": [], "terminates": "always"},
           "examples": [example], "intent_tags": ["io", "io/network/http"], "derived_from": None, "supersedes": None, "body_hash": eh}
    rec['hash'] = addr('fn', rec)
    validate(rec, 'function-record.v0.2.schema.json')
    write(f"op-{name}", rec)
    for cmd in (['validate', str(SPEC / 'function-record.v0.2.schema.json'), str(OUT / f'op-{name}.json')],
                ['typecheck', str(OUT / f'op-{name}.json'), '--body', str(OUT / f'body-{name}.json')],
                ['run', str(OUT / f'op-{name}.json'), '--records', str(OUT), '--secret', 'cloud_token=test-token']):
        r = subprocess.run([A.validator] + cmd, capture_output=True, text=True)
        if r.returncode != 0:
            sys.exit(f"nl-validator {cmd[0]} refused op {name}: {r.stdout}{r.stderr}")
    got = subprocess.run([A.validator, 'hash', str(OUT / f'op-{name}.json')], capture_output=True, text=True).stdout.strip()
    if got != rec['hash']:
        sys.exit(f"address mismatch for op {name}: builder {rec['hash']} vs nl-validator {got}")
    OPS[name] = rec['hash']

for coll, one in [('networks', 'network'), ('addresses', 'address'), ('connections', 'connection'),
                  ('sqlInstances', 'instance'), ('secrets', 'secret'), ('buckets', 'bucket'), ('services', 'service')]:
    emit_op(f'{coll}_insert', 'POST', [coll], ['body'], body='body')
    emit_op(f'{coll}_get', 'GET', [coll, f'${one}'], [one])
    emit_op(f'{coll}_delete', 'DELETE', [coll, f'${one}'], [one])
emit_op('users_insert', 'POST', ['sqlInstances', '$instance', 'users'], ['instance', 'body'], body='body')
emit_op('users_get', 'GET', ['sqlInstances', '$instance', 'users', '$user'], ['instance', 'user'])
# The credential parameter is typed `secret` (proposal 05): the body can only reference it.
emit_op('secrets_add_version', 'POST', ['secrets', '$secret', 'versions'], ['secret', 'payload'],
        body=lambda v: concat(lit(S('{"payload":{"data":"')), app('secret_ref', v('payload')), lit(S('"}}'))), secret_param='payload')
emit_op('versions_latest_get', 'GET', ['secrets', '$secret', 'versions', 'latest'], ['secret'])

# ---------------------------------------------------------------- port types and kinds
TYPES = {}
def emit_type(name, node):
    validate(node, 'type-expression.schema.json')
    TYPES[name] = f"type_{blake3.blake3(canon(node)).hexdigest()}"
    write(f"type-{name}", node)
emit_type('network-ref', T_REC(name=T('string'), self_link=T('string')))
emit_type('connection-endpoint', T_REC(instance=T('string'), host=T('string'), port=T('nat')))
emit_type('secret-reference', T_REC(store=T('string'), name=T('string'), version=T('string')))
emit_type('bucket-ref', T_REC(name=T('string')))
emit_type('service-url', T_REC(name=T('string'), url=T('string')))
def TREF(n): return {"kind": "ref", "target": TYPES[n]}

KINDS = {}
def emit_kind(name, attrs, docs):
    KINDS[name] = emit(f"kind-{name}", 'kind', {"kind": "kind", "schema_version": "0.1.0", "name": name, "attributes": T_REC(**attrs),
        "attribute_docs": [{"name": n, "doc": d} for n, d in sorted(docs.items())], "supersedes": None}, 'kind.schema.json')
emit_kind('network', dict(private_service_access=T('bool'), subnets=T('nat'), nat=T('bool')),
          dict(private_service_access="managed services can attach by private address", subnets="subnets it comes with", nat="outbound NAT provided"))
emit_kind('relational-database', dict(engine=T_SUM('Postgres', 'Mysql'), major=T('nat'), ha=T('bool'), regions=T('nat'), encryption_at_rest=T('bool')),
          dict(engine="the engine", major="its major version", ha="automatic failover", regions="regions holding a copy", encryption_at_rest="stored data encrypted"))
emit_kind('object-store', dict(versioning=T('bool'), public_read=T('bool')), dict(versioning="overwrites keep the previous version", public_read="anonymous reads allowed"))
emit_kind('container-service', dict(min_instances=T('nat'), max_concurrency=T('nat')), dict(min_instances="instances kept warm", max_concurrency="requests one instance serves at once"))

# ---------------------------------------------------------------- bindings, keys, refinements
BASE = {"kind": "lit", "value": S(A.base)}
def b_in(n): return {"kind": "input", "name": n}
def b_at(n, i): return {"kind": "input-at", "name": n, "index": i}
def b_der(s): return {"kind": "derive", "from": "name", "suffix": s}
def b_wire(n, f): return {"kind": "wire", "name": n, "field": f}
def b_out(o, out): return {"kind": "operation-output", "operation": o, "output": out}
def b_json(**f): return {"kind": "json", "fields": f}
def b_lit(v): return {"kind": "lit", "value": v}
def b_rec(**f): return {"kind": "record", "fields": f}
SECRET = {"kind": "secret", "generate": {"length": 32}}
RK = lambda i: {"kind": "resource-key", "index": i}
def k_body(field='name', arg=2): return {"kind": "body-field", "arg": arg, "field": field}
def REQ(c, key, st="exists"): return {"kind": "requires", "resource": {"class": c, "key": key}, "state": st}
def ENS(c, key, st="exists"): return {"kind": "ensures", "resource": {"class": c, "key": key}, "state": st}
def step(id_, op, args, refs, outputs=None):
    s = {"id": id_, "target": OPS[op], "args": args, "refinements": refs}
    if outputs: s["outputs"] = [{"name": n, "path": p} for n, p in outputs]
    return s
def ready(cls, op, args, path, equals, limit=60, match=None):
    r = {"class": cls, "probe": OPS[op], "args": [BASE, b_in('project')] + args, "ready_when": {"path": path, "equals": S(equals)},
         "limit_seconds": limit, "interval_seconds": 1}
    if match:  # idempotent provisioning: the settings an existing resource must have to be skipped
        r["match"] = [{"path": p, "equals": b} for p, b in match]
    return r
P = [BASE, b_in('project')]

DISHES = {}
def emit_dish(name, kind, provides, names, placements, wires, outputs, recipe):
    rcp = {"kind": "recipe", "schema_version": "0.1.0", "components": [], **recipe}
    rcp_addr = emit(f"recipe-{name}", 'rcp', rcp, 'recipe.schema.json')
    d = {"kind": "dish", "schema_version": "0.1.0", "name_hints": [name.replace('-', '_')], "of_kind": KINDS[kind], "provides": provides,
         "inputs": {"names": [{"name": n} for n in names], "placements": placements, "wires": [{"name": n, "type": t} for n, t in wires]},
         "outputs": [{"name": n, "type": t} for n, t in outputs], "recipe": rcp_addr, "supersedes": None}
    DISHES[name] = emit(f"dish-{name}", 'dish', d, 'dish.schema.json')

PROJECT = {"name": "project", "placement": "project"}
emit_dish('vpc-psa', 'network', REC(private_service_access=B(True), subnets=N(0), nat=B(False)), ['name'], [PROJECT], [],
    [('network', TREF('network-ref'))], dict(
    operations=[
        step('net-insert', 'networks_insert', P + [b_json(name=b_in('name'), routingMode=b_lit(S('REGIONAL')))], [ENS('network', [k_body()])], [('self-link', ['selfLink'])]),
        step('addr-insert', 'addresses_insert', P + [b_json(name=b_der('-psa'), network=b_out('net-insert', 'self-link'))],
             [REQ('network', [b_in('name')]), ENS('global-address', [k_body()])]),
        step('psa-connect', 'connections_insert', P + [b_json(name=b_in('name'), network=b_out('net-insert', 'self-link'), reservedPeeringRange=b_der('-psa'))],
             [REQ('network', [b_in('name')]), REQ('global-address', [b_der('-psa')]), ENS('psa-connection', [k_body()])]),
    ],
    retire=[
        step('psa-delete', 'connections_delete', P + [b_in('name')], [ENS('psa-connection', [b_in('name')], 'absent')]),
        step('addr-delete', 'addresses_delete', P + [b_der('-psa')], [REQ('psa-connection', [b_in('name')], 'absent'), ENS('global-address', [b_der('-psa')], 'absent')]),
        step('net-delete', 'networks_delete', P + [b_in('name')],
             [REQ('psa-connection', [b_in('name')], 'absent'), REQ('global-address', [b_der('-psa')], 'absent'), ENS('network', [b_in('name')], 'absent')]),
    ],
    readiness=[ready('network', 'networks_get', [RK(0)], ['state'], 'READY', match=[(['routingMode'], b_lit(S('REGIONAL')))]),
               ready('global-address', 'addresses_get', [RK(0)], ['state'], 'RESERVED'),
               ready('psa-connection', 'connections_get', [RK(0)], ['state'], 'ACTIVE')],
    create_only=['private_service_access'],
    outputs=[{"name": "network", "from": b_rec(name=b_in('name'), self_link=b_out('net-insert', 'self-link'))}]))

emit_dish('cloudsql-pg15-ha-2r', 'relational-database', REC(engine=V('Postgres'), major=N(15), ha=B(True), regions=N(2), encryption_at_rest=B(True)),
    ['name'], [PROJECT, {"name": "regions", "placement": "regions", "count": 2}], [('network', TREF('network-ref'))],
    [('endpoint', TREF('connection-endpoint')), ('credential', TREF('secret-reference'))], dict(
    operations=[
        step('inst-insert', 'sqlInstances_insert', P + [b_json(name=b_in('name'), region=b_at('regions', 0), databaseVersion=b_lit(S('POSTGRES_15')),
                                                               availabilityType=b_lit(S('REGIONAL')), privateNetwork=b_wire('network', 'self_link'))],
             [REQ('psa-connection', [b_wire('network', 'name')]), ENS('sql-instance', [k_body()])], [('ip', ['ipAddresses', 0, 'ipAddress'])]),
        step('replica-insert', 'sqlInstances_insert', P + [b_json(name=b_der('-replica'), region=b_at('regions', 1), masterInstanceName=b_in('name'),
                                                                  databaseVersion=b_lit(S('POSTGRES_15')), privateNetwork=b_wire('network', 'self_link'))],
             [REQ('sql-instance', [b_in('name')], 'ready'), ENS('sql-instance', [k_body()])]),
        step('secret-create', 'secrets_insert', P + [b_json(name=b_der('-cred'))], [ENS('secret', [k_body()])]),
        step('secret-version', 'secrets_add_version', P + [b_der('-cred'), SECRET],
             [REQ('secret', [b_der('-cred')]), ENS('secret-version', [b_der('-cred')])], [('version', ['selfLink'])]),
        step('user-insert', 'users_insert', P + [b_in('name'), b_json(name=b_lit(S('app')), password=SECRET)],
             [REQ('sql-instance', [b_in('name')], 'ready'), REQ('secret-version', [b_der('-cred')]), ENS('sql-user', [b_in('name'), b_lit(S('app'))])]),
    ],
    retire=[
        step('replica-delete', 'sqlInstances_delete', P + [b_der('-replica')], [ENS('sql-instance', [b_der('-replica')], 'absent')]),
        step('inst-delete', 'sqlInstances_delete', P + [b_in('name')],
             [REQ('sql-instance', [b_der('-replica')], 'absent'), ENS('sql-instance', [b_in('name')], 'absent'), ENS('sql-user', [b_in('name'), b_lit(S('app'))], 'absent')]),
        step('secret-delete', 'secrets_delete', P + [b_der('-cred')], [ENS('secret', [b_der('-cred')], 'absent'), ENS('secret-version', [b_der('-cred')], 'absent')]),
    ],
    readiness=[ready('sql-instance', 'sqlInstances_get', [RK(0)], ['state'], 'RUNNABLE'),
               ready('sql-user', 'users_get', [RK(0), RK(1)], ['state'], 'READY'),
               ready('secret', 'secrets_get', [RK(0)], ['state'], 'ACTIVE'),
               ready('secret-version', 'versions_latest_get', [RK(0)], ['state'], 'ENABLED')],
    create_only=['engine', 'major', 'regions'],
    outputs=[{"name": "endpoint", "from": b_rec(instance=b_in('name'), host=b_out('inst-insert', 'ip'), port=b_lit(N(5432)))},
             {"name": "credential", "from": b_rec(store=b_lit(S('secret-manager')), name=b_der('-cred'), version=b_out('secret-version', 'version'))}]))

emit_dish('gcs-versioned-private', 'object-store', REC(versioning=B(True), public_read=B(False)), ['name'], [PROJECT, {"name": "region", "placement": "region"}], [],
    [('bucket', TREF('bucket-ref'))], dict(
    operations=[step('bucket-insert', 'buckets_insert', P + [b_json(name=b_in('name'), location=b_in('region'), versioning=b_json(enabled=b_lit(B(True))),
                                                                     iamConfiguration=b_json(publicAccessPrevention=b_lit(S('enforced'))))],
                     [ENS('bucket', [k_body()])])],
    retire=[step('bucket-delete', 'buckets_delete', P + [b_in('name')], [ENS('bucket', [b_in('name')], 'absent')])],
    readiness=[ready('bucket', 'buckets_get', [RK(0)], ['state'], 'READY')],
    create_only=[], outputs=[{"name": "bucket", "from": b_rec(name=b_in('name'))}]))

emit_dish('cloudrun-min1-c80', 'container-service', REC(min_instances=N(1), max_concurrency=N(80)), ['name'], [PROJECT, {"name": "region", "placement": "region"}],
    [('network', TREF('network-ref')), ('database', TREF('connection-endpoint')), ('credential', TREF('secret-reference')), ('assets', TREF('bucket-ref'))],
    [('service', TREF('service-url'))], dict(
    operations=[step('svc-create', 'services_insert', P + [b_json(name=b_in('name'), region=b_in('region'), network=b_wire('network', 'self_link'),
                                                                   minInstances=b_lit(N(1)), maxConcurrency=b_lit(N(80)),
                                                                   env=b_json(DB_HOST=b_wire('database', 'host'), DB_SECRET=b_wire('credential', 'name'),
                                                                              DB_SECRET_VERSION=b_wire('credential', 'version'), ASSETS=b_wire('assets', 'name')))],
                     [REQ('network', [b_wire('network', 'name')]), REQ('sql-instance', [b_wire('database', 'instance')], 'ready'),
                      REQ('secret-version', [b_wire('credential', 'name')]), REQ('bucket', [b_wire('assets', 'name')]), ENS('run-service', [k_body()])],
                     [('uri', ['uri'])])],
    retire=[step('svc-delete', 'services_delete', P + [b_in('name')], [ENS('run-service', [b_in('name')], 'absent')])],
    readiness=[ready('run-service', 'services_get', [RK(0)], ['state'], 'READY')],
    create_only=[], outputs=[{"name": "service", "from": b_rec(name=b_in('name'), url=b_out('svc-create', 'uri'))}]))

# ---------------------------------------------------------------- needs list, profile, plate, instance
def P_(op, *args): return {"kind": "app", "op": op, "args": list(args)}
def PV(n): return {"kind": "var", "name": n}
def PL(v): return {"kind": "lit", "value": v}
needs = {"kind": "needs-list", "schema_version": "0.1.0", "name_hints": ["webshop_api_prototype"], "needs": [
    {"name": "api-network", "of_kind": KINDS['network'], "constraints": P_('eq', PV('private_service_access'), PL(True)), "wires": []},
    {"name": "primary-db", "of_kind": KINDS['relational-database'],
     "constraints": P_('and', P_('eq', PV('engine'), PL(V('Postgres'))), P_('and', P_('ge', PV('major'), PL(15)), P_('eq', PV('encryption_at_rest'), PL(True)))),
     "wires": [{"role": "lives-in", "to": "api-network"}]},
    {"name": "assets", "of_kind": KINDS['object-store'], "constraints": P_('and', P_('eq', PV('versioning'), PL(True)), P_('eq', PV('public_read'), PL(False))), "wires": []},
    {"name": "api", "of_kind": KINDS['container-service'], "constraints": P_('ge', PV('max_concurrency'), PL(80)),
     "wires": [{"role": "lives-in", "to": "api-network"}, {"role": "reads-from", "to": "primary-db"}, {"role": "reads-from", "to": "assets"}]}]}
NEEDS = emit('needs-list-webshop', 'needs', needs, 'needs-list.schema.json')
PROFILE = emit('profile-production', 'prof', {"kind": "profile", "schema_version": "0.1.0", "name": "production", "constraints": [
    {"of_kind": KINDS['relational-database'], "predicate": P_('and', P_('eq', PV('ha'), PL(True)), P_('ge', PV('regions'), PL(2)))},
    {"of_kind": KINDS['container-service'], "predicate": P_('ge', PV('min_instances'), PL(1))}], "sharing": []}, 'profile.schema.json')
def W(need, role, to, osid, oport, isid, iport):
    return {"need": need, "role": role, "to": to, "output": {"serving": osid, "port": oport}, "input": {"serving": isid, "port": iport}}
PLATE = emit('plate-webshop-production', 'plate', {"kind": "plate", "schema_version": "0.1.0", "needs_list": NEEDS, "profile": PROFILE,
    "servings": [{"id": "s1", "dish": DISHES['vpc-psa']}, {"id": "s2", "dish": DISHES['cloudsql-pg15-ha-2r']},
                 {"id": "s3", "dish": DISHES['gcs-versioned-private']}, {"id": "s4", "dish": DISHES['cloudrun-min1-c80']}],
    "coverage": [{"need": "api-network", "serving": "s1"}, {"need": "primary-db", "serving": "s2"}, {"need": "assets", "serving": "s3"}, {"need": "api", "serving": "s4"}],
    "wires": [W('primary-db', 'lives-in', 'api-network', 's1', 'network', 's2', 'network'),
              W('api', 'lives-in', 'api-network', 's1', 'network', 's4', 'network'),
              W('api', 'reads-from', 'primary-db', 's2', 'endpoint', 's4', 'database'),
              W('api', 'reads-from', 'primary-db', 's2', 'credential', 's4', 'credential'),
              W('api', 'reads-from', 'assets', 's3', 'bucket', 's4', 'assets')],
    "overrides": [], "cleanup_manifest": []}, 'plate.schema.json')
G = 1
def NM(v, suffix=None):
    e = {"path": ["name"], "value": v}
    if suffix: e["suffix"] = suffix
    return e
INSTANCE = emit('instance-webshop-g1', 'inst', {"kind": "instance", "schema_version": "0.1.0", "plate": PLATE, "lineage": "proto/webshop/production", "generation": G,
    "servings": [
        {"id": "s1", "placement": {"project": "proto-webshop"}, "names": [NM(f"webshop-g{G}-api-network"), NM(f"webshop-g{G}-api-network-psa", "-psa")]},
        {"id": "s2", "placement": {"project": "proto-webshop", "regions": ["europe-west1", "europe-west4"]},
         "names": [NM(f"webshop-g{G}-primary-db"), NM(f"webshop-g{G}-primary-db-replica", "-replica"), NM(f"webshop-g{G}-primary-db-cred", "-cred")]},
        {"id": "s3", "placement": {"project": "proto-webshop", "region": "europe-west1"}, "names": [NM(f"webshop-g{G}-assets")]},
        {"id": "s4", "placement": {"project": "proto-webshop", "region": "europe-west1"}, "names": [NM(f"webshop-g{G}-api")]}]}, 'instance.schema.json')

print(f"{len(list(OUT.glob('*.json')))} files in {OUT}  ({len(OPS)} operation records validated, type-checked and run live by nl-validator)")
print(f"--needs {NEEDS}\n--plate {PLATE}\n--instance {INSTANCE}")
(OUT.parent / 'ADDRESSES').write_text(f"needs {NEEDS}\nplate {PLATE}\ninstance {INSTANCE}\n")
