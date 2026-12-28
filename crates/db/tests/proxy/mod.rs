//! Breaks connections on purpose, for the live tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

const FORWARD: u8 = 0;
pub const DROP: u8 = 1;
/// Swallow everything, like a firewall that forgot the connection.
pub const FREEZE: u8 = 2;

/// A TCP proxy in front of the server. Setting `mode` hits the connections open at that
/// moment; new ones are forwarded.
pub struct Proxy {
    pub port: u16,
    links: Arc<std::sync::Mutex<Vec<Arc<AtomicU8>>>>,
}

impl Proxy {
    pub fn start(upstream: (String, u16)) -> Proxy {
        use std::io::{Read, Write};
        use std::net::{Shutdown, TcpListener, TcpStream};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let links = Arc::new(std::sync::Mutex::new(Vec::new()));
        let all = links.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let server = TcpStream::connect((upstream.0.as_str(), upstream.1)).unwrap();
                let mode = Arc::new(AtomicU8::new(FORWARD));
                all.lock().unwrap().push(mode.clone());
                for (mut from, mut to) in [
                    (client.try_clone().unwrap(), server.try_clone().unwrap()),
                    (server, client),
                ] {
                    let mode = mode.clone();
                    from.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
                    std::thread::spawn(move || {
                        let mut buf = [0u8; 16384];
                        loop {
                            let n = from.read(&mut buf);
                            let sent = match (mode.load(Ordering::SeqCst), n) {
                                (DROP, _) | (_, Ok(0)) => break,
                                (FORWARD, Ok(n)) => to.write_all(&buf[..n]),
                                _ => Ok(()), // frozen, or nothing to read yet
                            };
                            if sent.is_err() {
                                break;
                            }
                        }
                        let _ = to.shutdown(Shutdown::Both);
                        let _ = from.shutdown(Shutdown::Both);
                    });
                }
            }
        });
        Proxy { port, links }
    }

    pub fn hit(&self, mode: u8) {
        for l in self.links.lock().unwrap().drain(..) {
            l.store(mode, Ordering::SeqCst);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
