mod common;

use common::{relay_on, RELAY_PORT_COLLISION_RETRIES};

fn taken_port() -> (std::net::TcpListener, u16) {
    let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = holder.local_addr().unwrap().port();
    (holder, port)
}

#[test]
fn a_relay_whose_first_port_is_taken_starts_on_another_port() {
    let (_holder, taken) = taken_port();
    let (other_holder, other) = taken_port();
    drop(other_holder);
    let mut ports = vec![other, taken].into_iter().rev();
    let relay = mailbench::runtime::block_on(relay_on(
        || ports.next().unwrap(),
        RELAY_PORT_COLLISION_RETRIES,
    ));
    let url = mailbench::runtime::block_on(relay.url()).to_string();
    assert!(url.ends_with(&format!(":{other}")), "{url}");
    assert!(!url.ends_with(&format!(":{taken}")), "{url}");
}
