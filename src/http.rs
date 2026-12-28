//! Minimal blocking HTTP(S) client on WinHTTP. Call it from a worker thread
//! (see `platform::wait::background`), never from the UI thread directly.

use crate::platform::wide;
use std::ffi::c_void;
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Networking::WinHttp::*;

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn check(h: *mut c_void, what: &str) -> Result<Handle, String> {
    if h.is_null() {
        Err(format!("{what} failed ({})", describe_error(unsafe { GetLastError() })))
    } else {
        Ok(Handle(h))
    }
}

fn describe_error(code: u32) -> String {
    match code {
        ERROR_WINHTTP_TIMEOUT => "timed out".into(),
        ERROR_WINHTTP_CANNOT_CONNECT => "cannot connect".into(),
        ERROR_WINHTTP_NAME_NOT_RESOLVED => "host not found - offline?".into(),
        ERROR_WINHTTP_CONNECTION_ERROR => "connection reset".into(),
        ERROR_WINHTTP_SECURE_FAILURE => "TLS error".into(),
        c => format!("error {c}"),
    }
}

pub struct Response {
    pub status: u32,
    pub body: String,
    /// Where a redirect that wasn't followed points; empty otherwise.
    location: String,
}

/// Timeouts in ms: (connect, receive). Body is sent as-is (UTF-8 JSON).
pub fn request(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, timeouts: (i32, i32)) -> Result<Response, String> {
    send(method, url, headers, body, timeouts, true)
}

/// Where `url` redirects to, without going there.
pub fn redirect(url: &str, timeouts: (i32, i32)) -> Result<String, String> {
    let r = send("GET", url, &[], None, timeouts, false)?;
    if r.location.is_empty() { Err(format!("{url} doesn't redirect (HTTP {})", r.status)) } else { Ok(r.location) }
}

fn send(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, timeouts: (i32, i32), follow: bool) -> Result<Response, String> {
    unsafe {
        let wurl = wide(url);
        let mut uc: URL_COMPONENTS = std::mem::zeroed();
        uc.dwStructSize = std::mem::size_of::<URL_COMPONENTS>() as u32;
        uc.dwHostNameLength = u32::MAX;
        uc.dwUrlPathLength = u32::MAX;
        uc.dwExtraInfoLength = u32::MAX;
        if WinHttpCrackUrl(wurl.as_ptr(), 0, 0, &mut uc) == 0 {
            return Err(format!("bad URL {url}"));
        }
        let host: Vec<u16> = std::slice::from_raw_parts(uc.lpszHostName, uc.dwHostNameLength as usize).iter().copied().chain([0]).collect();
        // path + query, e.g. "/v1/images:annotate?fields=..."
        let path: Vec<u16> = std::slice::from_raw_parts(uc.lpszUrlPath, (uc.dwUrlPathLength + uc.dwExtraInfoLength) as usize).iter().copied().chain([0]).collect();
        let secure = uc.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;

        let agent = wide("drawer");
        let session = check(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0), "WinHttpOpen")?;
        WinHttpSetTimeouts(session.0, timeouts.0, timeouts.0, timeouts.1, timeouts.1);
        let conn = check(WinHttpConnect(session.0, host.as_ptr(), uc.nPort, 0), "connect")?;
        let verb = wide(method);
        let req = check(
            WinHttpOpenRequest(conn.0, verb.as_ptr(), path.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), if secure { WINHTTP_FLAG_SECURE } else { 0 }),
            "open request",
        )?;
        if !follow {
            let off = WINHTTP_DISABLE_REDIRECTS;
            if WinHttpSetOption(req.0, WINHTTP_OPTION_DISABLE_FEATURE, &off as *const u32 as *const c_void, 4) == 0 {
                return Err(format!("turning redirects off failed ({})", describe_error(GetLastError())));
            }
        }
        let mut hdr = String::new();
        if body.is_some() {
            hdr.push_str("Content-Type: application/json; charset=utf-8\r\n");
        }
        for (k, v) in headers {
            hdr.push_str(&format!("{k}: {v}\r\n"));
        }
        let whdr = wide(&hdr);
        let (bp, bl) = body.map(|b| (b.as_ptr() as *const c_void, b.len() as u32)).unwrap_or((std::ptr::null(), 0));
        if WinHttpSendRequest(req.0, whdr.as_ptr(), u32::MAX, bp, bl, bl, 0) == 0 {
            return Err(format!("request to {} failed ({})", String::from_utf16_lossy(&host[..host.len() - 1]), describe_error(GetLastError())));
        }
        if WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0 {
            return Err(format!("no response from {} ({})", String::from_utf16_lossy(&host[..host.len() - 1]), describe_error(GetLastError())));
        }
        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), &mut status as *mut u32 as *mut c_void, &mut len, std::ptr::null_mut());
        let mut location = String::new();
        if !follow {
            let mut b = [0u16; 2048];
            let mut n = std::mem::size_of_val(&b) as u32; // in bytes; comes back without the final 0
            if WinHttpQueryHeaders(req.0, WINHTTP_QUERY_LOCATION, std::ptr::null(), b.as_mut_ptr().cast(), &mut n, std::ptr::null_mut()) != 0 {
                location = String::from_utf16_lossy(&b[..n as usize / 2]);
            }
        }
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut n = 0u32;
            if WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut n) == 0 {
                return Err(format!("reading response failed ({})", describe_error(GetLastError())));
            }
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
        Ok(Response { status, body: String::from_utf8_lossy(&out).into_owned(), location })
    }
}

/// POSTs JSON and parses a JSON reply. Errors have the status and what it
/// means, never the reply: that can quote the text that was sent.
pub fn post_json(url: &str, headers: &[(&str, &str)], body: &serde_json::Value, receive_timeout_ms: i32) -> Result<serde_json::Value, String> {
    let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let r = request("POST", url, headers, Some(&bytes), (10_000, receive_timeout_ms))?;
    if r.status != 200 {
        return Err(format!("HTTP {}: {}", r.status, describe_status(r.status)));
    }
    serde_json::from_str(&r.body).map_err(|_| "the reply was not valid JSON".into())
}

fn describe_status(status: u32) -> &'static str {
    match status {
        // Google answers 400 to a wrong key.
        400 => "the request was not accepted, often a wrong key or setting",
        401 => "the key was not accepted",
        402 => "there is a billing problem with the account",
        403 => "the key has no access to this",
        404 => "not found, often a wrong model name",
        408 | 504 => "the service took too long",
        413 => "the request was too large",
        429 => "too many requests, or the quota is used up",
        503 | 529 => "the service is overloaded",
        500..=599 => "the service had an error",
        _ => "unexpected reply",
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// A server on this PC that answers one request, and what that was.
    pub fn answer_once(status: &str, body: &str) -> (u16, std::thread::JoinHandle<String>) {
        answer_each(vec![(status.into(), body.into())])
    }

    /// The same for as many requests as there are answers (status and body),
    /// and what the last one was.
    pub fn answer_each(answers: Vec<(String, String)>) -> (u16, std::thread::JoinHandle<String>) {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let mut answers = answers.into_iter().map(|(status, body)| format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()));
        let mut answer = move |reply: String| {
            let (mut s, _) = server.accept().unwrap();
            let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
            loop {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got);
                let whole = text.split_once("\r\n\r\n").is_some_and(|(head, _)| {
                    let length = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse::<usize>().ok());
                    got.len() >= head.len() + 4 + length.unwrap_or(0)
                });
                if whole || n == 0 {
                    break;
                }
            }
            s.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&got).into_owned()
        };
        (port, std::thread::spawn(move || answers.by_ref().map(&mut answer).last().unwrap()))
    }

    fn post(status: &str, body: &str) -> Result<serde_json::Value, String> {
        let (port, _asked) = answer_once(status, body);
        post_json(&format!("http://127.0.0.1:{port}/x"), &[], &serde_json::json!({"text": "hi"}), 10_000)
    }

    #[test]
    fn errors_never_quote_the_reply() {
        assert_eq!(post("401 Unauthorized", r#"{"error":{"message":"SECRET"}}"#), Err("HTTP 401: the key was not accepted".into()));
        assert_eq!(post("418 SECRET", "SECRET"), Err("HTTP 418: unexpected reply".into()));
        assert_eq!(post("200 OK", "SECRET {"), Err("the reply was not valid JSON".into()));
        assert_eq!(post("200 OK", r#"{"a":1}"#), Ok(serde_json::json!({"a": 1})));
    }
}
