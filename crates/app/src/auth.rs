use crate::config::{account_data_dir, valid_session};
use reqwest::Url;
use serde_json::Value;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageState {
    Other,
    LoginOrChallenge,
    LoggedInPoe,
}

pub fn find_browser_exe() -> Option<PathBuf> {
    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
        PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
    ];
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(&local)
                .join("Microsoft")
                .join("Edge")
                .join("Application")
                .join("msedge.exe"),
        );
    }
    candidates.push(PathBuf::from(
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    ));
    candidates.push(PathBuf::from(
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ));
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(&local)
                .join("Google")
                .join("Chrome")
                .join("Application")
                .join("chrome.exe"),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub fn clear_auth_profile() -> io::Result<()> {
    if let Some(dir) = account_data_dir() {
        remove_profile(&dir.join("auth-profile"))?;
    }
    // Previous versions could create a browser profile under the working directory.
    remove_profile(Path::new("poe2-price-overlay-data/auth-profile"))
}

fn remove_profile(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

struct LoginBrowser {
    profile: PathBuf,
    child: Option<Child>,
}

impl LoginBrowser {
    fn new() -> Result<Self, String> {
        static PROFILE_ID: AtomicU64 = AtomicU64::new(0);
        let dir = account_data_dir()
            .ok_or("The Windows AppData folder is unavailable.")?
            .join("auth-profiles");
        fs::create_dir_all(&dir).map_err(|_| "Could not create the login profile folder.")?;
        loop {
            let id = PROFILE_ID.fetch_add(1, Ordering::Relaxed);
            let profile = dir.join(format!("{}-{id}", std::process::id()));
            match fs::create_dir(&profile) {
                Ok(()) => {
                    return Ok(Self {
                        profile,
                        child: None,
                    })
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err("Could not create a temporary login profile.".to_string()),
            }
        }
    }
}

impl Drop for LoginBrowser {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = remove_profile(&self.profile);
    }
}

fn is_poe_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("pathofexile.com") || host.eq_ignore_ascii_case("www.pathofexile.com")
}

pub fn classify_poe_page(url: &str, title: &str) -> PageState {
    let Ok(url) = Url::parse(url) else {
        return PageState::Other;
    };
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !url.host_str().is_some_and(is_poe_host)
    {
        return PageState::Other;
    }
    let u = url.path().to_ascii_lowercase();
    let t = title.to_ascii_lowercase();
    if u.contains("/login")
        || u.contains("/oauth")
        || u.contains("/register")
        || t.contains("log in")
        || t.contains("sign in")
        || t.contains("just a moment")
    {
        return PageState::LoginOrChallenge;
    }
    PageState::LoggedInPoe
}

pub fn extract_poesessid_from_cdp_json(resp: &Value) -> Option<String> {
    let cookies = resp.pointer("/result/cookies")?.as_array()?;
    for c in cookies {
        let name = c.get("name").and_then(|v| v.as_str()).unwrap_or_default();
        let domain = c.get("domain").and_then(|v| v.as_str()).unwrap_or_default();
        let value = c.get("value").and_then(|v| v.as_str()).unwrap_or_default();
        if name == "POESESSID"
            && is_poe_host(domain.strip_prefix('.').unwrap_or(domain))
            && valid_session(value)
        {
            return Some(value.to_string());
        }
    }
    None
}

fn encode_client_text_frame(payload: &[u8]) -> Vec<u8> {
    let mask: [u8; 4] = [0x37, 0xFA, 0x21, 0x3D];
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x81); // FIN + text opcode
    let len = payload.len();
    if len <= 125 {
        frame.push(0x80 | (len as u8));
    } else if len <= 65535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i & 3]);
    }
    frame
}

fn decode_server_frame(buf: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
    if buf.len() < 2 {
        return None;
    }
    let opcode = buf[0] & 0x0F;
    let masked = (buf[1] & 0x80) != 0;
    let mut offset = 2usize;
    let payload_len: usize = match buf[1] & 0x7F {
        n @ 0..=125 => n as usize,
        126 => {
            if buf.len() < 4 {
                return None;
            }
            offset = 4;
            u16::from_be_bytes([buf[2], buf[3]]) as usize
        }
        127 => {
            if buf.len() < 10 {
                return None;
            }
            offset = 10;
            u64::from_be_bytes([
                buf[2], buf[3], buf[4], buf[5], buf[6], buf[7], buf[8], buf[9],
            ]) as usize
        }
        _ => unreachable!(),
    };
    let mask_key = if masked {
        if buf.len() < offset + 4 {
            return None;
        }
        let k = [
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ];
        offset += 4;
        Some(k)
    } else {
        None
    };
    let end = offset.checked_add(payload_len)?;
    if buf.len() < end {
        return None;
    }
    let mut data = buf[offset..end].to_vec();
    if let Some(k) = mask_key {
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= k[i & 3];
        }
    }
    Some((opcode, data, end))
}

fn parse_local_ws_url(ws_url: &str, port: u16) -> Option<String> {
    let url = Url::parse(ws_url).ok()?;
    (url.scheme() == "ws"
        && url.host_str() == Some("127.0.0.1")
        && url.port_or_known_default() == Some(port)
        && url.username().is_empty()
        && url.password().is_none()
        && url.path().starts_with("/devtools/")
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| url.path().to_string())
}

async fn cdp_get_poesessid(ws_url: &str, port: u16) -> Result<Option<String>, String> {
    let path = parse_local_ws_url(ws_url, port).ok_or("Invalid login debugging endpoint.")?;
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| e.to_string())?;
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        path, port
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| e.to_string())?;

    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut tmp))
            .await
            .map_err(|_| "CDP handshake timed out".to_string())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("CDP closed connection during handshake".to_string());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let hdr = String::from_utf8_lossy(&buf[..header_end]);
    if !hdr.starts_with("HTTP/1.1 101") && !hdr.starts_with("HTTP/1.0 101") {
        return Err("CDP WebSocket upgrade rejected".to_string());
    }
    buf.drain(..header_end);

    let cmd = br#"{"id":1,"method":"Storage.getCookies"}"#;
    stream
        .write_all(&encode_client_text_frame(cmd))
        .await
        .map_err(|e| e.to_string())?;

    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        while let Some((opcode, payload, consumed)) = decode_server_frame(&buf) {
            buf.drain(..consumed);
            if opcode == 0x8 {
                return Ok(None);
            }
            if opcode == 0x1 {
                if let Ok(v) = serde_json::from_slice::<Value>(&payload) {
                    if v.get("id").and_then(|x| x.as_u64()) == Some(1) {
                        return Ok(extract_poesessid_from_cdp_json(&v));
                    }
                }
            }
        }
        let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut tmp))
            .await
            .map_err(|_| "CDP read timed out".to_string())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Ok(None)
}

/// Opens an isolated Edge/Chrome login window to pathofexile.com/login, waits for the user to
/// sign in, captures `POESESSID` over localhost CDP, closes the window, and returns the session ID.
pub async fn run_interactive_login() -> Result<String, String> {
    let browser = find_browser_exe().ok_or_else(|| {
        "Microsoft Edge or Google Chrome not found. Paste POESESSID manually below.".to_string()
    })?;
    clear_auth_profile().map_err(|_| "Could not remove the previous browser login profile.")?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Could not initialize browser login.")?;
    let mut login = LoginBrowser::new()?;
    let child = Command::new(&browser)
        .arg("--app=https://www.pathofexile.com/login")
        .arg(format!("--user-data-dir={}", login.profile.display()))
        .arg("--remote-debugging-address=127.0.0.1")
        .arg("--remote-debugging-port=0")
        .arg("--window-size=540,780")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-extensions")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to launch browser: {}", e))?;

    login.child = Some(child);

    let deadline = Instant::now() + Duration::from_secs(300);
    let mut guest_sid: Option<String> = None;
    let active_port_file = login.profile.join("DevToolsActivePort");

    while Instant::now() < deadline {
        if login
            .child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))))
        {
            return Err("Login window closed before sign-in finished.".to_string());
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
        let Ok(endpoint) = fs::read_to_string(&active_port_file) else {
            continue;
        };
        let mut lines = endpoint.lines();
        let Some(port) = lines.next().and_then(|line| line.parse::<u16>().ok()) else {
            continue;
        };
        let Some(path) = lines.next() else {
            continue;
        };
        let ws_url = format!("ws://127.0.0.1:{port}{path}");
        let list_url = format!("http://127.0.0.1:{port}/json");

        let Ok(resp) = http
            .get(&list_url)
            .timeout(Duration::from_secs(2))
            .send()
            .await
        else {
            continue;
        };
        let Ok(targets) = resp.json::<Vec<Value>>().await else {
            continue;
        };

        for t in &targets {
            if t.get("type").and_then(|v| v.as_str()) != Some("page") {
                continue;
            }
            let url = t.get("url").and_then(|v| v.as_str()).unwrap_or_default();
            let title = t.get("title").and_then(|v| v.as_str()).unwrap_or_default();
            match classify_poe_page(url, title) {
                PageState::LoginOrChallenge => {
                    if guest_sid.is_none() {
                        if let Ok(Some(sid)) = cdp_get_poesessid(&ws_url, port).await {
                            guest_sid = Some(sid);
                        }
                    }
                }
                PageState::LoggedInPoe => {
                    if let Ok(Some(sid)) = cdp_get_poesessid(&ws_url, port).await {
                        if guest_sid.as_deref() != Some(sid.as_str()) {
                            return Ok(sid);
                        }
                    }
                }
                PageState::Other => {}
            }
        }
    }
    Err("Login timed out after 5 minutes.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_poe_page_distinguishes_login_challenge_and_account() {
        assert_eq!(
            classify_poe_page("https://example.com/", "Home"),
            PageState::Other
        );
        assert_eq!(
            classify_poe_page("https://www.pathofexile.com/login", "Path of Exile"),
            PageState::LoginOrChallenge
        );
        assert_eq!(
            classify_poe_page("https://www.pathofexile.com/my-account", "Just a moment..."),
            PageState::LoginOrChallenge
        );
        assert_eq!(
            classify_poe_page(
                "https://www.pathofexile.com/my-account",
                "My Account - Path of Exile"
            ),
            PageState::LoggedInPoe
        );
        assert_eq!(
            classify_poe_page("https://www.pathofexile.com/trade2/search/poe2", "Trade"),
            PageState::LoggedInPoe
        );
    }

    #[test]
    fn extract_poesessid_filters_domain_and_length() {
        let j = serde_json::json!({
            "id": 1,
            "result": {
                "cookies": [
                    { "name": "other", "domain": ".pathofexile.com", "value": "1234567890abcdef1234" },
                    { "name": "POESESSID", "domain": ".evil.com", "value": "1234567890abcdef1234" },
                    { "name": "POESESSID", "domain": "notpathofexile.com", "value": "1234567890abcdef1234" },
                    { "name": "POESESSID", "domain": ".pathofexile.com.example.org", "value": "1234567890abcdef1234" },
                    { "name": "POESESSID", "domain": ".PATHOFEXILE.COM", "value": "abcdef01234567; broken" },
                    { "name": "POESESSID", "domain": ".pathofexile.com", "value": "short" },
                    { "name": "POESESSID", "domain": ".pathofexile.com", "value": "abcdef0123456789abcdef01" }
                ]
            }
        });
        assert_eq!(
            extract_poesessid_from_cdp_json(&j).as_deref(),
            Some("abcdef0123456789abcdef01")
        );
    }

    #[test]
    fn login_rejects_lookalike_urls_and_untrusted_debugging_endpoints() {
        for url in [
            "https://notpathofexile.com/login",
            "https://www.pathofexile.com.example.org/login",
            "https://example.org/pathofexile.com",
            "https://www.pathofexile.com@example.org/",
            "https://example.org@www.pathofexile.com/",
            "http://www.pathofexile.com/",
            "https://www.pathofexile.com:1234/",
        ] {
            assert_eq!(classify_poe_page(url, "Account"), PageState::Other);
        }
        assert_eq!(
            parse_local_ws_url("ws://127.0.0.1:1234/devtools/browser/test", 1234).as_deref(),
            Some("/devtools/browser/test")
        );
        assert!(parse_local_ws_url("ws://example.org:1234/devtools/browser/test", 1234).is_none());
        assert!(parse_local_ws_url("ws://127.0.0.1:5678/devtools/browser/test", 1234).is_none());
    }

    #[test]
    fn ws_frame_encode_and_decode_round_trip() {
        let msg = br#"{"id":1,"method":"Storage.getCookies"}"#;
        let encoded = encode_client_text_frame(msg);
        let (op, decoded, consumed) = decode_server_frame(&encoded).expect("decode masked frame");
        assert_eq!(op, 0x1);
        assert_eq!(decoded, msg);
        assert_eq!(consumed, encoded.len());

        // Unmasked server frame with 16-bit extended length (> 125 bytes).
        let big = vec![b'a'; 200];
        let mut srv = vec![0x81, 126, 0, 200];
        srv.extend_from_slice(&big);
        let (op2, decoded2, consumed2) = decode_server_frame(&srv).expect("decode 16-bit frame");
        assert_eq!(op2, 0x1);
        assert_eq!(decoded2, big);
        assert_eq!(consumed2, srv.len());
    }
}
