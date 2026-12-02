use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19))
        || a >= 240)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let s = ip.segments();
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        let [a, b] = s[6].to_be_bytes();
        let [c, d] = s[7].to_be_bytes();
        return public_v4(Ipv4Addr::new(a, b, c, d));
    }
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00
        || (s[0] & 0xffc0) == 0xfe80
        || (s[0] == 0x2001 && s[1] == 0x0db8)
        || s[..6] == [0, 0, 0, 0, 0, 0])
}

pub const NOT_PUBLIC: &str = "address is not public";

struct PublicOnly;

impl ureq::Resolver for PublicOnly {
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        let found: Vec<SocketAddr> = netloc
            .to_socket_addrs()?
            .filter(|a| is_public(a.ip()))
            .collect();
        if found.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                NOT_PUBLIC,
            ));
        }
        Ok(found)
    }
}

pub fn public_agent(timeout: Duration, redirects: u32, https_only: bool) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(timeout)
        .redirects(redirects)
        .https_only(https_only)
        .resolver(PublicOnly)
        .build()
}

pub fn read_capped(resp: ureq::Response, max_bytes: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    resp.into_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > max_bytes {
        return Err("the answer is larger than the limit".into());
    }
    Ok(out)
}

pub fn get_public(
    url: &str,
    max_bytes: u64,
    timeout: Duration,
    redirects: u32,
    https_only: bool,
) -> Result<Vec<u8>, String> {
    let resp = public_agent(timeout, redirects, https_only)
        .get(url)
        .call()
        .map_err(|e| e.to_string())?;
    read_capped(resp, max_bytes)
}

pub fn post_one_click(agent: &ureq::Agent, url: &str) -> Result<u16, String> {
    match agent
        .post(url)
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string("List-Unsubscribe=One-Click")
    {
        Ok(resp) => Ok(resp.status()),
        Err(ureq::Error::Status(code, _)) => Err(format!("The server refused: {code}")),
        Err(e) => {
            let text = e.to_string();
            if text.contains(NOT_PUBLIC) {
                Err("Not sent: address is not public".into())
            } else {
                Err(format!("Not sent: {text}"))
            }
        }
    }
}

pub fn unsubscribe_notice(agent: &ureq::Agent, url: &str) -> String {
    match post_one_click(agent, url) {
        Ok(code) => format!("Unsubscribed (server said {code})"),
        Err(msg) => msg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    fn serve_once(status: &str) -> (u16, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = status.to_string();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let mut n = 0;
            while !String::from_utf8_lossy(&buf[..n]).contains("One-Click") {
                let got = s.read(&mut buf[n..]).unwrap();
                if got == 0 {
                    break;
                }
                n += got;
            }
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            String::from_utf8_lossy(&buf[..n]).to_string()
        });
        (port, handle)
    }

    fn open_agent() -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(5))
            .redirects(0)
            .build()
    }

    #[test]
    fn one_click_posts_the_exact_body_with_the_form_content_type() {
        let (port, seen) = serve_once("200 OK");
        let notice = unsubscribe_notice(&open_agent(), &format!("http://127.0.0.1:{port}/u"));
        let request = seen.join().unwrap();
        assert_eq!(notice, "Unsubscribed (server said 200)");
        assert!(request.starts_with("POST /u "), "{request}");
        assert!(
            request
                .to_lowercase()
                .contains("content-type: application/x-www-form-urlencoded"),
            "{request}"
        );
        assert!(request.ends_with("List-Unsubscribe=One-Click"), "{request}");
    }

    #[test]
    fn a_refusing_server_is_reported_as_a_refusal() {
        let (port, seen) = serve_once("500 Internal Server Error");
        let notice = unsubscribe_notice(&open_agent(), &format!("http://127.0.0.1:{port}/u"));
        seen.join().unwrap();
        assert_eq!(notice, "The server refused: 500");
    }

    #[test]
    fn a_private_unsubscribe_target_is_refused_without_a_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let agent = public_agent(Duration::from_secs(5), 0, true);
        assert_eq!(
            unsubscribe_notice(&agent, &format!("https://127.0.0.1:{port}/u")),
            "Not sent: address is not public"
        );
        assert!(listener.accept().is_err());
    }
}
