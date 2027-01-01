//! Minimal zero-dependency HTTP/1.1 loopback client and RFC 8259 JSON codec.
//!
//! Kept deliberately small and strict so `http-adapter` adds zero external
//! dependencies and never introduces `unsafe` code or non-loopback egress.

use std::collections::BTreeMap;
#[cfg(feature = "http-adapter")]
use std::io::{Read, Write};
#[cfg(feature = "http-adapter")]
use std::net::{TcpStream, ToSocketAddrs};
#[cfg(feature = "http-adapter")]
use std::time::Duration;

#[cfg(feature = "http-adapter")]
use crate::service::ServiceError;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum JsonValue {
    Null,
    Bool(bool),
    UInt(u64),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    #[cfg(feature = "http-adapter")]
    pub(crate) fn as_i64(&self) -> Option<i64> {
        match self {
            Self::UInt(n) => i64::try_from(*n).ok(),
            Self::Number(n)
                if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 =>
            {
                Some(*n as i64)
            }
            _ => None,
        }
    }

    #[cfg(feature = "http-adapter")]
    pub(crate) fn as_u64(&self) -> Option<u64> {
        match self {
            Self::UInt(n) => Some(*n),
            Self::Number(n) if *n >= 0.0 && n.fract() == 0.0 && *n <= u64::MAX as f64 => {
                Some(*n as u64)
            }
            _ => None,
        }
    }

    pub(crate) fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            Self::Object(map) => map.get(key),
            _ => None,
        }
    }

    pub(crate) fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Self::as_str)
    }

    pub(crate) fn as_object(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    #[cfg(feature = "http-adapter")]
    pub(crate) fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    #[cfg(feature = "http-adapter")]
    fn write_to(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::UInt(n) => out.push_str(&format!("{n}")),
            Self::Number(n) => {
                if n.is_finite() {
                    if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 {
                        out.push_str(&format!("{}", *n as i64));
                    } else {
                        out.push_str(&format!("{n}"));
                    }
                } else {
                    out.push_str("null");
                }
            }
            Self::String(s) => write_json_string(s, out),
            Self::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_to(out);
                }
                out.push(']');
            }
            Self::Object(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_string(k, out);
                    out.push(':');
                    v.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

#[cfg(feature = "http-adapter")]
fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

const MAX_JSON_DEPTH: usize = 64;

pub(crate) fn parse_json(input: &str) -> Result<JsonValue, String> {
    let mut parser = JsonParser::new(input);
    parser.skip_ws();
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing bytes at offset {}", parser.pos));
    }
    Ok(value)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(format!(
                "JSON nesting depth exceeded maximum of {MAX_JSON_DEPTH}"
            ));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'n') => {
                self.expect_bytes(b"null")?;
                Ok(JsonValue::Null)
            }
            Some(b't') => {
                self.expect_bytes(b"true")?;
                Ok(JsonValue::Bool(true))
            }
            Some(b'f') => {
                self.expect_bytes(b"false")?;
                Ok(JsonValue::Bool(false))
            }
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(other) => Err(format!(
                "unexpected byte 0x{other:02x} at offset {}",
                self.pos
            )),
            None => Err("unexpected end of JSON input".into()),
        }
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<(), String> {
        let end = self.pos.saturating_add(expected.len());
        if self.bytes.get(self.pos..end) == Some(expected) {
            self.pos = end;
            Ok(())
        } else {
            Err(format!("invalid literal at offset {}", self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.next() != Some(b'"') {
            return Err(format!("expected '\"' at offset {}", self.pos));
        }
        let mut out = String::new();
        while let Some(b) = self.next() {
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self
                        .next()
                        .ok_or_else(|| "unterminated string escape".to_string())?;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex_u16()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                self.expect_bytes(b"\\u")?;
                                let low = self.parse_hex_u16()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err("invalid UTF-16 low surrogate".into());
                                }
                                let combined = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                let ch = char::from_u32(combined)
                                    .ok_or_else(|| "invalid unicode scalar".to_string())?;
                                out.push(ch);
                            } else {
                                let ch = char::from_u32(code as u32)
                                    .ok_or_else(|| "invalid unicode escape".to_string())?;
                                out.push(ch);
                            }
                        }
                        other => return Err(format!("unknown escape byte 0x{other:02x}")),
                    }
                }
                c if c < 0x80 => out.push(c as char),
                lead => {
                    let start = self.pos - 1;
                    let width = if lead & 0xE0 == 0xC0 {
                        2
                    } else if lead & 0xF0 == 0xE0 {
                        3
                    } else if lead & 0xF8 == 0xF0 {
                        4
                    } else {
                        return Err(format!("invalid UTF-8 lead byte at offset {start}"));
                    };
                    let end = start + width;
                    let slice = self
                        .bytes
                        .get(start..end)
                        .ok_or_else(|| "truncated UTF-8 sequence".to_string())?;
                    let s = std::str::from_utf8(slice)
                        .map_err(|_| "invalid UTF-8 sequence".to_string())?;
                    out.push_str(s);
                    self.pos = end;
                }
            }
        }
        Err("unterminated JSON string".into())
    }

    fn parse_hex_u16(&mut self) -> Result<u16, String> {
        let mut val: u16 = 0;
        for _ in 0..4 {
            let digit = self
                .next()
                .ok_or_else(|| "truncated unicode escape".to_string())?;
            let nibble = match digit {
                b'0'..=b'9' => (digit - b'0') as u16,
                b'a'..=b'f' => (digit - b'a' + 10) as u16,
                b'A'..=b'F' => (digit - b'A' + 10) as u16,
                _ => return Err("invalid hex digit in unicode escape".into()),
            };
            val = (val << 4) | nibble;
        }
        Ok(val)
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.depth += 1;
        let result = (|| {
            self.next();
            self.skip_ws();
            let mut items = Vec::new();
            if self.peek() == Some(b']') {
                self.next();
                return Ok(JsonValue::Array(items));
            }
            loop {
                items.push(self.parse_value()?);
                self.skip_ws();
                match self.next() {
                    Some(b',') => continue,
                    Some(b']') => return Ok(JsonValue::Array(items)),
                    _ => return Err(format!("expected ',' or ']' at offset {}", self.pos)),
                }
            }
        })();
        self.depth -= 1;
        result
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.depth += 1;
        let result = (|| {
            self.next();
            self.skip_ws();
            let mut map = BTreeMap::new();
            if self.peek() == Some(b'}') {
                self.next();
                return Ok(JsonValue::Object(map));
            }
            loop {
                self.skip_ws();
                let key = self.parse_string()?;
                self.skip_ws();
                if self.next() != Some(b':') {
                    return Err(format!("expected ':' at offset {}", self.pos));
                }
                let value = self.parse_value()?;
                map.insert(key, value);
                self.skip_ws();
                match self.next() {
                    Some(b',') => continue,
                    Some(b'}') => return Ok(JsonValue::Object(map)),
                    _ => return Err(format!("expected ',' or '}}' at offset {}", self.pos)),
                }
            }
        })();
        self.depth -= 1;
        result
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.next();
        }
        while matches!(
            self.peek(),
            Some(b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
        ) {
            self.next();
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number encoding".to_string())?;
        if !raw.bytes().any(|b| matches!(b, b'-' | b'.' | b'e' | b'E'))
            && let Ok(unsigned) = raw.parse::<u64>()
        {
            return Ok(JsonValue::UInt(unsigned));
        }
        let number = raw
            .parse::<f64>()
            .map_err(|_| format!("invalid JSON number `{raw}`"))?;
        Ok(JsonValue::Number(number))
    }
}

#[cfg(feature = "http-adapter")]
#[derive(Clone, Debug)]
pub(crate) struct LoopbackEndpoint {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) host_header: String,
    pub(crate) base_path: String,
}

#[cfg(feature = "http-adapter")]
impl LoopbackEndpoint {
    pub(crate) fn parse(base_url: &str) -> Result<Self, ServiceError> {
        let trimmed = base_url.trim().trim_end_matches('/');
        let rest = trimmed
            .strip_prefix("http://")
            .ok_or_else(|| ServiceError::Transport {
                reason: "base_url must use http:// scheme for isolated loopback adapter".into(),
            })?;

        let (authority, base_path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], rest[idx..].to_string()),
            None => (rest, String::new()),
        };

        let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
            let close = after_open
                .find(']')
                .ok_or_else(|| ServiceError::Transport {
                    reason: "invalid IPv6 literal in base_url".into(),
                })?;
            let host = &after_open[..close];
            let port_part = &after_open[close + 1..];
            let port = parse_port(port_part)?;
            (host.to_string(), port)
        } else if let Some((host, port_str)) = authority.rsplit_once(':') {
            let port = port_str
                .parse::<u16>()
                .map_err(|_| ServiceError::Transport {
                    reason: format!("invalid port `{port_str}` in base_url"),
                })?;
            (host.to_string(), port)
        } else {
            (authority.to_string(), 80)
        };

        let is_loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1");
        if !is_loopback {
            return Err(ServiceError::Transport {
                reason: format!(
                    "host `{host}` is not allowed; loopback adapter accepts only 127.0.0.1, localhost, or [::1]"
                ),
            });
        }
        validate_request_target("base_path", &base_path)?;

        let host_header = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };

        Ok(Self {
            host,
            port,
            host_header,
            base_path,
        })
    }
}

#[cfg(feature = "http-adapter")]
fn parse_port(port_part: &str) -> Result<u16, ServiceError> {
    if port_part.is_empty() {
        return Ok(80);
    }
    let raw = port_part
        .strip_prefix(':')
        .ok_or_else(|| ServiceError::Transport {
            reason: "invalid authority syntax in base_url".into(),
        })?;
    raw.parse::<u16>().map_err(|_| ServiceError::Transport {
        reason: format!("invalid port `{raw}` in base_url"),
    })
}

#[cfg(feature = "http-adapter")]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
}

#[cfg(feature = "http-adapter")]
pub(crate) fn validate_header_value(field: &'static str, value: &str) -> Result<(), ServiceError> {
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ServiceError::Transport {
            reason: format!("field `{field}` contains disallowed control characters"),
        });
    }
    Ok(())
}

#[cfg(feature = "http-adapter")]
pub(crate) fn validate_request_target(
    field: &'static str,
    value: &str,
) -> Result<(), ServiceError> {
    if value.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(ServiceError::Transport {
            reason: format!("field `{field}` contains disallowed whitespace or control characters"),
        });
    }
    Ok(())
}

#[cfg(feature = "http-adapter")]
pub(crate) fn send_request(
    endpoint: &LoopbackEndpoint,
    method: &str,
    path_and_query: &str,
    bearer_token: &str,
    idempotency_key: Option<&str>,
    json_body: Option<&str>,
    timeout: Duration,
) -> Result<HttpResponse, ServiceError> {
    validate_request_target("method", method)?;
    let full_path = format!("{}{}", endpoint.base_path, path_and_query);
    validate_request_target("request_target", &full_path)?;
    validate_header_value("bearer_token", bearer_token)?;
    if let Some(key) = idempotency_key {
        validate_header_value("idempotency_key", key)?;
    }

    let addrs: Vec<_> = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|err| ServiceError::Transport {
            reason: format!("failed to resolve loopback address: {err}"),
        })?
        .filter(|addr| addr.ip().is_loopback())
        .collect();
    if addrs.is_empty() {
        return Err(ServiceError::Transport {
            reason: "no loopback socket address resolved for host".into(),
        });
    }

    let mut last_err = None;
    let mut connected = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }
    let mut stream = connected.ok_or_else(|| ServiceError::Transport {
        reason: format!(
            "loopback connect failed: {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no reachable loopback address".into())
        ),
    })?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let body_bytes = json_body.map(str::as_bytes).unwrap_or(&[]);

    let mut req = format!(
        "{method} {full_path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {bearer_token}\r\nConnection: close\r\n",
        endpoint.host_header
    );
    if let Some(key) = idempotency_key {
        req.push_str(&format!("Idempotency-Key: {key}\r\n"));
    }
    if json_body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .and_then(|()| stream.write_all(body_bytes))
        .and_then(|()| stream.flush())
        .map_err(|err| ServiceError::Transport {
            reason: format!("loopback write failed: {err}"),
        })?;

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|err| ServiceError::Transport {
            reason: format!("loopback read failed: {err}"),
        })?;

    parse_http_response(&raw)
}

#[cfg(feature = "http-adapter")]
fn parse_http_response(raw: &[u8]) -> Result<HttpResponse, ServiceError> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| ServiceError::Transport {
            reason: "malformed HTTP response: missing header terminator".into(),
        })?;
    let head = std::str::from_utf8(&raw[..header_end]).map_err(|_| ServiceError::Transport {
        reason: "malformed HTTP response: non-UTF-8 headers".into(),
    })?;
    let body_raw = &raw[header_end + 4..];

    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or_else(|| ServiceError::Transport {
        reason: "malformed HTTP response: missing status line".into(),
    })?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| ServiceError::Transport {
            reason: format!("malformed HTTP status line `{status_line}`"),
        })?
        .parse::<u16>()
        .map_err(|_| ServiceError::Transport {
            reason: format!("invalid HTTP status code in `{status_line}`"),
        })?;

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name_lower = name.trim().to_ascii_lowercase();
            let value_trimmed = value.trim();
            if name_lower == "transfer-encoding"
                && value_trimmed.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if name_lower == "content-length" {
                content_length = value_trimmed.parse::<usize>().ok();
            }
        }
    }

    let body = if is_chunked {
        decode_chunked_body(body_raw)?
    } else if let Some(len) = content_length {
        body_raw
            .get(..len)
            .ok_or_else(|| ServiceError::Transport {
                reason: format!(
                    "truncated HTTP response body: expected {len} bytes, got {}",
                    body_raw.len()
                ),
            })?
            .to_vec()
    } else {
        body_raw.to_vec()
    };

    Ok(HttpResponse { status, body })
}

#[cfg(feature = "http-adapter")]
fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>, ServiceError> {
    let mut out = Vec::new();
    loop {
        let crlf =
            data.windows(2)
                .position(|w| w == b"\r\n")
                .ok_or_else(|| ServiceError::Transport {
                    reason: "malformed chunked response: missing chunk size terminator".into(),
                })?;
        let size_line =
            std::str::from_utf8(&data[..crlf]).map_err(|_| ServiceError::Transport {
                reason: "malformed chunked response: non-UTF-8 chunk size".into(),
            })?;
        let hex_size = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_size, 16).map_err(|_| ServiceError::Transport {
            reason: format!("invalid chunk size `{hex_size}`"),
        })?;
        data = &data[crlf + 2..];
        if size == 0 {
            if data.starts_with(b"\r\n") || data.windows(4).any(|w| w == b"\r\n\r\n") {
                return Ok(out);
            }
            return Err(ServiceError::Transport {
                reason: "malformed chunked response: missing final chunk terminator".into(),
            });
        }
        let needed = size.checked_add(2).ok_or_else(|| ServiceError::Transport {
            reason: "malformed chunked response: chunk size overflows".into(),
        })?;
        if data.len() < needed {
            return Err(ServiceError::Transport {
                reason: "truncated chunked response body".into(),
            });
        }
        if &data[size..needed] != b"\r\n" {
            return Err(ServiceError::Transport {
                reason: "malformed chunked response: missing CRLF chunk delimiter".into(),
            });
        }
        out.extend_from_slice(&data[..size]);
        data = &data[needed..];
    }
}

#[cfg(feature = "http-adapter")]
pub(crate) fn encode_path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
