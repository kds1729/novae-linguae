#!/usr/bin/env python3
"""The phase-3 gate, re-runnable: the worked example provisions, scrubs, and audits clean against the
fake service's CLOUD surface (gcp-provisioning-poc README section 10, phase 3).

Starts its own fake service on --port (the port the records were built for), copies records/ into a
fresh work directory (receipts and plans are published there, never into records/), and checks:

  1. provision                        -> PROVISIONED (every step done; the database waited for)
  2. audit while it stands            -> LEFTOVER naming every recorded resource
  3. scrub                            -> SCRUBBED (dependents first, each delete observed)
  4. audit                            -> CLEAN
  5. scrub again                      -> SCRUBBED with nothing left to delete (idempotent, R20)
  6. a foreign network takes the name -> provision STOPS: it exists with other settings (config-mismatch),
                                         partial receipt
  7. scrub the partial receipt        -> removes only what the run made; the foreign network stands (R31)
  8. audit the partial receipt        -> CLEAN
  9. provision, then provision again  -> the second run skips every existing, matching resource (idempotent)
 10. scrub and audit                  -> SCRUBBED, CLEAN
 11. provision --dry-run              -> lists what would run; nothing created, no receipt
 12. provision --parallel 4           -> PROVISIONED; every step's start and end in the progress log
 13. scrub without --confirm          -> refused before anything runs; scrub --dry-run lists the deletes
 14. scrub --keep s3                  -> SCRUBBED except the kept serving, which stands
 15. scrub the same receipt again     -> removes what was kept; audit CLEAN

Run:  python3 -I gate.py [--port 18878] [--workdir <dir>] [--nl-provision <binary>]
Exit 0 when every expectation holds; the first miss is printed with the command's output.
"""
import argparse, json, pathlib, shutil, socket, subprocess, sys, time, urllib.request

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[2]
ap = argparse.ArgumentParser()
ap.add_argument('--port', default='18878')
ap.add_argument('--workdir', default=str(HERE / 'run'))
ap.add_argument('--nl-provision', default=str(ROOT / 'tooling/validator/target/release/nl-provision'))
A = ap.parse_args()

addrs = dict(line.split() for line in (HERE / 'ADDRESSES').read_text().splitlines())
work = pathlib.Path(A.workdir)
if work.exists():
    shutil.rmtree(work)
shutil.copytree(HERE / 'records', work)

with socket.socket() as so:
    if so.connect_ex(('127.0.0.1', int(A.port))) == 0:
        sys.exit(f"port {A.port} is busy — the gate needs a fresh fake service (stop the one running there)")
svc = subprocess.Popen([sys.executable, '-I', str(ROOT / 'tooling/fake-service/fake_service.py'), '--port', A.port, '--cloud-polls', '2'],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
for _ in range(50):
    with socket.socket() as so:
        if so.connect_ex(('127.0.0.1', int(A.port))) == 0:
            break
    time.sleep(0.1)

WORLD = ['--records', str(work), '--grant', 'net.write@127.0.0.1', '--grant', 'net.read@127.0.0.1', '--secret', 'cloud_token=test-token']
PROVISION = ['provision', '--needs', addrs['needs'], '--plate', addrs['plate'], '--instance', addrs['instance']]
CONFIRM = ['--confirm', 'proto/webshop/production']

def nlp(*args):
    r = subprocess.run([A.nl_provision, *args, *WORLD], capture_output=True, text=True)
    return r.returncode, r.stdout + r.stderr

def expect(n, what, ok, out):
    print(f"{'ok  ' if ok else 'MISS'} {n}. {what}")
    if not ok:
        print(out)
        svc.terminate()
        sys.exit(1)

def last_receipt(kind):
    rs = [json.loads(p.read_text()) for p in work.glob('receipt-*.json')]
    rs = [r for r in rs if r['receipt_kind'] == kind]
    return max(rs, key=lambda r: r['finished'] + r['hash'])['hash'] if rs else None

def cloud(method, path, body=None):
    req = urllib.request.Request(f"http://127.0.0.1:{A.port}/cloud/v1/projects/proto-webshop/{path}", method=method,
                                 data=json.dumps(body).encode() if body else None,
                                 headers={'Authorization': 'Bearer test-token', 'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(req) as r:
            return r.status
    except urllib.error.HTTPError as e:
        return e.code

try:
    rc, out = nlp(*PROVISION)
    expect(1, 'provision', rc == 0 and 'PROVISIONED' in out and 'ready after' in out, out)
    k = last_receipt('provisioning')
    rc, out = nlp('audit', '--receipt', k)
    expect(2, 'audit while it stands names every recorded resource', rc != 0 and 'LEFTOVER     10 resource(s)' in out, out)
    rc, out = nlp('scrub', '--receipt', k, *CONFIRM)
    expect(3, 'scrub', rc == 0 and 'SCRUBBED' in out, out)
    rc, out = nlp('audit', '--receipt', k)
    expect(4, 'audit after scrub', rc == 0 and 'CLEAN' in out, out)
    rc, out = nlp('scrub', '--receipt', k, *CONFIRM)
    expect(5, 'scrub again is idempotent', rc == 0 and 'nothing left to delete' in out, out)

    for p in work.glob('receipt-*.json'):
        p.unlink()
    expect(6, 'a foreign network takes the name', cloud('POST', 'networks', {"name": "webshop-g1-api-network", "owner": "someone-else"}) == 200, '')
    rc, out = nlp(*PROVISION)
    expect(6, 'provision stops at the mismatch, by name', rc != 0 and 'config-mismatch: s1/net-insert' in out and 'partial receipt' in out, out)
    k = last_receipt('provisioning')
    rc, out = nlp('scrub', '--receipt', k, *CONFIRM)
    expect(7, 'scrub removes only what the run made', rc == 0 and 'leave     s1/net-delete' in out and 'SCRUBBED' in out, out)
    expect(7, 'the foreign network still stands', cloud('GET', 'networks/webshop-g1-api-network') == 200, '')
    rc, out = nlp('audit', '--receipt', k)
    expect(8, 'audit the partial receipt', rc == 0 and 'CLEAN' in out, out)

    expect(9, 'the foreign network is removed', cloud('DELETE', 'networks/webshop-g1-api-network') in (200, 204), '')
    rc, out = nlp(*PROVISION)
    expect(9, 'provision', rc == 0 and 'PROVISIONED' in out, out)
    rc, out = nlp(*PROVISION)
    creates = sum(1 for l in out.splitlines() if l.startswith('done') and 'skipped' in l)
    expect(9, 'provision again skips what exists and matches', rc == 0 and 'PROVISIONED' in out and creates >= 8 and 'answered 409' not in out, out)
    k = last_receipt('provisioning')
    rc, out = nlp('scrub', '--receipt', k, *CONFIRM)
    expect(10, 'scrub the second run', rc == 0 and 'SCRUBBED' in out, out)
    rc, out = nlp('audit', '--receipt', k)
    expect(10, 'audit after scrub', rc == 0 and 'CLEAN' in out, out)

    for p in work.glob('receipt-*.json'):
        p.unlink()
    rc, out = nlp(*PROVISION, '--dry-run')
    expect(11, 'dry run lists the steps and stops', rc == 0 and 'DRY-RUN' in out and 'would-run' in out and 'PLAN-SOUND' in out, out)
    expect(11, 'nothing was created', cloud('GET', 'networks/webshop-g1-api-network') == 404 and not list(work.glob('receipt-*.json')), out)

    progress = work / 'progress.jsonl'
    rc, out = nlp(*PROVISION, '--parallel', '4', '--progress', str(progress))
    expect(12, 'provision with four at a time', rc == 0 and 'PROVISIONED' in out, out)
    events = [json.loads(l) for l in progress.read_text().splitlines()]
    starts = {e['label'] for e in events if e['phase'] == 'start'}
    ends = {e['label'] for e in events if e['phase'] in ('done', 'skipped')}
    expect(12, 'every step reported its start and its end', starts and starts == ends, progress.read_text())
    k = last_receipt('provisioning')

    rc, out = nlp('scrub', '--receipt', k)
    expect(13, 'scrub without --confirm is refused', rc != 0 and '--confirm proto/webshop/production' in out and 'nothing ran' in out, out)
    rc, out = nlp('scrub', '--receipt', k, '--dry-run')
    expect(13, 'scrub --dry-run lists the deletes', rc == 0 and 'DRY-RUN' in out and 'would-run' in out, out)
    rc, out = nlp('audit', '--receipt', k)
    expect(13, 'and everything still stands', rc != 0 and 'LEFTOVER     10 resource(s)' in out, out)

    rc, out = nlp('scrub', '--receipt', k, *CONFIRM, '--keep', 's3', '--parallel', '4')
    expect(14, 'scrub keeping s3', rc == 0 and 'keep      s3' in out and 'SCRUBBED' in out, out)
    rc, out = nlp('audit', '--receipt', k)
    still = [l for l in out.splitlines() if 'STILL' in l]
    expect(14, 'only the kept serving stands', rc != 0 and len(still) == 1 and 'bucket' in still[0], out)
    rc, out = nlp('scrub', '--receipt', k, *CONFIRM, '--keep', 's9')
    expect(14, 'keeping a serving the receipt does not have is refused', rc != 0 and 'keep-unknown: s9' in out, out)

    rc, out = nlp('scrub', '--receipt', k, *CONFIRM)
    expect(15, 'scrub again removes what was kept', rc == 0 and 'SCRUBBED' in out, out)
    rc, out = nlp('audit', '--receipt', k)
    expect(15, 'audit after scrub', rc == 0 and 'CLEAN' in out, out)
    print("GATE MET  the worked example provisions, scrubs, and audits clean")
finally:
    svc.terminate()
