#!/usr/bin/env python3
"""Same client, same calls, two servers: Odoo 16 and rustodoo, through Odoo's external JSON-RPC API.

Usage: BENCH_PASSWORD=... bench.py NAME URL DB [N]   (login admin; password defaults to admin, as on a local dev database)
Creates N res.partner records, measures, then deletes them. Standard library only.
"""
import json
import os
import statistics
import sys
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor

name, url, db = sys.argv[1:4]
N = int(sys.argv[4]) if len(sys.argv) > 4 else 2000
PW = os.environ.get("BENCH_PASSWORD", "admin")


def rpc(service, method, *args):
    body = json.dumps({"jsonrpc": "2.0", "method": "call", "id": 1,
                       "params": {"service": service, "method": method, "args": args}}).encode()
    req = urllib.request.Request(url + "/jsonrpc", body, {"Content-Type": "application/json"})
    with urllib.request.urlopen(req) as r:
        res = json.load(r)
    if "error" in res:
        raise RuntimeError(res["error"]["data"]["message"])
    return res["result"]


uid = rpc("common", "login", db, "admin", PW)


def call(model, method, *args, **kw):
    return rpc("object", "execute_kw", db, uid, PW, model, method, list(args), kw)


def timed(fn, runs):
    out = []
    for _ in range(runs):
        t = time.perf_counter()
        fn()
        out.append((time.perf_counter() - t) * 1000)
    return round(statistics.median(out), 2)


res = {"server": name, "records": N}
tag = "rustodoo-bench"
vals = [{"name": f"{tag} {i}", "email": f"c{i}@example.com", "street": f"{i} Main Street", "zip": "1000",
         "city": ["Antananarivo", "Luxembourg", "Paris"][i % 3], "is_company": i % 10 == 0, "type": "contact"}
        for i in range(N)]
t = time.perf_counter()
ids = []
for k in range(0, N, 200):
    ids += call("res.partner", "create", vals[k:k + 200])
res["create_total_ms"] = round((time.perf_counter() - t) * 1000, 1)
companies = ids[::10]
call("res.partner", "write", ids[1:10], {"parent_id": companies[0]})

dom = [["name", "ilike", tag], ["is_company", "=", False], ["city", "in", ["Paris", "Luxembourg"]]]
fields = ["name", "email", "city", "parent_id", "contact_address"]
check = call("res.partner", "search_read", dom, fields, limit=5, order="id")
res["sample"] = check[1]
res["search_read_500_ms"] = timed(lambda: call("res.partner", "search_read", dom, fields, limit=500), 30)
res["search_count_ms"] = timed(lambda: call("res.partner", "search_count", [["name", "ilike", tag]]), 30)
res["read_200_ms"] = timed(lambda: call("res.partner", "read", ids[:200], fields), 30)
res["write_1_ms"] = timed(lambda: call("res.partner", "write", [ids[5]], {"city": "Toamasina"}), 50)

def burst(_):
    call("res.partner", "search_read", dom, fields, limit=100)

t = time.perf_counter()
with ThreadPoolExecutor(8) as ex:
    list(ex.map(burst, range(200)))
res["parallel_8x_req_per_s"] = round(200 / (time.perf_counter() - t), 1)

call("res.partner", "unlink", ids)
res["left_after_unlink"] = call("res.partner", "search_count", [["name", "ilike", tag]])
print(json.dumps(res, ensure_ascii=False))
