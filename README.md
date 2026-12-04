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
RUSTODOO_ADMIN_PASSWORD=change-me cargo run --release   # http://127.0.0.1:8069, login admin
```

Settings: `RUSTODOO_ADMIN_PASSWORD` (required, no default), `RUSTODOO_DB` (libpq string), `RUSTODOO_PORT`, `RUSTODOO_WORKERS`. `/jsonrpc` only accepts `application/json` requests addressed to `127.0.0.1` or `localhost`, which blocks cross-site and DNS rebinding attacks from a browser.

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

## What is missing, and how Rust would handle it

None of the rows below is implemented yet. Each one says what the Odoo 16 mechanism really is (source file in the official code) and how it maps to Rust. Most of them are **data plus an interpreter**, not Python magic, which is why they port.

| Odoo feature | What it is in Odoo 16 | How it becomes Rust |
|---|---|---|
| **Access rights** (`ir.model.access`) | A table of CRUD flags per model and group, checked before each method (`addons/base/models/ir_model.py`, `IrModelAccess.check`) | Loaded at startup into a `HashMap<(model, group), Perms>`; checked in `call()` before the ORM runs. A typestate `Env<User>` / `Env<Sudo>` makes an unchecked call impossible to write by accident: the compiler enforces what Odoo leaves to discipline around `sudo()`. |
| **Record rules** (`ir.rule`) | Domains per group, combined and added to every query (`ir_rule.py`, `_compute_domain`) | Already 90% there: rustodoo compiles domains to SQL. Rules become extra domain nodes AND-ed into `where_clause`, so they stay in PostgreSQL. |
| **Users and passwords** | `res.users`, passwords hashed with passlib `pbkdf2_sha512` (`res_users.py`) | Same algorithm with the `pbkdf2` crate: rustodoo could authenticate against an existing Odoo users table, unchanged. |
| **Web client** | Not Python: an OWL (JavaScript) app that calls JSON routes such as `/web/dataset/call_kw` (`addons/web/controllers/dataset.py`) | Served as static files; Rust implements the routes it calls (`call_kw`, session, `get_views`, `web_search_read`, `onchange`, `name_search`, `read_group`…). The same JavaScript would run on a Rust server. This is the biggest piece of work. |
| **XML views and their inheritance** | XML records in `ir.ui.view`, merged with XPath specs (`tools/template_inheritance.py`, `apply_inheritance_specs`) | Parsed with `roxmltree`/`quick-xml`, XPath subset applied at startup, result cached. A broken XPath fails at startup, as in Odoo. With `include_str!`, views can be embedded in the binary and checked by tests. |
| **QWeb reports** | A template language compiled to Python code (`ir_qweb.py`, `_compile`), then HTML → PDF with wkhtmltopdf | Templates compiled to a Rust render tree; PDF through the same wkhtmltopdf binary (or headless Chrome / Typst). The hard part is the Python expressions inside `t-esc`/`t-if`: they need a small expression evaluator, or an embedded engine. |
| **Method overrides with `super()`** | Python's MRO: any module can wrap any method of any model | An ordered chain of hooks per `(model, method)`, each receiving `next`: an explicit `super()`. Modules installed without recompiling: WebAssembly plugins (`wasmtime`), sandboxed and language-neutral. |
| **OCA and community addons** | Thousands of Python modules | Lost as such. Realistic path: a **hybrid**, with Python addons running through PyO3 on top of a Rust core, and Rust only on the hot paths (ORM, domains, imports, APIs). |
| Smaller gaps | Dotted paths (`parent_id.name`), `child_of`, x2many commands, `name_search`, `read_group`, context, translations | Straightforward extensions of the current ORM and domain compiler. |

## License

MIT. Clean-room reimplementation of the public API behaviour; no Odoo source code is included.
