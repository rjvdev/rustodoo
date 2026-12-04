//! rustodoo: an Odoo 16 compatible JSON-RPC server (`/jsonrpc`, external API) in Rust.

mod addons;
mod domain;
mod orm;

use orm::{OrmError, Registry, Vals};
use postgres::{Client, GenericClient, NoTls};
use serde_json::{json, Value};
use std::{env, sync::Arc, thread, time::Instant};

struct Config {
    db: String,
    port: u16,
    workers: usize,
    admin_password: String,
}

fn env_or(k: &str, d: &str) -> String {
    env::var(k).unwrap_or_else(|_| d.to_string())
}

fn main() {
    let t0 = Instant::now();
    let cpus = thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let cfg = Arc::new(Config {
        db: env_or("RUSTODOO_DB", "host=127.0.0.1 port=5442 user=postgres dbname=rustodoo"),
        port: env_or("RUSTODOO_PORT", "8069").parse().expect("RUSTODOO_PORT"),
        workers: env_or("RUSTODOO_WORKERS", &cpus.to_string()).parse().expect("RUSTODOO_WORKERS"),
        // No default password: a missing setting must not silently open the database.
        admin_password: env::var("RUSTODOO_ADMIN_PASSWORD").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| {
            eprintln!("RUSTODOO_ADMIN_PASSWORD is not set");
            std::process::exit(1)
        }),
    });
    let reg = Arc::new(Registry::build(&addons::all()).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    }));
    let mut db = Client::connect(&cfg.db, NoTls).expect("cannot connect to PostgreSQL");
    reg.init_schema(&mut db).expect("schema update failed");
    println!("modules loaded: {}", reg.modules.join(", "));
    for m in reg.models.values() {
        println!("  {} ({} fields, from {})", m.name, m.fields.len(), m.modules.join(" + "));
    }
    let server = Arc::new(tiny_http::Server::http(("127.0.0.1", cfg.port)).expect("cannot bind"));
    println!("rustodoo ready on http://127.0.0.1:{} in {} ms ({} workers)", cfg.port, t0.elapsed().as_millis(), cfg.workers);
    let workers: Vec<_> = (0..cfg.workers)
        .map(|_| {
            let (server, reg, cfg) = (server.clone(), reg.clone(), cfg.clone());
            thread::spawn(move || {
                let mut db = Client::connect(&cfg.db, NoTls).expect("cannot connect to PostgreSQL");
                for req in server.incoming_requests() {
                    handle(req, &reg, &cfg, &mut db);
                }
            })
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }
}

fn handle(mut req: tiny_http::Request, reg: &Registry, cfg: &Config, db: &mut Client) {
    use tiny_http::Method::{Get, Post};
    let url = req.url().to_string();
    let (status, body) = match (req.method(), url.as_str()) {
        (Get, "/web/health") => (200, json!({"status": "pass"})),
        (Post, "/jsonrpc") if !trusted_request(&req, cfg.port) => (403, json!({"error": "forbidden: JSON only, from localhost"})),
        (Post, "/jsonrpc") => {
            let mut raw = String::new();
            let _ = req.as_reader().read_to_string(&mut raw);
            match serde_json::from_str::<Value>(&raw) {
                Ok(msg) => {
                    let id = msg["id"].clone();
                    match rpc(&msg["params"], reg, cfg, db) {
                        Ok(r) => (200, json!({"jsonrpc": "2.0", "id": id, "result": r})),
                        Err(e) => (200, json!({"jsonrpc": "2.0", "id": id, "error": {
                            "code": 200, "message": "Odoo Server Error",
                            "data": {"name": e.kind, "message": e.msg}}})),
                    }
                }
                Err(e) => (400, json!({"error": e.to_string()})),
            }
        }
        _ => (404, json!({"error": "not found", "hint": "POST /jsonrpc (Odoo external API)"})),
    };
    let header = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
    let _ = req.respond(tiny_http::Response::from_string(body.to_string()).with_status_code(status).with_header(header));
}

fn header<'a>(req: &'a tiny_http::Request, name: &'static str) -> Option<&'a str> {
    req.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str())
}

/// Blocks browser-driven attacks: a cross-site form or fetch cannot send `application/json`
/// without a CORS preflight (never answered here), and the Host/Origin checks stop DNS rebinding.
fn trusted_request(req: &tiny_http::Request, port: u16) -> bool {
    let local = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let json = header(req, "Content-Type").is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json"));
    let host = header(req, "Host").is_some_and(|h| local.iter().any(|l| l == h));
    let origin = header(req, "Origin").map_or(true, |o| local.iter().any(|l| o == format!("http://{l}")));
    json && host && origin
}

/// Constant-time comparison, so response timing does not reveal the password.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn rpc(p: &Value, reg: &Registry, cfg: &Config, db: &mut Client) -> Result<Value, OrmError> {
    let args = p["args"].as_array().cloned().unwrap_or_default();
    let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Null);
    let authenticated = |uid: Value, pw: Value| uid == json!(2) && pw.as_str().is_some_and(|p| same_secret(p, &cfg.admin_password));
    match (p["service"].as_str().unwrap_or(""), p["method"].as_str().unwrap_or("")) {
        ("common", "version") => Ok(json!({
            "server_version": "16.0-rustodoo", "server_version_info": [16, 0, 0, "final", 0, ""],
            "server_serie": "16.0", "protocol_version": 1})),
        ("common", "login") | ("common", "authenticate") => {
            Ok(if arg(1) == "admin" && authenticated(json!(2), arg(2)) { json!(2) } else { json!(false) })
        }
        ("object", "execute_kw") => {
            if !authenticated(arg(1), arg(2)) {
                return Err(OrmError::access("Access Denied"));
            }
            let (model, method) = (arg(3), arg(4));
            let margs = arg(5).as_array().cloned().unwrap_or_default();
            let mut tx = db.transaction()?;
            let r = call(reg, &mut tx, model.as_str().unwrap_or(""), method.as_str().unwrap_or(""), &margs, &arg(6))?;
            tx.commit()?;
            Ok(r)
        }
        (s, m) => Err(OrmError::user(format!("Unknown method {s}.{m}"))),
    }
}

fn to_ids(v: &Value) -> Result<Vec<i32>, OrmError> {
    let one = |x: &Value| x.as_i64().map(|i| i as i32).ok_or_else(|| OrmError::validation(format!("Invalid id {x}")));
    match v {
        Value::Array(a) => a.iter().map(one).collect(),
        x => Ok(vec![one(x)?]),
    }
}

fn to_names(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default()
}

fn to_vals(v: &Value) -> Result<Vals, OrmError> {
    v.as_object().cloned().ok_or_else(|| OrmError::validation("Expected a dict of values"))
}

/// `execute_kw(db, uid, password, model, method, args, kwargs)`: positional or keyword arguments.
fn call<C: GenericClient>(reg: &Registry, cr: &mut C, model: &str, method: &str, a: &[Value], kw: &Value) -> Result<Value, OrmError> {
    let get = |i: usize, name: &str| kw.get(name).cloned().or_else(|| a.get(i).cloned()).unwrap_or(Value::Null);
    Ok(match method {
        "search" => {
            let order = get(3, "order");
            json!(orm::search(reg, cr, model, &get(0, "domain"), get(1, "offset").as_i64().unwrap_or(0), get(2, "limit").as_i64(), order.as_str())?)
        }
        "search_count" => json!(orm::search_count(reg, cr, model, &get(0, "domain"))?),
        "search_read" => {
            let order = get(4, "order");
            let ids = orm::search(reg, cr, model, &get(0, "domain"), get(2, "offset").as_i64().unwrap_or(0), get(3, "limit").as_i64(), order.as_str())?;
            json!(orm::read(reg, cr, model, &ids, &to_names(&get(1, "fields")))?)
        }
        "read" => json!(orm::read(reg, cr, model, &to_ids(&get(0, "ids"))?, &to_names(&get(1, "fields")))?),
        "create" => match get(0, "vals_list") {
            Value::Array(list) => json!(orm::create(reg, cr, model, &list.iter().map(to_vals).collect::<Result<Vec<_>, _>>()?)?),
            one => json!(orm::create(reg, cr, model, &[to_vals(&one)?])?[0]),
        },
        "write" => json!(orm::write(reg, cr, model, &to_ids(&get(0, "ids"))?, &to_vals(&get(1, "vals"))?)?),
        "unlink" => json!(orm::unlink(reg, cr, model, &to_ids(&get(0, "ids"))?)?),
        "fields_get" => orm::fields_get(reg, model)?,
        _ => return Err(OrmError::user(format!("The method '{method}' does not exist on the model '{model}'"))),
    })
}
