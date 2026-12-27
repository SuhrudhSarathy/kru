//! `kru serve`: kru in a browser, for phones and tablets.
//!
//! A small HTTP server that sends one page (in `web/assets`, built into the
//! binary) and answers its requests:
//!
//! - `POST /api/sign-in`, `/api/sign-out`: a session, kept in a cookie
//! - `GET /api/state`: everything the page shows
//! - `POST /api/do`: one change ([`api::Op`])
//! - `GET /api/notes/<task>`, `POST /api/unlock`, `/api/lock`, `/api/sync`
//!
//! It listens on this computer and on its Tailscale addresses, so other
//! devices on the tailnet can reach it and the local network can't. Every
//! request but the page itself needs a session (see [`auth`]).
//!
//! The store is read from disk for each request and saved after each change,
//! so the page, the TUI and the CLI can be used side by side.

mod api;
mod auth;
mod tailscale;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use kru::{Store, sync};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::syncer::{Syncer, describe};
use auth::{Auth, Refused, Unlocked};

pub use auth::Password;

/// The session cookie.
const COOKIE: &str = "kru_session";

/// Largest request accepted, in bytes; long notes are the biggest.
const MAX_BODY: usize = 1024 * 1024;

/// How often to check on background syncs.
const TICK: Duration = Duration::from_millis(500);

/// How often to look for Tailscale until it's connected.
const LOOK_FOR_TAILSCALE: Duration = Duration::from_secs(15);

/// The page's files: path, content type, contents.
const ASSETS: &[(&str, &str, &[u8])] = &[
    (
        "/",
        "text/html; charset=utf-8",
        include_bytes!("web/assets/index.html"),
    ),
    (
        "/app.js",
        "text/javascript; charset=utf-8",
        include_bytes!("web/assets/app.js"),
    ),
    (
        "/style.css",
        "text/css; charset=utf-8",
        include_bytes!("web/assets/style.css"),
    ),
    (
        "/manifest.webmanifest",
        "application/manifest+json",
        include_bytes!("web/assets/manifest.webmanifest"),
    ),
    (
        "/icon-180.png",
        "image/png",
        include_bytes!("web/assets/icon-180.png"),
    ),
    (
        "/icon-512.png",
        "image/png",
        include_bytes!("web/assets/icon-512.png"),
    ),
];

/// The server's state. Requests take turns, which is plenty for one person.
struct Server {
    dir: PathBuf,
    auth: Auth,
    syncer: Syncer,
    /// How the last sync went, and whether it failed.
    last_sync: Option<(String, bool)>,
}

type Shared = Arc<Mutex<Server>>;

/// Serves the store in `dir` until Ctrl+C. Without `hosts`, listens on this
/// computer and on its Tailscale addresses, which may appear later.
///
/// If the store syncs with other devices, it syncs when the server starts,
/// shortly after every change made here, every few minutes, and at the end.
pub fn run(dir: &Path, password: Password, port: u16, hosts: &[IpAddr]) -> Result<()> {
    let mut syncer = Syncer::new(dir.to_path_buf(), true);
    if sync::is_set_up(dir) {
        syncer.start();
    }
    let server = Arc::new(Mutex::new(Server {
        dir: dir.to_path_buf(),
        auth: Auth::new(password),
        syncer,
        last_sync: None,
    }));

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(listen(server.clone(), port, hosts));
    // Doesn't wait for a `tailscale` that hangs.
    runtime.shutdown_background();
    result?;

    if sync::is_set_up(dir) {
        lock(&server).syncer.finish();
        eprint!("\nSyncing… ");
        eprintln!("{}", describe(sync::run(dir, false)).0);
    }
    Ok(())
}

/// Opens the listening sockets and serves until Ctrl+C.
async fn listen(server: Shared, port: u16, hosts: &[IpAddr]) -> Result<()> {
    let app = router(server.clone());
    let local = [IpAddr::V4(Ipv4Addr::LOCALHOST)];
    let addresses = if hosts.is_empty() { &local[..] } else { hosts };
    for &address in addresses {
        serve(&app, address, port)
            .await
            .with_context(|| format!("couldn't listen on {}", SocketAddr::new(address, port)))?;
        println!("kru is at {}", url(&address, port));
        if address.is_unspecified() {
            println!("Anyone on your local network can reach the sign-in page.");
        }
    }
    if hosts.is_empty() {
        tokio::spawn(serve_tailnet(app, port));
    }
    println!("Press Ctrl+C to stop.");

    tokio::spawn(async move {
        loop {
            tokio::time::sleep(TICK).await;
            lock(&server).tick();
        }
    });
    tokio::signal::ctrl_c().await?;
    Ok(())
}

/// Listens on this computer's Tailscale addresses, waiting for Tailscale to
/// connect if it hasn't yet (say, right after the computer started).
async fn serve_tailnet(app: Router, port: u16) {
    let mut told = false;
    loop {
        let found = tokio::task::spawn_blocking(tailscale::tailnet).await;
        if let Ok(Some(tailnet)) = found {
            let mut listening = Vec::new();
            for &address in &tailnet.addresses {
                if serve(&app, address, port).await.is_ok() {
                    listening.push(address);
                }
            }
            if !listening.is_empty() {
                println!("\nOn your other Tailscale devices, open:");
                for host in tailnet.name.iter() {
                    println!("  http://{host}:{port}");
                }
                for address in listening.iter().filter(|address| address.is_ipv4()) {
                    println!("  {}", url(address, port));
                }
                return;
            }
            if !told {
                println!(
                    "\nCouldn't listen on the Tailscale address; run `tailscale serve --bg {port}` instead."
                );
            }
        } else if !told {
            println!("\nTailscale isn't connected on this computer; waiting for it.");
        }
        told = true;
        tokio::time::sleep(LOOK_FOR_TAILSCALE).await;
    }
}

/// Starts serving on one address, in the background.
async fn serve(app: &Router, address: IpAddr, port: u16) -> std::io::Result<()> {
    let listener = TcpListener::bind((address, port)).await?;
    let app = app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(())
}

fn url(address: &IpAddr, port: u16) -> String {
    format!("http://{}", SocketAddr::new(*address, port))
}

fn lock(server: &Shared) -> MutexGuard<'_, Server> {
    // Nothing in memory can be left half-changed: stores are re-read.
    server.lock().unwrap_or_else(PoisonError::into_inner)
}

fn router(server: Shared) -> Router {
    let mut router = Router::new();
    for &(path, kind, contents) in ASSETS {
        let headers = [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "no-cache"),
        ];
        router = router.route(path, get(move || async move { (headers, contents) }));
    }
    router
        .route("/api/state", get(get_state))
        .route("/api/notes/{task}", get(get_notes))
        .route("/api/{action}", post(post_action))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn(guard))
        .with_state(server)
}

/// Turns away requests other websites could cause, and keeps the page from
/// being framed or running anything but its own script.
///
/// - A website whose own name points here (DNS rebinding) is recognised by
///   the `Host` it asks for.
/// - A website posting here from the user's browser can't send JSON without
///   asking first, and this server never says yes.
async fn guard(request: Request, next: Next) -> Response {
    let headers = request.headers();
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|kind| kind.as_bytes() == b"application/json");
    let mut response = if !host.is_some_and(is_own_host) {
        failure(StatusCode::FORBIDDEN, "Unknown host name")
    } else if request.method() == "POST" && !is_json {
        failure(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Expected JSON")
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    for (name, value) in [
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
             connect-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'none'; \
             frame-ancestors 'none'",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// Whether a `Host` header can be this server's: an IP address, a Tailscale
/// name, or a name without dots (`localhost`, `laptop`). Websites have none
/// of these.
fn is_own_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    let bare = name.trim_start_matches('[').trim_end_matches(']');
    bare.parse::<IpAddr>().is_ok()
        || (!name.is_empty() && !name.contains('.'))
        || name.to_ascii_lowercase().ends_with(".ts.net")
}

/// An error as the page expects it.
fn failure(status: StatusCode, message: &str) -> Response {
    reply(status, json!({ "error": message }))
}

fn reply(status: StatusCode, body: Value) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "application/json"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    (status, headers, Body::from(body.to_string())).into_response()
}

/// Runs `handle` with the server's state, off the async thread since it
/// reads files and hashes passwords.
async fn with_server(
    server: Shared,
    handle: impl FnOnce(&mut Server) -> Result<Response> + Send + 'static,
) -> Response {
    let result = tokio::task::spawn_blocking(move || handle(&mut lock(&server))).await;
    match result {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => failure(StatusCode::BAD_REQUEST, &format!("{err:#}")),
        Err(_) => failure(StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong"),
    }
}

async fn get_state(State(server): State<Shared>, headers: HeaderMap) -> Response {
    with_server(server, move |server| {
        server.signed_in(&headers, |server, unlocked| {
            server.state(unlocked, String::new(), None)
        })
    })
    .await
}

async fn get_notes(
    State(server): State<Shared>,
    UrlPath(task): UrlPath<Uuid>,
    headers: HeaderMap,
) -> Response {
    with_server(server, move |server| {
        server.signed_in(&headers, |server, unlocked| {
            let text = with_store(&server.dir, unlocked, |store| Ok(store.read_notes(task)?))?;
            Ok(json!({ "text": text }))
        })
    })
    .await
}

async fn post_action(
    State(server): State<Shared>,
    UrlPath(action): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    with_server(server, move |server| match action.as_str() {
        "sign-in" => server.sign_in(&headers, &body),
        "sign-out" => {
            if let Some(token) = token(&headers) {
                server.auth.sign_out(token);
            }
            Ok(reply(StatusCode::OK, json!({})))
        }
        _ => server.signed_in(&headers, |server, unlocked| {
            let (message, change) = server.act(unlocked, &action, &body)?;
            server.state(unlocked, message, change)
        }),
    })
    .await
}

#[derive(Deserialize)]
struct PasswordBody {
    password: String,
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).context("invalid request")
}

impl Server {
    /// Picks up finished syncs, starts due ones, and locks what was left
    /// open.
    fn tick(&mut self) {
        self.auth.expire();
        if let Some(result) = self.syncer.poll() {
            self.last_sync = Some(describe(result));
        }
    }

    fn sign_in(&mut self, headers: &HeaderMap, body: &[u8]) -> Result<Response> {
        let PasswordBody { password } = parse(body)?;
        let token = match self.auth.sign_in(&password)? {
            Ok(token) => token,
            Err(Refused::WrongPassword) => {
                return Ok(failure(StatusCode::UNAUTHORIZED, "Wrong password"));
            }
            Err(Refused::Paused(left)) => {
                let message = format!(
                    "Too many wrong passwords. Try again in {} s.",
                    left.as_secs() + 1
                );
                return Ok(failure(StatusCode::TOO_MANY_REQUESTS, &message));
            }
        };
        // `tailscale serve` puts HTTPS in front and says so.
        let https = headers
            .get("x-forwarded-proto")
            .is_some_and(|proto| proto == "https");
        let cookie = format!(
            "{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
            auth::SESSION_IDLE.as_secs(),
            if https { "; Secure" } else { "" },
        );
        let mut response = reply(StatusCode::OK, json!({}));
        response
            .headers_mut()
            .insert(header::SET_COOKIE, cookie.parse()?);
        Ok(response)
    }

    /// Runs `handle` for the request's session, or asks to sign in.
    fn signed_in(
        &mut self,
        headers: &HeaderMap,
        handle: impl FnOnce(&mut Server, &mut Unlocked) -> Result<Value>,
    ) -> Result<Response> {
        let Some(session) = token(headers).and_then(|token| self.auth.session(token)) else {
            return Ok(failure(StatusCode::UNAUTHORIZED, "Sign in first"));
        };
        let mut unlocked = session.unlocked.take();
        let result = handle(self, &mut unlocked);
        if let Some(session) = token(headers).and_then(|token| self.auth.session(token)) {
            session.unlocked = unlocked;
        }
        Ok(reply(StatusCode::OK, result?))
    }

    /// Performs an action. Returns a message for the user, and the id of the
    /// change it made, if that can be undone.
    fn act(
        &mut self,
        unlocked: &mut Unlocked,
        action: &str,
        body: &[u8],
    ) -> Result<(String, Option<Uuid>)> {
        let mut change = None;
        let message = match action {
            "do" => {
                let op = parse(body)?;
                let message = with_store(&self.dir, unlocked, |store| {
                    let before = store.last_change_id();
                    let message = api::apply(store, op).map_err(anyhow::Error::msg)?;
                    // Ids grow, and undoing goes back to an earlier one.
                    change = store.last_change_id().filter(|id| Some(*id) > before);
                    Ok(message)
                })?;
                self.syncer.soon();
                message
            }
            "unlock" => {
                let PasswordBody { password } = parse(body)?;
                let mut store = match unlocked.take() {
                    Some(store) => store,
                    None => Store::open(&self.dir)?,
                };
                let opened = store.unlock(&password);
                *unlocked = Some(store);
                format!("Unlocked {} private bucket(s)", opened?)
            }
            "lock" => {
                *unlocked = None;
                "Locked private buckets".to_string()
            }
            "sync" => {
                if !sync::is_set_up(&self.dir) {
                    bail!("Sync isn't set up: run `kru sync init <remote-url>` on the computer");
                }
                self.syncer.start();
                "Syncing…".to_string()
            }
            _ => bail!("unknown action"),
        };
        Ok((message, change))
    }

    /// The store as this session sees it, with a message about what was just
    /// done (empty if nothing was), and the change that made.
    fn state(
        &mut self,
        unlocked: &mut Unlocked,
        message: String,
        change: Option<Uuid>,
    ) -> Result<Value> {
        let mut state = with_store(&self.dir, unlocked, |store| Ok(api::state(store)))?;
        state["message"] = json!(message);
        state["change"] = json!(change);
        state["sync"] = json!({
            "set_up": sync::is_set_up(&self.dir),
            "running": self.syncer.running,
            "message": self.last_sync.as_ref().map(|(message, _)| message),
            "failed": self.last_sync.as_ref().is_some_and(|(_, failed)| *failed),
        });
        Ok(state)
    }
}

/// Runs `use_store` with the store as it is on disk now, with the session's
/// private buckets unlocked.
fn with_store<T>(
    dir: &Path,
    unlocked: &mut Unlocked,
    use_store: impl FnOnce(&mut Store) -> Result<T>,
) -> Result<T> {
    match unlocked {
        Some(store) => {
            store.refresh()?;
            use_store(store)
        }
        None => use_store(&mut Store::open(dir)?),
    }
}

/// The session token in the request's cookies.
fn token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|cookies| cookies.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .find_map(|cookie| cookie.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt;

    struct Client {
        dir: PathBuf,
        app: Router,
        runtime: tokio::runtime::Runtime,
        cookie: String,
    }

    impl Drop for Client {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Client {
        /// A signed-out browser on a store with one bucket, `home`.
        fn new() -> Client {
            let dir = std::env::temp_dir().join(format!("kru-web-{}", Uuid::new_v4()));
            let mut store = Store::open(&dir).unwrap();
            store.add_bucket("home").unwrap();
            store.save().unwrap();
            let app = router(Arc::new(Mutex::new(Server {
                dir: dir.clone(),
                auth: Auth::new(Password::new("correct horse").unwrap()),
                syncer: Syncer::new(dir.clone(), true),
                last_sync: None,
            })));
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            Client {
                dir,
                app,
                runtime,
                cookie: String::new(),
            }
        }

        fn send(&self, request: axum::http::request::Builder, body: String) -> Response {
            let request = request
                .header("cookie", &self.cookie)
                .body(Body::from(body))
                .unwrap();
            self.runtime
                .block_on(self.app.clone().oneshot(request))
                .unwrap()
        }

        fn json(&self, response: Response) -> (StatusCode, Value) {
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX);
            let body = self.runtime.block_on(body).unwrap();
            (status, serde_json::from_slice(&body).unwrap())
        }

        fn get(&self, path: &str) -> (StatusCode, Value) {
            let request = Request::get(path).header("host", "laptop:5780");
            self.json(self.send(request, String::new()))
        }

        fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
            let request = Request::post(path)
                .header("host", "laptop:5780")
                .header("content-type", "application/json");
            self.json(self.send(request, body.to_string()))
        }

        fn sign_in(&mut self) {
            let request = Request::post("/api/sign-in")
                .header("host", "laptop:5780")
                .header("content-type", "application/json");
            let body = json!({ "password": "correct horse" }).to_string();
            let response = self.send(request, body);
            assert_eq!(response.status(), StatusCode::OK);
            let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
            assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
            self.cookie = cookie.split(';').next().unwrap().to_string();
        }
    }

    #[test]
    fn nothing_is_shown_or_changed_without_signing_in() {
        let mut client = Client::new();
        let task = Uuid::new_v4();
        assert_eq!(client.get("/api/state").0, StatusCode::UNAUTHORIZED);
        let notes = format!("/api/notes/{task}");
        assert_eq!(client.get(&notes).0, StatusCode::UNAUTHORIZED);
        for action in ["do", "unlock", "lock", "sync"] {
            let (status, _) = client.post(&format!("/api/{action}"), json!({}));
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{action}");
        }
        let wrong = json!({ "password": "wrong" });
        assert_eq!(
            client.post("/api/sign-in", wrong).0,
            StatusCode::UNAUTHORIZED
        );

        client.sign_in();
        assert_eq!(client.get("/api/state").0, StatusCode::OK);
        client.post("/api/sign-out", json!({}));
        assert_eq!(client.get("/api/state").0, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn requests_other_websites_could_cause_are_refused() {
        let mut client = Client::new();
        client.sign_in();
        let rebound = Request::get("/api/state").header("host", "evil.example:5780");
        let response = client.send(rebound, String::new());
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let form = Request::post("/api/lock")
            .header("host", "laptop:5780")
            .header("content-type", "text/plain");
        let response = client.send(form, "{}".to_string());
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

        for host in [
            "localhost:5780",
            "100.101.102.103:5780",
            "[fd7a:115c::1]:5780",
            "laptop.tail1234.ts.net",
        ] {
            assert!(is_own_host(host), "{host}");
        }
        for host in ["", "evil.example", "ts.net.evil.example", "a.ts.net.evil:1"] {
            assert!(!is_own_host(host), "{host}");
        }
    }

    #[test]
    fn tasks_can_be_added_edited_and_removed() {
        let mut client = Client::new();
        client.sign_in();
        let bucket = client.get("/api/state").1["buckets"][0]["id"].clone();
        let add = json!({ "op": "add_task", "bucket": bucket, "description": "Buy milk",
                          "edits": { "due": "today" } });
        let (_, state) = client.post("/api/do", add);
        assert_eq!(state["message"], "Added task to home");
        assert_eq!(state["open"][0]["today"], true);
        let id = state["open"][0]["id"].clone();

        // A refused edit changes nothing, the valid part included.
        let edit = |edits: Value| json!({ "op": "edit_tasks", "ids": [id], "edits": edits });
        let bad = edit(json!({ "description": "Buy oats", "due": "not a date" }));
        let (status, answer) = client.post("/api/do", bad);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(answer["error"].as_str().unwrap().contains("not a date"));
        let (_, state) = client.get("/api/state");
        assert_eq!(state["open"][0]["description"], "Buy milk");

        let (_, state) = client.post("/api/do", edit(json!({ "status": "done" })));
        assert_eq!(state["done"][0]["id"], id);
        // The CLI and the TUI see it too.
        let store = Store::open(&client.dir).unwrap();
        assert!(store.entry(1).unwrap().task.is_done());

        // A new subtask reopens the task, and is removed with it.
        let add = json!({ "op": "add_subtask", "parent": id, "description": "Find a jug" });
        let (_, state) = client.post("/api/do", add);
        assert_eq!(state["done"], json!([]));
        let subtask = &state["open"][1];
        assert_eq!(subtask["parent"], id);
        let deeper = json!({ "op": "add_subtask", "parent": subtask["id"], "description": "x" });
        assert_eq!(client.post("/api/do", deeper).0, StatusCode::BAD_REQUEST);

        let remove = json!({ "op": "remove_tasks", "ids": [id] });
        let (_, state) = client.post("/api/do", remove);
        assert_eq!(state["open"], json!([]));
    }

    #[test]
    fn quick_add_snooze_repeat_and_undo() {
        let mut client = Client::new();
        client.sign_in();
        let (_, state) = client.get("/api/state");
        let bucket = state["buckets"][0]["id"].clone();
        let field = |task: &Value, key: &str| -> String {
            let fields = task["fields"].as_array().unwrap();
            let field = fields.iter().find(|field| field["key"] == key).unwrap();
            field["short"].as_str().unwrap().to_string()
        };
        // The due date typed beats the today view's.
        let add = json!({ "op": "add_task", "bucket": bucket,
                          "description": "Water plants daily tomorrow high #home",
                          "edits": { "due": "today" } });
        let (_, state) = client.post("/api/do", add);
        let message = state["message"].as_str().unwrap();
        assert!(
            message.starts_with("Added task to home · due "),
            "{message}"
        );
        let task = &state["open"][0];
        assert_eq!(task["description"], "Water plants");
        assert_eq!(task["today"], false);
        assert_eq!(field(task, "repeat"), "daily");
        let (id, due) = (task["id"].clone(), field(task, "due"));

        let snooze = json!({ "op": "snooze_tasks", "ids": [id] });
        let (_, state) = client.post("/api/do", snooze);
        assert_ne!(field(&state["open"][0], "due"), due);
        assert_eq!(state["change"], state["undo"]["id"]);
        let undo = json!({ "op": "undo", "change": state["change"] });
        let (_, state) = client.post("/api/do", undo.clone());
        assert_eq!(field(&state["open"][0], "due"), due);
        assert_eq!(state["change"], Value::Null);
        // Pressing it twice doesn't undo the change before it.
        assert_eq!(client.post("/api/do", undo).0, StatusCode::BAD_REQUEST);

        let done = json!({ "op": "edit_tasks", "ids": [id], "edits": { "status": "done" } });
        let (_, state) = client.post("/api/do", done);
        assert!(state["message"].as_str().unwrap().contains("next one due"));
        assert_eq!(state["open"][0]["description"], "Water plants");
        assert_eq!(state["done"][0]["id"], id);
    }

    #[test]
    fn notes_changed_elsewhere_are_not_overwritten() {
        let mut client = Client::new();
        client.sign_in();
        let mut store = Store::open(&client.dir).unwrap();
        let id = store
            .add_task(Some("home"), kru::task::Task::new("a"))
            .unwrap();
        store.save().unwrap();

        let write = |text: &str, was: Value| json!({ "op": "write_notes", "id": id, "text": text, "was": was });
        assert_eq!(
            client.post("/api/do", write("one", Value::Null)).0,
            StatusCode::OK
        );
        let (_, notes) = client.get(&format!("/api/notes/{id}"));
        assert_eq!(notes["text"], "one");
        let stale = client.post("/api/do", write("two", Value::Null));
        assert_eq!(stale.0, StatusCode::BAD_REQUEST);
        assert_eq!(
            client.post("/api/do", write("two", json!("one"))).0,
            StatusCode::OK
        );
    }

    #[test]
    fn unlocking_shows_private_buckets_to_that_browser_only() {
        let mut client = Client::new();
        client.sign_in();
        let mut store = Store::open(&client.dir).unwrap();
        store.add_private_bucket("diary", "secret").unwrap();
        store.save().unwrap();

        let (_, state) = client.get("/api/state");
        assert_eq!(state["locked"], 1);
        assert!(!state.to_string().contains("diary"));
        let wrong = client.post("/api/unlock", json!({ "password": "guess" }));
        assert_eq!(wrong.0, StatusCode::BAD_REQUEST);
        let (_, state) = client.post("/api/unlock", json!({ "password": "secret" }));
        assert_eq!(state["locked"], 0);
        assert_eq!(client.get("/api/state").1["buckets"][1]["name"], "diary");

        let phone = std::mem::take(&mut client.cookie);
        client.sign_in();
        assert_eq!(client.get("/api/state").1["locked"], 1);
        client.cookie = phone;
        assert_eq!(client.post("/api/lock", json!({})).1["locked"], 1);
    }
}
