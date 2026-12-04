# rustodoo

**What if the core of Odoo were written in Rust?** An experiment: the ORM, the module system, domains and the external JSON-RPC API of **Odoo 16**, rewritten in about 1,000 lines of Rust, wire-compatible with Odoo clients.

> Not affiliated with Odoo S.A. Odoo is a trademark of Odoo S.A. This is a learning experiment, not a product.

## What works

| Odoo concept | rustodoo |
|---|---|
| `fields.Char/Text/Integer/Float/Boolean/Date/Selection/Many2one/One2many` | `FieldType` enum, typed SQL parameters |
| Computed fields (`compute=`, `@api.depends`) | `Field::compute(fn, &["deps"])`, dependencies loaded in the same query |
| Addons with `depends` | `Module` trait, loaded in dependency order whatever the declaration order |
| `_inherit = 'res.partner'` (add or override fields) | `reg.extend("res.partner").add(...)` |
| Schema update on install (`-i`/`-u`) | `CREATE TABLE` / `ADD COLUMN IF NOT EXISTS` at startup, FK + index on many2one |
| Domains `['|', (...), (...)]` | Polish notation parser, `= != < > <= >= in not in like ilike =like =ilike`, `False` → `IS NULL` |
| `active` field | archived records hidden unless the domain mentions `active` |
| `create` (multi), `read`, `write`, `unlink`, `search`, `search_count`, `search_read`, `fields_get` | same names, same arguments (positional or keyword) |
| `/jsonrpc`: `common.version/login/authenticate`, `object.execute_kw` | same protocol, same error format: any Odoo client works |

Two addons are included: `base` (`res.partner`) and `partner_loyalty`, which extends it (new fields, a computed level, an overridden field label).

## Run it

```bash
docker run -d --name rustodoo-pg -p 127.0.0.1:5442:5432 -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=rustodoo postgres:16
cargo run --release      # http://127.0.0.1:8069, login admin / admin
```

Settings: `RUSTODOO_DB` (libpq string), `RUSTODOO_PORT`, `RUSTODOO_WORKERS`, `RUSTODOO_ADMIN_PASSWORD`.

Only JSON-RPC (`/jsonrpc`) is implemented, not XML-RPC. `bench/bench.py` is a minimal client.

## Benchmark

`bench/bench.py` runs the **same Python client, same calls** against Odoo 16 and rustodoo: 2,000 `res.partner` created in batches of 200, then median timings. Same machine, same PostgreSQL 16, Odoo 16 official Docker image with only `base` installed (threaded mode, as in development).

| Operation | Odoo 16 | rustodoo | Ratio |
|---|---:|---:|---:|
| `create` 2,000 records (10 calls) | 2,615 ms | 86 ms | ×30 |
| `search_read` 500 records, domain with `ilike` + `in`, many2one + computed field | 57.3 ms | 12.8 ms | ×4.5 |
| `search_count` | 13.7 ms | 2.4 ms | ×5.6 |
| `read` 200 records | 30.7 ms | 2.8 ms | ×11 |
| `write` 1 record | 14.4 ms | 1.1 ms | ×13 |
| 8 parallel clients, `search_read` 100 | 53 req/s | 1,266 req/s | ×24 |
| Start until ready | 1.6 s (container restart) | 24 ms | |
| Memory after the benchmark | 112 MiB | 33 MiB | |
| Core code (ORM, fields, domains, registry, API) | ~15,600 lines of Python | ~1,000 lines of Rust | |

**Read these numbers honestly.** rustodoo does a tiny fraction of what Odoo does on each call: no access rights, record rules, multi-company, translations, tracking, `ir.model` metadata, cache invalidation, onchange or constraint framework. Odoo in production runs with prefork workers, which raises its parallel throughput. The gap is real, but a large part of it is the price of features, not of Python.

## What is lost (on purpose, or not yet)

- **Runtime extensibility.** An Odoo module can monkey-patch any method with `super()`; here models are data and behaviour is compiled in. No method overrides between modules yet.
- **The Python ecosystem**: OCA, thousands of addons, Studio, server actions, `safe_eval`.
- **The web client, XML views, QWeb, reports, the `ir.*` metadata models.**
- **Security**: one hard-coded admin user, no ACL or record rules.
- Dotted domain paths (`parent_id.name`), `child_of`, x2many write commands, `name_search`, `read_group`, context, translations.

## License

MIT. Clean-room reimplementation of the public API behaviour; no Odoo source code is included.
