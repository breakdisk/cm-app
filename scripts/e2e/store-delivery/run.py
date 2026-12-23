#!/usr/bin/env python3
"""End-to-end proof of neighborhood store delivery over real HTTP and Kafka.

See README.md. Standard library only. Everything it creates is named los-e2e-*
(containers) or e2e_* (databases), and is removed on exit.
"""
import datetime as dt
import json
import os
import re
import socket
import struct
import subprocess
import sys
import tempfile
import time
import traceback
import urllib.error
import urllib.request
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
BIN = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "debug"
PG = os.environ.get("E2E_PG_CONTAINER", "los-sdd-postgis")
PG_PORT = int(os.environ.get("E2E_PG_PORT", "55432"))
KAFKA, REDIS = "los-e2e-kafka", "los-e2e-redis"
KAFKA_PORT, REDIS_PORT = 19092, 16399
BROKERS = f"127.0.0.1:{KAFKA_PORT}"

# Local, throwaway values.
JWT_SECRET = "e2e-not-a-secret-jwt-0000000000000000000000"
INTERNAL_SECRET = "e2e-not-a-secret-internal-000000000000000000"
PASSWORD = "e2e-not-a-password"

PORTS = {"identity": 19001, "carrier": 19002, "dispatch": 19003, "hub_ops": 19004,
         "driver_ops": 19005, "payments": 19006, "order_intake": 19007}
# dispatch reads the driver_ops schema, so the two share a database.
DATABASES = {"identity": "e2e_identity", "carrier": "e2e_carrier", "dispatch": "e2e_driver_ops",
             "hub_ops": "e2e_hub_ops", "driver_ops": "e2e_driver_ops",
             "payments": "e2e_payments", "order_intake": "e2e_order_intake"}

LOGS = Path(tempfile.mkdtemp(prefix="los-e2e-logs-"))
processes = {}
results = []          # (scenario, check, passed)


# ── plumbing ────────────────────────────────────────────────────────────────

def sh(*args, check=True, input=None):
    p = subprocess.run(args, capture_output=True, text=True, input=input)
    if check and p.returncode:
        raise RuntimeError(f"{' '.join(args[:4])}...: {p.stderr[-800:]}")
    return p.stdout


def psql(db, sql):
    return sh("docker", "exec", PG, "psql", "-U", "postgres", "-d", db, "-v", "ON_ERROR_STOP=1", "-Atc", sql).strip()


def until(what, fn, timeout=45, every=0.5):
    """Poll fn until it returns something truthy."""
    deadline, last = time.time() + timeout, None
    while time.time() < deadline:
        try:
            last = fn()
            if last:
                return last
        except Exception as e:                                   # not up yet
            last = repr(e)
        time.sleep(every)
    raise AssertionError(f"timed out after {timeout}s waiting for {what}; last: {str(last)[:300]}")


class Reply:
    def __init__(self, status, body):
        self.status, self.body = status, body

    @property
    def data(self):
        if isinstance(self.body, dict) and "data" in self.body:
            return self.body["data"]
        return self.body

    @property
    def code(self):
        b = self.body if isinstance(self.body, dict) else {}
        e = b.get("error", b)
        return e.get("code") if isinstance(e, dict) else e

    def __repr__(self):
        return f"{self.status} {json.dumps(self.body)[:300]}"


def http(service, method, path, body=None, token=None, internal=False):
    req = urllib.request.Request(f"http://127.0.0.1:{PORTS[service]}{path}", method=method,
                                 data=None if body is None else json.dumps(body).encode())
    req.add_header("content-type", "application/json")
    if token:
        req.add_header("authorization", f"Bearer {token}")
    if internal:
        req.add_header("x-internal-secret", INTERNAL_SECRET)
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            status, raw = r.status, r.read()
    except urllib.error.HTTPError as e:
        status, raw = e.code, e.read()
    try:
        parsed = json.loads(raw) if raw else None
    except ValueError:
        parsed = raw.decode(errors="replace")
    return Reply(status, parsed)


def ok(service, method, path, body=None, token=None, internal=False):
    r = http(service, method, path, body, token, internal)
    if r.status >= 300:
        raise AssertionError(f"{service} {method} {path} -> {r}")
    return r.data


def now(offset_s=0):
    return (dt.datetime.now(dt.timezone.utc) + dt.timedelta(seconds=offset_s)).isoformat().replace("+00:00", "Z")


def ref():
    return uuid.uuid4().hex


def tail(service, lines=12):
    log = LOGS / f"{service}.log"
    if not log.exists():
        return ""
    text = re.sub(r"\x1b\[[0-9;]*m", "", log.read_text(errors="replace"))
    bad = [l for l in text.splitlines() if " WARN " in l or " ERROR " in l or "panicked" in l]
    return "\n".join(f"      [{service}] {l[:260]}" for l in (bad or text.splitlines())[-lines:])


class Scenario:
    def __init__(self, name, services):
        self.name, self.services = name, services

    def check(self, what, passed, detail=""):
        results.append((self.name, what, bool(passed)))
        print(f"{'PASS' if passed else 'FAIL'}  [{self.name}] {what}" + ("" if passed else f"  -- {str(detail)[:400]}"), flush=True)
        if not passed:
            for s in self.services:
                print(tail(s, 6), flush=True)
        return passed

    def wait(self, what, fn, timeout=45):
        try:
            value = until(what, fn, timeout)
        except AssertionError as e:
            self.check(what, False, e)
            raise Abort()
        self.check(what, True)
        return value

    def need(self, what, passed, detail=""):
        if not self.check(what, passed, detail):
            raise Abort()


class Abort(Exception):
    pass


def run(name, services, fn):
    s = Scenario(name, services)
    started = time.time()
    try:
        fn(s)
    except Abort:
        pass
    except Exception as e:
        s.check("scenario ran to the end", False, f"{e}\n{traceback.format_exc(limit=3)}")
    print(f"      [{name}] {time.time() - started:.0f}s", flush=True)


# ── infrastructure and services ─────────────────────────────────────────────

def create_topics(names):
    """One CreateTopics v0 request; the console tool takes a JVM start per topic."""
    def text(t):
        return struct.pack(">h", len(t)) + t.encode()

    body = struct.pack(">hhi", 19, 0, 1) + text("e2e") + struct.pack(">i", len(names))
    for name in names:
        body += text(name) + struct.pack(">ihii", 1, 1, 0, 0)     # 1 partition, 1 replica
    with socket.create_connection(("127.0.0.1", KAFKA_PORT), timeout=30) as c:
        body += struct.pack(">i", 30000)                          # broker timeout
        c.sendall(struct.pack(">i", len(body)) + body)
        reply = c.makefile("rb")
        size = struct.unpack(">i", reply.read(4))[0]
        data = reply.read(size)
    count, at, errors = struct.unpack_from(">i", data, 4)[0], 8, {}
    for _ in range(count):
        length = struct.unpack_from(">h", data, at)[0]
        name = data[at + 2:at + 2 + length].decode()
        code = struct.unpack_from(">h", data, at + 2 + length)[0]
        at += 4 + length
        if code not in (0, 36):                                   # 36: already exists
            errors[name] = code
    if errors or count != len(names):
        raise RuntimeError(f"topics refused: {errors}")
    return True


def infrastructure():
    sh("docker", "rm", "-f", KAFKA, REDIS, check=False)
    sh("docker", "run", "-d", "--name", REDIS, "-p", f"127.0.0.1:{REDIS_PORT}:6379", "redis:7-alpine")
    env = {
        "KAFKA_NODE_ID": "1", "KAFKA_PROCESS_ROLES": "broker,controller",
        "KAFKA_CONTROLLER_QUORUM_VOTERS": "1@localhost:9093",
        "KAFKA_LISTENERS": "PLAINTEXT://0.0.0.0:29092,CONTROLLER://0.0.0.0:9093,HOST://0.0.0.0:9092",
        "KAFKA_ADVERTISED_LISTENERS": f"PLAINTEXT://localhost:29092,HOST://{BROKERS}",
        "KAFKA_LISTENER_SECURITY_PROTOCOL_MAP": "PLAINTEXT:PLAINTEXT,CONTROLLER:PLAINTEXT,HOST:PLAINTEXT",
        "KAFKA_CONTROLLER_LISTENER_NAMES": "CONTROLLER", "KAFKA_INTER_BROKER_LISTENER_NAME": "PLAINTEXT",
        "CLUSTER_ID": "bG9zLWUyZS1jbHVzdGVyLQ", "KAFKA_HEAP_OPTS": "-Xms256m -Xmx512m",
        "KAFKA_OFFSETS_TOPIC_REPLICATION_FACTOR": "1", "KAFKA_GROUP_INITIAL_REBALANCE_DELAY_MS": "0",
        "KAFKA_TRANSACTION_STATE_LOG_REPLICATION_FACTOR": "1", "KAFKA_TRANSACTION_STATE_LOG_MIN_ISR": "1",
        # Off, so a subscribed topic missing from the script fails here.
        "KAFKA_AUTO_CREATE_TOPICS_ENABLE": "false",
    }
    flags = [x for k, v in env.items() for x in ("-e", f"{k}={v}")]
    sh("docker", "run", "-d", "--name", KAFKA, "-p", f"127.0.0.1:{KAFKA_PORT}:9092", *flags, "confluentinc/cp-kafka:7.4.0")

    for db in sorted(set(DATABASES.values())):
        psql("postgres", f"DROP DATABASE IF EXISTS {db} WITH (FORCE)")
        psql("postgres", f"CREATE DATABASE {db}")
        psql(db, 'CREATE EXTENSION IF NOT EXISTS "uuid-ossp"; CREATE EXTENSION IF NOT EXISTS pgcrypto; '
                 "CREATE EXTENSION IF NOT EXISTS pg_trgm; CREATE EXTENSION IF NOT EXISTS postgis")

    # The topic list is scripts/create-kafka-topics.sh; created in one exec for speed.
    script = (ROOT / "scripts" / "create-kafka-topics.sh").read_text(encoding="utf-8")
    topics = []
    for kind, name in re.findall(r'^\s*(create_topic|create_dlq_topic)\s+"([^"]+)"', script, re.M):
        topics.append(name + ".dlq" if kind == "create_dlq_topic" else name)
    # Production makes a topic on its first publish; scripts/check-kafka-topics.sh
    # guards the subscribed ones.
    constants = (ROOT / "libs" / "events" / "src" / "topics.rs").read_text(encoding="utf-8")
    topics += re.findall(r'pub const [A-Z_0-9]+: *&str *= "(logisticos\.[a-z0-9._]+)"', constants)
    until("kafka", lambda: create_topics(sorted(set(topics))), 90, 2)
    print(f"      {len(set(topics))} topics created", flush=True)


def environment(service):
    env = {k: os.environ[k] for k in ("SYSTEMROOT", "PATH", "TEMP", "TMP", "SYSTEMDRIVE", "HOME") if k in os.environ}
    url = {s: f"http://127.0.0.1:{p}" for s, p in PORTS.items()}
    env.update({
        "APP__HOST": "127.0.0.1", "APP__PORT": str(PORTS[service]), "APP__ENV": "development",
        "DATABASE__URL": f"postgres://postgres:postgres@127.0.0.1:{PG_PORT}/{DATABASES[service]}",
        "DATABASE__MAX_CONNECTIONS": "5", "REDIS__URL": f"redis://127.0.0.1:{REDIS_PORT}",
        "KAFKA__BROKERS": BROKERS, "KAFKA__GROUP_ID": f"e2e-{service}",
        "AUTH__JWT_SECRET": JWT_SECRET, "AUTH__JWT_EXPIRY_SECONDS": "3600",
        "AUTH__REFRESH_TOKEN_EXPIRY_SECONDS": "86400", "AUTH__ENFORCE_PARTNER_SCOPE": "true",
        "AUTH__ALLOW_DEV_OTP": "true",
        "LOGISTICOS_INTERNAL_SECRET": INTERNAL_SECRET, "INTERNAL_AUTH_MODE": "enforce",
        "SERVICES__IDENTITY_URL": url["identity"], "SERVICES__DRIVER_OPS_URL": url["driver_ops"],
        "SERVICES__DISPATCH_URL": url["dispatch"], "SERVICES__ORDER_INTAKE_URL": url["order_intake"],
        "SERVICES__PAYMENTS_URL": "", "IDENTITY__INTERNAL_URL": url["identity"],
        "ORDER_INTAKE__URL": url["order_intake"],
        "DISPATCH__CLOSE_ASSIGNMENTS": "true", "DISPATCH__RELEASE_UNANSWERED": "false",
        "RUST_LOG": "info", "NO_COLOR": "1",
    })
    return env


def start(*services):
    for s in services:
        log = open(LOGS / f"{s}.log", "ab")
        processes[s] = subprocess.Popen([str(BIN / f"{s}.exe" if os.name == "nt" else BIN / s)],
                                        env=environment(s), cwd=LOGS, stdout=log, stderr=log)

    for s in services:
        deadline = time.time() + 90
        while True:
            if processes[s].poll() is not None:
                raise RuntimeError(f"{s} exited {processes[s].returncode}\n{tail(s, 20)}")
            try:
                if http(s, "GET", "/health").status == 200:
                    break
            except (urllib.error.URLError, OSError):
                pass
            if time.time() > deadline:
                raise RuntimeError(f"{s} did not answer /health\n{tail(s, 20)}")
            time.sleep(0.3)


def stop(service):
    p = processes.pop(service, None)
    if p:
        p.kill()
        p.wait(timeout=30)


def cleanup():
    for s in list(processes):
        stop(s)
    sh("docker", "rm", "-f", "-v", KAFKA, REDIS, check=False)
    for db in sorted(set(DATABASES.values())):
        try:
            psql("postgres", f"DROP DATABASE IF EXISTS {db} WITH (FORCE)")
        except Exception as e:
            print(f"      could not drop {db}: {e}")


# ── actors, all signed in by identity itself ────────────────────────────────

def exchange(email, role):
    """What the landing app does after Firebase sign-in."""
    return ok("identity", "POST", "/v1/internal/auth/exchange-firebase",
              {"firebase_uid": "e2e-" + email, "email": email, "email_verified": True, "role": role},
              internal=True)["access_token"]


def new_tenant(slug):
    owner = f"owner@{slug}.example.test"
    tenant = ok("identity", "POST", "/v1/tenants",
                {"name": slug, "slug": slug, "owner_email": owner, "owner_password": PASSWORD,
                 "owner_first_name": "Owner", "owner_last_name": "Example"})
    ok("identity", "POST", "/v1/tenants/me/finalize",
       {"business_name": slug, "currency": "PHP", "region": "PH"}, exchange(owner, "admin"))
    return {"id": tenant["tenant_id"], "slug": slug, "admin": exchange(owner, "admin")}


def invite(tenant, email, role, phone=None):
    body = {"email": email, "first_name": email.split("@")[0], "last_name": "Example", "roles": [role]}
    if phone:
        body["phone_number"] = phone
    return ok("identity", "POST", "/v1/users", body, tenant["admin"])["user_id"]


def driver(tenant, name, phone):
    uid = invite(tenant, f"{name}@{tenant['slug']}.example.test", "driver", phone)
    ok("driver_ops", "POST", "/v1/drivers",
       {"user_id": uid, "first_name": name, "last_name": "Example", "phone": phone}, tenant["admin"])
    return {"id": uid, "phone": phone, "tenant": tenant}


def sign_in_driver(d):
    d["token"] = ok("identity", "POST", "/v1/auth/otp/verify",
                    {"phone_number": d["phone"], "otp_code": "123456",
                     "tenant_slug": d["tenant"]["slug"], "role": "driver"})["access_token"]
    return d


def add_member(tenant, store_id, user_id, role):
    return http("carrier", "POST", f"/v1/store-partners/{store_id}/members",
                {"user_id": user_id, "role": role}, tenant["admin"])


def activate(tenant, store_id, status="active", reason="e2e"):
    return http("carrier", "POST", f"/v1/store-partners/{store_id}/status",
                {"status": status, "reason": reason}, tenant["admin"])


# A block of Manila; every destination is inside walking distance of the store.
LAT, LNG = 14.5547, 121.0244


def make_store(s, tenant, tag, riders, refusals=False):
    admin = tenant["admin"]
    created = ok("carrier", "POST", "/v1/store-partners",
                 {"idempotency_key": ref(), "name": f"Corner Store {tag}",
                  "contact_email": f"store-{tag}@{tenant['slug']}.example.test",
                  "lat": LAT, "lng": LNG, "daily_capacity": 50, "max_weight_g": 20000}, admin)
    sid = created["carrier_id"]
    if refusals:
        r = activate(tenant, sid)
        s.check("activation refused with no rate and no manager", 400 <= r.status < 500, r)
    ok("carrier", "POST", f"/v1/store-partners/{sid}/rates",
       {"delivery_fee_cents": 1500, "failed_attempt_fee_cents": 500}, admin)
    if refusals:
        r = activate(tenant, sid)
        s.check("activation refused with no store manager", 400 <= r.status < 500, r)

    store = {"id": sid, "tenant": tenant}
    for role in ("store_manager", "store_clerk"):
        email = f"{role}-{tag}@{tenant['slug']}.example.test"
        uid = invite(tenant, email, role)
        r = add_member(tenant, sid, uid, role)
        s.need(f"{tag}: {role} linked", r.status < 300, r)
        store[role] = email
    for rider in riders:
        r = add_member(tenant, sid, rider["id"], "store_rider")
        s.need(f"{tag}: existing driver linked as rider", r.status < 300, r)
    r = activate(tenant, sid)
    s.need(f"{tag}: activated", r.status < 300, r)
    store["manager"] = exchange(store["store_manager"], "partner")
    store["clerk"] = exchange(store["store_clerk"], "partner")
    store["riders"] = [sign_in_driver(r) for r in riders]
    return store


# ── the parcel chain ────────────────────────────────────────────────────────

def book(tenant, name, lat=LAT + 0.001):
    address = {"line1": "12 Example Street", "city": "Makati", "province": "Metro Manila",
               "postal_code": "1200", "country_code": "PH"}
    r = ok("order_intake", "POST", "/v1/shipments",
           {"customer_name": name, "customer_phone": "+639170000001",
            "origin": {**address, "pin_lat": LAT + 0.01, "pin_lng": LNG},
            "destination": {**address, "pin_lat": lat, "pin_lng": LNG},
            "service_type": "standard", "weight_grams": 1000, "auto_dispatch": False}, tenant["admin"])
    sid = r.get("shipment_id") or r.get("id")
    if isinstance(sid, dict):
        sid = sid.get("0") or sid.get("value")
    awb = r.get("tracking_number") or r.get("awb")
    until("shipment in the dispatch queue",
          lambda: psql("e2e_driver_ops", f"SELECT 1 FROM dispatch.dispatch_queue WHERE shipment_id='{sid}'"))
    return {"id": sid, "awb": awb, "tenant": tenant, "lat": lat}


def induct(tenant, hub, p):
    ok("hub_ops", "POST", "/v1/hubs/induct",
       {"hub_id": hub, "shipment_id": p["id"], "tracking_number": p["awb"]}, tenant["admin"])


def status_of(p):
    return ok("order_intake", "GET", f"/v1/shipments/{p['id']}", token=p["tenant"]["admin"]).get("status")


def status_is(s, p, *wanted):
    s.wait(f"shipment status is {'/'.join(wanted)}", lambda: status_of(p) in wanted and status_of(p))


def jobs(store, p=None):
    rows = ok("dispatch", "GET", "/v1/partner-delivery/jobs?per_page=100", token=store["manager"])
    return [j for j in rows if p is None or j["shipment_id"] == p["id"]]


def job_is(s, store, p, status):
    return s.wait(f"job is {status}",
                  lambda: next((j for j in jobs(store, p) if j["status"] == status), None))


def assign(store, hub, p, client_ref=None, token=None):
    return http("hub_ops", "POST", "/v1/store-parcels",
                {"hub_id": hub, "carrier_id": store["id"], "awb": p["awb"],
                 "client_ref": client_ref or ref(), "device_timestamp": now()},
                token or store["tenant"]["admin"])


def scan(action, p, token, client_ref=None, **extra):
    return http("hub_ops", "POST", f"/v1/store-parcels/{action}",
                {"awb": p["awb"], "client_ref": client_ref or ref(), "device_timestamp": now(), **extra}, token)


def scan_ok(s, what, action, p, token, **extra):
    r = scan(action, p, token, **extra)
    s.need(what, r.status < 300, r)
    return r


def to_store(s, store, hub, p):
    """Hub inbound, assign, scan out, clerk scans in."""
    induct(store["tenant"], hub, p)
    r = assign(store, hub, p)
    s.need("hub assigns the parcel to the store", r.status == 201, r)
    job_is(s, store, p, "reserved")
    scan_ok(s, "hub scans it out", "dispatch", p, store["tenant"]["admin"])
    receive(s, store, p)


def receive(s, store, p):
    s.wait("clerk scans it in", lambda: scan("receive", p, store["clerk"]).status < 300)
    job_is(s, store, p, "at_store")


def batch(store, rider, job_ids):
    return http("dispatch", "POST", "/v1/partner-delivery/batches",
                {"rider_user_id": rider["id"], "job_ids": job_ids}, store["manager"])


def task_of(rider, p):
    r = ok("driver_ops", "GET", "/v1/tasks", token=rider["token"])
    return next((t for t in r if t.get("shipment_id") == p["id"]
                 and t.get("status", "").lower() in ("pending", "inprogress", "in_progress")), None)


def send_out(s, store, rider, p, after_batch=None):
    job = job_is(s, store, p, "at_store")
    r = s.wait("manager batches it to the rider",
               lambda: (lambda r: r if r.status == 201 else None)(batch(store, rider, [job["job_id"]])))
    if after_batch:
        after_batch()
    job_is(s, store, p, "assigned")
    s.wait("clerk hands it to the rider",
           lambda: scan("release", p, store["clerk"], rider_user_id=rider["id"]).status < 300)
    job_is(s, store, p, "out_for_delivery")
    status_is(s, p, "out_for_delivery")
    task = s.wait("rider has the task", lambda: task_of(rider, p))
    tid = task.get("task_id") or task.get("id")
    r = http("driver_ops", "PUT", f"/v1/tasks/{tid}/start", token=rider["token"])
    s.need("rider starts the task", r.status < 300, r)
    return tid


def deliver(s, rider, tid):
    r = http("driver_ops", "PUT", f"/v1/tasks/{tid}/complete", {"pod_id": str(uuid.uuid4())}, rider["token"])
    s.need("rider delivers", r.status < 300, r)


def fail_attempt(s, rider, tid, p):
    r = http("driver_ops", "PUT", f"/v1/tasks/{tid}/fail",
             {"reason": "nobody home", "lat": p["lat"], "lng": LNG, "device_timestamp": now()}, rider["token"])
    s.need("rider records a failed attempt with position and time", r.status < 300, r)


def ledger(store, p=None):
    d = ok("payments", "GET", "/v1/partner-ledger/me?per_page=100", token=store["manager"])
    rows = d if isinstance(d, list) else d.get("entries") or d.get("data") or []
    return [e for e in rows if p is None or p["id"] in json.dumps(e)]


def fees(store, p):
    return sorted((e.get("entry_type") or e.get("kind"), e["amount_cents"]) for e in ledger(store, p))


def fees_are(s, store, p, expected, settle=3):
    s.wait(f"ledger shows {expected}", lambda: fees(store, p) == expected or None)
    time.sleep(settle)                       # a second, late copy would land here
    s.check("and nothing more", fees(store, p) == expected, fees(store, p))


# ── scenarios ───────────────────────────────────────────────────────────────

world = {}


def setup(s):
    t = new_tenant("e2estore")
    world["t"] = t
    world["hub"], world["hub2"] = (
        ok("hub_ops", "POST", "/v1/hubs", {"name": n, "address": "1 Depot Road", "lat": LAT, "lng": LNG,
                                           "capacity": 500, "serving_zones": []}, t["admin"])
        for n in ("Main hub", "Second hub"))
    world["hub"], world["hub2"] = (h["id"] if isinstance(h["id"], str) else h["id"]["0"]
                                   for h in (world["hub"], world["hub2"]))
    riders = {n: driver(t, n, f"+63917100000{i}") for i, n in enumerate(("rider-a", "rider-b", "rider-c"), 1)}
    world["platform"] = driver(t, "platform", "+639171000009")
    world["a"] = make_store(s, t, "a", [riders["rider-a"]], refusals=True)
    world["b"] = make_store(s, t, "b", [riders["rider-b"]])
    world["c"] = make_store(s, t, "c", [riders["rider-c"]])
    ids = ",".join(f"'{world[k]['id']}'" for k in "abc")
    for db, table in (("e2e_driver_ops", "dispatch.store_projection"), ("e2e_hub_ops", "hub_ops.store_projection"),
                      ("e2e_driver_ops", "driver_ops.partner_stores")):
        s.wait(f"{table} has the three stores",
               lambda: psql(db, f"SELECT count(*) FROM {table} WHERE carrier_id IN ({ids})") == "3")
    other = new_tenant("e2eother")
    other["approver"] = None
    world["other"] = other
    approver = f"finance@{t['slug']}.example.test"
    invite(t, approver, "admin")
    world["approver"] = exchange(approver, "admin")


def good_path(s):
    t, store = world["t"], world["a"]
    rider = store["riders"][0]
    p = world["p1"] = book(t, "Good Path")
    status_is(s, p, "pending", "confirmed", "created", "booked")
    induct(t, world["hub"], p)
    s.check("status after hub inbound", status_of(p) in ("at_hub", "confirmed", "pending", "picked_up", "in_transit"), status_of(p))
    r = assign(store, world["hub"], p)
    s.need("hub assigns the parcel to the store", r.status == 201, r)
    job_is(s, store, p, "reserved")
    scan_ok(s, "hub scans it out", "dispatch", p, t["admin"])
    time.sleep(1)
    print(f"      status after hub scan-out: {status_of(p)}")
    receive(s, store, p)
    print(f"      status at the store: {status_of(p)}")

    def restart_dispatch():
        stop("dispatch")
        start("dispatch")
        s.check("dispatch restarted mid-delivery", True)

    tid = send_out(s, store, rider, p, after_batch=restart_dispatch)

    stop("payments")
    deliver(s, rider, tid)                        # while payments is down
    start("payments")
    s.check("payments restarted mid-delivery", True)
    job_is(s, store, p, "delivered")
    status_is(s, p, "delivered")
    fees_are(s, store, p, [("delivery_fee", 1500)])

    # Replay the whole job topic for the ledger consumer, and for dispatch's parcel consumer.
    for service, group, topic in (("payments", "e2e-payments-partner-ledger", "logisticos.partner.job.changed"),
                                  ("dispatch", "e2e-dispatch-partner-parcel", "logisticos.hub.store_parcel.changed")):
        def offsets(*args):
            return sh("docker", "exec", KAFKA, "kafka-consumer-groups", "--bootstrap-server", "localhost:29092",
                      "--group", group, *args, check=False)

        stop(service)
        s.wait(f"{group} rewound to the start of {topic}",
               lambda: re.search(rf"{re.escape(topic)}\s+0\s+0\b",
                                 offsets("--topic", topic, "--reset-offsets", "--to-earliest", "--execute")), 90)
        start(service)

        def caught_up():
            rows = [l.split() for l in offsets("--describe").splitlines() if topic in l]
            return rows and all(r[5] == "0" for r in rows)

        s.wait(f"{service} read the replayed topic again", caught_up, 90)
    time.sleep(2)
    s.check("after the replays still one job", len(jobs(store, p)) == 1 and jobs(store, p)[0]["status"] == "delivered", jobs(store, p))
    s.check("after the replays still one fee", fees(store, p) == [("delivery_fee", 1500)], fees(store, p))


def failed_then_delivered(s):
    t, store = world["t"], world["b"]
    rider = store["riders"][0]
    p = book(t, "Second Try")
    to_store(s, store, world["hub"], p)
    tid = send_out(s, store, rider, p)
    fail_attempt(s, rider, tid, p)
    job_is(s, store, p, "failed")
    status_is(s, p, "delivery_attempted")
    fees_are(s, store, p, [("failed_attempt_fee", 500)], settle=1)
    receive(s, store, p)                                      # back to the shelf
    tid = send_out(s, store, rider, p)
    deliver(s, rider, tid)
    job_is(s, store, p, "delivered")
    status_is(s, p, "delivered")
    fees_are(s, store, p, [("delivery_fee", 1500), ("failed_attempt_fee", 500)])


def returned(s):
    t, store = world["t"], world["c"]
    rider = store["riders"][0]
    p = book(t, "Never Home")
    to_store(s, store, world["hub"], p)
    tid = send_out(s, store, rider, p)
    fail_attempt(s, rider, tid, p)
    job_is(s, store, p, "failed")
    receive(s, store, p)
    tid = send_out(s, store, rider, p)
    fail_attempt(s, rider, tid, p)
    job_is(s, store, p, "return_pending")
    status_is(s, p, "failed")
    s.wait("hub scans the returned parcel in",
           lambda: scan("return", p, t["admin"]).status < 300)
    job_is(s, store, p, "returned")
    status_is(s, p, "returned")
    fees_are(s, store, p, [("failed_attempt_fee", 500), ("failed_attempt_fee", 500)])


def money(s):
    t, store = world["t"], world["a"]
    approver = world["approver"]
    unsettled = s.wait("finance sees the store in unsettled", lambda: next(
        (u for u in ok("payments", "GET", "/v1/partner-ledger/unsettled", token=t["admin"])
         if u["carrier_id"] == store["id"]), None))
    s.check("unsettled total is the one delivery fee", unsettled["total_cents"] == 1500, unsettled)
    period = {"carrier_id": store["id"], "currency": "PHP", "period_start": now(-86400), "period_end": now()}
    r = http("payments", "POST", "/v1/partner-settlements", period, t["admin"])
    s.need("finance drafts a settlement", r.status == 201, r)
    sid = r.data["id"]
    r = http("payments", "POST", f"/v1/partner-settlements/{sid}/approve", token=t["admin"])
    s.check("the person who drafted it cannot approve it",
            r.status == 409 and r.code == "second_person_required", r)
    r = http("payments", "POST", f"/v1/partner-settlements/{sid}/approve", token=approver)
    s.need("another person approves", r.status < 300, r)
    r = http("payments", "POST", f"/v1/partner-settlements/{sid}/pay", {"bank_reference": "E2E-BANK-0001"}, approver)
    s.need("paid with a bank reference", r.status < 300, r)
    mine = ok("payments", "GET", "/v1/partner-settlements/me", token=store["manager"])
    rows = mine if isinstance(mine, list) else mine.get("settlements") or mine.get("data") or []
    s.check("manager sees the paid settlement",
            any(x["id"] == sid and x["status"] == "paid" for x in rows), mine)
    before = ledger(store)
    r = http("payments", "POST", "/v1/partner-settlements", period, t["admin"])
    s.check("second draft for the same period adds nothing",
            (r.status >= 400 or r.data["id"] == sid) and len(ledger(store)) == len(before), r)
    for who, token in (("store manager", store["manager"]), ("store clerk", store["clerk"])):
        r = http("payments", "POST", "/v1/partner-settlements", period, token)
        s.check(f"{who} cannot draft a settlement", r.status in (401, 403), r)


def refusals(s):
    t, a, b, other = world["t"], world["a"], world["b"], world["other"]
    admin = t["admin"]
    p = book(t, "Refusals")
    induct(t, world["hub"], p)
    r = assign(a, world["hub"], p, token=other["admin"])
    s.check("another tenant cannot assign it", r.status in (403, 404), r)
    r = http("carrier", "GET", f"/v1/store-partners/{a['id']}", token=other["admin"])
    s.check("another tenant cannot read the store", r.status == 404, r)

    first = ref()
    r = assign(a, world["hub"], p, client_ref=first)
    s.need("hub assigns the parcel to the store", r.status == 201, r)
    again = assign(a, world["hub"], p, client_ref=first)
    s.check("same assign scan twice answers the same", again.status < 300 and again.data.get("id") == r.data.get("id"), again)
    job_is(s, a, p, "reserved")
    scan_ok(s, "hub scans it out", "dispatch", p, admin)

    r = scan("receive", p, b["clerk"])
    s.check("another store's clerk cannot scan it in", r.status in (403, 404), r)
    once = ref()
    r1 = scan("receive", p, a["clerk"], client_ref=once)
    r2 = scan("receive", p, a["clerk"], client_ref=once)
    s.check("same receive scan twice: both accepted, same parcel",
            r1.status < 300 and r2.status < 300 and r1.data.get("id") == r2.data.get("id"), (r1, r2))
    n = psql("e2e_hub_ops", f"SELECT count(*) FROM hub_ops.store_custody_events WHERE client_ref='{once}'")
    s.check("and has one effect (one custody event)", n == "1", n)
    r = scan("return", p, admin, client_ref=once)
    s.check("a client_ref reused for another action is refused", 400 <= r.status < 500, r)

    job = job_is(s, a, p, "at_store")
    s.check("another store does not see the job", not jobs(b, p), jobs(b, p))
    r = batch(a, b["riders"][0], [job["job_id"]])
    s.check("a rider of another store cannot be batched", r.status >= 400 and r.code == "rider_not_in_store", r)
    r = batch(b, b["riders"][0], [job["job_id"]])
    s.check("another store's manager cannot batch the job", r.status in (403, 404, 409), r)

    r = activate(t, a["id"], "suspended")
    s.need("store suspended", r.status < 300, r)
    s.wait("suspended store cannot batch",
           lambda: (lambda r: r.code == "store_not_active")(batch(a, a["riders"][0], [job["job_id"]])))
    q = book(t, "Suspended")
    induct(t, world["hub"], q)
    r = assign(a, world["hub"], q)
    s.check("suspended store cannot be given a parcel", r.status >= 400 and r.code == "store_not_active", r)
    r = activate(t, a["id"])
    s.need("store reactivated", r.status < 300, r)
    s.wait("parcel accepted after reactivation", lambda: assign(a, world["hub"], q).status == 201)
    scan_ok(s, "and scanned out", "dispatch", q, admin)

    r = http("order_intake", "POST", f"/v1/shipments/{p['id']}/cancel", {"reason": "customer asked"}, admin)
    # The cancelled job itself is covered by dispatch's own tests: no route cancels it here.
    s.check("a shipment past the hub cannot be cancelled", r.status == 422 and r.code == "BUSINESS_RULE_VIOLATION", r)
    job_is(s, a, p, "at_store")


def stop_and_return(p, token, reason="customer_request", **extra):
    return http("order_intake", "POST", f"/v1/shipments/{p['id']}/stop-and-return",
                {"reason_code": reason, **extra}, token)


def cancellations():
    """Messages ever written to shipment.cancelled: payments refunds on each one."""
    out = sh("docker", "exec", KAFKA, "kafka-run-class", "kafka.tools.GetOffsetShell",
             "--broker-list", "localhost:29092", "--topic", "logisticos.order.shipment.cancelled")
    return sum(int(line.rsplit(":", 1)[1]) for line in out.split())


def stopped(s):
    t, store = world["t"], world["c"]
    admin, hub, rider = t["admin"], world["hub"], store["riders"][0]
    before = cancellations()

    p = book(t, "Not Yet There")
    r = stop_and_return(p, admin)
    s.check("a parcel that never reached a hub is not stopped", r.status == 409 and r.code == "not_at_hub", r)

    p = book(t, "Stopped At Hub")
    induct(t, hub, p)
    status_is(s, p, "at_hub")
    r = assign(store, hub, p)
    s.need("hub assigns the parcel to the store", r.status == 201, r)
    r = stop_and_return(p, store["manager"])
    s.check("a store cannot stop a parcel", r.status == 403, r)
    r = stop_and_return(p, world["other"]["admin"])
    s.check("another tenant cannot stop it", r.status == 404, r)
    r = stop_and_return(p, admin, "other")
    s.check("reason 'other' needs a note", r.status == 422, r)
    r = stop_and_return(p, admin, "other", note="private words")
    s.need("staff stop it at the hub", r.status == 200 and r.data["held_by"] == "hub", r)
    status_is(s, p, "returned")
    job_is(s, store, p, "cancelled")
    s.wait("the hub cannot scan it out any more", lambda: scan("dispatch", p, admin).status == 409)
    s.check("nor give it to a store again", assign(store, hub, p).status == 409)
    events = ok("order_intake", "GET", f"/v1/shipments/{p['id']}/events", token=admin)
    s.check("the note is not on the timeline", "private words" not in json.dumps(events), events)

    p = book(t, "Stopped At Store")
    to_store(s, store, hub, p)
    job = job_is(s, store, p, "at_store")
    r = stop_and_return(p, admin, "wrong_address")
    s.need("staff stop it at the store", r.status == 200 and r.data["held_by"] == "store", r)
    again = stop_and_return(p, admin, "wrong_address")
    s.check("asking again gives the same answer", again.status == 200 and again.data["held_by"] == "store", again)
    job_is(s, store, p, "return_pending")
    s.check("no rider can be given it", batch(store, rider, [job["job_id"]]).status == 409)
    s.wait("hub scans it back in", lambda: scan("return", p, admin).status < 300)
    job_is(s, store, p, "returned")
    status_is(s, p, "returned")
    fees_are(s, store, p, [])

    p = book(t, "Already Out")
    to_store(s, store, hub, p)
    tid = send_out(s, store, rider, p)
    r = stop_and_return(p, admin)
    s.check("a parcel with a rider is not stopped", r.status == 409 and r.code == "with_rider", r)
    deliver(s, rider, tid)
    status_is(s, p, "delivered")
    fees_are(s, store, p, [("delivery_fee", 1500)])
    s.check("no stop was published as a cancellation", cancellations() == before, before)


def route_at_hub(s, p, zone):
    """Container from one hub to the other, broken down with the zone's routing rule."""
    t = world["t"]
    admin, hub, hub2 = t["admin"], world["hub"], world["hub2"]
    induct(t, hub2, p)
    cid = ok("hub_ops", "POST", "/v1/containers",
             {"transport_mode": "road", "origin_hub_id": hub, "destination_hub_id": hub2}, admin)
    cid = cid.get("id") or cid.get("container_id")
    ok("hub_ops", "POST", f"/v1/containers/{cid}/load-loose-piece",
       {"piece_awb": f"{p['awb']}-001", "master_awb": p["awb"]}, admin)
    ok("hub_ops", "POST", f"/v1/containers/{cid}/finalise", token=admin)
    ok("hub_ops", "PUT", f"/v1/containers/{cid}/depart", {}, admin)
    ok("hub_ops", "POST", f"/v1/containers/{cid}/release-domestic", token=admin)
    ok("hub_ops", "POST", f"/v1/containers/{cid}/deconsolidate",
       {"destination_zone": zone, "master_awbs": [p["awb"]]}, admin)


def queue_row(p, columns):
    return psql("e2e_driver_ops", f"SELECT {columns} FROM dispatch.dispatch_queue WHERE shipment_id='{p['id']}'")


def at_risk(s):
    t, store = world["t"], world["a"]
    admin, hub2 = t["admin"], world["hub2"]
    carrier = str(uuid.uuid4())
    for zone, kind, window in (("AUTO", "auto", 1), ("CARRIER", "carrier", 0)):
        ok("hub_ops", "POST", "/v1/hub-transfer/routing-config",
           {"hub_id": hub2, "destination_zone": zone, "routing_type": kind, "carrier_id": carrier,
            "auto_fallback_window_mins": window}, admin)

    held = book(t, "Held By Store")
    to_store(s, store, world["hub"], held)
    route_at_hub(s, held, "AUTO")

    auto = book(t, "Asked Auto")
    route_at_hub(s, auto, "AUTO")
    s.wait("auto routing asked a carrier (no driver online)",
           lambda: queue_row(auto, "carrier_asked_at IS NOT NULL") == "t")
    direct = book(t, "Asked Direct")
    route_at_hub(s, direct, "CARRIER")
    for name, p in (("auto-routed", auto), ("carrier-routed", direct)):
        r = assign(store, hub2, p)
        s.check(f"a store cannot take the {name} parcel a carrier was asked for", r.status == 409, r)
    s.check("a store-held parcel is never sent to a carrier",
            queue_row(held, "carrier_asked_at IS NULL") == "t"
            and psql("e2e_driver_ops", "SELECT count(*) FROM dispatch.handled_hub_dispatches "
                                       f"WHERE shipment_id='{held['id']}' AND answer='carrier'") == "0",
            queue_row(held, "status, carrier_asked_at"))

    others = psql("e2e_driver_ops",
                  "SELECT tracking_number FROM dispatch.dispatch_queue WHERE status='pending' "
                  f"AND shipment_id NOT IN ('{auto['id']}','{direct['id']}')")
    if others:
        print(f"      other pending parcels when the driver comes online: {others.split()}")
    platform = sign_in_driver(world["platform"])
    ok("driver_ops", "POST", "/v1/drivers/go-online", token=platform["token"])
    ok("driver_ops", "POST", "/v1/location",
       {"lat": LAT, "lng": LNG, "recorded_at": now()}, platform["token"])
    online = time.time()

    def mine():
        return {x["shipment_id"] for x in ok("driver_ops", "GET", "/v1/tasks", token=platform["token"])}

    print("      waiting for one 90-second sweep", flush=True)
    time.sleep(100 - (time.time() - online))
    got = mine()
    s.check("sweep and driver-online leave the store's parcel alone", held["id"] not in got and queue_row(held, "status") == "partner_fulfilment", queue_row(held, "status"))
    s.check("driver coming online does not get the auto-routed parcel a carrier was asked for", auto["id"] not in got, queue_row(auto, "status"))
    s.check("driver coming online does not get the carrier-routed parcel", direct["id"] not in got, queue_row(direct, "status, carrier_asked_at"))

    if not got:
        control = book(t, "Control")
        s.wait("the sweep does give the platform driver an ordinary parcel",
               lambda: control["id"] in mine(), 130)
        r = http("dispatch", "POST", f"/v1/queue/{control['id']}/cancel-dispatch", {"reason": "e2e"}, admin)
        s.check("control assignment cancelled", r.status < 300, r)
        s.check("store's parcel still not given to him", held["id"] not in mine(), mine())
        # Known gap, older than store delivery: cancel-dispatch requeues the parcel and
        # leaves the driver's assignment open, so he stays busy. Closed by hand here.
        psql("e2e_driver_ops", "UPDATE dispatch.driver_assignments SET status = 'cancelled' "
                               f"WHERE shipment_id = '{control['id']}' AND status IN ('pending', 'accepted')")
        r = http("dispatch", "POST", f"/v1/queue/{auto['id']}/dispatch", {"preferred_driver_id": platform["id"]}, admin)
        s.check("a dispatcher choosing a driver by hand still works", r.status < 300, r)
    r = http("dispatch", "POST", f"/v1/queue/{held['id']}/dispatch", {"preferred_driver_id": platform["id"]}, admin)
    s.check("a dispatcher cannot hand a store's parcel to a driver", r.status >= 400, r)


def main():
    began = time.time()
    missing = [s for s in PORTS if not (BIN / (s + (".exe" if os.name == "nt" else ""))).exists()]
    if missing:
        sys.exit(f"no binaries for {missing} in {BIN}; see README.md")
    try:
        infrastructure()
        # dispatch reads driver_ops tables, so driver-ops migrates first.
        start("identity", "driver_ops")
        start("carrier", "hub_ops", "payments", "order_intake", "dispatch")
        print(f"      up in {time.time() - began:.0f}s; logs in {LOGS}", flush=True)

        run("1 setup", ["carrier", "identity", "driver_ops"], setup)
        if "c" not in world or "approver" not in world:
            raise RuntimeError("setup failed; nothing else can run")
        # Restarts services, so it runs alone.
        run("2+8 good path, restarts, replay", ["dispatch", "hub_ops", "payments", "order_intake", "driver_ops"], good_path)
        with ThreadPoolExecutor(2) as pool:
            list(pool.map(lambda a: run(*a), [
                ("3 failed then delivered", ["dispatch", "hub_ops", "payments", "order_intake"], failed_then_delivered),
                ("4 returned", ["dispatch", "hub_ops", "payments", "order_intake"], returned)]))
        run("5 money", ["payments"], money)
        run("6 refusals", ["dispatch", "hub_ops", "order_intake", "carrier"], refusals)
        run("6b stop and return", ["dispatch", "hub_ops", "order_intake"], stopped)
        # Puts a platform driver online, so it runs last.
        run("7 sweep and carrier", ["dispatch", "hub_ops", "driver_ops"], at_risk)
    except Exception as e:
        results.append(("harness", "ran", False))
        print(f"FAIL  [harness] {e}\n{traceback.format_exc(limit=5)}")
    finally:
        if not os.environ.get("E2E_KEEP"):
            cleanup()
    failed = [r for r in results if not r[2]]
    print(f"\n{len(results) - len(failed)} passed, {len(failed)} failed, {time.time() - began:.0f}s; logs in {LOGS}")
    for scenario, what, _ in failed:
        print(f"  FAIL [{scenario}] {what}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
