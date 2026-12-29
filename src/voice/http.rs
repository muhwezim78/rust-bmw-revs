//! Just enough HTTP/1.1 to talk to the local Whisper and Llama servers on 127.0.0.1.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// A response body arriving piece by piece (plain or chunked).
pub struct Body { r: BufReader<TcpStream>, chunked: bool, left: usize, done: bool }

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.done { return Ok(0); }
        if !self.chunked { return self.r.read(buf); }
        if self.left == 0 {
            let mut line = String::new();
            self.r.read_line(&mut line)?;
            if line.trim().is_empty() {
                line.clear();
                self.r.read_line(&mut line)?;
            }
            self.left = usize::from_str_radix(line.trim().split(';').next().unwrap_or("0"), 16).unwrap_or(0);
            if self.left == 0 { self.done = true; return Ok(0); }
        }
        let m = buf.len().min(self.left);
        let n = self.r.read(&mut buf[..m])?;
        self.left -= n;
        if n == 0 { self.done = true; }
        Ok(n)
    }
}

/// Sends a request and returns the status and the body to read.
pub fn request(port: u16, method: &str, path: &str, ctype: &str, body: &[u8], timeout: Duration) -> std::io::Result<(u16, Body)> {
    let mut s = TcpStream::connect(("127.0.0.1", port))?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let status = line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let mut chunked = false;
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 || line.trim().is_empty() { break; }
        let l = line.to_ascii_lowercase();
        if l.starts_with("transfer-encoding:") && l.contains("chunked") { chunked = true; }
    }
    Ok((status, Body { r, chunked, left: 0, done: false }))
}

pub fn get_text(port: u16, path: &str, timeout: Duration) -> std::io::Result<(u16, String)> {
    let (st, mut b) = request(port, "GET", path, "text/plain", b"", timeout)?;
    let mut s = String::new();
    b.read_to_string(&mut s)?;
    Ok((st, s))
}

/// A free port on this machine for a helper server.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map(|a| a.port()).unwrap_or(48731)
}
