use mailbench::selbench::{Kind, Plan, run};

#[test]
fn marking_read_while_a_sync_rebuilds_never_blocks_the_ui() {
    let report = run(&Plan {
        mailbox: 2000,
        selections: 6,
        kind: Kind::Plain,
        rows: 0,
        syncing: true,
    })
    .unwrap();
    assert_eq!(
        report.blocked_waits, 0,
        "marking {} messages read waited for a rebuild {} times",
        report.selections, report.blocked_waits
    );
}

const MAILBOX: u32 = 2000;
const SELECTIONS: u32 = 12;

#[test]
fn selecting_messages_never_rebuilds_the_cache_and_reads_each_body_once() {
    for kind in [Kind::Plain, Kind::Attachments, Kind::Thread] {
        let report = run(&Plan {
            mailbox: MAILBOX,
            selections: SELECTIONS,
            kind,
            rows: 100,
            syncing: false,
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
