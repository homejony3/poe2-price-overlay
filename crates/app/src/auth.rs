use poe2_price_core::app_data_dir;
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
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

pub fn auth_profile_dir() -> PathBuf {
    app_data_dir().join("auth-profile")
}

pub fn clear_auth_profile() {
    let _ = std::fs::remove_dir_all(auth_profile_dir());
}

pub fn classify_poe_page(url: &str, title: &str) -> PageState {
    let u = url.to_ascii_lowercase();
    if !u.contains("pathofexile.com") {
        return PageState::Other;
    }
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
        let domain = c
            .get("domain")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let value = c.get("value").and_then(|v| v.as_str()).unwrap_or_default();
        if name == "POESESSID" && domain.ends_with("pathofexile.com") && value.len() >= 16 {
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
        let k = [buf[offset], buf[offset + 1], buf[offset + 2], buf[offset + 3]];
        offset += 4;
        Some(k)
    } else {
        None
    };
    if buf.len() < offset + payload_len {
        return None;
    }
    let mut data = buf[offset..offset + payload_len].to_vec();
    if let Some(k) = mask_key {
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= k[i & 3];
        }
    }
    Some((opcode, data, offset + payload_len))
}

fn parse_local_ws_url(ws_url: &str) -> Option<(u16, String)> {
    let rest = ws_url.strip_prefix("ws://")?;
    let (host_port, path_part) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let port_str = host_port.rsplit(':').next()?;
    let port = port_str.parse::<u16>().ok()?;
    Some((port, path_part.to_string()))
}

async fn cdp_get_poesessid(ws_url: &str) -> Result<Option<String>, String> {
    let (port, path) =
        parse_local_ws_url(ws_url).ok_or_else(|| format!("Invalid CDP ws URL: {}", ws_url))?;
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

fn kill_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Opens an isolated Edge/Chrome login window to pathofexile.com/login, waits for the user to
/// sign in, captures `POESESSID` over localhost CDP, closes the window, and returns the session ID.
pub async fn run_interactive_login(http: reqwest::Client) -> Result<String, String> {
    let browser = find_browser_exe().ok_or_else(|| {
        "Microsoft Edge or Google Chrome not found. Paste POESESSID manually below.".to_string()
    })?;
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to pick free local port: {}", e))?;
        listener
            .local_addr()
            .map_err(|e| format!("Failed to read local port: {}", e))?
            .port()
    };
    let profile = auth_profile_dir();
    let _ = std::fs::create_dir_all(&profile);

    let mut child = Command::new(&browser)
        .arg("--app=https://www.pathofexile.com/login")
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(format!("--remote-debugging-port={}", port))
        .arg("--window-size=540,780")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-extensions")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to launch browser: {}", e))?;

    let list_url = format!("http://127.0.0.1:{}/json", port);
    let version_url = format!("http://127.0.0.1:{}/json/version", port);
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut guest_sid: Option<String> = None;

    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return Err("Login window closed before sign-in finished.".to_string());
        }
        tokio::time::sleep(Duration::from_millis(800)).await;

        let browser_ws = http
            .get(&version_url)
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .ok()
            .and_then(|r| if r.status().is_success() { Some(r) } else { None });
        let browser_ws_url = match browser_ws {
            Some(r) => r
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v.get("webSocketDebuggerUrl").and_then(|s| s.as_str()).map(String::from)),
            None => None,
        };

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
            let ws_target = browser_ws_url
                .as_deref()
                .or_else(|| t.get("webSocketDebuggerUrl").and_then(|v| v.as_str()));
            let Some(ws_url) = ws_target else {
                continue;
            };

            match classify_poe_page(url, title) {
                PageState::LoginOrChallenge => {
                    if guest_sid.is_none() {
                        if let Ok(Some(sid)) = cdp_get_poesessid(ws_url).await {
                            guest_sid = Some(sid);
                        }
                    }
                }
                PageState::LoggedInPoe => {
                    if let Ok(Some(sid)) = cdp_get_poesessid(ws_url).await {
                        let u = url.to_ascii_lowercase();
                        let clearly_account = u.contains("/my-account")
                            || u.contains("/account/")
                            || u.contains("/trade2");
                        if guest_sid.as_deref() != Some(sid.as_str()) || clearly_account {
                            kill_child(&mut child);
                            return Ok(sid);
                        }
                    }
                }
                PageState::Other => {}
            }
        }
    }

    kill_child(&mut child);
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
            classify_poe_page("https://www.pathofexile.com/my-account", "My Account - Path of Exile"),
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
