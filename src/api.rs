//! RouterOS binary API (port 8728, or 8729 with TLS). Works on RouterOS v6 and v7.
//! Protocol: https://help.mikrotik.com/docs/spaces/ROS/pages/47579160/API

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum ApiErr {
    /// Network / TLS / protocol problem.
    Io(String),
    /// The router answered with `!trap` (e.g. bad parameter, no such menu).
    Trap(String),
}

impl std::fmt::Display for ApiErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiErr::Io(m) | ApiErr::Trap(m) => f.write_str(m),
        }
    }
}

fn io(e: std::io::Error) -> ApiErr {
    if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) {
        ApiErr::Io("Timed out waiting for the router".into())
    } else {
        ApiErr::Io(e.to_string())
    }
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<native_tls::TlsStream<TcpStream>>),
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            Stream::Tls(s) => s.get_ref(),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

pub type Attrs = Vec<(String, String)>;

pub struct Reply {
    /// One entry per `!re` sentence.
    pub items: Vec<Attrs>,
    /// Attributes of the final `!done` sentence (e.g. `ret`).
    pub done: Attrs,
    /// Raw bytes of the first `=data=` attribute (`/file/read`), which may be binary.
    pub data: Option<Vec<u8>>,
}

pub struct ApiConn {
    s: Stream,
}

impl ApiConn {
    pub fn connect(host: &str, port: u16, tls: bool, user: &str, pass: &str) -> Result<Self, ApiErr> {
        let addr = (host, port)
            .to_socket_addrs()
            .map_err(|e| ApiErr::Io(format!("Cannot resolve {host}: {e}")))?
            .next()
            .ok_or_else(|| ApiErr::Io(format!("Cannot resolve {host}")))?;
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .map_err(|e| ApiErr::Io(format!("Cannot connect to {host}:{port}: {e}")))?;
        tcp.set_read_timeout(Some(TIMEOUT)).map_err(io)?;
        tcp.set_write_timeout(Some(TIMEOUT)).map_err(io)?;
        let s = if tls {
            let connector = native_tls::TlsConnector::builder()
                // RouterOS devices almost always use self-signed certificates.
                .danger_accept_invalid_certs(true)
                .danger_accept_invalid_hostnames(true)
                .build()
                .map_err(|e| ApiErr::Io(e.to_string()))?;
            let tls = connector
                .connect(host, tcp)
                .map_err(|e| ApiErr::Io(crate::routeros::tls_hint(format!("TLS handshake failed: {e}"))))?;
            Stream::Tls(Box::new(tls))
        } else {
            Stream::Plain(tcp)
        };
        let mut conn = Self { s };
        conn.login(user, pass)?;
        Ok(conn)
    }

    pub fn set_timeout(&mut self, t: Duration) {
        let _ = self.s.tcp().set_read_timeout(Some(t));
    }

    fn login(&mut self, user: &str, pass: &str) -> Result<(), ApiErr> {
        let failed = |e: ApiErr| match e {
            ApiErr::Trap(m) => ApiErr::Trap(format!("Wrong username or password ({m})")),
            other => other,
        };
        // RouterOS 6.43+ logs in directly with name + password.
        let reply = self
            .run("/login", &[attr("name", user), attr("password", pass)])
            .map_err(failed)?;
        // Before 6.43 the router answers with an MD5 challenge instead.
        if let Some(challenge) = get(&reply.done, "ret") {
            let challenge = hex_decode(challenge).ok_or_else(|| ApiErr::Io("Bad login challenge".into()))?;
            let mut data = vec![0u8];
            data.extend_from_slice(pass.as_bytes());
            data.extend_from_slice(&challenge);
            let response = format!("00{:x}", md5::compute(&data));
            self.run("/login", &[attr("name", user), attr("response", &response)])
                .map_err(failed)?;
        }
        Ok(())
    }

    /// Sends one command with `=key=value` attributes and reads the whole reply.
    pub fn run(&mut self, command: &str, attrs: &[(String, String)]) -> Result<Reply, ApiErr> {
        let mut words = vec![command.to_string()];
        words.extend(attrs.iter().map(|(k, v)| format!("={k}={v}")));
        self.write_sentence(&words)?;

        let mut items = Vec::new();
        let mut trap = None;
        let mut data = None;
        loop {
            let raw = self.read_sentence()?;
            if data.is_none() {
                data = raw.iter().find_map(|w| w.strip_prefix(b"=data=".as_slice()).map(<[u8]>::to_vec));
            }
            let sentence: Vec<String> = raw.iter().map(|w| String::from_utf8_lossy(w).into_owned()).collect();
            let Some(kind) = sentence.first() else { continue };
            let attrs = parse_attrs(&sentence[1..]);
            match kind.as_str() {
                "!re" => items.push(attrs),
                "!trap" => trap = Some(get(&attrs, "message").unwrap_or("error").to_string()),
                "!fatal" => return Err(ApiErr::Io(format!("Router closed the session: {}", sentence[1..].join(" ")))),
                "!done" => {
                    return match trap {
                        Some(m) => Err(ApiErr::Trap(m)),
                        None => Ok(Reply { items, done: attrs, data }),
                    }
                }
                _ => {} // e.g. !empty (7.18+)
            }
        }
    }

    fn write_sentence(&mut self, words: &[String]) -> Result<(), ApiErr> {
        let mut buf = Vec::new();
        for w in words {
            encode_len(w.len(), &mut buf);
            buf.extend_from_slice(w.as_bytes());
        }
        buf.push(0);
        self.s.write_all(&buf).map_err(io)?;
        self.s.flush().map_err(io)
    }

    fn read_sentence(&mut self) -> Result<Vec<Vec<u8>>, ApiErr> {
        let mut words = Vec::new();
        loop {
            let len = self.read_len()?;
            if len == 0 {
                return Ok(words);
            }
            let mut buf = vec![0u8; len];
            self.s.read_exact(&mut buf).map_err(io)?;
            words.push(buf);
        }
    }

    fn read_byte(&mut self) -> Result<u8, ApiErr> {
        let mut b = [0u8; 1];
        self.s.read_exact(&mut b).map_err(io)?;
        Ok(b[0])
    }

    fn read_len(&mut self) -> Result<usize, ApiErr> {
        let b = self.read_byte()? as usize;
        let extra = if b & 0x80 == 0 {
            return Ok(b);
        } else if b & 0xC0 == 0x80 {
            (b & 0x3F, 1)
        } else if b & 0xE0 == 0xC0 {
            (b & 0x1F, 2)
        } else if b & 0xF0 == 0xE0 {
            (b & 0x0F, 3)
        } else {
            (0, 4)
        };
        let (mut len, n) = extra;
        for _ in 0..n {
            len = (len << 8) | self.read_byte()? as usize;
        }
        Ok(len)
    }
}

fn encode_len(len: usize, out: &mut Vec<u8>) {
    let l = len as u32;
    match len {
        0..=0x7F => out.push(l as u8),
        0x80..=0x3FFF => out.extend_from_slice(&((l | 0x8000) as u16).to_be_bytes()),
        0x4000..=0x1F_FFFF => out.extend_from_slice(&(l | 0xC0_0000).to_be_bytes()[1..]),
        0x20_0000..=0x0FFF_FFFF => out.extend_from_slice(&(l | 0xE000_0000).to_be_bytes()),
        _ => {
            out.push(0xF0);
            out.extend_from_slice(&l.to_be_bytes());
        }
    }
}

fn parse_attrs(words: &[String]) -> Attrs {
    words
        .iter()
        .filter_map(|w| w.strip_prefix('='))
        .filter_map(|w| w.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

pub fn get<'a>(attrs: &'a Attrs, key: &str) -> Option<&'a str> {
    attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn attr(k: &str, v: &str) -> (String, String) {
    (k.to_string(), v.to_string())
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    (0..s.len())
        .step_by(2)
        .map(|i| s.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_encoding() {
        let mut b = Vec::new();
        encode_len(5, &mut b);
        assert_eq!(b, [5]);
        b.clear();
        encode_len(0x80, &mut b);
        assert_eq!(b, [0x80, 0x80]);
        b.clear();
        encode_len(0x4000, &mut b);
        assert_eq!(b, [0xC0, 0x40, 0x00]);
    }

    #[test]
    fn attrs_keep_equals_in_values() {
        let a = parse_attrs(&["=comment=a=b".to_string(), "=.id=*1".to_string()]);
        assert_eq!(get(&a, "comment"), Some("a=b"));
        assert_eq!(get(&a, ".id"), Some("*1"));
    }

    /// A fake router on localhost: answers the old-style login with a challenge,
    /// checks the MD5 response, then serves one `print`.
    #[test]
    fn login_and_print_against_fake_router() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let mut c = ApiConn { s: Stream::Plain(tcp) };
            let reply = |c: &mut ApiConn, words: &[&str]| {
                c.write_sentence(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>()).unwrap()
            };
            let read = |c: &mut ApiConn| -> Vec<String> {
                c.read_sentence().unwrap().into_iter().map(|w| String::from_utf8(w).unwrap()).collect()
            };
            // 1st login: pre-6.43 style challenge.
            let s = read(&mut c);
            assert_eq!(s, ["/login", "=name=admin", "=password=secret"]);
            reply(&mut c, &["!done", "=ret=00112233445566778899aabbccddeeff"]);
            // 2nd login: verify the response.
            let s = read(&mut c);
            let mut data = vec![0u8];
            data.extend_from_slice(b"secret");
            data.extend_from_slice(&hex_decode("00112233445566778899aabbccddeeff").unwrap());
            assert_eq!(s[2], format!("=response=00{:x}", md5::compute(&data)));
            reply(&mut c, &["!done"]);
            // A print with two items, then an error.
            assert_eq!(read(&mut c), ["/interface/wireless/print"]);
            reply(&mut c, &["!re", "=.id=*1", "=name=wlan1"]);
            reply(&mut c, &["!re", "=.id=*2", "=name=wlan2"]);
            reply(&mut c, &["!done"]);
            read(&mut c);
            reply(&mut c, &["!trap", "=message=no such command prefix"]);
            reply(&mut c, &["!done"]);
        });

        let mut conn = ApiConn::connect("127.0.0.1", port, false, "admin", "secret").unwrap();
        let r = conn.run("/interface/wireless/print", &[]).unwrap();
        assert_eq!(r.items.len(), 2);
        assert_eq!(get(&r.items[1], "name"), Some("wlan2"));
        match conn.run("/interface/wifi/print", &[]) {
            Err(ApiErr::Trap(m)) => assert_eq!(m, "no such command prefix"),
            _ => panic!("expected a trap"),
        }
        server.join().unwrap();
    }

    #[test]
    fn hex() {
        assert_eq!(hex_decode("00ff10"), Some(vec![0, 255, 16]));
        assert_eq!(hex_decode("zz"), None);
    }
}
