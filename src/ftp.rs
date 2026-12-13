//! Minimal passive-mode FTP download, used to fetch backup files from routers that are
//! too old for `/file/read` (RouterOS v6, v7 before 7.13). Plain text: only used on
//! devices that are reached without TLS anyway (e.g. through the WireGuard hub).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(20);

struct Ctrl {
    r: BufReader<TcpStream>,
    w: TcpStream,
}

impl Ctrl {
    /// Reads one (possibly multi-line) reply: returns its code and text.
    fn reply(&mut self) -> Result<(u16, String), String> {
        let mut line = String::new();
        self.r.read_line(&mut line).map_err(|e| format!("FTP: {e}"))?;
        let code: u16 = line.get(..3).and_then(|c| c.parse().ok()).ok_or_else(|| format!("FTP: bad reply {line:?}"))?;
        if line.as_bytes().get(3) == Some(&b'-') {
            let end = format!("{code} ");
            loop {
                let mut more = String::new();
                if self.r.read_line(&mut more).map_err(|e| format!("FTP: {e}"))? == 0 || more.starts_with(&end) {
                    break;
                }
            }
        }
        Ok((code, line.trim_end().to_string()))
    }

    fn cmd(&mut self, c: &str) -> Result<(u16, String), String> {
        self.w.write_all(format!("{c}\r\n").as_bytes()).map_err(|e| format!("FTP: {e}"))?;
        self.reply()
    }

    fn expect(&mut self, c: &str, ok: &[u16]) -> Result<String, String> {
        let (code, text) = self.cmd(c)?;
        if ok.contains(&code) {
            Ok(text)
        } else {
            let shown = if c.starts_with("PASS") { "PASS" } else { c };
            Err(format!("FTP {shown}: {text}"))
        }
    }
}

pub fn download(host: &str, user: &str, pass: &str, path: &str) -> Result<Vec<u8>, String> {
    let addr: SocketAddr = (host, 21)
        .to_socket_addrs()
        .map_err(|e| format!("FTP: {e}"))?
        .next()
        .ok_or("FTP: host not found")?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| format!("FTP service not reachable (port 21): {e}"))?;
    tcp.set_read_timeout(Some(TIMEOUT)).ok();
    let mut c = Ctrl {
        r: BufReader::new(tcp.try_clone().map_err(|e| e.to_string())?),
        w: tcp,
    };
    let (code, text) = c.reply()?;
    if code != 220 {
        return Err(format!("FTP: {text}"));
    }
    let (code, text) = c.cmd(&format!("USER {user}"))?;
    if code == 331 {
        c.expect(&format!("PASS {pass}"), &[230])?;
    } else if code != 230 {
        return Err(format!("FTP USER: {text}"));
    }
    c.expect("TYPE I", &[200])?;
    let pasv = c.expect("PASV", &[227])?;
    // "227 Entering Passive Mode (h1,h2,h3,h4,p1,p2)": use the control host's IP (NAT-safe).
    let nums: Vec<u16> = pasv
        .rsplit_once('(')
        .map(|(_, r)| r.trim_end_matches(|ch: char| ch == ')' || ch == '.'))
        .unwrap_or("")
        .split(',')
        .filter_map(|n| n.trim().parse().ok())
        .collect();
    if nums.len() != 6 {
        return Err(format!("FTP: bad PASV reply {pasv:?}"));
    }
    let data_addr = SocketAddr::new(addr.ip(), nums[4] * 256 + nums[5]);
    let mut data = TcpStream::connect_timeout(&data_addr, Duration::from_secs(5))
        .map_err(|e| format!("FTP data connection: {e}"))?;
    data.set_read_timeout(Some(TIMEOUT)).ok();
    c.expect(&format!("RETR {path}"), &[125, 150])?;
    let mut buf = Vec::new();
    data.read_to_end(&mut buf).map_err(|e| format!("FTP: {e}"))?;
    drop(data);
    let (code, text) = c.reply()?;
    if code != 226 && code != 250 {
        return Err(format!("FTP RETR: {text}"));
    }
    let _ = c.cmd("QUIT");
    Ok(buf)
}
