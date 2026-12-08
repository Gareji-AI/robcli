//! Read the Roblox session from your everyday Chrome over the DevTools protocol.
//!
//! Chrome 144+ can "Allow remote debugging" at chrome://inspect/#remote-debugging.
//! Chrome then writes its browser socket to `DevToolsActivePort` in the user data
//! directory, serves no `/json` listing, and asks for permission on every
//! connection. robcli reads that file, opens the socket on 127.0.0.1 only,
//! attaches to one open tab, asks it for the https://www.roblox.com/ cookies,
//! and detaches. Chrome keeps its own cookie encryption: no other Chrome file is
//! opened, no cookie database is copied, and nothing is saved.

use std::collections::BTreeSet;
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};
use zeroize::Zeroizing;

use crate::auth::SessionCookie;
use crate::error::AppError;

pub(crate) const ACTIVE_PORT_FILE: &str = "DevToolsActivePort";
const COOKIE_URL: &str = "https://www.roblox.com/";
const COOKIE_NAME: &str = ".ROBLOSECURITY";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Chrome holds the socket while its permission dialog is open.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_MESSAGE: usize = 1 << 20;
const MAX_MESSAGES: usize = 256;

fn unavailable() -> AppError {
    AppError::new(
        "chrome_unavailable",
        "Chrome is not running with remote debugging allowed.",
        "Start Chrome and allow remote debugging at chrome://inspect/#remote-debugging, or select Firefox with --browser firefox. No Roblox request was sent.",
    )
}

fn refused() -> AppError {
    AppError::new(
        "chrome_refused",
        "Chrome did not allow the debugging connection.",
        "Click Allow in Chrome's dialog within 60 seconds; Chrome asks on every connection. No Roblox request was sent.",
    )
}

fn failed() -> AppError {
    AppError::new(
        "chrome_failed",
        "Chrome did not answer the session request.",
        "Stop. Check that remote debugging is allowed in Chrome; do not automatically retry. No Roblox request was sent.",
    )
}

fn no_page() -> AppError {
    AppError::new(
        "chrome_no_page",
        "Chrome has no open tab to ask for the Roblox session.",
        "Open any tab in Chrome, then rerun once. No Roblox request was sent.",
    )
}

/// The browser socket from `DevToolsActivePort`: a port line, then `/devtools/browser/<id>`.
fn active_socket(dir: &Path) -> Result<(SocketAddr, String), AppError> {
    let mut text = String::new();
    std::fs::File::open(dir.join(ACTIVE_PORT_FILE))
        .and_then(|file| file.take(4_096).read_to_string(&mut text))
        .map_err(|_| unavailable())?;
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let port = lines
        .next()
        .and_then(|line| line.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .ok_or_else(failed)?;
    let path = lines
        .next()
        .filter(|path| {
            path.len() <= 200
                && path.strip_prefix("/devtools/browser/").is_some_and(|id| {
                    !id.is_empty()
                        && id
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                })
        })
        .ok_or_else(failed)?;
    Ok((
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        format!("ws://127.0.0.1:{port}{path}"),
    ))
}

/// One browser websocket. Calls are answered by id; events in between are skipped.
struct Cdp {
    socket: WebSocket<TcpStream>,
    next_id: u64,
}

impl Cdp {
    fn open(dir: &Path) -> Result<Self, AppError> {
        let (addr, ws_url) = active_socket(dir)?;
        // A stale file after Chrome exits points at a closed port.
        let stream =
            TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|_| unavailable())?;
        stream
            .set_read_timeout(Some(PROMPT_TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(WRITE_TIMEOUT)))
            .map_err(|_| failed())?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let (socket, _) =
            tungstenite::client::client_with_config(ws_url.as_str(), stream, Some(config))
                .map_err(|_| refused())?;
        Ok(Self { socket, next_id: 0 })
    }

    /// Send one command, optionally to an attached session, and return its `result`.
    fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, AppError> {
        self.next_id += 1;
        let id = self.next_id;
        let mut request = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            request["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::text(request.to_string()))
            .map_err(|_| failed())?;
        for _ in 0..MAX_MESSAGES {
            let text = match self.socket.read().map_err(|_| failed())? {
                Message::Text(text) => text,
                Message::Close(_) => return Err(failed()),
                _ => continue,
            };
            let mut message: Value = serde_json::from_str(text.as_str()).map_err(|_| failed())?;
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if message.get("error").is_some() {
                return Err(failed());
            }
            return Ok(message["result"].take());
        }
        Err(failed())
    }
}

impl Drop for Cdp {
    fn drop(&mut self) {
        let _ = self.socket.close(None);
    }
}

#[derive(Deserialize)]
struct TargetInfo {
    #[serde(rename = "targetId")]
    id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: String,
}

fn on_roblox(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| host == "roblox.com" || host.ends_with(".roblox.com"))
}

/// Any page answers for any URL. A roblox.com tab is preferred when one is open.
fn pick_page(targets: &[TargetInfo]) -> Option<&TargetInfo> {
    let pages: Vec<&TargetInfo> = targets
        .iter()
        .filter(|target| target.kind == "page")
        .collect();
    pages
        .iter()
        .find(|page| on_roblox(&page.url))
        .or_else(|| pages.first())
        .copied()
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
            "No unique, unexpired Roblox session was found in Chrome.",
            "Log into your own Roblox account in Chrome. Partitioned cookies are not selected.",
        ));
    }
    Ok(Zeroizing::new(values.pop_first().unwrap()))
}

/// Attach to one tab through the browser socket, ask it, then detach.
pub(crate) fn read_cookie(dir: &Path, now_seconds: u64) -> Result<SessionCookie, AppError> {
    let mut cdp = Cdp::open(dir)?;
    let mut targets = cdp.call(None, "Target.getTargets", json!({}))?;
    let targets: Vec<TargetInfo> =
        serde_json::from_value(targets["targetInfos"].take()).map_err(|_| failed())?;
    let page = pick_page(&targets).ok_or_else(no_page)?;
    let attached = cdp.call(
        None,
        "Target.attachToTarget",
        json!({ "targetId": page.id, "flatten": true }),
    )?;
    let session = attached
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(failed)?
        .to_owned();
    let cookies = cdp.call(
        Some(&session),
        "Network.getCookies",
        json!({ "urls": [COOKIE_URL] }),
    );
    let _ = cdp.call(
        None,
        "Target.detachFromTarget",
        json!({ "sessionId": session }),
    );
    let mut cookies = cookies?;
    let Value::Array(cookies) = cookies["cookies"].take() else {
        return Err(failed());
    };
    let value = pick_cookie(&cookies, now_seconds)?;
    SessionCookie::from_chrome(&value)
}

/// For `doctor`: whether Chrome has written `DevToolsActivePort`. No socket is opened.
pub(crate) fn active_port_present(dir: &Path) -> bool {
    dir.join(ACTIVE_PORT_FILE).is_file()
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    const NOW: u64 = 1_000;
    const BROWSER_PATH: &str = "/devtools/browser/0a1b-2c3d";

    fn cookie(name: &str, domain: &str, value: &str, expires: f64) -> Value {
        json!({
            "name": name,
            "domain": domain,
            "path": "/",
            "value": value,
            "expires": expires,
            "session": expires < 0.0
        })
    }

    fn read_head(stream: &mut TcpStream) {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
    }

    /// A fake everyday Chrome: one browser socket, found through DevToolsActivePort.
    /// `refuse` answers the handshake with 403, as when the permission dialog is denied.
    fn serve(cookies: Vec<Value>, refuse: bool) -> (tempfile::TempDir, mpsc::Receiver<Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(ACTIVE_PORT_FILE),
            format!(
                "{}\n{BROWSER_PATH}\n",
                listener.local_addr().unwrap().port()
            ),
        )
        .unwrap();
        let (seen, calls) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                if refuse {
                    read_head(&mut stream);
                    let _ = stream.write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                }
                let mut socket = tungstenite::accept(stream).unwrap();
                while let Ok(Message::Text(text)) = socket.read() {
                    let call: Value = serde_json::from_str(text.as_str()).unwrap();
                    let _ = seen.send(call.clone());
                    let session = call.get("sessionId").and_then(Value::as_str);
                    let result = match (call["method"].as_str().unwrap(), session) {
                        ("Target.getTargets", None) => json!({ "targetInfos": [
                            { "targetId": "SW", "type": "service_worker", "url": "https://www.roblox.com/sw.js" },
                            { "targetId": "MAIL", "type": "page", "url": "https://mail.example.com/" },
                            { "targetId": "ROBLOX", "type": "page", "url": "https://create.roblox.com/dashboard" }
                        ] }),
                        ("Target.attachToTarget", None) => json!({ "sessionId": "S1" }),
                        ("Network.getCookies", Some("S1")) => json!({ "cookies": cookies }),
                        ("Target.detachFromTarget", None) => json!({}),
                        _ => {
                            let error = json!({ "id": call["id"], "error": { "code": -32601 } });
                            socket.send(Message::text(error.to_string())).unwrap();
                            continue;
                        }
                    };
                    let event = json!({ "method": "Target.targetInfoChanged", "params": {} });
                    socket.send(Message::text(event.to_string())).unwrap();
                    let reply = json!({ "id": call["id"], "result": result });
                    socket.send(Message::text(reply.to_string())).unwrap();
                }
            }
        });
        (dir, calls)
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
    fn attaches_to_a_roblox_tab_asks_for_roblox_cookies_and_detaches() {
        let (dir, calls) = serve(
            vec![
                cookie("other", ".roblox.com", "not-selected", 5_000.0),
                cookie(COOKIE_NAME, ".roblox.com", "synthetic-test-only", 5_000.0),
            ],
            false,
        );
        let cookie = read_cookie(dir.path(), NOW).unwrap();
        assert_eq!(
            cookie.header().unwrap(),
            ".ROBLOSECURITY=synthetic-test-only"
        );
        assert!(!format!("{cookie:?}").contains("synthetic-test-only"));
        let calls: Vec<Value> = calls.try_iter().collect();
        let methods: Vec<&str> = calls
            .iter()
            .map(|call| call["method"].as_str().unwrap())
            .collect();
        assert_eq!(
            methods,
            [
                "Target.getTargets",
                "Target.attachToTarget",
                "Network.getCookies",
                "Target.detachFromTarget"
            ]
        );
        assert_eq!(calls[1]["params"]["targetId"], "ROBLOX");
        assert_eq!(calls[2]["sessionId"], "S1");
        assert_eq!(calls[2]["params"]["urls"], json!([COOKIE_URL]));
    }

    #[test]
    fn missing_session_in_chrome_is_reported() {
        let (dir, _calls) = serve(vec![], false);
        assert_eq!(
            read_cookie(dir.path(), NOW).unwrap_err().code,
            "session_missing"
        );
    }

    #[test]
    fn denied_dialog_is_refused() {
        let (dir, _calls) = serve(vec![], true);
        assert_eq!(
            read_cookie(dir.path(), NOW).unwrap_err().code,
            "chrome_refused"
        );
    }

    #[test]
    fn missing_or_stale_active_port_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!active_port_present(dir.path()));
        assert_eq!(
            read_cookie(dir.path(), NOW).unwrap_err().code,
            "chrome_unavailable"
        );
        let closed = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        std::fs::write(
            dir.path().join(ACTIVE_PORT_FILE),
            format!("{closed}\n{BROWSER_PATH}\n"),
        )
        .unwrap();
        assert!(active_port_present(dir.path()));
        assert_eq!(
            read_cookie(dir.path(), NOW).unwrap_err().code,
            "chrome_unavailable"
        );
    }

    #[test]
    fn malformed_active_port_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        for bad in [
            "9223\n/devtools/page/x",
            "0\n/devtools/browser/x",
            "9223\n/devtools/browser/../x",
            "9223",
            "not-a-port\n/devtools/browser/x",
        ] {
            std::fs::write(dir.path().join(ACTIVE_PORT_FILE), bad).unwrap();
            assert_eq!(
                read_cookie(dir.path(), NOW).unwrap_err().code,
                "chrome_failed",
                "{bad}"
            );
        }
    }
}
