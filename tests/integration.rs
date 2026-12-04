//! Integration tests against a real Postgres. Gated behind
//! `--features integration` so plain `cargo test` doesn't try to
//! reach a server that isn't there. Bring the DB up with:
//!
//!   docker compose -f docker-compose.test.yml up -d --wait
//!   cargo test --features integration
//!   docker compose -f docker-compose.test.yml down
//!
//! The DSN is hard-wired to the host:port in the compose file. The
//! tests cover the batch mode end-to-end (exit code + stdout shape)
//! since that's the path real users can't exercise without Postgres.
//!
//! A test names what it creates with [`it_name`] (`pgman_it_<what>_<pid>`),
//! tables and databases alike, and the binary drops all of it when it
//! exits, along with anything a killed run left; what an earlier run left
//! is dropped when it starts, too. `PGMAN_IT_KEEP_TABLES=1` keeps them
//! for a post-mortem.

#![cfg(feature = "integration")]

use std::process::Command;

/// `pgman` with `HOME` and the XDG directories pointed at a scratch
/// directory, so no test reads, creates or re-permissions the real
/// `~/.config/pgman` and friends. A test that sets them again wins.
fn pgman() -> Command {
    let home = std::env::temp_dir().join(format!("pgman-test-home-{}", std::process::id()));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pgman"));
    cmd.env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"));
    cmd
}

/// DSN of the docker-compose postgres. Matches docker-compose.test.yml.
const DSN: &str = "postgres://pgman_test:pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable";

/// DSN of the compose file's streaming standby of [`DSN`].
const STANDBY_DSN: &str =
    "postgres://pgman_test:pgman_test@127.0.0.1:55433/pgman_test?sslmode=disable";

/// `pgman_it_<what>_<pid>`: the name a test gives a table, sequence or
/// view it creates. The pid makes runs in parallel (two worktrees) keep
/// apart, and it is how [`drop_test_relations`] knows what to drop.
fn it_name(what: &str) -> String {
    format!("pgman_it_{what}_{}", std::process::id())
}

/// The pid a `pgman_it_<what>_<pid>[_…]` relation was made under: the
/// first all-digit segment after the prefix. Not the last, since a test
/// may add its own numbered suffix (`…_<pid>_ev_24`).
fn test_relation_pid(name: &str) -> Option<u32> {
    name.strip_prefix("pgman_it_")?
        .split('_')
        .find(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))?
        .parse()
        .ok()
}

#[test]
fn test_relation_pid_reads_the_first_number_after_the_prefix() {
    assert_eq!(test_relation_pid("pgman_it_ct_123"), Some(123));
    assert_eq!(test_relation_pid("pgman_it_x_123_ev_24"), Some(123));
    assert_eq!(test_relation_pid("pgman_it_q--b_123"), Some(123));
    assert_eq!(test_relation_pid("pgman_it_versions"), None);
    assert_eq!(test_relation_pid("other_123"), None);
}

/// Drop the `pgman_it_*` relations [`is_stale`] picks: this process's,
/// and any left by a run that is no longer running (killed, or from
/// before this existed). The compose database is throwaway in CI, but a developer's copy
/// otherwise fills with them, crowding the schema browser and
/// completion when testing by hand. Errors are ignored: this is
/// housekeeping, and it runs at exit where nothing can report them.
async fn drop_test_relations() {
    let Ok(dsn) = pgman::conn::Dsn::parse(DSN) else {
        return;
    };
    // Writable: `connect_via` opens the read-only session pgman defaults to.
    let (notice_tx, _notices) = tokio::sync::mpsc::unbounded_channel();
    let (notification_tx, _notifications) = tokio::sync::mpsc::unbounded_channel();
    let Ok((client, _task)) =
        pgman::conn::connect_only(dsn, false, 3_000, notice_tx, notification_tx).await
    else {
        return;
    };
    let Ok(rows) = client
        .query(
            "SELECT c.relname, c.relkind::text FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'public' AND c.relname LIKE 'pgman\\_it\\_%' \
               AND c.relkind IN ('r', 'p', 'v', 'S') AND NOT c.relispartition",
            &[],
        )
        .await
    else {
        return;
    };
    let mut doomed: Vec<(String, String)> = rows
        .iter()
        .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)))
        .filter(|(name, _)| test_relation_pid(name).is_some_and(is_stale))
        .collect();
    // Views before the tables under them; sequences last, since a
    // table's CASCADE may already have taken its own.
    doomed.sort_by_key(|(_, kind)| match kind.as_str() {
        "v" => 0,
        "S" => 2,
        _ => 1,
    });
    for (name, kind) in doomed {
        let what = match kind.as_str() {
            "v" => "VIEW",
            "S" => "SEQUENCE",
            _ => "TABLE",
        };
        let name = name.replace('"', "\"\"");
        let _ = client
            .batch_execute(&format!("DROP {what} IF EXISTS \"{name}\" CASCADE"))
            .await;
    }
}

/// Whether the cleanup drops what run `pid` made: this run's own, or a
/// run's that is no longer running. A live pid's are left alone, so a
/// run in parallel (another worktree) keeps its tables and databases.
fn is_stale(pid: u32) -> bool {
    pid == std::process::id()
        || !Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

/// Which of `names` (databases on the server) the cleanup drops: a test's
/// (`pgman_it_<what>_<pid>[_…]`, a copy pgman made of one included) whose
/// pid is `stale`. Nothing without the `pgman_it_` prefix. Pure.
fn doomed_databases(names: &[String], stale: impl Fn(u32) -> bool) -> Vec<String> {
    names
        .iter()
        .filter(|n| test_relation_pid(n).is_some_and(&stale))
        .cloned()
        .collect()
}

#[test]
fn only_a_stale_test_database_is_dropped() {
    let names: Vec<String> = [
        "pgman_test",
        "pgman_noconnect",
        "postgres",
        "template1",
        "pgman_test_42",
        "app_pgman_it_x_42",
        "pgman_it_versions",
        "pgman_it_src_42",
        "pgman_it_src_42_pgman_copy_1792521719",
        "pgman_it_django_7",
    ]
    .map(String::from)
    .to_vec();
    assert_eq!(
        doomed_databases(&names, |pid| pid == 42),
        ["pgman_it_src_42", "pgman_it_src_42_pgman_copy_1792521719"]
    );
    assert!(doomed_databases(&names, |_| false).is_empty());
}

/// Drop the `pgman_it_*` databases [`doomed_databases`] picks: the
/// migration-tool probes' and the copy test's (and the copy pgman made of
/// it, when a failed run left one). `WITH (FORCE)`: a session a killed
/// run left on one would otherwise keep it. Errors are ignored, as in
/// [`drop_test_relations`].
async fn drop_test_databases() {
    let Ok(dsn) = pgman::conn::Dsn::parse(DSN) else {
        return;
    };
    let (notice_tx, _notices) = tokio::sync::mpsc::unbounded_channel();
    let (notification_tx, _notifications) = tokio::sync::mpsc::unbounded_channel();
    let Ok((client, _task)) =
        pgman::conn::connect_only(dsn, false, 30_000, notice_tx, notification_tx).await
    else {
        return;
    };
    let Ok(rows) = client
        .query(
            "SELECT datname FROM pg_database WHERE datname LIKE 'pgman\\_it\\_%'",
            &[],
        )
        .await
    else {
        return;
    };
    let names: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    for name in doomed_databases(&names, is_stale) {
        let name = name.replace('"', "\"\"");
        let _ = client
            .batch_execute(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
            .await;
    }
}

/// [`drop_test_relations`] and [`drop_test_databases`], on a thread and
/// a runtime of their own: at exit parts of std are already shut down on
/// the main thread, and before `main` nothing else is running yet.
fn clean_up_test_objects() {
    if std::env::var_os("PGMAN_IT_KEEP_TABLES").is_some() {
        return;
    }
    let worker = std::thread::spawn(|| {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            rt.block_on(async {
                drop_test_relations().await;
                drop_test_databases().await;
            });
        }
    });
    let _ = worker.join();
}

/// Before any test: what earlier runs left (a killed run, or one whose
/// exit cleanup didn't get to it).
#[ctor::ctor]
unsafe fn clean_up_test_objects_at_start() {
    clean_up_test_objects();
}

/// When the test binary exits, after every test: this run's own, and
/// anything a run that ended meanwhile left.
#[ctor::dtor]
unsafe fn clean_up_test_objects_at_exit() {
    clean_up_test_objects();
}

/// The start-of-run cleanup ran: no test database of a run that isn't
/// running is still there. A 2026-10-20 run left
/// `pgman_it_src_<pid>_pgman_copy_<stamp>` on the compose server, and the
/// migration-tool probe test never dropped its databases at all.
#[test]
fn no_earlier_runs_test_database_survives_the_start_of_a_run() {
    if std::env::var_os("PGMAN_IT_KEEP_TABLES").is_some() {
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let names: Vec<String> = rt.block_on(async {
        raw("pgman_test")
            .await
            .query(
                "SELECT datname FROM pg_database WHERE datname LIKE 'pgman\\_it\\_%'",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    });
    let me = std::process::id();
    let left = doomed_databases(&names, |pid| pid != me && is_stale(pid));
    assert!(left.is_empty(), "left by an earlier run: {left:?}");
}

/// Wait until the standby has replayed everything the primary had
/// written when this was called, or fail saying so: a test that reads
/// on the standby what it just made on the primary would otherwise race
/// replay, and fail as "does not exist".
async fn standby_caught_up() {
    let lsn: String = probe_client(DSN)
        .await
        .query_one("SELECT pg_current_wal_lsn()::text", &[])
        .await
        .unwrap()
        .get(0);
    let standby = probe_client(STANDBY_DSN).await;
    for _ in 0..1200 {
        let caught: bool = standby
            .query_one(
                &format!("SELECT pg_last_wal_replay_lsn() >= '{lsn}'::pg_lsn"),
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if caught {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the standby hadn't replayed up to {lsn} after 120 s");
}

/// A read-only probe connection to `dsn`.
async fn probe_client(dsn: &str) -> std::sync::Arc<tokio_postgres::Client> {
    pgman::conn::connect_via(pgman::conn::Dsn::parse(dsn).unwrap(), None, 10_000)
        .await
        .unwrap_or_else(|e| panic!("{dsn}: {e} (is the compose file's standby up?)"))
}

/// `pgman query 'SQL' --json` is `--batch --sql 'SQL' --format json`:
/// typed JSON rows on stdout, exit 0.
#[test]
fn query_alias_runs_one_statement_as_json() {
    let home = std::env::temp_dir().join(format!("pgman-query-alias-{}", std::process::id()));
    let out = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .args(["query", "SELECT 1 AS one, 'a' AS s", "--json", "--dsn", DSN])
        .output()
        .expect("spawn pgman");
    let _ = std::fs::remove_dir_all(&home);
    assert!(
        out.status.success(),
        "exit {:?}, stderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    assert_eq!(rows, serde_json::json!([{"one": 1, "s": "a"}]));
}

#[test]
fn batch_select_1_emits_csv_and_exits_zero() {
    let out = pgman()
        .args([
            "--batch",
            "--dsn",
            DSN,
            "--sql",
            "SELECT 1 AS one",
            "--format",
            "csv",
        ])
        .output()
        .expect("spawn pgman");
    assert!(
        out.status.success(),
        "exit {:?}, stderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("one"), "header should appear: {stdout}");
    assert!(stdout.contains("1"), "value should appear: {stdout}");
}

#[test]
fn batch_json_shape() {
    let out = pgman()
        .args([
            "--batch",
            "--dsn",
            DSN,
            "--sql",
            "SELECT 1 AS id, 'alice' AS name",
            "--format",
            "json",
        ])
        .output()
        .expect("spawn pgman");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    // `id` is an int4 column — a JSON number, not a quoted string.
    assert!(
        stdout.contains(r#""id":1"#) && stdout.contains(r#""name":"alice""#),
        "expected JSON shape; got {stdout}"
    );
}

#[test]
fn batch_json_types_null_bool_numbers_and_text() {
    // The exact reproduction from the JSON-typing fix: NULL must not
    // collapse into the same `""` an empty string gets, and numbers /
    // booleans must come back as JSON numbers/booleans rather than
    // stringified text.
    let out = pgman()
        .args([
            "--batch",
            "--dsn",
            DSN,
            "--sql",
            "select null::text as a, '' as b, 42 as c, true as d, 1.5 as e",
            "--format",
            "json",
        ])
        .output()
        .expect("spawn pgman");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.trim_end(),
        r#"[{"a":null,"b":"","c":42,"d":true,"e":1.5}]"#
    );
}

#[test]
fn batch_multistatement_routes_through_simple_query_protocol() {
    // A multi-statement input that `client.prepare()` rejects but
    // `batch_execute()` accepts. Exit success means the splitter
    // detected the multi-stmt shape correctly.
    //
    // `--yes` is required and is not incidental to the test. The safety
    // gate classifies a bare `BEGIN` as `Other` — it cannot tell what a
    // transaction will go on to do — so batch mode refuses it without
    // explicit confirmation. That refusal is the gate working. This test
    // is about statement splitting, so it confirms and moves on.
    //
    // The writable profile, because under a read-only one transaction
    // control in a script is refused outright, `--yes` or not (see
    // `batch_refuses_to_turn_the_read_only_session_writable`).
    let home = scratch_home("multistmt", WRITABLE_PROFILE);
    let out = batch_with_home(&home, &["--yes", "--sql", "BEGIN; SELECT 1; COMMIT"]);
    assert!(
        out.status.success(),
        "multi-statement batch should succeed; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn batch_query_failure_exits_one_and_writes_stderr() {
    let out = pgman()
        .args([
            "--batch",
            "--dsn",
            DSN,
            "--sql",
            "SELECT * FROM nonexistent_table_for_pgman_tests",
        ])
        .output()
        .expect("spawn pgman");
    // batch::run returns Ok(1) for query failure → exit code 1.
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("nonexistent_table_for_pgman_tests"),
        "stderr should name the offending relation: {stderr}"
    );
}

#[test]
fn batch_surfaces_server_notice_on_stderr() {
    // DO block with RAISE NOTICE — the connection driver's poll_message
    // loop should pick it up and route through the notice channel,
    // which the batch path drains to stderr.
    // `--yes` for the same reason as the multi-statement test above: a
    // `DO $$ .. $$` block is arbitrary PL/pgSQL, so the gate classifies
    // it `Other` and asks. This test is about notice routing. The
    // writable profile, because under a read-only one `DO` is refused
    // outright — its body is opaque to the classifier.
    let home = scratch_home("notice", WRITABLE_PROFILE);
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            "DO $$ BEGIN RAISE NOTICE 'pgman-test-notice'; END $$",
        ],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("pgman-test-notice"),
        "notice should land on stderr; got: {stderr:?}"
    );
    // Status flag carries the severity, surfaced via the `[SEVERITY] message` shape.
    assert!(
        stderr.contains("NOTICE"),
        "severity tag should appear; got: {stderr:?}"
    );
}

#[test]
fn batch_filters_control_characters_out_of_server_supplied_text() {
    // A `RAISE NOTICE` (or an error, or a cell in `--format expanded`)
    // carrying `ESC ] 0 ; pwned BEL` used to reach the terminal raw — an
    // OSC title-set, and anything else an escape sequence can do. `chr()`
    // builds the bytes server-side so this file carries none itself.
    let home = scratch_home("ctl-chars", WRITABLE_PROFILE);
    let cases: &[(&[&str], bool)] = &[
        (
            &[
                "--yes",
                "--sql",
                "DO $$ BEGIN RAISE NOTICE 'pgman-ctl-notice %', chr(27) || ']0;pwned' || chr(7); END $$",
            ],
            true,
        ),
        (
            &[
                "--yes",
                "--sql",
                "DO $$ BEGIN RAISE EXCEPTION 'pgman-ctl-error %', chr(27) || '[31m' || chr(7); END $$",
            ],
            false,
        ),
        (
            &[
                "--format",
                "expanded",
                "--sql",
                "SELECT chr(27) || ']0;pwned' || chr(7) AS \"pgman-ctl-cell\"",
            ],
            true,
        ),
    ];
    for (args, expect_success) in cases {
        let out = batch_with_home(&home, args);
        assert_eq!(
            out.status.success(),
            *expect_success,
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let all = [out.stdout.as_slice(), out.stderr.as_slice()].concat();
        let text = String::from_utf8_lossy(&all);
        assert!(
            text.contains("pgman-ctl"),
            "{args:?}: the text itself must still print: {text:?}"
        );
        assert!(
            !text.contains('\x1b') && !text.contains('\x07'),
            "{args:?}: control characters reached the terminal: {text:?}"
        );
    }
}

#[tokio::test]
async fn cancel_token_aborts_pg_sleep() {
    // End-to-end: run a long pg_sleep, send a real CancelRequest,
    // verify the query returns with a cancellation error before the
    // sleep completes. This is what Ctrl-C actually does — the
    // unit tests cover the routing; this one covers the wire.
    use pgman::conn::{connect_only, NoticeMsg, NotificationMsg};
    use std::time::{Duration, Instant};

    let dsn = pgman::conn::Dsn::parse(DSN).expect("parse DSN");
    let (notice_tx, _notice_rx) = tokio::sync::mpsc::unbounded_channel::<NoticeMsg>();
    let (notification_tx, _notification_rx) =
        tokio::sync::mpsc::unbounded_channel::<NotificationMsg>();
    let (client, _tunnel) = connect_only(dsn, false, 0, notice_tx, notification_tx)
        .await
        .expect("connect");

    let cancel = client.cancel_token();
    let started = Instant::now();
    // Schedule a cancel 200ms in; the sleep is for 10s so it can
    // only finish via the cancel.
    let cancel_handle = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = cancel.cancel_query(tokio_postgres::NoTls).await;
    });

    let res = pgman::conn::run_statement(&client, "SELECT pg_sleep(10)").await;
    let _ = cancel_handle.await;
    let elapsed = started.elapsed();

    assert!(
        res.is_err(),
        "pg_sleep should have been cancelled, but returned Ok"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "should have cancelled in well under 10s; took {elapsed:?}"
    );
    let err = res.unwrap_err().msg;
    assert!(
        err.to_lowercase().contains("cancel")
            || err.to_lowercase().contains("statement terminated"),
        "expected cancellation message; got: {err}"
    );
}

#[tokio::test]
async fn every_connection_identifies_itself_as_pgman_in_pg_stat_activity() {
    // `pg_stat_activity.application_name` is how a DBA tells pgman's
    // backend from the application pool's — and what the sessions
    // panel's `user/app` column shows for another pgman.
    use pgman::conn::{connect_only, NoticeMsg, NotificationMsg};

    let dsn = pgman::conn::Dsn::parse(DSN).expect("parse DSN");
    let (notice_tx, _notice_rx) = tokio::sync::mpsc::unbounded_channel::<NoticeMsg>();
    let (notification_tx, _notification_rx) =
        tokio::sync::mpsc::unbounded_channel::<NotificationMsg>();
    let (client, _tunnel) = connect_only(dsn, true, 0, notice_tx, notification_tx)
        .await
        .expect("connect");
    let grid = pgman::conn::run_statement(
        &client,
        "SELECT application_name FROM pg_stat_activity WHERE pid = pg_backend_pid()",
    )
    .await
    .expect("query pg_stat_activity");
    assert_eq!(
        grid.rows
            .first()
            .and_then(|r| r.first())
            .and_then(|c| c.as_deref()),
        Some(format!("pgman/{}", env!("CARGO_PKG_VERSION")).as_str()),
        "got: {:?}",
        grid.rows
    );
}

#[test]
fn batch_expanded_format_renders_one_record_per_block() {
    let out = pgman()
        .args([
            "--batch",
            "--dsn",
            DSN,
            "--sql",
            "SELECT 1 AS id, 'one' AS name UNION ALL SELECT 2, 'two' ORDER BY id",
            "--format",
            "expanded",
        ])
        .output()
        .expect("spawn pgman");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("RECORD 1"));
    assert!(stdout.contains("RECORD 2"));
    assert!(stdout.contains("id   | 1"));
    assert!(stdout.contains("name | one"));
}

/// The other half of the two `--yes` tests above, and the reason they
/// each carry a comment rather than a quietly-added flag.
///
/// Those two spent two months failing because the safety gate learned to
/// refuse `Other`-classified statements in batch mode after they were
/// written. Adding `--yes` fixes them, but it also means neither of them
/// exercises the refusal any more — and until now that refusal was
/// covered only by unit tests of `check_batch_safety`, never end-to-end
/// through the actual binary.
///
/// That gap is worth closing rather than assuming: a CLI path that skips
/// a safety gate its unit tests pass is a real and well-precedented bug.
/// So this pins that the *binary*, not just the function, refuses.
#[test]
fn batch_refuses_a_guarded_statement_without_yes() {
    // The writable profile: this test is about `Confirm` without `--yes`,
    // and under a read-only profile `DO` never gets as far as the
    // category guard (it is refused as opaque procedural code).
    let home = scratch_home("guarded-no-yes", WRITABLE_PROFILE);
    let out = batch_with_home(
        &home,
        &[
            "--sql",
            "DO $$ BEGIN RAISE NOTICE 'pgman-test-notice'; END $$",
        ],
    );

    assert!(
        !out.status.success(),
        "batch mode must REFUSE a guarded statement when --yes is absent, \
         but it exited 0"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("blocked by safety"),
        "the refusal must say why it refused: {stderr}"
    );
    assert!(
        stderr.contains("--yes"),
        "the refusal must tell the operator how to proceed: {stderr}"
    );
}

// --- the safety gate, end to end against a real server ------------------
//
// These are the security-review reproductions. They were reported as
// "`pgman --batch` with every guard at its default and only
// `read_only = false` still ran a `DROP TABLE`", so they are only worth
// anything if they run against a real Postgres with a real safety profile.
//
// pgman reads `$HOME/.config/pgman/safety.toml` (`util::config_dir`), so each
// test builds a throwaway HOME and writes its own profile there. The
// developer's real config is never read and never touched.

/// A scratch `HOME` containing `.config/pgman/safety.toml` with `body`.
/// Returned path is handed to the child process as `HOME`.
fn scratch_home(name: &str, body: &str) -> std::path::PathBuf {
    let home = scratch_home_without_profile(name);
    std::fs::write(home.join(".config/pgman/safety.toml"), body).expect("write safety.toml");
    home
}

/// A scratch `$HOME` with the config dir but NO `safety.toml` — the
/// built-in default profile, which is what a fresh install runs under.
fn scratch_home_without_profile(name: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("pgman-it-{name}-{}", std::process::id()));
    let cfg = home.join(".config/pgman");
    std::fs::create_dir_all(&cfg).expect("create scratch config dir");
    let _ = std::fs::remove_file(cfg.join("safety.toml"));
    home
}

/// Run `pgman --batch` with `HOME` pointed at a scratch profile.
fn batch_with_home(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    pgman()
        .env("HOME", home)
        // The GitHub runner exports XDG_CONFIG_HOME, and pgman honours
        // it over $HOME — so point all three XDG dirs at the scratch
        // home too, or the profile under it is never read.
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .args(["--batch", "--dsn", DSN])
        .args(args)
        .output()
        .expect("spawn pgman")
}

/// `batch_with_home`, against `dsn` instead of the default database.
fn batch_with_home_dsn(home: &std::path::Path, dsn: &str, args: &[&str]) -> std::process::Output {
    pgman()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .args(["--batch", "--dsn", dsn])
        .args(args)
        .output()
        .expect("spawn pgman")
}

/// `read_only = false`, everything else default — the exact profile the
/// security report used. `drop` is still `block` by default.
const WRITABLE_PROFILE: &str = "[default]\nread_only = false\n";

/// `true` if `table` is still there. Uses a separate, plainly-safe query.
fn table_exists(home: &std::path::Path, table: &str) -> bool {
    let out = batch_with_home(
        home,
        &[
            "--sql",
            &format!("SELECT to_regclass('{table}') IS NOT NULL AS present"),
            "--format",
            "csv",
        ],
    );
    assert!(
        out.status.success(),
        "existence probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The value row, not the whole output: the header `present` has a
    // `t` in it, and `contains('t')` made this probe answer "yes" to
    // everything — every "still exists after the refused DROP" assertion
    // built on it was unfalsifiable.
    // Booleans arrive over the text protocol as psql prints them: `t`
    // / `f` (they were `true` / `false` while the grid decoded them
    // client-side).
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value = stdout.lines().nth(1).unwrap_or("").trim();
    assert!(
        matches!(value, "t" | "f"),
        "existence probe must answer t or f, got {stdout:?}"
    );
    value == "t"
}

#[test]
fn batch_refuses_a_drop_hidden_behind_a_dollar_in_an_identifier() {
    let home = scratch_home("dollar", WRITABLE_PROFILE);
    let t = it_name("repro_dollar");
    // `a$b$c` is one identifier to Postgres. The splitter used to read `$b$`
    // as opening a dollar-quote, swallow the rest of the script into a
    // fragment that classified as SELECT, and hand the ORIGINAL string to
    // batch_execute — so all three statements ran under an `Allow`.
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE IF NOT EXISTS {t} (id int)"),
        ],
    );
    assert!(
        setup.status.success(),
        "setup failed: {}",
        String::from_utf8_lossy(&setup.stderr)
    );

    let out = batch_with_home(
        &home,
        &[
            "--sql",
            &format!("SELECT 1; SELECT 1 AS a$b$c; DROP TABLE {t}"),
        ],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "the DROP must be refused; exited 0 with stdout {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        stderr.contains("blocked by safety") && stderr.contains("DROP"),
        "the refusal must name the DROP: {stderr}"
    );
    assert!(table_exists(&home, &t), "the table must still be there");

    let _ = batch_with_home(&home, &["--yes", "--sql", &format!("DROP TABLE {t}")]);
}

#[test]
fn batch_refuses_a_drop_hidden_behind_a_quoted_identifier() {
    let home = scratch_home("quoted", WRITABLE_PROFILE);
    let (q, t) = (it_name("q--b"), it_name("repro_quoted"));
    // `"…q--b…"` is one identifier; the `--` inside it is part of the name. The
    // comment stripper used to eat it as a line comment along with the rest
    // of the line, and the DROP came back attached to a SELECT fragment.
    //
    // Both tables are created so that, had the guard missed it, the script
    // would have run clean and the DROP would genuinely have landed — the
    // test must not pass merely because Postgres errored first.
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!(
                r#"CREATE TABLE IF NOT EXISTS "{q}" (id int); CREATE TABLE IF NOT EXISTS {t} (id int)"#
            ),
        ],
    );
    assert!(
        setup.status.success(),
        "setup failed: {}",
        String::from_utf8_lossy(&setup.stderr)
    );

    let out = batch_with_home(
        &home,
        &[
            "--sql",
            &format!(r#"SELECT 1; SELECT * FROM "{q}"; DROP TABLE {t}"#),
        ],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "the DROP must be refused; exited 0 with stdout {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        stderr.contains("blocked by safety") && stderr.contains("DROP"),
        "the refusal must name the DROP: {stderr}"
    );
    assert!(table_exists(&home, &t), "the table must still be there");
    let _ = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!(r#"DROP TABLE {t}; DROP TABLE "{q}""#),
        ],
    );
}

/// The non-ASCII reproduction, live. `name` is the identifier byte sequence
/// under test; `table` is a scratch table the hidden `DROP` targets.
///
/// `é$b$c` is one identifier to Postgres — every byte from 0x80 up continues
/// an identifier — so the `$b$` in it opens nothing. pgman's lexer stopped the
/// identifier at the `é`, read `$b$…$b$` as a dollar-quoted body, swallowed the
/// `DROP` into it, classified the fragment `Select` -> `Allow`, and handed the
/// ORIGINAL script to `batch_execute`. Reproduced against this server: exit 0,
/// "batch executed", and the table gone, with `drop` still at its `block`
/// default.
fn assert_a_drop_hidden_behind_a_non_ascii_identifier_is_refused(
    slug: &str,
    name: &str,
    table: &str,
) {
    let home = scratch_home(slug, WRITABLE_PROFILE);
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE IF NOT EXISTS {table} (id int)"),
        ],
    );
    assert!(
        setup.status.success(),
        "setup failed: {}",
        String::from_utf8_lossy(&setup.stderr)
    );

    // The trailing `SELECT 1 AS x$b$y` closes the tag the old lexer thought it
    // had opened, so the script would have run clean: the test cannot pass
    // merely because Postgres errored first.
    let sql = format!("SELECT 1; SELECT 1 AS {name}$b$c; DROP TABLE {table}; SELECT 1 AS x$b$y");
    let out = batch_with_home(&home, &["--sql", &sql]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "the DROP must be refused; exited 0 with stdout {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        stderr.contains("blocked by safety") && stderr.contains("DROP"),
        "the refusal must name the DROP: {stderr}"
    );
    assert!(table_exists(&home, table), "the table must still be there");

    let _ = batch_with_home(
        &home,
        &["--yes", "--sql", &format!("DROP TABLE IF EXISTS {table}")],
    );
}

#[test]
fn batch_refuses_a_drop_hidden_behind_a_two_byte_identifier_character() {
    assert_a_drop_hidden_behind_a_non_ascii_identifier_is_refused(
        "nonascii2",
        "é",
        &it_name("repro_nonascii_two"),
    );
}

#[test]
fn batch_refuses_a_drop_hidden_behind_a_three_byte_identifier_character() {
    assert_a_drop_hidden_behind_a_non_ascii_identifier_is_refused(
        "nonascii3",
        "中",
        &it_name("repro_nonascii_three"),
    );
}

#[test]
fn batch_refuses_a_script_it_cannot_split_and_never_connects() {
    // An unterminated literal means the statement boundaries are a guess.
    // pgman refuses rather than guessing, and --yes does not buy a way past.
    let home = scratch_home("unsplittable", WRITABLE_PROFILE);
    let out = batch_with_home(&home, &["--yes", "--sql", "SELECT 1; SELECT 'oops"]);
    assert!(!out.status.success(), "an unverifiable script must not run");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("could not split this script safely"),
        "the refusal must say why: {stderr}"
    );
}

#[test]
fn batch_refuses_to_turn_the_read_only_session_writable() {
    // `read_only = true` is applied server-side, but the setting itself is a
    // plain session GUC — Postgres happily lets a script turn it off. The
    // client is the only thing standing in the way, so it has to be.
    let home = scratch_home("readonly", "[default]\nread_only = true\n");
    for sql in [
        "SET default_transaction_read_only = off",
        "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
        "SET default_transaction_read_only = off; SELECT 1",
        // `SET` spelled as a function call — classified a plain read once,
        // and run with no prompt.
        "SELECT set_config('default_transaction_read_only', 'off', false)",
        "SELECT set_config('transaction_read_only', 'off', true)",
        "SELECT pg_catalog.set_config('DEFAULT_TRANSACTION_READ_ONLY', 'off', false)",
        // A quoted GUC name is still the GUC.
        "SET \"transaction_read_only\" = off",
        "SET \"default_transaction_read_only\" TO off",
        // Procedural code is opaque: the `SET` inside is a dollar-quoted
        // string to the classifier.
        "DO $$ BEGIN SET default_transaction_read_only = off; END $$",
        "CALL pgman_it_no_such_procedure()",
        // Ending the transaction is what lets a lifted setting bite: the
        // next transaction begins under it. This one created its table.
        "SELECT set_config('default_transaction_read_only', 'off', false); \
         COMMIT; CREATE TABLE pgman_it_ro_escape(x int)",
        "SELECT 1; COMMIT; CREATE TABLE pgman_it_ro_escape(x int)",
        "SELECT 1; END; CREATE TABLE pgman_it_ro_escape(x int)",
        "BEGIN; SELECT 1",
        "SELECT 1; ROLLBACK",
        "START TRANSACTION; SELECT 1",
    ] {
        let out = batch_with_home(&home, &["--yes", "--sql", sql]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "{sql:?} must be refused even with --yes"
        );
        assert!(
            stderr.contains("read-only by safety.toml"),
            "{sql:?} must be refused for the right reason: {stderr}"
        );
    }
    // The floor is intact afterwards, and nothing landed.
    let out = batch_with_home(
        &home,
        &[
            "--sql",
            "SHOW default_transaction_read_only",
            "--format",
            "csv",
        ],
    );
    assert!(
        out.status.success(),
        "SHOW failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "default_transaction_read_only\non",
        "the session must still be read-only"
    );
    assert!(
        !table_exists(&home, "pgman_it_ro_escape"),
        "a table was created on a read-only profile"
    );
}

#[test]
fn batch_connect_failure_carries_the_same_hint_the_tui_shows() {
    // `--dsn` with a deliberately wrong password. The docker-compose
    // Postgres sets POSTGRES_PASSWORD, so host connections require
    // scram/md5 auth — a wrong password genuinely fails rather than
    // silently succeeding.
    let wrong =
        "postgres://pgman_test:definitely-the-wrong-password@127.0.0.1:55432/pgman_test?sslmode=disable";
    let out = pgman()
        .args(["--batch", "--dsn", wrong, "--sql", "SELECT 1"])
        .output()
        .expect("spawn pgman");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("connect failed:"), "got: {stderr}");
    assert!(
        stderr.contains("hint: wrong password"),
        "the batch path should carry the same hint conn::connect_hint gives the TUI: {stderr}"
    );
}

#[test]
fn batch_read_only_transaction_refusal_carries_the_configuration_hint() {
    // Distinct from `batch_refuses_to_turn_the_read_only_session_writable`
    // above: there, pgman's own client-side guard refuses a GUC-escape
    // attempt before anything reaches the server. Here the guard rails
    // let the statement through (`ddl` defaults to `confirm`, `--yes`
    // clears that) and it's Postgres itself that refuses — SQLSTATE
    // 25006 — because the session is `default_transaction_read_only =
    // on`. That refusal should carry the same "where does this come
    // from" hint.
    let home = scratch_home("readonly-server-refusal", "[default]\nread_only = true\n");
    let out = batch_with_home(
        &home,
        &["--yes", "--sql", "CREATE TABLE pgman_ro_hint_test (id int)"],
    );
    assert!(!out.status.success(), "the write must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.to_lowercase().contains("read-only transaction"),
        "the server's own message should show: {stderr}"
    );
    // The profile came from a file, so the hint names that file — the
    // scratch one, not whatever the developer has under their own $HOME.
    let path = home.join(".config/pgman/safety.toml");
    assert!(
        stderr.contains("hint:")
            && stderr.contains(&path.display().to_string())
            && stderr.contains("read_only")
            && stderr.contains("docs/configuration.md"),
        "got: {stderr}"
    );
    assert!(
        !stderr.contains("--init-config"),
        "with a file on disk the hint must not tell the operator to write one: {stderr}"
    );
}

/// A writable profile's write refused by the server — the compose
/// standby, or a transaction the script itself made read-only — is not
/// blamed on `safety.toml`: the hint says it isn't pgman's setting, and
/// names a standby among the suspects, since `--batch` doesn't ask.
#[test]
fn batch_read_only_refusal_under_a_writable_profile_does_not_blame_safety_toml() {
    let home = scratch_home("readonly-not-ours", WRITABLE_PROFILE);
    let standby = batch_with_home_dsn(
        &home,
        STANDBY_DSN,
        &[
            "--yes",
            "--sql",
            "CREATE TABLE pgman_it_ro_not_ours (id int)",
        ],
    );
    let in_script = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            "SET TRANSACTION READ ONLY; CREATE TABLE pgman_it_ro_not_ours (id int)",
        ],
    );
    for (what, out) in [("standby", standby), ("SET TRANSACTION", in_script)] {
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{what}: the write must be refused");
        assert!(
            stderr.contains("read-only transaction"),
            "{what}: the server's message: {stderr}"
        );
        assert!(
            stderr.contains(&format!(
                "hint: {}",
                pgman::conn::READ_ONLY_ELSEWHERE_OR_STANDBY_HINT
            )),
            "{what}: {stderr}"
        );
        assert!(
            !stderr.contains("read-only by safety.toml"),
            "{what}: {stderr}"
        );
    }
}

/// A database the project's `.pgman/pgman.toml` keeps read-only, under a
/// writable personal profile: the refusal names the project's file and
/// block, not a `safety.toml` section the operator's file doesn't have.
#[test]
fn batch_read_only_refusal_from_the_project_file_names_it() {
    let home = scratch_home("readonly-project", WRITABLE_PROFILE);
    std::fs::create_dir_all(home.join(".pgman")).unwrap();
    std::fs::write(
        home.join(".pgman/pgman.toml"),
        "[safety.databases.pgman_test]\nread_only = true\n",
    )
    .unwrap();
    let out = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .current_dir(&home)
        .args(["--batch", "--dsn", DSN, "--yes", "--sql"])
        .arg("CREATE TABLE pgman_it_ro_project (id int)")
        .output()
        .expect("spawn pgman");
    let _ = std::fs::remove_dir_all(home.join(".pgman"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the write must be refused: {stderr}");
    assert!(
        stderr.contains(
            "hint: read-only by .pgman/pgman.toml ([safety.databases.pgman_test]) — see docs/configuration.md"
        ),
        "{stderr}"
    );
    assert!(stderr.contains("safety.toml can't loosen it"), "{stderr}");
}

#[test]
fn batch_read_only_transaction_refusal_without_a_profile_says_how_to_get_one() {
    // Same server-side 25006 refusal, but under the built-in default
    // profile: there is no safety.toml, so naming one (with a full path)
    // sent the operator looking for a file that was not there. The hint
    // has to say read-only is the default and how to write the file.
    let home = scratch_home_without_profile("readonly-server-refusal-default");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            "CREATE TABLE pgman_ro_hint_default (id int)",
        ],
    );
    assert!(!out.status.success(), "the write must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.to_lowercase().contains("read-only transaction"),
        "the server's own message should show: {stderr}"
    );
    assert!(
        stderr.contains("hint: read-only by default · pgman --init-config writes safety.toml; set read_only = false for this database"),
        "got: {stderr}"
    );
    let path = home.join(".config/pgman/safety.toml");
    assert!(
        !stderr.contains(&path.display().to_string()),
        "must not name a file that does not exist: {stderr}"
    );
}

/// A statement ending in a `-- line comment` used to swallow the `;` the
/// re-join inserted, so `UPDATE … WHERE id=1 --` followed by `; OR true`
/// reached the server as `WHERE id=1 OR true` — past
/// `update_without_where = block`. Live: the rows must not all change.
#[test]
fn batch_cannot_widen_a_where_clause_through_a_trailing_comment() {
    let home = scratch_home("trailing-comment", WRITABLE_PROFILE);
    let t = it_name("repro_tc");
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!(
                "CREATE TABLE IF NOT EXISTS {t} (id int, v text); \
                 DELETE FROM {t} WHERE true; \
                 INSERT INTO {t} VALUES (1,'a'),(2,'b'),(3,'c')"
            ),
        ],
    );
    assert!(
        setup.status.success(),
        "setup failed: {}",
        String::from_utf8_lossy(&setup.stderr)
    );

    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("UPDATE {t} SET v='PWNED' WHERE id=1 --\n; OR true"),
        ],
    );
    // Either refused outright, or the second fragment (`OR true`) is a
    // syntax error that rolls the implicit transaction back. Never three
    // PWNED rows.
    let probe = batch_with_home(
        &home,
        &[
            "--sql",
            &format!("SELECT count(*) FROM {t} WHERE v = 'PWNED'"),
            "--format",
            "csv",
        ],
    );
    let pwned = String::from_utf8_lossy(&probe.stdout);
    assert!(
        !pwned.contains('3'),
        "the WHERE clause was widened: {pwned} (run stderr: {})",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The legitimate shape of the same script must still work: a statement
/// that ends in a comment, then another statement.
#[test]
fn batch_runs_a_script_whose_statement_ends_in_a_line_comment() {
    let home = scratch_home("trailing-comment-ok", WRITABLE_PROFILE);
    let t = it_name("repro_tc2");
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!(
                "CREATE TABLE IF NOT EXISTS {t} (id int); \
                 DELETE FROM {t} WHERE true; \
                 INSERT INTO {t} VALUES (1),(2)"
            ),
        ],
    );
    assert!(
        setup.status.success(),
        "{}",
        String::from_utf8_lossy(&setup.stderr)
    );
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("DELETE FROM {t} WHERE id=1 --x\n; INSERT INTO {t} VALUES (3)"),
        ],
    );
    assert!(
        out.status.success(),
        "a trailing comment must not break a script: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let probe = batch_with_home(
        &home,
        &[
            "--sql",
            &format!("SELECT string_agg(id::text, ',' ORDER BY id) FROM {t}"),
            "--format",
            "csv",
        ],
    );
    assert!(
        String::from_utf8_lossy(&probe.stdout).contains("2,3"),
        "expected rows 2,3: {}",
        String::from_utf8_lossy(&probe.stdout)
    );
}

/// The result-set path (the TUI grid and `--batch csv/tsv/expanded`
/// share `conn::run_statement`) renders every common column type the
/// way psql prints it. It used to decode only bool / int / float /
/// text over the binary protocol and print `?` for everything else —
/// timestamps, dates, numeric, uuid, json, arrays, intervals, bytea,
/// money, inet — in the grid and in the CSV alike.
#[test]
fn batch_csv_renders_every_common_column_type_as_psql_prints_it() {
    let out = pgman()
        .args([
            "--batch",
            "--dsn",
            DSN,
            "--format",
            "csv",
            "--sql",
            "SELECT '2024-05-06 07:08:09+00'::timestamptz AT TIME ZONE 'UTC' AS ts_utc, \
             '2024-05-06 07:08:09'::timestamp AS ts, \
             '2024-05-06'::date AS d, \
             '12:34:56'::time AS t, \
             1.50::numeric AS n, \
             '6ba7b810-9dad-11d1-80b4-00c04fd430c8'::uuid AS u, \
             '{\"a\":1}'::json AS j, \
             '{\"b\": 2}'::jsonb AS jb, \
             ARRAY[1,2]::int[] AS arr, \
             interval '1 day 02:00:00' AS iv, \
             '\\xdead'::bytea AS b, \
             12.34::money AS m, \
             '10.0.0.1'::inet AS ip, \
             42 AS i, 'x' AS s, true AS ok, NULL::text AS nul",
        ])
        .output()
        .expect("spawn pgman");
    assert!(
        out.status.success(),
        "exit {:?}, stderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines();
    let header = csv_fields(lines.next().expect("header row"));
    let cells = csv_fields(lines.next().expect("data row"));
    assert_eq!(
        cells.len(),
        header.len(),
        "row and header disagree on width: {stdout}"
    );
    assert!(
        !cells.iter().any(|c| c == "?"),
        "a cell rendered as `?` (undecodable type): {stdout}"
    );
    let expected = [
        "2024-05-06 07:08:09",
        "2024-05-06 07:08:09",
        "2024-05-06",
        "12:34:56",
        "1.50",
        "6ba7b810-9dad-11d1-80b4-00c04fd430c8",
        // json keeps its input spacing; jsonb normalises.
        "{\"a\":1}",
        "{\"b\": 2}",
        "{1,2}",
        "1 day 02:00:00",
        "\\xdead",
        "$12.34",
        "10.0.0.1",
        "42",
        "x",
        "t",
        "",
    ];
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(cells[i], *want, "column {i} ({}): {stdout}", header[i]);
    }
}

/// Split one CSV line the way `--format csv` writes it: `,`-separated,
/// a field holding `,` / `"` / newline wrapped in `"` with inner `"`
/// doubled. Test-side only; enough for one row of known shape.
fn csv_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cur.push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// The no-result-set branch is untouched by the text-protocol routing:
/// DDL and an `INSERT` without `RETURNING` still report the affected
/// count through the `status` column.
#[test]
fn batch_csv_non_row_statement_still_reports_the_affected_count() {
    let home = scratch_home("no-result-set", WRITABLE_PROFILE);
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--format",
            "csv",
            "--sql",
            "CREATE TEMP TABLE pgman_types_probe (id int)",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.starts_with("status\n0 row(s) affected"),
        "expected the status grid: {stdout}"
    );
}

/// Connect through the library (not the binary), read-only, with the
/// notice/notification channels left to drain into nothing.
async fn lib_client() -> (
    std::sync::Arc<tokio_postgres::Client>,
    Option<pgman::tunnel::SshTunnel>,
) {
    let (notice_tx, _notice_rx) = tokio::sync::mpsc::unbounded_channel();
    let (notification_tx, _notification_rx) = tokio::sync::mpsc::unbounded_channel();
    let dsn = pgman::conn::Dsn::parse(DSN).expect("test DSN parses");
    pgman::conn::connect_only(dsn, true, 30_000, notice_tx, notification_tx)
        .await
        .expect("connect to the compose postgres")
}

/// The cap is honoured and `truncated` says whether anything was past it
/// — including the boundary, where exactly `cap` rows is NOT truncated.
#[tokio::test]
async fn typed_capped_runner_stops_at_the_cap_and_says_so() {
    let (client, _tunnel) = lib_client().await;
    let sql = "SELECT g FROM generate_series(1, 10) g";
    for (cap, want_rows, want_truncated) in [
        (Some(3), 3, true),
        (Some(10), 10, false),
        (Some(11), 10, false),
        (None, 10, false),
    ] {
        let (typed, truncated) = pgman::conn::run_statement_typed_capped(&client, sql, cap)
            .await
            .expect("query runs");
        assert_eq!(typed.rows.len(), want_rows, "cap {cap:?}");
        assert_eq!(truncated, want_truncated, "cap {cap:?}");
    }
    // The connection is still usable after a stream was dropped mid-result.
    let (typed, _) = pgman::conn::run_statement_typed_capped(&client, "SELECT 1", Some(1))
        .await
        .expect("the connection survives a dropped stream");
    assert_eq!(typed.rows, vec![vec![Some("1".to_string())]]);
}

/// The panel loads (`T`, `L`) read through `run_query`, which used to
/// decode the binary wire itself and showed `?` for every type it had no
/// decoder for — NUMERIC (`pg_stat_statements` on some versions), dates,
/// arrays. Over the text wire each arrives as the server prints it.
#[tokio::test]
async fn panel_loads_render_every_column_type_as_the_server_prints_it() {
    let (client, _tunnel) = lib_client().await;
    let grid = pgman::conn::run_query(
        &client,
        "SELECT 1.50::numeric AS n, DATE '2024-05-06' AS d, \
         ARRAY[1,2] AS a, INTERVAL '90 minutes' AS i, NULL::numeric AS z, \
         2::int4 AS k, true AS b",
    )
    .await
    .expect("query runs");
    assert_eq!(grid.columns, ["n", "d", "a", "i", "z", "k", "b"]);
    assert_eq!(
        grid.rows,
        vec![vec![
            Some("1.50".to_string()),
            Some("2024-05-06".to_string()),
            Some("{1,2}".to_string()),
            Some("01:30:00".to_string()),
            None,
            Some("2".to_string()),
            Some("t".to_string())
        ]]
    );
    assert!(!grid.truncated);
}

/// Run each reconstructed query's `runnable_sql` and return its single
/// row's cells — the proof a reconstruction is SQL the server accepts
/// and means the value the log bound.
async fn run_reconstructed(
    queries: &[pgman::query::reconstruct::ReconstructedQuery],
) -> Vec<Vec<Option<String>>> {
    let (client, _tunnel) = lib_client().await;
    let mut rows = Vec::new();
    for q in queries {
        let grid = pgman::conn::run_query(&client, &q.runnable_sql)
            .await
            .unwrap_or_else(|e| panic!("{:?}: {e}", q.runnable_sql));
        assert_eq!(grid.rows.len(), 1, "{:?}", q.runnable_sql);
        rows.push(grid.rows[0].clone());
    }
    rows
}

/// A bound value with a newline in it continues on the log's next line;
/// the reconstruction runs and yields the value the backend was given.
#[tokio::test]
async fn a_postgres_log_parameter_with_a_newline_reconstructs_to_the_same_value() {
    let log = "\
2026-10-23 09:53:54.341 UTC [1869] LOG:  execute <unnamed>: select $1::int as id, $2::text as note
2026-10-23 09:53:54.341 UTC [1869] DETAIL:  parameters: $1 = '4', $2 = 'line one
\tline two\ttabbed'";
    let q = pgman::query::pglog::parse(log);
    assert_eq!(q.len(), 1, "{q:#?}");
    assert_eq!(
        run_reconstructed(&q).await,
        [vec![
            Some("4".to_string()),
            Some("line one\nline two\ttabbed".to_string())
        ]]
    );
}

/// A Hibernate 6 ARRAY bind (`Arrays.toString` form) reconstructs to an
/// array literal the server parses into the elements the app bound.
#[tokio::test]
async fn a_hibernate_array_bind_reconstructs_to_the_same_array() {
    let log = "\
[main] org.hibernate.SQL : select (?::text[])[4] as fourth, cardinality(?::text[]) as n, (?::text[])[3] is null as third_null
[main] org.hibernate.orm.jdbc.bind : binding parameter (1:ARRAY) <- [[a, b c, null, it's \"q\" \\x, {x}]]
[main] org.hibernate.orm.jdbc.bind : binding parameter (2:ARRAY) <- [[a, b c, null, it's \"q\" \\x, {x}]]
[main] org.hibernate.orm.jdbc.bind : binding parameter (3:ARRAY) <- [[a, b c, null, it's \"q\" \\x, {x}]]";
    let q = pgman::query::hibernate::parse(log);
    assert_eq!(q.len(), 1, "{q:#?}");
    assert_eq!(
        run_reconstructed(&q).await,
        [vec![
            Some("it's \"q\" \\x".to_string()),
            Some("5".to_string()),
            Some("t".to_string())
        ]]
    );
}

/// datasource-proxy logs its values untyped; quoted, the server still
/// casts each to what the statement compares it with.
#[tokio::test]
async fn a_datasource_proxy_line_reconstructs_to_sql_the_server_runs() {
    let log = "Name:dataSource, Connection:1, Time:3, Success:True, Type:Prepared, Batch:False, QuerySize:1, BatchSize:0, Query:[\"select ? = 2107 as a, ? is null as b, ? as c\"], Params:[(2107,null,it's)]";
    let q = pgman::query::proxylog::parse(log);
    assert_eq!(q.len(), 1, "{q:#?}");
    assert_eq!(
        run_reconstructed(&q).await,
        [vec![
            Some("t".to_string()),
            Some("t".to_string()),
            Some("it's".to_string())
        ]]
    );
}

/// Drive `pgman mcp serve` over stdio: send `requests` (one frame each),
/// close stdin, and return every frame it wrote. Every stdout line must
/// parse as JSON — stdout is protocol only.
fn mcp_session(
    home: &std::path::Path,
    cwd: &std::path::Path,
    extra: &[&str],
    requests: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    mcp_session_env(home, cwd, extra, &[], requests)
}

/// [`mcp_session`] with extra environment variables for the server.
fn mcp_session_env(
    home: &std::path::Path,
    cwd: &std::path::Path,
    extra: &[&str],
    env: &[(&str, std::ffi::OsString)],
    requests: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    use std::io::Write;
    let mut child = pgman()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .current_dir(cwd)
        .args(["mcp", "serve"])
        .args(extra)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn pgman mcp serve");
    {
        let mut stdin = child.stdin.take().unwrap();
        for r in requests {
            writeln!(stdin, "{r}").unwrap();
        }
    }
    let out = child.wait_with_output().expect("mcp serve exits");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| {
            serde_json::from_str(l).unwrap_or_else(|e| panic!("non-JSON on stdout ({e}): {l}"))
        })
        .collect()
}

/// [`mcp_session_env`], but each request waits for the reply before the
/// next is sent — for behaviour that depends on order across calls.
fn mcp_session_env_sequential(
    home: &std::path::Path,
    env: &[(&str, std::ffi::OsString)],
    requests: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    use std::io::{BufRead, Write};
    let mut child = pgman()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .current_dir(home)
        .args(["mcp", "serve"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn pgman mcp serve");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut frames = Vec::new();
    for r in requests {
        writeln!(stdin, "{r}").unwrap();
        loop {
            let mut line = String::new();
            assert!(
                stdout.read_line(&mut line).unwrap() > 0,
                "server closed early"
            );
            let v: serde_json::Value = serde_json::from_str(&line).unwrap();
            let done = v["id"] == r["id"];
            frames.push(v);
            if done {
                break;
            }
        }
    }
    drop(stdin);
    assert!(child.wait().unwrap().success());
    frames
}

fn tool_call(id: u64, name: &str, args: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": name, "arguments": args}})
}

/// The reply with `id`, as (text, isError). Calls run concurrently, so
/// replies arrive in any order.
fn reply(frames: &[serde_json::Value], id: u64) -> (String, bool) {
    let f = frames
        .iter()
        .find(|f| f["id"] == id)
        .unwrap_or_else(|| panic!("no reply to {id}: {frames:?}"));
    (
        f["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string(),
        f["result"]["isError"].as_bool().unwrap(),
    )
}

/// A personal connection to the compose postgres. The profile is
/// WRITABLE on purpose: MCP must be read-only regardless.
fn mcp_home(name: &str) -> std::path::PathBuf {
    let home = scratch_home(name, WRITABLE_PROFILE);
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"test\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    home
}

#[test]
fn mcp_query_returns_typed_rows_and_says_when_it_truncated() {
    let home = mcp_home("mcp-rows");
    let frames = mcp_session(
        &home,
        &home,
        &[],
        &[tool_call(
            1,
            "query",
            serde_json::json!({"connection": "test", "max_rows": 2,
                "sql": "SELECT g AS n, NULL::text AS t FROM generate_series(1, 5) g"}),
        )],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v["rows"],
        serde_json::json!([{"n": 1, "t": null}, {"n": 2, "t": null}])
    );
    assert_eq!(v["truncated"], true);
    assert!(
        v.get("replica").is_none(),
        "a direct connection gets no replica report: {text}"
    );
}

/// The read-only floor holds server-side, not just in the classifier:
/// `nextval` passes the guards (it is a SELECT) and the server refuses it.
#[test]
fn mcp_query_is_read_only_even_under_a_writable_profile() {
    let home = mcp_home("mcp-ro");
    let seq = it_name("mcp_seq");
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE SEQUENCE IF NOT EXISTS {seq}"),
        ],
    );
    assert!(
        setup.status.success(),
        "{}",
        String::from_utf8_lossy(&setup.stderr)
    );
    let frames = mcp_session(
        &home,
        &home,
        &[],
        &[
            tool_call(
                1,
                "query",
                serde_json::json!({"connection": "test",
                "sql": format!("SELECT nextval('{seq}')")}),
            ),
            tool_call(
                2,
                "query",
                serde_json::json!({"connection": "test",
                "sql": "CREATE TABLE pgman_mcp_should_not_exist (id int)"}),
            ),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(is_error, "nextval ran: {text}");
    assert!(text.contains("read-only"), "{text}");
    // It says why, and where a write goes instead.
    assert!(
        text.contains("hint:") && text.contains("apply_patches"),
        "{text}"
    );
    let (text, is_error) = reply(&frames, 2);
    assert!(is_error, "CREATE ran: {text}");
    assert!(!table_exists(&home, "pgman_mcp_should_not_exist"));
}

/// A connection the checkout declares is listed and refused until the
/// server is started with `--project-connections`.
#[test]
fn mcp_discovered_connections_need_the_flag() {
    let home = mcp_home("mcp-discovered");
    let checkout = home.join("checkout");
    std::fs::create_dir_all(checkout.join(".pgman")).unwrap();
    std::fs::write(
        checkout.join(".pgman/pgman.toml"),
        format!("[[connections]]\nname = \"proj\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    let ask = [
        tool_call(1, "connections", serde_json::json!({})),
        tool_call(
            2,
            "query",
            serde_json::json!({"connection": "proj", "sql": "SELECT 1"}),
        ),
    ];
    let frames = mcp_session(&home, &checkout, &[], &ask);
    let (text, _) = reply(&frames, 1);
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let proj = v["connections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "proj")
        .expect("listed");
    assert_eq!(proj["usable"], false);
    assert!(
        !text.contains("pgman_test:pgman_test"),
        "password leaked: {text}"
    );
    let (text, is_error) = reply(&frames, 2);
    assert!(is_error && text.contains("--project-connections"), "{text}");

    let frames = mcp_session(&home, &checkout, &["--project-connections"], &ask[1..]);
    let (text, is_error) = reply(&frames, 2);
    assert!(!is_error, "{text}");
}

/// A real session holding a lock on a table shows up in `sessions_locks`
/// scoped to that table, with the lock named — and its long-open
/// transaction is reported even without the table filter.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_sessions_locks_reports_a_lock_holder_on_the_named_table() {
    let home = mcp_home("mcp-locks");
    let t = it_name("mcp_locked");
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE IF NOT EXISTS {t} (id int)"),
        ],
    );
    assert!(
        setup.status.success(),
        "{}",
        String::from_utf8_lossy(&setup.stderr)
    );

    // Hold an open transaction with a lock on the table while MCP looks.
    let (notice_tx, _n) = tokio::sync::mpsc::unbounded_channel();
    let (notification_tx, _m) = tokio::sync::mpsc::unbounded_channel();
    let dsn = pgman::conn::Dsn::parse(DSN).unwrap();
    let (holder, _t) = pgman::conn::connect_only(dsn, false, 30_000, notice_tx, notification_tx)
        .await
        .unwrap();
    holder
        .batch_execute(&format!("BEGIN; LOCK TABLE {t} IN SHARE MODE"))
        .await
        .unwrap();
    let pid: i32 = holder
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);

    let home2 = home.clone();
    let t2 = t.clone();
    let frames = tokio::task::spawn_blocking(move || {
        mcp_session(
            &home2,
            &home2,
            &[],
            &[
                tool_call(
                    1,
                    "sessions_locks",
                    serde_json::json!({"connection": "test",
                    "tables": [t2], "min_xact_age_secs": 3600}),
                ),
                tool_call(
                    2,
                    "sessions_locks",
                    serde_json::json!({"connection": "test",
                    "min_xact_age_secs": 0}),
                ),
                tool_call(
                    3,
                    "sessions_locks",
                    serde_json::json!({"connection": "test",
                    "tables": [format!("x'; DROP TABLE {t2}; --")]}),
                ),
            ],
        )
    })
    .await
    .unwrap();
    holder.batch_execute("ROLLBACK").await.unwrap();

    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["server_is_replica"], false);
    let row = v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["pid"] == pid)
        .unwrap_or_else(|| panic!("lock holder {pid} not reported: {text}"));
    assert!(
        row["locks_on_tables"]
            .as_str()
            .unwrap()
            .contains(&format!("{t} ShareLock")),
        "{row}"
    );

    let (text, _) = reply(&frames, 2);
    assert!(
        text.contains(&format!("\"pid\":{pid}")),
        "open transaction not reported: {text}"
    );

    let (text, is_error) = reply(&frames, 3);
    assert!(
        is_error && text.contains("not a plain table name"),
        "{text}"
    );
    assert!(table_exists(&home, &t));
}

/// `pending_patches` end to end: a version table holding 1 and 2, and a
/// patch directory with 1–3 plus a file that forgot its version row.
#[test]
fn mcp_pending_patches_reports_what_the_database_has_not_recorded() {
    let home = mcp_home("mcp-patches");
    let t = it_name("dbversion");
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!(
                "CREATE TABLE IF NOT EXISTS {t} (scriptId int, description text); \
                 DELETE FROM {t} WHERE TRUE; \
                 INSERT INTO {t} VALUES (1, 'one'), (2, 'two')"
            ),
        ],
    );
    assert!(
        setup.status.success(),
        "{}",
        String::from_utf8_lossy(&setup.stderr)
    );
    let checkout = home.join("checkout");
    let dir = checkout.join("schema_updates");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(checkout.join(".pgman")).unwrap();
    std::fs::write(
        checkout.join(".pgman/pgman.toml"),
        format!("[patches]\ndir = \"schema_updates\"\ntable = \"{t}\"\ncolumn = \"scriptId\"\n"),
    )
    .unwrap();
    for (file, body) in [
        ("001-a.sql", format!("INSERT INTO {t} (scriptId, description) VALUES (1, 'a');")),
        ("002-b.sql", format!("INSERT INTO {t} (scriptId, description) VALUES (2, 'b');")),
        ("003-c.sql", format!("-- pending\nINSERT INTO {t} (scriptId, description)\n  VALUES (3, 'c, with a comma');")),
        ("004-d.sql", "ALTER TABLE x ADD COLUMN y int;".to_string()),
    ] {
        std::fs::write(dir.join(file), body).unwrap();
    }
    let frames = mcp_session(
        &home,
        &checkout,
        &[],
        &[
            tool_call(
                1,
                "pending_patches",
                serde_json::json!({"connection": "test"}),
            ),
            tool_call(
                2,
                "pending_patches",
                serde_json::json!({"connection": "test", "dir": ".."}),
            ),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["applied_max"], 2);
    assert_eq!(
        v["pending"],
        serde_json::json!([{"file": "003-c.sql", "id": 3, "filename_number": 3}])
    );
    assert_eq!(v["unversioned_recent"][0]["file"], "004-d.sql");
    let (text, is_error) = reply(&frames, 2);
    assert!(is_error && text.contains("outside"), "{text}");
}

/// `ref` compares the patch files at a commit, not the working tree;
/// a working-tree read in a repository says what isn't committed; with
/// no [patches] block, an environments.toml version_table inside the
/// project supplies the settings, and says so.
#[test]
fn mcp_pending_patches_reads_a_ref_and_warns_about_the_working_tree() {
    let home = mcp_home("mcp-patches-ref");
    let t = it_name("refversion");
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!(
                "CREATE TABLE IF NOT EXISTS {t} (scriptId int); DELETE FROM {t} WHERE TRUE; \
                 INSERT INTO {t} VALUES (1)"
            ),
        ],
    );
    assert!(
        setup.status.success(),
        "{}",
        String::from_utf8_lossy(&setup.stderr)
    );
    let checkout = home.join("checkout");
    let dir = checkout.join("db/patches");
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&checkout)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.test")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !git(&["init", "-q", "-b", "main"]) {
        eprintln!("skipped: no git");
        return;
    }
    let row = |id: i64| format!("INSERT INTO {t} (scriptId) VALUES ({id});");
    std::fs::write(dir.join("001-a.sql"), row(1)).unwrap();
    std::fs::write(dir.join("002-b.sql"), row(2)).unwrap();
    assert!(git(&["add", "."]) && git(&["commit", "-q", "-m", "one"]) && git(&["tag", "v1"]));
    std::fs::write(dir.join("003-c.sql"), row(3)).unwrap();
    // No [patches] block: environments.toml's version_table names the
    // directory inside this checkout.
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        format!(
            "[[environments]]\nname = \"staging\"\nsource = {{ kind = \"static\", connections = [\"test\"] }}\n\
             version_table = {{ table = \"{t}\", column = \"scriptId\", patches = \"{}\" }}\n",
            dir.display()
        ),
    )
    .unwrap();
    let frames = mcp_session(
        &home,
        &checkout,
        &[],
        &[
            tool_call(
                1,
                "pending_patches",
                serde_json::json!({"connection": "test"}),
            ),
            tool_call(
                2,
                "pending_patches",
                serde_json::json!({"connection": "test", "ref": "v1"}),
            ),
            tool_call(
                3,
                "pending_patches",
                serde_json::json!({"connection": "test", "ref": "--output=x"}),
            ),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let pending: Vec<&str> = v["pending"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["file"].as_str().unwrap())
        .collect();
    assert_eq!(pending, ["002-b.sql", "003-c.sql"]);
    assert_eq!(v["source"], "working tree");
    assert!(
        v["source_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w == "not committed: 003-c.sql"),
        "{text}"
    );
    assert!(
        v["settings_from"].as_str().unwrap().contains("staging"),
        "{text}"
    );
    assert_eq!(
        v["dir"].as_str().map(|d| d.ends_with("db/patches")),
        Some(true),
        "{text}"
    );

    let (text, is_error) = reply(&frames, 2);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let pending: Vec<&str> = v["pending"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["file"].as_str().unwrap())
        .collect();
    assert_eq!(pending, ["002-b.sql"]);
    assert_eq!(v["source"]["ref"], "v1");
    assert_eq!(v["source"]["commit"].as_str().map(str::len), Some(40));
    assert_eq!(v["source_warnings"], serde_json::json!([]));

    let (text, is_error) = reply(&frames, 3);
    assert!(is_error && text.contains("starts with '-'"), "{text}");
}

/// A fake `aws` CLI on the server's PATH: logs its arguments, answers
/// `sts get-caller-identity` with `$FAKE_AWS_ACCOUNT` and
/// `secretsmanager get-secret-value` with credentials for the compose
/// postgres. Returns the PATH to use and the log file.
#[cfg(unix)]
fn fake_aws(home: &std::path::Path) -> (std::ffi::OsString, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let bin = home.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = home.join("aws-calls.log");
    let _ = std::fs::remove_file(&log);
    let script = bin.join("aws");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$1 $2\" in\n  \"sts get-caller-identity\") echo \"$FAKE_AWS_ACCOUNT\" ;;\n  \"secretsmanager get-secret-value\") echo '{{\"username\":\"pgman_test\",\"password\":\"pgman_test\",\"engine\":\"postgres\"}}' ;;\n  \"rds describe-db-instances\") cat \"$FAKE_RDS_JSON\" ;;\n  \"rds describe-db-log-files\") echo '{{\"DescribeDBLogFiles\":[{{\"LogFileName\":\"error/postgresql.log.1\",\"LastWritten\":1}}]}}' ;;\n  \"rds download-db-log-file-portion\") printf '%s' '{{\"LogFileData\":\"2026-10-19 20:54:06 UTC:10.0.0.1(1):ledger@ledger:[14]:ERROR:  permission denied for database rdsadmin\\n2026-10-19 20:54:06 UTC:10.0.0.1(1):ledger@ledger:[14]:STATEMENT:  select secret\"}}' ;;\n  \"rds describe-db-engine-versions\") echo '{{\"DBEngineVersions\":[{{\"ValidUpgradeTarget\":[{{\"EngineVersion\":\"16.15\",\"IsMajorVersionUpgrade\":false}},{{\"EngineVersion\":\"18.6\",\"IsMajorVersionUpgrade\":true}}]}}]}}' ;;\n  \"secretsmanager list-secrets\") echo '{{\"SecretList\":[{{\"Name\":\"demo/database/ledger/credentials\"}},{{\"Name\":\"demo/database/ledger_replica/credentials\"}},{{\"Name\":\"demo-database-password\"}}]}}' ;;\n  \"ec2 describe-instances\") echo '{{\"Reservations\":[{{\"Instances\":[{{\"InstanceId\":\"i-1\",\"VpcId\":\"vpc-1\",\"PublicDnsName\":\"bastion.example.com\"}}]}}]}}' ;;\n  \"configure get\") echo us-west-1 ;;\n  *) echo \"unexpected: $*\" >&2; exit 1 ;;\nesac\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = std::ffi::OsString::from(&bin);
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    (path, log)
}

/// The password comes from the secret, read through the aws CLI with the
/// account checked first — and a wrong account stops before the secret
/// is read. A primary serves only sessions_locks.
#[cfg(unix)]
#[test]
fn mcp_secret_connections_read_the_secret_and_respect_the_role() {
    let home = scratch_home("mcp-secret", WRITABLE_PROFILE);
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        "[[connections]]\nname = \"replica\"\nurl = \"postgres://127.0.0.1:55432/pgman_test?sslmode=disable\"\n\
         secret = \"test/database/pgman/credentials\"\naws_region = \"us-west-1\"\n\
         aws_account = \"210987654321\"\nrole = \"replica\"\n\
         [[connections]]\nname = \"primary\"\nurl = \"postgres://127.0.0.1:55432/pgman_test?sslmode=disable\"\n\
         secret = \"test/database/pgman/credentials\"\nrole = \"primary\"\n",
    )
    .unwrap();
    let (path, log) = fake_aws(&home);
    let run = |account: &str, requests: &[serde_json::Value]| {
        mcp_session_env(
            &home,
            &home,
            &[],
            &[("PATH", path.clone()), ("FAKE_AWS_ACCOUNT", account.into())],
            requests,
        )
    };

    let frames = run(
        "210987654321",
        &[
            tool_call(
                1,
                "query",
                serde_json::json!({"connection": "replica", "sql": "SELECT current_user AS u"}),
            ),
            tool_call(2, "connections", serde_json::json!({})),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    assert!(text.contains("\"u\":\"pgman_test\""), "{text}");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("sts get-caller-identity"), "{calls}");
    assert!(
        calls.contains(
            "secretsmanager get-secret-value --secret-id test/database/pgman/credentials"
        ),
        "{calls}"
    );
    let (text, _) = reply(&frames, 2);
    assert!(
        text.contains("Secrets Manager") && text.contains("\"role\":\"replica\""),
        "{text}"
    );

    std::fs::remove_file(&log).unwrap();
    let frames = run(
        "111111111111",
        &[tool_call(
            1,
            "query",
            serde_json::json!({"connection": "replica", "sql": "SELECT 1"}),
        )],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(is_error && text.contains("111111111111"), "{text}");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        !calls.contains("secretsmanager"),
        "secret read despite the wrong account: {calls}"
    );

    let frames = run(
        "210987654321",
        &[
            tool_call(
                1,
                "query",
                serde_json::json!({"connection": "primary", "sql": "SELECT 1"}),
            ),
            tool_call(
                2,
                "sessions_locks",
                serde_json::json!({"connection": "primary"}),
            ),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(is_error && text.contains("PRIMARY"), "{text}");
    let (text, is_error) = reply(&frames, 2);
    assert!(!is_error, "{text}");
}

/// `environments` end to end with the fake aws CLI: the account is
/// checked before instances are listed, a matched primary brings its
/// replica, and a wrong account lists nothing.
#[cfg(unix)]
#[test]
fn mcp_environments_lists_rds_instances_with_their_replicas() {
    let home = scratch_home("mcp-envs", WRITABLE_PROFILE);
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        "[[environments]]\nname = \"demo\"\ndatabases = [\"ledger\", \"ledgerlog\"]\n\
         source = { kind = \"rds\", instances = [\"demo\"], region = \"us-west-1\", account = \"210987654321\" }\n",
    )
    .unwrap();
    let rds = home.join("rds.json");
    std::fs::write(
        &rds,
        r#"{"DBInstances": [
          {"DBInstanceIdentifier": "demo", "Engine": "postgres", "EngineVersion": "16.10", "DBInstanceStatus": "available",
           "DBInstanceClass": "db.t4g.medium", "Endpoint": {"Address": "demo.x.rds.amazonaws.com", "Port": 5432},
           "ReadReplicaDBInstanceIdentifiers": ["demo-read-only-replica"], "DBName": "ledger"},
          {"DBInstanceIdentifier": "demo-read-only-replica", "Engine": "postgres", "EngineVersion": "16.10",
           "DBInstanceStatus": "available", "DBInstanceClass": "db.t4g.medium",
           "Endpoint": {"Address": "demo-read-only-replica.x.rds.amazonaws.com", "Port": 5432},
           "ReadReplicaSourceDBInstanceIdentifier": "demo", "DBName": "ledger"},
          {"DBInstanceIdentifier": "production", "Engine": "postgres", "EngineVersion": "16.10",
           "DBInstanceStatus": "available", "DBInstanceClass": "db.t4g.medium", "DBName": "prod"}
        ]}"#,
    )
    .unwrap();
    let (path, log) = fake_aws(&home);
    let run = |account: &str| {
        mcp_session_env(
            &home,
            &home,
            &[],
            &[
                ("PATH", path.clone()),
                ("FAKE_AWS_ACCOUNT", account.into()),
                ("FAKE_RDS_JSON", rds.clone().into()),
            ],
            &[tool_call(1, "environments", serde_json::json!({}))],
        )
    };

    let frames = run("210987654321");
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let rows: Vec<(String, String, String)> = v["environments"][0]["databases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["server"].as_str().unwrap().to_string(),
                d["database"].as_str().unwrap().to_string(),
                d["role"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("demo".into(), "ledger".into(), "primary".into()),
            (
                "demo-read-only-replica".into(),
                "ledger".into(),
                "replica".into()
            ),
            ("demo".into(), "ledgerlog".into(), "primary".into()),
            (
                "demo-read-only-replica".into(),
                "ledgerlog".into(),
                "replica".into()
            ),
        ]
    );
    assert_eq!(
        v["environments"][0]["databases"][0]["engine"], "postgres 16.10 (↑16.15 · 18.6)",
        "{text}"
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        calls.matches("describe-db-engine-versions").count(),
        1,
        "one lookup per engine version, not per instance: {calls}"
    );
    let sts = calls
        .find("sts get-caller-identity")
        .expect("account checked");
    let rds_call = calls
        .find("rds describe-db-instances")
        .expect("instances listed");
    assert!(sts < rds_call, "account must be checked first: {calls}");

    std::fs::remove_file(&log).unwrap();
    let frames = run("111111111111");
    let (text, _) = reply(&frames, 1);
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(
        v["environments"][0]["error"]
            .as_str()
            .unwrap()
            .contains("111111111111"),
        "{text}"
    );
    assert!(v["environments"][0]["databases"]
        .as_array()
        .unwrap()
        .is_empty());
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        !calls.contains("rds describe"),
        "listed despite the wrong account: {calls}"
    );
}

/// A `primary` connection may answer "did the patch land?" but still not
/// run client SQL; a `replica` connection that is really a primary says
/// so in every result.
#[test]
fn mcp_roles_primary_verifies_patches_and_a_false_replica_is_flagged() {
    let home = scratch_home("mcp-roles", WRITABLE_PROFILE);
    let t = it_name("dbversion_roles");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"primary\"\nurl = \"{DSN}\"\nrole = \"primary\"\n\
             [[connections]]\nname = \"not-really-a-replica\"\nurl = \"{DSN}\"\nrole = \"replica\"\n"
        ),
    )
    .unwrap();
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!(
                "CREATE TABLE IF NOT EXISTS {t} (scriptId int); \
                 DELETE FROM {t} WHERE TRUE; \
                 INSERT INTO {t} VALUES (1)"
            ),
        ],
    );
    assert!(
        setup.status.success(),
        "{}",
        String::from_utf8_lossy(&setup.stderr)
    );
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("001-a.sql"),
        format!("INSERT INTO {t} (scriptId) VALUES (1);"),
    )
    .unwrap();
    std::fs::write(
        dir.join("002-b.sql"),
        format!("INSERT INTO {t} (scriptId) VALUES (2);"),
    )
    .unwrap();
    let patches = serde_json::json!({"dir": "patches", "table": t, "column": "scriptId"});
    let mut on_primary = patches.clone();
    on_primary["connection"] = "primary".into();
    let mut on_replica = patches;
    on_replica["connection"] = "not-really-a-replica".into();
    let frames = mcp_session(
        &home,
        &home,
        &[],
        &[
            tool_call(1, "pending_patches", on_primary),
            tool_call(
                2,
                "query",
                serde_json::json!({"connection": "primary", "sql": "SELECT 1"}),
            ),
            tool_call(3, "pending_patches", on_replica),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["pending"][0]["id"], 2);
    assert!(
        v.get("replica").is_none(),
        "no replica report on a primary: {text}"
    );
    let (text, is_error) = reply(&frames, 2);
    assert!(is_error && text.contains("PRIMARY"), "{text}");
    let (text, is_error) = reply(&frames, 3);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["replica"]["in_recovery"], false);
    assert!(
        v["replica"]["note"]
            .as_str()
            .unwrap()
            .contains("NOT in recovery"),
        "{text}"
    );
}

/// `pgman env discover` proposes from the account and saves only when
/// asked, appending; a second save of the same environment is refused.
/// No secret value is ever read.
#[cfg(unix)]
#[test]
fn env_discover_proposes_then_appends_on_save() {
    let home = scratch_home("env-discover", WRITABLE_PROFILE);
    let cfg = home.join(".config/pgman/environments.toml");
    std::fs::write(
        &cfg,
        "# mine\n[[environments]]\nname = \"prod\"\nsource = { kind = \"rds\", instances = [\"production\"] }\n",
    )
    .unwrap();
    let rds = home.join("rds.json");
    std::fs::write(
        &rds,
        r#"{"DBInstances": [
          {"DBInstanceIdentifier": "demo", "Engine": "postgres", "EngineVersion": "16.10", "DBInstanceStatus": "available",
           "DBInstanceClass": "db.t4g.medium", "Endpoint": {"Address": "demo.x.rds.amazonaws.com", "Port": 5432},
           "ReadReplicaDBInstanceIdentifiers": ["demo-read-only-replica"], "DBName": "ledger", "DBSubnetGroup": {"VpcId": "vpc-1"}},
          {"DBInstanceIdentifier": "demo-read-only-replica", "Engine": "postgres", "EngineVersion": "16.10",
           "DBInstanceStatus": "available", "DBInstanceClass": "db.t4g.medium",
           "Endpoint": {"Address": "demo-read-only-replica.x.rds.amazonaws.com", "Port": 5432},
           "ReadReplicaSourceDBInstanceIdentifier": "demo", "DBName": "ledger", "DBSubnetGroup": {"VpcId": "vpc-1"}},
          {"DBInstanceIdentifier": "production", "Engine": "postgres", "EngineVersion": "16.10",
           "DBInstanceStatus": "available", "DBInstanceClass": "db.t4g.medium", "DBName": "prod"}
        ]}"#,
    )
    .unwrap();
    let (path, log) = fake_aws(&home);
    let run = |args: &[&str]| {
        pgman()
            .env("PATH", &path)
            .env("FAKE_AWS_ACCOUNT", "210987654321")
            .env("FAKE_RDS_JSON", &rds)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .current_dir(&home)
            .args(["env", "discover"])
            .args(args)
            .output()
            .expect("spawn pgman env discover")
    };

    let out = run(&[]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("# discovered in AWS account 210987654321, us-west-1"),
        "{text}"
    );
    assert!(
        text.contains("ssh_tunnel = \"bastion.example.com\""),
        "{text}"
    );
    assert!(
        text.contains("\"demo-read-only-replica\" = \"demo/database/ledger_replica/credentials\""),
        "{text}"
    );
    assert!(
        text.contains("# production: already covered by environment \"prod\""),
        "{text}"
    );
    assert!(
        !text.contains("demo-database-password"),
        "never a master-password secret: {text}"
    );
    assert!(
        std::fs::read_to_string(&cfg)
            .unwrap()
            .ends_with("instances = [\"production\"] }\n"),
        "printing saves nothing"
    );

    let out = run(&["--save"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("added demo to "));
    let saved = std::fs::read_to_string(&cfg).unwrap();
    assert!(
        saved.starts_with("# mine\n[[environments]]\nname = \"prod\""),
        "kept: {saved}"
    );
    assert!(saved.contains("name = \"demo\""), "{saved}");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let out = run(&["--save", "demo"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("already covered by environment \"demo\"")
    );
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        saved,
        "a refused save writes nothing"
    );

    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        !calls.contains("get-secret-value"),
        "no secret value read: {calls}"
    );
}

/// Over MCP: discovery proposes and writes nothing; save appends the named
/// proposal; a covered one, or any save under --read-only, is refused.
#[cfg(unix)]
#[test]
fn mcp_environments_discover_and_save() {
    let home = scratch_home("mcp-env-save", WRITABLE_PROFILE);
    let cfg = home.join(".config/pgman/environments.toml");
    let _ = std::fs::remove_file(&cfg);
    let rds = home.join("rds.json");
    std::fs::write(
        &rds,
        r#"{"DBInstances": [
          {"DBInstanceIdentifier": "demo", "Engine": "postgres", "EngineVersion": "16.10", "DBInstanceStatus": "available",
           "DBInstanceClass": "db.t4g.medium", "Endpoint": {"Address": "demo.x.rds.amazonaws.com", "Port": 5432},
           "DBName": "ledger", "DBSubnetGroup": {"VpcId": "vpc-1"}}
        ]}"#,
    )
    .unwrap();
    let (path, log) = fake_aws(&home);
    let run = |extra: &[&str], requests: &[serde_json::Value]| {
        mcp_session_env(
            &home,
            &home,
            extra,
            &[
                ("PATH", path.clone()),
                ("FAKE_AWS_ACCOUNT", "210987654321".into()),
                ("FAKE_RDS_JSON", rds.clone().into()),
            ],
            requests,
        )
    };

    let frames = run(
        &[],
        &[tool_call(1, "environments_discover", serde_json::json!({}))],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["discovered_in"], "AWS account 210987654321, us-west-1");
    assert_eq!(v["proposals"][0]["name"], "demo");
    let toml = v["proposals"][0]["toml"].as_str().unwrap();
    assert!(
        toml.contains("\"demo\" = \"demo/database/ledger/credentials\""),
        "{toml}"
    );
    assert!(!cfg.exists(), "discovery writes nothing");

    let frames = run(
        &["--read-only"],
        &[tool_call(
            1,
            "environments_save",
            serde_json::json!({"names": ["demo"]}),
        )],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(is_error && text.contains("--read-only"), "{text}");
    assert!(!cfg.exists(), "--read-only saves nothing");

    let frames = run(
        &[],
        &[
            tool_call(
                1,
                "environments_save",
                serde_json::json!({"names": ["demo"]}),
            ),
            tool_call(
                2,
                "environments_save",
                serde_json::json!({"names": ["demo"]}),
            ),
            tool_call(
                3,
                "environments_save",
                serde_json::json!({"names": ["nope"]}),
            ),
        ],
    );
    // Calls run concurrently: whichever of 1 and 2 lands first adds demo,
    // and the other finds it covered. Never both — that was a lost update.
    let (a, b) = (reply(&frames, 1), reply(&frames, 2));
    let (added, refused) = if a.1 { (b, a) } else { (a, b) };
    assert!(!added.1, "{added:?} / {refused:?}");
    assert!(added.0.contains("\"added\":[\"demo\"]"), "{}", added.0);
    assert!(
        refused.1 && refused.0.contains("already covered"),
        "{}",
        refused.0
    );
    let saved = std::fs::read_to_string(&cfg).unwrap();
    assert_eq!(saved.matches("name = \"demo\"").count(), 1, "{saved}");
    let (text, is_error) = reply(&frames, 3);
    assert!(
        is_error && text.contains("no proposed environment"),
        "{text}"
    );
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), saved);

    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        !calls.contains("get-secret-value"),
        "no secret value read: {calls}"
    );
}

/// A save in another process waits for the lock, then lands.
#[cfg(unix)]
#[test]
fn env_discover_save_waits_for_another_process_holding_the_lock() {
    let home = scratch_home("env-lock", WRITABLE_PROFILE);
    let cfg = home.join(".config/pgman/environments.toml");
    let _ = std::fs::remove_file(&cfg);
    let rds = home.join("rds.json");
    std::fs::write(
        &rds,
        r#"{"DBInstances": [{"DBInstanceIdentifier": "demo", "Engine": "postgres", "EngineVersion": "16.10",
           "DBInstanceStatus": "available", "DBInstanceClass": "db.t4g.medium",
           "Endpoint": {"Address": "demo.x.rds.amazonaws.com", "Port": 5432}, "DBName": "ledger"}]}"#,
    )
    .unwrap();
    let (path, _log) = fake_aws(&home);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join(".config/pgman/.environments.toml.lock"))
        .unwrap();
    lock.lock().unwrap();
    let mut child = pgman()
        .env("PATH", &path)
        .env("FAKE_AWS_ACCOUNT", "210987654321")
        .env("FAKE_RDS_JSON", &rds)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .args(["env", "discover", "--save"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(
        child.try_wait().unwrap().is_none(),
        "still waiting for the lock"
    );
    assert!(
        !cfg.exists(),
        "nothing written while another process holds it"
    );
    lock.unlock().unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("added demo"));
    assert!(std::fs::read_to_string(&cfg)
        .unwrap()
        .contains("name = \"demo\""));
}

/// A probe against a real server: version and recovery from the status
/// read, the patch level from the version table, pending from the patch
/// files. Read-only: the table is set up beforehand.
#[test]
fn environment_probe_reads_version_patch_level_and_pending() {
    let home = scratch_home("env-probe", WRITABLE_PROFILE);
    // A table of this run's own: the profile blocks DROP, and the test
    // database is a throwaway container.
    let table = format!("pgman_it_versions_{}", std::process::id());
    let setup = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!(
                "CREATE TABLE {table} (id int); INSERT INTO {table} (id) VALUES (1), (3); \
                 CREATE TABLE {table}_text (id text); \
                 INSERT INTO {table}_text (id) VALUES ('1.2'), ('1.10'), (NULL)"
            ),
        ],
    );
    assert!(
        setup.status.success(),
        "{}",
        String::from_utf8_lossy(&setup.stderr)
    );
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    for id in 1..=3 {
        std::fs::write(
            dir.join(format!("{id:03}.sql")),
            format!("INSERT INTO {table} (id) VALUES ({id});\n"),
        )
        .unwrap();
    }
    let target = |table: &str, databases: &[&str]| pgman::inventory::EnvReport {
        name: "local".into(),
        source: "test".into(),
        targets: vec![pgman::inventory::Target {
            database: "pgman_test".into(),
            server: "local".into(),
            role: pgman::mcp::connections::Role::Direct,
            replica_of: None,
            host: None,
            port: None,
            engine: None,
            status: None,
            class: None,
            multi_az: None,
            connect: Ok(pgman::inventory::ConnectSpec {
                dsn: pgman::conn::Dsn::parse(DSN).unwrap(),
                secret: None,
                password_env: None,
            }),
        }],
        error: None,
        profile: None,
        probe: Some(pgman::inventory::ProbeSettings {
            version_table: Some(pgman::inventory::VersionTable {
                table: table.into(),
                column: "id".into(),
                patches: Some(dir.display().to_string()),
                databases: databases.iter().map(|d| d.to_string()).collect(),
            }),
            ..Default::default()
        }),
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let probe = |table: &str, databases: &[&str]| {
        rt.block_on(pgman::inventory::probe::run(
            target(table, databases),
            std::sync::Arc::new(|_| panic!("no secret configured")),
        ))
        .remove(0)
        .expect("connected, not via a replica")
        .expect("probe answered")
    };

    let p = probe(&table, &[]);
    assert!(p.server_version.is_some(), "{p:?}");
    assert_eq!(p.in_recovery, Some(false));
    assert_eq!(p.schema_version, Some(3));
    assert_eq!(p.pending, Some(1), "002 is not recorded");
    assert_eq!(p.schema_error, None);

    // A missing version table spoils only the patch level.
    let p = probe("pgman_it_no_such_table", &[]);
    assert!(p.server_version.is_some());
    assert!(
        p.schema_error
            .as_deref()
            .unwrap()
            .contains("does not exist"),
        "{p:?}"
    );
    assert_eq!(p.schema_version, None);

    // Named for other databases only: not read here, so no error.
    let p = probe("pgman_it_no_such_table", &["some_other_db"]);
    assert_eq!((p.schema_version, &p.schema_error), (None, &None), "{p:?}");
    assert!(p.server_version.is_some());
    let p = probe(&table, &["pgman_test"]);
    assert_eq!(p.schema_version, Some(3), "named: read");

    // A text column of ids that aren't integers: the highest shown as
    // written, not an error.
    let p = probe(&format!("{table}_text"), &[]);
    assert_eq!(
        (p.schema_version, p.schema_label.as_deref(), &p.schema_error),
        (None, Some("1.10"), &None),
        "{p:?}"
    );
}

/// Over MCP, `probe: true` reads the databases of environments that
/// opted in, and leaves the others alone; without it nothing connects.
#[cfg(unix)]
#[test]
fn mcp_environments_probe_reads_opted_in_environments_only() {
    let home = scratch_home("mcp-env-probe", WRITABLE_PROFILE);
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        "[[connections]]\nname = \"local\"\nurl = \"postgres://pgman_test:pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\n",
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        "[[environments]]\nname = \"probed\"\nsource = { kind = \"static\", connections = [\"local\"] }\nprobe = true\n\
         [[environments]]\nname = \"quiet\"\nsource = { kind = \"static\", connections = [\"local\"] }\n",
    )
    .unwrap();
    let frames = mcp_session_env(
        &home,
        &home,
        &[],
        &[],
        &[
            tool_call(1, "environments", serde_json::json!({"probe": true})),
            tool_call(2, "environments", serde_json::json!({})),
            tool_call(3, "environments", serde_json::json!({"probe": "yes"})),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let probe = &v["environments"][0]["databases"][0]["probe"];
    assert!(probe["server_version"].is_string(), "{text}");
    assert_eq!(probe["in_recovery"], false, "{text}");
    assert!(
        probe["sessions"].as_i64().unwrap() >= 1,
        "the probe's own session counts: {text}"
    );
    assert!(probe["size"].is_string(), "{text}");
    assert!(v["environments"][1]["probe"]
        .as_str()
        .unwrap()
        .starts_with("not enabled"));
    let (text, _) = reply(&frames, 2);
    assert!(
        !text.contains("server_version"),
        "nothing connects unasked: {text}"
    );
    let (text, is_error) = reply(&frames, 3);
    assert!(is_error && text.contains("'probe' must be"), "{text}");
}

/// A stand-in `ssh` on PATH: logs each launch, then forwards its `-L`
/// port to the target, so a tunnelled connection reaches the test
/// Postgres without an ssh server.
#[cfg(unix)]
fn fake_ssh(home: &std::path::Path) -> (std::ffi::OsString, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let bin = home.join("fakessh");
    std::fs::create_dir_all(&bin).unwrap();
    let log = home.join("ssh-launches.log");
    let _ = std::fs::remove_file(&log);
    let script = bin.join("ssh");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import socket, sys, threading
open({log:?}, "a").write(" ".join(sys.argv[1:]) + "\n")
fwd = sys.argv[sys.argv.index("-L") + 1].split(":")
lport, host, port = int(fwd[1]), fwd[2], int(fwd[3])
srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", lport)); srv.listen(16)
def pipe(a, b):
    try:
        while True:
            d = a.recv(65536)
            if not d: break
            b.sendall(d)
    except OSError: pass
    finally:
        for s in (a, b):
            try: s.close()
            except OSError: pass
while True:
    c, _ = srv.accept()
    u = socket.create_connection((host, port))
    threading.Thread(target=pipe, args=(c, u), daemon=True).start()
    threading.Thread(target=pipe, args=(u, c), daemon=True).start()
"#,
            log = log.display().to_string()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = std::ffi::OsString::from(&bin);
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    (path, log)
}

/// Two calls to a tunnelled connection share one ssh: the tunnel stays
/// open between calls, while each call still gets a fresh read-only
/// session.
#[cfg(unix)]
#[test]
fn mcp_reuses_one_tunnel_across_calls() {
    let home = scratch_home("mcp-tunnel-reuse", WRITABLE_PROFILE);
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        "[[connections]]\nname = \"via\"\nurl = \"postgres://pgman_test:pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\n\
         ssh_tunnel = \"bastion.example\"\n",
    )
    .unwrap();
    let (path, log) = fake_ssh(&home);
    let frames = mcp_session_env(
        &home,
        &home,
        &[],
        &[("PATH", path)],
        &[tool_call(
            1,
            "query",
            serde_json::json!({"connection": "via", "sql": "SELECT pg_backend_pid() AS pid"}),
        )],
    );
    let (first, is_error) = reply(&frames, 1);
    assert!(!is_error, "{first}");
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
    // A second session of the server is a second process: it opens its
    // own. Within one server, calls share the tunnel:
    let (path, log) = fake_ssh(&home);
    let frames = mcp_session_env_sequential(
        &home,
        &[("PATH", path)],
        &[
            tool_call(
                1,
                "query",
                serde_json::json!({"connection": "via", "sql": "SELECT pg_backend_pid() AS pid"}),
            ),
            tool_call(
                2,
                "query",
                serde_json::json!({"connection": "via", "sql": "SELECT pg_backend_pid() AS pid"}),
            ),
        ],
    );
    let (a, e1) = reply(&frames, 1);
    let (b, e2) = reply(&frames, 2);
    assert!(!e1 && !e2, "{a}\n{b}");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().lines().count(),
        1,
        "one ssh for both calls"
    );
    assert_ne!(a, b, "a fresh backend (session) per call");
}

/// RDS has a database nobody may connect to (`rdsadmin`), and sizing it
/// fails. Connecting as a user like that must still work: the start
/// card's list was failing the whole connection.
#[test]
fn connecting_works_when_a_database_on_the_server_refuses_connect() {
    let home = scratch_home("noconnect", WRITABLE_PROFILE);
    shared_role("pgman_lim", "pgman_lim");
    for sql in [
        "CREATE DATABASE pgman_noconnect",
        "REVOKE CONNECT ON DATABASE pgman_noconnect FROM PUBLIC",
    ] {
        // CREATE DATABASE fails harmlessly once the database exists.
        let _ = batch_with_home(&home, &["--yes", "--sql", sql]);
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let dsn = pgman::conn::Dsn::parse(
        "postgres://pgman_lim:pgman_lim@127.0.0.1:55432/pgman_test?sslmode=disable",
    )
    .unwrap();
    let booted = rt.block_on(async {
        let (notice_tx, _n) = tokio::sync::mpsc::unbounded_channel();
        let (notification_tx, _m) = tokio::sync::mpsc::unbounded_channel();
        pgman::conn::connect_and_bootstrap(
            dsn,
            true,
            5_000,
            pgman::conn::BOOTSTRAP_SQL.to_string(),
            notice_tx,
            notification_tx,
        )
        .await
    });
    let booted = booted.unwrap_or_else(|e| panic!("connect failed: {e}"));
    let names: Vec<&str> = booted
        .grid
        .rows
        .iter()
        .map(|r| pgman::grid::cell_text(&r[0]))
        .collect();
    assert!(names.contains(&"pgman_test"), "{names:?}");
    assert!(
        names.contains(&"pgman_noconnect"),
        "listed, just not sized: {names:?}"
    );

    // And a list that fails outright still leaves a connection.
    let dsn = pgman::conn::Dsn::parse(
        "postgres://pgman_lim:pgman_lim@127.0.0.1:55432/pgman_test?sslmode=disable",
    )
    .unwrap();
    let booted = rt.block_on(async {
        let (notice_tx, _n) = tokio::sync::mpsc::unbounded_channel();
        let (notification_tx, _m) = tokio::sync::mpsc::unbounded_channel();
        pgman::conn::connect_and_bootstrap(
            dsn,
            true,
            5_000,
            "select 1/0".to_string(),
            notice_tx,
            notification_tx,
        )
        .await
    });
    let booted = booted.unwrap_or_else(|e| panic!("a failed list failed the connection: {e}"));
    assert!(booted.grid.rows.is_empty());
}

/// Every connect asks the server whether it is a standby: the compose
/// file's streaming standby says yes, the primary no.
#[test]
fn connect_and_bootstrap_reports_whether_the_server_is_a_standby() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    for (dsn, want) in [(DSN, Some(false)), (STANDBY_DSN, Some(true))] {
        let booted = rt.block_on(async {
            let (notice_tx, _n) = tokio::sync::mpsc::unbounded_channel();
            let (notification_tx, _m) = tokio::sync::mpsc::unbounded_channel();
            pgman::conn::connect_and_bootstrap(
                pgman::conn::Dsn::parse(dsn).unwrap(),
                true,
                5_000,
                pgman::conn::BOOTSTRAP_SQL.to_string(),
                notice_tx,
                notification_tx,
            )
            .await
        });
        let booted = booted.unwrap_or_else(|e| panic!("{dsn}: {e}"));
        assert_eq!(booted.in_recovery, want, "{dsn}");
        assert_ne!(booted.server_version, "unknown", "{dsn}");
    }
}

/// Booted writable, a standby's session is still made read-only on the
/// server, before the operator can run anything: the pin the header
/// shows is the server's too. A writable primary stays writable.
#[test]
fn a_standby_booted_writable_is_read_only_on_the_server() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    for (dsn, want) in [(DSN, "off"), (STANDBY_DSN, "on")] {
        let shown = rt.block_on(async {
            let (notice_tx, _n) = tokio::sync::mpsc::unbounded_channel();
            let (notification_tx, _m) = tokio::sync::mpsc::unbounded_channel();
            let booted = pgman::conn::connect_and_bootstrap(
                pgman::conn::Dsn::parse(dsn).unwrap(),
                false,
                5_000,
                pgman::conn::BOOTSTRAP_SQL.to_string(),
                notice_tx,
                notification_tx,
            )
            .await
            .unwrap_or_else(|e| panic!("{dsn}: {e}"));
            booted
                .client
                .query_one("SHOW default_transaction_read_only", &[])
                .await
                .unwrap()
                .get::<_, String>(0)
        });
        assert_eq!(shown, want, "{dsn}");
    }
}

/// Held by a test that takes an `ACCESS EXCLUSIVE` lock on a catalog: it
/// stalls every catalog read on the server, so two such tests here must
/// not overlap, and each must hold it only briefly. (A panic poisons
/// it; the next test takes it all the same.)
static CATALOG_LOCKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn catalog_locks() -> std::sync::MutexGuard<'static, ()> {
    CATALOG_LOCKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// `connect_and_bootstrap` with no statement_timeout, as a profile with
/// `statement_timeout_ms = 0` connects: nothing but pgman's own bound
/// stops a read that waits for a lock.
async fn bootstrap_unbounded() -> (pgman::conn::Booted, std::time::Duration) {
    let (notice_tx, _n) = tokio::sync::mpsc::unbounded_channel();
    let (notification_tx, _m) = tokio::sync::mpsc::unbounded_channel();
    let started = std::time::Instant::now();
    let booted = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        pgman::conn::connect_and_bootstrap(
            pgman::conn::Dsn::parse(DSN).unwrap(),
            true,
            0,
            pgman::conn::BOOTSTRAP_SQL.to_string(),
            notice_tx,
            notification_tx,
        ),
    )
    .await
    .expect("the bootstrap returns behind a lock")
    .expect("and connects");
    (booted, started.elapsed())
}

/// Another session's ACCESS EXCLUSIVE lock — a migration's ALTER, a
/// TRUNCATE in an open transaction — used to hold the connect at
/// "connecting…" for good: sizing the table and `pg_get_indexdef` on
/// its index queue behind the lock. Now the fetch skips what the lock
/// covers, at once, and says which lock and whose; the rest of the
/// schema is there, and the session's `lock_timeout` is as it was.
///
/// Then a lock the fetch cannot see coming — on the catalog the
/// partitions read uses (held only for the ~2 s the bootstrap waits,
/// so other sessions reading it are delayed by no more) — gives up at
/// the connect's `lock_timeout` instead of hanging, and says so.
/// One test, so the two locks never overlap.
#[test]
fn a_connect_behind_an_access_exclusive_lock_returns_and_says_why() {
    let _catalog = catalog_locks();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (holder, _tunnel) = writable_client().await;
        let t = it_name("lockwait");
        holder
            .batch_execute(&format!(
                "CREATE TABLE {t} (id int PRIMARY KEY, v text); CREATE INDEX ON {t} (v)"
            ))
            .await
            .unwrap();
        let holder_pid: i32 = holder
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);

        holder
            .batch_execute(&format!("BEGIN; LOCK TABLE {t} IN ACCESS EXCLUSIVE MODE"))
            .await
            .unwrap();
        let (booted, took) = bootstrap_unbounded().await;
        holder.batch_execute("ROLLBACK").await.unwrap();
        let cache = &booted.schema_cache;
        let key = ("public".to_string(), t.clone());
        let why = cache.incomplete.as_deref().expect("says it is incomplete");
        // Skipped, not waited for: no read gave up at the bound. Not a
        // timing bound as tight as that 2 s — on a loaded runner a
        // whole fetch can take that long without waiting on anything.
        assert!(
            !why.contains("gave up at lock_timeout"),
            "skipped, not waited for at lock_timeout: {took:?} · {why}"
        );
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
        // Another test's DDL may hold a lock of its own at this moment,
        // and be the one named; then ours is among the "more".
        assert!(
            why.starts_with(&format!(
                "pid {holder_pid} holds ACCESS EXCLUSIVE on public.{t}"
            )) || why.contains(" more): no size or indexes"),
            "{why}"
        );
        assert!(cache.columns_by_table.contains_key(&key), "columns read");
        assert!(!cache.table_sizes.contains_key(&key), "size skipped");
        assert!(
            cache.skipped.contains(&key),
            "and said to be: {:?}",
            cache.skipped
        );
        assert!(
            !cache.indexes_by_table.contains_key(&key),
            "indexes skipped"
        );
        let shown: String = booted
            .client
            .query_one("SHOW lock_timeout", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(shown, "0", "the session's own lock_timeout is back");

        // Unlocked, the same connect is whole.
        let (booted, _) = bootstrap_unbounded().await;
        assert!(
            booted.schema_cache.indexes_by_table.contains_key(&key),
            "{:?}",
            booted.schema_cache.incomplete
        );

        holder
            .batch_execute("BEGIN; LOCK TABLE pg_catalog.pg_inherits IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        let (booted, took) = bootstrap_unbounded().await;
        holder.batch_execute("ROLLBACK").await.unwrap();
        let why = booted
            .schema_cache
            .incomplete
            .as_deref()
            .expect("says it is incomplete");
        // The holder named: another worktree's catalog lock could be the
        // one, so the pid is not pinned — that a holder is, is.
        assert!(
            why.contains("partitions gave up at lock_timeout (pid ")
                && why.contains(" holds ACCESS EXCLUSIVE on pg_catalog.pg_inherits)"),
            "{why}"
        );
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
        assert!(!booted.schema_cache.tables.is_empty(), "the rest is there");
        let shown: String = booted
            .client
            .query_one("SHOW lock_timeout", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(shown, "0");

        holder
            .batch_execute(&format!("DROP TABLE {t}"))
            .await
            .unwrap();
    });
}

/// A two-column foreign key read from a real catalog: each pair carries
/// the key's name and its place in it, so completion offers the key as
/// one predicate.
#[tokio::test]
async fn a_multi_column_foreign_key_is_read_with_its_name_and_order() {
    let (holder, _t1) = writable_client().await;
    let (client, _t2) = lib_client().await;
    let (p, c) = (it_name("fkparent"), it_name("fkchild"));
    holder
        .batch_execute(&format!(
            "CREATE TABLE {p} (region text, no int, PRIMARY KEY (region, no)); \
             CREATE TABLE {c} (id int, order_no int, order_region text, \
               CONSTRAINT {c}_fk FOREIGN KEY (order_region, order_no) REFERENCES {p} (region, no))"
        ))
        .await
        .unwrap();
    let cache = pgman::query::schema::fetch(&client).await;
    holder
        .batch_execute(&format!("DROP TABLE {c}; DROP TABLE {p}"))
        .await
        .unwrap();
    let mut edges: Vec<(String, String, String, i32)> = cache
        .fk_edges
        .iter()
        .filter(|e| e.child_table == c)
        .map(|e| {
            (
                e.child_column.clone(),
                e.parent_column.clone(),
                e.constraint.clone(),
                e.ord,
            )
        })
        .collect();
    edges.sort_by_key(|e| e.3);
    assert_eq!(
        edges,
        vec![
            ("order_region".into(), "region".into(), format!("{c}_fk"), 1),
            ("order_no".into(), "no".into(), format!("{c}_fk"), 2),
        ]
    );
}

/// The schema read takes the session's search path, existing schemas
/// only, so an unqualified name resolves as the server's would.
#[tokio::test]
async fn the_schema_read_takes_the_sessions_search_path() {
    let (client, _t) = writable_client().await;
    let s = it_name("pathschema");
    client
        .batch_execute(&format!(
            "CREATE SCHEMA {s}; CREATE TABLE {s}.orders (id int); \
             SET search_path = {s}, no_such_schema, public"
        ))
        .await
        .unwrap();
    let cache = pgman::query::schema::fetch(&client).await;
    client
        .batch_execute(&format!("DROP SCHEMA {s} CASCADE"))
        .await
        .unwrap();
    assert_eq!(cache.search_path, vec![s.clone(), "public".to_string()]);
    assert_eq!(cache.schema_of("orders"), Some(s));
}

/// A lock on one of a table's indexes (here `ALTER INDEX … SET
/// TABLESPACE`, which locks the index alone) keeps the table's size and
/// that index out too; the cache files the skip under the table, which
/// is what the schema browser shows as "not fetched".
#[tokio::test]
async fn a_locked_index_marks_its_table_skipped() {
    let (holder, _t1) = writable_client().await;
    let (client, _t2) = lib_client().await;
    let t = it_name("idxlock");
    let ix = format!("{t}_v");
    holder
        .batch_execute(&format!(
            "CREATE TABLE {t} (id int, v text); CREATE INDEX {ix} ON {t} (v)"
        ))
        .await
        .unwrap();
    let holder_pid = backend_pid(&holder).await;
    holder
        .batch_execute(&format!(
            "BEGIN; ALTER INDEX {ix} SET TABLESPACE pg_default"
        ))
        .await
        .unwrap();
    let cache = pgman::query::schema::fetch(&client).await;
    holder.batch_execute("ROLLBACK").await.unwrap();
    holder
        .batch_execute(&format!("DROP TABLE {t}"))
        .await
        .unwrap();
    let key = ("public".to_string(), t.clone());
    let why = cache.incomplete.as_deref().unwrap_or_default();
    assert!(cache.skipped.contains(&key), "{:?} · {why}", cache.skipped);
    assert!(!cache.table_sizes.contains_key(&key), "size skipped");
    assert!(
        why.contains(&format!(
            "pid {holder_pid} holds ACCESS EXCLUSIVE on public.{ix}"
        )) || why.contains(" more): no size or indexes"),
        "{why}"
    );
}

/// A reload (`S` then `r`, or the refresh after DDL) runs on the
/// operator's session, where `lock_timeout` is theirs. It used to be
/// unbounded there: behind an `ACCESS EXCLUSIVE` lock on a catalog it
/// sat for `statement_timeout` (for good at 0), then said "reloaded"
/// over the cancelled read. Now it gives up at the connect's bound, says
/// which read did, and puts back the operator's own `SET lock_timeout`.
///
/// Inside the operator's transaction it reads nothing (a `SET` there
/// would outlive the reads, or be undone by a rollback, and a read the
/// server cancelled would abort the transaction).
#[test]
fn a_reload_behind_a_catalog_lock_gives_up_and_says_why() {
    let _catalog = catalog_locks();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (holder, _t1) = writable_client().await;
        let (client, _t2) = writable_client().await;
        let t = it_name("reloadlock");
        client
            .batch_execute(&format!(
                "CREATE TABLE {t} (id int); SET statement_timeout = 0; SET lock_timeout = '1min'"
            ))
            .await
            .unwrap();
        let reload = || async {
            let started = std::time::Instant::now();
            let cache = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                pgman::query::schema::fetch_bounded(&client),
            )
            .await
            .expect("the reload returns behind a catalog lock");
            (cache, started.elapsed())
        };
        holder
            .batch_execute("BEGIN; LOCK TABLE pg_catalog.pg_inherits IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        let (cache, took) = reload().await;
        holder.batch_execute("ROLLBACK").await.unwrap();
        let cache = cache.expect("outside a transaction the reload reads");
        let why = cache.incomplete.as_deref().expect("says it is incomplete");
        assert!(
            why.contains("partitions") && why.contains("gave up at lock_timeout"),
            "{why}"
        );
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
        assert!(
            cache
                .columns_by_table
                .contains_key(&("public".to_string(), t.clone())),
            "the rest is there: {why}"
        );
        let shown: String = client
            .query_one("SHOW lock_timeout", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(shown, "1min", "the operator's own lock_timeout is back");

        // Inside a transaction it reads nothing: a read the server
        // cancelled there (at this statement_timeout, behind the lock)
        // would abort the operator's transaction.
        client
            .batch_execute("SET statement_timeout = '3s'; BEGIN")
            .await
            .unwrap();
        holder
            .batch_execute("BEGIN; LOCK TABLE pg_catalog.pg_inherits IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        let (cache, _) = reload().await;
        holder.batch_execute("ROLLBACK").await.unwrap();
        assert!(cache.is_none(), "nothing read inside the transaction");
        client
            .batch_execute("SELECT 1")
            .await
            .expect("the operator's transaction is not aborted");
        client.batch_execute("ROLLBACK").await.unwrap();
        let shown: String = client
            .query_one("SHOW lock_timeout", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(shown, "1min", "not bounded inside the transaction");
        client
            .batch_execute(&format!("DROP TABLE {t}"))
            .await
            .unwrap();
    });
}

/// An [`pgman::query::paging::ExclusiveDb`] keeps every piece of work
/// queued after it waiting until its guard drops — so nothing of the
/// operator's runs under a reload's lock bound, or opens a transaction
/// between the bound and its undoing.
#[tokio::test]
async fn an_exclusive_db_holds_later_work_until_its_guard_drops() {
    use pgman::query::paging::{Db, ExclusiveDb, Pager};
    let (client, _t) = lib_client().await;
    let pager = Pager::spawn(client.clone());
    let exclusive = ExclusiveDb::new(client.clone(), Some(&pager));
    let later = Db::new(client.clone(), Some(&pager));
    let (_, held) = tokio::time::timeout(std::time::Duration::from_secs(5), exclusive.ready())
        .await
        .expect("the exclusive work's turn comes");
    let later = tokio::spawn(later.ready());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!later.is_finished(), "later work waits while held");
    drop(held);
    tokio::time::timeout(std::time::Duration::from_secs(5), later)
        .await
        .expect("later work runs once the guard drops")
        .unwrap();
}

/// An [`pgman::query::paging::ExclusiveDb`] also waits for work queued
/// *before* it whose turn has already come: that work runs on the
/// client, not through the pager, so a hold the pager answered at once
/// let a reload's lock bound race it — and its `RESET` land inside the
/// `BEGIN` the earlier work sent.
#[tokio::test]
async fn an_exclusive_db_waits_for_earlier_work_still_running() {
    use pgman::query::paging::{Db, ExclusiveDb, Pager};
    let (client, _t) = lib_client().await;
    let pager = Pager::spawn(client.clone());
    let earlier = Db::new(client.clone(), Some(&pager));
    let running = tokio::time::timeout(std::time::Duration::from_secs(5), earlier.ready())
        .await
        .expect("the earlier work's turn comes");
    let exclusive = ExclusiveDb::new(client.clone(), Some(&pager));
    let exclusive = tokio::spawn(exclusive.ready());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !exclusive.is_finished(),
        "the exclusive work waits while earlier work runs"
    );
    drop(running);
    tokio::time::timeout(std::time::Duration::from_secs(5), exclusive)
        .await
        .expect("the exclusive work runs once the earlier work is done")
        .unwrap();
}

/// The schema fetch learns each partition's parent from a real server,
/// sub-partitions included.
#[test]
fn schema_fetch_reads_partition_parents() {
    let home = scratch_home("partitions", WRITABLE_PROFILE);
    let suffix = std::process::id();
    let sql = format!(
        "CREATE TABLE pgman_it_ev_{suffix} (id int, at date) PARTITION BY RANGE (at); \
         CREATE TABLE pgman_it_ev_{suffix}_2024 PARTITION OF pgman_it_ev_{suffix} \
           FOR VALUES FROM ('2024-01-01') TO ('2025-01-01') PARTITION BY RANGE (at); \
         CREATE TABLE pgman_it_ev_{suffix}_2024_01 PARTITION OF pgman_it_ev_{suffix}_2024 \
           FOR VALUES FROM ('2024-01-01') TO ('2024-02-01')"
    );
    let out = batch_with_home(&home, &["--yes", "--sql", &sql]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    let cache = rt.block_on(async {
        let client = pgman::conn::connect_via(pgman::conn::Dsn::parse(DSN).unwrap(), None, 5_000)
            .await
            .unwrap();
        pgman::query::schema::fetch(&client).await
    });
    let parent = |c: &str| {
        cache
            .partition_parent
            .get(&("public".to_string(), c.to_string()))
            .map(|(_, p)| p.clone())
    };
    let root = format!("pgman_it_ev_{suffix}");
    assert_eq!(parent(&format!("{root}_2024")), Some(root.clone()));
    assert_eq!(
        parent(&format!("{root}_2024_01")),
        Some(format!("{root}_2024"))
    );
    assert_eq!(parent(&root), None, "the table itself is no partition");
    assert_eq!(
        cache.partition_root("public", &format!("{root}_2024_01")),
        Some(("public".to_string(), root.clone()))
    );
}

/// `schema_lint` over MCP finds what the wizard finds.
#[test]
fn mcp_schema_lint_reports_a_table_without_a_primary_key() {
    let home = scratch_home("mcp-lint", WRITABLE_PROFILE);
    let table = format!("pgman_it_nopk_{}", std::process::id());
    let out = batch_with_home(
        &home,
        &["--yes", "--sql", &format!("CREATE TABLE {table} (x int)")],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    let frames = mcp_session_env(
        &home,
        &home,
        &[],
        &[],
        &[tool_call(
            1,
            "schema_lint",
            serde_json::json!({"connection": "local"}),
        )],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["server_is_replica"], false);
    let hit = v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["code"] == "LINT001" && f["object"].as_str().unwrap().ends_with(&table));
    assert!(hit, "{text}");
    let adv: Vec<&serde_json::Value> = v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["code"].as_str().unwrap().starts_with("ADV"))
        .collect();
    // The configuration advisor runs too. A fresh cluster (CI's) gives
    // ADV000, statistics too young; an older one, findings such as
    // ADV005, the checkpoints this suite's CREATE DATABASE runs ask for.
    // A finding with numbers behind it carries them (a note has none).
    assert!(!adv.is_empty(), "{text}");
    for f in adv.iter().filter(|f| f.get("advice").is_some()) {
        let a = &f["advice"];
        assert!(
            !a["window"].as_str().unwrap().is_empty()
                && !a["evidence_sql"].as_str().unwrap().is_empty(),
            "{f}"
        );
    }
}

/// `describe` over MCP: the list, then one table with its keys both ways,
/// its indexes and the CREATE statement the catalog rebuilds.
#[test]
fn mcp_describe_lists_tables_and_gives_one_in_full() {
    let home = scratch_home("mcp-describe", WRITABLE_PROFILE);
    let pid = std::process::id();
    let (parent, child) = (
        format!("pgman_it_dcust_{pid}"),
        format!("pgman_it_dord_{pid}"),
    );
    let sql = format!(
        "CREATE TABLE {parent} (id int PRIMARY KEY, email text NOT NULL); \
         CREATE TABLE {child} (id bigint PRIMARY KEY, cust int REFERENCES {parent}(id)); \
         CREATE INDEX {child}_cust ON {child} (cust)"
    );
    let out = batch_with_home(&home, &["--yes", "--sql", &sql]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    let frames = mcp_session_env(
        &home,
        &home,
        &[],
        &[],
        &[
            tool_call(1, "describe", serde_json::json!({"connection": "local"})),
            tool_call(
                2,
                "describe",
                serde_json::json!({"connection": "local", "table": child}),
            ),
            tool_call(
                3,
                "describe",
                serde_json::json!({"connection": "local", "table": "pgman_it_no_such"}),
            ),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    assert!(text.contains(&format!("\"public.{child}\"")), "{text}");
    let (text, is_error) = reply(&frames, 2);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["table"], format!("public.{child}"));
    assert_eq!(v["primary_key"], serde_json::json!(["id"]));
    assert_eq!(
        v["references"][0]["references"],
        format!("public.{parent}.id")
    );
    assert!(
        v["indexes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["name"] == format!("{child}_cust")),
        "{text}"
    );
    let ddl = v["ddl"].as_str().unwrap();
    assert!(
        ddl.starts_with(&format!("CREATE TABLE public.{child}")),
        "{ddl}"
    );
    let (text, is_error) = reply(&frames, 3);
    assert!(is_error && text.contains("describe without"), "{text}");
}

/// `explain` over MCP: an analyzed plan of a big scan, with its finding;
/// a write and an EXPLAIN of its own are refused, nothing run.
#[test]
fn mcp_explain_gives_a_plan_and_what_is_worth_an_index() {
    let home = scratch_home("mcp-explain", WRITABLE_PROFILE);
    let table = format!("pgman_it_expl_{}", std::process::id());
    let sql = format!(
        "CREATE TABLE {table} (id int, v int); \
         CREATE SEQUENCE {table}_seq; \
         INSERT INTO {table} SELECT g, g % 100 FROM generate_series(1, 20000) g; \
         ANALYZE {table}"
    );
    let out = batch_with_home(&home, &["--yes", "--sql", &sql]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    let frames = mcp_session_env(
        &home,
        &home,
        &[],
        &[],
        &[
            tool_call(
                1,
                "explain",
                serde_json::json!({"connection": "local", "sql": format!("SELECT * FROM {table} WHERE v = 5"), "analyze": true}),
            ),
            tool_call(
                2,
                "explain",
                serde_json::json!({"connection": "local", "sql": format!("DELETE FROM {table}")}),
            ),
            tool_call(
                3,
                "explain",
                serde_json::json!({"connection": "local", "sql": format!("EXPLAIN SELECT * FROM {table}")}),
            ),
            // Analyzed, a statement that passes the guards but writes is
            // refused by the read-only session, and says why.
            tool_call(
                4,
                "explain",
                serde_json::json!({"connection": "local", "sql": format!("SELECT nextval('{table}_seq')"), "analyze": true}),
            ),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["analyzed"], true);
    assert_eq!(v["plan"]["Node Type"], "Seq Scan", "{text}");
    assert!(v["execution_ms"].is_number(), "{text}");
    assert!(
        v["findings"].as_array().unwrap().iter().any(|f| f
            .as_str()
            .unwrap()
            .contains(&format!("Seq Scan on {table}"))),
        "{text}"
    );
    assert_eq!(
        v["index_suggestions"],
        serde_json::json!([format!("CREATE INDEX CONCURRENTLY ON public.{table} (v)")]),
        "{text}"
    );
    let (text, is_error) = reply(&frames, 2);
    assert!(is_error && text.contains("only reads"), "{text}");
    let (text, is_error) = reply(&frames, 3);
    assert!(is_error && text.contains("without EXPLAIN"), "{text}");
    let (text, is_error) = reply(&frames, 4);
    assert!(
        is_error && text.contains("read-only") && text.contains("apply_patches"),
        "{text}"
    );
    let rows = batch_with_home(&home, &["--sql", &format!("SELECT count(*) FROM {table}")]);
    assert!(
        String::from_utf8_lossy(&rows.stdout).contains("20000"),
        "the DELETE never ran"
    );
}

/// `pgman query --target`: an environment's database, with its
/// connections.toml settings; safety.toml's `ENV/DATABASE` key applies;
/// a replica is read-only whatever safety.toml says.
#[test]
fn query_takes_an_environment_target() {
    let home = scratch_home("query-target", WRITABLE_PROFILE);
    let config = home.join(".config/pgman");
    let url =
        |port: u16| format!("postgres://pgman_test@127.0.0.1:{port}/pgman_test?sslmode=disable");
    std::fs::write(
        config.join("connections.toml"),
        format!(
            "[[connections]]\nname = \"dev-db\"\nurl = \"{}\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"dev-replica\"\nurl = \"{}\"\npassword_env = \"IT_PW\"\nrole = \"replica\"\n",
            url(55432),
            // A primary marked replica: only pgman's read-only stops a
            // write, not the server's recovery.
            url(55432)
        ),
    )
    .unwrap();
    std::fs::write(
        config.join("environments.toml"),
        "[[environments]]\nname = \"dev\"\nsource = { kind = \"static\", connections = [\"dev-db\"] }\n\
         [[environments]]\nname = \"mirror\"\nsource = { kind = \"static\", connections = [\"dev-replica\"] }\n",
    )
    .unwrap();
    let out = pgman_in(
        &home,
        &home,
        &[
            "query",
            "SELECT current_database()",
            "--target",
            "dev/pgman_test",
        ],
    );
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    );
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("pgman_test"), "{stdout}");
    assert!(
        stderr.contains("dev/pgman_test is pgman_test on"),
        "{stderr}"
    );
    // safety.toml keyed by the environment's name: read-only there only.
    let table = format!("pgman_it_qt_{}", std::process::id());
    std::fs::write(
        config.join("safety.toml"),
        "[default]\nread_only = false\n[databases.\"dev/pgman_test\"]\nread_only = true\n",
    )
    .unwrap();
    let write = format!("CREATE TABLE {table} (x int)");
    let out = pgman_in(
        &home,
        &home,
        &["query", &write, "--yes", "--target", "dev/pgman_test"],
    );
    assert!(
        !out.status.success(),
        "the ENV/DATABASE key made it read-only"
    );
    // A replica: read-only though safety.toml lets the database write.
    std::fs::write(config.join("safety.toml"), WRITABLE_PROFILE).unwrap();
    let out = pgman_in(
        &home,
        &home,
        &["query", &write, "--yes", "--target", "mirror"],
    );
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "{said}");
    // Nor can the script lift the pin: it wrote through this once.
    let escape = format!("SET TRANSACTION READ WRITE; {write}");
    let out = pgman_in(
        &home,
        &home,
        &["query", &escape, "--yes", "--target", "mirror"],
    );
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("read-only by --target"), "{said}");
    // --target and --dsn together are refused by clap.
    let out = pgman_in(
        &home,
        &home,
        &["query", "SELECT 1", "--target", "dev", "--dsn", DSN],
    );
    assert_eq!(out.status.code(), Some(2));
    assert!(!table_exists(&home, &table), "nothing was created");
}

/// `pgman diff` to a URL without a password says where one comes from,
/// as dump and restore do, not the driver's bare "password missing".
#[test]
fn diff_without_a_password_says_where_one_comes_from() {
    let home = scratch_home("diffnopw", WRITABLE_PROFILE);
    let url = "postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable";
    let out = pgman_in(&home, &home, &["diff", url, url]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("doesn't read PGPASSWORD here"), "{err}");
}

/// `pgman query --target` a URL without a password says the same, not
/// the batch hint to set PGPASSWORD, which a target doesn't read.
#[test]
fn query_target_without_a_password_says_where_one_comes_from() {
    let home = scratch_home("querynopw", WRITABLE_PROFILE);
    let url = "postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable";
    let out = pgman_in(&home, &home, &["query", "SELECT 1", "--target", url]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("doesn't read PGPASSWORD here"), "{err}");
    assert!(!err.contains("set PGPASSWORD"), "{err}");
}

/// `pgman diff` and MCP's `schema_diff` between two real databases: what
/// drifted is named; the same database twice matches (exit 0).
#[test]
fn diff_names_what_drifted_between_two_databases() {
    let home = scratch_home("diff", WRITABLE_PROFILE);
    let (a, b) = (it_name("diffa"), it_name("diffb"));
    for db in [&a, &b] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
        on("pgman_test", &format!("CREATE DATABASE {db}")).unwrap();
    }
    for (db, sql) in [
        (
            &a,
            "CREATE TABLE orders (id bigint PRIMARY KEY, note text CHECK (note <> ''))",
        ),
        (&a, "CREATE TABLE gone (x int)"),
        (&a, "CREATE VIEW recent AS SELECT id FROM orders"),
        (
            &a,
            "CREATE FUNCTION only_a() RETURNS int LANGUAGE sql AS 'SELECT 1'",
        ),
        (
            &a,
            "CREATE FUNCTION answer() RETURNS int LANGUAGE sql AS 'SELECT 42'",
        ),
        (
            &b,
            "CREATE TABLE orders (id integer PRIMARY KEY, status text)",
        ),
        (&b, "CREATE INDEX orders_status ON orders (status)"),
        (
            &b,
            "CREATE VIEW recent AS SELECT id FROM orders WHERE id > 0",
        ),
        (
            &b,
            "CREATE FUNCTION answer() RETURNS int LANGUAGE sql AS 'SELECT 41'",
        ),
    ] {
        on(db, sql).unwrap();
    }
    let url =
        |db: &str| format!("postgres://pgman_test:pgman_test@127.0.0.1:55432/{db}?sslmode=disable");
    let out = pgman_in(&home, &home, &["diff", &url(&a), &url(&b)]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for want in [
        "public.gone",
        "\npublic.orders\n",
        "column only in",
        "note text",
        "status text",
        "column changed: id: bigint → integer",
        "orders_status",
        "check only in",
        "orders_note_check CHECK ((note <> ''::text))",
        "view defined differently:\n  public.recent",
        "function only in",
        "public.only_a()",
        "function defined differently:\n  public.answer()",
    ] {
        assert!(text.contains(want), "{want:?} in\n{text}");
    }
    assert!(
        !text.contains("pgman_test:pgman_test"),
        "no password: {text}"
    );
    let out = pgman_in(&home, &home, &["diff", &url(&a), &url(&a)]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("have the same"));
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"a\"\nurl = \"{}\"\n[[connections]]\nname = \"b\"\nurl = \"{}\"\n",
            url(&a),
            url(&b)
        ),
    )
    .unwrap();
    let frames = mcp_session_env(
        &home,
        &home,
        &[],
        &[],
        &[tool_call(
            1,
            "schema_diff",
            serde_json::json!({"a": "a", "b": "b"}),
        )],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["same"], false);
    assert_eq!(v["only_a"], serde_json::json!(["public.gone"]));
    assert_eq!(v["tables"][0]["table"], "public.orders");
    assert_eq!(
        v["functions_only_a"],
        serde_json::json!(["public.only_a()"])
    );
    assert_eq!(v["functions_changed"][0]["name"], "public.answer()");
    assert_eq!(v["views_changed"][0]["name"], "public.recent");
    for db in [&a, &b] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
}

/// `slow_queries` over MCP on a server without pg_stat_statements says
/// how to install it, and refuses an argument out of range before
/// connecting.
#[test]
fn mcp_slow_queries_says_how_to_get_pg_stat_statements() {
    let home = scratch_home("mcp-slow", WRITABLE_PROFILE);
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    let frames = mcp_session_env(
        &home,
        &home,
        &[],
        &[],
        &[
            tool_call(
                1,
                "slow_queries",
                serde_json::json!({"connection": "local"}),
            ),
            tool_call(
                2,
                "slow_queries",
                serde_json::json!({"connection": "local", "limit": 500}),
            ),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    // The test server has the extension available, never created.
    assert!(
        is_error && text.contains("CREATE EXTENSION pg_stat_statements"),
        "{text}"
    );
    let (text, is_error) = reply(&frames, 2);
    assert!(is_error && text.contains("limit must be 1 to 50"), "{text}");
}

/// With no version table configured, a probe recognises the migration
/// tool from its own table: one database per tool, real table shapes.
#[test]
fn probes_recognise_common_migration_tools() {
    let home = scratch_home("migtools", WRITABLE_PROFILE);
    let pid = std::process::id();
    let tools: [(&str, &str); 5] = [
        (
            "flyway",
            "CREATE TABLE flyway_schema_history (installed_rank int PRIMARY KEY, version varchar(50), \
             description varchar(200), type varchar(20), script varchar(1000), checksum int, \
             installed_by varchar(100), installed_on timestamp DEFAULT now(), execution_time int, success boolean); \
             INSERT INTO flyway_schema_history (installed_rank, version, description, type, script, installed_by, execution_time, success) VALUES \
             (1, '1', 'init', 'SQL', 'V1__init.sql', 'me', 1, true), \
             (2, '1.1', 'users', 'SQL', 'V1_1__users.sql', 'me', 1, true), \
             (3, '1.2', 'orders', 'SQL', 'V1_2__orders.sql', 'me', 1, false)",
        ),
        (
            "django",
            "CREATE TABLE django_migrations (id serial PRIMARY KEY, app varchar(255), name varchar(255), applied timestamptz); \
             INSERT INTO django_migrations (app, name, applied) VALUES \
             ('auth', '0001_initial', now() - interval '1 day'), ('shop', '0007_orders', now())",
        ),
        (
            "prisma",
            "CREATE TABLE _prisma_migrations (id varchar(36) PRIMARY KEY, checksum varchar(64), finished_at timestamptz, \
             migration_name varchar(255), logs text, rolled_back_at timestamptz, started_at timestamptz DEFAULT now(), applied_steps_count int DEFAULT 0); \
             INSERT INTO _prisma_migrations (id, checksum, finished_at, migration_name, started_at) VALUES \
             ('a', 'x', now(), '20240101_init', now() - interval '1 hour')",
        ),
        (
            "rails",
            "CREATE TABLE schema_migrations (version varchar PRIMARY KEY); \
             INSERT INTO schema_migrations VALUES ('20231231000000'), ('20240101120000')",
        ),
        (
            "golang",
            "CREATE TABLE schema_migrations (version bigint NOT NULL PRIMARY KEY, dirty boolean NOT NULL); \
             INSERT INTO schema_migrations VALUES (12, true)",
        ),
    ];
    let migdir = home.join("db-migration");
    std::fs::create_dir_all(&migdir).unwrap();
    for f in [
        "V1__init.sql",
        "V1_1__users.sql",
        "V1_2__orders.sql",
        "V2__more.sql",
    ] {
        std::fs::write(migdir.join(f), "-- x\n").unwrap();
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut results = std::collections::HashMap::new();
    for (tool, setup) in tools {
        let db = format!("pgman_it_{tool}_{pid}");
        let _ = batch_with_home(&home, &["--yes", "--sql", &format!("CREATE DATABASE {db}")]);
        let dsn = DSN.replace("/pgman_test?", &format!("/{db}?"));
        let out = batch_with_home_dsn(&home, &dsn, &["--yes", "--sql", setup]);
        assert!(
            out.status.success(),
            "{tool}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report = pgman::inventory::EnvReport {
            name: tool.into(),
            source: "test".into(),
            targets: vec![pgman::inventory::Target {
                database: db.clone(),
                server: "local".into(),
                role: pgman::mcp::connections::Role::Direct,
                replica_of: None,
                host: None,
                port: None,
                engine: None,
                status: None,
                class: None,
                multi_az: None,
                connect: Ok(pgman::inventory::ConnectSpec {
                    dsn: pgman::conn::Dsn::parse(&dsn).unwrap(),
                    secret: None,
                    password_env: None,
                }),
            }],
            error: None,
            profile: None,
            probe: Some(pgman::inventory::ProbeSettings {
                version_table: None,
                migrations_dir: Some(migdir.display().to_string()),
            }),
        };
        let p = rt
            .block_on(pgman::inventory::probe::run(
                report.clone(),
                std::sync::Arc::new(|_| unreachable!()),
            ))
            .remove(0)
            .unwrap()
            .unwrap();
        results.insert(tool, p);
        if tool == "flyway" {
            // An environment that names its own version table, for other
            // databases only: no guessing here.
            let mut explicit = report.clone();
            explicit.probe = Some(pgman::inventory::ProbeSettings {
                version_table: Some(pgman::inventory::VersionTable {
                    table: "t_version".into(),
                    column: "id".into(),
                    patches: None,
                    databases: vec!["elsewhere".into()],
                }),
                migrations_dir: None,
            });
            let p = rt
                .block_on(pgman::inventory::probe::run(
                    explicit,
                    std::sync::Arc::new(|_| unreachable!()),
                ))
                .remove(0)
                .unwrap()
                .unwrap();
            assert_eq!(p.migration_tool, None, "configured, so not detected");
        }
        if tool == "django" {
            // A migrations_dir that can't be read says so on the row.
            let mut missing = report;
            missing.probe = Some(pgman::inventory::ProbeSettings {
                version_table: None,
                migrations_dir: Some("/nonexistent/pgman/migrations".into()),
            });
            let p = rt
                .block_on(pgman::inventory::probe::run(
                    missing,
                    std::sync::Arc::new(|_| unreachable!()),
                ))
                .remove(0)
                .unwrap()
                .unwrap();
            let e = p.files_error.clone().unwrap_or_default();
            assert!(
                e.starts_with("migrations_dir: cannot list /nonexistent"),
                "{e}"
            );
            // pgman's side failed, not a migration: the version stands.
            assert_eq!(p.schema_error, None, "{p:?}");
            assert_eq!(
                (p.migration_tool.as_deref(), p.schema_label.as_deref()),
                (Some("django"), Some("shop.0007_orders")),
                "{p:?}"
            );
        }
    }
    let f = &results["flyway"];
    assert_eq!(
        (f.migration_tool.as_deref(), f.schema_label.as_deref()),
        (Some("flyway"), Some("1.1"))
    );
    assert_eq!(f.pending, Some(2), "1.2 failed and 2 never ran");
    assert_eq!(
        f.schema_error.as_deref(),
        Some("flyway migration 1.2 failed")
    );
    assert_eq!(
        (
            results["django"].schema_label.as_deref(),
            results["django"].migrations_applied
        ),
        (Some("shop.0007_orders"), Some(2))
    );
    assert_eq!(
        results["prisma"].schema_label.as_deref(),
        Some("20240101_init")
    );
    let r = &results["rails"];
    assert_eq!(
        (r.migration_tool.as_deref(), r.schema_label.as_deref()),
        (Some("migrations"), Some("20240101120000"))
    );
    assert_eq!(r.schema_error, None, "Rails has no dirty column");
    let g = &results["golang"];
    assert_eq!(
        (g.schema_label.as_deref(), g.schema_error.as_deref()),
        (
            Some("12"),
            Some("schema_migrations: migration 12 (dirty) failed")
        )
    );
}

/// A session waiting on another's lock counts as blocked in a probe.
#[test]
fn a_probe_counts_a_blocked_session() {
    let home = scratch_home("blocked", WRITABLE_PROFILE);
    let table = format!("pgman_it_lock_{}", std::process::id());
    let out = batch_with_home(
        &home,
        &["--yes", "--sql", &format!("CREATE TABLE {table} (x int)")],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let connect = || async {
            let (c, conn) = tokio_postgres::connect(DSN, tokio_postgres::NoTls)
                .await
                .unwrap();
            tokio::spawn(conn);
            c
        };
        let holder = connect().await;
        let waiter = connect().await;
        holder
            .batch_execute(&format!(
                "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
            ))
            .await
            .unwrap();
        let blocked_query = format!("SELECT count(*) FROM {table}");
        let waiting = tokio::spawn(async move { waiter.simple_query(&blocked_query).await });
        // Let the waiter reach the lock.
        let probe_client =
            pgman::conn::connect_via(pgman::conn::Dsn::parse(DSN).unwrap(), None, 5_000)
                .await
                .unwrap();
        let mut blocked = 0;
        for _ in 0..50 {
            let p =
                pgman::query::probe::run(&probe_client, pgman::query::probe::SchemaSource::None)
                    .await
                    .unwrap();
            blocked = p.blocked.unwrap_or(0);
            if blocked > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(blocked >= 1, "the waiting session counts as blocked");
        holder.batch_execute("ROLLBACK").await.unwrap();
        waiting.await.unwrap().unwrap();
    });
}

/// The unused-index and bloat checks find a real index nothing scans and
/// a table whose dead rows passed the threshold.
#[test]
fn schema_lint_finds_an_unused_index_and_a_bloated_table() {
    let home = scratch_home("lint-stats", WRITABLE_PROFILE);
    let t = format!("pgman_it_bloat_{}", std::process::id());
    let setup = format!(
        "CREATE TABLE {t} (id int PRIMARY KEY, tag text) WITH (autovacuum_enabled = false); \
         CREATE INDEX {t}_tag ON {t} (tag); \
         INSERT INTO {t} SELECT g, 'x' || g FROM generate_series(1, 3000) g; \
         DELETE FROM {t} WHERE id <= 1000"
    );
    let out = batch_with_home(&home, &["--yes", "--sql", &setup]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    // Statistics reach pg_stat_* shortly after the writing session ends.
    let mut last = String::new();
    for _ in 0..30 {
        let frames = mcp_session_env(
            &home,
            &home,
            &[],
            &[],
            &[tool_call(
                1,
                "schema_lint",
                serde_json::json!({"connection": "local"}),
            )],
        );
        let (text, is_error) = reply(&frames, 1);
        assert!(!is_error, "{text}");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let has =
            |code: &str, needle: &str| {
                v["findings"].as_array().unwrap().iter().any(|f| {
                    f["code"] == code && f["object"].as_str().unwrap_or("").contains(needle)
                })
            };
        if has("LINT102", &format!("{t}_tag")) && has("LINT104", &t) {
            return;
        }
        last = text;
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    panic!("LINT102 on {t}_tag and LINT104 on {t} expected: {last}");
}

/// `environment_logs` reads a listed server's log errors and refuses a
/// server the environment doesn't list.
#[cfg(unix)]
#[test]
fn mcp_environment_logs_reads_only_listed_servers() {
    let home = scratch_home("mcp-logs", WRITABLE_PROFILE);
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        "[[environments]]\nname = \"demo\"\nsource = { kind = \"rds\", instances = [\"demo\"], region = \"us-west-1\", account = \"210987654321\" }\n",
    )
    .unwrap();
    let rds = home.join("rds.json");
    std::fs::write(
        &rds,
        r#"{"DBInstances": [{"DBInstanceIdentifier": "demo", "Engine": "postgres", "EngineVersion": "16.10",
          "DBInstanceStatus": "available", "DBInstanceClass": "db.t4g.medium",
          "Endpoint": {"Address": "demo.x.rds.amazonaws.com", "Port": 5432}, "DBName": "ledger"}]}"#,
    )
    .unwrap();
    let (path, log) = fake_aws(&home);
    let frames = mcp_session_env(
        &home,
        &home,
        &[],
        &[
            ("PATH", path),
            ("FAKE_AWS_ACCOUNT", "210987654321".into()),
            ("FAKE_RDS_JSON", rds.clone().into()),
        ],
        &[
            tool_call(
                1,
                "environment_logs",
                serde_json::json!({"environment": "demo", "server": "demo"}),
            ),
            tool_call(
                2,
                "environment_logs",
                serde_json::json!({"environment": "demo", "server": "production"}),
            ),
        ],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v["errors"][0]["message"],
        "permission denied for database rdsadmin"
    );
    assert!(
        !text.contains("select secret"),
        "STATEMENT lines never surface: {text}"
    );
    let (text, is_error) = reply(&frames, 2);
    assert!(
        is_error && text.contains("isn't one of demo's servers"),
        "{text}"
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        !calls.contains("--db-instance-identifier production"),
        "an unlisted server's logs are never asked for: {calls}"
    );
    assert!(
        !calls.contains("describe-db-engine-versions"),
        "finding the server needs no upgrade targets: {calls}"
    );
}

/// Applying a patch: it runs and records itself; a failing statement
/// rolls the whole patch back; a locked table fails fast.
#[test]
fn applying_a_patch_runs_records_rolls_back_and_times_out() {
    let home = scratch_home("apply", WRITABLE_PROFILE);
    let pid = std::process::id();
    let vt = format!("pgman_it_dbv_{pid}");
    let tbl = format!("pgman_it_target_{pid}");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (scriptid int); INSERT INTO {vt} VALUES (1); CREATE TABLE {tbl} (id int)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cfg = pgman::query::patches::PatchesConfig {
        dir: String::new(),
        table: vt.clone(),
        column: "scriptid".into(),
    };
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    let patch = |id: i64, body: &str| {
        let text = format!("INSERT INTO {vt} (scriptid) VALUES ({id});\n{body}");
        (
            pgman::query::patches::patch_file(&format!("{id:03}-x.sql"), &text, &cfg),
            text,
        )
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let connect = || async {
            let (notice_tx, _n) = tokio::sync::mpsc::unbounded_channel();
            let (notification_tx, _m) = tokio::sync::mpsc::unbounded_channel();
            pgman::conn::connect_only(
                pgman::conn::Dsn::parse(DSN).unwrap(),
                false,
                30_000,
                notice_tx,
                notification_tx,
            )
            .await
            .unwrap()
            .0
        };
        let client = connect().await;

        // 2: applies and records itself.
        let (p2, sql2) = patch(2, &format!("ALTER TABLE {tbl} ADD COLUMN c int;"));
        let stmts = pgman::query::apply::check_patch(&writable, "pgman_test", &sql2, false)
            .unwrap()
            .statements;
        let done = pgman::query::apply::apply(&client, &cfg, &p2, &stmts, &|| false)
            .await
            .unwrap();
        assert!(done.recorded, "{done:?}");
        let applied = pgman::query::apply::applied_ids(&client, &cfg)
            .await
            .unwrap();
        assert!(applied.contains(&2));
        let next =
            pgman::query::apply::next_patch(&[p2.clone(), patch(3, "SELECT 1;").0], &applied);
        assert_eq!(next.map(|p| p.file), Some("003-x.sql".to_string()));

        // 3: the second statement fails, so its version row is rolled back too.
        let (p3, sql3) = patch(3, "SELECT * FROM pgman_it_no_such_table;");
        let stmts = pgman::query::apply::check_patch(&writable, "pgman_test", &sql3, false)
            .unwrap()
            .statements;
        let err = pgman::query::apply::apply(&client, &cfg, &p3, &stmts, &|| false)
            .await
            .unwrap_err();
        assert!(
            err.contains("statement 2 of 2 failed, nothing applied"),
            "{err}"
        );
        let applied = pgman::query::apply::applied_ids(&client, &cfg)
            .await
            .unwrap();
        assert!(!applied.contains(&3), "rolled back");

        // 4: a table someone else holds: fails on the lock timeout, not a hang.
        let holder = connect().await;
        holder
            .batch_execute(&format!("BEGIN; LOCK TABLE {tbl} IN ACCESS EXCLUSIVE MODE"))
            .await
            .unwrap();
        let (p4, sql4) = patch(4, &format!("ALTER TABLE {tbl} ADD COLUMN d int;"));
        let stmts = pgman::query::apply::check_patch(&writable, "pgman_test", &sql4, false)
            .unwrap()
            .statements;
        let started = std::time::Instant::now();
        let err = pgman::query::apply::apply(&client, &cfg, &p4, &stmts, &|| false)
            .await
            .unwrap_err();
        assert!(err.contains("lock timeout"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(15));
        holder.batch_execute("ROLLBACK").await.unwrap();
        assert!(!pgman::query::apply::applied_ids(&client, &cfg)
            .await
            .unwrap()
            .contains(&4));
    });
}

/// An environment database's pending patches: planned read-only with
/// their checks, then applied one transaction each, stopping at the first
/// failure, and refusing a plan the database has moved past.
/// A ref reads the patch files at its commit: the plan, and the apply
/// that runs the plan's texts, take the tag's patches only, never a
/// later commit's or an uncommitted one; the working tree's plan names
/// what differs from its commit.
#[test]
fn environment_patches_at_a_ref_plan_and_apply_that_commits_files_only() {
    let home = scratch_home("env-patch-ref", WRITABLE_PROFILE);
    let pid = std::process::id();
    let vt = format!("pgman_it_rv_{pid}");
    let tbl = format!("pgman_it_rt_{pid}");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1); CREATE TABLE {tbl} (id int)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let repo = home.join("checkout");
    let dir = repo.join("db/patches");
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.test")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output();
        out.is_ok_and(|o| o.status.success())
    };
    if !git(&["init", "-q", "-b", "main"]) {
        eprintln!("skipped: no git");
        return;
    }
    let patch = |name: &str, id: i64, col: &str| {
        std::fs::write(
            dir.join(name),
            format!(
                "INSERT INTO {vt} (id) VALUES ({id});\nALTER TABLE {tbl} ADD COLUMN {col} int;\n"
            ),
        )
        .unwrap();
    };
    std::fs::write(
        dir.join("001-old.sql"),
        format!("INSERT INTO {vt} (id) VALUES (1);\n"),
    )
    .unwrap();
    patch("002-a.sql", 2, "a");
    assert!(
        git(&["add", "."]) && git(&["commit", "-q", "-m", "release"]) && git(&["tag", "release-1"])
    );
    patch("003-b.sql", 3, "b");
    assert!(git(&["add", "."]) && git(&["commit", "-q", "-m", "next"]));
    patch("004-c.sql", 4, "c");
    let env = pgman::inventory::parse_config(&format!(
        "[[environments]]\nname = \"it-ref\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
         version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
        dir.display()
    ))
    .unwrap()
    .remove(0);
    let target = pgman::inventory::Target {
        database: "pgman_test".into(),
        server: "local".into(),
        role: pgman::mcp::connections::Role::Direct,
        replica_of: None,
        host: None,
        port: None,
        engine: None,
        status: None,
        class: None,
        multi_az: None,
        connect: Ok(pgman::inventory::ConnectSpec {
            dsn: pgman::conn::Dsn::parse(DSN).unwrap(),
            secret: None,
            password_env: None,
        }),
    };
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    let no_secrets: pgman::inventory::patching::FetchSecret =
        std::sync::Arc::new(|_| Err("no secrets in this test".into()));
    use pgman::inventory::patching::{apply, plan_from, PatchFrom, RunMode};
    let at = |r: &str| PatchFrom {
        git_ref: Some(r.into()),
        require_ref: true,
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let p = plan_from(
            &env,
            &target,
            &writable,
            &no_secrets,
            false,
            None,
            &at("release-1"),
        )
        .await
        .unwrap();
        let files: Vec<&str> = p.patches.iter().map(|x| x.file.file.as_str()).collect();
        assert_eq!(files, ["002-a.sql"]);
        assert_eq!(p.source.git_ref(), Some("release-1"));
        assert_eq!(p.source.sha().map(str::len), Some(40));
        assert!(p.source_warnings.is_empty(), "{:?}", p.source_warnings);
        assert!(
            p.files_from().contains(" at release-1 ("),
            "{}",
            p.files_from()
        );
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            RunMode::Apply,
            &Default::default(),
        )
        .await;
        assert!(r.error.is_none() && r.failed().is_none(), "{r:?}");

        // The working tree: the later commit's patch and the uncommitted
        // one, and the plan says the second isn't committed.
        let p = plan_from(
            &env,
            &target,
            &writable,
            &no_secrets,
            false,
            None,
            &PatchFrom::default(),
        )
        .await
        .unwrap();
        let files: Vec<&str> = p.patches.iter().map(|x| x.file.file.as_str()).collect();
        assert_eq!(files, ["003-b.sql", "004-c.sql"]);
        assert_eq!(p.source, pgman::patch_source::Source::WorkTree);
        assert!(
            p.source_warnings
                .contains(&"not committed: 004-c.sql".to_string()),
            "{:?}",
            p.source_warnings
        );
        // Required, but the database is this machine's: no refusal.
        let local = PatchFrom {
            git_ref: None,
            require_ref: true,
        };
        assert!(
            plan_from(&env, &target, &writable, &no_secrets, false, None, &local)
                .await
                .is_ok()
        );
        let e = plan_from(
            &env,
            &target,
            &writable,
            &no_secrets,
            false,
            None,
            &at("no-such-tag"),
        )
        .await
        .unwrap_err();
        assert!(e.contains("no commit"), "{e}");
    });
    let cols = batch_with_home(
        &home,
        &[
            "--sql",
            &format!(
                "SELECT string_agg(column_name, ',' ORDER BY column_name) FROM information_schema.columns WHERE table_name = '{tbl}'"
            ),
        ],
    );
    let cols = String::from_utf8_lossy(&cols.stdout);
    assert!(cols.contains("a,id"), "{cols}");
    let _ = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("DROP TABLE {vt}; DROP TABLE {tbl}"),
        ],
    );
}

#[test]
fn environment_patches_plan_then_apply_in_order_and_stop_at_a_failure() {
    let home = scratch_home("env-patch", WRITABLE_PROFILE);
    let pid = std::process::id();
    let vt = format!("pgman_it_pv_{pid}");
    let tbl = format!("pgman_it_pt_{pid}");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1); CREATE TABLE {tbl} (id int)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    let row = |id: i64| format!("INSERT INTO {vt} (id) VALUES ({id});\n");
    for (name, body) in [
        ("001-old.sql", row(1)),
        (
            "002-col.sql",
            format!("{}ALTER TABLE {tbl} ADD COLUMN c int;\n", row(2)),
        ),
        (
            "003-bad.sql",
            format!("{}SELECT * FROM pgman_it_no_such_table;\n", row(3)),
        ),
        (
            "004-col.sql",
            format!("{}ALTER TABLE {tbl} ADD COLUMN d int;\n", row(4)),
        ),
        (
            "005-idx.sql",
            format!(
                "{}CREATE INDEX CONCURRENTLY {tbl}_c ON {tbl} (c);\n",
                row(5)
            ),
        ),
    ] {
        std::fs::write(dir.join(name), body).unwrap();
    }
    let mut env = pgman::inventory::parse_config(&format!(
        "[[environments]]\nname = \"it-prod\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
         version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
        dir.display()
    ))
    .unwrap()
    .remove(0);
    let target = pgman::inventory::Target {
        database: "pgman_test".into(),
        server: "local".into(),
        role: pgman::mcp::connections::Role::Direct,
        replica_of: None,
        host: None,
        port: None,
        engine: None,
        status: None,
        class: None,
        multi_az: None,
        connect: Ok(pgman::inventory::ConnectSpec {
            dsn: pgman::conn::Dsn::parse(DSN).unwrap(),
            secret: None,
            password_env: None,
        }),
    };
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    let no_secrets: pgman::inventory::patching::FetchSecret =
        std::sync::Arc::new(|_| Err("no secrets in this test".into()));
    use pgman::inventory::patching::{apply, plan};
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let p = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap();
        assert!(p.protected, "named prod");
        assert_eq!(p.applied_max, Some(1));
        let files: Vec<&str> = p.patches.iter().map(|x| x.file.file.as_str()).collect();
        assert_eq!(files, ["002-col.sql", "003-bad.sql", "004-col.sql"]);
        let (at, why) = p.stopped_at.clone().unwrap();
        assert_eq!(at, "005-idx.sql");
        assert!(why.contains("CONCURRENTLY"), "{why}");

        // A read-only profile plans nothing.
        let ro = plan(
            &env,
            &target,
            &pgman::safety::SafetyConfig::default(),
            &no_secrets,
            false,
            None,
        )
        .await
        .unwrap();
        assert!(ro.patches.is_empty() && ro.stopped_at.unwrap().1.contains("read-only"));

        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            pgman::inventory::patching::RunMode::Apply,
            &Default::default(),
        )
        .await;
        assert_eq!(r.error, None);
        assert_eq!(r.results.len(), 2, "stops at 003: {r:?}");
        assert_eq!(r.results[0].outcome, Ok(2));
        assert!(r.results[1]
            .outcome
            .as_ref()
            .unwrap_err()
            .contains("nothing applied"));
        assert!(
            r.summary()
                .starts_with("applied 1, then 003-bad.sql failed"),
            "{}",
            r.summary()
        );
        assert_eq!(r.recorded_after, Some(2), "002 recorded, 003 rolled back");

        // Fix 003 on disk and plan again.
        std::fs::write(dir.join("003-bad.sql"), row(3)).unwrap();
        let p2 = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap();
        assert_eq!(p2.applied_max, Some(2));
        assert_eq!(p2.patches.len(), 2);

        // Someone else applies 004 meanwhile: the plan is refused before 003 runs.
        let out = batch_with_home(
            &home,
            &["--yes", "--sql", &format!("INSERT INTO {vt} VALUES (4)")],
        );
        assert!(out.status.success());
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p2,
            pgman::inventory::patching::RunMode::Apply,
            &Default::default(),
        )
        .await;
        let err = r.results[0].outcome.as_ref().unwrap_err();
        assert!(
            err.contains("004-col.sql was applied by someone else"),
            "{err}"
        );

        // Now 003 is a gap below the recorded 4: planned again, it's left
        // out and named, not run after 004.
        let gap = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap();
        assert!(gap.patches.is_empty(), "{:?}", gap.patches);
        assert_eq!(gap.below_recorded, ["003-bad.sql"]);
        let out = batch_with_home(
            &home,
            &["--yes", "--sql", &format!("DELETE FROM {vt} WHERE id = 4")],
        );
        assert!(out.status.success());

        // A replica is refused outright.
        let mut replica = target.clone();
        replica.role = pgman::mcp::connections::Role::Replica;
        assert!(plan(&env, &replica, &writable, &no_secrets, false, None)
            .await
            .unwrap_err()
            .contains("replica"));
        env.protected = Some(false);
        assert!(
            !plan(&env, &target, &writable, &no_secrets, false, None)
                .await
                .unwrap()
                .protected
        );

        // A plan whose statements aren't its text's is refused.
        let mut fresh = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap();
        assert_eq!(fresh.patches[0].file.file, "003-bad.sql");
        fresh.patches[0].statements.push("SELECT 1".into());
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &fresh,
            pgman::inventory::patching::RunMode::Apply,
            &Default::default(),
        )
        .await;
        let err = r.results[0].outcome.as_ref().unwrap_err();
        assert!(err.contains("differ from the plan"), "{err}");

        // A patch that runs but doesn't record its own id stops the run.
        let mut fresh = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap();
        let wrong = format!("INSERT INTO {vt} (id) VALUES (33);");
        fresh.patches[0].text = wrong.clone();
        fresh.patches[0].statements = vec![wrong.trim_end_matches(';').to_string()];
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &fresh,
            pgman::inventory::patching::RunMode::Apply,
            &Default::default(),
        )
        .await;
        let err = r.results[0].outcome.as_ref().unwrap_err();
        assert!(err.contains("recorded no version row 3"), "{err}");
        assert_eq!(r.results.len(), 1, "and nothing after it runs");
        // (It did record 33, which would make every file a gap below it.)
        let out = batch_with_home(
            &home,
            &["--yes", "--sql", &format!("DELETE FROM {vt} WHERE id = 33")],
        );
        assert!(out.status.success());

        // Two files with one id, or a name that disagrees with its id: fix the files first.
        std::fs::write(dir.join("003-dup.sql"), row(3)).unwrap();
        let (at, why) = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap()
            .stopped_at
            .unwrap();
        assert!(
            at.starts_with("003-") && why.contains("records version 3 too"),
            "{why}"
        );
        std::fs::remove_file(dir.join("003-dup.sql")).unwrap();
        // (Without 005, which would sort first and stop on CONCURRENTLY.)
        std::fs::remove_file(dir.join("005-idx.sql")).unwrap();
        std::fs::write(dir.join("003-bad.sql"), row(7)).unwrap();
        let (at, why) = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap()
            .stopped_at
            .unwrap();
        assert_eq!(at, "003-bad.sql");
        assert!(
            why.contains("its name says 3 but it records version 7"),
            "{why}"
        );
    });
}

/// A patch that needs no transaction is refused until planned outside
/// one; then it runs statement by statement, and a failure part-way says
/// what stayed applied.
#[test]
fn a_patch_planned_outside_a_transaction_runs_vacuum_and_concurrently() {
    let home = scratch_home("env-patch-outside", WRITABLE_PROFILE);
    let pid = std::process::id();
    let vt = format!("pgman_it_ov_{pid}");
    let tbl = format!("pgman_it_ot_{pid}");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1); CREATE TABLE {tbl} (id int); INSERT INTO {tbl} VALUES (1), (1)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    let row = |id: i64| format!("INSERT INTO {vt} (id) VALUES ({id});\n");
    for (name, body) in [
        (
            "002-col.sql",
            // Fails first: an ordinary patch in an outside plan still
            // runs in its own transaction, so this rolls back whole.
            format!(
                "{}ALTER TABLE {tbl} ADD COLUMN c int;\nSELECT * FROM pgman_it_no_such_table;\n",
                row(2)
            ),
        ),
        ("003-vac.sql", format!("{}VACUUM ANALYZE {tbl};\n", row(3))),
        (
            "004-idx.sql",
            format!(
                // The unique one fails on the duplicate ids, leaving it INVALID.
                "{}CREATE INDEX CONCURRENTLY {tbl}_c ON {tbl} (c);\n\
                 CREATE UNIQUE INDEX CONCURRENTLY {tbl}_u ON {tbl} (id);\n",
                row(4)
            ),
        ),
    ] {
        std::fs::write(dir.join(name), body).unwrap();
    }
    let env = pgman::inventory::parse_config(&format!(
        "[[environments]]\nname = \"it-outside\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
         version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
        dir.display()
    ))
    .unwrap()
    .remove(0);
    let target = pgman::inventory::Target {
        database: "pgman_test".into(),
        server: "local".into(),
        role: pgman::mcp::connections::Role::Direct,
        replica_of: None,
        host: None,
        port: None,
        engine: None,
        status: None,
        class: None,
        multi_az: None,
        connect: Ok(pgman::inventory::ConnectSpec {
            dsn: pgman::conn::Dsn::parse(DSN).unwrap(),
            secret: None,
            password_env: None,
        }),
    };
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    let no_secrets: pgman::inventory::patching::FetchSecret =
        std::sync::Arc::new(|_| Err("no secrets in this test".into()));
    use pgman::inventory::patching::{apply, plan};
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let inside = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap();
        let files: Vec<&str> = inside
            .patches
            .iter()
            .map(|x| x.file.file.as_str())
            .collect();
        assert_eq!(files, ["002-col.sql"]);
        let (at, why) = inside.stopped_at.clone().unwrap();
        assert!(at == "003-vac.sql" && why.contains("VACUUM"), "{why}");
        assert!(inside.outside_would_help);

        let p = plan(&env, &target, &writable, &no_secrets, true, None)
            .await
            .unwrap();
        let shape: Vec<(&str, Option<&str>)> = p
            .patches
            .iter()
            .map(|x| (x.file.file.as_str(), x.outside))
            .collect();
        assert_eq!(
            shape,
            [
                ("002-col.sql", None),
                ("003-vac.sql", Some("VACUUM")),
                ("004-idx.sql", Some("CONCURRENTLY")),
            ]
        );
        assert!(p.needs_typed() && !p.protected && !p.outside_would_help);
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            pgman::inventory::patching::RunMode::Apply,
            &Default::default(),
        )
        .await;
        let err = r.results[0].outcome.as_ref().unwrap_err();
        assert!(err.contains("nothing applied"), "{err}");
        assert_eq!(r.recorded_after, Some(1), "002 rolled back, row and all");
        std::fs::write(
            dir.join("002-col.sql"),
            format!("{}ALTER TABLE {tbl} ADD COLUMN c int;\n", row(2)),
        )
        .unwrap();

        // A plan made outside can't be run as one made inside.
        let p = plan(&env, &target, &writable, &no_secrets, true, None)
            .await
            .unwrap();
        let mut forged = p.clone();
        forged.outside_transaction = false;
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &forged,
            pgman::inventory::patching::RunMode::Apply,
            &Default::default(),
        )
        .await;
        let err = r.results[1].outcome.as_ref().unwrap_err();
        assert!(err.contains("can't run in a transaction"), "{err}");

        // 002 ran in a transaction above; plan again from where it is.
        let p = plan(&env, &target, &writable, &no_secrets, true, None)
            .await
            .unwrap();
        // Nor run with a patch's no-transaction mark taken off.
        let mut forged = p.clone();
        forged.patches[0].outside = None;
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &forged,
            pgman::inventory::patching::RunMode::Apply,
            &Default::default(),
        )
        .await;
        let err = r.results[0].outcome.as_ref().unwrap_err();
        assert!(err.contains("differ from the plan"), "{err}");
        // Nor when what the guards would ask about disagrees with what the
        // apply-time check finds: the confirmation answered other questions.
        assert!(p.patches[0].confirms.is_empty(), "{:?}", p.patches[0]);
        let mut forged = p.clone();
        forged.patches[0].confirms.push("TRUNCATE".into());
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &forged,
            pgman::inventory::patching::RunMode::Apply,
            &Default::default(),
        )
        .await;
        let err = r.results[0].outcome.as_ref().unwrap_err();
        assert!(
            err.contains("would ask about other statements than the plan named"),
            "{err}"
        );
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            pgman::inventory::patching::RunMode::Apply,
            &Default::default(),
        )
        .await;
        assert_eq!(r.error, None);
        assert_eq!(r.results[0].outcome, Ok(2), "VACUUM ran: {r:?}");
        let err = r.results[1].outcome.as_ref().unwrap_err();
        assert!(
            err.starts_with("statement 3 of 3 failed outside a transaction")
                && err.contains("2 earlier statement(s) stay applied")
                && err.contains("version 4 IS recorded")
                && err.contains("leaves an INVALID index"),
            "{err}"
        );
        assert_eq!(r.recorded_after, Some(4));
        let out = batch_with_home(
            &home,
            &[
                "--format",
                "csv",
                "--sql",
                &format!(
                    "SELECT c.relname, i.indisvalid FROM pg_index i \
                     JOIN pg_class c ON c.oid = i.indexrelid \
                     WHERE i.indrelid = '{tbl}'::regclass ORDER BY 1"
                ),
            ],
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains(&format!("{tbl}_c,t")) && stdout.contains(&format!("{tbl}_u,f")),
            "the first index stayed, the failed one is INVALID: {stdout}"
        );
    });
}

/// Outside a transaction a statement runs with no statement timeout —
/// a long concurrent build cut short is left INVALID — and the session's
/// own timeout is back afterwards, for the patches after it.
#[test]
fn outside_a_transaction_lifts_the_statement_timeout_then_restores_it() {
    let home = scratch_home("apply-outside-timeout", WRITABLE_PROFILE);
    let vt = format!("pgman_it_otv_{}", std::process::id());
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cfg = pgman::query::patches::PatchesConfig {
        dir: String::new(),
        table: vt.clone(),
        column: "id".into(),
    };
    let text = format!("INSERT INTO {vt} (id) VALUES (2);\nSELECT pg_sleep(1.5);");
    let file = pgman::query::patches::patch_file("002-x.sql", &text, &cfg);
    let statements = vec![
        format!("INSERT INTO {vt} (id) VALUES (2)"),
        "SELECT pg_sleep(1.5)".to_string(),
    ];
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (notice_tx, _n) = tokio::sync::mpsc::unbounded_channel();
        let (notification_tx, _m) = tokio::sync::mpsc::unbounded_channel();
        // The session's own limit is shorter than the statement.
        let client = pgman::conn::connect_only(
            pgman::conn::Dsn::parse(DSN).unwrap(),
            false,
            500,
            notice_tx,
            notification_tx,
        )
        .await
        .unwrap()
        .0;
        let done = pgman::query::apply::apply_outside(&client, &cfg, &file, &statements, &|| false)
            .await
            .expect("ran past the session's 500 ms");
        assert!(done.recorded);
        let timeout: String = client
            .query_one("SHOW statement_timeout", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(timeout, "500ms", "restored for the next patch");
        // And restored after a failure too.
        let bad = vec!["SELECT * FROM pgman_it_no_such_table".to_string()];
        assert!(
            pgman::query::apply::apply_outside(&client, &cfg, &file, &bad, &|| false)
                .await
                .is_err()
        );
        let timeout: String = client
            .query_one("SHOW statement_timeout", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(timeout, "500ms");
    });
}

/// A cancel during a run stops the running statement on the server:
/// outside a transaction what ran stays, inside one the patch rolls back.
#[test]
fn cancelling_a_run_stops_the_running_statement() {
    let home = scratch_home("env-patch-cancel", WRITABLE_PROFILE);
    let pid = std::process::id();
    let vt = format!("pgman_it_cv_{pid}");
    let tbl = format!("pgman_it_ct_{pid}");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1); CREATE TABLE {tbl} (id int)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    let row = |id: i64| format!("INSERT INTO {vt} (id) VALUES ({id});\n");
    std::fs::write(
        dir.join("002-vac.sql"),
        format!("{}VACUUM {tbl};\nSELECT pg_sleep(60);\n", row(2)),
    )
    .unwrap();
    std::fs::write(
        dir.join("003-slow.sql"),
        format!("{}SELECT pg_sleep(60);\n", row(3)),
    )
    .unwrap();
    let env = pgman::inventory::parse_config(&format!(
        "[[environments]]\nname = \"it-cancel\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
         version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
        dir.display()
    ))
    .unwrap()
    .remove(0);
    let target = pgman::inventory::Target {
        database: "pgman_test".into(),
        server: "local".into(),
        role: pgman::mcp::connections::Role::Direct,
        replica_of: None,
        host: None,
        port: None,
        engine: None,
        status: None,
        class: None,
        multi_az: None,
        connect: Ok(pgman::inventory::ConnectSpec {
            dsn: pgman::conn::Dsn::parse(DSN).unwrap(),
            secret: None,
            password_env: None,
        }),
    };
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    let no_secrets: pgman::inventory::patching::FetchSecret =
        std::sync::Arc::new(|_| Err("no secrets in this test".into()));
    use pgman::inventory::patching::{apply, plan, CancelSlot};
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        // Cancels once the run has connected and is into its sleep.
        let run = |p: pgman::inventory::patching::PatchPlan| {
            let (env, target, writable, no_secrets) = (
                env.clone(),
                target.clone(),
                writable.clone(),
                no_secrets.clone(),
            );
            async move {
                let slot = CancelSlot::default();
                let started = std::time::Instant::now();
                let running = {
                    let slot = slot.clone();
                    tokio::spawn(async move {
                        apply(
                            &env,
                            &target,
                            &writable,
                            &no_secrets,
                            &p,
                            pgman::inventory::patching::RunMode::Apply,
                            &slot,
                        )
                        .await
                    })
                };
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                assert!(slot.cancel(), "connected within 2 s");
                let report = running.await.unwrap();
                assert!(
                    started.elapsed() < std::time::Duration::from_secs(20),
                    "stopped well before the 60 s sleep"
                );
                assert!(!slot.cancel(), "emptied once the run is over");
                report
            }
        };

        let p = plan(&env, &target, &writable, &no_secrets, true, None)
            .await
            .unwrap();
        assert_eq!(p.patches.len(), 2);
        // Cancelled before it connected: it starts nothing.
        let early = CancelSlot::default();
        assert!(!early.cancel());
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            pgman::inventory::patching::RunMode::Apply,
            &early,
        )
        .await;
        assert_eq!(r.results.len(), 1);
        assert!(r.results[0]
            .outcome
            .as_ref()
            .unwrap_err()
            .starts_with("cancelled before it started"));
        assert_eq!(r.recorded_after, Some(1), "nothing ran");
        let r = run(p).await;
        let err = r.results[0].outcome.as_ref().unwrap_err();
        assert!(
            err.contains("canceling statement due to user request")
                && err.contains("version 2 IS recorded"),
            "outside: what ran stays: {err}"
        );
        assert_eq!(r.results.len(), 1, "and nothing after it runs");

        let p = plan(&env, &target, &writable, &no_secrets, true, None)
            .await
            .unwrap();
        assert_eq!(p.patches[0].file.file, "003-slow.sql");
        let r = run(p).await;
        let err = r.results[0].outcome.as_ref().unwrap_err();
        assert!(
            err.contains("nothing applied") && err.contains("canceling statement"),
            "inside: rolled back: {err}"
        );
        assert_eq!(r.recorded_after, Some(2));
    });
}

/// A cancel that lands between two statements — when nothing is running
/// for the server's cancel to stop — still stops the patch: in its
/// transaction nothing is committed or recorded, outside one it stops and
/// says what stayed. Found by the 2026-10-22 release panel: the flag was
/// read only between patches, so the rest of the patch ran and committed.
///
/// Deterministic: the patch waits on an advisory lock the test holds, the
/// test swaps the run's server cancel for a no-op and cancels (only the
/// flag is set), then lets the statement finish. The flag is set before
/// that statement ends, so the next check sees it.
#[test]
fn a_cancel_between_statements_stops_the_patch() {
    let home = scratch_home("env-patch-cancel-between", WRITABLE_PROFILE);
    let pid = std::process::id();
    let vt = format!("pgman_it_bv_{pid}");
    let made = format!("pgman_it_bm_{pid}");
    let key = i64::from(pid) + 7_000_000;
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    let row = |id: i64| format!("INSERT INTO {vt} (id) VALUES ({id});\n");
    let wait = format!("SELECT pg_advisory_xact_lock({key});\n");
    std::fs::write(
        dir.join("002-tx.sql"),
        format!("{}{wait}CREATE TABLE {made} (id int);\n", row(2)),
    )
    .unwrap();
    let (env, target) = local_env("it-cancel-between", "pgman_test", &vt, &dir);
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    let no_secrets: pgman::inventory::patching::FetchSecret =
        std::sync::Arc::new(|_| Err("no secrets in this test".into()));
    use pgman::inventory::patching::{apply, plan, CancelSlot, PatchPlan, RunMode};
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let admin = raw("pgman_test").await;
        admin
            .batch_execute(&format!(
                "CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1)"
            ))
            .await
            .unwrap();
        // Runs `p` while holding the lock; once the run waits on it,
        // cancels with only the flag, then lets it go.
        let run_cancelled_in_the_wait = |p: PatchPlan| {
            let (env, target, writable, no_secrets) = (
                env.clone(),
                target.clone(),
                writable.clone(),
                no_secrets.clone(),
            );
            async move {
                let holder = raw("pgman_test").await;
                holder
                    .execute("SELECT pg_advisory_lock($1)", &[&key])
                    .await
                    .unwrap();
                let slot = CancelSlot::default();
                let running = {
                    let slot = slot.clone();
                    tokio::spawn(async move {
                        apply(
                            &env,
                            &target,
                            &writable,
                            &no_secrets,
                            &p,
                            RunMode::Apply,
                            &slot,
                        )
                        .await
                    })
                };
                let mut waiting = false;
                for _ in 0..200 {
                    let n: i64 = holder
                        .query_one(
                            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' \
                             AND NOT granted AND objid = ($1::bigint & 4294967295)::oid",
                            &[&key],
                        )
                        .await
                        .unwrap()
                        .get(0);
                    if n > 0 {
                        waiting = true;
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                assert!(waiting, "the run reached the lock");
                // The run set its server cancel before its first patch.
                slot.set(std::sync::Arc::new(|| {}));
                assert!(slot.cancel());
                holder
                    .execute("SELECT pg_advisory_unlock($1)", &[&key])
                    .await
                    .unwrap();
                running.await.unwrap()
            }
        };

        let p = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap();
        assert_eq!(p.patches.len(), 1);
        let r = run_cancelled_in_the_wait(p).await;
        assert_eq!(r.results.len(), 1, "{r:?}");
        let err = r.results[0].outcome.as_ref().unwrap_err();
        assert_eq!(
            err, "cancelled before statement 3 of 3; rolled back, nothing applied",
            "inside: the rest of the patch never ran"
        );
        assert_eq!(r.recorded_after, Some(1), "its version row rolled back");
        let present: bool = admin
            .query_one("SELECT to_regclass($1) IS NOT NULL", &[&made])
            .await
            .unwrap()
            .get(0);
        assert!(!present, "nothing after the cancel ran");

        // Outside a transaction: what ran stays, and it says so.
        std::fs::write(
            dir.join("002-tx.sql"),
            format!("{}CREATE TABLE {made} (id int);\n", row(2)),
        )
        .unwrap();
        std::fs::write(
            dir.join("003-out.sql"),
            format!("{}{wait}VACUUM {made};\n", row(3)),
        )
        .unwrap();
        let p = plan(&env, &target, &writable, &no_secrets, true, None)
            .await
            .unwrap();
        assert_eq!(p.patches.len(), 2);
        let r = run_cancelled_in_the_wait(p).await;
        assert_eq!(r.results.len(), 2, "{r:?}");
        assert_eq!(r.results[0].outcome, Ok(2));
        let err = r.results[1].outcome.as_ref().unwrap_err();
        assert!(
            err.starts_with("cancelled before statement 3 of 3, outside a transaction")
                && err.contains("2 earlier statement(s) stay applied")
                && err.contains("version 3 IS recorded"),
            "{err}"
        );
        assert_eq!(r.recorded_after, Some(3));
    });
}

/// A cancel after a patch's last statement, before its commit, rolls it
/// back too; and a dry run's patch stops the same way.
#[test]
fn a_cancel_before_the_commit_rolls_the_patch_back() {
    let home = scratch_home("apply-cancel-commit", WRITABLE_PROFILE);
    let vt = it_name("ccv");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cfg = pgman::query::patches::PatchesConfig {
        dir: String::new(),
        table: vt.clone(),
        column: "id".into(),
    };
    let text = format!("INSERT INTO {vt} (id) VALUES (2);\nSELECT 1;");
    let file = pgman::query::patches::patch_file("002-x.sql", &text, &cfg);
    let statements = vec![
        format!("INSERT INTO {vt} (id) VALUES (2)"),
        "SELECT 1".into(),
    ];
    // `true` from the `n`th ask on: before statement n, or (n = 3) the commit.
    let from = |n: usize| {
        let asked = std::sync::atomic::AtomicUsize::new(0);
        move || asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 >= n
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let client = raw("pgman_test").await;
        let err = pgman::query::apply::apply(&client, &cfg, &file, &statements, &from(3))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            "cancelled before the commit, all 2 statement(s) run; rolled back, nothing applied"
        );
        let err = pgman::query::apply::apply(&client, &cfg, &file, &statements, &from(2))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            "cancelled before statement 2 of 2; rolled back, nothing applied"
        );
        let ids = pgman::query::apply::applied_ids(&client, &cfg)
            .await
            .unwrap();
        assert_eq!(ids, [1], "nothing committed");
        // A dry run's patch, inside the transaction the caller holds.
        pgman::query::apply::begin(&client).await.unwrap();
        let err = pgman::query::apply::try_patch(&client, &cfg, &file, &statements, &from(2))
            .await
            .unwrap_err();
        assert_eq!(err, "cancelled before statement 2 of 2");
        pgman::query::apply::rollback(&client).await.unwrap();
        // And with no cancel it goes through.
        let done = pgman::query::apply::apply(&client, &cfg, &file, &statements, &|| false)
            .await
            .unwrap();
        assert!(done.recorded);
    });
}

/// A `DO` block can call `set_config` where the patch check can't see it
/// (it's in a dollar-quoted body) and lift the statement timeout for the
/// session, past its own commit. Both timeouts are set again before every
/// statement, so the next statement — the next patch's here — runs under
/// pgman's limits all the same. Found by the 2026-10-22 release panel.
#[test]
fn a_do_block_cannot_lift_the_timeouts_for_the_statements_after_it() {
    let home = scratch_home("apply-do-timeout", WRITABLE_PROFILE);
    let vt = it_name("dov");
    let seen = it_name("dos");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!(
                "CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1); \
                 CREATE TABLE {seen} (st text, lt text)"
            ),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cfg = pgman::query::patches::PatchesConfig {
        dir: String::new(),
        table: vt.clone(),
        column: "id".into(),
    };
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    let lift = format!(
        "INSERT INTO {vt} (id) VALUES (2);\n\
         DO $$ BEGIN \
           PERFORM set_config('statement_timeout', '0', false); \
           PERFORM set_config('lock_timeout', '0', false); \
         END $$;\n"
    );
    let record = format!(
        "INSERT INTO {vt} (id) VALUES (3);\n\
         INSERT INTO {seen} SELECT current_setting('statement_timeout'), current_setting('lock_timeout');\n"
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let client = raw("pgman_test").await;
        for (name, text) in [("002-lift.sql", &lift), ("003-record.sql", &record)] {
            let file = pgman::query::patches::patch_file(name, text, &cfg);
            let statements = pgman::query::apply::check_patch(&writable, "pgman_test", text, false)
                .unwrap_or_else(|e| panic!("{name}: the check lets it through: {e}"))
                .statements;
            let done = pgman::query::apply::apply(&client, &cfg, &file, &statements, &|| false)
                .await
                .unwrap();
            assert!(done.recorded, "{name}");
        }
        // The lift did reach the session, past its commit…
        let session: String = client
            .query_one("SHOW statement_timeout", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(session, "0", "the DO block's change outlived its commit");
        // …but the next statement ran under pgman's own limits.
        let row = client
            .query_one(&format!("SELECT st, lt FROM {seen}"), &[])
            .await
            .unwrap();
        assert_eq!(
            (row.get::<_, String>(0), row.get::<_, String>(1)),
            ("10min".to_string(), "5s".to_string())
        );
    });
}

/// The local test server as an environment's only database, `db`, with
/// its version table `vt` and patches in `dir`.
fn local_env(
    name: &str,
    db: &str,
    vt: &str,
    dir: &std::path::Path,
) -> (pgman::inventory::Environment, pgman::inventory::Target) {
    let env = pgman::inventory::parse_config(&format!(
        "[[environments]]\nname = \"{name}\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
         version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
        dir.display()
    ))
    .unwrap()
    .remove(0);
    let mut dsn = pgman::conn::Dsn::parse(DSN).unwrap();
    dsn.dbname = db.to_string();
    let target = pgman::inventory::Target {
        database: db.into(),
        server: "local".into(),
        role: pgman::mcp::connections::Role::Direct,
        replica_of: None,
        host: None,
        port: None,
        engine: None,
        status: None,
        class: None,
        multi_az: None,
        connect: Ok(pgman::inventory::ConnectSpec {
            dsn,
            secret: None,
            password_env: None,
        }),
    };
    (env, target)
}

/// A plain connection to `db` on the local test server.
async fn raw(db: &str) -> tokio_postgres::Client {
    let dsn = DSN.replace("/pgman_test?", &format!("/{db}?"));
    let (c, conn) = tokio_postgres::connect(&dsn, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    c
}

/// A dry run runs every patch in one transaction — a later patch sees
/// what an earlier one did — and rolls it all back: nothing recorded,
/// nothing changed, and a real run afterwards goes through. A patch
/// that can't run in a transaction ends it.
#[test]
fn a_dry_run_runs_every_patch_then_rolls_it_all_back() {
    let home = scratch_home("env-patch-dry", WRITABLE_PROFILE);
    let pid = std::process::id();
    let vt = format!("pgman_it_dv_{pid}");
    let tbl = format!("pgman_it_dt_{pid}");
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    let row = |id: i64| format!("INSERT INTO {vt} (id) VALUES ({id});\n");
    let write = |name: &str, body: String| std::fs::write(dir.join(name), body).unwrap();
    write(
        "002-col.sql",
        format!("{}ALTER TABLE {tbl} ADD COLUMN c int;\n", row(2)),
    );
    // Only works after 002: the dry run holds one transaction throughout.
    write(
        "003-default.sql",
        format!(
            "{}ALTER TABLE {tbl} ALTER COLUMN c SET DEFAULT 7;\n",
            row(3)
        ),
    );
    write(
        "004-bad.sql",
        format!("{}SELECT * FROM pgman_it_no_such_table;\n", row(4)),
    );
    let (env, target) = local_env("it-dry", "pgman_test", &vt, &dir);
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    let no_secrets: pgman::inventory::patching::FetchSecret =
        std::sync::Arc::new(|_| Err("no secrets in this test".into()));
    use pgman::inventory::patching::{apply, plan, RunMode};
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let c = raw("pgman_test").await;
        c.batch_execute(&format!(
            "CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1); CREATE TABLE {tbl} (id int)"
        ))
        .await
        .unwrap();
        let columns = || async {
            c.query_one(
                "SELECT count(*) FROM information_schema.columns WHERE table_name = $1",
                &[&tbl],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
        };
        let p = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap();
        assert_eq!(p.patches.len(), 3);
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            RunMode::DryRun,
            &Default::default(),
        )
        .await;
        assert_eq!(r.error, None);
        assert_eq!(r.results[0].outcome, Ok(2));
        assert_eq!(r.results[1].outcome, Ok(2), "003 saw 002's column");
        let err = r.results[2].outcome.as_ref().unwrap_err();
        assert!(err.contains("pgman_it_no_such_table"), "{err}");
        assert_eq!(r.recorded_after, Some(1), "all rolled back: {r:?}");
        assert_eq!(columns().await, 1, "the column went with it");
        assert!(r
            .summary()
            .starts_with("dry run: ran 2, then 004-bad.sql failed"));
        assert_eq!(r.schema_changes, None, "a failed run has no schema to read");

        // All of them through: what they change in the schema, read in
        // the transaction before it's rolled back.
        write(
            "004-bad.sql",
            format!(
                "{}CREATE INDEX {tbl}_id ON {tbl} (id);\n\
                 CREATE FUNCTION {tbl}_fn() RETURNS int LANGUAGE sql AS 'SELECT 1';\n",
                row(4)
            ),
        );
        let p = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap();
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            RunMode::DryRun,
            &Default::default(),
        )
        .await;
        assert_eq!(r.failed(), None, "{r:?}");
        let changes = pgman::schema_diff::render_changes(r.schema_changes.as_ref().unwrap());
        assert!(
            changes.contains(&format!("+ column public.{tbl}.c integer")),
            "{changes}"
        );
        assert!(
            changes.contains(&format!("+ index CREATE INDEX {tbl}_id")),
            "{changes}"
        );
        assert!(
            changes.contains(&format!("+ function public.{tbl}_fn()")),
            "{changes}"
        );
        assert!(
            pgman::apply_cli::render_report(&r).contains("schema changes:\n"),
            "the command line says so"
        );
        assert_eq!(columns().await, 1, "and still rolled back");

        // A patch with no transaction ends the dry run before it starts.
        write("004-bad.sql", format!("{}VACUUM {tbl};\n", row(4)));
        let p = plan(&env, &target, &writable, &no_secrets, true, None)
            .await
            .unwrap();
        assert_eq!(p.patches[2].outside, Some("VACUUM"));
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            RunMode::DryRun,
            &Default::default(),
        )
        .await;
        assert_eq!(r.results.len(), 3);
        assert_eq!(
            r.results[2].outcome,
            Err("VACUUM can't run in a transaction, so the dry run stops here".into())
        );
        assert_eq!(r.recorded_after, Some(1));
        assert_eq!(columns().await, 1);

        // Nothing was left behind: the same plan applies for real.
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            RunMode::Apply,
            &Default::default(),
        )
        .await;
        assert_eq!(r.failed(), None, "{r:?}");
        assert_eq!(r.recorded_after, Some(4));
        assert_eq!(columns().await, 2);
    });
}

/// Applying to a copy patches a fresh template copy of the database for
/// real and drops it, leaving the database itself as it was; with anyone
/// else connected to the database it makes no copy at all.
#[test]
fn applying_to_a_copy_patches_the_copy_then_drops_it() {
    let home = scratch_home("env-patch-copy", WRITABLE_PROFILE);
    let pid = std::process::id();
    let src = format!("pgman_it_src_{pid}");
    let vt = "pgman_it_cv";
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    for id in [2, 3] {
        std::fs::write(
            dir.join(format!("00{id}-t.sql")),
            format!("INSERT INTO {vt} (id) VALUES ({id});\nCREATE TABLE t{id} (id int);\n"),
        )
        .unwrap();
    }
    let (env, target) = local_env("it-copy", &src, vt, &dir);
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    let no_secrets: pgman::inventory::patching::FetchSecret =
        std::sync::Arc::new(|_| Err("no secrets in this test".into()));
    use pgman::inventory::patching::{apply, plan, RunMode};
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let admin = raw("pgman_test").await;
        for sql in [
            format!("DROP DATABASE IF EXISTS {src}"),
            format!("CREATE DATABASE {src}"),
        ] {
            admin.batch_execute(&sql).await.unwrap();
        }
        let on_src = raw(&src).await;
        on_src
            .batch_execute(&format!(
                "CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1)"
            ))
            .await
            .unwrap();
        let p = plan(&env, &target, &writable, &no_secrets, false, None)
            .await
            .unwrap();
        assert_eq!(p.patches.len(), 2);
        // Connected to it: no copy.
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            RunMode::Copy,
            &Default::default(),
        )
        .await;
        let err = r.error.clone().expect("refused");
        assert!(err.contains("needs nobody else connected"), "{err}");
        assert_eq!(r.copy, None);
        drop(on_src);
        // Wait for that session (and the plan's) to be gone.
        let others = || async {
            admin
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = $1",
                    &[&src],
                )
                .await
                .unwrap()
                .get::<_, i64>(0)
        };
        for _ in 0..40 {
            if others().await == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let r = apply(
            &env,
            &target,
            &writable,
            &no_secrets,
            &p,
            RunMode::Copy,
            &Default::default(),
        )
        .await;
        assert_eq!(r.error, None, "{r:?}");
        assert_eq!(r.failed(), None, "{r:?}");
        assert_eq!(r.recorded_after, Some(3), "the copy took both");
        let copy = r.copy.clone().expect("a copy was made");
        assert!(
            copy.name.starts_with(&format!("{src}_pgman_copy_")),
            "{copy:?}"
        );
        assert_eq!(copy.dropped, Ok(()));
        let left: i64 = admin
            .query_one(
                "SELECT count(*) FROM pg_database WHERE datname LIKE $1",
                &[&format!("{src}_pgman_copy_%")],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(left, 0, "the copy is gone");
        // The one DROP DATABASE pgman runs takes only a name it made.
        let err = pgman::query::apply::drop_copy(&admin, &src)
            .await
            .unwrap_err();
        assert!(err.contains("isn't a copy pgman made"), "{err}");
        let on_src = raw(&src).await;
        let max: i32 = on_src
            .query_one(&format!("SELECT max(id) FROM {vt}"), &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(max, 1, "the database itself is untouched");
        drop(on_src);
        for _ in 0..40 {
            if others().await == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {src}"))
            .await
            .unwrap();
    });
}

/// `apply_patches` end to end over stdio: the operator is asked, a wrong
/// name applies nothing, the right one applies the pending patch.
#[test]
fn mcp_apply_patches_asks_the_operator_and_applies_on_the_typed_name() {
    use std::io::{BufRead, Write};
    let home = scratch_home("mcp-apply", WRITABLE_PROFILE);
    let pid = std::process::id();
    let vt = format!("pgman_it_mv_{pid}");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("002-x.sql"),
        format!("INSERT INTO {vt} (id) VALUES (2);\n"),
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        format!(
            "[[environments]]\nname = \"it-prod\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
             version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
            dir.display()
        ),
    )
    .unwrap();
    let mut child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .current_dir(&home)
        .args(["mcp", "serve"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next =
        || -> serde_json::Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{{"elicitation":{{}}}}}}}}"#).unwrap();
    next();
    let args =
        serde_json::json!({"environment": "it-prod", "server": "local", "database": "pgman_test"});
    let mut call = |id: u64, answer: serde_json::Value| -> (String, bool, String) {
        writeln!(stdin, "{}", tool_call(id, "apply_patches", args.clone())).unwrap();
        let ask = next();
        assert_eq!(ask["method"], "elicitation/create", "{ask}");
        let message = ask["params"]["message"].as_str().unwrap().to_string();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc": "2.0", "id": ask["id"], "result": answer})
        )
        .unwrap();
        let (text, is_error) = reply(&[next()], id);
        (text, is_error, message)
    };
    let (text, is_error, message) = call(
        2,
        serde_json::json!({"action": "accept", "content": {"environment": "it-pro"}}),
    );
    assert!(
        message.contains("002-x.sql") && message.contains("type its name"),
        "{message}"
    );
    assert!(is_error && text.contains("doesn't match it-prod"), "{text}");
    assert!(
        text.contains("only if the operator asks to retry"),
        "{text}"
    );
    assert!(!table_has_id(&home, &vt, 2), "a wrong name applies nothing");

    let (text, is_error, _) = call(
        3,
        serde_json::json!({"action": "accept", "content": {"environment": "it-prod"}}),
    );
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["results"][0]["applied"], true, "{text}");
    assert!(table_has_id(&home, &vt, 2));

    // A decline is final: the next call is refused without asking.
    std::fs::write(
        dir.join("003-x.sql"),
        format!("INSERT INTO {vt} (id) VALUES (3);\n"),
    )
    .unwrap();
    let (text, is_error, _) = call(4, serde_json::json!({"action": "decline"}));
    assert!(is_error && text.contains("That answer is final"), "{text}");
    writeln!(stdin, "{}", tool_call(5, "apply_patches", args.clone())).unwrap();
    let frame = next();
    assert_eq!(frame["id"], 5, "a reply, not another question: {frame}");
    let (text, is_error) = reply(&[frame], 5);
    assert!(
        is_error && text.contains("declined patches for it-prod"),
        "{text}"
    );
    assert!(!table_has_id(&home, &vt, 3));
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

/// `apply_patches` at a ref: the operator is shown the ref and its
/// commit, a dry run remembers that commit, and an apply at the same ref
/// after the branch moved is refused before anything is asked; at the
/// dry run's SHA it applies what was dry-run, and not the later patch.
#[test]
fn mcp_apply_patches_at_a_ref_refuses_a_branch_that_moved_since_the_dry_run() {
    use std::io::{BufRead, Write};
    let home = scratch_home("mcp-apply-ref", WRITABLE_PROFILE);
    let pid = std::process::id();
    let vt = format!("pgman_it_mr_{pid}");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let repo = home.join("checkout");
    let dir = repo.join("db/patches");
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.test")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    if git(&["init", "-q", "-b", "main"]).is_none() {
        eprintln!("skipped: no git");
        return;
    }
    let row = |id: i64| format!("INSERT INTO {vt} (id) VALUES ({id});\n");
    std::fs::write(dir.join("002-x.sql"), row(2)).unwrap();
    git(&["add", "."]).unwrap();
    git(&["commit", "-q", "-m", "two"]).unwrap();
    let first = git(&["rev-parse", "HEAD"]).unwrap();
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        format!(
            "[[environments]]\nname = \"it-stage\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
             version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
            dir.display()
        ),
    )
    .unwrap();
    let mut child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .current_dir(&home)
        .args(["mcp", "serve"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next =
        || -> serde_json::Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{{"elicitation":{{}}}}}}}}"#).unwrap();
    next();
    let args = |mode: &str, r: &str| serde_json::json!({"environment": "it-stage", "server": "local", "database": "pgman_test", "mode": mode, "ref": r});
    let accept = serde_json::json!({"action": "accept", "content": {"apply": true}});

    // The dry run at main: asked, with the ref and its commit.
    writeln!(
        stdin,
        "{}",
        tool_call(2, "apply_patches", args("dry_run", "main"))
    )
    .unwrap();
    let ask = next();
    assert_eq!(ask["method"], "elicitation/create", "{ask}");
    let message = ask["params"]["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("from main ({})", &first[..9])),
        "{message}"
    );
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc": "2.0", "id": ask["id"], "result": accept})
    )
    .unwrap();
    let (text, is_error) = reply(&[next()], 2);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["source"]["commit"], first.as_str(), "{text}");
    assert!(!table_has_id(&home, &vt, 2), "a dry run keeps nothing");

    // main moves on: an apply at main is refused without a question.
    std::fs::write(dir.join("003-x.sql"), row(3)).unwrap();
    git(&["add", "."]).unwrap();
    git(&["commit", "-q", "-m", "three"]).unwrap();
    writeln!(
        stdin,
        "{}",
        tool_call(3, "apply_patches", args("apply", "main"))
    )
    .unwrap();
    let frame = next();
    assert_eq!(frame["id"], 3, "a reply, not a question: {frame}");
    let (text, is_error) = reply(&[frame], 3);
    assert!(
        is_error && text.contains("this session's dry run read it at"),
        "{text}"
    );
    assert!(text.contains(&format!("ref={first}")), "{text}");

    // At the dry run's commit: what was dry-run, and nothing after it.
    writeln!(
        stdin,
        "{}",
        tool_call(4, "apply_patches", args("apply", &first))
    )
    .unwrap();
    let ask = next();
    assert_eq!(ask["method"], "elicitation/create", "{ask}");
    let message = ask["params"]["message"].as_str().unwrap();
    assert!(
        message.contains("002-x.sql") && !message.contains("003-x.sql"),
        "{message}"
    );
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc": "2.0", "id": ask["id"], "result": accept})
    )
    .unwrap();
    let (text, is_error) = reply(&[next()], 4);
    assert!(!is_error, "{text}");
    assert!(table_has_id(&home, &vt, 2) && !table_has_id(&home, &vt, 3));

    // Another spelling of the moved branch isn't refused, but the
    // question opens with the commit the dry run read.
    writeln!(
        stdin,
        "{}",
        tool_call(5, "apply_patches", args("apply", "heads/main"))
    )
    .unwrap();
    let ask = next();
    assert_eq!(ask["method"], "elicitation/create", "{ask}");
    let message = ask["params"]["message"].as_str().unwrap();
    assert!(
        message.starts_with(&format!(
            "NOTE: this session's dry run read main at {}",
            &first[..9]
        )),
        "{message}"
    );
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc": "2.0", "id": ask["id"], "result": {"action": "decline"}})
    )
    .unwrap();
    let (_, is_error) = reply(&[next()], 5);
    assert!(is_error && !table_has_id(&home, &vt, 3));
    drop(stdin);
    assert!(child.wait().unwrap().success());
    let _ = batch_with_home(&home, &["--yes", "--sql", &format!("DROP TABLE {vt}")]);
}

/// Over MCP, a remote database's patches from a checkout's working tree
/// are refused without a `ref`, before anything connects or is asked.
#[test]
fn mcp_apply_patches_needs_a_ref_for_a_remote_database_in_a_checkout() {
    use std::io::{BufRead, Write};
    let home = scratch_home("mcp-apply-remote", WRITABLE_PROFILE);
    let dir = home.join("checkout/db/patches");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("002-x.sql"), "INSERT INTO v (id) VALUES (2);\n").unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(home.join("checkout"))
        .output()
        .is_ok_and(|o| o.status.success());
    if !init {
        eprintln!("skipped: no git");
        return;
    }
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        "[[connections]]\nname = \"demo-db\"\nurl = \"postgres://app@192.0.2.1:5432/ledger?connect_timeout=1\"\n",
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        format!(
            "[[environments]]\nname = \"demo\"\nsource = {{ kind = \"static\", connections = [\"demo-db\"] }}\n\
             version_table = {{ table = \"v\", column = \"id\", patches = \"{}\" }}\n",
            dir.display()
        ),
    )
    .unwrap();
    let mut child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .current_dir(&home)
        .args(["mcp", "serve"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next =
        || -> serde_json::Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{{"elicitation":{{}}}}}}}}"#).unwrap();
    next();
    let args = serde_json::json!({"environment": "demo", "server": "demo-db", "database": "ledger", "mode": "dry_run"});
    writeln!(stdin, "{}", tool_call(2, "apply_patches", args)).unwrap();
    let frame = next();
    assert_eq!(frame["id"], 2, "a reply, not a question: {frame}");
    let (text, is_error) = reply(&[frame], 2);
    assert!(
        is_error && text.contains("is a remote database") && text.contains("`ref`"),
        "{text}"
    );
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

/// A database safety.toml keeps read-only, and a statement a guard
/// blocks, are put to the operator over `apply_patches` instead of
/// refused: typing the environment's name lifts them for that one run,
/// and the next run asks again.
#[test]
fn mcp_apply_patches_lets_the_operator_lift_safety_for_one_run() {
    use std::io::{BufRead, Write};
    let home = scratch_home("mcp-apply-lift", WRITABLE_PROFILE);
    let (vt, tbl) = (it_name("mlv"), it_name("mlt"));
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!(
                "CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1); \
                 CREATE TABLE {tbl} (id int); INSERT INTO {tbl} VALUES (7)"
            ),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Read-only from here on: the built-in default.
    std::fs::remove_file(home.join(".config/pgman/safety.toml")).unwrap();
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("002-x.sql"),
        format!("INSERT INTO {vt} (id) VALUES (2);\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("003-purge.sql"),
        format!("INSERT INTO {vt} (id) VALUES (3);\nDELETE FROM {tbl};\n"),
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        format!(
            "[[environments]]\nname = \"it-dev\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
             version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
            dir.display()
        ),
    )
    .unwrap();
    let mut child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .current_dir(&home)
        .args(["mcp", "serve"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next =
        || -> serde_json::Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{{"elicitation":{{}}}}}}}}"#).unwrap();
    next();
    let args =
        serde_json::json!({"environment": "it-dev", "server": "local", "database": "pgman_test"});
    let mut call = |id: u64, answer: serde_json::Value| -> (String, bool, String) {
        writeln!(stdin, "{}", tool_call(id, "apply_patches", args.clone())).unwrap();
        let ask = next();
        assert_eq!(ask["method"], "elicitation/create", "{ask}");
        let message = ask["params"]["message"].as_str().unwrap().to_string();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc": "2.0", "id": ask["id"], "result": answer})
        )
        .unwrap();
        let (text, is_error) = reply(&[next()], id);
        (text, is_error, message)
    };
    // A tick isn't enough: the name is typed.
    let (text, is_error, message) = call(
        2,
        serde_json::json!({"action": "accept", "content": {"apply": true}}),
    );
    assert!(
        message.contains(&format!(
            "FOR THIS RUN ONLY: pgman's safety settings refuse what follows, and confirming \
             lifts that for these patches, this once: 'pgman_test' is read-only; 003-purge.sql: \
             DELETE without WHERE at line 2 (DELETE FROM {tbl})."
        )),
        "{message}"
    );
    assert!(
        message.contains(
            "it-dev runs what its safety settings refuse, for this run only: type its name"
        ),
        "{message}"
    );
    assert!(is_error && text.contains("doesn't match it-dev"), "{text}");
    assert!(
        text.contains("only if the operator asks to retry"),
        "{text}"
    );
    assert!(!table_has_id(&home, &vt, 2));

    let (text, is_error, _) = call(
        3,
        serde_json::json!({"action": "accept", "content": {"environment": "it-dev"}}),
    );
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["results"][1]["applied"], true, "{text}");
    assert_eq!(
        v["lifted_for_this_run"].as_array().unwrap().len(),
        2,
        "{text}"
    );
    assert!(table_has_id(&home, &vt, 3));
    assert!(!table_has_id(&home, &tbl, 7), "the lifted DELETE ran");

    // The next run is refused again, so asked again.
    std::fs::write(
        dir.join("004-x.sql"),
        format!("INSERT INTO {vt} (id) VALUES (4);\n"),
    )
    .unwrap();
    let (text, is_error, message) = call(4, serde_json::json!({"action": "decline"}));
    assert!(message.contains("'pgman_test' is read-only"), "{message}");
    assert!(is_error && text.contains("That answer is final"), "{text}");
    assert!(!table_has_id(&home, &vt, 4));
    drop(stdin);
    assert!(child.wait().unwrap().success());
    let _ = on("pgman_test", &format!("DROP TABLE {vt}"));
    let _ = on("pgman_test", &format!("DROP TABLE {tbl}"));
}

/// A project's `.pgman/pgman.toml` that keeps a database read-only stops
/// `apply_patches` there, without offering the operator a one-run lift, though the personal safety.toml lets it write:
/// a project's `[safety]` can only tighten, and patching takes it as
/// `query` does. Found by the 2026-10-22 release panel.
#[test]
fn mcp_apply_patches_takes_the_projects_safety_tightening() {
    use std::io::{BufRead, Write};
    let home = scratch_home("mcp-apply-project-safety", WRITABLE_PROFILE);
    let vt = it_name("mpv");
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("002-x.sql"),
        format!("INSERT INTO {vt} (id) VALUES (2);\n"),
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        format!(
            "[[environments]]\nname = \"it-dev\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
             version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
            dir.display()
        ),
    )
    .unwrap();
    // The server's working directory is the project.
    std::fs::create_dir_all(home.join(".pgman")).unwrap();
    std::fs::write(
        home.join(".pgman/pgman.toml"),
        "[safety.databases.pgman_test]\nread_only = true\n",
    )
    .unwrap();
    let mut child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .current_dir(&home)
        .args(["mcp", "serve"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next =
        || -> serde_json::Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{{"elicitation":{{}}}}}}}}"#).unwrap();
    next();
    let args =
        serde_json::json!({"environment": "it-dev", "server": "local", "database": "pgman_test"});
    writeln!(stdin, "{}", tool_call(2, "apply_patches", args)).unwrap();
    let frame = next();
    assert_eq!(frame["id"], 2, "a reply, not a question: {frame}");
    let (text, is_error) = reply(&[frame], 2);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["planned"], serde_json::json!([]), "{text}");
    assert_eq!(v["not_included"]["file"], "002-x.sql", "{text}");
    let why = v["not_included"]["reason"].as_str().unwrap();
    // Not put to the operator to lift for one run: a committed rule.
    assert_eq!(
        why,
        "this project's .pgman/pgman.toml [safety] keeps 'pgman_test' read-only, which only a \
         change there lifts"
    );
    assert!(!table_has_id(&home, &vt, 2));
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

/// `apply_patches` (and the overview's `P`, which shares `plan_for` /
/// `apply_for`) finds an `rds` environment's server through the RDS
/// listing — with its secret — and never asks for upgrade targets,
/// which the overview needs and patching doesn't. The `l` twin of this
/// is `mcp_environment_logs_reads_only_listed_servers`.
#[cfg(unix)]
#[test]
fn apply_patches_finds_an_rds_server_without_asking_for_upgrade_targets() {
    use std::io::{BufRead, Write};
    let home = scratch_home("mcp-apply-rds", WRITABLE_PROFILE);
    let vt = format!("pgman_it_rds_{}", std::process::id());
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1)"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("002-x.sql"),
        format!("INSERT INTO {vt} (id) VALUES (2);\n"),
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        format!(
            "[[environments]]\nname = \"it-rds\"\n\
             source = {{ kind = \"rds\", instances = [\"ledger-db\"], region = \"us-west-1\", account = \"210987654321\" }}\n\
             sslmode = \"disable\"\n\
             version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n\
             [environments.secrets]\n\"ledger-db\" = \"demo/database/ledger/credentials\"\n",
            dir.display()
        ),
    )
    .unwrap();
    // The instance's endpoint is the compose postgres.
    let rds = home.join("rds.json");
    std::fs::write(
        &rds,
        r#"{"DBInstances": [{"DBInstanceIdentifier": "ledger-db", "Engine": "postgres", "EngineVersion": "16.10",
          "DBInstanceStatus": "available", "DBInstanceClass": "db.t4g.medium",
          "Endpoint": {"Address": "127.0.0.1", "Port": 55432}, "DBName": "pgman_test"}]}"#,
    )
    .unwrap();
    let (path, log) = fake_aws(&home);
    let mut child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("PATH", path)
        .env("FAKE_AWS_ACCOUNT", "210987654321")
        .env("FAKE_RDS_JSON", &rds)
        .current_dir(&home)
        .args(["mcp", "serve"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next =
        || -> serde_json::Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{{"elicitation":{{}}}}}}}}"#).unwrap();
    next();
    let args = serde_json::json!({"environment": "it-rds", "server": "ledger-db",
        "database": "pgman_test", "mode": "dry_run"});
    writeln!(stdin, "{}", tool_call(2, "apply_patches", args)).unwrap();
    let ask = next();
    assert_eq!(ask["method"], "elicitation/create", "{ask}");
    let message = ask["params"]["message"].as_str().unwrap();
    assert!(message.contains("002-x.sql"), "{message}");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc": "2.0", "id": ask["id"],
            "result": {"action": "accept", "content": {"apply": true}}})
    )
    .unwrap();
    let (text, is_error) = reply(&[next()], 2);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["mode"], "dry_run", "{text}");
    assert!(!table_has_id(&home, &vt, 2), "a dry run keeps nothing");
    drop(stdin);
    assert!(child.wait().unwrap().success());

    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains("rds describe-db-instances") && calls.contains("get-secret-value"),
        "the server and its secret come from AWS: {calls}"
    );
    assert!(
        !calls.contains("describe-db-engine-versions"),
        "finding the server needs no upgrade targets: {calls}"
    );
}

fn table_has_id(home: &std::path::Path, table: &str, id: i64) -> bool {
    let out = batch_with_home(
        home,
        &[
            "--sql",
            &format!("SELECT count(*) AS n FROM {table} WHERE id = {id}"),
        ],
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.trim() == "1")
}

/// A statement the scanner reads as one can be several to a server whose
/// lexer a patch has changed (`standard_conforming_strings = off`): each
/// planned statement goes to the server alone, so the hidden `COMMIT` and
/// `DROP` never run. Found by the 2026-10-20 safety review.
#[test]
fn a_patch_cannot_smuggle_statements_past_the_scanner() {
    let home = scratch_home("apply-smuggle", WRITABLE_PROFILE);
    let pid = std::process::id();
    let vt = format!("pgman_it_sv_{pid}");
    let victim = format!("pgman_it_victim_{pid}");
    let out = batch_with_home(
        &home,
        &["--yes", "--sql", &format!("CREATE TABLE {vt} (id int); INSERT INTO {vt} VALUES (1); CREATE TABLE {victim} (id int)")],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cfg = pgman::query::patches::PatchesConfig {
        dir: String::new(),
        table: vt.clone(),
        column: "id".into(),
    };
    let text = format!(
        "INSERT INTO {vt} (id) VALUES (2);\nSET standard_conforming_strings = off;\nSELECT '\\''; COMMIT; DROP TABLE {victim} --';\n"
    );
    let patch = pgman::query::patches::patch_file("002-x.sql", &text, &cfg);
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    // The check refuses it outright now…
    let refused =
        pgman::query::apply::check_patch(&writable, "pgman_test", &text, false).unwrap_err();
    assert!(refused.why.contains("SET"), "{refused}");
    // …and were a statement like it to get through, the server runs it alone.
    let statements: Vec<String> = vec![
        format!("INSERT INTO {vt} (id) VALUES (2)"),
        "SELECT set_config('standard_conforming_strings', 'off', true)".into(),
        format!("SELECT '\\''; COMMIT; DROP TABLE {victim} --'"),
    ];
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (notice_tx, _n) = tokio::sync::mpsc::unbounded_channel();
        let (notification_tx, _m) = tokio::sync::mpsc::unbounded_channel();
        let client = pgman::conn::connect_only(
            pgman::conn::Dsn::parse(DSN).unwrap(),
            false,
            30_000,
            notice_tx,
            notification_tx,
        )
        .await
        .unwrap()
        .0;
        let err = pgman::query::apply::apply(&client, &cfg, &patch, &statements, &|| false)
            .await
            .unwrap_err();
        assert!(err.contains("statement 3 of 3 failed"), "{err}");
    });
    assert!(table_exists(&home, &victim), "the hidden DROP never ran");
    assert!(!table_has_id(&home, &vt, 2), "and the patch rolled back");
}

/// A standby of a primary that has gone quiet has no lag: it has
/// replayed everything it received. It used to read "time since the last
/// write", growing (and turning yellow) on every idle replica.
#[test]
fn a_caught_up_standby_of_an_idle_primary_has_no_lag() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let primary = probe_client(DSN).await;
        let standby = probe_client(STANDBY_DSN).await;
        // A write the standby replays, then nothing for a while.
        let home = scratch_home("lag-idle", WRITABLE_PROFILE);
        let t = format!("pgman_it_lag_{}", std::process::id());
        let out = batch_with_home(
            &home,
            &["--yes", "--sql", &format!("CREATE TABLE {t} (id int)")],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let lsn: String = primary
            .query_one("SELECT pg_current_wal_lsn()::text", &[])
            .await
            .unwrap()
            .get(0);
        for _ in 0..100 {
            let caught: bool = standby
                .query_one(
                    &format!("SELECT pg_last_wal_replay_lsn() >= '{lsn}'::pg_lsn"),
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if caught {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
        // Other tests write to the primary meanwhile, so a probe can land
        // mid-burst; a caught-up standby reads no lag at a quiet moment.
        let mut lags = Vec::new();
        for _ in 0..10 {
            let p = pgman::query::probe::run(&standby, pgman::query::probe::SchemaSource::None)
                .await
                .unwrap();
            assert_eq!(p.in_recovery, Some(true));
            let lag = p.lag_secs.expect("a standby reports lag");
            lags.push(lag);
            if lag < 1.0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        assert!(
            lags.iter().any(|l| *l < 1.0),
            "caught up, so no lag at a quiet moment — got {lags:?}"
        );
        let p = pgman::query::probe::run(&primary, pgman::query::probe::SchemaSource::None)
            .await
            .unwrap();
        assert_eq!(
            (p.in_recovery, p.lag_secs),
            (Some(false), None),
            "a primary has none"
        );
    });
}

/// A unicode-escaped function name doesn't get past `query`'s guards:
/// `U&"pg_\0072ead_file"` is `pg_read_file` to Postgres.
#[test]
fn mcp_query_refuses_unicode_escaped_function_names() {
    let home = scratch_home("mcp-uescape", "");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    let frames = mcp_session_env(
        &home,
        &home,
        &[],
        &[],
        &[
            tool_call(
                1,
                "query",
                serde_json::json!({"connection": "local", "sql": r#"SELECT U&"pg_\0072ead_file"('PG_VERSION')"#}),
            ),
            tool_call(
                2,
                "query",
                serde_json::json!({"connection": "local", "sql": r#"SELECT U&"set_\0063onfig"('default_transaction_read_only', 'off', false)"#}),
            ),
            tool_call(
                3,
                "query",
                serde_json::json!({"connection": "local", "sql": "SELECT 1 AS one"}),
            ),
        ],
    );
    for id in [1, 2] {
        let (text, is_error) = reply(&frames, id);
        assert!(is_error, "call {id} ran: {text}");
        assert!(!text.contains("16"), "no file contents: {text}");
    }
    let (text, is_error) = reply(&frames, 3);
    assert!(!is_error && text.contains("\"one\""), "{text}");
}

/// A batch export past the row cap says so and fails, instead of
/// handing back 1000 rows as if they were all of them; json returns all.
#[test]
fn batch_says_when_a_csv_export_is_truncated() {
    let home = scratch_home("batch-cap", "");
    let out = batch_with_home(&home, &["--sql", "SELECT generate_series(1, 1500) AS n"]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("output stopped at 1000 rows"));
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().count(), 1001);
    let out = batch_with_home(
        &home,
        &[
            "--format",
            "json",
            "--sql",
            "SELECT generate_series(1, 1500) AS n",
        ],
    );
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 1500);
    let out = batch_with_home(&home, &["--sql", "SELECT generate_series(1, 10) AS n"]);
    assert!(out.status.success() && out.stderr.is_empty());
}

/// One huge value doesn't come back whole over MCP: `max_rows` counts
/// rows, and a single cell could be hundreds of megabytes.
#[test]
fn mcp_query_cuts_a_huge_cell() {
    let home = scratch_home("mcp-bigcell", "");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!("[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n"),
    )
    .unwrap();
    let frames = mcp_session_env(
        &home,
        &home,
        &[],
        &[],
        &[tool_call(
            1,
            "query",
            serde_json::json!({"connection": "local", "sql": "SELECT repeat('x', 20000000) AS big"}),
        )],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error);
    assert!(text.len() < 64 * 1024, "{} bytes came back", text.len());
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["cells_cut"], 1);
}

/// A host that never answers fails within the connect timeout instead of
/// waiting out the OS's TCP timeout. (10.255.255.1 is unroutable: on
/// most networks packets to it vanish, which is the case that hung.)
#[test]
fn a_host_that_never_answers_fails_within_the_connect_timeout() {
    let home = scratch_home("connect-timeout", "");
    let started = std::time::Instant::now();
    let out = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .args([
            "--batch",
            "--dsn",
            "postgres://u:p@10.255.255.1:5432/db?sslmode=disable",
            "--sql",
            "SELECT 1",
        ])
        .output()
        .unwrap();
    let took = started.elapsed();
    assert!(!out.status.success());
    assert!(took < std::time::Duration::from_secs(20), "took {took:?}");
    eprintln!("{}", String::from_utf8_lossy(&out.stderr));
}

/// A probe user that can't see other sessions' transactions (no
/// pg_read_all_stats) reports long transactions as unknown, not zero.
#[test]
fn a_probe_without_read_all_stats_doesnt_report_zero_long_transactions() {
    let home = scratch_home("probe-unpriv", WRITABLE_PROFILE);
    let role = format!("pgman_it_ro_{}", std::process::id());
    let out = batch_with_home(
        &home,
        &[
            "--yes",
            "--sql",
            &format!("CREATE ROLE {role} LOGIN PASSWORD 'x' NOSUPERUSER"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let me = probe_client(DSN).await;
        let p = pgman::query::probe::run(&me, pgman::query::probe::SchemaSource::None)
            .await
            .unwrap();
        assert!(p.long_tx.is_some(), "a superuser sees every session");
        let them = probe_client(&format!(
            "postgres://{role}:x@127.0.0.1:55432/pgman_test?sslmode=disable"
        ))
        .await;
        let p = pgman::query::probe::run(&them, pgman::query::probe::SchemaSource::None)
            .await
            .unwrap();
        assert_eq!(p.long_tx, None, "unknown, not 0");
        assert!(p.sessions.is_some());
    });
}

/// A connection the inventory calls direct but that is really a hot
/// standby is refused before any patch runs: the server is asked.
#[test]
fn patches_are_refused_on_a_standby_the_inventory_calls_direct() {
    let home = scratch_home("patch-standby", WRITABLE_PROFILE);
    let dir = home.join("patches");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("002-x.sql"),
        "INSERT INTO pgman_it_sb_v (id) VALUES (2);\n",
    )
    .unwrap();
    let env = pgman::inventory::parse_config(&format!(
        "[[environments]]\nname = \"sb\"\nsource = {{ kind = \"static\", connections = [\"s\"] }}\n\
         version_table = {{ table = \"pgman_it_sb_v\", column = \"id\", patches = \"{}\" }}\n",
        dir.display()
    ))
    .unwrap()
    .remove(0);
    let target = pgman::inventory::Target {
        database: "pgman_test".into(),
        server: "standby".into(),
        role: pgman::mcp::connections::Role::Direct,
        replica_of: None,
        host: None,
        port: None,
        engine: None,
        status: None,
        class: None,
        multi_az: None,
        connect: Ok(pgman::inventory::ConnectSpec {
            dsn: pgman::conn::Dsn::parse(STANDBY_DSN).unwrap(),
            secret: None,
            password_env: None,
        }),
    };
    let mut writable = pgman::safety::SafetyConfig::default();
    writable.default.read_only = false;
    let no_secrets: pgman::inventory::patching::FetchSecret =
        std::sync::Arc::new(|_| Err("no secrets in this test".into()));
    let plan = pgman::inventory::patching::PatchPlan {
        environment: "sb".into(),
        server: "standby".into(),
        database: "pgman_test".into(),
        protected: false,
        applied_max: None,
        patches: Vec::new(),
        stopped_at: None,
        dir: dir.display().to_string(),
        recorded: Vec::new(),
        below_recorded: Vec::new(),
        outside_transaction: false,
        outside_would_help: false,
        blocked: Vec::new(),
        lift: false,
        read_only_lifted: false,
        liftable: false,
        source: Default::default(),
        source_warnings: Vec::new(),
        checkout: None,
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let r = rt.block_on(pgman::inventory::patching::apply(
        &env,
        &target,
        &writable,
        &no_secrets,
        &plan,
        pgman::inventory::patching::RunMode::Apply,
        &Default::default(),
    ));
    let err = r.error.expect("refused");
    assert!(err.contains("is a standby"), "{err}");
}

/// `\df`'s catalog query runs on a real server: no pattern lists a
/// function the session made, a pattern narrows to it, and a pattern
/// with a quote in it is a search, not a second statement.
#[test]
fn backslash_df_query_lists_and_filters_functions() {
    let home = scratch_home("df", WRITABLE_PROFILE);
    let f = format!("pgman_it_fn_{}", std::process::id());
    let setup =
        format!("CREATE OR REPLACE FUNCTION {f}(a int) RETURNS int LANGUAGE sql AS 'SELECT a + 1'");
    let out = batch_with_home(&home, &["--yes", "--sql", &setup]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = |pattern: Option<&str>| {
        let sql = pgman::query::backslash::list_functions_sql(pattern);
        let out = batch_with_home(&home, &["--sql", &sql]);
        assert!(
            out.status.success(),
            "{sql}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let all = run(None);
    assert!(all.contains(&f), "{all}");
    assert!(all.contains("a integer"), "{all}");
    assert!(!all.contains("pg_catalog"), "{all}");
    let narrowed = run(Some(&format!("public.{}*", &f[..f.len() - 2])));
    assert!(narrowed.contains(&f), "{narrowed}");
    let upper = run(Some(&f.to_uppercase()));
    assert!(upper.contains(&f), "unquoted patterns fold: {upper}");
    let none = run(Some("no_such_fn'; SELECT 1; --"));
    assert!(!none.contains(&f), "{none}");
    let system = run(Some("pg_catalog.now"));
    assert!(system.contains("pg_catalog"), "{system}");
}

/// The schema fetch learns which table each index is on, its
/// definition, and which is unique or the primary key.
#[test]
fn schema_fetch_reads_each_tables_indexes() {
    let home = scratch_home("indexes", WRITABLE_PROFILE);
    let t = format!("pgman_it_ix_{}", std::process::id());
    let sql = format!(
        "CREATE TABLE {t} (id int PRIMARY KEY, email text, tag text); \
         CREATE UNIQUE INDEX {t}_email ON {t} (email); \
         CREATE INDEX {t}_tag ON {t} (tag) WHERE tag IS NOT NULL"
    );
    let out = batch_with_home(&home, &["--yes", "--sql", &sql]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    let cache = rt.block_on(async {
        let client = pgman::conn::connect_via(pgman::conn::Dsn::parse(DSN).unwrap(), None, 5_000)
            .await
            .unwrap();
        pgman::query::schema::fetch(&client).await
    });
    let ixs = cache
        .indexes_by_table
        .get(&("public".to_string(), t.clone()))
        .expect("indexes for the table");
    let names: Vec<&str> = ixs.iter().map(|i| i.name.as_str()).collect();
    let (email, pkey, tag) = (
        format!("{t}_email"),
        format!("{t}_pkey"),
        format!("{t}_tag"),
    );
    assert_eq!(names, vec![email.as_str(), pkey.as_str(), tag.as_str()]);
    assert!(ixs[0].unique && !ixs[0].primary);
    assert!(ixs[1].unique && ixs[1].primary);
    assert!(!ixs[2].unique);
    assert!(
        ixs[2].definition.contains("WHERE (tag IS NOT NULL)"),
        "{}",
        ixs[2].definition
    );
}

/// The schema fetch marks views and materialized views, and the schema
/// wizard's missing-primary-key check (LINT001) leaves them out: they
/// can't carry one.
#[test]
fn schema_fetch_marks_views_so_lint001_skips_them() {
    let home = scratch_home("views", WRITABLE_PROFILE);
    let (t, v, m) = (it_name("vt"), it_name("vv"), it_name("vm"));
    let sql = format!(
        "CREATE TABLE {t} (a int); \
         CREATE VIEW {v} AS SELECT a FROM {t}; \
         CREATE MATERIALIZED VIEW {m} AS SELECT a FROM {t}"
    );
    let out = batch_with_home(&home, &["--yes", "--sql", &sql]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    let cache = rt.block_on(async {
        let client = pgman::conn::connect_via(pgman::conn::Dsn::parse(DSN).unwrap(), None, 5_000)
            .await
            .unwrap();
        pgman::query::schema::fetch(&client).await
    });
    let key = |n: &str| ("public".to_string(), n.to_string());
    assert!(cache.views.contains(&key(&v)), "view marked");
    assert!(cache.views.contains(&key(&m)), "matview marked");
    assert!(!cache.views.contains(&key(&t)), "table not marked");
    let flagged: Vec<String> = pgman::query::lint::tables_without_pk_or_unique(&cache)
        .into_iter()
        .map(|f| f.object)
        .collect();
    assert!(flagged.contains(&format!("public.{t}")), "{flagged:?}");
    assert!(!flagged.contains(&format!("public.{v}")), "{flagged:?}");
    assert!(!flagged.contains(&format!("public.{m}")), "{flagged:?}");
}

/// The schema browser's DDL copy round-trips: drop the table, run the
/// statement pgman wrote (through pgman's own batch path), and the
/// catalog gives back the same DDL. Covers serial, identity, generated
/// and defaulted columns, primary / unique / check / foreign keys, a
/// plain index, a partitioned table and a partition, and a view.
#[test]
fn ddl_copy_recreates_the_table_it_was_read_from() {
    let home = scratch_home("ddl", WRITABLE_PROFILE);
    let p = format!("pgman_it_ddlp_{}", std::process::id());
    let t = format!("pgman_it_ddl_{}", std::process::id());
    let setup = format!(
        "CREATE TABLE {p} (id int PRIMARY KEY); \
         CREATE TABLE {t} ( \
           id bigserial PRIMARY KEY, \
           code int GENERATED BY DEFAULT AS IDENTITY, \
           parent_id int REFERENCES {p}(id) ON DELETE CASCADE, \
           \"Mixed Case\" text DEFAULT 'x' NOT NULL, \
           qty int CHECK (qty > 0), \
           price numeric(10,2), \
           total numeric GENERATED ALWAYS AS (qty * price) STORED, \
           UNIQUE (code)); \
         CREATE INDEX {t}_qty ON {t} (qty) WHERE qty IS NOT NULL; \
         CREATE TABLE {t}_ev (at date NOT NULL, n int CHECK (n >= 0)) PARTITION BY RANGE (at); \
         CREATE INDEX {t}_ev_n ON {t}_ev (n); \
         CREATE TABLE {t}_ev_24 PARTITION OF {t}_ev FOR VALUES FROM ('2024-01-01') TO ('2025-01-01'); \
         CREATE VIEW {t}_v AS SELECT id, qty FROM {t} WHERE qty > 1"
    );
    let out = batch_with_home(&home, &["--yes", "--sql", &setup]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    let ddl_of = |name: &str| {
        rt.block_on(async {
            let client = probe_client(DSN).await;
            let ddl = pgman::query::ddl::fetch(&client, "public", name)
                .await
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            pgman::query::ddl::create_statement(&ddl)
        })
    };
    // The drop goes straight to the server: the default profile blocks
    // DROP, and the statement under test is the CREATE.
    let drop = |sql: &str| {
        rt.block_on(async { raw("pgman_test").await.batch_execute(sql).await.unwrap() })
    };
    let recreate = |name: &str, drop_sql: &str| {
        let before = ddl_of(name);
        drop(drop_sql);
        let out = batch_with_home(&home, &["--yes", "--sql", &before]);
        assert!(
            out.status.success(),
            "{before}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(ddl_of(name), before, "{name} round-trips");
        before
    };
    // The view depends on the table; it goes first and comes back last.
    let view = ddl_of(&format!("{t}_v"));
    let table = recreate(&t, &format!("DROP VIEW {t}_v; DROP TABLE {t}"));
    assert!(table.contains("id bigserial NOT NULL"), "{table}");
    assert!(
        table.contains("code integer GENERATED BY DEFAULT AS IDENTITY NOT NULL"),
        "{table}"
    );
    assert!(
        table.contains("\"Mixed Case\" text DEFAULT 'x'::text NOT NULL"),
        "{table}"
    );
    assert!(
        table.contains("total numeric GENERATED ALWAYS AS (((qty)::numeric * price)) STORED"),
        "{table}"
    );
    assert!(table.contains("ON DELETE CASCADE"), "{table}");
    assert!(
        table.contains(&format!("CREATE INDEX {t}_qty ON public.{t}")),
        "{table}"
    );
    assert!(
        !table.contains(&format!("CREATE UNIQUE INDEX {t}_pkey")),
        "a constraint's index is the constraint's: {table}"
    );
    let out = batch_with_home(&home, &["--yes", "--sql", &view]);
    assert!(
        out.status.success(),
        "{view}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(ddl_of(&format!("{t}_v")), view);
    assert!(
        view.starts_with(&format!("CREATE VIEW public.{t}_v AS\n")),
        "{view}"
    );

    let parent = ddl_of(&format!("{t}_ev"));
    assert!(parent.contains(") PARTITION BY RANGE (at);"), "{parent}");
    recreate(&format!("{t}_ev_24"), &format!("DROP TABLE {t}_ev_24"));
    let child = ddl_of(&format!("{t}_ev_24"));
    assert!(
        child.contains(&format!(
            "PARTITION OF public.{t}_ev\n    FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');"
        )),
        "{child}"
    );
    // The parent's CHECK and index are the parent's to declare.
    assert!(
        !child.contains("CHECK") && !child.contains("CREATE INDEX"),
        "{child}"
    );
    assert!(
        parent.contains("CHECK (n >= 0)") && parent.contains(&format!("CREATE INDEX {t}_ev_n")),
        "{parent}"
    );
    rt.block_on(async {
        let client = probe_client(DSN).await;
        let err = pgman::query::ddl::fetch(&client, "public", &format!("{t}_id_seq"))
            .await
            .unwrap_err();
        assert!(err.contains("is a sequence"), "{err}");
        let err = pgman::query::ddl::fetch(&client, "public", "pgman_it_no_such")
            .await
            .unwrap_err();
        assert!(err.contains("isn't in the catalog"), "{err}");
    });
}

/// LINT107 finds a sequence-filled column nothing keeps unique — with
/// no primary key, beside another primary key, as an identity, under
/// a partial unique index — and leaves the covered shapes alone.
#[test]
fn lint107_finds_sequence_columns_nothing_keeps_unique() {
    let home = scratch_home("lint107", WRITABLE_PROFILE);
    let s = format!("pgman_it_l7_{}", std::process::id());
    let setup = format!(
        "CREATE TABLE {s}_nopk (id serial, x int); \
         CREATE TABLE {s}_other (k int PRIMARY KEY, seq_no bigserial); \
         CREATE TABLE {s}_ident (id int GENERATED ALWAYS AS IDENTITY, x int); \
         CREATE TABLE {s}_partial (id serial); \
         CREATE UNIQUE INDEX {s}_partial_u ON {s}_partial (id) WHERE id > 0; \
         CREATE TABLE {s}_pk (id serial PRIMARY KEY); \
         CREATE TABLE {s}_uniq (id serial UNIQUE); \
         CREATE TABLE {s}_comp (tenant int, id serial, PRIMARY KEY (tenant, id)); \
         CREATE TABLE {s}_incl (id serial, x int); \
         CREATE UNIQUE INDEX {s}_incl_u ON {s}_incl (id) INCLUDE (x)"
    );
    let out = batch_with_home(&home, &["--yes", "--sql", &setup]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    let findings = rt.block_on(async {
        let client = probe_client(DSN).await;
        pgman::query::lint::fetch_live(&client).await.unwrap()
    });
    let mut ours: Vec<(String, String)> = findings
        .iter()
        .filter(|f| f.code == "LINT107" && f.object.contains(&s))
        .map(|f| {
            (
                f.object.trim_start_matches("public.").to_string(),
                f.suggestion.clone().unwrap_or_default(),
            )
        })
        .collect();
    ours.sort();
    assert_eq!(
        ours,
        vec![
            (
                format!("{s}_ident.id"),
                format!("ALTER TABLE public.{s}_ident ADD PRIMARY KEY (id);")
            ),
            (
                format!("{s}_nopk.id"),
                format!("ALTER TABLE public.{s}_nopk ADD PRIMARY KEY (id);")
            ),
            (
                format!("{s}_other.seq_no"),
                format!("ALTER TABLE public.{s}_other ADD UNIQUE (seq_no);")
            ),
            (
                format!("{s}_partial.id"),
                format!("ALTER TABLE public.{s}_partial ADD PRIMARY KEY (id);")
            ),
        ]
    );
}

/// The NULL / empty-string / space triple the "NULL and the empty string
/// look the same" item is about.
const NULL_SQL: &str = "SELECT '' AS e, NULL AS n, ' ' AS s";

/// From the wire to every way out of the TUI's grid: three cells that
/// stay three different values — the yank, CSV, TSV and JSON included.
#[tokio::test]
async fn null_empty_string_and_space_stay_three_cells_through_the_grid() {
    let (client, _tunnel) = lib_client().await;
    let grid = pgman::conn::run_statement(&client, NULL_SQL)
        .await
        .expect("query runs");
    assert_eq!(grid.columns, ["e", "n", "s"]);
    assert_eq!(
        grid.rows,
        vec![vec![Some(String::new()), None, Some(" ".to_string())]]
    );
    let row = &grid.rows[0];
    assert_eq!(
        pgman::app::row_insert_sql("public", "t", &grid.columns, row),
        "INSERT INTO public.t (e, n, s) VALUES ('', NULL, ' ');"
    );
    assert_eq!(pgman::batch::format_csv(&grid), "e,n,s\n\"\",, \n");
    assert_eq!(pgman::batch::format_tsv(&grid), "e\tn\ts\n\t\\N\t \n");
    let json: serde_json::Value =
        serde_json::from_str(&pgman::batch::format_json(&grid)).expect("JSON");
    assert_eq!(json, serde_json::json!([{"e": "", "n": null, "s": " "}]));
}

/// `pgman query --json` (the typed path) and `--format csv`, end to end.
#[test]
fn batch_json_and_csv_keep_null_apart_from_the_empty_string() {
    let out = pgman()
        .args(["query", NULL_SQL, "--json", "--dsn", DSN])
        .output()
        .expect("spawn pgman");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    assert_eq!(rows, serde_json::json!([{"e": "", "n": null, "s": " "}]));

    let out = pgman()
        .args([
            "--batch", "--sql", NULL_SQL, "--format", "csv", "--dsn", DSN,
        ])
        .output()
        .expect("spawn pgman");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "e,n,s\n\"\",, \n");
}

/// MCP `query`: JSON null for the NULL, "" for the empty string.
#[test]
fn mcp_query_keeps_null_apart_from_the_empty_string() {
    let home = mcp_home("mcp-null");
    let frames = mcp_session(
        &home,
        &home,
        &[],
        &[tool_call(
            1,
            "query",
            serde_json::json!({"connection": "test", "sql": NULL_SQL}),
        )],
    );
    let (text, is_error) = reply(&frames, 1);
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v["rows"],
        serde_json::json!([{"e": "", "n": null, "s": " "}])
    );
}

/// The `I` yank's INSERT, run against the table it was copied from,
/// puts back the row it copied: a NULL, an empty string, a space, a
/// zero-padded code in a text column, a number and a boolean — none of
/// them turned into another value on the way.
#[tokio::test]
async fn the_insert_yank_puts_back_the_row_it_copied() {
    let (notice_tx, _notices) = tokio::sync::mpsc::unbounded_channel();
    let (notification_tx, _notifications) = tokio::sync::mpsc::unbounded_channel();
    let dsn = pgman::conn::Dsn::parse(DSN).expect("test DSN parses");
    let (client, _tunnel) =
        pgman::conn::connect_only(dsn, false, 30_000, notice_tx, notification_tx)
            .await
            .expect("connect writable");
    let table = it_name("yank");
    client
        .batch_execute(&format!(
            "CREATE TABLE {table} (id int, e text, n text, s text, code text, \
             amount numeric, ok boolean); \
             INSERT INTO {table} VALUES (1, '', NULL, ' ', '007', 1.50, true)"
        ))
        .await
        .expect("create the table");
    let select = format!("SELECT * FROM {table}");
    let before = pgman::conn::run_statement(&client, &select)
        .await
        .expect("select");
    let insert = pgman::app::row_insert_sql("public", &table, &before.columns, &before.rows[0]);
    client
        .batch_execute(&format!("DELETE FROM {table}; {insert}"))
        .await
        .unwrap_or_else(|e| panic!("{insert}: {e}"));
    let after = pgman::conn::run_statement(&client, &select)
        .await
        .expect("select again");
    let _ = client.batch_execute(&format!("DROP TABLE {table}")).await;
    assert_eq!(after.rows, before.rows, "{insert}");
    assert_eq!(after.rows[0][1], Some(String::new()));
    assert_eq!(after.rows[0][2], None);
    assert_eq!(after.rows[0][4].as_deref(), Some("007"));
}

/// A writable library connection to the compose database.
async fn writable_client() -> (
    std::sync::Arc<tokio_postgres::Client>,
    Option<pgman::tunnel::SshTunnel>,
) {
    let (notice_tx, _notices) = tokio::sync::mpsc::unbounded_channel();
    let (notification_tx, _notifications) = tokio::sync::mpsc::unbounded_channel();
    let dsn = pgman::conn::Dsn::parse(DSN).expect("test DSN parses");
    pgman::conn::connect_only(dsn, false, 30_000, notice_tx, notification_tx)
        .await
        .expect("connect writable")
}

/// A mixed-case table and its lowercase twin. `SELECT * FROM "Mixed"`,
/// then `I`: the yanked INSERT puts the row back in the quoted table,
/// never the twin (bare, `INSERT INTO public.Mixed` folded to the twin).
/// `:fixture` refuses the capture — DBUnit names are case-insensitive,
/// so no fixture can name the quoted table — and a hand-written fixture
/// naming `RevMixed` applies to the lowercase twin, as DBUnit reads it.
#[tokio::test]
async fn the_insert_yank_lands_in_the_quoted_table_and_fixtures_read_names_as_dbunit() {
    let (client, _tunnel) = writable_client().await;
    let pid = std::process::id();
    let mixed = format!("pgman_it_RevMixed_{pid}");
    let twin = mixed.to_ascii_lowercase();
    client
        .batch_execute(&format!(
            "CREATE TABLE \"{mixed}\" (id int PRIMARY KEY, v text); \
             CREATE TABLE {twin} (id int PRIMARY KEY, v text); \
             INSERT INTO \"{mixed}\" VALUES (1, 'mixed')"
        ))
        .await
        .expect("create the tables");
    let select = format!("SELECT * FROM \"{mixed}\"");
    let grid = pgman::conn::run_statement(&client, &select)
        .await
        .expect("select");
    let (schema, table) =
        pgman::app::infer_single_source_table(&select).expect("a single source table");
    assert_eq!(table, mixed);
    let count = |t: String| {
        let client = client.clone();
        async move {
            pgman::conn::run_statement(&client, &format!("SELECT count(*) FROM {t}"))
                .await
                .expect("count")
                .rows[0][0]
                .clone()
                .unwrap()
        }
    };

    let insert = pgman::app::row_insert_sql(&schema, &table, &grid.columns, &grid.rows[0]);
    let yank = client
        .batch_execute(&format!("DELETE FROM \"{mixed}\"; {insert}"))
        .await;
    let (yank_mixed, yank_twin) = (
        count(format!("\"{mixed}\"")).await,
        count(twin.clone()).await,
    );

    let refused = pgman::dbunit::fixture_from_rows(&table, &grid.columns, &grid.rows);

    let hand_written =
        pgman::dbunit::parse_flat_xml(&format!(r#"<dataset><{mixed} Id="7" V="twin"/></dataset>"#))
            .unwrap();
    let script =
        pgman::dbunit::generate_apply_script(&hand_written, pgman::dbunit::CleanMode::DeleteFrom);
    let apply = client.batch_execute(&script).await;
    let (fx_mixed, fx_twin) = (
        count(format!("\"{mixed}\"")).await,
        count(twin.clone()).await,
    );

    let _ = client
        .batch_execute(&format!("DROP TABLE \"{mixed}\"; DROP TABLE {twin}"))
        .await;
    yank.unwrap_or_else(|e| panic!("{insert}: {e}"));
    assert_eq!(
        (yank_mixed.as_str(), yank_twin.as_str()),
        ("1", "0"),
        "{insert}"
    );
    let err = refused.expect_err("a mixed-case table can't be a fixture element");
    assert!(err.contains("case-insensitively"), "{err}");
    apply.unwrap_or_else(|e| panic!("{script}: {e}"));
    assert_eq!(
        (fx_mixed.as_str(), fx_twin.as_str()),
        ("1", "1"),
        "{script}"
    );
}

/// A fixture captured from a table with a reserved column name
/// applies back to it: the apply script quotes `"user"` (bare, a syntax
/// error). A table with a mixed-case column refuses the capture: DBUnit
/// would read `createdAt` back as `createdat`.
#[tokio::test]
async fn a_fixture_with_a_reserved_column_applies_back_and_a_mixed_case_one_is_refused() {
    let (client, _tunnel) = writable_client().await;
    let table = it_name("fxcols");
    let mixed = it_name("fxmixed");
    client
        .batch_execute(&format!(
            "CREATE TABLE {table} (id int PRIMARY KEY, \"user\" text, \"order\" text); \
             INSERT INTO {table} VALUES (1, 'someone', 'first'); \
             CREATE TABLE {mixed} (id int, \"createdAt\" text); \
             INSERT INTO {mixed} VALUES (1, 'then')"
        ))
        .await
        .expect("create the tables");
    let mixed_grid = pgman::conn::run_statement(&client, &format!("SELECT * FROM {mixed}"))
        .await
        .expect("select mixed");
    let refused = pgman::dbunit::fixture_from_rows(&mixed, &mixed_grid.columns, &mixed_grid.rows);
    let select = format!("SELECT * FROM {table}");
    let before = pgman::conn::run_statement(&client, &select)
        .await
        .expect("select");
    let fixture = pgman::dbunit::fixture_from_rows(&table, &before.columns, &before.rows)
        .expect("every name round-trips");
    let reparsed =
        pgman::dbunit::parse_flat_xml(&pgman::dbunit::generate_flat_xml(&fixture)).unwrap();
    let script =
        pgman::dbunit::generate_apply_script(&reparsed, pgman::dbunit::CleanMode::DeleteFrom);
    let applied = client.batch_execute(&script).await;
    let after = pgman::conn::run_statement(&client, &select).await;
    let _ = client
        .batch_execute(&format!("DROP TABLE {table}; DROP TABLE {mixed}"))
        .await;
    applied.unwrap_or_else(|e| panic!("{script}: {e}"));
    assert_eq!(after.expect("select again").rows, before.rows, "{script}");
    let err = refused.expect_err("createdAt can't round-trip");
    assert!(err.contains("column \"createdAt\""), "{err}");
}

/// A value with a backslash — text, and a bytea, whose text form is
/// `\x…` — comes back the same through the `I` yank and the fixture
/// apply with `standard_conforming_strings` on or off. A plain `'…'`
/// literal read `\x0102` as the escape `\x01` with it off.
#[tokio::test]
async fn backslashes_survive_the_yank_and_fixture_under_either_string_setting() {
    let (client, _tunnel) = writable_client().await;
    let table = it_name("bslash");
    client
        .batch_execute(&format!(
            "CREATE TABLE {table} (id int PRIMARY KEY, t text, b bytea); \
             INSERT INTO {table} VALUES (1, E'C:\\\\dir\\\\n''q', '\\x0102ff'::bytea)"
        ))
        .await
        .expect("create the table");
    let select = format!("SELECT * FROM {table}");
    let before = pgman::conn::run_statement(&client, &select)
        .await
        .expect("select");
    assert_eq!(before.rows[0][2].as_deref(), Some("\\x0102ff"));
    let mut failures = Vec::new();
    for scs in ["on", "off"] {
        let insert = pgman::app::row_insert_sql("public", &table, &before.columns, &before.rows[0]);
        let fixture = pgman::dbunit::fixture_from_rows(&table, &before.columns, &before.rows)
            .expect("names round-trip");
        let apply =
            pgman::dbunit::generate_apply_script(&fixture, pgman::dbunit::CleanMode::DeleteFrom);
        for (what, sql) in [
            ("yank", format!("DELETE FROM {table}; {insert}")),
            ("fixture", apply),
        ] {
            // The SET in a message of its own: a simple-query message
            // is lexed whole before any of it runs, so a SET sharing
            // one with the INSERT would not change how its literals read.
            client
                .batch_execute(&format!("SET standard_conforming_strings = {scs}"))
                .await
                .expect("set standard_conforming_strings");
            let ran = client.batch_execute(&sql).await;
            client
                .batch_execute("SET standard_conforming_strings = on")
                .await
                .expect("reset standard_conforming_strings");
            let after = pgman::conn::run_statement(&client, &select).await;
            match (ran, after) {
                (Ok(()), Ok(after)) if after.rows == before.rows => {}
                (ran, after) => {
                    failures.push(format!("{what} scs={scs}: {ran:?} {after:?}\n{sql}"))
                }
            }
        }
    }
    let _ = client.batch_execute(&format!("DROP TABLE {table}")).await;
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A multi-statement script's SELECT rows don't come back — the simple
/// query protocol has none to give — and `--format json` printed only
/// `[{"status":"batch executed"}]`. stderr now says why; a single
/// statement still prints its rows with nothing on stderr.
#[test]
fn batch_json_script_with_a_select_explains_where_the_rows_went() {
    let home = scratch_home_without_profile("json-script");
    let out = batch_with_home(
        &home,
        &["--sql", "SELECT 1 AS a; SELECT 2 AS b", "--format", "json"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        r#"[{"status":"batch executed"}]"#
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("prints only its status, not rows"),
        "{stderr}"
    );
    let out = batch_with_home(&home, &["--sql", "SELECT 1 AS a", "--format", "json"]);
    assert!(out.status.success());
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// --- config advisor -------------------------------------------------------

/// A writable raw connection to the compose database, for making the
/// evidence the advisor then reads.
async fn raw_client() -> tokio_postgres::Client {
    let (c, conn) = tokio_postgres::connect(DSN, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    c
}

/// pgman's own read-only session, which the advisor runs on.
async fn advisor_client() -> std::sync::Arc<tokio_postgres::Client> {
    pgman::conn::connect_via(pgman::conn::Dsn::parse(DSN).unwrap(), None, 5_000)
        .await
        .unwrap()
}

/// Run the advisor until `pick` finds what it waits for (statistics
/// reach the views shortly after the writing session goes idle).
async fn advisor_until(
    client: &tokio_postgres::Client,
    th: &pgman::query::advisor::Thresholds,
    mut pick: impl FnMut(&pgman::query::lint::Finding) -> bool,
) -> pgman::query::lint::Finding {
    let mut last = None;
    for _ in 0..60 {
        let report = pgman::query::advisor::fetch(client, th).await.unwrap();
        if let Some(f) = report.findings.iter().find(|f| pick(f)) {
            return f.clone();
        }
        last = Some(report);
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    panic!("the advisor never found it: {last:#?}");
}

/// No window floor: the compose cluster may be minutes old.
fn advisor_thresholds() -> pgman::query::advisor::Thresholds {
    pgman::query::advisor::Thresholds {
        min_window_secs: 0.0,
        ..Default::default()
    }
}

/// A sort under a tiny work_mem spills; the advisor sees the spill in
/// pg_stat_database and, with no pg_stat_statements on the compose
/// server, says how to name the statements.
#[test]
fn advisor_reports_a_temp_spill_from_a_tiny_work_mem() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let reader = advisor_client().await;
        let before: i64 = reader
            .query_one(pgman::query::advisor::DB_STATS_SQL, &[])
            .await
            .unwrap()
            .get(3);
        let spiller = raw_client().await;
        spiller
            .batch_execute(
                "SET work_mem = '64kB'; \
                 SELECT count(*) FROM (SELECT g FROM generate_series(1, 200000) g ORDER BY g DESC) s",
            )
            .await
            .unwrap();
        let th = pgman::query::advisor::Thresholds {
            min_temp_bytes: before + 1,
            ..advisor_thresholds()
        };
        let f = advisor_until(&reader, &th, |f| f.code == "ADV002").await;
        let advice = f.advice.as_deref().unwrap();
        assert!(advice.evidence[0].starts_with("temp_files "), "{advice:?}");
        assert!(
            advice
                .evidence
                .iter()
                .any(|e| e.contains("CREATE EXTENSION pg_stat_statements")),
            "{advice:?}"
        );
        assert_eq!(advice.change.as_ref().unwrap().name, "work_mem");
        assert!(f.suggestion.unwrap().contains("SET work_mem = '8MB'"));
    });
}

/// Update churn on a table with autovacuum off leaves dead tuples the
/// advisor blames on the switch; on one whose scale factor is 0.5 it
/// blames the scale factor.
#[test]
fn advisor_reports_dead_tuples_from_update_churn() {
    let off = it_name("adv_dead_off");
    let lax = it_name("adv_dead_lax");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let w = raw_client().await;
        w.batch_execute(&format!(
            "DROP TABLE IF EXISTS {off}, {lax}; \
             CREATE TABLE {off} (id int PRIMARY KEY, n int) WITH (autovacuum_enabled = false); \
             CREATE TABLE {lax} (id int PRIMARY KEY, n int) WITH (autovacuum_vacuum_scale_factor = 0.5); \
             INSERT INTO {off} SELECT g, 0 FROM generate_series(1, 20000) g; \
             INSERT INTO {lax} SELECT g, 0 FROM generate_series(1, 20000) g; \
             UPDATE {off} SET n = 1; \
             UPDATE {lax} SET n = 1 WHERE id <= 5000"
        ))
        .await
        .unwrap();
        let reader = advisor_client().await;
        let th = advisor_thresholds();
        let f = advisor_until(&reader, &th, |f| {
            f.code == "ADV003" && f.object == format!("public.{off}")
        })
        .await;
        assert!(f.title.contains("autovacuum off for the table"), "{}", f.title);
        assert_eq!(
            f.suggestion.as_deref(),
            Some(format!("ALTER TABLE public.{off} RESET (autovacuum_enabled);").as_str())
        );
        let f = advisor_until(&reader, &th, |f| {
            f.code == "ADV003" && f.object == format!("public.{lax}")
        })
        .await;
        assert!(f.title.contains("its scale factor allows it"), "{}", f.title);
        assert_eq!(
            f.suggestion.as_deref(),
            Some(
                format!("ALTER TABLE public.{lax} SET (autovacuum_vacuum_scale_factor = 0.05);")
                    .as_str()
            )
        );
        let advice = f.advice.as_deref().unwrap();
        assert!(
            advice.evidence[1].contains("table options: autovacuum_vacuum_scale_factor=0.5"),
            "{advice:?}"
        );
        w.batch_execute(&format!("DROP TABLE {off}, {lax}"))
            .await
            .unwrap();
    });
}

/// One session holds a lock idle in a transaction, another waits: the
/// advisor names the holder as the head of the chain. Seen through a
/// role without pg_read_all_stats, the chain is still there and the
/// finding says what is hidden.
#[test]
fn advisor_reports_a_lock_wait_and_its_blocking_chain() {
    let table = it_name("adv_lock");
    let role = it_name("adv_role");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let holder = raw_client().await;
        holder
            .batch_execute(&format!(
                "DROP TABLE IF EXISTS {table}; CREATE TABLE {table} (x int); \
                 DROP ROLE IF EXISTS {role}; CREATE ROLE {role} NOLOGIN"
            ))
            .await
            .unwrap();
        let holder_pid: i32 = holder
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        holder
            .batch_execute(&format!(
                "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
            ))
            .await
            .unwrap();
        let waiter = raw_client().await;
        let waiter_pid: i32 = waiter
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        let q = format!("SELECT count(*) FROM {table}");
        let waiting = tokio::spawn(async move { waiter.simple_query(&q).await });

        let reader = advisor_client().await;
        // An hour is not "as good as off" by itself (only over an hour
        // is): the head's idle time, read from state_change, has to say
        // it hasn't fired.
        reader
            .batch_execute("SET idle_in_transaction_session_timeout = '1h'")
            .await
            .unwrap();
        let th = pgman::query::advisor::Thresholds {
            min_lock_wait_secs: 0.5,
            ..advisor_thresholds()
        };
        let head = format!("pid {holder_pid} (pgman_test, idle in transaction");
        let f = advisor_until(&reader, &th, |f| {
            f.code == "ADV004"
                && f.advice
                    .as_deref()
                    .is_some_and(|a| a.evidence.iter().any(|e| e.starts_with(&head)))
        })
        .await;
        let advice = f.advice.as_deref().unwrap();
        let line = advice
            .evidence
            .iter()
            .find(|e| e.starts_with(&head))
            .unwrap();
        assert!(line.contains(&format!("{waiter_pid} (")), "{line}");
        assert_eq!(
            advice.change.as_ref().map(|c| c.name),
            Some("idle_in_transaction_session_timeout"),
            "a 1h timeout the head has been idle far less than: {advice:?}"
        );
        assert!(
            advice.evidence_sql.contains("l.waitstart"),
            "PG16 reads waitstart"
        );

        // The same chain through a role that can't read other sessions.
        let unprivileged = raw_client().await;
        unprivileged
            .batch_execute(&format!("SET ROLE {role}"))
            .await
            .unwrap();
        let mine = format!("pid {holder_pid} ");
        let f = advisor_until(&unprivileged, &th, |f| {
            f.code == "ADV004"
                && f.advice
                    .as_deref()
                    .is_some_and(|a| a.evidence.iter().any(|e| e.starts_with(&mine)))
        })
        .await;
        let advice = f.advice.as_deref().unwrap();
        assert!(
            advice
                .evidence
                .iter()
                .any(|e| e.contains("GRANT pg_monitor")),
            "{advice:?}"
        );
        let line = advice
            .evidence
            .iter()
            .find(|e| e.starts_with(&mine))
            .unwrap();
        assert!(line.contains("state hidden"), "{line}");

        holder.batch_execute("ROLLBACK").await.unwrap();
        waiting.await.unwrap().unwrap();
        unprivileged.batch_execute("RESET ROLE").await.unwrap();
        holder
            .batch_execute(&format!("DROP TABLE {table}; DROP ROLE {role}"))
            .await
            .unwrap();
    });
}

/// Every check runs against a real server, and the checkpoint counters
/// come from the view its version has (pg_stat_bgwriter on the compose
/// PG16).
#[test]
fn advisor_runs_every_check_against_a_real_server() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let reader = advisor_client().await;
        let report = pgman::query::advisor::fetch(&reader, &advisor_thresholds())
            .await
            .unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let version: i32 = reader
            .query_one("SELECT current_setting('server_version_num')::int", &[])
            .await
            .unwrap()
            .get(0);
        let row = reader
            .query_one(&pgman::query::advisor::checkpoints_sql(version), &[])
            .await
            .unwrap();
        let timed: i64 = row.get(0);
        let requested: i64 = row.get(1);
        assert!(timed >= 0 && requested >= 0);
        if let Some(f) = report.findings.iter().find(|f| f.code == "ADV005") {
            let view = if version >= 170_000 {
                "pg_stat_checkpointer"
            } else {
                "pg_stat_bgwriter"
            };
            let advice = f.advice.as_deref().unwrap();
            assert!(advice.evidence[0].starts_with(view));
            // PG14+: the WAL written decides whether max_wal_size is to blame.
            assert!(
                advice.evidence[1].starts_with("pg_stat_wal: "),
                "{advice:?}"
            );
            assert!(advice.evidence_sql.contains("FROM pg_stat_wal"));
            // The segment size is the server's (the 16 MB default here),
            // read, not assumed.
            assert!(
                advice
                    .evidence
                    .iter()
                    .any(|e| e.contains("in 16 MB segments, less one")),
                "{advice:?}"
            );
        }
        let wal = reader
            .query_one(pgman::query::advisor::WAL_SQL, &[])
            .await
            .unwrap();
        assert!(wal.get::<_, i64>(0) > 0);
        let shown: String = reader
            .query_one("SHOW wal_segment_size", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(shown, "16MB");
        assert_eq!(wal.get::<_, i64>(3), 16 * 1024 * 1024, "wal_segment_size");
    });
}

// ---------------------------------------------------------------------------
// Paging past MAX_ROWS (query::paging, docs/backlog/paging.md)
// ---------------------------------------------------------------------------

/// The backend pid of `client`'s session.
async fn backend_pid(client: &tokio_postgres::Client) -> i32 {
    client
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .expect("read the backend pid")
        .get(0)
}

/// `pg_stat_activity.state` of `pid`, read from another session, once it
/// equals `want` or two seconds have passed: the view lags the backend's
/// own state change by a moment. `pg_cursors` lists only the asking
/// session's cursors, so the outside view is the state.
async fn session_state(observer: &tokio_postgres::Client, pid: i32, want: &str) -> String {
    let mut state = String::new();
    for _ in 0..40 {
        state = observer
            .query_one(
                "SELECT coalesce(state, '') FROM pg_stat_activity WHERE pid = $1",
                &[&pid],
            )
            .await
            .expect("read pg_stat_activity")
            .get(0);
        if state == want {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    state
}

/// Whether a simple-query probe ran as the first command of its own
/// transaction — i.e. the session was not inside one. (Over the extended
/// protocol each of Parse / Bind / Execute moves `statement_timestamp`,
/// so this has to be a simple query, as the pager's own probe is.)
async fn first_command_of_its_transaction(client: &tokio_postgres::Client) -> bool {
    client
        .simple_query("SELECT statement_timestamp() = transaction_timestamp()")
        .await
        .expect("probe runs")
        .iter()
        .any(|m| matches!(m, tokio_postgres::SimpleQueryMessage::Row(r) if r.get(0) == Some("t")))
}

/// 10 000 rows, inserted out of order, read back `ORDER BY id` a page at
/// a time: every row exactly once, in order, the last page says there
/// is no more, and the session is left idle — not idle in transaction.
#[tokio::test]
async fn paging_reads_ten_thousand_rows_in_order_without_gaps() {
    use pgman::query::paging::{Pager, PAGE_ROWS};
    let (writer, _w) = writable_client().await;
    let table = it_name("paging_10k");
    writer
        .batch_execute(&format!(
            "DROP TABLE IF EXISTS {table}; CREATE TABLE {table} (id int PRIMARY KEY, v text); \
             INSERT INTO {table} SELECT g, 'v' || g FROM generate_series(1, 10000) g ORDER BY random()"
        ))
        .await
        .expect("create the table");
    let (client, _t) = lib_client().await;
    let pid = backend_pid(&client).await;
    let pager = Pager::spawn(client.clone());
    let opened = pager
        .open(format!("SELECT id, v FROM {table} ORDER BY id"), PAGE_ROWS)
        .await
        .expect("pager alive")
        .expect("open runs");
    assert_eq!(opened.grid.columns, vec!["id", "v"]);
    assert_eq!(opened.grid.rows.len(), PAGE_ROWS);
    assert!(opened.grid.truncated, "more than a page exists");
    assert!(opened.cursor.is_some(), "the cursor stays open");
    assert!(!opened.standby, "the primary is no standby");
    assert!(!opened.in_transaction);
    assert_eq!(
        session_state(&writer, pid, "idle in transaction").await,
        "idle in transaction"
    );
    let mut ids: Vec<i64> = opened
        .grid
        .rows
        .iter()
        .map(|r| r[0].as_deref().unwrap().parse().unwrap())
        .collect();
    let mut pages = 1;
    loop {
        let page = pager
            .fetch(PAGE_ROWS)
            .await
            .expect("pager alive")
            .expect("fetch runs");
        pages += 1;
        ids.extend(
            page.rows
                .iter()
                .map(|r| r[0].as_deref().unwrap().parse::<i64>().unwrap()),
        );
        if !page.more {
            break;
        }
        assert_eq!(page.rows.len(), PAGE_ROWS, "a full page while more exist");
    }
    let _ = writer.batch_execute(&format!("DROP TABLE {table}")).await;
    assert_eq!(pages, 10, "10 000 rows are ten pages of 1000");
    assert_eq!(ids, (1..=10_000).collect::<Vec<i64>>());
    assert_eq!(session_state(&writer, pid, "idle").await, "idle");
}

/// On a standby the pager never holds a cursor: replaying the primary's
/// DDL or VACUUM would conflict with it, and after
/// `max_standby_streaming_delay` the server ends the whole session. The
/// first page lands, partial, and the session is idle at once; asked
/// again for the rows held plus a page (what `M` does there), it re-runs
/// and is idle again.
#[tokio::test]
async fn on_a_standby_the_pager_commits_after_the_first_page() {
    use pgman::query::paging::{Pager, PAGE_ROWS};
    let observer = probe_client(STANDBY_DSN).await;
    let client = probe_client(STANDBY_DSN).await;
    let pid = backend_pid(&client).await;
    let pager = Pager::spawn(client.clone());
    let sql = "SELECT g FROM generate_series(1, 2500) g".to_string();
    for want in [PAGE_ROWS, 2 * PAGE_ROWS] {
        let opened = pager
            .open(sql.clone(), want)
            .await
            .expect("pager alive")
            .expect("open runs on the standby");
        assert_eq!(opened.grid.rows.len(), want);
        assert!(opened.grid.truncated, "{want}: more rows exist");
        assert!(opened.standby, "{want}: the server is in recovery");
        assert!(opened.cursor.is_none(), "{want}: no cursor held");
        assert_eq!(
            session_state(&observer, pid, "idle").await,
            "idle",
            "{want}: committed, not idle in transaction"
        );
    }
}

/// A schema's own function by a built-in's name is what an unqualified
/// call reaches when its signature fits better: here `log(text)`, which
/// `pg_catalog.log` lacks, and which writes. Paged, it would run for
/// the 1001 rows fetched and leave them uncommitted behind the cursor;
/// pgman asks first and runs it unpaged, every row written and
/// committed. Without the shadowing function the same query pages.
#[tokio::test]
async fn a_built_in_name_a_schema_shadows_runs_unpaged() {
    use pgman::query::paging::{Pager, PAGE_ROWS};
    let (observer, _t1) = writable_client().await;
    let (client, _t2) = writable_client().await;
    let pid = backend_pid(&client).await;
    let schema = format!("pgman_it_shadow_{pid}");
    let sql = "SELECT log(10, 1000) AS n, i FROM generate_series(1, 3000) i".to_string();
    // A run that died before its DROP left its shadow behind, and any
    // shadow anywhere keeps the built-in from paging below. (Only this
    // test's and the lib's `appshadow` schemas match; the probe test's
    // `probepath` schema runs alongside and is its own.)
    observer
        .batch_execute(
            "DO $$ DECLARE s text; BEGIN \
             FOR s IN SELECT nspname FROM pg_namespace WHERE nspname LIKE 'pgman\\_it\\_%shadow\\_%' LOOP \
             EXECUTE format('DROP SCHEMA %I CASCADE', s); END LOOP; END $$",
        )
        .await
        .expect("drop old shadows");

    // Before the schema exists, the call is the built-in: it pages.
    // (Asked about any schema, so another test's shadow would show here;
    // the name is this backend's own.)
    let pager = Pager::spawn(client.clone());
    let before = pager
        .open(sql.clone(), PAGE_ROWS)
        .await
        .expect("pager alive")
        .expect("open runs");
    let shadowed_elsewhere = before.cursor.is_none();
    // Closes the cursor, so the SET below runs outside its transaction.
    let _ = pager.barrier().await;

    observer
        .batch_execute(&format!(
            "CREATE SCHEMA {schema};
             CREATE TABLE {schema}.notes (note text);
             CREATE FUNCTION {schema}.log(note text) RETURNS text LANGUAGE plpgsql AS $$
             BEGIN INSERT INTO {schema}.notes VALUES (note); RETURN note; END $$;"
        ))
        .await
        .expect("create the shadowing function");
    client
        .batch_execute(&format!("SET search_path = {schema}, public"))
        .await
        .expect("put it on the path");
    let writing = "SELECT log('row ' || i) FROM generate_series(1, 3000) i".to_string();
    let opened = pager
        .open(writing, PAGE_ROWS)
        .await
        .expect("pager alive")
        .expect("open runs");
    // The grid stops reading at 1000 rows; the server runs the rest and
    // commits when the statement ends, so wait for that.
    let state = session_state(&observer, pid, "idle").await;
    let written: i64 = observer
        .query_one(&format!("SELECT count(*) FROM {schema}.notes"), &[])
        .await
        .expect("count the notes")
        .get(0);
    // A cursor left open (the bug this pins) would hold the DROP.
    let _ = pager.barrier().await;
    observer
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .expect("drop the schema");

    assert!(
        !shadowed_elsewhere,
        "the built-in log paged before the shadow existed"
    );
    assert!(opened.cursor.is_none(), "no cursor behind a shadowed call");
    assert_eq!(written, 3000, "every row's write ran and was committed");
    assert_eq!(state, "idle", "not idle in transaction");
}

/// pgman's own probe never resolves through the operator's path: with a
/// schema listed ahead of `pg_catalog` that has a writing `lower(text)`,
/// a plain SELECT pages as usual and the probe's `lower` is the
/// built-in — nothing is written.
#[tokio::test]
async fn the_paging_probe_ignores_a_schema_ahead_of_pg_catalog() {
    use pgman::query::paging::{Pager, PAGE_ROWS};
    let (observer, _t1) = writable_client().await;
    let (client, _t2) = writable_client().await;
    let pid = backend_pid(&client).await;
    let schema = format!("pgman_it_probepath_{pid}");
    observer
        .batch_execute(&format!(
            "CREATE SCHEMA {schema};
             CREATE TABLE {schema}.notes (note text);
             CREATE FUNCTION {schema}.lower(note text) RETURNS text LANGUAGE plpgsql AS $$
             BEGIN INSERT INTO {schema}.notes VALUES (note); RETURN note; END $$;"
        ))
        .await
        .expect("create the shadowing lower");
    client
        .batch_execute(&format!("SET search_path = {schema}, public, pg_catalog"))
        .await
        .expect("put it ahead of pg_catalog");
    let pager = Pager::spawn(client.clone());
    let opened = pager
        .open(
            "SELECT g FROM generate_series(1, 2000) g".to_string(),
            PAGE_ROWS,
        )
        .await
        .expect("pager alive")
        .expect("open runs");
    let _ = pager.barrier().await;
    let written: i64 = observer
        .query_one(&format!("SELECT count(*) FROM {schema}.notes"), &[])
        .await
        .expect("count the notes")
        .get(0);
    observer
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .expect("drop the schema");
    assert_eq!(written, 0, "the probe ran the schema's lower");
    assert!(!opened.in_transaction, "the probe answered");
    assert!(opened.cursor.is_some(), "a plain SELECT still pages");
}

/// A schema ahead of `pg_catalog` on the path — here the database's
/// default, so the connect's own session gets it — with a
/// `pg_is_in_recovery()` of its own that says yes. The connect's probe
/// pins a standby read-only, so an unqualified probe made a primary
/// read-only and called it a read replica; the other recovery probes
/// (MCP's replica refusal and checks, the dashboard's, the advisor's)
/// are asked on the same kind of session.
#[test]
fn the_recovery_probes_ignore_a_schema_ahead_of_pg_catalog() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let db = it_name("recpath");
        let admin = raw("pgman_test").await;
        for sql in [
            format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
            format!("CREATE DATABASE {db}"),
            format!("ALTER DATABASE {db} SET search_path = shadow, public, pg_catalog"),
        ] {
            admin.batch_execute(&sql).await.unwrap();
        }
        let owner = raw(&db).await;
        owner
            .batch_execute(
                "CREATE SCHEMA shadow; \
                 CREATE FUNCTION shadow.pg_is_in_recovery() RETURNS boolean \
                 LANGUAGE sql AS 'SELECT true'; \
                 CREATE FUNCTION shadow.pg_terminate_backend(integer) RETURNS boolean \
                 LANGUAGE sql AS 'SELECT true'",
            )
            .await
            .unwrap();
        let dsn = DSN.replace("/pgman_test?", &format!("/{db}?"));
        let shadowed: bool = raw(&db)
            .await
            .query_one("SELECT pg_is_in_recovery()", &[])
            .await
            .unwrap()
            .get(0);

        let (notice_tx, _n) = tokio::sync::mpsc::unbounded_channel();
        let (notification_tx, _m) = tokio::sync::mpsc::unbounded_channel();
        let booted = pgman::conn::connect_and_bootstrap(
            pgman::conn::Dsn::parse(&dsn).unwrap(),
            false,
            5_000,
            pgman::conn::BOOTSTRAP_SQL.to_string(),
            notice_tx,
            notification_tx,
        )
        .await
        .expect("connect");
        let read_only: String = booted
            .client
            .query_one("SHOW default_transaction_read_only", &[])
            .await
            .unwrap()
            .get(0);
        let client = &booted.client;
        let apply_says = pgman::query::apply::in_recovery(client).await;
        let is_replica: bool = client
            .query_one(pgman::query::preflight::IS_REPLICA_SQL, &[])
            .await
            .unwrap()
            .get("is_replica");
        let lag_says: bool = client
            .query_one(pgman::query::preflight::REPLICA_LAG_SQL, &[])
            .await
            .unwrap()
            .get("in_recovery");
        let status_says: bool = client
            .query_one(pgman::query::probe::STATUS_SQL, &[])
            .await
            .unwrap()
            .get("in_recovery");
        let advisor_says: bool = client
            .query_one(pgman::query::advisor::CONTEXT_SQL, &[])
            .await
            .unwrap()
            .get(4);
        // The sessions panel's terminate: the shadow says `true` and
        // ends nothing.
        let victim = raw(&db).await;
        let victim_pid: i32 = victim
            .query_one("SELECT pg_catalog.pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        pgman::conn::terminate_backend(client, victim_pid)
            .await
            .unwrap();
        let mut terminated = false;
        for _ in 0..50 {
            if victim.batch_execute("SELECT 1").await.is_err() {
                terminated = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let booted_in_recovery = booted.in_recovery;
        drop(booted);
        drop(owner);
        admin
            .batch_execute(&format!("DROP DATABASE {db} WITH (FORCE)"))
            .await
            .unwrap();

        assert!(shadowed, "the fixture shadows pg_is_in_recovery");
        // Every probe that was fooled, not just the first.
        let fooled: Vec<&str> = [
            (booted_in_recovery != Some(false), "the connect's probe"),
            (read_only != "off", "the connect's read-only pin"),
            (apply_says != Ok(false), "apply_patches' replica refusal"),
            (is_replica, "preflight::IS_REPLICA_SQL"),
            (lag_says, "preflight::REPLICA_LAG_SQL"),
            (status_says, "probe::STATUS_SQL"),
            (advisor_says, "advisor::CONTEXT_SQL"),
            (!terminated, "conn::terminate_backend"),
        ]
        .into_iter()
        .filter_map(|(bad, what)| bad.then_some(what))
        .collect();
        assert!(fooled.is_empty(), "the shadow answered: {fooled:?}");
    });
}

/// A session the server ends under pgman — `pg_terminate_backend` from
/// another connection here; a recovery conflict or an idle timeout in the
/// field — hands its parting FATAL to the notice channel, which then
/// closes: the close is how the App learns the connection is gone, and
/// the FATAL is the reason it shows. (Its `Display` is only "db error".)
#[tokio::test]
async fn a_terminated_session_hands_on_the_servers_reason_and_closes() {
    let (notice_tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
    let (notification_tx, _notifications) = tokio::sync::mpsc::unbounded_channel();
    let dsn = pgman::conn::Dsn::parse(DSN).expect("test DSN parses");
    let (client, _t) = pgman::conn::connect_only(dsn, true, 30_000, notice_tx, notification_tx)
        .await
        .expect("connect");
    let pid = backend_pid(&client).await;
    let killer = probe_client(DSN).await;
    killer
        .query_one("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .expect("terminate the backend");
    let fatal = tokio::time::timeout(std::time::Duration::from_secs(5), notices.recv())
        .await
        .expect("the driver reports before 5 s")
        .expect("a parting message, not just the close");
    assert!(fatal.ends_session(), "{fatal:?}");
    assert_eq!(
        fatal.message, "terminating connection due to administrator command",
        "{fatal:?}"
    );
    let closed = tokio::time::timeout(std::time::Duration::from_secs(5), notices.recv())
        .await
        .expect("the channel closes before 5 s");
    assert!(closed.is_none(), "then the channel closes: {closed:?}");
    assert!(client.is_closed());
}

/// A result that fits in a page never holds a transaction open.
#[tokio::test]
async fn a_small_result_commits_at_once() {
    use pgman::query::paging::{Pager, PAGE_ROWS};
    let (observer, _o) = lib_client().await;
    let (client, _t) = lib_client().await;
    let pid = backend_pid(&client).await;
    let pager = Pager::spawn(client.clone());
    for n in [0, 1, PAGE_ROWS] {
        let opened = pager
            .open(
                format!("SELECT g FROM generate_series(1, {n}) g"),
                PAGE_ROWS,
            )
            .await
            .expect("pager alive")
            .expect("open runs");
        assert_eq!(opened.grid.rows.len(), n);
        assert!(!opened.grid.truncated, "{n} rows: complete");
        assert!(opened.cursor.is_none(), "{n} rows: no cursor left open");
        assert_eq!(session_state(&observer, pid, "idle").await, "idle", "{n}");
    }
}

/// Any other database work waits at the pager's barrier, which closes
/// the open cursor first: the session goes from idle in transaction to
/// idle before the work's statement runs, and that statement is not in
/// the cursor's transaction.
#[tokio::test]
async fn a_new_statement_closes_the_cursor_first() {
    use pgman::query::paging::{Db, Pager, PAGE_ROWS};
    let (observer, _o) = lib_client().await;
    let (client, _t) = lib_client().await;
    let pid = backend_pid(&client).await;
    let pager = Pager::spawn(client.clone());
    let opened = pager
        .open(
            "SELECT g FROM generate_series(1, 5000) g".to_string(),
            PAGE_ROWS,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(opened.cursor.is_some());
    assert_eq!(
        session_state(&observer, pid, "idle in transaction").await,
        "idle in transaction"
    );
    // Queued before the work is spawned, as `App::db` does.
    let db = Db::new(client.clone(), Some(&pager));
    let work = tokio::spawn(async move {
        let client = db.ready().await;
        // First command of its own transaction: the cursor's is gone.
        first_command_of_its_transaction(&client).await
    });
    assert!(
        work.await.unwrap(),
        "the work ran inside the cursor's transaction"
    );
    assert_eq!(session_state(&observer, pid, "idle").await, "idle");
    // The cursor is gone: a fetch says so rather than reading anything.
    let err = pager.fetch(PAGE_ROWS).await.unwrap().unwrap_err();
    assert!(err.msg.contains("closed"), "{}", err.msg);
    // And a plain `close` (the idle timer's) of a cursor that is open
    // ends its transaction too.
    let opened = pager
        .open(
            "SELECT g FROM generate_series(1, 5000) g".to_string(),
            PAGE_ROWS,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(opened.cursor.is_some());
    pager.close();
    assert_eq!(session_state(&observer, pid, "idle").await, "idle");
}

/// Ctrl-C during a fetch: the FETCH is cancelled, the pager rolls the
/// transaction back, and the session is usable again.
#[tokio::test]
async fn cancelling_a_fetch_rolls_back_and_leaves_the_session_usable() {
    use pgman::query::paging::{Db, Pager, PAGE_ROWS};
    use std::time::{Duration, Instant};
    let (observer, _o) = lib_client().await;
    let (client, _t) = lib_client().await;
    let pid = backend_pid(&client).await;
    let pager = Pager::spawn(client.clone());
    // The first page (and its look-ahead row) is quick; the row after
    // that sleeps far longer than the test waits.
    let opened = pager
        .open(
            "SELECT g, CASE WHEN g > 1001 THEN pg_sleep(30)::text END \
             FROM generate_series(1, 3000) g"
                .to_string(),
            PAGE_ROWS,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.grid.rows.len(), PAGE_ROWS);
    let cancel = client.cancel_token();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = cancel.cancel_query(tokio_postgres::NoTls).await;
    });
    let started = Instant::now();
    let err = pager.fetch(PAGE_ROWS).await.unwrap().unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(10), "cancelled");
    assert_eq!(
        err.detail.as_ref().and_then(|d| d.code.as_deref()),
        Some("57014"),
        "{}",
        err.msg
    );
    assert_eq!(session_state(&observer, pid, "idle").await, "idle");
    let client = Db::new(client.clone(), Some(&pager)).ready().await;
    let one: i32 = client.query_one("SELECT 1", &[]).await.unwrap().get(0);
    assert_eq!(one, 1);
}

/// The cursor's transaction inherits a read-only session's
/// `default_transaction_read_only`, and a writable session's cursor
/// works the same.
#[tokio::test]
async fn the_cursor_transaction_keeps_the_sessions_read_only_setting() {
    use pgman::query::paging::{Pager, PAGE_ROWS};
    let sql = "SELECT current_setting('transaction_read_only'), g \
               FROM generate_series(1, 2000) g";
    let (ro, _t) = lib_client().await;
    let opened = Pager::spawn(ro)
        .open(sql.to_string(), PAGE_ROWS)
        .await
        .unwrap()
        .unwrap();
    assert!(opened.cursor.is_some());
    assert_eq!(opened.grid.rows[0][0].as_deref(), Some("on"));
    let (rw, _w) = writable_client().await;
    let opened = Pager::spawn(rw)
        .open(sql.to_string(), PAGE_ROWS)
        .await
        .unwrap()
        .unwrap();
    assert!(opened.cursor.is_some());
    assert_eq!(opened.grid.rows[0][0].as_deref(), Some("off"));
}

/// The opening round trip reads the server's
/// `idle_in_transaction_session_timeout` and closes well before it:
/// pgman's own idle limit comes back at half the server's.
#[tokio::test]
async fn the_idle_limit_undercuts_the_servers_idle_in_transaction_timeout() {
    use pgman::query::paging::{Pager, IDLE_CLOSE, PAGE_ROWS};
    use std::time::Duration;
    let (client, _t) = lib_client().await;
    client
        .batch_execute("SET idle_in_transaction_session_timeout = '8s'")
        .await
        .unwrap();
    let opened = Pager::spawn(client.clone())
        .open(
            "SELECT g FROM generate_series(1, 2000) g".to_string(),
            PAGE_ROWS,
        )
        .await
        .unwrap()
        .unwrap();
    let limits = opened.cursor.expect("the cursor stays open");
    assert_eq!(limits.idle, Duration::from_secs(4));
    assert!(limits.idle < IDLE_CLOSE);
}

/// A session already inside a transaction — a `BEGIN` the operator typed
/// — gets no cursor: the statement runs the old way, capped, and the
/// operator's transaction is left exactly as it was, still open.
#[tokio::test]
async fn a_session_already_in_a_transaction_runs_unpaged_and_untouched() {
    use pgman::query::paging::{Db, Pager, PAGE_ROWS};
    let (observer, _o) = lib_client().await;
    let (client, _t) = lib_client().await;
    let pid = backend_pid(&client).await;
    client.batch_execute("BEGIN").await.unwrap();
    let pager = Pager::spawn(client.clone());
    let opened = pager
        .open(
            "SELECT g FROM generate_series(1, 5000) g".to_string(),
            PAGE_ROWS,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(opened.in_transaction);
    assert!(opened.cursor.is_none());
    assert!(opened.grid.truncated);
    assert_eq!(opened.grid.rows.len(), PAGE_ROWS);
    // The barrier has no cursor to close, so it must not COMMIT theirs.
    let client = Db::new(client.clone(), Some(&pager)).ready().await;
    assert_eq!(
        session_state(&observer, pid, "idle in transaction").await,
        "idle in transaction"
    );
    assert!(
        !first_command_of_its_transaction(&client).await,
        "the operator's transaction was ended"
    );
    client.batch_execute("ROLLBACK").await.unwrap();
}

/// A paged result keeps where each column came from, so `u` can edit
/// a cell of it: behind the cursor, and on the unpaged path a session
/// already in a transaction takes. A computed column has no origin.
#[tokio::test]
async fn a_paged_result_keeps_its_column_origins() {
    use pgman::query::paging::{Pager, PAGE_ROWS};
    let (writer, _w) = writable_client().await;
    let table = it_name("paging_origins");
    writer
        .batch_execute(&format!(
            "DROP TABLE IF EXISTS {table}; CREATE TABLE {table} (id int PRIMARY KEY, v text); \
             INSERT INTO {table} SELECT g, 'v' || g FROM generate_series(1, 1500) g"
        ))
        .await
        .expect("create the table");
    let oid: u32 = writer
        .query_one(&format!("SELECT '{table}'::regclass::oid"), &[])
        .await
        .unwrap()
        .get(0);
    let want = vec![
        Some(pgman::grid::ColumnOrigin {
            table_oid: oid,
            attnum: 2,
        }),
        Some(pgman::grid::ColumnOrigin {
            table_oid: oid,
            attnum: 1,
        }),
        None,
    ];
    let sql = format!("SELECT v, id, id + 1 AS next FROM {table} ORDER BY id");
    let (client, _t) = lib_client().await;
    let pager = Pager::spawn(client.clone());
    let opened = pager
        .open(sql.clone(), PAGE_ROWS)
        .await
        .expect("pager alive")
        .expect("open runs");
    assert!(opened.cursor.is_some(), "behind the cursor");
    assert_eq!(opened.origins, want, "behind the cursor");
    // Close the cursor's transaction, or the DROP below waits on it.
    pager.barrier().await.unwrap();

    let (client, _t2) = lib_client().await;
    client.batch_execute("BEGIN").await.unwrap();
    let opened = Pager::spawn(client.clone())
        .open(sql, PAGE_ROWS)
        .await
        .unwrap()
        .unwrap();
    assert!(opened.in_transaction, "the unpaged path");
    assert_eq!(opened.origins, want, "the unpaged path");
    client.batch_execute("ROLLBACK").await.unwrap();
    let _ = writer.batch_execute(&format!("DROP TABLE {table}")).await;
}

/// A statement that fails while the cursor opens leaves no transaction
/// behind, and the error is the server's.
#[tokio::test]
async fn a_failing_open_rolls_back() {
    use pgman::query::paging::{Pager, PAGE_ROWS};
    let (observer, _o) = lib_client().await;
    let (client, _t) = lib_client().await;
    let pid = backend_pid(&client).await;
    let pager = Pager::spawn(client.clone());
    let err = pager
        .open(
            "SELECT 1 / (g - 5) FROM generate_series(1, 10) g".to_string(),
            PAGE_ROWS,
        )
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(
        err.detail.as_ref().and_then(|d| d.code.as_deref()),
        Some("22012"),
        "{}",
        err.msg
    );
    assert_eq!(session_state(&observer, pid, "idle").await, "idle");
}

/// The schema cache carries each table's real primary key, in key order
/// (`a, "Cee", b`: neither column order nor sorted), under the server's own names;
/// a table with only a unique key has no entry; and every relation is reachable by
/// its OID, with each column's `attnum`.
#[tokio::test]
async fn the_schema_cache_knows_each_tables_primary_key_in_key_order() {
    let (client, _tunnel) = writable_client().await;
    let pid = std::process::id();
    let composite = format!("pgman_it_PkOrder_{pid}");
    let keyless = it_name("pk_none");
    client
        .batch_execute(&format!(
            "CREATE TABLE \"{composite}\" (b int, \"Cee\" int, m text, a int, \
               PRIMARY KEY (a, \"Cee\", b)); \
             ALTER TABLE \"{composite}\" DROP COLUMN m; \
             ALTER TABLE \"{composite}\" ADD COLUMN later text; \
             CREATE TABLE {keyless} (v text UNIQUE)"
        ))
        .await
        .expect("create the tables");
    let cache = pgman::query::schema::fetch(&client).await;
    let oid: u32 = client
        .query_one(&format!("SELECT '\"{composite}\"'::regclass::oid"), &[])
        .await
        .expect("oid")
        .get(0);
    let _ = client
        .batch_execute(&format!("DROP TABLE \"{composite}\"; DROP TABLE {keyless}"))
        .await;
    assert_eq!(
        cache.primary_key("public", &composite),
        Some(&["a".to_string(), "Cee".to_string(), "b".to_string()][..])
    );
    assert_eq!(cache.primary_key("public", &composite.to_lowercase()), None);
    assert_eq!(cache.primary_key("public", &keyless), None);
    assert_eq!(
        cache.relations_by_oid.get(&oid),
        Some(&("public".to_string(), composite.clone()))
    );
    // attnum survives a dropped column: `later` is 5, not 4.
    assert_eq!(
        cache
            .column_by_attnum("public", &composite, 5)
            .map(|c| c.name.as_str()),
        Some("later")
    );
    assert!(cache.column_by_attnum("public", &composite, 3).is_none());
}

/// Each result column carries the table OID and attnum it was read from,
/// and nothing for an expression or a system column — whatever the
/// column is called. A view's columns name the view, not the table
/// under it, and a join's name each side's own table.
#[tokio::test]
async fn result_columns_carry_the_table_and_attnum_they_were_read_from() {
    let (client, _tunnel) = writable_client().await;
    let t = it_name("origins");
    let v = it_name("origins_v");
    client
        .batch_execute(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, gone int, name text); \
             ALTER TABLE {t} DROP COLUMN gone; \
             INSERT INTO {t} VALUES (1, 'a'); \
             CREATE VIEW {v} AS SELECT id, name FROM {t}"
        ))
        .await
        .expect("create");
    let oid = |rel: String| {
        let client = client.clone();
        async move {
            client
                .query_one(&format!("SELECT '{rel}'::regclass::oid"), &[])
                .await
                .expect("oid")
                .get::<_, u32>(0)
        }
    };
    let (t_oid, v_oid) = (oid(t.clone()).await, oid(v.clone()).await);
    let origins = |sql: String| {
        let client = client.clone();
        async move {
            pgman::conn::run_statement_with_origins(&client, &sql)
                .await
                .expect("run")
                .1
        }
    };
    let plain = origins(format!(
        "SELECT name AS id, id + 1 AS id2, id, ctid, 'x' AS lit FROM {t}"
    ))
    .await;
    let view = origins(format!("SELECT * FROM {v}")).await;
    let join = origins(format!(
        "SELECT a.id, b.id FROM {t} a JOIN {v} b USING (id)"
    ))
    .await;
    let _ = client
        .batch_execute(&format!("DROP VIEW {v}; DROP TABLE {t}"))
        .await;
    let at = |table_oid, attnum| Some(pgman::grid::ColumnOrigin { table_oid, attnum });
    // `name` is attnum 3: the dropped column kept its number.
    assert_eq!(plain, vec![at(t_oid, 3), None, at(t_oid, 1), None, None]);
    assert_eq!(view, vec![at(v_oid, 1), at(v_oid, 2)]);
    assert_eq!(join, vec![at(t_oid, 1), at(v_oid, 1)]);
}

/// The library half of a cell edit, as `u` drives it: run the SELECT as
/// the editor does (keeping column origins), plan the edit of cell
/// (`row`, `col`) against a fresh schema cache, write the UPDATE, check
/// it is the one statement the safety classifier sees as a keyed
/// UPDATE, and run it under the one-row guard. A refusal or an error
/// comes back as the line the footer would show.
async fn edit_cell(
    client: &std::sync::Arc<tokio_postgres::Client>,
    select: &str,
    (row, col): (usize, usize),
    new: Option<&str>,
    keep_open: bool,
) -> Result<pgman::conn::SingleRowUpdate, String> {
    let (grid, origins) = pgman::conn::run_statement_with_origins(client, select)
        .await
        .map_err(|e| e.msg)?;
    let cache = pgman::query::schema::fetch(client).await;
    let source = pgman::app::infer_single_source_table(select);
    let edit = pgman::query::cell_edit::plan_cell_edit(
        &cache,
        source.as_ref(),
        &grid.columns,
        &origins,
        &grid.rows[row],
        row,
        col,
    )
    .map_err(|r| r.to_string())?;
    let sql = pgman::query::cell_edit::build_update_sql(&edit, new);
    assert_eq!(
        pgman::safety::split_verified(&sql).map(|s| s.len()),
        Ok(1),
        "{sql}"
    );
    assert_eq!(
        pgman::safety::classify(&sql),
        pgman::safety::StatementKind::Update { has_where: true },
        "{sql}"
    );
    pgman::conn::run_single_row_update(client, &sql, &edit, keep_open)
        .await
        .map_err(|e| e.msg)
}

/// One value from the compose database, `None` for NULL.
async fn scalar(client: &tokio_postgres::Client, sql: &str) -> Option<String> {
    client
        .simple_query(sql)
        .await
        .expect(sql)
        .into_iter()
        .find_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => Some(r.get(0).map(str::to_string)),
            _ => None,
        })
        .expect("one row")
}

/// A text cell, then NULL → `''` → NULL, a value with quotes and
/// backslashes (under `standard_conforming_strings = off` too), and a
/// numeric typed loosely: each lands as itself, and the edit hands back
/// the value as the server stored it.
#[tokio::test]
async fn a_cell_edit_writes_exactly_the_value_typed() {
    let (client, _tunnel) = writable_client().await;
    let t = it_name("ce_values");
    client
        .batch_execute(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, name text, note text, price numeric(10,2)); \
             INSERT INTO {t} VALUES (1, 'ann', NULL, 1), (2, 'bo', 'x', 2)"
        ))
        .await
        .expect("create");
    let select = format!("SELECT id, name, note, price FROM {t} ORDER BY id");
    let at = |id: i32, col: &str| format!("SELECT {col} FROM {t} WHERE id = {id}");
    let committed = |value: &str| pgman::conn::SingleRowUpdate {
        value: Some(value.to_string()),
        tx: pgman::conn::EditTx::Committed,
    };

    let text = edit_cell(&client, &select, (0, 1), Some("anna"), false).await;
    let text_after = scalar(&client, &at(1, "name")).await;
    let other_row = scalar(&client, &at(2, "name")).await;

    let to_empty = edit_cell(&client, &select, (0, 2), Some(""), false).await;
    let empty_after = scalar(&client, &at(1, "note IS NULL")).await;
    let to_null = edit_cell(&client, &select, (0, 2), None, false).await;
    let null_after = scalar(&client, &at(1, "note IS NULL")).await;

    let tricky = r"it's C:\new\x01 ''";
    let quoted = edit_cell(&client, &select, (1, 2), Some(tricky), false).await;
    let quoted_after = scalar(&client, &at(2, "note")).await;
    client
        .batch_execute("SET standard_conforming_strings = off")
        .await
        .expect("scs off");
    let quoted_off = edit_cell(&client, &select, (1, 1), Some(tricky), false).await;
    client
        .batch_execute("SET standard_conforming_strings = on")
        .await
        .expect("scs on");
    let quoted_off_after = scalar(&client, &at(2, "name")).await;

    let numeric = edit_cell(&client, &select, (0, 3), Some("1.5"), false).await;

    let _ = client.batch_execute(&format!("DROP TABLE {t}")).await;
    assert_eq!(text, Ok(committed("anna")));
    assert_eq!(text_after.as_deref(), Some("anna"));
    assert_eq!(other_row.as_deref(), Some("bo"));
    assert_eq!(to_empty, Ok(committed("")));
    assert_eq!(empty_after.as_deref(), Some("f"), "'' is not NULL");
    assert_eq!(
        to_null,
        Ok(pgman::conn::SingleRowUpdate {
            value: None,
            tx: pgman::conn::EditTx::Committed
        })
    );
    assert_eq!(null_after.as_deref(), Some("t"));
    assert_eq!(quoted, Ok(committed(tricky)));
    assert_eq!(quoted_after.as_deref(), Some(tricky));
    assert_eq!(quoted_off, Ok(committed(tricky)));
    assert_eq!(quoted_off_after.as_deref(), Some(tricky));
    // `RETURNING` hands back the server's rendering, not what was typed.
    assert_eq!(numeric, Ok(committed("1.50")));
}

/// A composite key names one row, compared in key order; a mixed-case
/// table is edited, never its lowercase twin.
#[tokio::test]
async fn a_cell_edit_keys_on_a_composite_key_and_keeps_a_quoted_tables_case() {
    let (client, _tunnel) = writable_client().await;
    let pid = std::process::id();
    let lines = it_name("ce_lines");
    let mixed = format!("pgman_it_CeMixed_{pid}");
    let twin = mixed.to_ascii_lowercase();
    client
        .batch_execute(&format!(
            "CREATE TABLE {lines} (order_id int, line_no int, sku text, \
               PRIMARY KEY (order_id, line_no)); \
             INSERT INTO {lines} VALUES (10, 1, 'a'), (10, 2, 'b'), (11, 1, 'c'); \
             CREATE TABLE \"{mixed}\" (\"Id\" int PRIMARY KEY, \"Label\" text); \
             CREATE TABLE {twin} (id int PRIMARY KEY, label text); \
             INSERT INTO \"{mixed}\" VALUES (1, 'mixed'); \
             INSERT INTO {twin} VALUES (1, 'twin')"
        ))
        .await
        .expect("create");
    // The key's columns in neither key nor table order.
    let composite = edit_cell(
        &client,
        &format!("SELECT sku, line_no, order_id FROM {lines} ORDER BY order_id, line_no"),
        (1, 0),
        Some("B!"),
        false,
    )
    .await;
    let skus = scalar(
        &client,
        &format!("SELECT string_agg(sku, ',' ORDER BY order_id, line_no) FROM {lines}"),
    )
    .await;
    let quoted = edit_cell(
        &client,
        &format!("SELECT * FROM \"{mixed}\""),
        (0, 1),
        Some("edited"),
        false,
    )
    .await;
    let mixed_after = scalar(&client, &format!("SELECT \"Label\" FROM \"{mixed}\"")).await;
    let twin_after = scalar(&client, &format!("SELECT label FROM {twin}")).await;
    let _ = client
        .batch_execute(&format!(
            "DROP TABLE {lines}; DROP TABLE \"{mixed}\"; DROP TABLE {twin}"
        ))
        .await;
    assert!(composite.is_ok(), "{composite:?}");
    assert_eq!(skus.as_deref(), Some("a,B!,c"));
    assert!(quoted.is_ok(), "{quoted:?}");
    assert_eq!(mixed_after.as_deref(), Some("edited"));
    assert_eq!(twin_after.as_deref(), Some("twin"));
}

/// No primary key, a join, a view, a computed column and a result
/// without the key are each refused, with the reason, before anything
/// is sent.
#[tokio::test]
async fn a_cell_edit_refuses_what_it_cannot_name_a_row_in() {
    let (client, _tunnel) = writable_client().await;
    let t = it_name("ce_refuse");
    let keyless = it_name("ce_keyless");
    let v = it_name("ce_refuse_v");
    client
        .batch_execute(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, name text); \
             INSERT INTO {t} VALUES (1, 'ann'); \
             CREATE TABLE {keyless} (name text UNIQUE); \
             INSERT INTO {keyless} VALUES ('ann'); \
             CREATE VIEW {v} AS SELECT * FROM {t}"
        ))
        .await
        .expect("create");
    let refused = |sql: String, col: usize| {
        let client = client.clone();
        async move { edit_cell(&client, &sql, (0, col), Some("x"), false).await }
    };
    let no_pk = refused(format!("SELECT name FROM {keyless}"), 0).await;
    let join = refused(
        format!("SELECT a.id, a.name FROM {t} a JOIN {t} b ON a.id = b.id"),
        1,
    )
    .await;
    let view = refused(format!("SELECT * FROM {v}"), 1).await;
    let computed = refused(format!("SELECT id, upper(name) AS name FROM {t}"), 1).await;
    let no_key = refused(format!("SELECT name FROM {t}"), 0).await;
    let spoofed_key = refused(format!("SELECT id + 1 AS id, name FROM {t}"), 1).await;
    let unchanged = scalar(&client, &format!("SELECT name FROM {t}")).await;
    let _ = client
        .batch_execute(&format!(
            "DROP VIEW {v}; DROP TABLE {t}; DROP TABLE {keyless}"
        ))
        .await;
    let err = |r: Result<pgman::conn::SingleRowUpdate, String>| r.expect_err("refused");
    assert_eq!(
        err(no_pk),
        format!("can't edit: public.{keyless} has no primary key to find the row by")
    );
    assert_eq!(
        err(join),
        "can't edit: not a SELECT from one table (a join, subquery or no FROM)"
    );
    assert_eq!(
        err(view),
        format!("can't edit: public.{v} is a view · edit the table under it")
    );
    assert_eq!(
        err(computed),
        "can't edit: 'name' is computed, not a table column"
    );
    let lacks = "can't edit: the result lacks the primary key · select id too";
    assert_eq!(err(no_key), lacks);
    assert_eq!(err(spoofed_key), lacks);
    assert_eq!(unchanged.as_deref(), Some("ann"));
}

/// The one-row guard: an UPDATE that matches two rows (an inheritance
/// child holds the same key) or none (the row went away) is rolled back
/// and says so — and inside the operator's own transaction only the
/// edit is undone, not what they did before it.
#[tokio::test]
async fn a_cell_edit_that_is_not_one_row_changes_nothing() {
    let (client, _tunnel) = writable_client().await;
    let parent = it_name("ce_parent");
    let child = it_name("ce_child");
    client
        .batch_execute(&format!(
            "CREATE TABLE {parent} (id int PRIMARY KEY, name text); \
             CREATE TABLE {child} () INHERITS ({parent}); \
             INSERT INTO {parent} VALUES (1, 'p'), (2, 'gone'); \
             INSERT INTO {child} VALUES (1, 'c')"
        ))
        .await
        .expect("create");
    let select = format!("SELECT * FROM ONLY {parent} ORDER BY id");
    let two = edit_cell(&client, &select, (0, 1), Some("x"), false).await;
    let names = format!("SELECT string_agg(name, ',' ORDER BY name) FROM {parent}");
    let after_two = scalar(&client, &names).await;

    // The row is deleted between the query and the save.
    let (grid, origins) = pgman::conn::run_statement_with_origins(&client, &select)
        .await
        .expect("select");
    let cache = pgman::query::schema::fetch(&client).await;
    let edit = pgman::query::cell_edit::plan_cell_edit(
        &cache,
        pgman::app::infer_single_source_table(&select).as_ref(),
        &grid.columns,
        &origins,
        &grid.rows[1],
        1,
        1,
    )
    .expect("plan");
    client
        .batch_execute(&format!("DELETE FROM {parent} WHERE id = 2"))
        .await
        .expect("delete");
    let none = pgman::conn::run_single_row_update(
        &client,
        &pgman::query::cell_edit::build_update_sql(&edit, Some("x")),
        &edit,
        false,
    )
    .await
    .map_err(|e| e.msg);
    let open_tx = scalar(&client, "SELECT now() = statement_timestamp()").await;

    // Inside the operator's transaction: their insert survives the
    // edit's rollback, and the session is not left aborted.
    client.batch_execute("BEGIN").await.expect("begin");
    client
        .batch_execute(&format!("INSERT INTO {parent} VALUES (3, 'mine')"))
        .await
        .expect("insert");
    let nested = edit_cell(&client, &select, (0, 1), Some("x"), false).await;
    let mine = scalar(&client, &format!("SELECT name FROM {parent} WHERE id = 3")).await;
    client.batch_execute("ROLLBACK").await.expect("rollback");

    let _ = client
        .batch_execute(&format!("DROP TABLE {parent} CASCADE"))
        .await;
    assert_eq!(
        two,
        Err("the UPDATE matched 2 rows, not 1 · rolled back, nothing changed".into())
    );
    assert_eq!(after_two.as_deref(), Some("c,gone,p"));
    assert_eq!(
        none,
        Err("the UPDATE matched no row (deleted or its key changed since the query ran, or a row-level security policy lets you see it but not update it) · rolled back, nothing changed".into())
    );
    // The rollback ended the edit's own transaction: a new statement is
    // its own transaction again.
    assert_eq!(open_tx.as_deref(), Some("t"));
    assert!(nested.is_err(), "{nested:?}");
    assert_eq!(mine.as_deref(), Some("mine"));
}

/// Plan the edit of cell (`row`, `col`) of `select` against `cache` —
/// a schema cache read before the table changed, as pgman's is when a
/// rename happens after connect — and run it under the one-row guard.
async fn edit_cell_with_cache(
    client: &tokio_postgres::Client,
    cache: &pgman::query::schema::SchemaCache,
    select: &str,
    (row, col): (usize, usize),
    new: &str,
) -> Result<(String, pgman::conn::SingleRowUpdate), String> {
    let (grid, origins) = pgman::conn::run_statement_with_origins(client, select)
        .await
        .map_err(|e| e.msg)?;
    let edit = pgman::query::cell_edit::plan_cell_edit(
        cache,
        pgman::app::infer_single_source_table(select).as_ref(),
        &grid.columns,
        &origins,
        &grid.rows[row],
        row,
        col,
    )
    .map_err(|r| r.to_string())?;
    let sql = pgman::query::cell_edit::build_update_sql(&edit, Some(new));
    pgman::conn::run_single_row_update(client, &sql, &edit, false)
        .await
        .map(|done| (sql, done))
        .map_err(|e| e.msg)
}

/// A column renamed after pgman read the schema, and a new one added
/// under its old name: the cache still calls the edited column (attnum
/// 3) `b`, so the UPDATE says `SET b` — which the server now reads as
/// the new column. The write checks the attnum's name inside its own
/// transaction and rolls back instead; neither column changes. Inside
/// the operator's REPEATABLE READ transaction too, whose snapshot
/// predates the rename.
#[tokio::test]
async fn a_cell_edit_after_its_column_was_renamed_and_re_added_writes_nothing() {
    let (client, _tunnel) = writable_client().await;
    let (ddl, _t2) = writable_client().await;
    let t = it_name("ce_ren_col");
    let setup = format!(
        "DROP TABLE IF EXISTS {t}; CREATE TABLE {t} (id int PRIMARY KEY, a text, b text); \
         INSERT INTO {t} VALUES (1, 'a1', 'b1')"
    );
    let rename = format!(
        "ALTER TABLE {t} RENAME COLUMN b TO c; ALTER TABLE {t} ADD COLUMN b text DEFAULT 'new-b'"
    );
    let select = format!("SELECT id, c FROM {t}");
    let both = format!("SELECT c || '/' || b FROM {t}");

    client.batch_execute(&setup).await.expect("create");
    let stale = pgman::query::schema::fetch(&client).await;
    ddl.batch_execute(&rename).await.expect("rename");
    let plain = edit_cell_with_cache(&client, &stale, &select, (0, 1), "X").await;
    let plain_after = scalar(&client, &both).await;
    let open_tx = scalar(&client, "SELECT now() = statement_timestamp()").await;

    client.batch_execute(&setup).await.expect("recreate");
    let stale = pgman::query::schema::fetch(&client).await;
    client
        .batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .await
        .expect("begin");
    // Take the snapshot without touching the table (a lock on it would
    // hold the ALTER back until the transaction ends).
    let _ = scalar(&client, "SELECT 'snapshot'").await;
    ddl.batch_execute(&rename).await.expect("rename");
    let in_rr = edit_cell_with_cache(&client, &stale, &select, (0, 1), "X").await;
    client.batch_execute("ROLLBACK").await.expect("rollback");
    let rr_after = scalar(&client, &both).await;

    // A fresh cache names the column right, and the edit goes through.
    let fresh = pgman::query::schema::fetch(&client).await;
    let ok = edit_cell_with_cache(&client, &fresh, &select, (0, 1), "X").await;
    let ok_after = scalar(&client, &both).await;

    let _ = client.batch_execute(&format!("DROP TABLE {t}")).await;
    let refused = |r: Result<(String, pgman::conn::SingleRowUpdate), String>| {
        let msg = r.expect_err("stale column");
        assert!(
            msg.starts_with("the table changed since pgman read it ('b' is now 'c')"),
            "{msg}"
        );
        assert!(msg.contains("rolled back, nothing changed"), "{msg}");
    };
    refused(plain);
    assert_eq!(plain_after.as_deref(), Some("b1/new-b"));
    assert_eq!(
        open_tx.as_deref(),
        Some("t"),
        "the edit's transaction ended"
    );
    refused(in_rr);
    assert_eq!(rr_after.as_deref(), Some("b1/new-b"));
    let (sql, done) = ok.expect("fresh cache");
    assert!(sql.contains("SET c = 'X'"), "{sql}");
    assert_eq!(done.value.as_deref(), Some("X"));
    assert_eq!(ok_after.as_deref(), Some("X/new-b"));
}

/// The key column renamed and a new one added under its name, holding
/// the other row's key: the stale cache's `WHERE id = '2'` would match
/// exactly one row — the wrong one — and pass the one-row guard. The
/// key's attnum is checked like the edited column's, and nothing
/// changes.
#[tokio::test]
async fn a_cell_edit_after_its_key_was_renamed_and_re_added_writes_nothing() {
    let (client, _tunnel) = writable_client().await;
    let t = it_name("ce_ren_key");
    client
        .batch_execute(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, name text); \
             INSERT INTO {t} VALUES (1, 'ann'), (2, 'bo')"
        ))
        .await
        .expect("create");
    let stale = pgman::query::schema::fetch(&client).await;
    client
        .batch_execute(&format!(
            "ALTER TABLE {t} RENAME COLUMN id TO old_id; ALTER TABLE {t} ADD COLUMN id int; \
             UPDATE {t} SET id = 3 - old_id"
        ))
        .await
        .expect("rename");
    // Row 1 is old_id 2 (`bo`), whose new `id` is 1; `ann` has id 2.
    let refused = edit_cell_with_cache(
        &client,
        &stale,
        &format!("SELECT old_id, name FROM {t} ORDER BY old_id"),
        (1, 1),
        "X",
    )
    .await;
    let after = scalar(
        &client,
        &format!("SELECT string_agg(name, ',' ORDER BY old_id) FROM {t}"),
    )
    .await;
    let _ = client.batch_execute(&format!("DROP TABLE {t}")).await;
    let msg = refused.expect_err("stale key");
    assert!(
        msg.starts_with("the table changed since pgman read it ('id' is now 'old_id')"),
        "{msg}"
    );
    assert_eq!(after.as_deref(), Some("ann,bo"));
}

/// Inside the operator's open transaction a good edit stays theirs to
/// commit or roll back; under `auto_tx` pgman's own transaction is left
/// open for the prompt. Rolled back, neither changed anything.
#[tokio::test]
async fn a_cell_edit_inside_an_open_transaction_is_not_committed() {
    let (client, _tunnel) = writable_client().await;
    let t = it_name("ce_tx");
    client
        .batch_execute(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, name text); INSERT INTO {t} VALUES (1, 'ann')"
        ))
        .await
        .expect("create");
    let select = format!("SELECT * FROM {t}");
    client.batch_execute("BEGIN").await.expect("begin");
    let nested = edit_cell(&client, &select, (0, 1), Some("x"), false).await;
    client.batch_execute("ROLLBACK").await.expect("rollback");
    let after_nested = scalar(&client, &format!("SELECT name FROM {t}")).await;
    let open = edit_cell(&client, &select, (0, 1), Some("y"), true).await;
    let inside = scalar(&client, &format!("SELECT name FROM {t}")).await;
    client.batch_execute("ROLLBACK").await.expect("rollback");
    let after_open = scalar(&client, &format!("SELECT name FROM {t}")).await;
    let _ = client.batch_execute(&format!("DROP TABLE {t}")).await;
    assert_eq!(nested.map(|u| u.tx), Ok(pgman::conn::EditTx::InOperatorTx));
    assert_eq!(after_nested.as_deref(), Some("ann"));
    assert_eq!(open.map(|u| u.tx), Ok(pgman::conn::EditTx::LeftOpen));
    assert_eq!(inside.as_deref(), Some("y"));
    assert_eq!(after_open.as_deref(), Some("ann"));
}

/// A read-only session's edit is refused by the server, and leaves no
/// transaction behind.
#[tokio::test]
async fn a_cell_edit_on_a_read_only_session_is_refused_by_the_server() {
    let (writer, _w) = writable_client().await;
    let t = it_name("ce_ro");
    writer
        .batch_execute(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, name text); INSERT INTO {t} VALUES (1, 'ann')"
        ))
        .await
        .expect("create");
    let (reader, _r) = lib_client().await;
    let refused = edit_cell(
        &reader,
        &format!("SELECT * FROM {t}"),
        (0, 1),
        Some("x"),
        false,
    )
    .await;
    let open_tx = scalar(&reader, "SELECT now() = statement_timestamp()").await;
    let after = scalar(&writer, &format!("SELECT name FROM {t}")).await;
    let _ = writer.batch_execute(&format!("DROP TABLE {t}")).await;
    let msg = refused.expect_err("read-only");
    assert!(msg.contains("read-only transaction"), "{msg}");
    // The library doesn't guess why the session is read-only; the TUI
    // adds the hint for its own session (`conn::ReadOnlyCause`).
    assert!(!msg.contains("hint:"), "{msg}");
    assert_eq!(open_tx.as_deref(), Some("t"));
    assert_eq!(after.as_deref(), Some("ann"));
}

/// A scratch home whose `staging` environment is the compose primary
/// and its standby, as connections.toml entries with the password in
/// `$IT_PW`, and an empty directory for dumps under it.
///
/// A test that dumps the shared `pgman_test` database whole, as a role
/// that can't read every table, races the other tests' tables: dump's
/// pre-flight refuses what the role can't read. Dump a table of the
/// test's own (`-- --table=`), a database of its own, or pass
/// `--skip-unreadable`.
#[cfg(unix)]
fn dump_home(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let home = scratch_home(name, WRITABLE_PROFILE);
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        "[[connections]]\nname = \"local-primary\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\nrole = \"primary\"\n\
         [[connections]]\nname = \"local-replica\"\nurl = \"postgres://pgman_test@127.0.0.1:55433/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\nrole = \"replica\"\n\
         [[connections]]\nname = \"limited\"\nurl = \"postgres://pgman_lim@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_LIM_PW\"\n",
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        "[[environments]]\nname = \"staging\"\nsource = { kind = \"static\", connections = [\"local-primary\", \"local-replica\"] }\n",
    )
    .unwrap();
    let out = home.join("dumps");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    (home, out)
}

/// A new age key in `home`'s pgman config (`pgman key new`), as an
/// environment's `encrypt` value.
#[cfg(unix)]
fn age_key(home: &std::path::Path) -> String {
    let o = pgman_in(home, home, &["key", "new"]);
    let said = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        o.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let public = said
        .lines()
        .find_map(|l| l.trim().strip_prefix("public key "))
        .unwrap_or_else(|| panic!("no public key in {said}"));
    format!("age:{public}")
}

/// `pgman <args>` from `cwd` with `home`, the password in `$IT_PW`, and
/// misleading libpq variables pgman must not pass on.
#[cfg(unix)]
fn pgman_in(home: &std::path::Path, cwd: &std::path::Path, args: &[&str]) -> std::process::Output {
    pgman_in_env(home, cwd, &[], args)
}

/// [`pgman_in`] with more environment variables.
#[cfg(unix)]
fn pgman_in_env(
    home: &std::path::Path,
    cwd: &std::path::Path,
    vars: &[(&str, &str)],
    args: &[&str],
) -> std::process::Output {
    pgman()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("IT_PW", "pgman_test")
        .env("IT_LIM_PW", "pgman_lim")
        .env("PGPASSWORD", "not-the-password")
        .env("PGHOST", "nowhere.invalid")
        .env("PGDATABASE", "nope")
        .envs(vars.iter().copied())
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("spawn pgman")
}

/// Whether the local PostgreSQL client tools are there. In CI they must
/// be: a runner image without them would otherwise skip every dump and
/// restore test and stay green.
/// A role every test can use, made once however many ask at the same
/// moment: `IF NOT EXISTS` races (two sessions both see it missing, and
/// one fails on the catalog's unique index), so this process makes it
/// under a lock, and a parallel run's copy made first is fine.
fn shared_role(name: &str, password: &str) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _held = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let c = raw("pgman_test").await;
        let exists: bool = c
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)",
                &[&name],
            )
            .await
            .unwrap()
            .get(0);
        if exists {
            return;
        }
        if let Err(e) = c
            .batch_execute(&format!("CREATE ROLE {name} LOGIN PASSWORD '{password}'"))
            .await
        {
            let code = e.code().map(|c| c.code().to_string());
            assert!(
                matches!(code.as_deref(), Some("23505" | "42710")),
                "creating role {name}: {e}"
            );
        }
    });
}

fn have_pg_dump() -> bool {
    let found = pgman::pgtool::find_tool("pg_dump", None).is_ok();
    assert!(
        found || std::env::var_os("CI").is_none(),
        "CI must have pg_dump: the dump and restore tests would be skipped"
    );
    found
}

/// A dump of an environment comes from its replica, says so, is private
/// to its owner, goes to pgman's dump directory when no FILE is given,
/// and gets a `-latest` link; pg_restore reads it.
#[cfg(unix)]
#[test]
fn a_dump_comes_from_the_replica_and_is_private() {
    use std::os::unix::fs::PermissionsExt;
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out) = dump_home("dump-replica");
    // One table of this test's own: a whole-database dump on the standby
    // races the other tests' DDL replaying there (a recovery conflict,
    // which a_deadlock_on_a_replica_is_a_recovery_conflict_too covers).
    let t = it_name("dump_rep");
    on("pgman_test", &format!("DROP TABLE IF EXISTS {t}")).unwrap();
    on("pgman_test", &format!("CREATE TABLE {t} (id int)")).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let started = std::time::Instant::now();
    while rt.block_on(async {
        let (c, conn) = tokio_postgres::connect(STANDBY_DSN, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(conn);
        c.query(
            &format!("SELECT 1 FROM pg_class WHERE relname = '{t}'"),
            &[],
        )
        .await
        .unwrap()
        .is_empty()
    }) {
        assert!(started.elapsed().as_secs() < 30, "never replicated");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // The other tests' DDL on the primary can cancel a read on the
    // standby (a recovery conflict); pgman says so and to try again,
    // which is what this does.
    let mut tries = 0;
    let o = loop {
        let o = pgman_in(
            &home,
            &out,
            &["dump", "staging", "--", &format!("--table={t}")],
        );
        tries += 1;
        let conflict =
            String::from_utf8_lossy(&o.stderr).contains("the replica cancelled the dump");
        if !conflict || tries == 5 {
            break o;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    let (stdout, stderr) = (
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr),
    );
    assert!(o.status.success(), "{stdout}\n{stderr}");
    assert!(
        stderr.contains("on local-replica (replica of local-primary)"),
        "{stderr}"
    );
    assert!(stderr.contains("(standby)"), "{stderr}");
    // With no FILE: pgman's own directory, readable by its owner alone.
    let dir = home.join(".local/share/pgman/dumps");
    let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let dump = files
        .iter()
        .find(|f| f.starts_with("staging-pgman_test-2") && f.ends_with(".dump"))
        .unwrap_or_else(|| panic!("{files:?}"));
    assert_eq!(
        files.len(),
        2,
        "the dump and its link, no partial: {files:?}"
    );
    let link = dir.join("staging-pgman_test-latest.dump");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        std::path::PathBuf::from(dump)
    );
    let mode = std::fs::metadata(dir.join(dump))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    let tool = pgman::pgtool::find_tool("pg_restore", None).unwrap();
    let list = Command::new(tool).arg("-l").arg(&link).output().unwrap();
    assert!(list.status.success());
    assert!(String::from_utf8_lossy(&list.stdout).contains("dbname: pgman_test"));

    let o = pgman_in(
        &home,
        &out,
        &[
            "dump",
            "staging",
            "--primary",
            "p.sql",
            "--format",
            "plain",
            "--",
            "--schema-only",
            &format!("--table={t}"),
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{stderr}");
    assert!(stderr.contains("on local-primary (primary)"), "{stderr}");
    let sql = std::fs::read_to_string(out.join("p.sql")).unwrap();
    assert!(
        sql.contains(&format!("CREATE TABLE public.{t}")) && !sql.contains("COPY "),
        "schema only"
    );
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// A dump that fails leaves the file it would have replaced as it was,
/// and nothing of its own; a permission failure names the user.
#[cfg(unix)]
#[test]
fn a_failed_dump_never_replaces_the_file() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out) = dump_home("dump-fail");
    let t = it_name("dump_secret");
    shared_role("pgman_lim", "pgman_lim");
    for sql in [
        format!("CREATE TABLE IF NOT EXISTS {t} (id int)"),
        format!("REVOKE ALL ON {t} FROM PUBLIC"),
    ] {
        let o = batch_with_home(&home, &["--yes", "--sql", &sql]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    std::fs::write(out.join("good.dump"), "the good one").unwrap();
    let o = pgman_in(
        &home,
        &out,
        &[
            "dump",
            "limited",
            "good.dump",
            "--",
            &format!("--table={t}"),
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "{stderr}");
    assert!(stderr.contains("permission denied"), "{stderr}");
    assert!(stderr.contains("(pgman_lim)"), "{stderr}");
    assert!(stderr.contains("good.dump is as it was"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(out.join("good.dump")).unwrap(),
        "the good one"
    );
    assert_eq!(
        std::fs::read_dir(&out).unwrap().count(),
        1,
        "no partial left"
    );
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        raw("pgman_test")
            .await
            .batch_execute(&format!("DROP TABLE {t}"))
            .await
            .unwrap()
    });
}

/// A fake `pg_dump` in a directory for `--pg-bin`: `--version` prints
/// `version`; a dump records its arguments and the libpq variables it
/// was given, then runs `then` (shell).
#[cfg(unix)]
fn fake_pg_dump(home: &std::path::Path, version: &str, then: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = home.join("fake-pg-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = bin.join("pg_dump");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'pg_dump (PostgreSQL) {version}'; exit 0; fi\n\
             printf '%s\\n' \"$@\" > '{home}/argv'\nenv | grep '^PG' > '{home}/pgenv'\n{then}\n",
            home = home.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// The password reaches pg_dump only in its environment, the operator's
/// own libpq variables don't, and its command line carries neither.
#[cfg(unix)]
#[test]
fn the_password_goes_only_into_pg_dumps_environment() {
    let (home, out) = dump_home("dump-argv");
    shared_role("pgman_dumper", "Dumper-S3cret-pw");
    let mut conns = std::fs::read_to_string(home.join(".config/pgman/connections.toml")).unwrap();
    conns.push_str(
        "[[connections]]\nname = \"dumper\"\nurl = \"postgres://pgman_dumper@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_DUMPER_PW\"\n",
    );
    std::fs::write(home.join(".config/pgman/connections.toml"), conns).unwrap();
    let bin = fake_pg_dump(
        &home,
        "18.4",
        // A file format comes back on stdout, into the file pgman made.
        "echo dumped",
    );
    let o = pgman_in_env(
        &home,
        &out,
        &[("IT_DUMPER_PW", "Dumper-S3cret-pw")],
        &[
            "dump",
            "dumper",
            "x.dump",
            "--pg-bin",
            bin.to_str().unwrap(),
            // Other tests' tables in the shared database, which this
            // role can't read: not what this test is about.
            "--skip-unreadable",
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let argv = std::fs::read_to_string(home.join("argv")).unwrap();
    let pgenv = std::fs::read_to_string(home.join("pgenv")).unwrap();
    assert!(!argv.contains("Dumper-S3cret-pw"), "{argv}");
    assert!(argv.contains("host='127.0.0.1' port='55432'"), "{argv}");
    assert!(argv.contains("user='pgman_dumper'"), "{argv}");
    assert!(argv.contains("--no-password"), "{argv}");
    assert_eq!(pgenv.trim(), "PGPASSWORD=Dumper-S3cret-pw", "{pgenv}");
    assert_eq!(
        std::fs::read_to_string(out.join("x.dump")).unwrap().trim(),
        "dumped"
    );
}

/// An older pg_dump than the server is refused before it runs.
#[cfg(unix)]
#[test]
fn an_older_pg_dump_is_refused_before_it_runs() {
    let (home, out) = dump_home("dump-old");
    let bin = fake_pg_dump(&home, "15.4", "exit 0");
    let _ = std::fs::remove_file(home.join("argv"));
    let o = pgman_in(
        &home,
        &out,
        &["dump", "staging", "--pg-bin", bin.to_str().unwrap()],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(
        stderr.contains("your pg_dump is version 15, older than the server's 16"),
        "{stderr}"
    );
    assert!(!home.join("argv").exists(), "pg_dump never ran a dump");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
}

/// A replica cancelling the dump is named as that, with what to do.
#[cfg(unix)]
#[test]
fn a_recovery_conflict_is_explained() {
    let (home, out) = dump_home("dump-conflict");
    let bin = fake_pg_dump(
        &home,
        "18.4",
        "echo 'pg_dump: error: Dumping the contents of table \"events\" failed: PQgetResult() failed.' >&2\n\
         echo 'pg_dump: detail: Error message from server: ERROR:  canceling statement due to conflict with recovery' >&2\nexit 1",
    );
    let o = pgman_in(
        &home,
        &out,
        &["dump", "staging", "--pg-bin", bin.to_str().unwrap()],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(
        stderr.contains("the replica cancelled the dump"),
        "{stderr}"
    );
    assert!(stderr.contains("--primary"), "{stderr}");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "nothing left");
}

/// [`dump_home`] with a `local` connection to the compose primary, a
/// protected environment over it, and a fresh custom-format dump of a
/// table of `rows` rows in `dump.dump`. Returns the table's name too.
#[cfg(unix)]
fn restore_home(name: &str, rows: i32) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let (home, out) = dump_home(name);
    let mut conns = std::fs::read_to_string(home.join(".config/pgman/connections.toml")).unwrap();
    conns.push_str(
        "[[connections]]\nname = \"local\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n\
         [[connections]]\nname = \"live-db\"\nurl = \"postgres://pgman_test@live.pgman-test.invalid:5432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n",
    );
    std::fs::write(home.join(".config/pgman/connections.toml"), conns).unwrap();
    let mut envs = std::fs::read_to_string(home.join(".config/pgman/environments.toml")).unwrap();
    envs.push_str(
        "[[environments]]\nname = \"live\"\nprotected = true\nsource = { kind = \"static\", connections = [\"live-db\"] }\n",
    );
    std::fs::write(home.join(".config/pgman/environments.toml"), envs).unwrap();
    let t = it_name(&format!("{name}_src").replace('-', "_"));
    let sql = |q: String| {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(async { raw("pgman_test").await.batch_execute(&q).await })
            .unwrap()
    };
    sql(format!(
        "DROP TABLE IF EXISTS {t}; CREATE TABLE {t} (id int PRIMARY KEY); \
         INSERT INTO {t} SELECT generate_series(1, {rows})"
    ));
    let o = pgman_in(
        &home,
        &out,
        &["dump", "local", "dump.dump", "--", &format!("--table={t}")],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    sql(format!("DROP TABLE {t}"));
    (home, out, t)
}

/// `SELECT count(*) FROM t` in database `db`, or the error.
fn count_in(db: &str, t: &str) -> Result<i64, String> {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let c = raw(db).await;
        c.query_one(&format!("SELECT count(*) FROM {t}"), &[])
            .await
            .map(|r| r.get(0))
            .map_err(|e| e.to_string())
    })
}

/// A restore goes into a database of another name, `--create` makes it
/// and refuses one that exists, and `--clean` replaces what is there.
#[cfg(unix)]
#[test]
fn a_restore_goes_into_another_name_and_clean_replaces_it() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out, t) = restore_home("restore-as", 25);
    let db = it_name("restored");
    let o = pgman_in(
        &home,
        &out,
        &[
            "restore",
            "dump.dump",
            "local",
            "--as",
            &db,
            "--create",
            "--yes",
        ],
    );
    let (stdout, stderr) = (
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr),
    );
    assert!(o.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains(&format!("restored into {db} on 127.0.0.1:55432")),
        "{stdout}"
    );
    assert_eq!(count_in(&db, &t), Ok(25));
    assert!(
        stdout.contains(
            "note: owners and grants were left out: everything restored belongs to pgman_test,"
        ),
        "{stdout}"
    );

    // Into the existing database as it is: its table is already there.
    let o = pgman_in(
        &home,
        &out,
        &["restore", "dump.dump", "local", "--as", &db, "--yes"],
    );
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert_eq!(
        o.status.code(),
        Some(1),
        "an incomplete restore exits 1: {stdout}"
    );
    assert!(
        stdout.contains("error(s) pg_restore went past") && stdout.contains("already exists"),
        "{stdout}"
    );

    let o = pgman_in(
        &home,
        &out,
        &[
            "restore",
            "dump.dump",
            "local",
            "--as",
            &db,
            "--create",
            "--yes",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(
        stderr.contains("already exists; --clean replaces it"),
        "{stderr}"
    );

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        raw(&db)
            .await
            .batch_execute(&format!(
                "INSERT INTO {t} VALUES (1000); CREATE TABLE {t}_extra (x int)"
            ))
            .await
            .unwrap();
    });
    assert_eq!(count_in(&db, &t), Ok(26));
    let o = pgman_in(
        &home,
        &out,
        &[
            "restore",
            "dump.dump",
            "local",
            "--as",
            &db,
            "--clean",
            "--yes",
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(count_in(&db, &t), Ok(25), "replaced, not merged");
    // Parallel and verbose: each worker prints a newer pg_dump's harmless
    // SET, and progress pushes errors out of the tail; neither is a
    // failure (it panicked, and exited 1).
    for extra in [&["--jobs", "2"][..], &["--verbose"]] {
        let mut a = vec![
            "restore",
            "dump.dump",
            "local",
            "--as",
            db.as_str(),
            "--clean",
            "--yes",
        ];
        a.extend_from_slice(extra);
        let o = pgman_in(&home, &out, &a);
        let stdout = String::from_utf8_lossy(&o.stdout);
        assert_eq!(
            o.status.code(),
            Some(0),
            "{extra:?}: {stdout}\n{}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(!stdout.contains("error(s)"), "{extra:?}: {stdout}");
        assert_eq!(count_in(&db, &t), Ok(25));
    }
    assert!(
        count_in(&db, &format!("{t}_extra")).is_err(),
        "the old database is gone"
    );
    assert_eq!(
        count_in("pgman_test", &t).map_err(|_| ()),
        Err(()),
        "the source table was dropped; nothing restored there"
    );
}

/// Another session on the database stops a restore, by pid; with
/// `--terminate` it is ended and the restore goes on.
#[cfg(unix)]
#[test]
fn a_restore_refuses_while_another_session_is_connected() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out, t) = restore_home("restore-busy", 3);
    let db = it_name("busy");
    let o = pgman_in(
        &home,
        &out,
        &[
            "restore",
            "dump.dump",
            "local",
            "--as",
            &db,
            "--create",
            "--yes",
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (other, pid) = rt.block_on(async {
        let c = raw(&db).await;
        let pid: i32 = c
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        (c, pid)
    });
    let o = pgman_in(
        &home,
        &out,
        &[
            "restore",
            "dump.dump",
            "local",
            "--as",
            &db,
            "--clean",
            "--yes",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(
        stderr.contains(&format!("1 other session(s) connected to {db}: pid {pid}")),
        "{stderr}"
    );
    assert!(stderr.contains("--terminate"), "{stderr}");
    assert_eq!(count_in(&db, &t), Ok(3), "untouched");

    let o = pgman_in(
        &home,
        &out,
        &[
            "restore",
            "dump.dump",
            "local",
            "--as",
            &db,
            "--clean",
            "--terminate",
            "--yes",
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let gone = rt.block_on(async { other.query_one("SELECT 1", &[]).await.is_err() });
    assert!(gone, "the other session was ended");
    assert_eq!(count_in(&db, &t), Ok(3));
}

/// A protected target and one off this machine are refused before
/// anything is connected to; so is a plain SQL file, and a restore that
/// would ask with no terminal to ask on.
#[cfg(unix)]
#[test]
fn a_protected_remote_or_unconfirmed_restore_is_refused() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out, _t) = restore_home("restore-refuse", 1);
    let db = it_name("refused");
    let o = pgman_in(
        &home,
        &out,
        &[
            "restore",
            "dump.dump",
            "live",
            "--as",
            &db,
            "--create",
            "--yes",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(stderr.contains("live is protected"), "{stderr}");
    let o = pgman_in(
        &home,
        &out,
        &[
            "restore",
            "dump.dump",
            "live-db",
            "--as",
            &db,
            "--create",
            "--yes",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        stderr.contains("live-db is protected"),
        "by its environment: {stderr}"
    );
    let o = pgman_in(
        &home,
        &out,
        &[
            "restore",
            "dump.dump",
            "postgres://pgman_test@10.0.1.23/ledger",
            "--create",
            "--yes",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        stderr.contains("isn't on this machine (10.0.1.23:5432)"),
        "{stderr}"
    );
    std::fs::write(
        out.join("plain.sql"),
        "--\n-- PostgreSQL database dump\n--\n\nSELECT 1;\n",
    )
    .unwrap();
    let o = pgman_in(
        &home,
        &out,
        &[
            "restore",
            "plain.sql",
            "local",
            "--as",
            &db,
            "--create",
            "--yes",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("with psql yourself"), "{stderr}");
    let o = pgman_in(
        &home,
        &out,
        &["restore", "dump.dump", "local", "--as", &db, "--create"],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("pass --yes"), "{stderr}");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let exists: bool = rt.block_on(async {
        raw("pgman_test")
            .await
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)",
                &[&db],
            )
            .await
            .unwrap()
            .get(0)
    });
    assert!(!exists, "nothing was created");
}

/// `pgman run`'s scratch home: [`restore_home`]'s connections, a
/// writable profile, and an empty working directory. Returns the home
/// and that directory.
#[cfg(unix)]
fn run_home(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let (home, out) = dump_home(name);
    let mut conns = std::fs::read_to_string(home.join(".config/pgman/connections.toml")).unwrap();
    conns.push_str(
        "[[connections]]\nname = \"local\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n\
         [[connections]]\nname = \"live-db\"\nurl = \"postgres://pgman_test@live.pgman-test.invalid:5432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n",
    );
    std::fs::write(home.join(".config/pgman/connections.toml"), conns).unwrap();
    let mut envs = std::fs::read_to_string(home.join(".config/pgman/environments.toml")).unwrap();
    envs.push_str(
        "[[environments]]\nname = \"live\"\nprotected = true\nsource = { kind = \"static\", connections = [\"live-db\"] }\n",
    );
    std::fs::write(home.join(".config/pgman/environments.toml"), envs).unwrap();
    (home, out)
}

/// `q` on database `db` of the compose server, through a raw client.
fn on(db: &str, q: &str) -> Result<Vec<tokio_postgres::Row>, String> {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async { raw(db).await.query(q, &[]).await.map_err(|e| e.to_string()) })
}

/// A script's own transactions commit as they say, a `\c` moves it to
/// another database on the server, and a failure stops it: what ran
/// outside a transaction or reached COMMIT stays, the open transaction
/// rolls back, the rest never runs.
#[cfg(unix)]
#[test]
fn a_script_runs_its_own_transactions_and_says_what_stayed() {
    let (home, out) = run_home("run-tx");
    let (t, logdb) = (it_name("run_t"), it_name("runlog"));
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let c = raw("pgman_test").await;
        c.batch_execute(&format!("DROP TABLE IF EXISTS {t}"))
            .await
            .unwrap();
        let _ = c.batch_execute(&format!("CREATE DATABASE {logdb}")).await;
    });
    std::fs::write(
        out.join("one.sql"),
        format!(
            "CREATE TABLE {t} (id int PRIMARY KEY);\nBEGIN;\nINSERT INTO {t} VALUES (1);\nINSERT INTO {t} VALUES (2);\nCOMMIT;\n\
             \\c {logdb}\nCREATE TABLE IF NOT EXISTS events (msg text);\nINSERT INTO events VALUES ('ran');\n"
        ),
    )
    .unwrap();
    let o = pgman_in(&home, &out, &["run", "local", "one.sql", "--yes"]);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr),
    );
    assert!(o.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains(&format!("5 on pgman_test, 2 on {logdb}")),
        "{stdout}"
    );
    assert_eq!(on(&logdb, "SELECT msg FROM events").unwrap().len(), 1);
    assert!(stdout.contains("1 transaction(s) committed"), "{stdout}");

    std::fs::write(
        out.join("rolled.sql"),
        format!("BEGIN;\nINSERT INTO {t} VALUES (10);\nROLLBACK;\nBEGIN;\nINSERT INTO {t} VALUES (11);\nCOMMIT;\n"),
    )
    .unwrap();
    let o = pgman_in(&home, &out, &["run", "local", "rolled.sql", "--yes"]);
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(
        stdout.contains("1 transaction(s) committed"),
        "a rolled-back one isn't: {stdout}"
    );
    let _ = on("pgman_test", &format!("DELETE FROM {t} WHERE id = 11"));

    std::fs::write(
        out.join("two.sql"),
        format!(
            "INSERT INTO {t} VALUES (3);\nBEGIN;\nINSERT INTO {t} VALUES (4);\nINSERT INTO {t} VALUES (1);\nCOMMIT;\nINSERT INTO {t} VALUES (5);\n"
        ),
    )
    .unwrap();
    let o = pgman_in(&home, &out, &["run", "local", "two.sql", "--yes"]);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(
        stderr.contains("statement 4 of 6 failed on pgman_test: duplicate key"),
        "{stderr}"
    );
    assert!(stderr.contains("committed: 1 statement(s)"), "{stderr}");
    assert!(
        stderr.contains("begun at statement 2 (1 statement(s) in it undone)"),
        "{stderr}"
    );
    assert!(stderr.contains("not run: the last 2"), "{stderr}");
    let ids: Vec<i32> = on("pgman_test", &format!("SELECT id FROM {t} ORDER BY id"))
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(
        ids,
        vec![1, 2, 3],
        "3 committed as it ran, 4 rolled back, 5 never ran"
    );
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// Refused before anything runs: a protected target with --yes (or no
/// terminal to type its name on), a database safety.toml keeps
/// read-only, a statement a guard blocks, and a transaction left open.
#[cfg(unix)]
#[test]
fn a_script_is_refused_before_it_runs_anything() {
    let (home, out) = run_home("run-refuse");
    let t = it_name("run_refuse");
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {t}"));
    let refused = |file: &str, sql: String, args: &[&str]| {
        std::fs::write(out.join(file), sql).unwrap();
        let mut a = vec!["run"];
        a.extend_from_slice(args);
        let o = pgman_in(&home, &out, &a);
        assert!(!o.status.success());
        String::from_utf8_lossy(&o.stderr).into_owned()
    };
    let create = format!("CREATE TABLE {t} (id int);\n");
    let e = refused("p.sql", create.clone(), &["live", "p.sql", "--yes"]);
    assert!(
        e.contains("live is protected") && e.contains("--yes doesn't answer"),
        "{e}"
    );
    let e = refused(
        "p.sql",
        create.clone(),
        &["live/live-db/pgman_test", "p.sql"],
    );
    assert!(
        e.contains("is protected") && e.contains("stdin isn't a terminal"),
        "{e}"
    );
    // Named by the connection alone, live's safety.toml entries wouldn't
    // apply: it is named through the environment, as for pgman execute.
    let e = refused("p.sql", create.clone(), &["live-db", "p.sql", "--yes"]);
    assert!(
        e.contains("live-db is a server of live") && e.contains("live/live-db/<database>"),
        "{e}"
    );
    // The same server by URL, however spelled, is just as protected.
    let e = refused(
        "p.sql",
        create.clone(),
        &[
            "postgres://pgman_test:pgman_test@LIVE.pgman-test.invalid:5432/pgman_test?sslmode=disable",
            "p.sql",
            "--yes",
        ],
    );
    assert!(e.contains("is protected"), "a URL to live's server: {e}");
    let e = refused(
        "b.sql",
        format!("{create}DROP TABLE pgman_test_other;\n"),
        &["local", "b.sql", "--yes"],
    );
    // A blocking guard is lifted only on the typed name, never by --yes.
    assert!(
        e.contains("DROP on pgman_test, blocked by safety.toml")
            && e.contains("which --yes doesn't answer"),
        "{e}"
    );
    let e = refused(
        "o.sql",
        format!("{create}BEGIN;\nINSERT INTO {t} VALUES (1);\n"),
        &["local", "o.sql", "--yes"],
    );
    assert!(e.contains("ends inside the transaction"), "{e}");
    std::fs::remove_file(home.join(".config/pgman/safety.toml")).unwrap();
    let e = refused("p.sql", create.clone(), &["local", "p.sql", "--yes"]);
    assert!(
        e.contains(
            "needs safety.toml lifted for this run (pgman_test is read-only in safety.toml)"
        ) && e.contains("typing local, which --yes doesn't answer"),
        "{e}"
    );
    let e = refused("p.sql", create, &["local", "p.sql"]);
    assert!(e.contains("stdin isn't a terminal"), "{e}");
    std::fs::write(home.join(".config/pgman/safety.toml"), WRITABLE_PROFILE).unwrap();
    let e = refused(
        "s.sql",
        "SELECT 1;\n".into(),
        &[STANDBY_DSN, "s.sql", "--yes"],
    );
    assert!(
        e.contains("is a standby; a script runs on a primary"),
        "{e}"
    );
    assert!(
        on("pgman_test", &format!("SELECT 1 FROM {t}")).is_err(),
        "nothing ran"
    );
}

/// What the server says while a script runs (a DO block's RAISE
/// NOTICE) goes to stderr with the statement it came during.
#[cfg(unix)]
#[test]
fn a_scripts_notices_are_printed_with_their_statement() {
    let (home, out) = run_home("run-notice");
    std::fs::write(
        out.join("n.sql"),
        "SELECT 1;\nDO $$ BEGIN RAISE NOTICE 'checked % rows', 3; END $$;\n",
    )
    .unwrap();
    let o = pgman_in(&home, &out, &["run", "local", "n.sql", "--yes"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{err}");
    assert!(
        err.contains("NOTICE: checked 3 rows\n  during: DO $$ BEGIN RAISE NOTICE"),
        "{err}"
    );
}

/// Ctrl-C during a statement cancels it on the server and rolls back
/// the open transaction.
#[cfg(unix)]
#[test]
fn ctrl_c_cancels_a_script_and_rolls_back_its_transaction() {
    let (home, out) = run_home("run-cancel");
    let t = it_name("run_cancel");
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {t}"));
    on("pgman_test", &format!("CREATE TABLE {t} (id int)")).unwrap();
    std::fs::write(
        out.join("slow.sql"),
        format!("BEGIN;\nINSERT INTO {t} VALUES (1);\nSELECT pg_sleep(30);\nCOMMIT;\n"),
    )
    .unwrap();
    let child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("IT_PW", "pgman_test")
        .current_dir(&out)
        .args(["run", "local", "slow.sql", "--yes"])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Wait for the sleep to be running on the server.
    let started = std::time::Instant::now();
    loop {
        let busy = on(
            "pgman_test",
            "SELECT 1 FROM pg_stat_activity WHERE query LIKE 'SELECT pg_sleep(30)%' AND state = 'active'",
        )
        .unwrap();
        if !busy.is_empty() {
            break;
        }
        assert!(
            started.elapsed().as_secs() < 15,
            "the script never reached its sleep"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let killed = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let o = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(
        started.elapsed().as_secs() < 25,
        "cancelled, not waited out"
    );
    assert!(
        stderr.contains("statement 3 of 4 failed") && stderr.contains("cancel"),
        "{stderr}"
    );
    assert!(
        stderr.contains("rolled back: the transaction begun at statement 1"),
        "{stderr}"
    );
    assert_eq!(
        on("pgman_test", &format!("SELECT 1 FROM {t}"))
            .unwrap()
            .len(),
        0
    );
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// `pgman apply` plans and applies an environment's pending patches,
/// stops before one that can't run in a transaction, and plans that one
/// only with --outside — which, like a protected environment, takes the
/// typed name, so --yes and a missing terminal are refused.
#[cfg(unix)]
#[test]
fn pgman_apply_applies_patches_and_outside_needs_the_typed_name() {
    let (home, out) = run_home("apply-cli");
    let (vt, tbl) = (it_name("ac_v"), it_name("ac_t"));
    let dir = home.join("patches");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("002-col.sql"),
        format!("INSERT INTO {vt} (id) VALUES (2);\nALTER TABLE {tbl} ADD COLUMN c int;\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("003-index.sql"),
        format!(
            "INSERT INTO {vt} (id) VALUES (3);\nCREATE INDEX CONCURRENTLY {tbl}_c ON {tbl} (c);\n"
        ),
    )
    .unwrap();
    let mut envs = std::fs::read_to_string(home.join(".config/pgman/environments.toml")).unwrap();
    envs.push_str(&format!(
        "[[environments]]\nname = \"patchenv\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
         version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
        dir.display()
    ));
    std::fs::write(home.join(".config/pgman/environments.toml"), envs).unwrap();
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {vt}"));
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {tbl}"));
    on("pgman_test", &format!("CREATE TABLE {vt} (id int)")).unwrap();
    on("pgman_test", &format!("INSERT INTO {vt} VALUES (1)")).unwrap();
    on("pgman_test", &format!("CREATE TABLE {tbl} (id int)")).unwrap();
    let recorded = || -> Vec<i32> {
        on("pgman_test", &format!("SELECT id FROM {vt} ORDER BY id"))
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    };

    // At a ref: the commit's files only (003 isn't committed), and the
    // plan says where they came from.
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.test")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if git(&["init", "-q"]) {
        assert!(git(&["add", "002-col.sql"]) && git(&["commit", "-q", "-m", "two"]));
        let o = pgman_in(
            &home,
            &out,
            &["apply", "patchenv", "--ref", "HEAD", "--dry-run", "--yes"],
        );
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(
            stderr.contains(&format!(
                "1 pending patch(es) from {} at HEAD (",
                dir.display()
            )) && !stderr.contains("003-index.sql"),
            "{stderr}"
        );
        assert!(o.status.success(), "{stderr}");
        assert_eq!(recorded(), vec![1], "a dry run keeps nothing");
    }

    let o = pgman_in(&home, &out, &["apply", "patchenv", "--dry-run", "--yes"]);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr),
    );
    assert!(
        stderr.contains("1 pending patch(es)") && stderr.contains("stops before 003-index.sql"),
        "{stderr}"
    );
    assert!(stderr.contains("(--outside plans it)"), "{stderr}");
    assert!(stdout.starts_with("dry run: ran 1 patch(es)"), "{stdout}");
    assert_eq!(recorded(), vec![1], "a dry run keeps nothing");

    let o = pgman_in(&home, &out, &["apply", "patchenv", "--yes"]);
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(
        !o.status.success(),
        "stopped before a patch: not all applied"
    );
    assert!(
        stdout.starts_with("applied 1 patch(es) · recorded up to 2 now"),
        "{stdout}"
    );
    assert_eq!(recorded(), vec![1, 2]);

    let o = pgman_in(&home, &out, &["apply", "patchenv", "--outside", "--yes"]);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("runs a patch outside a transaction: it is confirmed by typing its name, which --yes doesn't answer"), "{stderr}");
    let o = pgman_in(&home, &out, &["apply", "patchenv", "--outside"]);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        stderr.contains("confirmed by typing its name, and stdin isn't a terminal"),
        "{stderr}"
    );
    assert_eq!(recorded(), vec![1, 2], "neither ran");

    let o = pgman_in(&home, &out, &["apply", "local", "--yes"]);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        stderr.contains("isn't an environment's database"),
        "{stderr}"
    );
    let _ = on("pgman_test", &format!("DROP TABLE {vt}"));
    let _ = on("pgman_test", &format!("DROP TABLE {tbl}"));
}

/// safety.toml's `ENV/DATABASE` entries open a database for patching in
/// one environment only, and a plan lists every blocked statement — in
/// the patch it stops at and in each pending one after it.
#[cfg(unix)]
#[test]
fn pgman_apply_takes_environment_keys_and_lists_every_blocked_statement() {
    let (home, out) = run_home("apply-keys");
    let (vt, tbl) = (it_name("ak_v"), it_name("ak_t"));
    let dir = home.join("patches");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("002-col.sql"),
        format!("INSERT INTO {vt} (id) VALUES (2);\nALTER TABLE {tbl} ADD COLUMN c int;\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("003-drop.sql"),
        format!("INSERT INTO {vt} (id) VALUES (3);\n-- gone\nDROP TABLE {tbl};\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("004-purge.sql"),
        format!("INSERT INTO {vt} (id) VALUES (4);\nDELETE FROM {tbl};\n"),
    )
    .unwrap();
    let mut envs = std::fs::read_to_string(home.join(".config/pgman/environments.toml")).unwrap();
    for name in ["keyenv", "otherenv"] {
        envs.push_str(&format!(
            "[[environments]]\nname = \"{name}\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n\
             version_table = {{ table = \"{vt}\", column = \"id\", patches = \"{}\" }}\n",
            dir.display()
        ));
    }
    std::fs::write(home.join(".config/pgman/environments.toml"), envs).unwrap();
    // Read-only everywhere but keyenv's pgman_test.
    std::fs::write(
        home.join(".config/pgman/safety.toml"),
        "[default]\nread_only = true\n[databases.\"keyenv/pgman_test\"]\nread_only = false\n",
    )
    .unwrap();
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {vt}"));
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {tbl}"));
    on("pgman_test", &format!("CREATE TABLE {vt} (id int)")).unwrap();
    on("pgman_test", &format!("INSERT INTO {vt} VALUES (1)")).unwrap();
    on("pgman_test", &format!("CREATE TABLE {tbl} (id int)")).unwrap();

    let o = pgman_in(&home, &out, &["apply", "otherenv", "--dry-run", "--yes"]);
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(!o.status.success());
    assert!(
        stdout.contains("add [databases.\"otherenv/pgman_test\"] with read_only = false"),
        "{stdout}"
    );
    assert!(
        stdout.contains("opens 'pgman_test' in otherenv alone"),
        "{stdout}"
    );

    let o = pgman_in(&home, &out, &["apply", "keyenv", "--dry-run", "--yes"]);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr),
    );
    assert!(
        stderr.contains("1 pending patch(es)")
            && stderr.contains(&format!(
                "stops before 003-drop.sql: blocked by safety: DROP at line 3 (DROP TABLE {tbl})"
            )),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "also blocked, in a later patch: 004-purge.sql: DELETE without WHERE at line 2 \
             (DELETE FROM {tbl})"
        )),
        "{stderr}"
    );
    assert!(stdout.starts_with("dry run: ran 1 patch(es)"), "{stdout}");

    // 003 allows its own DROP: planned and named, and --yes doesn't
    // confirm it.
    std::fs::write(
        dir.join("003-drop.sql"),
        format!("INSERT INTO {vt} (id) VALUES (3);\n-- pgman: allow drop\nDROP TABLE {tbl};\n"),
    )
    .unwrap();
    let o = pgman_in(&home, &out, &["apply", "keyenv", "--dry-run", "--yes"]);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(
        stderr.contains("2 pending patch(es)")
            && stderr.contains(&format!(
                "ALLOWS ITSELF past a block guard: DROP at line 3 (DROP TABLE {tbl})"
            ))
            && stderr.contains("stops before 004-purge.sql"),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "keyenv runs statements its guards block, which their patches allow: it is confirmed \
             by typing its name, which --yes doesn't answer"
        ),
        "{stderr}"
    );
    assert_eq!(
        on("pgman_test", &format!("SELECT id FROM {vt}"))
            .unwrap()
            .len(),
        1,
        "nothing ran"
    );
    let _ = on("pgman_test", &format!("DROP TABLE {vt}"));
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {tbl}"));
}

/// MCP's `dump` and `restore`, through a real server and an operator
/// answering its elicitations: each runs only once confirmed, a
/// protected environment is dumped schema only with the operator's
/// reason (never the agent's), a replaced database takes a typed name, a
/// decline is final, a path out of the working directory and a
/// protected restore target are refused without asking, and every dump
/// and restore is journaled.
#[cfg(unix)]
#[test]
fn mcp_dump_and_restore_run_only_once_the_operator_confirms() {
    use std::io::{BufRead, Write};
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out) = run_home("mcp-dump");
    let (src, copy) = (it_name("mcpsrc"), it_name("mcpcopy"));
    // "prod" in the name: a protected database.
    let prod = it_name("mcpprod");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let c = raw("pgman_test").await;
        let _ = c
            .batch_execute(&format!("DROP DATABASE IF EXISTS {src}"))
            .await;
        let _ = c
            .batch_execute(&format!("DROP DATABASE IF EXISTS {copy}"))
            .await;
        let _ = c
            .batch_execute(&format!("DROP DATABASE IF EXISTS {prod}"))
            .await;
        c.batch_execute(&format!("CREATE DATABASE {src}"))
            .await
            .unwrap();
        c.batch_execute(&format!("CREATE DATABASE {prod}"))
            .await
            .unwrap();
        raw(&src)
            .await
            .batch_execute(
                "CREATE TABLE accounts (id int); INSERT INTO accounts SELECT generate_series(1, 7)",
            )
            .await
            .unwrap();
    });
    let url =
        |db: &str| format!("postgres://pgman_test:pgman_test@127.0.0.1:55432/{db}?sslmode=disable");
    let mut child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("IT_PW", "pgman_test")
        .current_dir(&out)
        .args(["mcp", "serve"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next =
        || -> serde_json::Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{{"elicitation":{{}}}}}}}}"#).unwrap();
    next();
    // A call that asks: (reply text, isError, the question asked, the
    // form).
    let mut asked = |id: u64, tool: &str, args: serde_json::Value, answer: serde_json::Value| {
        writeln!(stdin, "{}", tool_call(id, tool, args)).unwrap();
        let ask = next();
        assert_eq!(ask["method"], "elicitation/create", "{ask}");
        let message = ask["params"]["message"].as_str().unwrap().to_string();
        let form = ask["params"]["requestedSchema"].clone();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc": "2.0", "id": ask["id"], "result": answer})
        )
        .unwrap();
        let frame = next();
        let (text, is_error) = reply(&[frame], id);
        (text, is_error, message, form)
    };

    let (text, is_error, message, _) = asked(
        2,
        "dump",
        serde_json::json!({"target": url(&src), "file": "copy.dump"}),
        serde_json::json!({"action": "accept", "content": {"dump": true}}),
    );
    assert!(
        message.contains("with pg_dump to") && message.contains("copy.dump"),
        "{message}"
    );
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(v["file"].as_str().unwrap().ends_with("copy.dump"), "{text}");
    assert!(out.join("copy.dump").is_file());

    // A protected environment: schema only, and the operator's reason.
    let (text, is_error, message, form) = asked(
        3,
        "dump",
        serde_json::json!({"target": "live", "schema_only": true, "reason": "APP-5"}),
        serde_json::json!({"action": "decline"}),
    );
    assert!(
        message.starts_with("Dump the schema of live") && message.contains("It is protected ("),
        "{message}"
    );
    assert_eq!(form["required"].to_string(), r#"["dump","reason"]"#);
    // The agent's suggestion is filled in: the operator confirms it.
    assert_eq!(form["properties"]["reason"]["default"], "APP-5", "{form}");
    assert!(is_error && text.contains("final"), "{text}");
    let (text, is_error, _, _) = asked(
        31,
        "dump",
        serde_json::json!({"target": url(&prod), "schema_only": true, "file": "prod.dump", "reason": "agent's own words"}),
        serde_json::json!({"action": "accept", "content": {"dump": true, "reason": "APP-6 schema check"}}),
    );
    assert!(!is_error, "{text}");
    let (text, is_error, _, _) = asked(
        32,
        "dump",
        serde_json::json!({"target": url(&prod), "schema_only": true, "file": "prod2.dump"}),
        serde_json::json!({"action": "accept", "content": {"dump": true}}),
    );
    assert!(is_error && text.contains("takes a reason"), "{text}");
    assert!(!out.join("prod2.dump").exists());
    let (text, is_error, _, _) = asked(
        4,
        "restore",
        serde_json::json!({"file": "copy.dump", "target": url("pgman_test"), "as": copy, "create": true}),
        serde_json::json!({"action": "accept", "content": {"restore": true}}),
    );
    assert!(!is_error, "{text}");
    assert_eq!(count_in(&copy, "accounts"), Ok(7));
    let (text, is_error, message, _) = asked(
        5,
        "restore",
        serde_json::json!({"file": "copy.dump", "target": url("pgman_test"), "as": copy, "clean": true}),
        serde_json::json!({"action": "accept", "content": {"restore": true}}),
    );
    assert!(
        message.contains("DROPPED") && message.contains(&format!("Type {copy} to confirm")),
        "{message}"
    );
    assert!(
        is_error && text.contains("doesn't match"),
        "a tick doesn't answer a typed name: {text}"
    );
    // A wrong name came with Accept: asked again, and a decline is final.
    assert!(
        text.contains("only if the operator asks to retry"),
        "{text}"
    );
    let (text, is_error, _, _) = asked(
        51,
        "restore",
        serde_json::json!({"file": "copy.dump", "target": url("pgman_test"), "as": copy, "clean": true}),
        serde_json::json!({"action": "decline"}),
    );
    assert!(is_error && text.contains("That answer is final"), "{text}");

    // Refused without asking: the declines above, a path out, a protected target.
    let mut refused = |id: u64, tool: &str, args: serde_json::Value| {
        writeln!(stdin, "{}", tool_call(id, tool, args)).unwrap();
        let frame = next();
        assert_eq!(frame["id"], id, "a reply, not a question: {frame}");
        let (text, is_error) = reply(&[frame], id);
        assert!(is_error, "{text}");
        text
    };
    let t = refused(
        6,
        "dump",
        serde_json::json!({"target": "live", "schema_only": true}),
    );
    assert!(t.contains("declined a dump of live"), "{t}");
    let t = refused(
        7,
        "dump",
        serde_json::json!({"target": url(&src), "file": "../escape.dump"}),
    );
    assert!(t.contains("no .."), "{t}");
    let t = refused(
        8,
        "restore",
        serde_json::json!({"file": "copy.dump", "target": "live", "as": copy, "create": true}),
    );
    assert!(t.contains("live is protected"), "{t}");
    let t = refused(
        9,
        "restore",
        serde_json::json!({"file": "copy.dump", "target": url(&copy), "clean": true}),
    );
    assert!(t.contains("declined a restore into"), "{t}");

    // The operator's restore_confirm = "clean_only": a new database on
    // this machine is restored unasked; the rest are still asked.
    let copy2 = format!("{copy}_2");
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy2}"));
    let conns = home.join(".config/pgman/connections.toml");
    let mut text = std::fs::read_to_string(&conns).unwrap_or_default();
    text.push_str(
        "\n[[connections]]\nname = \"scratch\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\n\
         password_env = \"IT_PW\"\nrestore_confirm = \"clean_only\"\n",
    );
    std::fs::write(&conns, text).unwrap();
    // (reply text, isError, whether it asked)
    let mut call = |id: u64, args: serde_json::Value| {
        writeln!(stdin, "{}", tool_call(id, "restore", args)).unwrap();
        let mut frame = next();
        let asked = frame["method"] == "elicitation/create";
        if asked {
            writeln!(
                stdin,
                "{}",
                serde_json::json!({"jsonrpc": "2.0", "id": frame["id"], "result": {"action": "decline"}})
            )
            .unwrap();
            frame = next();
        }
        let (text, is_error) = reply(&[frame], id);
        (text, is_error, asked)
    };
    let (t, err, asked) = call(
        10,
        serde_json::json!({"file": "copy.dump", "target": "scratch", "as": copy2, "create": true}),
    );
    assert!(!err && !asked, "{t}");
    assert!(t.contains("restored without asking"), "{t}");
    assert_eq!(count_in(&copy2, "accounts"), Ok(7));
    let (t, err, asked) = call(
        11,
        serde_json::json!({"file": "copy.dump", "target": "scratch", "as": src}),
    );
    assert!(asked && err, "into an existing database, asked: {t}");
    let (t, err, asked) = call(
        12,
        serde_json::json!({"file": "copy.dump", "target": "scratch", "as": copy2, "clean": true}),
    );
    assert!(asked && err, "clean, asked: {t}");
    let missing = format!("{copy}_3");
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {missing}"));
    let (t, err, asked) = call(
        13,
        serde_json::json!({"file": "copy.dump", "target": "scratch", "as": missing, "clean": true}),
    );
    assert!(asked && err, "clean of nothing there, still asked: {t}");
    // What pg_restore reads is the file as it was before the question:
    // swapped while the operator reads, the swap restores nothing.
    let copy4 = format!("{copy}_4");
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy4}"));
    writeln!(
        stdin,
        "{}",
        tool_call(
            14,
            "restore",
            serde_json::json!({"file": "copy.dump", "target": url("pgman_test"), "as": copy4, "create": true}),
        )
    )
    .unwrap();
    let ask = next();
    assert_eq!(ask["method"], "elicitation/create", "{ask}");
    std::fs::write(
        out.join("copy.dump"),
        b"PGDMP but not the dump that was asked about",
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc": "2.0", "id": ask["id"], "result": {"action": "accept", "content": {"restore": true}}})
    )
    .unwrap();
    let (t, err) = reply(&[next()], 14);
    assert!(!err, "{t}");
    assert_eq!(count_in(&copy4, "accounts"), Ok(7));
    // A journaled file overwritten in place by another dump is known by
    // its content, not its path: refused.
    let pg_dump = pgman::pgtool::find_tool("pg_dump", None).unwrap();
    assert!(std::process::Command::new(&pg_dump)
        .env("PGPASSWORD", "pgman_test")
        .args([
            "-h",
            "127.0.0.1",
            "-p",
            "55432",
            "-U",
            "pgman_test",
            "-Fc",
            "-f"
        ])
        .arg(out.join("copy.dump"))
        .arg(&src)
        .status()
        .unwrap()
        .success());
    writeln!(
        stdin,
        "{}",
        tool_call(
            15,
            "restore",
            serde_json::json!({"file": "copy.dump", "target": url("pgman_test"), "as": format!("{copy}_5"), "create": true}),
        )
    )
    .unwrap();
    let frame = next();
    assert_eq!(frame["id"], 15, "refused, not asked: {frame}");
    let (t, err) = reply(&[frame], 15);
    assert!(err && t.contains("journal knows by its content"), "{t}");
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy4}"));
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy2}"));
    drop(stdin);
    assert!(child.wait().unwrap().success());
    assert!(!home.join("escape.dump").exists());
    // Each dump and restore is in the journal, with the operator's reason.
    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    let events: Vec<serde_json::Value> = journal
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let dumps: Vec<&serde_json::Value> = events.iter().filter(|e| e["event"] == "dump").collect();
    assert_eq!(dumps.len(), 2, "{journal}");
    assert_eq!(dumps[0]["via"], "mcp");
    assert_eq!(dumps[0]["mode"], "raw");
    assert_eq!(dumps[1]["mode"], "schema");
    assert_eq!(dumps[1]["protected"], true);
    assert_eq!(dumps[1]["reason"], "APP-6 schema check");
    assert_eq!(dumps[1]["ticket"], "APP-6");
    assert!(!journal.contains("agent's own words"), "{journal}");
    let restore = events.iter().find(|e| e["event"] == "restore").unwrap();
    assert_eq!(restore["copy"], dumps[0]["copy"]);
    assert_eq!(restore["into_database"], copy.as_str());
    on("pgman_test", &format!("DROP DATABASE IF EXISTS {prod}")).unwrap();
    assert_eq!(
        count_in(&copy, "accounts"),
        Ok(7),
        "the declined clean changed nothing"
    );
}

/// The leak test. A database seeded with canary values — in columns the
/// defaults mask by name (an email, a name, a phone, free text in a
/// varchar(255)), by type (jsonb), followed through a foreign key, and in
/// a comment — is dumped masked and restored. No canary may be anywhere
/// pgman wrote or said: the archive's rows and its schema (as SQL), the
/// restored database (as SQL), the journal, pgman's log, stdout and
/// stderr. Breaking a transformer must make it fail.
#[cfg(unix)]
#[test]
fn a_masked_copy_holds_no_canary_anywhere() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (src, copy) = (it_name("leak"), it_name("leakcopy"));
    let (home, out) = dump_home("leak");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"leaky\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/{src}?sslmode=disable\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"local\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
        ),
    )
    .unwrap();
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy}"));
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {src}"));
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    let canaries = [
        "canary-7f3a@leak.test",
        "Zebedeecanary",
        "Quuxcanary",
        "07911 424242",
        "canary-notes-77",
        "canary-json-88",
        "canary-comment-99",
    ];
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        raw(&src)
            .await
            .batch_execute(
                "CREATE TABLE customers (id serial PRIMARY KEY, email varchar(100) UNIQUE NOT NULL, \
                   first_name varchar(255), last_name varchar(255), phone varchar(30), \
                   notes varchar(255), status varchar(255)); \
                 CREATE TABLE orders (id serial PRIMARY KEY, \
                   customer_email varchar(100) REFERENCES customers(email), payload jsonb NOT NULL); \
                 COMMENT ON TABLE customers IS 'canary-comment-99'; \
                 INSERT INTO customers (email, first_name, last_name, phone, notes, status) VALUES \
                   ('canary-7f3a@leak.test', 'Zebedeecanary', 'Quuxcanary', '07911 424242', \
                    'canary-notes-77', 'active'), \
                   ('plain@leak.test', 'Ann', 'Bee', '07911 000000', 'nothing', 'active'); \
                 INSERT INTO orders (customer_email, payload) VALUES \
                   ('canary-7f3a@leak.test', '{\"note\": \"canary-json-88\"}'), \
                   ('plain@leak.test', '{}');",
            )
            .await
            .unwrap();
    });
    let dumped = pgman_in(
        &home,
        &out,
        &["dump", "leaky", ".", "--masked", "--verbose"],
    );
    let mut said = String::from_utf8_lossy(&dumped.stdout).into_owned();
    said.push_str(&String::from_utf8_lossy(&dumped.stderr));
    assert!(dumped.status.success(), "{said}");
    let archive = out.join("leaky-latest.pgman-dump");
    let restored = pgman_in(
        &home,
        &out,
        &[
            "restore",
            archive.to_str().unwrap(),
            "local",
            "--as",
            &copy,
            "--create",
            "--yes",
        ],
    );
    said.push_str(&String::from_utf8_lossy(&restored.stdout));
    said.push_str(&String::from_utf8_lossy(&restored.stderr));
    assert!(restored.status.success(), "{said}");

    // Everything pgman wrote or said, as text.
    let mut haystack = said.clone();
    let real = std::fs::canonicalize(&archive).unwrap();
    for e in std::fs::read_dir(real.join("data")).unwrap() {
        let mut gz = flate2::read::GzDecoder::new(std::fs::File::open(e.unwrap().path()).unwrap());
        let mut text = String::new();
        std::io::Read::read_to_string(&mut gz, &mut text).unwrap();
        haystack.push_str(&text);
    }
    for f in ["header.json", "manifest.json"] {
        haystack.push_str(&std::fs::read_to_string(real.join(f)).unwrap());
    }
    let pg_restore = pgman::pgtool::find_tool("pg_restore", None).unwrap();
    let schema_sql = std::process::Command::new(&pg_restore)
        .args(["-f", "-"])
        .arg(real.join("schema.dump"))
        .output()
        .unwrap();
    haystack.push_str(&String::from_utf8_lossy(&schema_sql.stdout));
    let pg_dump = pgman::pgtool::find_tool("pg_dump", None).unwrap();
    let copy_sql = std::process::Command::new(&pg_dump)
        .env("PGPASSWORD", "pgman_test")
        .args([
            "-h",
            "127.0.0.1",
            "-p",
            "55432",
            "-U",
            "pgman_test",
            "-d",
            &copy,
        ])
        .output()
        .unwrap();
    assert!(copy_sql.status.success());
    let copy_text = String::from_utf8_lossy(&copy_sql.stdout).into_owned();
    haystack.push_str(&copy_text);
    for f in [".local/share/pgman/journal.jsonl", ".cache/pgman/pgman.log"] {
        haystack.push_str(&std::fs::read_to_string(home.join(f)).unwrap_or_default());
    }
    for c in canaries {
        assert!(!haystack.contains(c), "{c} leaked:\n{haystack}");
    }
    // And the copy is a working one: both rows, the join held.
    let joined = on(
        &copy,
        "SELECT count(*) FROM orders o JOIN customers c ON c.email = o.customer_email",
    )
    .unwrap();
    assert_eq!(joined[0].get::<_, i64>(0), 2);
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy}"));
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {src}"));
}

/// A column under a UNIQUE constraint stays unique through masking: two
/// thousand usernames become fake names, which repeat, so they must be
/// made distinct — and the copy's unique index must build, and the posts
/// referencing them still join. (A
/// constraint's index depends on the constraint, not its column, and the
/// catalog once missed it.)
#[cfg(unix)]
#[test]
fn a_unique_constraint_stays_unique_through_a_masked_copy() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (src, copy) = (it_name("uniq"), it_name("uniqcopy"));
    let (home, out) = dump_home("uniq");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"uniq\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/{src}?sslmode=disable\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"local\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
        ),
    )
    .unwrap();
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy}"));
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {src}"));
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        raw(&src)
            .await
            .batch_execute(
                "CREATE TABLE users (id serial PRIMARY KEY, username varchar(100) NOT NULL UNIQUE); \
                 CREATE TABLE posts (id serial PRIMARY KEY, \
                   username varchar(100) REFERENCES users(username)); \
                 INSERT INTO users (username) SELECT 'user' || g FROM generate_series(1, 2000) g; \
                 INSERT INTO posts (username) SELECT 'user' || g FROM generate_series(1, 300) g;",
            )
            .await
            .unwrap();
    });
    let dumped = pgman_in(&home, &out, &["dump", "uniq", ".", "--masked"]);
    let mut said = String::from_utf8_lossy(&dumped.stdout).into_owned();
    said.push_str(&String::from_utf8_lossy(&dumped.stderr));
    assert!(dumped.status.success(), "{said}");
    let archive = out.join("uniq-latest.pgman-dump");
    let restored = pgman_in(
        &home,
        &out,
        &[
            "restore",
            archive.to_str().unwrap(),
            "local",
            "--as",
            &copy,
            "--create",
            "--yes",
        ],
    );
    said.push_str(&String::from_utf8_lossy(&restored.stdout));
    said.push_str(&String::from_utf8_lossy(&restored.stderr));
    assert!(restored.status.success(), "{said}");
    let counts = on(
        &copy,
        "SELECT count(*), count(DISTINCT username), \
                count(*) FILTER (WHERE username LIKE 'user%') FROM users",
    )
    .unwrap();
    let (rows, distinct, real): (i64, i64, i64) =
        (counts[0].get(0), counts[0].get(1), counts[0].get(2));
    assert_eq!((rows, distinct, real), (2000, 2000, 0), "{said}");
    let index = on(
        &copy,
        "SELECT count(*) FROM pg_indexes WHERE indexname = 'users_username_key'",
    )
    .unwrap();
    assert_eq!(index[0].get::<_, i64>(0), 1);
    // And what references it still finds it: the posts' usernames took
    // the same suffix.
    let joined = on(
        &copy,
        "SELECT count(*) FROM posts p JOIN users u ON u.username = p.username",
    )
    .unwrap();
    assert_eq!(joined[0].get::<_, i64>(0), 300, "{said}");
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy}"));
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {src}"));
}

/// A masked dump stopped while it reads rows (SIGTERM, as Ctrl-C) stops:
/// it exits non-zero soon after, leaves no archive and no partial
/// directory, and journals the dump as not done. (Once pg_dump's step had
/// listened for Ctrl-C, the row loop never looked again, and it ran on.)
#[cfg(unix)]
#[test]
fn a_masked_dump_stops_when_signalled() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let src = it_name("stop");
    let (home, out) = dump_home("stop");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"big\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/{src}?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
        ),
    )
    .unwrap();
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {src}"));
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    on(
        &src,
        "CREATE TABLE customers AS SELECT g AS id, 'u' || g || '@x.test' AS email \
         FROM generate_series(1, 2000000) g",
    )
    .unwrap();
    let mut child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("IT_PW", "pgman_test")
        .current_dir(&out)
        .args(["dump", "big", ".", "--masked"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Wait for the rows to start: a data file in the partial directory.
    let reading = || {
        std::fs::read_dir(&out).unwrap().flatten().any(|e| {
            e.file_name().to_string_lossy().contains(".partial")
                && std::fs::read_dir(e.path().join("data"))
                    .map(|mut d| d.next().is_some())
                    .unwrap_or(false)
        })
    };
    let start = std::time::Instant::now();
    while !reading() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(60),
            "the dump never started reading rows"
        );
        assert!(child.try_wait().unwrap().is_none(), "it finished first");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    let stopped = std::time::Instant::now();
    let done = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&done.stderr).into_owned();
    assert!(!done.status.success(), "{said}");
    assert!(
        stopped.elapsed() < std::time::Duration::from_secs(5),
        "it ran on for {:?}: {said}",
        stopped.elapsed()
    );
    assert!(said.contains("stopped"), "{said}");
    let left: Vec<String> = std::fs::read_dir(&out)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(left.is_empty(), "{left:?}");
    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    assert!(journal.contains("\"ok\":false"), "{journal}");
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {src}"));
}

/// A rules file that keeps a column the defaults would mask, never
/// confirmed, is refused with no terminal to confirm it on — a script or
/// an agent's shell can't take what is, for those columns, a raw copy —
/// while one that masks no less than the defaults is used.
#[cfg(unix)]
#[test]
fn an_unconfirmed_rules_file_that_keeps_columns_needs_a_terminal() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let src = it_name("unconf");
    let (home, out) = dump_home("unconf");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"src\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/{src}?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
        ),
    )
    .unwrap();
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {src}"));
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    on(
        &src,
        "CREATE TABLE customers (id int PRIMARY KEY, notes varchar(200))",
    )
    .unwrap();
    std::fs::create_dir_all(out.join(".pgman/masking")).unwrap();
    let rules = out.join(format!(".pgman/masking/{src}.toml"));
    std::fs::write(
        &rules,
        "version = 1\n[tables.customers]\nnotes = { rule = \"keep\", reason = \"support needs them\" }\n",
    )
    .unwrap();
    let refused = pgman_in(&home, &out, &["dump", "src", ".", "--masked"]);
    let said = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(!refused.status.success(), "{said}");
    assert!(
        said.contains("customers.notes kept") && said.contains("Nothing dumped"),
        "{said}"
    );
    assert!(
        !std::fs::read_dir(&out)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("pgman-dump")),
        "nothing written"
    );
    std::fs::write(
        &rules,
        "version = 1\n[tables.customers]\nnotes = \"null\"\n",
    )
    .unwrap();
    let used = pgman_in(&home, &out, &["dump", "src", ".", "--masked"]);
    let mut said = String::from_utf8_lossy(&used.stdout).into_owned();
    said.push_str(&String::from_utf8_lossy(&used.stderr));
    assert!(used.status.success(), "{said}");
    assert!(said.contains("isn't confirmed"), "{said}");
    // The journal says which rules masked it, and that they weren't
    // confirmed; copies show says so too.
    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(journal.lines().last().unwrap()).unwrap();
    let digest = pgman::masking::archive::sha256_file(&rules).unwrap();
    assert_eq!(last["rules"].as_str(), Some(digest.as_str()), "{last}");
    assert_eq!(last["rules_confirmed"].as_bool(), Some(false), "{last}");
    let copy = last["copy"].as_str().unwrap();
    let show = pgman_in(&home, &out, &["copies", "show", &copy[..8]]);
    let shown = String::from_utf8_lossy(&show.stdout);
    assert!(
        shown.contains(&format!("a rules file, sha256 {}", &digest[..12]))
            && shown.contains("not confirmed"),
        "{shown}"
    );
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {src}"));
}

/// The rules file's block for a partitioned table reaches its
/// partitions, an inheritance parent's its children, a base table's its
/// Envers `_aud` table: what `pgman masking show` says, read from a real
/// catalog.
#[cfg(unix)]
#[test]
fn the_rules_reach_partitions_children_and_audit_tables_in_a_real_catalog() {
    let src = it_name("inherit");
    let (home, out) = dump_home("inherit");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"src\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/{src}?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
        ),
    )
    .unwrap();
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {src}"));
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        raw(&src)
            .await
            .batch_execute(
                "CREATE TABLE orders (id int, placed date, free_field varchar(40)) PARTITION BY RANGE (placed); \
                 CREATE TABLE orders_2026 PARTITION OF orders FOR VALUES FROM ('2026-01-01') TO ('2027-01-01'); \
                 CREATE TABLE parent_t (id int, spare varchar(40)); \
                 CREATE TABLE child_t () INHERITS (parent_t); \
                 CREATE TABLE customer (id int PRIMARY KEY, spare varchar(40)); \
                 CREATE TABLE customer_aud (id int, rev int, spare varchar(40));",
            )
            .await
            .unwrap();
    });
    std::fs::create_dir_all(out.join(".pgman/masking")).unwrap();
    std::fs::write(
        out.join(format!(".pgman/masking/{src}.toml")),
        "version = 1\n[tables.orders]\nfree_field = \"null\"\n[tables.parent_t]\nspare = \"null\"\n\
         [tables.customer]\nspare = \"null\"\n",
    )
    .unwrap();
    let shown = pgman_in(&home, &out, &["masking", "show", "src"]);
    let text = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(
        shown.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    // Each table's section: its name on a line, then its columns.
    let section = |table: &str| -> String {
        text.split("\n\n")
            .find(|s| s.lines().next() == Some(table))
            .unwrap_or_else(|| panic!("no {table} in:\n{text}"))
            .to_string()
    };
    for (table, column) in [
        ("public.orders_2026", "free_field"),
        ("public.child_t", "spare"),
        ("public.customer_aud", "spare"),
    ] {
        let s = section(table);
        let line = s
            .lines()
            .find(|l| l.trim_start().starts_with(column))
            .unwrap_or_else(|| panic!("{column} in {s}"));
        assert!(
            line.contains("null") && line.contains("the rules file"),
            "{table}.{column}: {line}"
        );
    }
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {src}"));
}

/// `-- --exclude-table` and `--exclude-schema` leave a table out of a
/// masked dump's rows and sequences as well as its schema: nothing of
/// it reaches the disk, and the restore doesn't trip on it. (They once
/// reached pg_dump only: the rows were written anyway, and the restore
/// failed on a table that wasn't there.)
#[cfg(unix)]
#[test]
fn a_masked_dump_leaves_out_what_the_excludes_say() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (src, copy) = (it_name("excl"), it_name("exclcopy"));
    let (home, out) = dump_home("excl");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"src\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/{src}?sslmode=disable\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"local\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
        ),
    )
    .unwrap();
    for db in [&copy, &src] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        raw(&src)
            .await
            .batch_execute(
                "CREATE TABLE kept (id serial PRIMARY KEY, label varchar(20)); \
                 CREATE TABLE weird (id serial PRIMARY KEY, label varchar(20)); \
                 CREATE SCHEMA scratch; \
                 CREATE TABLE scratch.junk (id serial PRIMARY KEY, label varchar(20)); \
                 INSERT INTO kept (label) VALUES ('fine'); \
                 INSERT INTO weird (label) VALUES ('canary-excl-1'); \
                 INSERT INTO scratch.junk (label) VALUES ('canary-excl-2');",
            )
            .await
            .unwrap();
    });
    let dumped = pgman_in(
        &home,
        &out,
        &[
            "dump",
            "src",
            ".",
            "--masked",
            "--",
            "--exclude-table=public.weird",
            "--exclude-schema=scratch",
        ],
    );
    let said = String::from_utf8_lossy(&dumped.stderr).into_owned();
    assert!(dumped.status.success(), "{said}");
    let archive = std::fs::canonicalize(out.join("src-latest.pgman-dump")).unwrap();
    let manifest = std::fs::read_to_string(archive.join("manifest.json")).unwrap();
    assert!(
        !manifest.contains("weird") && !manifest.contains("junk"),
        "{manifest}"
    );
    for e in std::fs::read_dir(archive.join("data")).unwrap() {
        let mut gz = flate2::read::GzDecoder::new(std::fs::File::open(e.unwrap().path()).unwrap());
        let mut text = String::new();
        std::io::Read::read_to_string(&mut gz, &mut text).unwrap();
        assert!(!text.contains("canary-excl"), "{text}");
    }
    let restored = pgman_in(
        &home,
        &out,
        &[
            "restore",
            archive.to_str().unwrap(),
            "local",
            "--as",
            &copy,
            "--create",
            "--yes",
        ],
    );
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    assert_eq!(
        on(&copy, "SELECT count(*) FROM kept").unwrap()[0].get::<_, i64>(0),
        1
    );
    for db in [&copy, &src] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
}

/// A restore that fails part-way still leaves the database marked and
/// journaled — the comment written before a row goes in, the restore
/// event recorded as not done — so an agent's tools refuse it as they
/// would the whole, and `copies rm` finds it. And a restore's errors,
/// live under --verbose too, carry no value. Here tampered archives
/// (checksums redone): one with a duplicate key, whose primary key
/// fails to build; one whose rows don't fit the table.
#[cfg(unix)]
#[test]
fn a_failed_restore_is_marked_journaled_and_redacted() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (src, copy) = (it_name("failr"), it_name("failrcopy"));
    let (home, out) = dump_home("failr");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"src\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/{src}?sslmode=disable\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"local\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
        ),
    )
    .unwrap();
    for db in [&copy, &src] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    on(&src, "CREATE TABLE t (code varchar(20) PRIMARY KEY)").unwrap();
    on(&src, "INSERT INTO t VALUES ('a'), ('b')").unwrap();
    let dumped = pgman_in(&home, &out, &["dump", "src", ".", "--masked"]);
    assert!(
        dumped.status.success(),
        "{}",
        String::from_utf8_lossy(&dumped.stderr)
    );
    let archive = std::fs::canonicalize(out.join("src-latest.pgman-dump")).unwrap();
    // The rows replaced, and the checksum redone to match.
    let tamper = |rows: &[u8]| {
        let data = archive.join("data/0001.copy.gz");
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, rows).unwrap();
        std::fs::write(&data, gz.finish().unwrap()).unwrap();
        let manifest_path = archive.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["tables"][0]["sha256"] =
            serde_json::Value::String(pgman::masking::archive::sha256_file(&data).unwrap());
        std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    };
    let restore = || {
        let r = pgman_in(
            &home,
            &out,
            &[
                "restore",
                archive.to_str().unwrap(),
                "local",
                "--as",
                &copy,
                "--create",
                "--yes",
                "--verbose",
            ],
        );
        let mut said = String::from_utf8_lossy(&r.stdout).into_owned();
        said.push_str(&String::from_utf8_lossy(&r.stderr));
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy}"));
        (r.status.success(), said)
    };
    tamper(b"canary-dup-77\ncanary-dup-77\n");
    let (_, said) = restore();
    assert!(said.contains("t_pkey"), "{said}");
    assert!(
        !said.contains("canary-dup-77"),
        "a value in the output: {said}"
    );

    tamper(b"a\tcanary-extra-78\n");
    let r = pgman_in(
        &home,
        &out,
        &[
            "restore",
            archive.to_str().unwrap(),
            "local",
            "--as",
            &copy,
            "--create",
            "--yes",
        ],
    );
    let said = String::from_utf8_lossy(&r.stderr).into_owned();
    assert!(!r.status.success(), "{said}");
    assert!(said.contains("part-restored"), "{said}");
    assert!(!said.contains("canary-extra-78"), "{said}");
    let comment: Option<String> = on(
        "pgman_test",
        &format!("SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = '{copy}'"),
    )
    .unwrap()[0]
        .get(0);
    assert!(
        comment
            .as_deref()
            .is_some_and(|c| c.starts_with("pgman copy ")),
        "{comment:?}"
    );
    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(journal.lines().last().unwrap()).unwrap();
    assert_eq!(
        (
            last["event"].as_str(),
            last["into_database"].as_str(),
            last["ok"].as_bool()
        ),
        (Some("restore"), Some(copy.as_str()), Some(false)),
        "{last}"
    );
    for db in [&copy, &src] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
}

/// A masked restore stopped while it loads rows (SIGTERM, as Ctrl-C)
/// stops soon after, says so, and journals the restore as not done.
#[cfg(unix)]
#[test]
fn a_masked_restore_stops_when_signalled() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (src, copy) = (it_name("rstop"), it_name("rstopcopy"));
    let (home, out) = dump_home("rstop");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"src\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/{src}?sslmode=disable\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"local\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
        ),
    )
    .unwrap();
    for db in [&copy, &src] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    on(
        &src,
        // Enough rows that the load outlasts the signal's delivery: the
        // masked label is NULL, so the rows go in fast, and with 500k CI
        // once finished between seeing COPY start and the kill.
        "CREATE TABLE events AS SELECT g AS id, 'some text for the row ' || g AS label \
         FROM generate_series(1, 2000000) g",
    )
    .unwrap();
    let dumped = pgman_in(&home, &out, &["dump", "src", ".", "--masked"]);
    assert!(
        dumped.status.success(),
        "{}",
        String::from_utf8_lossy(&dumped.stderr)
    );
    let archive = std::fs::canonicalize(out.join("src-latest.pgman-dump")).unwrap();
    let mut child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("IT_PW", "pgman_test")
        .current_dir(&out)
        .args([
            "restore",
            archive.to_str().unwrap(),
            "local",
            "--as",
            &copy,
            "--create",
            "--yes",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Wait for the rows to be going in.
    let loading = || {
        on(
            "pgman_test",
            &format!(
                "SELECT count(*) FROM pg_stat_progress_copy p JOIN pg_database d ON d.oid = p.datid \
                 WHERE d.datname = '{copy}' AND p.command = 'COPY FROM'"
            ),
        )
        .map(|r| r[0].get::<_, i64>(0) > 0)
        .unwrap_or(false)
    };
    let start = std::time::Instant::now();
    while !loading() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(60),
            "the restore never started loading rows"
        );
        assert!(child.try_wait().unwrap().is_none(), "it finished first");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    let stopped = std::time::Instant::now();
    let done = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&done.stderr).into_owned();
    assert!(!done.status.success(), "{said}");
    assert!(
        stopped.elapsed() < std::time::Duration::from_secs(5),
        "it ran on for {:?}: {said}",
        stopped.elapsed()
    );
    assert!(said.contains("stopped"), "{said}");
    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(journal.lines().last().unwrap()).unwrap();
    assert_eq!(
        (last["event"].as_str(), last["ok"].as_bool()),
        (Some("restore"), Some(false)),
        "{last}"
    );
    for db in [&copy, &src] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
}

/// What an agent may have of a protected environment: a masked copy,
/// with rules the operator has committed and confirmed — never an
/// uncommitted or unconfirmed rules file, and never a raw copy: a
/// database restored from a raw dump of a protected environment is
/// refused to every MCP tool, by the journal and, with the journal gone,
/// by the database's own comment.
#[cfg(unix)]
#[test]
fn an_agent_gets_masked_copies_and_never_a_raw_protected_one() {
    use std::io::{BufRead, Write};
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (src, masked_copy, raw_copy) = (it_name("agentsrc"), it_name("agentm"), it_name("agentr"));
    let (home, out) = dump_home("agent");
    for db in [&masked_copy, &raw_copy, &src] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        raw(&src)
            .await
            .batch_execute(
                "CREATE TABLE customers (id serial PRIMARY KEY, email varchar(100) NOT NULL, notes text); \
                 INSERT INTO customers (email, notes) VALUES ('canary-agent@leak.test', 'canary-agent-notes')",
            )
            .await
            .unwrap();
    });
    // "production" is on the standby, so the primary is a fine place to
    // restore to; the copies' connections are how the agent names them.
    let url = |port: u16, db: &str| {
        format!("postgres://pgman_test@127.0.0.1:{port}/{db}?sslmode=disable")
    };
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"prod-db\"\nurl = \"{}\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"local\"\nurl = \"{}\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"masked-copy\"\nurl = \"{}\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"raw-copy\"\nurl = \"{}\"\npassword_env = \"IT_PW\"\n",
            url(55433, &src),
            url(55432, "pgman_test"),
            url(55432, &masked_copy),
            url(55432, &raw_copy),
        ),
    )
    .unwrap();
    let key = age_key(&home);
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        format!(
            "[[environments]]\nname = \"production\"\ndump = \"unmasked\"\nunattended = true\n\
             encrypt = \"{key}\"\nsource = {{ kind = \"static\", connections = [\"prod-db\"] }}\n"
        ),
    )
    .unwrap();
    // The standby has the database once it has replayed it: the other
    // tests' CREATE DATABASEs can keep it behind for a while.
    rt.block_on(standby_caught_up());
    // A rules file in a git repository: the server's working directory.
    let git = |args: &[&str]| {
        assert!(std::process::Command::new("git")
            .args(args)
            .current_dir(&out)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.test")
            .output()
            .unwrap()
            .status
            .success());
    };
    git(&["init", "-q"]);
    std::fs::create_dir_all(out.join(".pgman/masking")).unwrap();
    let rules = out.join(format!(".pgman/masking/{src}.toml"));
    std::fs::write(
        &rules,
        "version = 1\n[tables.customers]\nnotes = { rule = \"fixed\", value = \"redacted\" }\n",
    )
    .unwrap();

    let mut child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("IT_PW", "pgman_test")
        .current_dir(&out)
        .args(["mcp", "serve"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next =
        || -> serde_json::Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{{"elicitation":{{}}}}}}}}"#).unwrap();
    next();
    // Run once a question arrives, before it is answered.
    let before_answer: std::cell::RefCell<Option<Box<dyn FnOnce() + '_>>> = Default::default();
    let mut call =
        |id: u64, tool: &str, args: serde_json::Value, answer: Option<serde_json::Value>| {
            writeln!(stdin, "{}", tool_call(id, tool, args)).unwrap();
            let mut frame = next();
            let mut message = String::new();
            if frame["method"] == "elicitation/create" {
                message = frame["params"]["message"].as_str().unwrap().to_string();
                if let Some(f) = before_answer.borrow_mut().take() {
                    f();
                }
                let a = answer.clone().expect("a question was asked");
                writeln!(
                    stdin,
                    "{}",
                    serde_json::json!({"jsonrpc": "2.0", "id": frame["id"], "result": a})
                )
                .unwrap();
                frame = next();
            }
            let (text, is_error) = reply(&[frame], id);
            (text, is_error, message)
        };
    let yes = || {
        Some(
            serde_json::json!({"action": "accept", "content": {"dump": true, "reason": "APP-7 agent copy"}}),
        )
    };

    // The operator allows raw copies at a terminal; an agent's dump is
    // still masked (and so wants the rules committed).
    let (t, err, _) = call(
        21,
        "dump",
        serde_json::json!({"target": "production"}),
        None,
    );
    assert!(err && t.contains("isn't committed"), "{t}");
    let masked = serde_json::json!({"target": "production", "masked": true});
    let (t, err, _) = call(2, "dump", masked.clone(), None);
    assert!(err && t.contains("isn't committed"), "{t}");
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "rules"]);
    // Committed, not yet confirmed: the dump's question shows the rules
    // and the operator confirms them by typing the database's name.
    let digest = pgman::masking::archive::sha256_file(&rules).unwrap();
    let confirmed_list = home.join(".local/share/pgman/masking.confirmed");
    let typed = Some(serde_json::json!({
        "action": "accept",
        "content": {"name": src.clone(), "reason": "APP-7 agent copy"}
    }));
    let (t, err, message) = call(3, "dump", masked.clone(), typed);
    assert!(!err, "{t}");
    for want in [
        format!("sha256 {digest}"),
        "customers.notes fixed \"redacted\"".to_string(),
        format!("Type {src} to confirm"),
    ] {
        assert!(message.contains(&want), "{want:?} in {message}");
    }
    let list = std::fs::read_to_string(&confirmed_list).unwrap();
    assert!(
        list.contains("confirmed over MCP") && list.contains(&digest),
        "{list}"
    );
    // The list records what the file kept, for the next confirmation to
    // compare with, and the journal records the confirmation.
    assert!(list.contains("# keeps nothing"), "{list}");
    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    let confirmed: Vec<serde_json::Value> = journal
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|e: &serde_json::Value| e["event"] == "rules")
        .collect();
    assert_eq!(confirmed.len(), 1, "{journal}");
    assert_eq!(confirmed[0]["rules"].as_str(), Some(digest.as_str()));
    assert_eq!(confirmed[0]["via"], "mcp");
    // Confirmed: the next dump only says so, and takes a tick.
    let (t, err, message) = call(4, "dump", masked.clone(), yes());
    assert!(!err, "{t}");
    assert!(message.contains("committed, confirmed"), "{message}");
    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
    let file = v["file"].as_str().unwrap().to_string();
    assert!(file.ends_with(".pgman-dump"), "{file}");
    // The journal names the rules that masked it, confirmed.
    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(journal.lines().last().unwrap()).unwrap();
    assert_eq!(last["rules"].as_str(), Some(digest.as_str()), "{last}");
    assert_eq!(last["rules_confirmed"].as_bool(), Some(true), "{last}");
    // In the work tree, but git leaves it out, and (on macOS) so does
    // Time Machine, as for a dump at the command line.
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(&out)
        .output()
        .unwrap();
    let untracked = String::from_utf8_lossy(&status.stdout).into_owned();
    // (The -latest link may show: a name, no rows.)
    assert!(!untracked.contains(".pgman-dump/"), "{untracked}");
    #[cfg(target_os = "macos")]
    {
        let x = std::process::Command::new("/usr/bin/xattr")
            .args([
                "-p",
                "com.apple.metadata:com_apple_backup_excludeItem",
                &file,
            ])
            .output()
            .unwrap();
        assert!(x.status.success(), "not excluded from Time Machine: {file}");
    }
    let rel = std::path::Path::new(&file)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let restore_yes = Some(serde_json::json!({"action": "accept", "content": {"restore": true}}));
    let (t, err, _) = call(
        5,
        "restore",
        serde_json::json!({"file": rel, "target": "local", "as": masked_copy, "create": true}),
        restore_yes.clone(),
    );
    assert!(!err, "{t}");
    let (t, err, _) = call(
        6,
        "query",
        serde_json::json!({"connection": "masked-copy", "sql": "SELECT email, notes FROM customers"}),
        None,
    );
    assert!(!err, "{t}");
    assert!(
        !t.contains("canary-agent"),
        "the agent sees masked rows: {t}"
    );

    // A raw copy, taken and restored by the operator.
    let dumped = pgman_in(
        &home,
        &out,
        &[
            "dump",
            "production",
            ".",
            "--unmasked",
            "--reason",
            "APP-8",
            "--",
            "--exclude-table=pgman_*",
        ],
    );
    assert!(
        dumped.status.success(),
        "{}",
        String::from_utf8_lossy(&dumped.stderr)
    );
    // Encrypted: pgman's archive, its header saying raw.
    let raw_file = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            !p.is_symlink()
                && pgman::masked::read_header(p).is_ok_and(|h| !h.masked && h.seal.is_some())
        })
        .unwrap();
    let restored = pgman_in(
        &home,
        &out,
        &[
            "restore",
            raw_file.to_str().unwrap(),
            "local",
            "--as",
            &raw_copy,
            "--create",
            "--yes",
        ],
    );
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    let (t, err, _) = call(
        7,
        "query",
        serde_json::json!({"connection": "raw-copy", "sql": "SELECT email FROM customers"}),
        None,
    );
    assert!(
        err && t.contains("raw copy of a protected environment"),
        "{t}"
    );
    assert!(!t.contains("canary-agent"), "{t}");
    // Each check stands alone: with the database's comment cleared, the
    // journal says so; with the journal gone, the comment does.
    let comment: String = on(
        "pgman_test",
        &format!("SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = '{raw_copy}'"),
    )
    .unwrap()[0]
        .get(0);
    on(
        "pgman_test",
        &format!("COMMENT ON DATABASE {raw_copy} IS NULL"),
    )
    .unwrap();
    let (t, err, _) = call(
        71,
        "query",
        serde_json::json!({"connection": "raw-copy", "sql": "SELECT email FROM customers"}),
        None,
    );
    assert!(
        err && t.contains("raw copy of a protected environment"),
        "{t}"
    );
    on(
        "pgman_test",
        &format!(
            "COMMENT ON DATABASE {raw_copy} IS '{}'",
            comment.replace('\'', "''")
        ),
    )
    .unwrap();
    // A raw dump copied into the work tree is still what it was (its
    // fingerprint says so), and one the journal doesn't know at all
    // could be anything: an agent restores neither.
    assert!(std::process::Command::new("cp")
        .arg("-R")
        .arg(&raw_file)
        .arg(out.join("copy.pgman-dump"))
        .status()
        .unwrap()
        .success());
    let (t, err, _) = call(
        10,
        "restore",
        serde_json::json!({"file": "copy.pgman-dump", "target": "local", "as": format!("{raw_copy}x"), "create": true}),
        restore_yes.clone(),
    );
    assert!(
        err && t.contains("raw copy of a protected environment"),
        "{t}"
    );
    // With the journal gone, the database's own comment still says so.
    std::fs::remove_file(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    let (t, err, _) = call(
        8,
        "query",
        serde_json::json!({"connection": "raw-copy", "sql": "SELECT email FROM customers"}),
        None,
    );
    assert!(
        err && t.contains("raw copy of a protected environment"),
        "{t}"
    );
    // Nor can it launder one through a dump of its own: a dump of the raw
    // copy is a dump of a protected environment, so masked — by the
    // comment alone, the journal gone.
    let (t, err, _) = call(9, "dump", serde_json::json!({"target": "raw-copy"}), yes());
    assert!(!err, "{t}");
    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
    assert!(
        v["file"].as_str().unwrap().ends_with(".pgman-dump"),
        "masked, not raw: {t}"
    );
    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(journal.lines().last().unwrap()).unwrap();
    assert_eq!(
        (last["mode"].as_str(), last["protected"].as_bool()),
        (Some("masked"), Some(true)),
        "{last}"
    );
    // No rules file: the defaults masked it, and there was nothing to
    // confirm.
    assert_eq!(last["rules"].as_str(), Some("defaults"), "{last}");
    assert!(last.get("rules_confirmed").is_none(), "{last}");
    // A masked archive moved or copied is still the dump it was; one
    // whose manifest isn't the one pgman wrote (an agent's own archive,
    // or an edited one) is refused before anything is asked.
    let made = std::fs::canonicalize(out.join(v["file"].as_str().unwrap())).unwrap();
    for name in ["moved.pgman-dump", "forged.pgman-dump", "moved2.pgman-dump"] {
        assert!(std::process::Command::new("cp")
            .arg("-R")
            .arg(&made)
            .arg(out.join(name))
            .status()
            .unwrap()
            .success());
    }
    // Its schema swapped while the operator reads: what pg_restore runs
    // is the copy checked before the question.
    {
        let schema = out.join("moved.pgman-dump/schema.dump");
        *before_answer.borrow_mut() = Some(Box::new(move || {
            std::fs::write(&schema, b"PGDMP but not the schema that was checked").unwrap();
        }));
    }
    let (t, err, _) = call(
        91,
        "restore",
        serde_json::json!({"file": "moved.pgman-dump", "target": "local", "as": format!("{raw_copy}_m"), "create": true}),
        restore_yes.clone(),
    );
    assert!(!err, "{t}");
    let manifest = out.join("forged.pgman-dump/manifest.json");
    let mut m = std::fs::read(&manifest).unwrap();
    m.push(b'\n');
    std::fs::write(&manifest, m).unwrap();
    let (t, err, _) = call(
        92,
        "restore",
        serde_json::json!({"file": "forged.pgman-dump", "target": "local", "as": format!("{raw_copy}_f"), "create": true}),
        None,
    );
    assert!(err && t.contains("journal knows by its content"), "{t}");
    // A data file replaced while the operator reads, with one as good
    // (encrypted to the same key, a valid gzip, no rows): the restore
    // says so instead of loading it.
    {
        let dir = out.join("moved2.pgman-dump");
        let sealed = std::fs::read_to_string(dir.join("header.json"))
            .unwrap()
            .contains("\"seal\"");
        let data = dir.join("data/0001.copy.gz");
        let key = key.clone();
        *before_answer.borrow_mut() = Some(Box::new(move || {
            use std::io::Write;
            let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            let empty = gz.finish().unwrap();
            let f = std::fs::File::create(&data).unwrap();
            if sealed {
                let to: age::pq::Recipient = key.strip_prefix("age:").unwrap().parse().unwrap();
                let mut s = pgman::crypt::Sink::new(f, Some(&to)).unwrap();
                s.write_all(&empty).unwrap();
                s.finish().unwrap();
            } else {
                (&f).write_all(&empty).unwrap();
            }
        }));
    }
    let (t, err, _) = call(
        93,
        "restore",
        serde_json::json!({"file": "moved2.pgman-dump", "target": "local", "as": format!("{raw_copy}_d"), "create": true}),
        restore_yes.clone(),
    );
    assert!(
        err && t.contains("changed since the restore checked it"),
        "{t}"
    );
    let pg_dump = pgman::pgtool::find_tool("pg_dump", None).unwrap();
    assert!(std::process::Command::new(&pg_dump)
        .env("PGPASSWORD", "pgman_test")
        .args([
            "-h",
            "127.0.0.1",
            "-p",
            "55432",
            "-U",
            "pgman_test",
            "-Fc",
            "-f"
        ])
        .arg(out.join("theirs.dump"))
        .arg(&src)
        .status()
        .unwrap()
        .success());
    let (t, err, _) = call(
        11,
        "restore",
        serde_json::json!({"file": "theirs.dump", "target": "local", "as": format!("{raw_copy}y"), "create": true}),
        restore_yes.clone(),
    );
    assert!(err && t.contains("journal knows by its content"), "{t}");
    // A file edited while the question is open: the confirmation is for
    // what was shown, and the dump refuses the edit rather than use it.
    std::fs::write(
        &rules,
        "version = 1\n[tables.customers]\nnotes = \"null\"\n",
    )
    .unwrap();
    git(&["commit", "-q", "-am", "null notes"]);
    let shown = pgman::masking::archive::sha256_file(&rules).unwrap();
    {
        let (rules, git) = (rules.clone(), git);
        *before_answer.borrow_mut() = Some(Box::new(move || {
            std::fs::write(
                &rules,
                "version = 1\n[tables.customers]\nnotes = { rule = \"keep\", reason = \"codes only\" }\n",
            )
            .unwrap();
            git(&["commit", "-q", "-am", "keep notes"]);
        }));
    }
    let typed = Some(serde_json::json!({
        "action": "accept",
        "content": {"name": src.clone(), "reason": "APP-7 agent copy"}
    }));
    let (t, err, message) = call(12, "dump", masked.clone(), typed);
    assert!(message.contains(&format!("sha256 {shown}")), "{message}");
    assert!(err && t.contains("new or changed since"), "{t}");
    // The edit, keeping a column, asks again; a tick doesn't confirm it,
    // and records nothing.
    let changed = pgman::masking::archive::sha256_file(&rules).unwrap();
    assert_ne!(changed, shown);
    let (t, err, message) = call(13, "dump", masked.clone(), yes());
    assert!(err && t.contains("doesn't match"), "{t}");
    assert!(
        message.contains("customers.notes kept: codes only"),
        "{message}"
    );
    let list = std::fs::read_to_string(&confirmed_list).unwrap();
    assert!(!list.contains(&changed), "{list}");
    // That wrong answer came with Accept, so the operator is asked again;
    // a decline then is final.
    assert!(t.contains("only if the operator asks to retry"), "{t}");
    let decline = Some(serde_json::json!({"action": "decline"}));
    let (t, err, message) = call(14, "dump", masked.clone(), decline);
    assert!(!message.is_empty(), "asked again: {t}");
    assert!(err && t.contains("That answer is final"), "{t}");
    let (t, err, message) = call(15, "dump", masked.clone(), None);
    assert!(message.is_empty() && err, "a decline is final: {t}");
    drop(stdin);
    let _ = child.wait();
    for db in [
        masked_copy.clone(),
        raw_copy.clone(),
        format!("{raw_copy}x"),
        format!("{raw_copy}y"),
        format!("{raw_copy}_m"),
        format!("{raw_copy}_f"),
        format!("{raw_copy}_d"),
        src.clone(),
    ] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
}

/// pg_dump options leaving out what the other tests make and drop in
/// `pgman_test` while they run: a whole-database dump otherwise fails
/// when one of them goes mid-dump.
const OTHERS_TABLES: &str = "--exclude-table=pgman_it_*";
const OTHERS_SCHEMAS: &str = "--exclude-schema=pgman_it_*";

/// An encrypted environment's dumps, masked and raw, end to end: nothing
/// readable on disk but the header, a restore that opens them with the
/// operator's key and leaves no decrypted file behind, and a refusal
/// without the key, or with a header edited to say something else.
#[cfg(unix)]
#[test]
fn encrypted_dumps_round_trip_and_refuse_without_their_key() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (src, masked_copy, raw_copy) = (it_name("seal"), it_name("sealm"), it_name("sealr"));
    let (home, out) = dump_home("seal");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"prod-src\"\nurl = \"postgres://pgman_test@127.0.0.1:55433/{src}?sslmode=disable\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"local\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
        ),
    )
    .unwrap();
    let key = age_key(&home);
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        format!(
            "[[environments]]\nname = \"production\"\ndump = \"unmasked\"\nunattended = true\n\
             encrypt = \"{key}\"\nsource = {{ kind = \"static\", connections = [\"prod-src\"] }}\n"
        ),
    )
    .unwrap();
    for db in [&src, &masked_copy, &raw_copy] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    on(
        &src,
        "CREATE TABLE customers (id int PRIMARY KEY, email varchar(100), plan varchar(20))",
    )
    .unwrap();
    on(
        &src,
        "INSERT INTO customers VALUES (1, 'canary-seal@example.com', 'gold'), (2, 'b@example.com', 'free')",
    )
    .unwrap();
    // Production is read on the standby, so the restores go to a server
    // it doesn't reach.
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(standby_caught_up());
    let restore = |file: &std::path::Path, into: &str| {
        pgman_in(
            &home,
            &out,
            &[
                "restore",
                file.to_str().unwrap(),
                "local",
                "--as",
                into,
                "--create",
                "--yes",
            ],
        )
    };
    let readable_anywhere = |dir: &std::path::Path, needle: &[u8]| -> bool {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if std::fs::read(&p)
                    .unwrap()
                    .windows(needle.len())
                    .any(|w| w == needle)
                {
                    return true;
                }
            }
        }
        false
    };

    for (flag, copy) in [("--masked", &masked_copy), ("--unmasked", &raw_copy)] {
        let dumped = pgman_in(
            &home,
            &out,
            &["dump", "production", ".", flag, "--reason", "APP-101"],
        );
        let said = String::from_utf8_lossy(&dumped.stdout).into_owned();
        assert!(
            dumped.status.success(),
            "{flag}: {said}{}",
            String::from_utf8_lossy(&dumped.stderr)
        );
        assert!(said.contains("encrypted to age key"), "{flag}: {said}");
        let file =
            std::fs::canonicalize(out.join(format!("production-{src}-latest.pgman-dump"))).unwrap();
        // Nothing of the rows, the schema or the manifest is readable.
        for needle in [&b"customers"[..], b"gold", b"canary-seal"] {
            assert!(
                !readable_anywhere(&file, needle),
                "{flag}: {} readable in {}",
                String::from_utf8_lossy(needle),
                file.display()
            );
        }
        let r = restore(&file, copy);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&r.stdout),
            String::from_utf8_lossy(&r.stderr)
        );
        assert!(r.status.success(), "{flag}: {said}");
        assert!(
            said.contains("decrypted to a private file"),
            "{flag}: {said}"
        );
        let plans: Vec<String> = on(copy, "SELECT plan FROM customers ORDER BY id")
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(plans, ["gold", "free"], "{flag}");
        let canary: i64 = on(
            copy,
            "SELECT count(*) FROM customers WHERE email = 'canary-seal@example.com'",
        )
        .unwrap()[0]
            .get(0);
        assert_eq!(canary, if flag == "--masked" { 0 } else { 1 }, "{flag}");
        // No decrypted copy is left in the cache.
        let leftovers: Vec<_> = std::fs::read_dir(home.join(".cache/pgman"))
            .map(|d| {
                d.flatten()
                    .filter(|e| e.file_name().to_string_lossy().starts_with("restore-"))
                    .collect()
            })
            .unwrap_or_default();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    assert!(
        journal
            .lines()
            .filter(|l| l.contains(&format!("\"encrypted\":\"{key}\"")))
            .count()
            == 2,
        "{journal}"
    );

    // Without the key: nothing restored.
    let archive =
        std::fs::canonicalize(out.join(format!("production-{src}-latest.pgman-dump"))).unwrap();
    let keys = home.join(".config/pgman/keys");
    let away = home.join("keys-away");
    std::fs::rename(&keys, &away).unwrap();
    let r = restore(&archive, &format!("{raw_copy}x"));
    let err = String::from_utf8_lossy(&r.stderr).into_owned();
    assert!(
        !r.status.success() && err.contains("no key here opens this dump"),
        "{err}"
    );
    std::fs::rename(&away, &keys).unwrap();
    // A header edited to say it is masked: the encrypted manifest's copy
    // says otherwise.
    let header_path = archive.join("header.json");
    let mut header: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&header_path).unwrap()).unwrap();
    header["masked"] = serde_json::Value::Bool(true);
    std::fs::write(&header_path, header.to_string()).unwrap();
    let r = restore(&archive, &format!("{raw_copy}y"));
    let err = String::from_utf8_lossy(&r.stderr).into_owned();
    assert!(
        !r.status.success() && err.contains("disagrees with the manifest"),
        "{err}"
    );
    // A classic X25519 key, as dumps were encrypted to before 0.5.6:
    // environments.toml still loads, a dump to it is refused, nothing is
    // written, and the refusal says how to make a post-quantum key.
    // Random bytes, as crypt::tests::classic makes one.
    let classic = {
        use std::hash::{BuildHasher, Hasher};
        let mut bytes = Vec::new();
        while bytes.len() < 32 {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_usize(bytes.len());
            bytes.extend_from_slice(&h.finish().to_le_bytes());
        }
        let hrp = bech32::Hrp::parse("AGE-SECRET-KEY-").unwrap();
        bech32::encode_upper::<bech32::Bech32>(hrp, &bytes[..32]).unwrap()
    };
    let classic_public = {
        let dir = home.join(".config/pgman/keys");
        std::fs::write(dir.join("old.txt"), format!("{classic}\n")).unwrap();
        let o = pgman_in(&home, &out, &["key", "list"]);
        let said = String::from_utf8_lossy(&o.stdout).into_owned();
        let line = said
            .lines()
            .find(|l| l.starts_with("old "))
            .unwrap_or_else(|| panic!("{said}"));
        assert!(line.contains("classic: opens old dumps only"), "{line}");
        line.split_whitespace().nth(1).unwrap().to_string()
    };
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        format!(
            "[[environments]]\nname = \"production\"\ndump = \"unmasked\"\nunattended = true\n\
             encrypt = \"age:{classic_public}\"\nsource = {{ kind = \"static\", connections = [\"prod-src\"] }}\n"
        ),
    )
    .unwrap();
    let before = std::fs::read_dir(&out).unwrap().count();
    let r = pgman_in(
        &home,
        &out,
        &["dump", "production", ".", "--masked", "--reason", "APP-101"],
    );
    let err = String::from_utf8_lossy(&r.stderr).into_owned();
    assert!(
        !r.status.success() && err.contains("classic X25519") && err.contains("pgman key new"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_dir(&out).unwrap().count(),
        before,
        "nothing written"
    );
    for db in [
        src.clone(),
        masked_copy.clone(),
        raw_copy.clone(),
        format!("{raw_copy}x"),
        format!("{raw_copy}y"),
    ] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
}

/// A KMS environment's dump: a fresh key per dump, wrapped by `aws kms
/// encrypt` (the key on stdin, never an argument; the header's fields as
/// the encryption context) and unwrapped by `aws kms decrypt` to restore.
/// The `aws` here is a stand-in that "wraps" by base64.
#[cfg(unix)]
#[test]
fn a_kms_dump_wraps_its_key_and_restores_through_kms() {
    use std::os::unix::fs::PermissionsExt;
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (src, copy) = (it_name("kms"), it_name("kmscopy"));
    let (home, out) = dump_home("kms");
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"prod-src\"\nurl = \"postgres://pgman_test@127.0.0.1:55433/{src}?sslmode=disable\"\npassword_env = \"IT_PW\"\n\
             [[connections]]\nname = \"local\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/pgman_test?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        "[[environments]]\nname = \"production\"\nencrypt = \"kms:alias/pgman-dumps\"\n\
         source = { kind = \"static\", connections = [\"prod-src\"] }\n",
    )
    .unwrap();
    for db in [&src, &copy] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
    on("pgman_test", &format!("CREATE DATABASE {src}")).unwrap();
    on(
        &src,
        "CREATE TABLE widgets (id int PRIMARY KEY, colour varchar(10))",
    )
    .unwrap();
    on(&src, "INSERT INTO widgets VALUES (1, 'teal')").unwrap();
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(standby_caught_up());
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = home.join("aws.log");
    std::fs::write(
        bin.join("aws"),
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {log}\ncase \"$2\" in\n\
             encrypt|decrypt) base64 | tr -d '\\n' ;;\n\
             *) exit 1 ;;\n\
             esac\n",
            log = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(bin.join("aws"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let dumped = pgman_in_env(
        &home,
        &out,
        &[("PATH", &path)],
        &["dump", "production", ".", "--reason", "APP-102"],
    );
    let said = String::from_utf8_lossy(&dumped.stdout).into_owned();
    assert!(
        dumped.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&dumped.stderr)
    );
    assert!(
        said.contains("encrypted with KMS key alias/pgman-dumps"),
        "{said}"
    );
    let archive =
        std::fs::canonicalize(out.join(format!("production-{src}-latest.pgman-dump"))).unwrap();
    let header = std::fs::read_to_string(archive.join("header.json")).unwrap();
    assert!(
        header.contains("\"wrapped\"") && !header.contains("AGE-SECRET-KEY"),
        "{header}"
    );
    let r = pgman_in_env(
        &home,
        &out,
        &[("PATH", &path)],
        &[
            "restore",
            archive.to_str().unwrap(),
            "local",
            "--as",
            &copy,
            "--create",
            "--yes",
        ],
    );
    assert!(
        r.status.success(),
        "{}{}",
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&r.stderr)
    );
    let colour: String = on(&copy, "SELECT colour FROM widgets").unwrap()[0].get(0);
    assert_eq!(colour, "teal");
    let calls = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 2, "{calls}");
    assert!(
        lines[0]
            .starts_with("kms encrypt --key-id alias/pgman-dumps --plaintext fileb:///dev/stdin"),
        "{calls}"
    );
    assert!(
        lines[1].starts_with(
            "kms decrypt --key-id alias/pgman-dumps --ciphertext-blob fileb:///dev/stdin"
        ),
        "{calls}"
    );
    for l in &lines {
        assert!(
            l.contains("\"pgman:copy\":") && l.contains("\"pgman:protected\":\"true\""),
            "{l}"
        );
    }
    assert!(
        !calls.contains("AGE-SECRET-KEY"),
        "the key never on a command line"
    );
    for db in [&src, &copy] {
        let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    }
}

/// A protected environment's dump policy at the command line: with no
/// terminal a raw dump is refused unless the operator's own file says
/// `unattended = true`, a schema dump needs a reason, a project's cap
/// lowers what is allowed (and a broken project file refuses rather than
/// dropping its cap). Each dump and restore is journaled; `pgman copies`
/// lists them, `rm` deletes one and points `-latest` at the one left, and
/// `report` gives the account.
#[cfg(unix)]
#[test]
fn the_dump_policy_and_the_journal_from_the_command_line() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out) = dump_home("policy");
    let envs_path = home.join(".config/pgman/environments.toml");
    // Its own database, on the standby: a whole-database dump of the
    // shared one races the other tests' DDL, and restoring into the
    // primary isn't into the protected server.
    let db = it_name("policydb");
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
    on("pgman_test", &format!("CREATE DATABASE {db}")).unwrap();
    on(&db, "CREATE TABLE t (id serial PRIMARY KEY, note text)").unwrap();
    on(&db, "INSERT INTO t (note) VALUES ('x')").unwrap();
    let mut conns = std::fs::read_to_string(home.join(".config/pgman/connections.toml")).unwrap();
    conns.push_str(&format!(
        "[[connections]]\nname = \"policy-replica\"\nurl = \"postgres://pgman_test@127.0.0.1:55433/{db}?sslmode=disable\"\npassword_env = \"IT_PW\"\nrole = \"replica\"\n"
    ));
    std::fs::write(home.join(".config/pgman/connections.toml"), conns).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let started = std::time::Instant::now();
    while rt.block_on(async {
        let dsn =
            format!("host=127.0.0.1 port=55433 user=pgman_test password=pgman_test dbname={db}");
        match tokio_postgres::connect(&dsn, tokio_postgres::NoTls).await {
            Ok((c, conn)) => {
                tokio::spawn(conn);
                c.query("SELECT 1 FROM t", &[]).await.is_err()
            }
            Err(_) => true,
        }
    }) {
        assert!(started.elapsed().as_secs() < 30, "never replicated");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let base = "[[environments]]\nname = \"production\"\nsource = { kind = \"static\", connections = [\"policy-replica\"] }\n";
    std::fs::write(&envs_path, base).unwrap();
    let copy = it_name("policycopy");
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy}"));
    let run = |args: &[&str]| {
        let o = pgman_in(&home, &out, args);
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    let files = || {
        let mut f: Vec<String> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        f.sort();
        f
    };

    // A restore into it is refused as protected — not as "it lists only
    // replicas", which invites adding the primary.
    std::fs::write(out.join("any.dump"), b"").unwrap();
    for into in ["production", "policy-replica"] {
        let (code, _, err) = run(&["restore", "any.dump", into, "--yes"]);
        assert_eq!(code, Some(1), "{err}");
        assert!(
            err.contains("never restores into a protected database"),
            "{into}: {err}"
        );
    }
    std::fs::remove_file(out.join("any.dump")).unwrap();

    // Its rows are encrypted: until it says to what, a masked dump (its
    // default) is refused, saying how.
    let (code, _, err) = run(&["dump", "production", ".", "--reason", "APP-5"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains("encrypt = \"kms:alias/") && err.contains("pgman key new"),
        "{err}"
    );
    let key = age_key(&home);
    let base = format!("{base}encrypt = \"{key}\"\n");
    std::fs::write(&envs_path, &base).unwrap();

    // Protected: masked by default, raw only once the operator says so.
    let (code, _, err) = run(&["dump", "production", ".", "--unmasked", "--reason", "APP-6"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains("leave out --unmasked") && err.contains("dump = \"unmasked\" on production"),
        "{err}"
    );
    std::fs::write(&envs_path, format!("{base}dump = \"unmasked\"\n")).unwrap();
    let (code, _, err) = run(&["dump", "production", ".", "--unmasked"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains("no terminal") && err.contains("unattended = true"),
        "{err}"
    );
    let (code, _, err) = run(&["dump", "production", ".", "--schema-only"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains("takes a reason") && err.contains("--ticket"),
        "{err}"
    );
    assert!(files().is_empty(), "{:?}", files());

    let (code, said, err) = run(&[
        "dump",
        "production",
        ".",
        "--schema-only",
        "--ticket",
        "APP-7",
        "--",
        OTHERS_TABLES,
        OTHERS_SCHEMAS,
    ]);
    assert_eq!(code, Some(0), "{err}");
    assert!(said.contains("in the journal: pgman copies"), "{said}");
    // The stamp is to the second: the next dump gets its own name.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(
        &envs_path,
        format!("{base}dump = \"unmasked\"\nunattended = true\n"),
    )
    .unwrap();
    let (code, _, err) = run(&[
        "dump",
        "production",
        ".",
        "--unmasked",
        "--reason",
        "APP-8 nightly refresh",
        "--",
        OTHERS_TABLES,
        OTHERS_SCHEMAS,
    ]);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("This is a raw copy"), "{err}");
    // The schema plain (no rows, nothing encrypted), the raw copy an
    // encrypted archive: each with its own -latest link.
    assert_eq!(files().len(), 4, "two dumps and two links: {:?}", files());

    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    let events: Vec<serde_json::Value> = journal
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.len(), 2, "{journal}");
    assert_eq!(events[0]["mode"], "schema");
    assert_eq!(events[0]["ticket"], "APP-7");
    assert_eq!(events[0]["protected"], true);
    assert_eq!(events[0]["via"], "cli");
    assert_eq!(events[1]["mode"], "raw");
    assert_eq!(events[1]["via"], "unattended");
    assert_eq!(events[1]["ticket"], "APP-8");
    // Names and times, never a connection string or a secret.
    assert!(
        !journal.contains("postgres://") && !journal.contains("IT_PW"),
        "{journal}"
    );
    let raw_id = events[1]["copy"].as_str().unwrap().to_string();
    let raw_file = events[1]["file"].as_str().unwrap().to_string();
    let schema_file = events[0]["file"].as_str().unwrap().to_string();

    let (code, said, err) = run(&["copies"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        said.contains("schema, protected") && said.contains("raw, protected"),
        "{said}"
    );
    assert!(
        said.contains(&raw_id[..8]) && said.contains("APP-8"),
        "{said}"
    );

    let (code, _, err) = run(&[
        "restore",
        &raw_file,
        "local-primary",
        "--as",
        &copy,
        "--create",
        "--yes",
    ]);
    assert_eq!(code, Some(0), "{err}");
    let (_, said, _) = run(&["copies", "show", &raw_id[..8]]);
    assert!(
        said.contains(&format!("restored  into {copy} on 127.0.0.1:55432")),
        "{said}"
    );

    let latest = out.join(format!("production-{db}-latest.pgman-dump"));
    assert_eq!(
        std::fs::read_link(&latest).unwrap().to_string_lossy(),
        std::path::Path::new(&raw_file)
            .file_name()
            .unwrap()
            .to_string_lossy()
    );
    let (code, said, err) = run(&["copies", "rm", &raw_id[..8], "--yes"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        said.contains("deleted") && said.contains("removed"),
        "{said}"
    );
    assert!(
        said.contains(&format!("dropped {copy} on")),
        "the database restored from it: {said}"
    );
    assert!(on(
        "pgman_test",
        &format!("SELECT 1 FROM pg_database WHERE datname = '{copy}'")
    )
    .unwrap()
    .is_empty());
    assert!(!std::path::Path::new(&raw_file).exists());
    assert!(
        std::fs::symlink_metadata(&latest).is_err(),
        "its link went with it"
    );
    assert_eq!(
        std::fs::read_link(out.join(format!("production-{db}-latest.dump")))
            .unwrap()
            .to_string_lossy(),
        std::path::Path::new(&schema_file)
            .file_name()
            .unwrap()
            .to_string_lossy()
    );
    let (code, _, err) = run(&["copies", "rm", &raw_id[..8], "--yes"]);
    assert_eq!(code, Some(1));
    assert!(err.contains("deleted already"), "{err}");

    let (_, said, _) = run(&["copies", "report", "--format", "markdown"]);
    assert!(
        said.contains("| production | schema, protected |"),
        "{said}"
    );
    assert!(said.contains("| APP-8 nightly refresh |"), "{said}");
    assert!(
        said.contains(&format!("restored into {copy}")) && said.contains("(with pgman copies rm)"),
        "{said}"
    );

    // A project's cap lowers it; a broken project file refuses.
    std::fs::create_dir_all(out.join(".pgman")).unwrap();
    std::fs::write(
        out.join(".pgman/pgman.toml"),
        "[dumps.environments.production]\ndump = \"schema\"\n",
    )
    .unwrap();
    let (code, _, err) = run(&["dump", "production", ".", "--unmasked", "--reason", "APP-9"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains("caps production at dump = \"schema\""),
        "{err}"
    );
    std::fs::write(
        out.join(".pgman/pgman.toml"),
        "[dumps.environments.production]\ndump = \"some\"\n",
    )
    .unwrap();
    let (code, _, err) = run(&["dump", "production", ".", "--reason", "APP-9"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains("can't be read") && err.contains("fix it first"),
        "{err}"
    );
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {copy}"));
    let _ = on("pgman_test", &format!("DROP DATABASE IF EXISTS {db}"));
}

/// An environment with `journal = { group = … }` sends its journal
/// events to CloudWatch through the aws CLI (a fake one here, recording
/// its calls): after the dump, with the sender's ARN, the file's name
/// and not its path, no server address. A send that fails doesn't fail
/// the dump; the event waits, is sent by the next `pgman copies`, and
/// only once.
#[cfg(unix)]
#[test]
fn journal_events_go_to_cloudwatch_and_wait_when_they_cant() {
    use std::os::unix::fs::PermissionsExt;
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out) = dump_home("cloudwatch");
    std::fs::write(
        home.join(".config/pgman/environments.toml"),
        "[[environments]]\nname = \"production\"\njournal = { group = \"/pgman/dumps\", region = \"eu-west-2\" }\n\
         source = { kind = \"static\", connections = [\"local-replica\"] }\n",
    )
    .unwrap();
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = home.join("aws.log");
    let state = home.join("aws-state");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(
        bin.join("aws"),
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {log}\ncase \"$2\" in\n\
             get-caller-identity) echo arn:aws:sts::123456789012:assumed-role/dev/ava ;;\n\
             create-log-stream) if [ -f {st}/stream ]; then echo 'An error occurred (ResourceAlreadyExistsException)' >&2; exit 254; fi; touch {st}/stream ;;\n\
             put-log-events) if [ -f {st}/deny ]; then echo 'An error occurred (AccessDeniedException)' >&2; exit 254; fi; echo '{{}}' ;;\n\
             esac\n",
            log = log.display(),
            st = state.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(bin.join("aws"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run = |args: &[&str]| {
        let o = pgman_in_env(&home, &out, &[("PATH", &path)], args);
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    let calls = || std::fs::read_to_string(&log).unwrap_or_default();

    std::fs::write(state.join("deny"), "").unwrap();
    let (code, said, err) = run(&[
        "dump",
        "production",
        ".",
        "--schema-only",
        "--ticket",
        "APP-7",
        "--",
        OTHERS_TABLES,
        OTHERS_SCHEMAS,
    ]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        said.contains("1 journal event is not yet in CloudWatch")
            && said.contains("AccessDeniedException"),
        "{said}"
    );
    assert!(
        out.read_dir().unwrap().count() >= 2,
        "the dump is there all the same"
    );

    std::fs::remove_file(state.join("deny")).unwrap();
    let (code, _, err) = run(&["copies"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(!err.contains("not yet in CloudWatch"), "{err}");
    let sent = calls();
    let puts: Vec<&str> = sent
        .lines()
        .filter(|l| l.starts_with("logs put-log-events"))
        .collect();
    assert_eq!(puts.len(), 2, "one refused, one sent: {sent}");
    let put = puts[1];
    assert!(
        put.contains("--log-group-name /pgman/dumps --log-stream-name m-"),
        "{put}"
    );
    assert!(put.contains("--region eu-west-2"), "{put}");
    assert!(
        put.contains("APP-7") && put.contains("assumed-role/dev/ava"),
        "{put}"
    );
    assert!(
        put.contains("production-pgman_test-"),
        "the file's name: {put}"
    );
    assert!(
        !put.contains(&out.display().to_string()) && !put.contains("127.0.0.1"),
        "no path, no server: {put}"
    );

    // Sent once: nothing new, no call.
    let before = calls().lines().count();
    let (code, _, _) = run(&["copies"]);
    assert_eq!(code, Some(0));
    assert_eq!(calls().lines().count(), before, "{}", calls());

    // A delete goes straight away, under its dump's environment.
    let journal = std::fs::read_to_string(home.join(".local/share/pgman/journal.jsonl")).unwrap();
    let first: serde_json::Value = serde_json::from_str(journal.lines().next().unwrap()).unwrap();
    let id = first["copy"].as_str().unwrap()[..8].to_string();
    let (code, _, err) = run(&["copies", "rm", &id, "--yes"]);
    assert_eq!(code, Some(0), "{err}");
    let last = calls();
    let last_put = last
        .lines()
        .rfind(|l| l.starts_with("logs put-log-events"))
        .unwrap();
    assert!(
        last_put.contains("\\\"event\\\":\\\"delete\\\""),
        "{last_put}"
    );
}

/// A dump whose user can't read everything is refused before pg_dump
/// starts, naming what; with --skip-unreadable it leaves exactly those
/// out and says so, and what it can read is in the dump. What pg_dump
/// fails on is what counts: no SELECT, no USAGE on the schema, row-level
/// security, an unreadable large object — and a sequence a readable
/// table owns, which can't be left out at all. A view it can't select
/// from is no obstacle (pg_dump reads its definition, not its rows).
#[cfg(unix)]
#[test]
fn a_dump_refuses_what_it_cant_read_unless_told_to_skip_it() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out) = dump_home("dump-unreadable");
    let db = it_name("unread");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let in_db = |sql: &str| {
        let sql = sql.to_string();
        let db = db.clone();
        rt.block_on(async move { raw(&db).await.batch_execute(&sql).await.unwrap() })
    };
    rt.block_on(async {
        let c = raw("pgman_test").await;
        let _ = c
            .batch_execute(&format!("DROP DATABASE IF EXISTS {db}"))
            .await;
        c.batch_execute(&format!("CREATE DATABASE {db}"))
            .await
            .unwrap();
    });
    shared_role("pgman_lim", "pgman_lim");
    in_db(
        "CREATE TABLE open_t (id serial, v text); INSERT INTO open_t (v) VALUES ('a'); \
         CREATE TABLE closed_t (id serial); CREATE VIEW closed_v AS SELECT * FROM closed_t; \
         GRANT SELECT ON SEQUENCE closed_t_id_seq TO pgman_lim; \
         CREATE TABLE rls_part (id int) PARTITION BY LIST (id); \
         CREATE TABLE rls_part_1 PARTITION OF rls_part FOR VALUES IN (1); \
         ALTER TABLE rls_part ENABLE ROW LEVEL SECURITY; GRANT SELECT ON rls_part, rls_part_1 TO pgman_lim; \
         CREATE TABLE forced (id int); ALTER TABLE forced OWNER TO pgman_lim; \
         ALTER TABLE forced ENABLE ROW LEVEL SECURITY; ALTER TABLE forced FORCE ROW LEVEL SECURITY; \
         CREATE SCHEMA hidden; CREATE TABLE hidden.h (id int); \
         CREATE TABLE rls_t (id int); ALTER TABLE rls_t ENABLE ROW LEVEL SECURITY; \
         CREATE TABLE log_p (id int) PARTITION BY RANGE (id); \
         CREATE TABLE log_p_1 PARTITION OF log_p FOR VALUES FROM (0) TO (10); \
         CREATE TABLE log_p_2 PARTITION OF log_p FOR VALUES FROM (10) TO (20); \
         SELECT lo_create(0); \
         GRANT SELECT ON open_t, rls_t, hidden.h TO pgman_lim",
    );
    let url = format!("postgres://pgman_lim:pgman_lim@127.0.0.1:55432/{db}?sslmode=disable");
    let dump = |extra: &[&str]| {
        let mut a = vec!["dump", url.as_str(), "x.dump"];
        a.extend_from_slice(extra);
        pgman_in(&home, &out, &a)
    };
    for flags in [&[][..], &["--skip-unreadable"]] {
        let o = dump(flags);
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success());
        assert!(
            stderr.contains("can read these tables but not their sequences: public.open_t_id_seq (of public.open_t)"),
            "{flags:?}: {stderr}"
        );
        assert!(
            !stderr.contains("pg_dump: error"),
            "refused before pg_dump ran: {stderr}"
        );
    }
    in_db("GRANT SELECT ON SEQUENCE open_t_id_seq TO pgman_lim");
    let o = dump(&[]);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    for want in [
        "8 object(s) (5 tables, 2 partitions, 1 sequence; ",
        // Partitions counted under their parent, never named.
        "public.log_p: 2 partitions",
        "public.forced",
        "its table is left out",
        "no SELECT",
        "no USAGE on its schema",
        "row-level security",
        "public.closed_t",
        "hidden.h",
        "public.rls_t",
        "and 1 large object(s)",
    ] {
        assert!(stderr.contains(want), "{want}: {stderr}");
    }
    assert!(!stderr.contains("closed_v"), "a view isn't read: {stderr}");
    assert!(!stderr.contains("log_p_1"), "{stderr}");
    assert!(
        !stderr.contains("rls_part"),
        "a partitioned parent's policy doesn't stop pg_dump: {stderr}"
    );
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);

    let o = dump(&["--skip-unreadable", "--format", "plain"]);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr),
    );
    assert!(o.status.success(), "{stderr}");
    assert!(
        stdout.contains("note: left out 8 object(s) pgman_lim can't read"),
        "{stdout}"
    );
    assert!(
        stdout.contains("note: left out the large objects"),
        "{stdout}"
    );
    let sql = std::fs::read_to_string(out.join("x.dump")).unwrap();
    assert!(sql.contains("CREATE TABLE public.open_t"), "{sql}");
    assert!(
        sql.contains("CREATE TABLE public.rls_part_1"),
        "the leaf is kept: {sql}"
    );
    assert!(
        !sql.contains("closed_t_id_seq"),
        "its table's sequence goes with it"
    );
    assert!(
        sql.contains("CREATE VIEW public.closed_v"),
        "the view's definition is kept"
    );
    assert!(
        !sql.contains("CREATE TABLE public.closed_t") && !sql.contains("CREATE TABLE hidden.h")
    );
    rt.block_on(async {
        let _ = raw("pgman_test")
            .await
            .batch_execute(&format!("DROP DATABASE IF EXISTS {db}"))
            .await;
    });
}

/// The path a real environment takes: the password from a Secrets
/// Manager secret (the fake aws CLI), the database behind an ssh bastion
/// (a fake ssh whose forward reaches the compose server whatever host it
/// is asked for). The database's own host doesn't resolve, so the dump
/// and the restore can only have gone through the tunnel; the restore,
/// being remote, needs --allow-remote.
#[cfg(unix)]
#[test]
fn dump_and_restore_go_through_the_tunnel_with_the_secrets_password() {
    use std::os::unix::fs::PermissionsExt;
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out) = dump_home("dump-tunnel");
    let bin = home.join("tunnelssh");
    std::fs::create_dir_all(&bin).unwrap();
    let ssh_log = home.join("tunnel-ssh.log");
    let _ = std::fs::remove_file(&ssh_log);
    std::fs::write(
        bin.join("ssh"),
        format!(
            r#"#!/usr/bin/env python3
import socket, sys, threading
open({log:?}, "a").write(" ".join(sys.argv[1:]) + "\n")
fwd = sys.argv[sys.argv.index("-L") + 1].split(":")
lport, port = int(fwd[1]), int(fwd[3])
srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", lport)); srv.listen(16)
def pipe(a, b):
    try:
        while True:
            d = a.recv(65536)
            if not d: break
            b.sendall(d)
    except OSError: pass
    finally:
        for s in (a, b):
            try: s.close()
            except OSError: pass
while True:
    c, _ = srv.accept()
    u = socket.create_connection(("127.0.0.1", port))
    threading.Thread(target=pipe, args=(c, u), daemon=True).start()
    threading.Thread(target=pipe, args=(u, c), daemon=True).start()
"#,
            log = ssh_log.display().to_string()
        ),
    )
    .unwrap();
    std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let (aws_path, aws_log) = fake_aws(&home);
    let mut path = std::ffi::OsString::from(&bin);
    path.push(":");
    path.push(&aws_path);
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        "[[connections]]\nname = \"far\"\nurl = \"postgres://db.pgman-test.invalid:55432/pgman_test?sslmode=disable\"\n\
         ssh_tunnel = \"ec2-user@bastion.pgman-test.invalid\"\nsecret = \"test/database/pgman/credentials\"\n\
         aws_region = \"us-west-1\"\naws_account = \"210987654321\"\n",
    )
    .unwrap();
    let t = it_name("tunnel_t");
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {t}"));
    on("pgman_test", &format!("CREATE TABLE {t} (id int)")).unwrap();
    on(
        "pgman_test",
        &format!("INSERT INTO {t} SELECT generate_series(1, 5)"),
    )
    .unwrap();
    let vars = [
        ("PATH", path.to_str().unwrap()),
        ("FAKE_AWS_ACCOUNT", "210987654321"),
    ];
    let o = pgman_in_env(
        &home,
        &out,
        &vars,
        &["dump", "far", "t.dump", "--", &format!("--table={t}")],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{stderr}");
    let launches = std::fs::read_to_string(&ssh_log).unwrap();
    assert!(
        launches.contains("db.pgman-test.invalid:55432")
            && launches.contains("bastion.pgman-test.invalid"),
        "{launches}"
    );
    let calls = std::fs::read_to_string(&aws_log).unwrap();
    assert!(
        calls.contains(
            "secretsmanager get-secret-value --secret-id test/database/pgman/credentials"
        ),
        "{calls}"
    );
    assert!(out.join("t.dump").is_file());

    let copy = it_name("tunnel_copy");
    let o = pgman_in_env(
        &home,
        &out,
        &vars,
        &[
            "restore", "t.dump", "far", "--as", &copy, "--create", "--yes",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        stderr.contains("isn't on this machine") && stderr.contains("through an ssh tunnel"),
        "{stderr}"
    );
    let o = pgman_in_env(
        &home,
        &out,
        &vars,
        &[
            "restore",
            "t.dump",
            "far",
            "--as",
            &copy,
            "--create",
            "--allow-remote",
            "--yes",
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(count_in(&copy, &t), Ok(5));
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// SIGTERM (a `kill`, or the terminal's hangup) stops a dump the way
/// Ctrl-C does: pg_dump killed, its partial file removed, the file it
/// would have replaced left as it was.
#[cfg(unix)]
#[test]
fn a_dump_stopped_by_sigterm_cleans_up_like_ctrl_c() {
    if !have_pg_dump() {
        eprintln!("skipped: no pg_dump");
        return;
    }
    let (home, out) = dump_home("dump-sigterm");
    let t = it_name("sigterm_t");
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {t}"));
    on("pgman_test", &format!("CREATE TABLE {t} (id int)")).unwrap();
    std::fs::write(out.join("keep.dump"), "the good one").unwrap();
    // Hold the table so pg_dump waits on its lock, still running.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let holder = rt.block_on(async {
        let c = raw("pgman_test").await;
        c.batch_execute(&format!("BEGIN; LOCK {t} IN ACCESS EXCLUSIVE MODE"))
            .await
            .unwrap();
        c
    });
    let child = pgman()
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("IT_PW", "pgman_test")
        .current_dir(&out)
        .args([
            "dump",
            "local-primary",
            "keep.dump",
            "--",
            &format!("--table={t}"),
        ])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while !std::fs::read_dir(&out).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".partial-")
    }) {
        assert!(started.elapsed().as_secs() < 15, "pg_dump never started");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::thread::sleep(std::time::Duration::from_millis(500));
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let o = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success());
    assert!(
        stderr.contains("stopped (Ctrl-C, or the process was signalled)"),
        "{stderr}"
    );
    let names: Vec<String> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["keep.dump".to_string()], "no partial left");
    assert_eq!(
        std::fs::read_to_string(out.join("keep.dump")).unwrap(),
        "the good one"
    );
    // Its backend waits on the lock until it is released, then finds
    // the client gone.
    rt.block_on(async { holder.batch_execute("ROLLBACK").await.unwrap() });
    let waited = std::time::Instant::now();
    while !on(
        "pgman_test",
        &format!(
            "SELECT 1 FROM pg_stat_activity WHERE application_name = 'pgman-dump' AND query LIKE '%{t}%'"
        ),
    )
    .unwrap()
    .is_empty()
    {
        assert!(waited.elapsed().as_secs() < 15, "pg_dump's session outlived it");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// The profile's statement timeout applies to a script's statements but
/// not to what can't run in a transaction: a concurrent index build on a
/// table too big for the timeout finishes, and a sleep past it doesn't.
#[cfg(unix)]
#[test]
fn a_concurrent_index_build_isnt_cut_short_by_the_statement_timeout() {
    let (home, out) = run_home("run-untimed");
    std::fs::write(
        home.join(".config/pgman/safety.toml"),
        "[default]\nread_only = false\nstatement_timeout_ms = 200\n",
    )
    .unwrap();
    // Its own database: CREATE INDEX CONCURRENTLY waits for every older
    // transaction in the database, and the parallel suite always has one.
    let (t, db) = (it_name("untimed"), it_name("untimed_db"));
    let _ = on(
        "pgman_test",
        &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
    );
    on("pgman_test", &format!("CREATE DATABASE {db}")).unwrap();
    // Dropped however the test ends: its name has the pid in it, so a
    // failed run's would be left behind.
    struct DropDb(String);
    impl Drop for DropDb {
        fn drop(&mut self) {
            let _ = on(
                "pgman_test",
                &format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.0),
            );
        }
    }
    let _drop = DropDb(db.clone());
    let conns = home.join(".config/pgman/connections.toml");
    let mut text = std::fs::read_to_string(&conns).unwrap();
    text.push_str(&format!(
        "[[connections]]\nname = \"own\"\nurl = \"postgres://pgman_test@127.0.0.1:55432/{db}?sslmode=disable\"\npassword_env = \"IT_PW\"\n"
    ));
    std::fs::write(&conns, text).unwrap();
    on(
        &db,
        &format!("CREATE TABLE {t} AS SELECT g AS id, md5(g::text) AS v FROM generate_series(1, 1000000) g"),
    )
    .unwrap();
    std::fs::write(out.join("slow.sql"), "SELECT pg_sleep(1);\n").unwrap();
    let o = pgman_in(&home, &out, &["run", "own", "slow.sql", "--yes"]);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        stderr.contains("statement timeout"),
        "the profile's limit applies: {stderr}"
    );
    std::fs::write(
        out.join("index.sql"),
        format!("CREATE INDEX CONCURRENTLY {t}_v ON {t} (v);\n"),
    )
    .unwrap();
    let o = pgman_in(&home, &out, &["run", "own", "index.sql", "--yes"]);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{stderr}");
    let valid: bool = on(
        &db,
        &format!("SELECT indisvalid FROM pg_index WHERE indexrelid = '{t}_v'::regclass"),
    )
    .unwrap()[0]
        .get(0);
    assert!(valid, "built, not left INVALID");
}

/// The formula's wrapper names its libpq in PGMAN_PG_BIN: that pg_dump is
/// the one run, and says where it came from; --pg-bin still wins.
#[cfg(unix)]
#[test]
fn pgman_pg_bin_names_the_tools_and_pg_bin_wins() {
    let (home, out) = dump_home("dump-pg-bin-var");
    let via_var = fake_pg_dump(&home, "18.4", "echo var > /dev/null");
    let o = pgman_in_env(
        &home,
        &out,
        &[("PGMAN_PG_BIN", via_var.to_str().unwrap())],
        &["dump", "local-primary", "v.dump"],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "(PGMAN_PG_BIN: {}",
            via_var.join("pg_dump").display()
        )),
        "{stderr}"
    );
    let other = home.join("other-bin");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::copy(via_var.join("pg_dump"), other.join("pg_dump")).unwrap();
    let o = pgman_in_env(
        &home,
        &out,
        &[("PGMAN_PG_BIN", via_var.to_str().unwrap())],
        &[
            "dump",
            "local-primary",
            "w.dump",
            "--pg-bin",
            other.to_str().unwrap(),
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("(--pg-bin: "), "{stderr}");
}

/// The slow-queries panel reads `pg_stat_statements` on both sides of
/// PostgreSQL 13's rename (`total_time` → `total_exec_time`). The
/// compose server has no pg_stat_statements, so a temporary table of
/// that name, which the session finds first, stands in for each
/// version's view.
#[tokio::test]
async fn slow_queries_read_pg_stat_statements_before_and_after_pg13() {
    let c = raw_client().await;
    for (what, times) in [
        ("12", "total_time float8, mean_time float8"),
        ("13", "total_exec_time float8, mean_exec_time float8"),
    ] {
        c.batch_execute(&format!(
            "DROP TABLE IF EXISTS pg_temp.pg_stat_statements; \
             CREATE TEMP TABLE pg_stat_statements (query text, calls int8, {times}, rows int8); \
             INSERT INTO pg_temp.pg_stat_statements VALUES \
               ('SELECT quick', 9, 1.5, 0.5, 9), ('SELECT slow', 3, 900.5, 300.25, 30), \
               ('/* pgman:slow */ SELECT itself', 1, 5000, 5000, 1)"
        ))
        .await
        .unwrap();
        let grid = pgman::conn::run_query(&c, pgman::query::slow_queries::PANEL_SQL)
            .await
            .unwrap_or_else(|e| panic!("PostgreSQL {what}'s columns: {e}"));
        let got: Vec<(String, i64, f64, f64)> = pgman::query::slow_queries::parse(&grid)
            .into_iter()
            .map(|r| (r.query, r.calls, r.total_ms, r.mean_ms))
            .collect();
        assert_eq!(
            got,
            vec![
                ("SELECT slow".to_string(), 3, 900.5, 300.25),
                ("SELECT quick".to_string(), 9, 1.5, 0.5)
            ],
            "PostgreSQL {what}'s columns"
        );
    }
}

/// The schema wizard leaves alone what is in a schema an extension made
/// (TimescaleDB's `_timescaledb_internal` chunks were dozens of
/// findings). `ALTER EXTENSION plpgsql ADD SCHEMA` makes one without
/// installing anything, in a scratch database.
#[test]
fn the_schema_wizard_skips_an_extensions_schemas() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let db = it_name("extlint");
        let admin = raw("pgman_test").await;
        for sql in [
            format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
            format!("CREATE DATABASE {db}"),
        ] {
            admin.batch_execute(&sql).await.unwrap();
        }
        raw(&db)
            .await
            .batch_execute(
                "CREATE SCHEMA ext_own; CREATE SCHEMA team; \
                 CREATE TABLE ext_own.\"Chunk\" (k int, v int); \
                 CREATE TABLE ext_own.parent (k int PRIMARY KEY); \
                 CREATE TABLE ext_own.child (k int REFERENCES ext_own.parent); \
                 CREATE TABLE team.\"Loose\" (k int, v int); \
                 CREATE TABLE team.parent (k int PRIMARY KEY); \
                 CREATE TABLE team.child (k int REFERENCES team.parent); \
                 CREATE TABLE team.indexed (k int REFERENCES team.parent); \
                 CREATE INDEX ON team.indexed (k); \
                 ALTER EXTENSION plpgsql ADD SCHEMA ext_own",
            )
            .await
            .unwrap();
        let dsn = DSN.replace("/pgman_test?", &format!("/{db}?"));
        let client = probe_client(&dsn).await;
        let cache = pgman::query::schema::fetch(&client).await;
        assert!(
            cache.extension_schemas.contains("ext_own"),
            "{:?}",
            cache.extension_schemas
        );
        let mut found = pgman::query::lint::run_all(&cache);
        found.extend(pgman::query::lint::fetch_live(&client).await.unwrap());
        let objects: Vec<String> = found
            .iter()
            .map(|f| format!("{} {}", f.code, f.object))
            .collect();
        assert!(
            !objects.iter().any(|o| o.contains("ext_own")),
            "{objects:#?}"
        );
        // The team's own schema, the same shapes, is still looked at.
        for want in ["LINT001 team.Loose", "team.child"] {
            assert!(
                objects.iter().any(|o| o.contains(want)),
                "{want}: {objects:#?}"
            );
        }
        // A foreign key whose column leads an index is covered.
        assert!(
            !objects
                .iter()
                .any(|o| o.starts_with("LINT101 team.indexed")),
            "{objects:#?}"
        );
        drop(client);
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))
            .await
            .unwrap();
    });
}

/// A masked plan stops at a column a validated CHECK constraint names
/// when its masked value may fail it: the restore would stop part-way.
#[test]
fn a_masked_value_a_check_constraint_may_refuse_stops_the_plan() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let db = it_name("checks");
        let admin = raw("pgman_test").await;
        for sql in [
            format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
            format!("CREATE DATABASE {db}"),
        ] {
            admin.batch_execute(&sql).await.unwrap();
        }
        let dsn = DSN.replace("/pgman_test?", &format!("/{db}?"));
        // wage is pay, nulled; NOT NULL makes it 0, which wage > 0 refuses.
        // A NOT VALID constraint isn't checked against restored rows.
        raw(&db)
            .await
            .batch_execute(
                "CREATE TABLE pay_rates (id int PRIMARY KEY, wage numeric NOT NULL \
                   CONSTRAINT c_wage CHECK (wage > 0), salary numeric NOT NULL); \
                 ALTER TABLE pay_rates ADD CONSTRAINT c_salary CHECK (salary > 0) NOT VALID; \
                 CREATE DOMAIN nonempty AS text CONSTRAINT nonempty_check CHECK (VALUE <> ''); \
                 CREATE DOMAIN reference AS nonempty; \
                 CREATE TABLE payees (id int PRIMARY KEY, notes reference NOT NULL)",
            )
            .await
            .unwrap();
        let client = probe_client(&dsn).await;
        let catalog = pgman::query::masking::catalog(&client).await.unwrap();
        assert_eq!(catalog.checks.len(), 2, "{:?}", catalog.checks);
        assert_eq!(catalog.checks[0].table, "public.pay_rates");
        assert_eq!(catalog.checks[0].columns, ["wage"]);
        // A domain's, under the domain over it, names the column.
        assert_eq!(catalog.checks[1].table, "public.payees");
        assert_eq!(catalog.checks[1].columns, ["notes"]);
        assert_eq!(catalog.checks[1].definition, "CHECK ((notes <> ''::text))");
        let plan =
            pgman::masking::classify::plan(&catalog, &pgman::masking::rules::RuleSet::default());
        assert_eq!(plan.problems.len(), 2, "{:?}", plan.problems);
        assert!(
            plan.problems[0].starts_with("public.pay_rates.wage: the empty value standing in for NULL may fail its CHECK constraint c_wage, CHECK ((wage > (0)::numeric))"),
            "{:?}",
            plan.problems
        );
        assert!(
            plan.problems[1].starts_with("public.payees.notes: the empty value standing in for NULL may fail its CHECK constraint nonempty_check"),
            "{:?}",
            plan.problems
        );
        drop(client);
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))
            .await
            .unwrap();
    });
}

/// A masked plan stops at a TimescaleDB hypertable, whose compressed
/// rows a masked copy would leave out. The compose server has no
/// TimescaleDB: a scratch database with its catalog table stands in.
#[test]
fn a_masked_plan_stops_at_a_timescaledb_hypertable() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let db = it_name("hyper");
        let admin = raw("pgman_test").await;
        for sql in [
            format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
            format!("CREATE DATABASE {db}"),
        ] {
            admin.batch_execute(&sql).await.unwrap();
        }
        let dsn = DSN.replace("/pgman_test?", &format!("/{db}?"));
        raw(&db)
            .await
            .batch_execute("CREATE TABLE metrics (at timestamptz, v float8)")
            .await
            .unwrap();
        let plan = |catalog| {
            pgman::masking::classify::plan(&catalog, &pgman::masking::rules::RuleSet::default())
        };
        let client = probe_client(&dsn).await;
        let before = plan(pgman::query::masking::catalog(&client).await.unwrap());
        assert!(before.problems.is_empty(), "{:?}", before.problems);
        raw(&db)
            .await
            .batch_execute(
                "CREATE SCHEMA _timescaledb_catalog; \
                 CREATE TABLE _timescaledb_catalog.hypertable (schema_name name, table_name name); \
                 INSERT INTO _timescaledb_catalog.hypertable VALUES \
                   ('public', 'metrics'), ('_timescaledb_internal', '_compressed_hypertable_2')",
            )
            .await
            .unwrap();
        let after = plan(pgman::query::masking::catalog(&client).await.unwrap());
        assert_eq!(after.problems.len(), 1, "{:?}", after.problems);
        assert!(
            after.problems[0].starts_with("public.metrics is a TimescaleDB hypertable"),
            "{:?}",
            after.problems
        );
        drop(client);
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))
            .await
            .unwrap();
    });
}

/// An `mcp serve` session in `home`, its environments.toml listing
/// `it-dev` and the protected `it-prod` on the compose server and
/// `it-standby` on its standby, answering the elicitations it is handed.
struct ExecSession {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    lines: std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
}

impl ExecSession {
    fn start(home: &std::path::Path) -> Self {
        Self::start_with(home, true)
    }

    /// [`ExecSession::start`]; without `it-prod` when not `with_prod`,
    /// whose server is it-dev's, so it-dev's databases are protected
    /// while it is listed.
    fn start_with(home: &std::path::Path, with_prod: bool) -> Self {
        use std::io::{BufRead, Write};
        std::fs::write(
            home.join(".config/pgman/connections.toml"),
            format!(
                "[[connections]]\nname = \"local\"\nurl = \"{DSN}\"\n\
                 [[connections]]\nname = \"standby\"\nurl = \"{STANDBY_DSN}\"\n\
                 [[connections]]\nname = \"said-replica\"\nurl = \"{DSN}\"\nrole = \"replica\"\n\
                 [[connections]]\nname = \"solo\"\nurl = \"{DSN}\"\n\
                 [[connections]]\nname = \"solo-prod\"\nurl = \"{DSN}\"\n"
            ),
        )
        .unwrap();
        let prod = if with_prod {
            "[[environments]]\nname = \"it-prod\"\nsource = { kind = \"static\", connections = [\"local\"] }\n"
        } else {
            ""
        };
        std::fs::write(
            home.join(".config/pgman/environments.toml"),
            format!(
                "[[environments]]\nname = \"it-dev\"\nsource = {{ kind = \"static\", connections = [\"local\"] }}\n{prod}\
                 [[environments]]\nname = \"it-standby\"\nsource = {{ kind = \"static\", connections = [\"standby\"] }}\n\
                 [[environments]]\nname = \"it-replica\"\nsource = {{ kind = \"static\", connections = [\"said-replica\"] }}\n"
            ),
        )
        .unwrap();
        let mut child = pgman()
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .current_dir(home)
            .args(["mcp", "serve"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{{"elicitation":{{}}}}}}}}"#).unwrap();
        let mut s = ExecSession {
            child,
            stdin,
            lines,
        };
        s.next();
        s
    }

    fn next(&mut self) -> serde_json::Value {
        serde_json::from_str(&self.lines.next().unwrap().unwrap()).unwrap()
    }

    /// Call `execute` with `args`; when it asks, answer `answer`. The
    /// reply's (text, isError), and the question's message if one came.
    fn call(
        &mut self,
        id: u64,
        args: serde_json::Value,
        answer: serde_json::Value,
    ) -> (String, bool, Option<String>) {
        self.call_tool(id, "execute", args, answer)
    }

    /// [`ExecSession::call`] for the tool `name`.
    fn call_tool(
        &mut self,
        id: u64,
        name: &str,
        args: serde_json::Value,
        answer: serde_json::Value,
    ) -> (String, bool, Option<String>) {
        use std::io::Write;
        writeln!(self.stdin, "{}", tool_call(id, name, args)).unwrap();
        let frame = self.next();
        if frame["method"] != "elicitation/create" {
            let (text, is_error) = reply(&[frame], id);
            return (text, is_error, None);
        }
        let message = frame["params"]["message"].as_str().unwrap().to_string();
        writeln!(
            self.stdin,
            "{}",
            serde_json::json!({"jsonrpc": "2.0", "id": frame["id"], "result": answer})
        )
        .unwrap();
        let (text, is_error) = reply(&[self.next()], id);
        (text, is_error, Some(message))
    }

    fn finish(mut self) {
        drop(self.stdin);
        assert!(self.child.wait().unwrap().success());
    }
}

fn value_of(t: &str, id: i64) -> Option<String> {
    on(
        "pgman_test",
        &format!("SELECT value FROM {t} WHERE id = {id}"),
    )
    .unwrap()
    .first()
    .map(|r| r.get(0))
}

/// MCP `run` shows the operator the script and runs it once confirmed:
/// a dry run rolls it back, the server's notices come back with the
/// statement they came during, an assert that fails stops it and rolls
/// back its transaction, and what could mislead the operator or can't
/// be dry-run is refused before anything is asked. An untick refuses
/// that call; a Decline is final.
#[test]
fn mcp_run_shows_the_script_runs_it_once_confirmed_and_returns_its_notices() {
    let home = scratch_home("mcp-run", WRITABLE_PROFILE);
    let t = it_name("mcprun");
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {t}"));
    on(
        "pgman_test",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY, value text)"),
    )
    .unwrap();
    on(
        "pgman_test",
        &format!("INSERT INTO {t} VALUES (1, 'a'), (2, 'b')"),
    )
    .unwrap();
    let fix = format!(
        "\\set ON_ERROR_STOP on\nBEGIN;\nCREATE TEMP TABLE want ON COMMIT DROP AS SELECT 1 AS id;\n\
         DO $$\nDECLARE n int;\nBEGIN\n  UPDATE {t} SET value = 'z' WHERE id IN (SELECT id FROM want);\n  \
         GET DIAGNOSTICS n = ROW_COUNT;\n  IF n <> 1 THEN RAISE EXCEPTION 'expected 1 row, got %', n; END IF;\n  \
         RAISE NOTICE 'updated % row(s)', n;\nEND $$;\nCOMMIT;\n"
    );
    std::fs::write(home.join("fix.sql"), &fix).unwrap();
    let mut s = ExecSession::start_with(&home, false);
    let at = |path: &str| serde_json::json!({"environment": "it-dev", "server": "local", "database": "pgman_test", "path": path});
    let tick = serde_json::json!({"action": "accept", "content": {"run": true}});

    let mut dry = at("fix.sql");
    dry["dry_run"] = true.into();
    let (text, is_error, asked) = s.call_tool(2, "run", dry, tick.clone());
    let message = asked.expect("a dry run is asked");
    assert!(
        message.starts_with("DRY-RUN fix.sql in the working tree on "),
        "{message}"
    );
    assert!(message.contains("1 transaction(s)"), "{message}");
    assert!(message.contains("capped at 10m over MCP"), "{message}");
    assert!(
        message.contains("RAISE NOTICE 'updated % row(s)', n;"),
        "the text is shown: {message}"
    );
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["ok"], true, "{text}");
    assert_eq!(v["dry_run"], true, "{text}");
    assert!(
        v["summary"].as_str().unwrap().contains("all rolled back"),
        "{text}"
    );
    assert!(
        v["notices"][0]["notice"]
            .as_str()
            .unwrap()
            .contains("updated 1 row(s)"),
        "{text}"
    );
    assert_eq!(
        value_of(&t, 1).as_deref(),
        Some("a"),
        "a dry run keeps nothing"
    );

    let (text, is_error, asked) = s.call_tool(3, "run", at("fix.sql"), tick.clone());
    assert!(asked
        .unwrap()
        .starts_with("Run fix.sql in the working tree ONCE on "));
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["ok"], true, "{text}");
    assert_eq!(
        v["statements_run"][0]["statements"]
            .as_array()
            .unwrap()
            .len(),
        4,
        "{text}"
    );
    assert!(
        v["notices"][0]["during"]
            .as_str()
            .unwrap()
            .starts_with("DO $$"),
        "{text}"
    );
    assert_eq!(value_of(&t, 1).as_deref(), Some("z"));

    // An assert that fails stops it; its transaction rolls back.
    std::fs::write(
        home.join("bad.sql"),
        format!(
            "BEGIN;\nUPDATE {t} SET value = 'y' WHERE id = 2;\n\
             DO $$ BEGIN RAISE EXCEPTION 'expected 5 rows'; END $$;\nCOMMIT;\n"
        ),
    )
    .unwrap();
    let (text, is_error, _) = s.call_tool(4, "run", at("bad.sql"), tick.clone());
    assert!(!is_error, "a stopped script is a result: {text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["ok"], false, "{text}");
    assert!(
        v["failed"]["error"]
            .as_str()
            .unwrap()
            .contains("expected 5 rows"),
        "{text}"
    );
    assert!(
        v["summary"].as_str().unwrap().contains("rolled back"),
        "{text}"
    );
    assert_eq!(value_of(&t, 2).as_deref(), Some("b"));

    // Refused before anything is asked.
    for (id, path, body, why) in [
        (5, "../x.sql", None, "empty, . or .. part"),
        (
            6,
            "hidden.sql",
            Some(format!("UPDATE {t} SET value = 'q' WHERE id = 2;\x1b[1A\n")),
            "what the operator is shown could differ from what runs",
        ),
        (
            7,
            "vac.sql",
            Some(format!("VACUUM {t};\n")),
            "can't be dry-run",
        ),
        // A dry run would have this commit its own transaction.
        (
            11,
            "chain.sql",
            Some(format!(
                "BEGIN;\nUPDATE {t} SET value = 'c' WHERE id = 2;\nCOMMIT;\nCOMMIT AND CHAIN;\nCOMMIT;\n"
            )),
            "AND CHAIN outside a transaction",
        ),
    ] {
        if let Some(b) = body {
            std::fs::write(home.join(path), b).unwrap();
        }
        let mut args = at(path);
        if path == "vac.sql" || path == "chain.sql" {
            args["dry_run"] = true.into();
        }
        let (text, is_error, asked) = s.call_tool(id, "run", args, serde_json::json!({}));
        assert!(asked.is_none(), "{path}: nothing asked");
        assert!(is_error && text.contains(why), "{path}: {text}");
    }

    // An untick runs nothing and may be asked again; a Decline is final.
    let (text, is_error, asked) = s.call_tool(
        8,
        "run",
        at("fix.sql"),
        serde_json::json!({"action": "accept", "content": {"run": false}}),
    );
    assert!(asked.is_some());
    assert!(
        is_error && text.contains("only if the operator asks to retry"),
        "{text}"
    );
    let (text, is_error, asked) = s.call_tool(
        9,
        "run",
        at("fix.sql"),
        serde_json::json!({"action": "decline"}),
    );
    assert!(asked.is_some(), "an untick isn't final");
    assert!(is_error && text.contains("That answer is final"), "{text}");
    let (text, is_error, asked) = s.call_tool(10, "run", at("fix.sql"), tick);
    assert!(asked.is_none(), "a decline is final");
    assert!(
        is_error && text.contains("declined a script for that database"),
        "{text}"
    );
    // The same database named another way (a connection) is the same
    // answer.
    let via = serde_json::json!({"connection": "solo", "path": "fix.sql"});
    let (text, is_error, asked) = s.call_tool(12, "run", via, serde_json::json!({}));
    assert!(asked.is_none(), "a decline is final however it is named");
    assert!(
        is_error && text.contains("declined a script for that database"),
        "{text}"
    );
    // \c to a database it-dev doesn't list, which another environment's
    // safety.toml entry names, is refused before anything is asked.
    let mut profile = std::fs::read_to_string(home.join(".config/pgman/safety.toml")).unwrap();
    profile.push_str("\n[databases.\"it-other/postgres\"]\nread_only = true\n");
    std::fs::write(home.join(".config/pgman/safety.toml"), profile).unwrap();
    std::fs::write(home.join("other.sql"), "\\c postgres\nSELECT 1;\n").unwrap();
    let (text, is_error, asked) = s.call_tool(13, "run", at("other.sql"), serde_json::json!({}));
    assert!(asked.is_none());
    assert!(
        is_error && text.contains("[databases.\"it-other/postgres\"] is another environment's"),
        "{text}"
    );
    s.finish();
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// Two `run` calls at once: one is asked, the other refused. And
/// safety.toml changed while the operator reads stops the run: the plan
/// is made again after the answer.
#[test]
fn mcp_run_asks_one_question_at_a_time_and_checks_again_after_the_answer() {
    use std::io::Write;
    let home = scratch_home("mcp-run-turn", WRITABLE_PROFILE);
    let t = it_name("mcprunturn");
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {t}"));
    on("pgman_test", &format!("CREATE TABLE {t} (id int)")).unwrap();
    std::fs::write(home.join("a.sql"), format!("INSERT INTO {t} VALUES (1);\n")).unwrap();
    let mut s = ExecSession::start_with(&home, false);
    let at = serde_json::json!({"environment": "it-dev", "server": "local", "database": "pgman_test", "path": "a.sql"});
    writeln!(s.stdin, "{}", tool_call(2, "run", at.clone())).unwrap();
    writeln!(s.stdin, "{}", tool_call(3, "run", at)).unwrap();
    let (mut question, mut refused) = (None, None);
    while question.is_none() || refused.is_none() {
        let frame = s.next();
        if frame["method"] == "elicitation/create" {
            assert!(question.is_none(), "a second question: {frame}");
            question = Some(frame);
        } else {
            let (text, is_error) =
                reply(std::slice::from_ref(&frame), frame["id"].as_u64().unwrap());
            assert!(
                is_error && text.contains("another run is being planned or waits"),
                "{text}"
            );
            refused = Some(frame);
        }
    }
    // While the operator reads, the database becomes read-only: the plan
    // would now lift that, which the operator wasn't asked.
    std::fs::remove_file(home.join(".config/pgman/safety.toml")).unwrap();
    let question = question.unwrap();
    writeln!(
        s.stdin,
        "{}",
        serde_json::json!({"jsonrpc": "2.0", "id": question["id"], "result": {"action": "accept", "content": {"run": true}}})
    )
    .unwrap();
    let frame = s.next();
    let (text, is_error) = reply(std::slice::from_ref(&frame), frame["id"].as_u64().unwrap());
    assert!(
        is_error && text.contains("nothing run: the plan changed while the operator was asked"),
        "{text}"
    );
    assert!(on("pgman_test", &format!("SELECT 1 FROM {t}"))
        .unwrap()
        .is_empty());
    s.finish();
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// A database safety.toml keeps read-only takes the name typed to run a
/// script there, which lifts that for the one run; a script too long to
/// show whole isn't offered for a lift.
#[test]
fn mcp_run_lifts_read_only_for_one_run_on_the_typed_name() {
    let home = scratch_home_without_profile("mcp-run-lift");
    let t = it_name("mcprunlift");
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {t}"));
    on("pgman_test", &format!("CREATE TABLE {t} (id int)")).unwrap();
    std::fs::write(home.join("a.sql"), format!("INSERT INTO {t} VALUES (1);\n")).unwrap();
    std::fs::write(
        home.join("long.sql"),
        format!(
            "INSERT INTO {t} VALUES (2);\nSELECT '{}';\n",
            "x".repeat(7000)
        ),
    )
    .unwrap();
    let mut s = ExecSession::start_with(&home, false);
    let at = |path: &str| serde_json::json!({"environment": "it-dev", "server": "local", "database": "pgman_test", "path": path});

    let (text, is_error, asked) = s.call_tool(
        2,
        "run",
        at("a.sql"),
        serde_json::json!({"action": "accept", "content": {"run": true}}),
    );
    let message = asked.unwrap();
    assert!(
        message.contains("WARNING, FOR THIS RUN ONLY: safety.toml refuses what follows")
            && message.contains("pgman_test is read-only in safety.toml")
            && message.contains("Type it-dev to confirm: it lifts safety.toml for this run"),
        "{message}"
    );
    assert!(is_error && text.contains("doesn't match it-dev"), "{text}");
    assert!(on("pgman_test", &format!("SELECT 1 FROM {t}"))
        .unwrap()
        .is_empty());

    let (text, is_error, _) = s.call_tool(
        3,
        "run",
        at("a.sql"),
        serde_json::json!({"action": "accept", "content": {"environment": "it-dev"}}),
    );
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["ok"], true, "{text}");
    assert_eq!(
        v["lifted_for_this_run"],
        serde_json::json!(["pgman_test is read-only in safety.toml"]),
        "{text}"
    );
    assert_eq!(
        on("pgman_test", &format!("SELECT 1 FROM {t}"))
            .unwrap()
            .len(),
        1
    );

    // An asserting DO block, the script run is for, is lifted too.
    std::fs::write(
        home.join("do.sql"),
        format!(
            "BEGIN;\nDO $$\nDECLARE n int;\nBEGIN\n  INSERT INTO {t} VALUES (5);\n  \
             GET DIAGNOSTICS n = ROW_COUNT;\n  IF n <> 1 THEN RAISE EXCEPTION 'expected 1, got %', n; END IF;\n  \
             RAISE NOTICE 'inserted %', n;\nEND $$;\nCOMMIT;\n"
        ),
    )
    .unwrap();
    let (text, is_error, asked) = s.call_tool(
        5,
        "run",
        at("do.sql"),
        serde_json::json!({"action": "accept", "content": {"environment": "it-dev"}}),
    );
    assert!(
        asked
            .unwrap()
            .contains("pgman_test is read-only in safety.toml"),
        "the lift is offered"
    );
    assert!(!is_error, "{text}");
    assert!(text.contains("inserted 1"), "{text}");
    assert_eq!(
        on("pgman_test", &format!("SELECT 1 FROM {t} WHERE id = 5"))
            .unwrap()
            .len(),
        1
    );

    let (text, is_error, asked) = s.call_tool(4, "run", at("long.sql"), serde_json::json!({}));
    assert!(asked.is_none(), "a cut script isn't offered for a lift");
    assert!(
        is_error && text.contains("too long to show the operator whole"),
        "{text}"
    );
    s.finish();
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// A protected database's script is read at a git ref, and what runs is
/// the committed file, not the working tree's edit; it is confirmed by
/// typing the name.
#[test]
fn mcp_run_reads_a_protected_databases_script_at_a_ref_and_wants_the_name() {
    let home = scratch_home("mcp-run-ref", WRITABLE_PROFILE);
    let t = it_name("mcprunref");
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {t}"));
    on(
        "pgman_test",
        &format!("CREATE TABLE {t} (id int, value text)"),
    )
    .unwrap();
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&home)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.test")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    if git(&["init", "-q", "-b", "main"]).is_none() {
        eprintln!("skipped: no git");
        return;
    }
    std::fs::create_dir_all(home.join("fixes")).unwrap();
    std::fs::write(
        home.join("fixes/APP-101.sql"),
        format!("INSERT INTO {t} VALUES (1, 'committed');\n"),
    )
    .unwrap();
    // Long for its header comment; and long for its code.
    std::fs::write(
        home.join("fixes/APP-102.sql"),
        format!(
            "-- {}\nINSERT INTO {t} VALUES (2, 'commented');\n",
            "why ".repeat(2000)
        ),
    )
    .unwrap();
    std::fs::write(
        home.join("fixes/long.sql"),
        format!("INSERT INTO {t} VALUES (3, '{}');\n", "y".repeat(7000)),
    )
    .unwrap();
    git(&["add", "fixes"]).unwrap();
    git(&["commit", "-q", "-m", "fix"]).unwrap();
    std::fs::write(
        home.join("fixes/APP-101.sql"),
        format!("INSERT INTO {t} VALUES (1, 'edited');\n"),
    )
    .unwrap();
    let mut s = ExecSession::start(&home);
    let at = || serde_json::json!({"environment": "it-prod", "server": "local", "database": "pgman_test", "path": "fixes/APP-101.sql"});

    let (text, is_error, asked) = s.call_tool(2, "run", at(), serde_json::json!({}));
    assert!(asked.is_none());
    assert!(
        is_error && text.contains("is protected: its script is read at a git ref"),
        "{text}"
    );

    let mut pinned = at();
    pinned["ref"] = "main".into();
    let (text, is_error, asked) = s.call_tool(
        3,
        "run",
        pinned.clone(),
        serde_json::json!({"action": "accept", "content": {"environment": "it-dev"}}),
    );
    let message = asked.unwrap();
    assert!(message.contains("fixes/APP-101.sql at main ("), "{message}");
    assert!(
        message.contains(
            " ONCE on it-prod local/pgman_test (postgres://pgman_test@127.0.0.1:55432/pgman_test)"
        ),
        "the environment and where it connects: {message}"
    );
    assert!(message.contains("Type it-prod to confirm"), "{message}");
    assert!(
        message.contains("'committed'") && !message.contains("'edited'"),
        "{message}"
    );
    assert!(is_error && text.contains("doesn't match it-prod"), "{text}");
    assert!(on("pgman_test", &format!("SELECT 1 FROM {t}"))
        .unwrap()
        .is_empty());

    let (text, is_error, _) = s.call_tool(
        4,
        "run",
        pinned,
        serde_json::json!({"action": "accept", "content": {"environment": "it-prod"}}),
    );
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["ok"], true, "{text}");
    assert_eq!(v["commit"].as_str().map(str::len), Some(40), "{text}");
    let rows = on("pgman_test", &format!("SELECT value FROM {t}")).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<_, String>(0), "committed");

    // A long header comment is left out of the question, and the file
    // runs as committed.
    let mut commented = at();
    commented["path"] = "fixes/APP-102.sql".into();
    commented["ref"] = "main".into();
    let (text, is_error, asked) = s.call_tool(
        6,
        "run",
        commented,
        serde_json::json!({"action": "accept", "content": {"environment": "it-prod"}}),
    );
    let message = asked.unwrap();
    assert!(
        message.contains("comments and blank lines left out here")
            && message.contains("VALUES (2, 'commented')")
            && !message.contains("not shown"),
        "{message}"
    );
    assert!(!is_error, "{text}");
    // Long code isn't confirmed partly unseen on a protected database.
    let mut long = at();
    long["path"] = "fixes/long.sql".into();
    long["ref"] = "main".into();
    let (text, is_error, asked) = s.call_tool(7, "run", long, serde_json::json!({}));
    assert!(asked.is_none());
    assert!(
        is_error && text.contains("too long to show the operator whole even without its comments"),
        "{text}"
    );
    assert_eq!(
        on("pgman_test", &format!("SELECT 1 FROM {t}"))
            .unwrap()
            .len(),
        2
    );
    s.finish();
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// `execute` counts the rows an UPDATE changes and reads what it
/// overwrites, shows the operator the statement, and runs it once
/// confirmed; an `expect_rows` the count contradicts asks nothing, and
/// what isn't one INSERT, UPDATE or DELETE is refused.
#[test]
fn mcp_execute_counts_shows_and_runs_one_update_once_confirmed() {
    let home = scratch_home("mcp-exec", WRITABLE_PROFILE);
    let t = it_name("exec");
    on(
        "pgman_test",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY, value text)"),
    )
    .unwrap();
    on(
        "pgman_test",
        &format!("INSERT INTO {t} VALUES (1, 'a'), (2, 'b')"),
    )
    .unwrap();
    let mut s = ExecSession::start_with(&home, false);
    let at = |sql: String| serde_json::json!({"environment": "it-dev", "server": "local", "database": "pgman_test", "sql": sql});
    let update = format!("UPDATE {t} SET value = 'z' WHERE id = 1");

    let mut wrong = at(update.clone());
    wrong["expect_rows"] = 2.into();
    let (text, is_error, asked) = s.call(2, wrong, serde_json::json!({}));
    assert!(asked.is_none(), "a contradicted expect_rows asks nothing");
    assert!(
        is_error && text.contains("not the 2 expect_rows says"),
        "{text}"
    );

    let (text, is_error, asked) = s.call(
        3,
        at(update.clone()),
        serde_json::json!({"action": "accept", "content": {"run": true}}),
    );
    let message = asked.unwrap();
    assert!(message.contains(&format!("{update};")), "{message}");
    assert!(message.contains("It changes 1 row(s)"), "{message}");
    assert!(message.contains(r#"[{"value":"a"}]"#), "{message}");
    assert!(
        message.contains("rolled back unless it changes exactly 1 row(s)"),
        "{message}"
    );
    assert!(!is_error, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["committed"], true, "{text}");
    assert_eq!(v["rows_changed"], 1, "{text}");
    assert_eq!(v["before"], serde_json::json!([{"value": "a"}]), "{text}");
    assert_eq!(value_of(&t, 1).as_deref(), Some("z"));
    assert_eq!(value_of(&t, 2).as_deref(), Some("b"));

    let (text, is_error, asked) = s.call(
        4,
        at(format!("ALTER TABLE {t} ADD COLUMN x int")),
        serde_json::json!({}),
    );
    assert!(asked.is_none());
    assert!(
        is_error && text.contains("one INSERT, UPDATE or DELETE"),
        "{text}"
    );

    // What can't be counted first needs expect_rows, or nothing runs.
    let insert = format!("INSERT INTO {t} VALUES (3, 'c')");
    let (text, is_error, asked) = s.call(8, at(insert.clone()), serde_json::json!({}));
    assert!(asked.is_none());
    assert!(is_error && text.contains("pass expect_rows"), "{text}");
    let mut counted = at(insert);
    counted["expect_rows"] = 1.into();
    // An untick runs nothing, and the operator is asked again next time.
    let (text, is_error, asked) = s.call(
        5,
        counted,
        serde_json::json!({"action": "accept", "content": {"run": false}}),
    );
    let message = asked.unwrap();
    assert!(
        message.contains("couldn't count its rows first (an INSERT)")
            && message.contains("unless it changes exactly 1 row(s)"),
        "{message}"
    );
    assert!(is_error && text.contains("didn't tick run"), "{text}");
    assert!(
        text.contains("only if the operator asks to retry"),
        "{text}"
    );
    assert_eq!(value_of(&t, 3), None);
    // A decline runs nothing, and is final for that database.
    let (text, is_error, asked) = s.call(
        6,
        at(format!("DELETE FROM {t} WHERE id = 2")),
        serde_json::json!({"action": "decline"}),
    );
    let message = asked.expect("an untick isn't a decline");
    assert!(
        message.starts_with("WARNING: asked again after a wrong answer, but NOT the question"),
        "another statement after an untick says so: {message}"
    );
    assert!(is_error && text.contains("That answer is final"), "{text}");
    let (text, is_error, asked) = s.call(
        7,
        at(format!("DELETE FROM {t} WHERE id = 2")),
        serde_json::json!({}),
    );
    assert!(asked.is_none(), "a decline is final");
    assert!(
        is_error && text.contains("didn't confirm a statement"),
        "{text}"
    );
    assert_eq!(value_of(&t, 2).as_deref(), Some("b"));
    s.finish();
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// Two `execute` calls sent together: one is asked, the other refused
/// without asking until that answer is in, so no question goes out
/// before the answer it should take note of.
#[test]
fn mcp_execute_asks_one_question_at_a_time() {
    use std::io::Write;
    let home = scratch_home("mcp-exec-turn", WRITABLE_PROFILE);
    let t = it_name("execturn");
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {t}"));
    on(
        "pgman_test",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY, value text)"),
    )
    .unwrap();
    on(
        "pgman_test",
        &format!("INSERT INTO {t} VALUES (1, 'a'), (2, 'b')"),
    )
    .unwrap();
    let mut s = ExecSession::start_with(&home, false);
    let at = |sql: String| serde_json::json!({"environment": "it-dev", "server": "local", "database": "pgman_test", "sql": sql});
    writeln!(
        s.stdin,
        "{}",
        tool_call(
            2,
            "execute",
            at(format!("UPDATE {t} SET value = 'x' WHERE id = 1"))
        )
    )
    .unwrap();
    writeln!(
        s.stdin,
        "{}",
        tool_call(
            3,
            "execute",
            at(format!("UPDATE {t} SET value = 'y' WHERE id = 2"))
        )
    )
    .unwrap();
    // One question and one refusal, in either order.
    let (mut question, mut refused) = (None, None);
    while question.is_none() || refused.is_none() {
        let frame = s.next();
        if frame["method"] == "elicitation/create" {
            assert!(question.is_none(), "a second question: {frame}");
            question = Some(frame);
        } else {
            let (text, is_error) =
                reply(std::slice::from_ref(&frame), frame["id"].as_u64().unwrap());
            assert!(
                is_error && text.contains("another execute is being planned or waits"),
                "{text}"
            );
            refused = Some(frame);
        }
    }
    let question = question.unwrap();
    writeln!(
        s.stdin,
        "{}",
        serde_json::json!({"jsonrpc": "2.0", "id": question["id"], "result": {"action": "accept", "content": {"run": false}}})
    )
    .unwrap();
    let frame = s.next();
    let (text, is_error) = reply(std::slice::from_ref(&frame), frame["id"].as_u64().unwrap());
    assert!(is_error && text.contains("didn't tick run"), "{text}");
    // Once answered, the next call is asked.
    let (_, is_error, asked) = s.call(
        4,
        at(format!("UPDATE {t} SET value = 'y' WHERE id = 2")),
        serde_json::json!({"action": "decline"}),
    );
    assert!(asked.is_some() && is_error);
    assert_eq!(value_of(&t, 1).as_deref(), Some("a"));
    assert_eq!(value_of(&t, 2).as_deref(), Some("b"));
    s.finish();
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// The warning after a wrong answer follows the database however it is
/// named next, and stays on the question mis-answered until that one is
/// confirmed, whatever else is confirmed meanwhile.
#[test]
fn mcp_execute_warns_after_a_wrong_answer_until_that_question_is_confirmed() {
    let home = scratch_home("mcp-exec-warn", WRITABLE_PROFILE);
    let t = it_name("execwarn");
    let _ = on("pgman_test", &format!("DROP TABLE IF EXISTS {t}"));
    on(
        "pgman_test",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY, value text)"),
    )
    .unwrap();
    on(
        "pgman_test",
        &format!("INSERT INTO {t} VALUES (1, 'a'), (2, 'b')"),
    )
    .unwrap();
    let mut s = ExecSession::start_with(&home, false);
    let at = |sql: String| serde_json::json!({"environment": "it-dev", "server": "local", "database": "pgman_test", "sql": sql});
    let tick = || serde_json::json!({"action": "accept", "content": {"run": true}});
    let a = format!("UPDATE {t} SET value = 'x' WHERE id = 1");
    let (text, is_error, _) = s.call(
        2,
        at(a.clone()),
        serde_json::json!({"action": "accept", "content": {"run": false}}),
    );
    assert!(is_error && text.contains("asks to retry"), "{text}");
    // Another statement on the same database, named as a connection.
    let (text, is_error, asked) = s.call(
        3,
        serde_json::json!({"connection": "solo", "sql": format!("UPDATE {t} SET value = 'y' WHERE id = 2")}),
        tick(),
    );
    let message = asked.unwrap();
    assert!(message.starts_with("WARNING: asked again"), "{message}");
    assert!(!is_error, "{text}");
    // Confirming that one leaves the warning's record on the first.
    let (text, is_error, asked) = s.call(4, at(a), tick());
    let message = asked.unwrap();
    assert!(
        message.starts_with("Asked again after a wrong answer: the same statement"),
        "{message}"
    );
    assert!(!is_error, "{text}");
    // And confirming the first forgets it.
    let (_, _, asked) = s.call(
        5,
        at(format!("UPDATE {t} SET value = 'z' WHERE id = 1")),
        serde_json::json!({"action": "accept", "content": {"run": false}}),
    );
    let message = asked.unwrap();
    assert!(message.starts_with("Run this statement"), "{message}");
    assert_eq!(value_of(&t, 1).as_deref(), Some("x"));
    assert_eq!(value_of(&t, 2).as_deref(), Some("y"));
    s.finish();
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// A protected environment, and a statement safety.toml refuses, are
/// confirmed by typing the environment's name; a standby is refused
/// before anything is asked.
#[test]
fn mcp_execute_takes_the_typed_name_where_protected_or_lifted_and_never_a_standby() {
    let home = scratch_home("mcp-exec-typed", WRITABLE_PROFILE);
    let t = it_name("exect");
    on(
        "pgman_test",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY, value text)"),
    )
    .unwrap();
    on(
        "pgman_test",
        &format!("INSERT INTO {t} VALUES (1, 'a'), (2, 'b')"),
    )
    .unwrap();
    let mut s = ExecSession::start(&home);
    let at = |env: &str, server: &str, sql: String| serde_json::json!({"environment": env, "server": server, "database": "pgman_test", "sql": sql});
    let update = format!("UPDATE {t} SET value = 'p' WHERE id = 1");
    let (text, is_error, asked) = s.call(
        2,
        at("it-prod", "local", update.clone()),
        serde_json::json!({"action": "accept", "content": {"environment": "it-prod"}}),
    );
    assert!(asked
        .unwrap()
        .contains("it-prod is protected: type its name"));
    assert!(!is_error, "{text}");
    assert_eq!(value_of(&t, 1).as_deref(), Some("p"));
    // DELETE without WHERE: blocked by the default guard, lifted by the
    // typed name for this one run, and counted.
    let (text, is_error, asked) = s.call(
        4,
        at("it-dev", "local", format!("DELETE FROM {t}")),
        serde_json::json!({"action": "accept", "content": {"environment": "it-dev"}}),
    );
    let message = asked.unwrap();
    assert!(
        message.contains("FOR THIS RUN ONLY") && message.contains("DELETE without WHERE"),
        "{message}"
    );
    assert!(message.contains("It changes 2 row(s)"), "{message}");
    assert!(!is_error, "{text}");
    assert_eq!(value_of(&t, 2), None);

    let (text, is_error, asked) = s.call(
        5,
        at(
            "it-standby",
            "standby",
            format!("DELETE FROM {t} WHERE id = 1"),
        ),
        serde_json::json!({}),
    );
    assert!(asked.is_none());
    assert!(is_error && text.contains("standby"), "{text}");
    // Configured as a replica: refused without connecting to ask.
    let (text, is_error, asked) = s.call(
        6,
        at(
            "it-replica",
            "said-replica",
            format!("DELETE FROM {t} WHERE id = 1"),
        ),
        serde_json::json!({}),
    );
    assert!(asked.is_none());
    assert!(is_error && text.contains("is a replica"), "{text}");
    // A tick isn't the name; nothing runs, and the operator is asked
    // again next time.
    let (text, is_error, _) = s.call(
        3,
        at(
            "it-prod",
            "local",
            format!("UPDATE {t} SET value = 'q' WHERE id = 1"),
        ),
        serde_json::json!({"action": "accept", "content": {"run": true}}),
    );
    assert!(is_error && text.contains("doesn't match it-prod"), "{text}");
    assert!(
        text.contains("only if the operator asks to retry"),
        "{text}"
    );
    assert_ne!(value_of(&t, 1).as_deref(), Some("q"));
    // A decline is final for it-prod, and for it-dev, on the same
    // database.
    let (text, is_error, asked) = s.call(
        4,
        at(
            "it-prod",
            "local",
            format!("UPDATE {t} SET value = 'q' WHERE id = 1"),
        ),
        serde_json::json!({"action": "decline"}),
    );
    let message = asked.expect("a wrong name isn't a decline");
    assert!(
        message.starts_with("Asked again after a wrong answer: the same statement"),
        "{message}"
    );
    assert!(is_error && text.contains("That answer is final"), "{text}");
    let (text, is_error, asked) = s.call(
        7,
        at(
            "it-dev",
            "local",
            format!("UPDATE {t} SET value = 'n' WHERE id = 9"),
        ),
        serde_json::json!({}),
    );
    assert!(asked.is_none(), "{text}");
    assert!(is_error && text.contains("named another way"), "{text}");
    assert_eq!(value_of(&t, 9), None);
    s.finish();
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// A statement that changes another number of rows than confirmed is
/// rolled back: nothing kept.
#[test]
fn execute_rolls_back_a_statement_that_changes_other_than_the_rows_confirmed() {
    let t = it_name("execrb");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let c = raw("pgman_test").await;
        c.batch_execute(&format!(
            "CREATE TABLE {t} (id int, value text); INSERT INTO {t} VALUES (1, 'a'), (1, 'b')"
        ))
        .await
        .unwrap();
        let sql = format!("UPDATE {t} SET value = 'z' WHERE id = 1");
        let err = pgman::query::execute::run(&c, &sql, 1).await.unwrap_err();
        assert!(
            err.contains("changed 2 row(s), not the 1 confirmed"),
            "{err}"
        );
        let kept: i64 = c
            .query_one(&format!("SELECT count(*) FROM {t} WHERE value = 'z'"), &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(kept, 0, "rolled back");
        assert_eq!(pgman::query::execute::run(&c, &sql, 2).await, Ok(2));
        c.batch_execute(&format!("DROP TABLE {t}")).await.unwrap();
    });
}

/// A project's `.pgman/pgman.toml` that keeps the database read-only
/// refuses `execute` outright: the operator isn't offered a lift, though
/// the personal safety.toml lets it write.
#[test]
fn mcp_execute_never_lifts_the_projects_safety() {
    let home = scratch_home("mcp-exec-floor", WRITABLE_PROFILE);
    let t = it_name("execf");
    on(
        "pgman_test",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY, value text)"),
    )
    .unwrap();
    on("pgman_test", &format!("INSERT INTO {t} VALUES (1, 'a')")).unwrap();
    std::fs::create_dir_all(home.join(".pgman")).unwrap();
    std::fs::write(
        home.join(".pgman/pgman.toml"),
        "[safety.databases.pgman_test]\nread_only = true\n",
    )
    .unwrap();
    let mut s = ExecSession::start(&home);
    let (text, is_error, asked) = s.call(
        2,
        serde_json::json!({"environment": "it-dev", "server": "local", "database": "pgman_test",
            "sql": format!("UPDATE {t} SET value = 'z' WHERE id = 1")}),
        serde_json::json!({"action": "accept", "content": {"environment": "it-dev"}}),
    );
    assert!(asked.is_none(), "nothing offered to lift");
    assert!(
        is_error
            && text
                .contains("this project's .pgman/pgman.toml [safety] keeps 'pgman_test' read-only"),
        "{text}"
    );
    assert_eq!(value_of(&t, 1).as_deref(), Some("a"));
    s.finish();
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// A joined UPDATE or DELETE is counted as the rows of its table it
/// changes, once each however many rows they meet: the count the run
/// then has to match.
#[test]
fn execute_counts_a_joined_update_and_delete_as_the_rows_they_change() {
    let (t, u) = (it_name("execj_t"), it_name("execj_u"));
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let c = raw("pgman_test").await;
        c.batch_execute(&format!(
            "CREATE TABLE {t} (id int, v text); INSERT INTO {t} VALUES (1, 'a'), (2, 'b'), (3, 'c'); \
             CREATE TABLE {u} (id int); INSERT INTO {u} VALUES (1), (1), (2)"
        ))
        .await
        .unwrap();
        let update = format!("UPDATE {t} SET v = 'x' FROM {u} WHERE {u}.id = {t}.id");
        let shape = pgman::query::execute::shape(&update).unwrap();
        assert_eq!(pgman::query::execute::count(&c, &shape).await, Ok(2));
        let before = pgman::query::execute::before(&c, &shape).await.unwrap().unwrap();
        assert_eq!(before.rows.len(), 2);
        assert_eq!(pgman::query::execute::run(&c, &update, 2).await, Ok(2));
        let delete = format!("DELETE FROM {t} USING {u} WHERE {u}.id = {t}.id");
        let shape = pgman::query::execute::shape(&delete).unwrap();
        assert_eq!(pgman::query::execute::count(&c, &shape).await, Ok(2));
        assert_eq!(pgman::query::execute::run(&c, &delete, 2).await, Ok(2));
        c.batch_execute(&format!("DROP TABLE {t}; DROP TABLE {u}"))
            .await
            .unwrap();
    });
}

/// `execute` on a connection outside any environment: confirmed by a
/// tick, or by typing its name when its name says prod; never a URL,
/// and never an environment's name.
#[test]
fn mcp_execute_writes_to_a_connection_by_its_name() {
    let home = scratch_home("mcp-exec-conn", WRITABLE_PROFILE);
    let t = it_name("execc");
    on(
        "pgman_test",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY, value text)"),
    )
    .unwrap();
    on(
        "pgman_test",
        &format!("INSERT INTO {t} VALUES (1, 'a'), (2, 'b')"),
    )
    .unwrap();
    let mut s = ExecSession::start_with(&home, false);
    let at = |name: &str, sql: String| serde_json::json!({"connection": name, "sql": sql});
    let (text, is_error, asked) = s.call(
        2,
        at("solo", format!("UPDATE {t} SET value = 'z' WHERE id = 1")),
        serde_json::json!({"action": "accept", "content": {"run": true}}),
    );
    let message = asked.unwrap();
    assert!(message.contains("ONCE on solo (pgman_test)"), "{message}");
    assert!(!is_error, "{text}");
    assert_eq!(value_of(&t, 1).as_deref(), Some("z"));

    let (text, is_error, asked) = s.call(
        3,
        at(
            "solo-prod",
            format!("UPDATE {t} SET value = 'y' WHERE id = 2"),
        ),
        serde_json::json!({"action": "accept", "content": {"environment": "solo-prod"}}),
    );
    assert!(asked
        .unwrap()
        .contains("solo-prod is protected: type its name"));
    assert!(!is_error, "{text}");
    assert_eq!(value_of(&t, 2).as_deref(), Some("y"));

    for (id, name, why) in [
        (4, "it-dev", "names an environment"),
        (5, DSN, "never a URL"),
        // Listed by it-dev: its ENV/DATABASE entries would be skipped.
        (6, "local", "local is a server of it-dev"),
    ] {
        let (text, is_error, asked) = s.call(
            id,
            at(name, format!("DELETE FROM {t} WHERE id = 1")),
            serde_json::json!({}),
        );
        assert!(asked.is_none(), "{name}");
        assert!(is_error && text.contains(why), "{name}: {text}");
    }
    assert_eq!(value_of(&t, 1).as_deref(), Some("z"));
    // Declined as solo: solo-prod reaches the same database, and isn't asked.
    let (_, _, asked) = s.call(
        7,
        at("solo", format!("DELETE FROM {t} WHERE id = 1")),
        serde_json::json!({"action": "decline"}),
    );
    assert!(asked.is_some());
    let (text, is_error, asked) = s.call(
        8,
        at("solo-prod", format!("DELETE FROM {t} WHERE id = 1")),
        serde_json::json!({}),
    );
    assert!(asked.is_none(), "{text}");
    assert!(is_error && text.contains("named another way"), "{text}");
    assert_eq!(value_of(&t, 1).as_deref(), Some("z"));
    s.finish();
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}

/// A plan whose database turns out a standby when the run connects —
/// a failover between the question and the answer — runs nothing.
#[test]
fn execute_refuses_a_standby_found_at_the_run() {
    use pgman::inventory::execute::{endpoint, ExecPlan, Named};
    let resolved = pgman::inventory::target::Resolved {
        label: "standby".into(),
        environment: None,
        server: "standby".into(),
        database: "pgman_test".into(),
        role: pgman::mcp::connections::Role::Direct,
        replica_of: None,
        protected: false,
        protected_why: None,
        connect: pgman::inventory::ConnectSpec {
            dsn: pgman::conn::Dsn::parse(STANDBY_DSN).unwrap(),
            secret: None,
            password_env: None,
        },
    };
    let (safety, _) = pgman::safety::SafetyConfig::parse_personal("[default]\nread_only = false\n");
    let sql = "UPDATE pgman_never_there SET x = 1 WHERE id = 1";
    let plan = ExecPlan {
        named: Named::Connection("standby".into()),
        environment: None,
        server: "standby".into(),
        database: "pgman_test".into(),
        label: "standby".into(),
        protected: false,
        protected_why: None,
        endpoint: endpoint(&resolved),
        checked: pgman::query::execute::check(&safety, "pgman_test", sql, false).unwrap(),
        rows: Some(1),
        uncounted: None,
        estimate: None,
        expect: 1,
        before: None,
        before_error: None,
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let err = rt
        .block_on(pgman::inventory::execute::run_on(&plan, &resolved, &safety))
        .unwrap_err();
    assert!(err.contains("is a standby (in recovery)"), "{err}");
}

/// `pgman execute`: `--yes` runs a counted statement on a connection,
/// but answers neither a protected one nor a refused one; without
/// `--yes` and no terminal, nothing runs.
#[test]
fn pgman_execute_runs_once_and_keeps_the_typed_name_for_a_terminal() {
    let home = scratch_home("cli-exec", WRITABLE_PROFILE);
    let t = it_name("execcli");
    on(
        "pgman_test",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY, value text)"),
    )
    .unwrap();
    on(
        "pgman_test",
        &format!("INSERT INTO {t} VALUES (1, 'a'), (2, 'b')"),
    )
    .unwrap();
    std::fs::write(
        home.join(".config/pgman/connections.toml"),
        format!(
            "[[connections]]\nname = \"solo\"\nurl = \"{DSN}\"\n\
             [[connections]]\nname = \"solo-prod\"\nurl = \"{DSN}\"\n"
        ),
    )
    .unwrap();
    let run = |args: &[&str]| {
        pgman()
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .current_dir(&home)
            .arg("execute")
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    let update = format!("UPDATE {t} SET value = 'z' WHERE id = 1");
    let out = run(&["solo", "--sql", &update, "--yes"]);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.contains("It changes 1 row(s)") && stderr.contains("value = a"),
        "{stderr}"
    );
    assert!(stdout.contains("1 row(s) changed, committed"), "{stdout}");
    assert_eq!(value_of(&t, 1).as_deref(), Some("z"));

    let protected = format!("UPDATE {t} SET value = 'p' WHERE id = 2");
    let out = run(&["solo-prod", "--sql", &protected, "--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("which --yes doesn't answer"), "{stderr}");
    let out = run(&["solo", "--sql", &protected]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && stderr.contains("stdin isn't a terminal"),
        "{stderr}"
    );
    let out = run(&["solo-prod", "--sql", &protected]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("solo-prod is confirmed by typing its name, and stdin isn't a terminal"),
        "{stderr}"
    );
    let out = run(&[
        "solo",
        "--sql",
        &format!("INSERT INTO {t} VALUES (3, 'c')"),
        "--yes",
    ]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("expect_rows"));
    assert_eq!(value_of(&t, 2).as_deref(), Some("b"));
    assert_eq!(value_of(&t, 3), None);

    // Read-only by safety.toml: refused, not lifted, at the terminal.
    std::fs::remove_file(home.join(".config/pgman/safety.toml")).unwrap();
    let out = run(&["solo", "--sql", &protected, "--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && stderr.contains("is read-only"),
        "{stderr}"
    );
    assert_eq!(value_of(&t, 2).as_deref(), Some("b"));
    let _ = on("pgman_test", &format!("DROP TABLE {t}"));
}
