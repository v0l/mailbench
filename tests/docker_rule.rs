mod common;

#[test]
fn missing_docker_skips_when_not_required() {
    assert!(!common::docker_missing("greenmail", false));
}

#[test]
#[should_panic(expected = "docker is required for greenmail tests (MAILBENCH_REQUIRE_DOCKER=1)")]
fn missing_docker_fails_when_required() {
    common::docker_missing("greenmail", true);
}

#[test]
fn the_env_var_switches_the_rule() {
    let key = "MAILBENCH_REQUIRE_DOCKER";
    let before = std::env::var(key).ok();
    unsafe { std::env::remove_var(key) };
    assert!(!common::require_docker());
    unsafe { std::env::set_var(key, "0") };
    assert!(!common::require_docker());
    unsafe { std::env::set_var(key, "1") };
    assert!(common::require_docker());
    let unset_skips = std::panic::catch_unwind(|| common::docker_missing("dovecot", false));
    assert_eq!(unset_skips.ok(), Some(false));
    let set_fails =
        std::panic::catch_unwind(|| common::docker_missing("dovecot", common::require_docker()));
    assert!(set_fails.is_err());
    match before {
        Some(v) => unsafe { std::env::set_var(key, v) },
        None => unsafe { std::env::remove_var(key) },
    }
}
