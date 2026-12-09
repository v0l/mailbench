# Tests

Integration tests that need docker start their own container through `tests/common/mod.rs`.

Stalwart runs as `mailbench-stalwart-<pid>` on free host ports for HTTP, IMAP and SMTP, read
with `common::sw_http()`, `common::sw_imap()` and `common::sw_smtp()`. The container is removed
when the test process exits, even if it is killed.

When docker is missing a test prints "docker missing, skipping" and returns early. Set
`MAILBENCH_REQUIRE_DOCKER=1` (CI does) to make that a failure instead for every container target.
