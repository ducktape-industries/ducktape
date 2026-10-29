//! The service's own HTTP: one request read off a connection, body and all, and an answer
//! written whole or as a stream of chunks.
use std::io::{self, BufRead, Read, Write};

use anyhow::{Context, Result, bail};

fn read_exactly(reader: &mut impl BufRead, size: u64, body: &mut Vec<u8>) -> Result<()> {
    let start = body.len();
    reader.by_ref().take(size).read_to_end(body)?;
    let read = (body.len() - start) as u64;
    if read < size {
        bail!("the body ended after {read} of {size} bytes");
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        let found = self
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value.as_str())
    }

    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or_default()
    }
}

pub fn read_request(reader: &mut impl BufRead) -> Result<Option<Request>> {
    let mut line = String::new();
    if reader
        .read_line(&mut line)
        .context("reading the request line")?
        == 0
    {
        return Ok(None);
    }
    let mut words = line.split_whitespace();
    let (Some(method), Some(target)) = (words.next(), words.next()) else {
        bail!("malformed request line {:?}", line.trim_end());
    };
    let (method, target) = (method.to_owned(), target.to_owned());
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).context("reading a header")? == 0 {
            bail!("the request ended inside its headers");
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            bail!("malformed header {line:?}");
        };
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    let mut request = Request {
        method,
        target,
        headers,
        body: Vec::new(),
    };
    let chunked = request
        .header("transfer-encoding")
        .is_some_and(|encoding| encoding.eq_ignore_ascii_case("chunked"));
    request.body = match (chunked, request.header("content-length")) {
        (true, _) => read_chunked(reader)?,
        (false, Some(length)) => {
            let length: u64 = length.parse().context("reading content-length")?;
            let mut body = Vec::new();
            read_exactly(reader, length, &mut body).context("reading the body")?;
            body
        }
        (false, None) => Vec::new(),
    };
    Ok(Some(request))
}

pub fn read_chunked(reader: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = read_chunk(reader)? {
        body.extend(chunk);
    }
    Ok(body)
}

pub fn read_chunk(reader: &mut impl BufRead) -> Result<Option<Vec<u8>>> {
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .context("reading a chunk size")?;
    let size = line.trim().split(';').next().unwrap_or_default();
    let size = u64::from_str_radix(size, 16).with_context(|| format!("chunk size {size:?}"))?;
    if size == 0 {
        loop {
            let mut trailer = String::new();
            let read = reader
                .read_line(&mut trailer)
                .context("reading a trailer")?;
            if read == 0 || trailer.trim_end_matches(['\r', '\n']).is_empty() {
                return Ok(None);
            }
        }
    }
    let mut chunk = Vec::new();
    read_exactly(reader, size, &mut chunk).context("reading a chunk")?;
    let mut end = [0; 2];
    reader
        .read_exact(&mut end)
        .context("reading a chunk's end")?;
    Ok(Some(chunk))
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        415 => "Unsupported Media Type",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    }
}

pub fn write_head(
    out: &mut impl Write,
    status: u16,
    headers: &[(String, String)],
) -> io::Result<()> {
    write!(out, "HTTP/1.1 {status} {}\r\n", reason(status))?;
    for (name, value) in headers {
        write!(out, "{name}: {value}\r\n")?;
    }
    out.write_all(b"transfer-encoding: chunked\r\n\r\n")?;
    out.flush()
}

pub fn write_chunk(out: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    write!(out, "{:x}\r\n", bytes.len())?;
    out.write_all(bytes)?;
    out.write_all(b"\r\n")?;
    out.flush()
}

pub fn write_end(out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"0\r\n\r\n")?;
    out.flush()
}

pub fn write_whole(
    out: &mut impl Write,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
) -> io::Result<()> {
    write_head(out, status, headers)?;
    write_chunk(out, body)?;
    write_end(out)
}

#[cfg(test)]
#[derive(Debug, Default)]
pub struct Splitter {
    buffer: Vec<u8>,
}

#[cfg(test)]
impl Splitter {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some((end, after)) = blank_line(&self.buffer) {
            let event = self.buffer[..end].to_vec();
            self.buffer.drain(..after);
            if !event.is_empty() {
                events.push(event);
            }
        }
        events
    }
}

#[cfg(test)]
fn blank_line(buffer: &[u8]) -> Option<(usize, usize)> {
    let mut line_start = 0;
    let mut at = 0;
    while at < buffer.len() {
        let width = match &buffer[at..] {
            [b'\r', b'\n', ..] => 2,
            [b'\n', ..] => 1,
            [b'\r', _, ..] => 1,
            [b'\r'] => return None,
            _ => {
                at += 1;
                continue;
            }
        };
        if at == line_start {
            return Some((line_start, at + width));
        }
        at += width;
        line_start = at;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_reads_whole_by_length_or_in_chunks_and_a_short_one_fails() {
        let sized = b"POST /v1/read HTTP/1.1\r\ncontent-length: 2\r\n\r\nhi";
        let read = read_request(&mut &sized[..]).unwrap().unwrap();
        assert_eq!(read.body, b"hi");
        let chunked = b"POST /v1/read HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n1\r\nh\r\n1\r\ni\r\n0\r\n\r\n";
        let read = read_request(&mut &chunked[..]).unwrap().unwrap();
        assert_eq!(read.body, b"hi");
        let lying = b"POST /v1/read HTTP/1.1\r\ncontent-length: 1152921504606846976\r\n\r\nhi";
        assert!(read_request(&mut &lying[..]).is_err());
    }

    #[test]
    fn events_split_at_blank_lines_however_the_bytes_arrive() {
        let stream = b"event: a\r\ndata: 1\r\n\r\ndata: 2\n\ndata: 3\r\r\n";
        for cut in 0..stream.len() {
            let mut splitter = Splitter::default();
            let mut events = splitter.push(&stream[..cut]);
            events.extend(splitter.push(&stream[cut..]));
            let events: Vec<String> = events
                .iter()
                .map(|event| String::from_utf8_lossy(event).into_owned())
                .collect();
            assert_eq!(
                events,
                ["event: a\r\ndata: 1\r\n", "data: 2\n", "data: 3\r"],
                "cut at {cut}"
            );
        }
    }
}
