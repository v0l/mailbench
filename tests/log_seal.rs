mod common;

use common::failing::{MemKeychain, NoNet};
use mailbench::shell::{Env, Shell};
use mailbench::store::{KdfParams, Keychain, Store, Unlock};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

fn run_shell(dir: &Path, kc: &Rc<MemKeychain>, line: &str) -> [u8; 32] {
    drop(Store::create(&dir.join("mail.db"), Some(&**kc), None).unwrap());
    let env = Env {
        net: Arc::new(NoNet),
        opener: Arc::new(|_| {}),
    };
    let keychain: Rc<dyn Keychain> = kc.clone();
    let shell = Shell::new(dir.to_path_buf(), keychain, env, Some(KdfParams::fast()));
    log::info!(target: "mailbench", "{line}");
    log::logger().flush();
    drop(shell);
    log::info!(target: "mailbench", "after the {line} closed");
    log::logger().flush();
    let store = Store::open(&dir.join("mail.db"), &[Unlock::Keychain(&**kc)]).unwrap();
    mailbench::log::store_key(&store).unwrap()
}

#[test]
fn a_shell_seals_only_its_own_log_with_the_key_of_its_own_store() {
    let (real, own) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    unsafe { std::env::set_var("MAILBENCH_DATA", real.path()) };
    let real_plain = mailbench::log::path_in(real.path());
    std::fs::write(&real_plain, "the user's line\n").unwrap();
    let kc = Rc::new(MemKeychain::default());

    let first = run_shell(own.path(), &kc, "first store");

    assert_eq!(
        std::fs::read_to_string(&real_plain).unwrap(),
        "the user's line\n"
    );
    assert!(!real.path().join("log.sealed").exists());
    let read = mailbench::log::tail(own.path(), &first, usize::MAX).unwrap();
    assert!(read.lines.iter().any(|l| l.contains("first store")));
    assert!(
        read.lines
            .iter()
            .any(|l| l.contains("after the first store closed"))
    );

    std::fs::remove_file(own.path().join("mail.db")).unwrap();
    let second = run_shell(own.path(), &kc, "second store");

    assert_ne!(first, second);
    let read = mailbench::log::tail(own.path(), &second, usize::MAX).unwrap();
    assert!(read.lines.iter().any(|l| l.contains("second store")));
    let read = mailbench::log::tail(own.path(), &first, usize::MAX).unwrap();
    assert!(read.lines.iter().any(|l| l.contains("first store")));
}
