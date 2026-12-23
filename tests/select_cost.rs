use mailbench::selbench::{Kind, Plan, run};

const MAILBOX: u32 = 2000;
const SELECTIONS: u32 = 12;

#[test]
fn a_sync_change_to_a_few_messages_reads_only_those() {
    let report = run(&Plan {
        mailbox: MAILBOX,
        selections: 1,
        kind: Kind::Plain,
        rows: 100,
        syncing: false,
        changed: 3,
    })
    .unwrap();
    assert_eq!(report.rebuild_messages_read, 3);
}

#[test]
fn selecting_messages_never_rebuilds_the_cache_and_reads_each_body_once() {
    for kind in [Kind::Plain, Kind::Attachments, Kind::Thread] {
        let report = run(&Plan {
            mailbox: MAILBOX,
            selections: SELECTIONS,
            kind,
            rows: 100,
            syncing: false,
            changed: 0,
        })
        .unwrap();
        assert_eq!(
            report.builds,
            0,
            "{}: {} selections caused {} full cache builds",
            kind.name(),
            report.selections,
            report.builds
        );
        assert!(
            report.body_reads <= report.selections as u64,
            "{}: {} body reads for {} selections",
            kind.name(),
            report.body_reads,
            report.selections
        );
    }
}
