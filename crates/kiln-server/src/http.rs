//! Just enough HTTP/1.1 for a JSON API: requests with a `Content-Length`
//! body, responses with one, and connections kept open between them.

use std::io::{self, BufRead, Write};

/// The longest request head accepted.
const MAX_HEAD: usize = 16 << 10;
/// The largest body accepted: room for a few images attached to a message.
pub const MAX_BODY: usize = 48 << 20;

#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub authorization: Option<String>,
    pub body: Vec<u8>,
    /// The client asked to close the connection after this request.
    pub close: bool,
}

impl Request {
    pub fn query(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    /// The path split at slashes, without the empty first part.
    pub fn segments(&self) -> Vec<&str> {
        self.path.trim_start_matches('/').split('/').collect()
    }
}

#[derive(Debug)]
pub enum ReadError {
    /// The connection ended cleanly between requests.
    Closed,
    /// The request is malformed; answer with this status and message, then close.
    Bad(u16, &'static str),
    Io(io::Error),
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> Self {
        ReadError::Io(e)
    }
}

fn read_line(input: &mut impl BufRead, line: &mut Vec<u8>, head: &mut usize) -> Result<(), ReadError> {
    line.clear();
    let limit = MAX_HEAD.saturating_sub(*head) as u64 + 1;
    let n = io::Read::take(&mut *input, limit).read_until(b'\n', line)?;
    *head += n;
    if *head > MAX_HEAD {
        return Err(ReadError::Bad(431, "The request headers are too large."));
    }
    while matches!(line.last(), Some(b'\n' | b'\r')) {
        line.pop();
    }
    Ok(())
}

pub fn read_request(input: &mut impl BufRead) -> Result<Request, ReadError> {
    let mut line = Vec::new();
    let mut head = 0;
    read_line(input, &mut line, &mut head)?;
    if head == 0 {
        return Err(ReadError::Closed);
    }
    let start = String::from_utf8(std::mem::take(&mut line)).map_err(|_| ReadError::Bad(400, "Bad request line."))?;
    let mut parts = start.split(' ');
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(ReadError::Bad(400, "Bad request line."));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(ReadError::Bad(505, "Only HTTP/1.1 is supported."));
    }
    let mut length = 0usize;
    let mut authorization = None;
    let mut close = version == "HTTP/1.0";
    loop {
        read_line(input, &mut line, &mut head)?;
        if line.is_empty() {
            break;
        }
        let text = std::str::from_utf8(&line).map_err(|_| ReadError::Bad(400, "Bad header."))?;
        let (name, value) = text.split_once(':').ok_or(ReadError::Bad(400, "Bad header."))?;
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => {
                length = value.parse().map_err(|_| ReadError::Bad(400, "Bad Content-Length."))?;
            }
            "transfer-encoding" => return Err(ReadError::Bad(411, "Send a Content-Length instead of chunks.")),
            "authorization" => authorization = Some(value.to_string()),
            "connection" => close = value.eq_ignore_ascii_case("close"),
            _ => {}
        }
    }
    if length > MAX_BODY {
        return Err(ReadError::Bad(413, "The request body is too large."));
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query.split('&').filter(|pair| !pair.is_empty()).map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (decode(key), decode(value))
    }).collect();
    Ok(Request { method: method.to_string(), path: decode(path), query, authorization, body, close })
}

/// Undo percent-encoding; malformed escapes stay as they are.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 3;
                        continue;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "Internal Server Error",
    }
}

pub fn write_response(output: &mut impl Write, status: u16, body: &[u8], close: bool) -> io::Result<()> {
    let connection = if close { "close" } else { "keep-alive" };
    write!(
        output,
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: {connection}\r\n\r\n",
        reason(status),
        body.len(),
    )?;
    output.write_all(body)?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> Result<Request, ReadError> {
        read_request(&mut io::BufReader::new(raw.as_bytes()))
    }

    #[test]
    fn reads_a_request_with_a_body_and_query() {
        let request = parse(
            "POST /v1/threads/4/messages?after=12&epoch=a%20b HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t\r\nContent-Length: 2\r\n\r\n{}",
        ).unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.segments(), ["v1", "threads", "4", "messages"]);
        assert_eq!(request.query("after"), Some("12"));
        assert_eq!(request.query("epoch"), Some("a b"));
        assert_eq!(request.authorization.as_deref(), Some("Bearer t"));
        assert_eq!(request.body, b"{}");
        assert!(!request.close);
    }

    #[test]
    fn refuses_oversized_and_chunked_requests() {
        assert!(matches!(parse("GET / HTTP/1.1\r\nContent-Length: 99999999999\r\n\r\n"), Err(ReadError::Bad(413, _))));
        assert!(matches!(parse("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"), Err(ReadError::Bad(411, _))));
        let huge = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD));
        assert!(matches!(parse(&huge), Err(ReadError::Bad(431, _))));
        assert!(matches!(parse(""), Err(ReadError::Closed)));
    }

    #[test]
    fn decodes_percent_escapes_and_keeps_broken_ones() {
        assert_eq!(decode("%2Fsrv%2Fapp"), "/srv/app");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz"), "%zz");
    }
}
