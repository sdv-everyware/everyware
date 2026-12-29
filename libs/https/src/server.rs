//! One server a bundle keeps talking to, its address from a configuration: a request with a body
//! that has no end (server-sent events), and a small JSON POST with a token. HTTPS as everywhere
//! here. Plain HTTP only when the caller allows it, for a build that is being worked on, and then
//! only to this machine or an emulator's host: such an address never leaves the computer.
//!
//! The address is the owner's: no error says it, and `Server` has no `Debug`.

use crate::{connect_tls, content_type, exchange, tls_over, whole_exchange, Reply, Result, TIMEOUT};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::Method;
use std::net::IpAddr;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::timeout;

/// The host of the Android emulator, as its guest sees it.
const EMULATOR_HOST: &str = "10.0.2.2";

/// A server: where it is and how to talk to it.
#[derive(Clone)]
pub struct Server {
    host: String,
    port: u16,
    tls: bool,
}

/// The body of an answer, piece by piece as it comes.
pub struct Stream(Incoming);

impl Server {
    /// Parses `https://host[:port]`, and with `local_http` also `http://` for this machine and the
    /// emulator's host. Nothing after the host but one '/': the paths are the caller's.
    pub fn parse(url: &str, local_http: bool) -> std::result::Result<Server, &'static str> {
        let (rest, tls) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
            (Some(rest), _) => (rest, true),
            (_, Some(rest)) => (rest, false),
            _ => return Err("not an https URL"),
        };
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (host, port) = match rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            Some((v6, port)) if v6.parse::<std::net::Ipv6Addr>().is_ok() => (v6, if port.is_empty() { None } else { Some(port.strip_prefix(':').ok_or("not a port")?) }),
            Some(_) => return Err("not a host"),
            None => rest.split_once(':').map_or((rest, None), |(host, port)| (host, Some(port))),
        };
        let v6 = host.contains(':');
        if host.is_empty() || !(v6 || host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')) {
            return Err("not a host (a URL has only the host and the port here)");
        }
        let port = match port {
            None => if tls { 443 } else { 80 },
            Some(p) if p.bytes().all(|b| b.is_ascii_digit()) => p.parse().ok().filter(|p| *p != 0).ok_or("not a port")?,
            Some(_) => return Err("not a port"),
        };
        let host = host.to_ascii_lowercase();
        if !tls && !local_http {
            return Err("plain http: this build talks https only");
        }
        if !tls && !is_local(&host) {
            return Err("plain http to another machine: only https goes there");
        }
        Ok(Server { host, port, tls })
    }

    /// Whether what is sent there is encrypted.
    pub fn is_https(&self) -> bool {
        self.tls
    }

    /// GET `path` for a stream of events with the token `token` (`Authorization: Bearer`).
    /// Anything but a success with events is an error. No redirects: the token goes nowhere else.
    pub async fn events(&self, path: &str, token: &str) -> Result<Stream> {
        let authorization = format!("Bearer {token}");
        let headers = [("authorization", authorization.as_str()), ("accept", "text/event-stream"), ("cache-control", "no-cache")];
        let response = timeout(TIMEOUT, self.request(Method::GET, path, &headers, Bytes::new())).await.map_err(|_| "timeout")??;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status().as_u16()).into());
        }
        if !content_type(&response).starts_with("text/event-stream") {
            return Err("the answer is no stream of events".into());
        }
        Ok(Stream(response.into_body()))
    }

    /// POST `json` to `path` with the token `token` (`Authorization: Bearer`): the answer whatever
    /// its status, within `within`. No redirects. After that time the connection is reset, and
    /// what is not sent of it is dropped: nothing of it arrives after a later request.
    pub async fn post_json(&self, path: &str, token: &str, json: &str, max_body: usize, within: Duration) -> Result<Reply> {
        let authorization = format!("Bearer {token}");
        let headers = [("authorization", authorization.as_str()), ("content-type", "application/json")];
        let whole = async {
            let tcp = TcpStream::connect((self.host.as_str(), self.port)).await?;
            tcp.set_zero_linger()?;
            let (host, body) = (self.host_header(), Bytes::copy_from_slice(json.as_bytes()));
            if self.tls {
                whole_exchange(tls_over(tcp, &self.host).await?, &host, Method::POST, path, &headers, body, max_body).await
            } else {
                whole_exchange(tcp, &host, Method::POST, path, &headers, body, max_body).await
            }
        };
        timeout(within, whole).await.map_err(|_| "timeout")?
    }

    fn host_header(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == if self.tls { 443 } else { 80 } { host } else { format!("{host}:{}", self.port) }
    }

    async fn request(&self, method: Method, path: &str, headers: &[(&str, &str)], body: Bytes) -> Result<hyper::Response<Incoming>> {
        let host = self.host_header();
        if self.tls {
            exchange(connect_tls(&self.host, self.port).await?, &host, method, path, headers, body).await
        } else {
            let tcp = TcpStream::connect((self.host.as_str(), self.port)).await?;
            exchange(tcp, &host, method, path, headers, body).await
        }
    }
}

impl Stream {
    /// The next piece; None: the server ended the answer.
    pub async fn next(&mut self) -> Result<Option<Bytes>> {
        while let Some(frame) = self.0.frame().await {
            if let Ok(data) = frame?.into_data() {
                return Ok(Some(data));
            }
        }
        Ok(None)
    }
}

/// This machine, or the host of an emulator: what is sent there stays on the computer.
fn is_local(host: &str) -> bool {
    host == "localhost" || host == EMULATOR_HOST || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(url: &str, local_http: bool) -> Option<(String, u16, bool)> {
        Server::parse(url, local_http).ok().map(|s| (s.host, s.port, s.tls))
    }

    #[test]
    fn https_goes_anywhere_and_plain_http_nowhere_but_here() {
        for local in [false, true] {
            assert_eq!(parsed("https://Hall.Example.org", local), Some(("hall.example.org".into(), 443, true)));
            assert_eq!(parsed("https://hall.example.org:8443/", local), Some(("hall.example.org".into(), 8443, true)));
            for far in ["http://hall.example.org", "http://192.168.1.4:8611", "http://10.0.2.3", "http://localhost.example.org", "http://127.0.0.1.example.org", "http://0.0.0.0"] {
                assert_eq!(parsed(far, local), None, "{far}");
            }
        }
        for near in ["http://127.0.0.1:8611", "http://localhost:8611/", "http://10.0.2.2:8611", "http://[::1]:8611"] {
            assert_eq!(parsed(near, false), None, "{near} in a build for users");
            assert!(parsed(near, true).is_some_and(|(_, port, tls)| port == 8611 && !tls), "{near}");
        }
    }

    #[test]
    fn a_url_is_a_host_and_a_port_only() {
        for bad in ["", "hall.example.org", "ftp://a", "https://", "https:///", "https://a/b", "https://u:p@a", "https://u@a", "https://a?x", "https://a#x", "https://a b", "https://a:0", "https://a:x", "https://a:", "https://a:70000", "https://a\r\nx: y", "https://[::1", "https://[a]", "https://[::1]8"] {
            assert_eq!(parsed(bad, true), None, "{bad:?}");
        }
    }

    #[test]
    fn a_refusal_does_not_say_the_address() {
        for url in ["http://hall.example.org", "https://hall.example.org/x", "hall.example.org"] {
            assert!(!Server::parse(url, false).err().unwrap().contains("hall"));
        }
    }
}
