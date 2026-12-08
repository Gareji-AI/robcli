//! Read the Roblox session from the resident Chrome over the DevTools protocol,
//! the browser fabcli, sfabcli, mixamocli and spliceclaw share.
//!
//! The resident Chrome runs with `--remote-debugging-port` (default 9223) and its
//! own `--user-data-dir`. robcli lists its tabs at `/json/list`, opens one tab's
//! socket on the same loopback endpoint, and asks it for the
//! https://www.roblox.com/ cookies. Chrome keeps its own cookie encryption: no
//! Chrome file is opened or copied, and nothing is saved.

use std::collections::BTreeSet;
use std::io::Read;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use reqwest::Url;
use reqwest::blocking::{Client, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};
use zeroize::Zeroizing;

use crate::auth::SessionCookie;
use crate::error::AppError;

/// The resident-Chrome port fabcli, sfabcli, mixamocli and spliceclaw share.
pub(crate) const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:9223";
pub(crate) const ENDPOINT_ENV: &str = "ROBCLI_CDP";
/// Opened by `rob auth open` for a manual sign-in.
pub(crate) const SIGN_IN_URL: &str = "https://www.roblox.com/login";
const COOKIE_URL: &str = "https://www.roblox.com/";
const COOKIE_NAME: &str = ".ROBLOSECURITY";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BODY: u64 = 1 << 20;
const MAX_MESSAGES: usize = 256;
const CALL_ID: u64 = 1;

/// A validated loopback DevTools address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    /// As written in a URL: `127.0.0.1`, `localhost`, or `[::1]`.
    host: String,
    port: u16,
}

impl Endpoint {
    /// Accept `http://<loopback>:<port>` with no path, query, or credentials.
    pub fn parse(text: &str) -> Option<Self> {
        let url = Url::parse(text.trim()).ok()?;
        if url.scheme() != "http"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !matches!(url.path(), "" | "/")
        {
            return None;
        }
        let host = url.host_str()?;
        let host = if host.eq_ignore_ascii_case("localhost") {
            "localhost".to_owned()
        } else {
            let ip: IpAddr = host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse()
                .ok()?;
            if !ip.is_loopback() {
                return None;
            }
            match ip {
                IpAddr::V4(ip) => ip.to_string(),
                IpAddr::V6(ip) => format!("[{ip}]"),
            }
        };
        Some(Self {
            host,
            port: url.port_or_known_default()?,
        })
    }

    pub fn url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    fn socket_addrs(&self) -> Vec<SocketAddr> {
        let host = self.host.trim_start_matches('[').trim_end_matches(']');
        (host, self.port)
            .to_socket_addrs()
            .map(|addrs| addrs.filter(|addr| addr.ip().is_loopback()).collect())
            .unwrap_or_default()
    }

    /// TCP only: whether something listens there. No HTTP or DevTools session.
    pub fn listening(&self) -> bool {
        self.socket_addrs()
            .iter()
            .any(|addr| TcpStream::connect_timeout(addr, CONNECT_TIMEOUT).is_ok())
    }
}

/// `ROBCLI_CDP` (a loopback `http://` address), else `http://127.0.0.1:9223`.
pub(crate) fn endpoint(configured: Option<&str>) -> Result<Endpoint, AppError> {
    let text = configured
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(DEFAULT_ENDPOINT);
    Endpoint::parse(text).ok_or_else(|| {
        AppError::new(
            "chrome_endpoint_invalid",
            "ROBCLI_CDP must be a loopback http address such as http://127.0.0.1:9223.",
            "Fix or unset ROBCLI_CDP. No browser or Roblox request was used.",
        )
    })
}

fn unavailable() -> AppError {
    AppError::new(
        "chrome_unavailable",
        "The resident Chrome is not reachable over the DevTools protocol.",
        "Start Chrome with --remote-debugging-port=9223 and its own --user-data-dir (the browser fabcli uses) and sign in there with rob auth open --live, or select Firefox with --browser firefox. Set ROBCLI_CDP for another loopback port. No Roblox request was sent.",
    )
}

fn failed() -> AppError {
    AppError::new(
        "chrome_failed",
        "The resident Chrome did not answer the session request.",
        "Stop. Check that the endpoint is a Chrome DevTools port; do not automatically retry. No Roblox request was sent.",
    )
}

fn no_page() -> AppError {
    AppError::new(
        "chrome_no_page",
        "The resident Chrome has no open tab to ask for the Roblox session.",
        "Open any tab in that Chrome, then rerun once. No Roblox request was sent.",
    )
}

fn http() -> Result<Client, AppError> {
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TIMEOUT)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| unavailable())
}

fn body_json(response: Response) -> Result<Value, AppError> {
    if !response.status().is_success() {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_BODY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failed())?;
    if bytes.len() as u64 > MAX_BODY {
        return Err(failed());
    }
    serde_json::from_slice(&bytes).map_err(|_| failed())
}

#[derive(Deserialize)]
struct ListedPage {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    ws_url: String,
}

fn on_roblox(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| host == "roblox.com" || host.ends_with(".roblox.com"))
}

/// Any page answers for any URL. A roblox.com tab is preferred when one is open.
fn pick_page(pages: &[ListedPage]) -> Option<&ListedPage> {
    let pages: Vec<&ListedPage> = pages
        .iter()
        .filter(|page| page.kind == "page" && !page.ws_url.is_empty())
        .collect();
    pages
        .iter()
        .find(|page| on_roblox(&page.url))
        .or_else(|| pages.first())
        .copied()
}

/// The page socket must stay on the endpoint's own host and port.
fn socket_url(endpoint: &Endpoint, ws_url: &str) -> Option<String> {
    let url = Url::parse(ws_url).ok()?;
    let same_host = url
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case(&endpoint.host));
    (url.scheme() == "ws"
        && same_host
        && url.port_or_known_default() == Some(endpoint.port)
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

fn connect(endpoint: &Endpoint, ws_url: &str) -> Result<WebSocket<TcpStream>, AppError> {
    let stream = endpoint
        .socket_addrs()
        .iter()
        .find_map(|addr| TcpStream::connect_timeout(addr, CONNECT_TIMEOUT).ok())
        .ok_or_else(unavailable)?;
    stream
        .set_read_timeout(Some(TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(TIMEOUT)))
        .map_err(|_| failed())?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_BODY as usize))
        .max_frame_size(Some(MAX_BODY as usize));
    let (socket, _) = tungstenite::client::client_with_config(ws_url, stream, Some(config))
        .map_err(|_| failed())?;
    Ok(socket)
}

/// One `Network.getCookies` call for https://www.roblox.com/. Events are skipped.
fn roblox_cookies(socket: &mut WebSocket<TcpStream>) -> Result<Vec<Value>, AppError> {
    let request = json!({
        "id": CALL_ID,
        "method": "Network.getCookies",
        "params": { "urls": [COOKIE_URL] }
    });
    socket
        .send(Message::text(request.to_string()))
        .map_err(|_| failed())?;
    for _ in 0..MAX_MESSAGES {
        let text = match socket.read().map_err(|_| failed())? {
            Message::Text(text) => text,
            Message::Close(_) => return Err(failed()),
            _ => continue,
        };
        let mut message: Value = serde_json::from_str(text.as_str()).map_err(|_| failed())?;
        if message.get("id").and_then(Value::as_u64) != Some(CALL_ID) {
            continue;
        }
        if message.get("error").is_some() {
            return Err(failed());
        }
        return match message["result"]["cookies"].take() {
            Value::Array(cookies) => Ok(cookies),
            _ => Err(failed()),
        };
    }
    Err(failed())
}

/// The single unexpired, unpartitioned `.ROBLOSECURITY` on roblox.com.
fn pick_cookie(cookies: &[Value], now_seconds: u64) -> Result<Zeroizing<String>, AppError> {
    let mut values = BTreeSet::new();
    for cookie in cookies {
        let text = |key: &str| cookie.get(key).and_then(Value::as_str);
        let partitioned = cookie.get("partitionKey").is_some_and(|key| !key.is_null());
        if text("name") != Some(COOKIE_NAME)
            || !matches!(text("domain"), Some(".roblox.com" | "roblox.com"))
            || text("path") != Some("/")
            || partitioned
        {
            continue;
        }
        let session = cookie
            .get("session")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let expires = cookie
            .get("expires")
            .and_then(Value::as_f64)
            .unwrap_or(-1.0);
        if !session && expires >= 0.0 && expires <= now_seconds as f64 {
            continue;
        }
        if let Some(value) = text("value") {
            values.insert(value.to_owned());
        }
    }
    if values.len() != 1 {
        return Err(AppError::new(
            if values.is_empty() {
                "session_missing"
            } else {
                "session_ambiguous"
            },
            "No unique, unexpired Roblox session was found in the resident Chrome.",
            "Run rob auth open --live and log into your own Roblox account in that Chrome. Partitioned cookies are not selected.",
        ));
    }
    Ok(Zeroizing::new(values.pop_first().unwrap()))
}

/// Pick one tab from `/json/list` and ask it for the Roblox cookies.
pub(crate) fn read_cookie(
    endpoint: &Endpoint,
    now_seconds: u64,
) -> Result<SessionCookie, AppError> {
    let response = http()?
        .get(format!("{}/json/list", endpoint.url()))
        .send()
        .map_err(|_| unavailable())?;
    let pages: Vec<ListedPage> =
        serde_json::from_value(body_json(response)?).map_err(|_| failed())?;
    let page = pick_page(&pages).ok_or_else(no_page)?;
    let ws_url = socket_url(endpoint, &page.ws_url).ok_or_else(failed)?;
    let mut socket = connect(endpoint, &ws_url)?;
    let cookies = roblox_cookies(&mut socket);
    let _ = socket.close(None);
    let value = pick_cookie(&cookies?, now_seconds)?;
    SessionCookie::from_chrome(&value)
}

/// Open the Roblox login page in a new tab of the resident Chrome. Nothing is read.
pub(crate) fn open_sign_in(endpoint: &Endpoint) -> Result<(), AppError> {
    let response = http()?
        .put(format!("{}/json/new?{SIGN_IN_URL}", endpoint.url()))
        .send()
        .map_err(|_| unavailable())?;
    let target = body_json(response)?;
    if target.get("id").and_then(Value::as_str).is_none() {
        return Err(failed());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    const NOW: u64 = 1_000;

    pub(crate) fn cookie(name: &str, domain: &str, value: &str, expires: f64) -> Value {
        json!({
            "name": name,
            "domain": domain,
            "path": "/",
            "value": value,
            "expires": expires,
            "session": expires < 0.0
        })
    }

    fn read_head(stream: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        String::from_utf8_lossy(&head).into_owned()
    }

    fn respond(stream: &mut TcpStream, status: &str, body: &Value) {
        let body = body.to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }

    pub(crate) struct Fake {
        pub cookies: Vec<Value>,
        /// Host and port written into webSocketDebuggerUrl. None uses the fake itself.
        pub ws_host: Option<String>,
        pub pages: bool,
    }

    impl Fake {
        pub fn with(cookies: Vec<Value>) -> Self {
            Self {
                cookies,
                ws_host: None,
                pages: true,
            }
        }
    }

    /// A fake resident Chrome. Request lines and CDP calls are sent back to the test.
    pub(crate) fn serve(fake: Fake) -> (Endpoint, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ws_host = fake.ws_host.unwrap_or_else(|| format!("127.0.0.1:{port}"));
        let (seen, requests) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut peek = [0u8; 16];
                let mut read = 0;
                for _ in 0..200 {
                    read = stream.peek(&mut peek).unwrap_or(0);
                    if read == peek.len() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                if peek[..read].starts_with(b"GET /devtools/") {
                    let mut socket = tungstenite::accept(stream).unwrap();
                    let call = socket.read().unwrap().into_text().unwrap();
                    let _ = seen.send(call.as_str().to_owned());
                    let id = serde_json::from_str::<Value>(call.as_str()).unwrap()["id"].clone();
                    let event = json!({ "method": "Network.dataReceived", "params": {} });
                    socket.send(Message::text(event.to_string())).unwrap();
                    let reply = json!({ "id": id, "result": { "cookies": fake.cookies } });
                    socket.send(Message::text(reply.to_string())).unwrap();
                    let _ = socket.read();
                    continue;
                }
                let head = read_head(&mut stream);
                let line = head.lines().next().unwrap_or_default().to_owned();
                let _ = seen.send(line.clone());
                if line.starts_with("GET /json/list ") {
                    let mut pages = vec![json!({
                        "type": "service_worker",
                        "url": "https://www.roblox.com/sw.js",
                        "webSocketDebuggerUrl": format!("ws://{ws_host}/devtools/page/SW")
                    })];
                    if fake.pages {
                        pages.push(json!({
                            "type": "page",
                            "url": "https://www.fab.com/",
                            "webSocketDebuggerUrl": format!("ws://{ws_host}/devtools/page/FAB")
                        }));
                        pages.push(json!({
                            "type": "page",
                            "url": "https://create.roblox.com/dashboard",
                            "webSocketDebuggerUrl": format!("ws://{ws_host}/devtools/page/ROBLOX")
                        }));
                    }
                    respond(&mut stream, "200 OK", &json!(pages));
                } else if line.starts_with("PUT /json/new?") {
                    respond(&mut stream, "200 OK", &json!({ "id": "NEW" }));
                } else {
                    respond(&mut stream, "404 Not Found", &json!({}));
                }
            }
        });
        let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        (endpoint, requests)
    }

    pub(crate) fn closed_endpoint() -> Endpoint {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap()
    }

    #[test]
    fn endpoint_accepts_loopback_http_only() {
        for good in [
            "http://127.0.0.1:9223",
            "http://127.0.0.1:9223/",
            " http://localhost:9222 ",
            "http://[::1]:9223",
        ] {
            assert!(Endpoint::parse(good).is_some(), "{good}");
        }
        for bad in [
            "https://127.0.0.1:9223",
            "http://192.168.1.10:9223",
            "http://example.com:9223",
            "http://127.0.0.1:9223/json",
            "http://user:pw@127.0.0.1:9223",
            "http://127.0.0.1:9223?x=1",
            "ws://127.0.0.1:9223",
            "127.0.0.1:9223",
        ] {
            assert!(Endpoint::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(endpoint(None).unwrap().url(), DEFAULT_ENDPOINT);
        assert_eq!(endpoint(Some(" ")).unwrap().url(), DEFAULT_ENDPOINT);
        assert_eq!(
            endpoint(Some("http://localhost:9333")).unwrap().url(),
            "http://localhost:9333"
        );
        assert_eq!(
            endpoint(Some("http://10.0.0.5:9223")).unwrap_err().code,
            "chrome_endpoint_invalid"
        );
    }

    #[test]
    fn picks_one_unexpired_unpartitioned_session() {
        let mut partitioned = cookie(COOKIE_NAME, ".roblox.com", "other", 5_000.0);
        partitioned["partitionKey"] = json!({ "topLevelSite": "https://example.com" });
        let cookies = vec![
            cookie(COOKIE_NAME, ".roblox.com", "synthetic-test-only", 5_000.0),
            cookie(COOKIE_NAME, ".roblox.com", "synthetic-test-only", 6_000.0),
            cookie(COOKIE_NAME, ".roblox.com", "expired", 10.0),
            cookie(COOKIE_NAME, ".example.com", "elsewhere", 5_000.0),
            cookie("other", ".roblox.com", "not-selected", 5_000.0),
            partitioned,
        ];
        assert_eq!(
            pick_cookie(&cookies, NOW).unwrap().as_str(),
            "synthetic-test-only"
        );
        let two = vec![
            cookie(COOKIE_NAME, ".roblox.com", "first", 5_000.0),
            cookie(COOKIE_NAME, "roblox.com", "second", -1.0),
        ];
        assert_eq!(
            pick_cookie(&two, NOW).unwrap_err().code,
            "session_ambiguous"
        );
        assert_eq!(
            pick_cookie(&cookies[2..], NOW).unwrap_err().code,
            "session_missing"
        );
    }

    #[test]
    fn asks_a_roblox_tab_for_roblox_cookies_only() {
        let (endpoint, requests) = serve(Fake::with(vec![
            cookie("other", ".roblox.com", "not-selected", 5_000.0),
            cookie(COOKIE_NAME, ".roblox.com", "synthetic-test-only", 5_000.0),
        ]));
        let cookie = read_cookie(&endpoint, NOW).unwrap();
        assert_eq!(
            cookie.header().unwrap(),
            ".ROBLOSECURITY=synthetic-test-only"
        );
        assert!(!format!("{cookie:?}").contains("synthetic-test-only"));
        assert_eq!(requests.recv().unwrap(), "GET /json/list HTTP/1.1");
        let call: Value = serde_json::from_str(&requests.recv().unwrap()).unwrap();
        assert_eq!(call["method"], "Network.getCookies");
        assert_eq!(call["params"]["urls"], json!([COOKIE_URL]));
    }

    #[test]
    fn missing_session_and_missing_page_are_reported() {
        let (endpoint, _requests) = serve(Fake::with(vec![]));
        assert_eq!(
            read_cookie(&endpoint, NOW).unwrap_err().code,
            "session_missing"
        );
        let mut fake = Fake::with(vec![]);
        fake.pages = false;
        let (endpoint, _requests) = serve(fake);
        assert_eq!(
            read_cookie(&endpoint, NOW).unwrap_err().code,
            "chrome_no_page"
        );
    }

    #[test]
    fn refuses_a_socket_off_the_endpoint() {
        let mut fake = Fake::with(vec![]);
        fake.ws_host = Some("evil.example:80".to_owned());
        let (endpoint, _requests) = serve(fake);
        assert_eq!(
            read_cookie(&endpoint, NOW).unwrap_err().code,
            "chrome_failed"
        );
    }

    #[test]
    fn closed_port_is_unavailable() {
        let endpoint = closed_endpoint();
        assert!(!endpoint.listening());
        assert_eq!(
            read_cookie(&endpoint, NOW).unwrap_err().code,
            "chrome_unavailable"
        );
        assert_eq!(
            open_sign_in(&endpoint).unwrap_err().code,
            "chrome_unavailable"
        );
    }

    #[test]
    fn open_uses_json_new_with_the_login_page() {
        let (endpoint, requests) = serve(Fake::with(vec![]));
        open_sign_in(&endpoint).unwrap();
        assert_eq!(
            requests.recv().unwrap(),
            format!("PUT /json/new?{SIGN_IN_URL} HTTP/1.1")
        );
        assert!(endpoint.listening());
    }
}
