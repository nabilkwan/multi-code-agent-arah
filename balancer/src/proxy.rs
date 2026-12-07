use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};

const MAX_HEADER: usize = 8192;

/// The sandbox's only way out: HTTPS connections to the listed hosts.
pub struct Proxy {
    socket: PathBuf,
    stopped: Arc<AtomicBool>,
    denied: Arc<Mutex<BTreeSet<String>>>,
}

impl Proxy {
    pub fn start(socket: &Path, hosts: &[&str]) -> Result<Self> {
        let listener = UnixListener::bind(socket).context("cannot start the proxy")?;
        let proxy = Self {
            socket: socket.to_path_buf(),
            stopped: Arc::default(),
            denied: Arc::default(),
        };
        let hosts: Arc<[String]> = hosts.iter().map(ToString::to_string).collect();
        let (stopped, denied) = (proxy.stopped.clone(), proxy.denied.clone());
        std::thread::spawn(move || {
            for client in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(client) = client else { continue };
                let (hosts, denied) = (hosts.clone(), denied.clone());
                std::thread::spawn(move || {
                    let _ = serve(client, &hosts, &denied);
                });
            }
        });
        Ok(proxy)
    }

    /// Targets that were refused.
    pub fn denied(&self) -> Vec<String> {
        let denied = self.denied.lock().unwrap_or_else(|e| e.into_inner());
        denied.iter().cloned().collect()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        // Wakes the listener so that it can stop.
        let _ = UnixStream::connect(&self.socket);
    }
}

fn serve(mut client: UnixStream, hosts: &[String], denied: &Mutex<BTreeSet<String>>) -> Result<()> {
    client.set_read_timeout(Some(Duration::from_secs(10)))?;
    let header = read_header(&mut client)?;
    let Some(target) = allowed(&header, hosts) else {
        let line: String = header
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(120)
            .collect();
        let mut denied = denied.lock().unwrap_or_else(|e| e.into_inner());
        if denied.len() < 100 {
            denied.insert(line);
        }
        client.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")?;
        return Ok(());
    };
    let server = TcpStream::connect(target)?;
    client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
    client.set_read_timeout(None)?;

    let (mut up_from, mut up_to) = (client.try_clone()?, server.try_clone()?);
    let upload = std::thread::spawn(move || {
        let _ = std::io::copy(&mut up_from, &mut up_to);
        let _ = up_to.shutdown(Shutdown::Write);
    });
    let (mut down_from, mut down_to) = (server, client);
    let _ = std::io::copy(&mut down_from, &mut down_to);
    let _ = down_to.shutdown(Shutdown::Both);
    let _ = upload.join();
    Ok(())
}

fn read_header(client: &mut UnixStream) -> Result<String> {
    let mut header = Vec::new();
    let mut byte = [0];
    while !header.ends_with(b"\r\n\r\n") {
        if header.len() >= MAX_HEADER || client.read(&mut byte)? == 0 {
            bail!("bad request");
        }
        header.push(byte[0]);
    }
    Ok(String::from_utf8(header)?)
}

/// The address to connect to, if the request is allowed.
fn allowed(header: &str, hosts: &[String]) -> Option<(String, u16)> {
    let mut parts = header.lines().next()?.split(' ');
    if parts.next()? != "CONNECT" {
        return None;
    }
    let host = parts.next()?.strip_suffix(":443")?.to_ascii_lowercase();
    hosts.contains(&host).then_some((host, 443))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_https_hosts_are_allowed() {
        let hosts = ["api.example.com".to_string()];
        let ok = |line: &str| allowed(&format!("{line} HTTP/1.1\r\n\r\n"), &hosts).is_some();
        assert!(ok("CONNECT api.example.com:443"));
        assert!(ok("CONNECT API.example.com:443"));
        for bad in [
            "CONNECT api.example.com:80",
            "CONNECT evil.example.com:443",
            "CONNECT api.example.com.evil.com:443",
            "CONNECT xapi.example.com:443",
            "CONNECT 127.0.0.1:443",
            "CONNECT api.example.com@evil.com:443",
            "GET http://api.example.com/",
            "",
        ] {
            assert!(!ok(bad), "{bad}");
        }
    }
}
