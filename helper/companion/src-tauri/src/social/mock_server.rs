//! HTTP servers on this computer for tests: [`MockServer`] answers whatever a test wants, and
//! [`CreatorCrate`] behaves like the Social Preparation routes of the real one.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::origin::InstallOrigin;

pub const INTENT: &str = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_Inten";
pub const TOKEN: &str = "ZyXwVuTsRqPoNmLkJiHgFeDcBa9876543210_-Token";
pub const SESSION: &str = "0b8f7c1e-3c55-4a53-9d0f-6f2d9c1b7a42";

#[derive(Clone, Debug)]
pub struct Received {
    pub method: String,
    pub path: String,
    /// All of it, as it was sent.
    pub head: String,
    pub body: String,
}

impl Received {
    pub fn field(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (field, value) = line.split_once(": ")?;
            field.eq_ignore_ascii_case(name).then_some(value)
        })
    }
}

pub struct MockServer {
    address: SocketAddr,
    received: Arc<Mutex<Vec<Received>>>,
    stopped: Arc<AtomicBool>,
}

impl MockServer {
    /// `answer` writes the whole response, or doesn't. Every connection has its own thread.
    pub fn new(answer: impl Fn(&Received, &mut TcpStream) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(AtomicBool::new(false));
        let answer = Arc::new(answer);
        let (log, stop) = (received.clone(), stopped.clone());
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let (Ok(mut connection), log, answer) = (connection, log.clone(), answer.clone())
                else {
                    continue;
                };
                std::thread::spawn(move || {
                    let _ = connection.set_read_timeout(Some(Duration::from_secs(20)));
                    let _ = connection.set_write_timeout(Some(Duration::from_secs(20)));
                    if let Some(request) = read(&mut connection) {
                        log.lock().unwrap().push(request.clone());
                        answer(&request, &mut connection);
                    }
                });
            }
        });
        Self {
            address,
            received,
            stopped,
        }
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn origin(&self) -> InstallOrigin {
        InstallOrigin::parse(&format!("http://{}", self.address)).unwrap()
    }

    pub fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.address);
    }
}

fn read(connection: &mut TcpStream) -> Option<Received> {
    let mut data = Vec::new();
    let mut piece = [0; 4096];
    let end = loop {
        if let Some(end) = data.windows(4).position(|it| it == b"\r\n\r\n") {
            break end;
        }
        let size = connection.read(&mut piece).ok().filter(|size| *size > 0)?;
        data.extend_from_slice(&piece[..size]);
    };
    let head = String::from_utf8(data[..end].to_vec()).unwrap();
    let mut first = head.split_ascii_whitespace();
    let mut request = Received {
        method: first.next()?.into(),
        path: first.next()?.into(),
        head,
        body: String::new(),
    };
    let length = request.field("content-length").map_or(0, |it| it.parse().unwrap());
    let mut body = data[end + 4..].to_vec();
    while body.len() < length {
        let size = connection.read(&mut piece).ok().filter(|size| *size > 0)?;
        body.extend_from_slice(&piece[..size]);
    }
    request.body = String::from_utf8(body).unwrap();
    Some(request)
}

pub fn response(status: u16, fields: &str, body: &[u8]) -> Vec<u8> {
    let mut response =
        format!("HTTP/1.1 {status} Status\r\n{fields}Content-Length: {}\r\n\r\n", body.len())
            .into_bytes();
    response.extend_from_slice(body);
    response
}

/// Changes how [`CreatorCrate`] answers one kind of request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Does what was asked, but closes the connection without an answer.
    LoseAnswer,
    /// Closes the connection without doing anything.
    LoseRequest,
    /// Does what was asked, but answers with a page.
    Damage,
    /// Answers correctly, but late.
    Delay,
    /// Never answers.
    Stall,
    /// Refuses with this code.
    Refuse(u16, &'static str),
}

pub struct State {
    intent_used: bool,
    pub statuses: Vec<(String, String)>,
    /// The error codes that came with `failed`.
    pub details: Vec<String>,
    pub files: HashMap<u64, Vec<u8>>,
    pub release_link: Option<String>,
    /// How many platforms of the release aren't part of the session, and how many of them are
    /// posted.
    pub other_platforms: (usize, usize),
    /// Answers to the next requests about the link or confirmations, whatever they are.
    pub says: Vec<String>,
    /// Confirmations that didn't have an empty body.
    broken: Vec<String>,
    content: Value,
    /// By method and the last part of the path, or its first digits for an asset. Each works
    /// once.
    pub troubles: Vec<(&'static str, String, Trouble)>,
}

impl State {
    fn new(platforms: &[(&str, Vec<Value>)], files: &[(u64, &[u8])]) -> Self {
        let contents: Vec<_> = platforms
            .iter()
            .map(|(platform, assets)| {
                json!({ "platform": platform, "title": "Title", "body": "Line 1\r\nLine 2 🎨", "assets": assets })
            })
            .collect();
        State {
            intent_used: false,
            statuses: platforms.iter().map(|(it, _)| ((*it).into(), "pending".into())).collect(),
            details: Vec::new(),
            files: files.iter().map(|(id, data)| (*id, data.to_vec())).collect(),
            release_link: None,
            other_platforms: (0, 0),
            says: Vec::new(),
            broken: Vec::new(),
            content: json!({
                "ok": true,
                "sessionId": SESSION,
                "releaseId": 12,
                "attemptDeadlineAt": "2026-12-24 12:30:00",
                "platforms": contents,
                "mediaToken": TOKEN,
            }),
            troubles: Vec::new(),
        }
    }
}

/// Follows `social-prep.js` and `social-prep-service.js`.
pub struct CreatorCrate {
    pub server: MockServer,
    pub state: Arc<Mutex<State>>,
}

impl CreatorCrate {
    /// `platforms` with their assets, from [`asset`].
    pub fn new(platforms: &[(&str, Vec<Value>)], files: &[(u64, &[u8])]) -> Self {
        let state = Arc::new(Mutex::new(State::new(platforms, files)));
        Self::serving(state)
    }

    /// Prepares another post on the same server. Its link is the same.
    pub fn renew(&self, platforms: &[(&str, Vec<Value>)], files: &[(u64, &[u8])]) {
        *self.state.lock().unwrap() = State::new(platforms, files);
    }

    fn serving(state: Arc<Mutex<State>>) -> Self {
        let shared = state.clone();
        let server = MockServer::new(move |request, connection| {
            if request.method == "POST" && request.path.ends_with("/posted") {
                let problem = entity(request, connection);
                shared.lock().unwrap().broken.extend(problem);
            }
            let trouble = take_trouble(&mut shared.lock().unwrap(), request);
            if trouble == Some(Trouble::Stall) {
                // Until the other side gives up.
                let _ = connection.read(&mut [0]);
                return;
            }
            if trouble == Some(Trouble::Delay) {
                std::thread::sleep(Duration::from_millis(400));
            }
            let (status, body) = match trouble {
                Some(Trouble::LoseRequest) => return,
                Some(Trouble::Refuse(status, code)) => (status, refusal(code)),
                _ => answer(&mut shared.lock().unwrap(), request),
            };
            let body = match trouble {
                Some(Trouble::LoseAnswer) => return,
                Some(Trouble::Damage) => b"<!doctype html><title>Proxy</title>".to_vec(),
                _ => body,
            };
            // Half an hour before the deadline, whatever this computer's clock says.
            let fields = "Date: Thu, 24 Dec 2026 12:00:00 GMT\r\nSet-Cookie: session=1\r\n";
            let _ = connection.write_all(&response(status, fields, &body));
        });
        Self { server, state }
    }

    pub fn trouble(&self, method: &'static str, end: &str, trouble: Trouble) {
        self.state.lock().unwrap().troubles.push((method, end.into(), trouble));
    }

    /// `change` gets the answer to the redemption.
    pub fn change_content(&self, change: impl FnOnce(&mut Value)) {
        change(&mut self.state.lock().unwrap().content);
    }

    pub fn statuses(&self) -> Vec<String> {
        let state = self.state.lock().unwrap();
        state.statuses.iter().map(|(_, status)| status.clone()).collect()
    }

    pub fn link(&self) -> String {
        format!(
            "creatorcrate-social://prepare?v=2&server=http%3A%2F%2F127.0.0.1%3A{}&intent={INTENT}",
            self.server.address().port()
        )
    }

    /// Method and path of every request, without the session.
    pub fn log(&self) -> Vec<String> {
        let received = self.server.received();
        let lines = received.iter().map(|it| format!("{} {}", it.method, it.path));
        lines.map(|it| it.replace(&format!("/social-prep/{SESSION}"), "")).collect()
    }
}

impl Drop for CreatorCrate {
    /// Fails every test in which a confirmation wasn't empty, whatever the test is about.
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert_eq!(self.state.lock().unwrap().broken, [""; 0]);
        }
    }
}

/// What is wrong with the body of a confirmation. The server's rules are in
/// `hasEmptyRequestEntity`, and this is stricter: nothing may follow the head at all.
fn entity(request: &Received, connection: &mut TcpStream) -> Option<String> {
    let length = request.field("content-length");
    let announced = length.is_some_and(|it| it != "0")
        || request.field("transfer-encoding").is_some()
        || request.field("content-type").is_some();
    let _ = connection.set_read_timeout(Some(Duration::from_millis(30)));
    let late = connection.read(&mut [0; 16]).is_ok_and(|size| size > 0);
    let _ = connection.set_read_timeout(Some(Duration::from_secs(20)));
    let broken = announced || late || !request.body.is_empty();
    broken.then(|| format!("{}\n\n{}", request.head, request.body))
}

/// `path` is where the file is on the user's computer.
pub fn asset(id: u64, name: &str, size: usize, path: Option<String>) -> Value {
    let mut asset = json!({
        "assetId": id,
        "role": "primary",
        "sortOrder": 0,
        "filename": name,
        "extension": "png",
        "mimeType": "image/png",
        "sizeBytes": size,
        "relativePath": format!("final/{name}"),
        "isPresent": 1,
    });
    if let Some(path) = path {
        asset["windowsPath"] = path.into();
    }
    asset
}

fn refusal(code: &str) -> Vec<u8> {
    let body = json!({ "ok": false, "error": { "code": code, "message": "Refused." } });
    body.to_string().into_bytes()
}

fn take_trouble(state: &mut State, request: &Received) -> Option<Trouble> {
    let end = request.path.rsplit('/').next()?;
    let index = state
        .troubles
        .iter()
        .position(|(method, wanted, _)| *method == request.method && wanted == end)?;
    Some(state.troubles.remove(index).2)
}

fn answer(state: &mut State, request: &Received) -> (u16, Vec<u8>) {
    let refuse = |status, code| (status, refusal(code));
    let accept = |body: Value| (200, body.to_string().into_bytes());
    let body: Value = serde_json::from_str(&request.body).unwrap_or_default();
    if (&*request.method, &*request.path) == ("POST", "/social-prep/redeem") {
        if body["intent"] != INTENT || std::mem::replace(&mut state.intent_used, true) {
            return refuse(401, "invalid_intent");
        }
        return accept(state.content.clone());
    }

    let authorized = request.field("authorization") == Some(&format!("Bearer {TOKEN}"));
    let publishing = request.path.strip_prefix(&format!("/social-prep/{SESSION}/"));
    if let Some(says) = publishing.and_then(|_| state.says.pop()) {
        return (200, says.into_bytes());
    }
    if publishing == Some("release-link") {
        return if authorized { link(state, request) } else { refuse(403, "release_link_token_invalid") };
    }
    let posted = publishing.and_then(|path| path.strip_prefix("platforms/")?.strip_suffix("/posted"));
    if let Some(platform) = posted {
        return if authorized {
            confirmation(state, request, platform)
        } else {
            refuse(403, "confirmation_token_invalid")
        };
    }
    if !authorized {
        return refuse(403, "media_token_invalid");
    }
    let open = |(_, status): &(String, String)| matches!(&**status, "pending" | "staging");
    if !state.statuses.iter().any(open) {
        return refuse(409, "attempt_finished");
    }
    let prefix = format!("/social-prep/{SESSION}/");
    let path = request.path.strip_prefix(&prefix).unwrap_or_default();
    let row = |(platform, status): &(String, String)| {
        json!({ "platform": platform, "status": status, "detailCode": null, "attempts": 1, "preparedAt": null })
    };
    match (&*request.method, path.split_once('/')) {
        ("GET", None) if path == "status" => {
            let platforms: Vec<_> = state.statuses.iter().map(row).collect();
            accept(json!({
                "ok": true, "sessionId": SESSION, "state": "redeemed",
                "attemptDeadlineAt": "2026-12-24 12:30:00", "platforms": platforms,
            }))
        }
        ("PATCH", Some(("platforms", platform))) => {
            let Some(known) = state.statuses.iter_mut().find(|(it, _)| it == platform) else {
                return refuse(404, "platform_not_in_release");
            };
            let next = body["status"].as_str().unwrap_or_default();
            let allowed = match &*known.1 {
                "pending" => &["pending", "starting", "staging", "failed", "cancelled"][..],
                "staging" => &["staging", "ready", "failed", "cancelled"],
                current => &[current],
            };
            if !allowed.contains(&next) {
                return refuse(422, "invalid_status_transition");
            }
            known.1 = next.to_owned();
            state.details.extend(body["detailCode"].as_str().map(str::to_owned));
            accept(json!({ "ok": true, "sessionId": SESSION, "platform": row(known) }))
        }
        ("GET", Some(("assets", id))) => match state.files.get(&id.parse().unwrap()) {
            Some(file) => (200, file.clone()),
            None => refuse(404, "asset_unavailable"),
        },
        _ => refuse(404, "not_found"),
    }
}

/// `readReleaseLink` and `updateReleaseLink`
fn link(state: &mut State, request: &Received) -> (u16, Vec<u8>) {
    let error = |status, error: Value| {
        (status, json!({ "ok": false, "error": error }).to_string().into_bytes())
    };
    let ready = |(_, status): &(String, String)| matches!(&**status, "ready" | "posted");
    if !state.statuses.iter().any(ready) {
        return (409, refusal("release_link_not_eligible"));
    }
    let mut answer = json!({ "ok": true, "sessionId": SESSION });
    if request.method == "PATCH" {
        let body: Value = serde_json::from_str(&request.body).unwrap_or_default();
        let invalid = |code| {
            let issues = json!([{ "code": code, "severity": "blocking" }]);
            error(422, json!({ "code": "validation_failed", "message": "Refused.", "issues": issues }))
        };
        let fields = body.as_object().map(|it| it.keys().map(String::as_str).collect::<Vec<_>>());
        let text = |name: &str| body[name].is_null() || body[name].is_string();
        let json = request.field("content-type").is_some_and(|it| it.starts_with("application/json"));
        if fields != Some(vec!["expectedReleaseLink", "releaseLink"])
            || !json
            || !text("releaseLink")
            || !text("expectedReleaseLink")
        {
            return invalid("invalid_input");
        }
        let blank = |it: &str| (!it.is_empty()).then(|| it.to_owned());
        let next = body["releaseLink"].as_str().and_then(|it| blank(it.trim()));
        let expected = body["expectedReleaseLink"].as_str().and_then(blank);
        let web = |it: &String| it.starts_with("https://") || it.starts_with("http://");
        if !next.as_ref().is_none_or(web) {
            return invalid("invalid_release_link");
        }
        let changed = state.release_link != next;
        if changed && state.release_link != expected {
            let current = &state.release_link;
            return error(
                409,
                json!({ "code": "release_link_conflict", "message": "Refused.", "currentReleaseLink": current }),
            );
        }
        state.release_link = next;
        answer["changed"] = changed.into();
    }
    answer["releaseLink"] = json!(state.release_link);
    (200, answer.to_string().into_bytes())
}

/// `readPostingConfirmation` and `confirmPlatformPosted`
fn confirmation(state: &mut State, request: &Received, platform: &str) -> (u16, Vec<u8>) {
    if request.method == "POST" && !request.body.is_empty() {
        return (422, refusal("validation_failed"));
    }
    let Some(known) = state.statuses.iter_mut().find(|(it, _)| it == platform) else {
        return (409, refusal("confirmation_target_not_owned"));
    };
    if request.method == "POST" {
        if !matches!(&*known.1, "ready" | "posted") {
            return (409, refusal("platform_not_ready"));
        }
        known.1 = "posted".into();
    }
    let status = known.1.clone();
    let posted = state.statuses.iter().filter(|(_, status)| status == "posted").count();
    let (posted, total) = (posted + state.other_platforms.1, state.statuses.len() + state.other_platforms.0);
    let at = (status == "posted").then_some("2026-12-24 12:10:00");
    let answer = json!({
        "ok": true, "sessionId": SESSION, "platform": platform, "status": status, "postedAt": at,
        "completion": { "postedCount": posted, "totalCount": total, "isComplete": posted == total },
    });
    (200, answer.to_string().into_bytes())
}
