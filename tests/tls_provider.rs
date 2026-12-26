use mailbench::backend::{NostrBackend, NostrConfig};

#[test]
fn a_nostr_account_can_make_a_tls_config_with_two_rustls_providers_built_in() {
    let secret = nostr_sdk::Keys::generate().secret_key().to_secret_hex();
    NostrBackend::new(NostrConfig::new(&secret, Vec::new())).unwrap();

    let _ = rustls::ClientConfig::builder();
}
