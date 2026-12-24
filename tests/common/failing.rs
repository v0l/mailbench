use mailbench::accounts::{AccountConfig, Credential};
use mailbench::autodetect::{Net, ServerSettings};
use mailbench::backend::Security;
use mailbench::dns::Srv;
use mailbench::store::{Keychain, StoreError};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
pub struct MemKeychain {
    map: RefCell<HashMap<String, Vec<u8>>>,
}

impl Keychain for MemKeychain {
    fn get(&self, a: &str) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.map.borrow().get(a).cloned())
    }
    fn set(&self, a: &str, s: &[u8]) -> Result<(), StoreError> {
        self.map.borrow_mut().insert(a.into(), s.to_vec());
        Ok(())
    }
    fn delete(&self, a: &str) -> Result<(), StoreError> {
        self.map.borrow_mut().remove(a);
        Ok(())
    }
}

pub struct NoNet;

impl Net for NoNet {
    fn get(&self, _: &str) -> Option<String> {
        None
    }
    fn srv(&self, _: &str) -> Vec<Srv> {
        Vec::new()
    }
    fn mx(&self, _: &str) -> Vec<String> {
        Vec::new()
    }
}

pub fn rejecting_imap() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let seen = connections.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            seen.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut out = stream.try_clone().unwrap();
                let mut input = BufReader::new(stream);
                let _ = out.write_all(b"* OK mock ready\r\n");
                loop {
                    let mut line = String::new();
                    if input.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut parts = line.trim().splitn(2, ' ');
                    let tag = parts.next().unwrap_or("").to_string();
                    let cmd = parts.next().unwrap_or("").to_uppercase();
                    let reply = if cmd.starts_with("CAPABILITY") {
                        format!("* CAPABILITY IMAP4rev1\r\n{tag} OK done\r\n")
                    } else if cmd.starts_with("LOGIN") || cmd.starts_with("AUTHENTICATE") {
                        format!("{tag} NO [AUTHENTICATIONFAILED] Invalid credentials\r\n")
                    } else {
                        format!("{tag} OK done\r\n")
                    };
                    if out.write_all(reply.as_bytes()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, connections)
}

pub fn work(port: u16) -> AccountConfig {
    AccountConfig {
        id: "a-imap".into(),
        name: "work".into(),
        display_name: String::new(),
        signature: String::new(),
        address: "me@work.test".into(),
        username: "me".into(),
        imap: ServerSettings::new("127.0.0.1", port, Security::Plain),
        smtp: ServerSettings::new("127.0.0.1", 1, Security::Plain),
        credential: Credential::Password("wrong".into()),
        backfill: Default::default(),
        notify: Default::default(),
        sync: Default::default(),
    }
}
