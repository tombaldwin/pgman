# MCP server

`pgman mcp serve` is a stdio [MCP](https://modelcontextprotocol.io)
server. Claude Code, or any MCP client, can then query Postgres through
the same safety rails as the TUI and `--batch`.

```
claude mcp add pgman -- pgman mcp serve
```

The server runs in the directory the client starts it in, and that
directory is where it discovers connections. stdout carries the protocol
only. Diagnostics go to the log file (`~/.cache/pgman/pgman.log.*`).

## What writes

`query` never writes, and refuses the server-control functions
Postgres runs even in a read-only session (`pg_promote`,
`pg_wal_replay_pause`, replication slots, `pg_stat_reset`…). Six tools do, and `--read-only` refuses all of them:
`environments_save` appends to your `environments.toml`;
`apply_patches` runs an environment database's pending patches, and
`execute` one `INSERT`, `UPDATE` or `DELETE` on one, only on a database
your `safety.toml` lets write (or that you lift for the run); `run` runs
a data-fix script with its own transactions, as `pgman run` does, only
on a database your `safety.toml` lets write (or that you lift for the run); `dump`
writes a dump file in the server's working directory; and `restore`
restores one into a local, unprotected database. The last five run only after **you** confirm
each call through the client's elicitation prompt — a protected
environment by typing its name, a database `restore` would replace by
typing the database's. Every `query` session opens with
`default_transaction_read_only = on`, **whatever your `safety.toml`
says**. Statements go through the same guards as `--batch` with no
`--yes`: a statement a guard would ask a human to confirm is refused,
because nobody is there to confirm it. A guard your file sets to
`allow` counts as `confirm` here, since Postgres runs `VACUUM`,
`CLUSTER`, `REINDEX`, `CHECKPOINT` and `COPY … TO PROGRAM` even in a
read-only session. `--allow-writes` is refused at
startup, not accepted and ignored.

## Tools

| Tool | What it does |
| --- | --- |
| `doctor` | The build, the client capabilities it saw, the write surface, the read-only floor, limits, which config files it read and any errors in them. Call it first when something is refused. |
| `connections` | The names `query` accepts: host, port, database, user, tunnel, where the password comes from (never the password), whether the connection is usable and why not, and which entries reach the same database. |
| `query` | One statement against a named connection, returned as typed JSON rows (the same typing as `--batch --format json`). `max_rows` defaults to 200 and is capped at 5000. A text value over 16 KiB comes back cut (ending in `…`, counted in `cells_cut`), and rows past 1 MiB of JSON are left out. `truncated` says whether rows were cut. The statement timeout is your profile's, capped at 30 s. |
| `sessions_locks` | A pre-flight before a schema change. It reports sessions that have held a transaction open for at least `min_xact_age_secs` (default 60), are blocked, are blocking someone, or hold or wait for a lock on one of `tables`, and lists each one's locks on those tables. `server_is_replica` comes from `pg_is_in_recovery()`: on a replica you see the replica's sessions, not the primary's. |
| `pending_patches` | Patch files whose id the database hasn't recorded. Each id comes from the file's own version-row `INSERT`. It also flags recent files with no version row, recorded ids whose file has no live version row (commented out, say), filename/id mismatches and duplicate ids. Configured by `[patches]` in `.pgman/pgman.toml`, or by passing `dir`, `table` and `column`; without the block, an `environments.toml` `version_table` whose patches directory is inside the project supplies what's missing when all such agree (`settings_from` says so). `ref` (a tag, branch or SHA) compares the files at that commit instead of the working tree (`source` names it); a working-tree read in a git checkout lists in `source_warnings` what differs from its commit, and a remote database's read says to pass a ref. A file counts as applied when its id is recorded, not when its statements ran. |
| `environments` | Every database in each environment of `environments.toml`, replicas under their primary, with role, status and engine version, from the sources alone. It connects to no database unless `probe: true` is passed. Then the environments with `probe = true` also report server version, recovery state, lag, patch level and pending patches (see [Probes](environments.md#probes)), and the others say probing isn't enabled. |
| `apply_patches` | An environment database's pending patches: planned read-only and checked against `safety.toml`, shown to you through elicitation, then each run in its own transaction with a 5 s `lock_timeout`, stopping at the first failure. `mode` picks `apply` (the default), `dry_run` (all in one transaction, rolled back: the same locks as the real run, so confirmed the same way) or `copy` (applied for real to a template copy of the database on the same server, then dropped; needs nobody else connected to it). The result names files left out (`not_included`, and `below_recorded`: pending but numbered below the recorded version), every statement a guard blocks (`blocked`, with file and line, in the patch it stops at and those after), the version recorded afterwards (`recorded_after`; on a copy, the copy's), a dry run's `schema_changes` (what its patches change in the schema, read before the rollback; absent when a read was cut short) and `schema_notes` (why they are missing or partial), the `mode`, and the `copy` made and whether it was dropped. A patch that allows its own statement past a block guard (`-- pgman: allow drop`) is named in the confirmation, which then takes the environment's name typed; so does a confirmation whose SQL is cut at 6000 characters, since a tick would answer for statements you weren't shown. A patch that can't run in a transaction (`VACUUM`, `CONCURRENTLY`) is never run from here; the TUI can run it outside one. A database `safety.toml` keeps read-only, or statements its guards block, are put to you instead of refused: the confirmation lists each, and typing the environment's name lifts them for that one run, leaving `safety.toml` as it is (the result's `lifted_for_this_run`, and pgman's log, say what was lifted). Only you can: nothing the agent passes asks for it, and what the project's `.pgman/pgman.toml` `[safety]` refuses on its own isn't lifted. `ref` (a tag, branch or SHA) reads the patch files at that commit, resolved once and shown in the confirmation (`from release-12 (5a17c0de2)`); the result's `source` names it, and `source_warnings` what you should know about a working-tree read. A remote database's patches from a checkout's working tree are refused without `ref`, and an apply at the same ref as the session's dry run that finds another commit is refused. Refused under `--read-only`, by a client without elicitation, and on a replica. A Decline is final for that database for the session; a wrong name or an unticked box refuses that run only. See [applying patches](environments.md#applying-patches) and [which files](environments.md#which-files-the-working-tree-or-a-ref). |
| `execute` | One `INSERT`, `UPDATE` or `DELETE` (`sql`) on an environment database (`environment`, `server`, `database`) or a connection's in `connections.toml` (`connection`, by name, never a URL, and not one an environment lists: that one is named through the environment, so its `ENV/DATABASE` safety entries apply), run once after you confirm it. Planned read-only first: an `UPDATE` or `DELETE` of one table is counted with its own `WHERE` (joined by `FROM` or `USING`, each row of the table counted once however many rows it meets), and an `UPDATE`'s current values of the columns it sets are read, so the confirmation shows the exact statement, where it connects, how many rows it changes and what it overwrites. A statement pgman can't count first (an `INSERT`, `WHERE CURRENT OF`, `IS DISTINCT FROM` in a `SET`) is refused unless the agent passes `expect_rows`; an `expect_rows` the count contradicts asks nothing. It runs in one transaction with a 5 s `lock_timeout` and a 30 s `statement_timeout`, and is **rolled back unless it changed exactly the rows you confirmed**. The count is of the statement's own table: triggers, cascades and functions it calls are neither counted nor checked. A protected environment (or connection: one an environment listing it protects, or whose name contains "prod", as `pgman dump` judges it; a database on a server a protected environment reaches is protected too), a statement that changes every row, and anything `safety.toml` refuses (a read-only database, a guard set to block) take the environment's or connection's name typed; the last is lifted for that one run only, never what the project's `[safety]` refuses. The run box starts unticked. Refused: DDL (patches go through `apply_patches`), `DO`, `CALL`, CTEs, `MERGE`, `SET`/`set_config`, parameters (`$1`), unicode-escaped names, server-acting functions, a statement carrying its own `-- pgman: allow`, and anything over 4000 characters. The run must connect where the plan did. pgman's log gets an audit line: the statement, the target, who confirmed and how, the rows changed and the values overwritten, a column whose name says secret (password, token, key, hash…) withheld. A Decline is final for that database for the session; a wrong name or an unticked box refuses that statement only, and the next question for that database opens by saying whether it is the same statement (quoting the one you mis-answered if not). One question at a time: a call while another waits on you is refused. Refused under `--read-only`, by a client without elicitation, on a replica and on a standby. |
| `run` | A SQL script that runs its own transactions (`BEGIN … COMMIT`, `DO` blocks, temp tables, asserts that `RAISE`), as [`pgman run`](run.md) runs it, on an environment database (`environment`, `server`, `database`) or a connection's (`connection`), once after you confirm it. The script is `path`, relative to the server's working directory (no `..`, no symlink out of it), read once: at the commit `ref` names when given, which a protected database requires (the question says when no remote-tracking branch holds that commit: made here, maybe never pushed or reviewed; a remote-tracking branch holding it doesn't prove a review either), else from the working tree (the question says when the file has changes not committed). It is checked as `pgman run` checks it: no transaction left open at the end or at a `\c`, nothing that won't split cleanly. A database `safety.toml` keeps read-only, or a statement its guards block, is put to you instead of refused: the confirmation opens with each, and typing the name lifts them for that one run, leaving `safety.toml` as it is (the result's `lifted_for_this_run` and pgman's log say what was lifted). Only you can: nothing the agent passes asks for it, a script too long to show whole without its comments isn't offered for a lift, and what the project's `.pgman/pgman.toml` `[safety]` refuses isn't lifted. The confirmation shows where it came from, what it runs where (transactions, statements outside one, what your guards would ask about), the time limits, and the script's text. Past 6000 characters, the text shown is its code with comments and blank lines left out (taken out by the lexer the safety checks use, so a `--` in a string or a `DO` body stays), and the question says so; the committed file still runs as it is. A script still longer than that is cut, and you type the target's name; on a protected target, or for a lift, it is refused instead, so nothing is confirmed partly unseen. A protected target takes its name typed too, and the run box otherwise starts unticked. Exactly the committed file runs; the view leaves out only comments and lines they leave blank, never anything inside quoted text. A script with control characters or characters that render as nothing (bidirectional overrides and other format characters, zero-width marks, tag characters, variation selectors) is refused; the first character outside ASCII is pointed out in the question, since a lookalike letter (Cyrillic а for a) runs as itself. Each statement waits at most 5 s for a lock and runs for at most the database's `statement_timeout_ms`, capped at 10 minutes, unless the script sets its own `lock_timeout` or `statement_timeout` (`VACUUM` and `CONCURRENTLY` untimed). The script's text is indented 4 spaces in the question, so a client that renders Markdown shows it as code. It stops at the first failure: what ran outside a transaction and transactions that reached `COMMIT` stay, the open one is rolled back. The result lists the statements run (the first 200 per database, with the count), the one that failed and why, and the server's notices (`RAISE NOTICE`…) during each. `dry_run` runs it all in one transaction, every lock held to the end, the script's own transactions as savepoints (a `COMMIT` checks deferred constraints), and rolls it back; it refuses what can't run in a transaction and transaction modes (`BEGIN READ ONLY`, `SET TRANSACTION`). The plan is made again after your answer and must be the one you confirmed. pgman's log gets an audit line: the target, the source and its commit, who confirmed and how, and the outcome. A Decline is final for that database for the session; a wrong name or an unticked box refuses that call only. One question at a time. Refused under `--read-only`, by a client without elicitation, and on a standby. |
| `dump` | A dump of a database (`target`: `ENV`, `ENV/DATABASE`, `ENV/SERVER/DATABASE`, a connection name or a URL) by your own `pg_dump`, through pgman's connection: from the environment's replica unless `primary`, the password read from its secret at that moment and never shown to the agent. Refused before pg_dump starts when the dump's user can't read something, unless `skip_unreadable` (the result names what was left out). Custom format, to `file` (relative to the working directory, ending `.dump`, or a directory there), by default a timestamped name with a `-latest.dump` link. Confirmed by you each time, the question naming the server and any ssh bastion, with the reason when the environment asks for one (the agent's `reason`, or a ticket id in the branch name, is filled in for you to confirm or edit; what you send is recorded). A protected environment is dumped masked (`masked`, its default; a `.pgman-dump` directory) or `schema_only`, with the project's rules only when committed; when they are new or changed since you last confirmed them, the question shows what they keep and set, with their commit and sha256, and you confirm them by typing the database's name; a raw dump of one is refused here, and the environment's dump policy (`dump = "schema"`, `"never"`) applies. Every tool refuses a database restored from a raw dump of a protected environment, and a dump of one is masked, as a dump of the environment it came from. A masked dump carries a `.gitignore`, and every dump is kept out of Time Machine and out of synced folders as at the command line. Each dump and restore goes in your journal (`pgman copies`). A URL that opens its own ssh tunnel is refused: a tunnel comes from your connections.toml or environments.toml, not the agent. The result names the file and its size. A Decline is final for that database for the session; a wrong name or an unticked box refuses that dump only. See [dump and restore](dump-restore.md). |
| `restore` | A dump this machine's pgman took — a masked dump (a `.pgman-dump` directory) or a `.dump` file — from the working directory, restored by your own `pg_restore` into a database on this machine, never a protected one. The dump is known by its content, never its path: a `.dump` by the sha256 the journal recorded, an archive by its id and manifest. A dump from elsewhere, one changed since it was taken, one taken before 0.5.3 recorded the sha256, and a raw copy of a protected environment are refused: yours to restore at a terminal. pg_restore reads a private copy taken and checked before you're asked, so a change to the file meanwhile reaches nothing. A restore that fails part-way is still marked and journaled; `as` names another database on the target's server, `create` makes it, `clean` replaces it (you type its name), `terminate` ends other sessions on it first. Each restore is confirmed by you, unless your `restore_confirm = "clean_only"` covers it: a new database created on this machine. There is no `--allow-remote` here. Errors pg_restore went past come back counted and listed. A Decline is final for that database for the session; a wrong name or an unticked box refuses that restore only. |
| `environment_logs` | Recent errors from an RDS server's Postgres log, for a server an `rds` environment lists: ERROR, FATAL and PANIC lines grouped by message, with a count, who last hit it and when. `STATEMENT` and `DETAIL` lines are left out. |
| `schema_lint` | The schema wizard's findings for a connection (tables without a primary key, unindexed foreign keys, unused or overlapping indexes, bloat, and more), each with a severity, why it matters, and a suggested fix; and the configuration advisor's (ADV…: cache hit ratio, temp-file spills, vacuum, locks, checkpoints), each with its `advice`: the window the numbers cover, the numbers, the statement that read them, and the setting it would change (current, suggested, whether it needs a restart, how on RDS). `advisor_errors` names a check the role couldn't read. On a replica it warns that unused-index and bloat figures are the replica's own. |
| `describe` | The tables a connection can see, or one in full. Without `table`: every table and view, partitions counted under their parent and extensions' own left out, with kind, column count and size, up to 500. With `table` (`schema.table`, or a name only one schema has, matched ignoring case when nothing matches exactly): columns, primary key, foreign keys both ways (`references`, `referenced_by`), indexes with their definitions, size, partitions, and the `CREATE` statement the catalog rebuilds (the shape, not a pg_dump: no owners, grants, comments or triggers). |
| `schema_diff` | What differs between two connections' schemas (`a`, `b`): tables and views in one only, and per table in both, columns added, dropped or changed (type, NOT NULL), the primary key, indexes (name and definition), foreign keys and CHECK constraints; views whose definitions differ (`views_changed`, both definitions); functions and procedures in one only or defined differently (`functions_only_a`, `functions_only_b`, `functions_changed`); `same` says whether anything does. Partitions through their parent, extensions' tables and functions left out; no triggers, grants or comments. When one side's definitions can't be read, `notes` says so and they aren't compared. A report, not a migration. |
| `explain` | One statement's plan (`EXPLAIN (FORMAT JSON)`), with `findings`: big sequential scans (what their filter threw away counted as read), row estimates ten times off, sorts and hashes that spilled to disk, nested loops whose inner side ran a thousand times or more; and `index_suggestions`, the `CREATE INDEX CONCURRENTLY` that could serve a big scan filtered by plain comparisons on columns no index of its table leads with (a starting point, not a migration). `analyze: true` runs it (`ANALYZE, BUFFERS`) in the same read-only session as `query`, for actual rows and times. The statement passes `query`'s guards, so no INSERT, UPDATE or DELETE, and not an EXPLAIN of its own. A plan over 256 KiB comes back as findings only (`plan_cut`). |
| `slow_queries` | The statements that cost the database most, from `pg_stat_statements`, as the TUI's slow-query panel reads them: each normalized statement with calls, total and mean time (ms) and rows. `order_by` is `total` (default) or `mean`; `limit` is 1 to 50, default 20. Needs the extension (the error says how to install it); the figures run since its last reset; a replica's are its own. A statement past 2000 characters comes back cut (`queries_cut`). |
| `environments_discover` | Proposals for `environments.toml` from an AWS account (optional `region`, `profile`, `account`): per primary, its replicas, matching secret names, the bastion, and exactly the TOML a save appends, with notes to check. Reads names only, never a secret's value. |
| `environments_save` | Appends the named proposals (`names`) from a fresh discovery to `environments.toml`. Only proposals can be saved, never free-form values. What's already in the file is never rewritten, and a primary already covered is refused. Refused under `--read-only`. It and `dump` are the tools that write a file; `apply_patches`, `execute` and `restore` are the ones that write a database. |

Each tool's description ends in a CAVEATS paragraph that says what the
tool cannot see.

## Where connections come from

| Source | Usable |
| --- | --- |
| `~/.config/pgman/connections.toml` (yours) | Yes, including ssh tunnels. This is where anything that tunnels or carries a secret belongs. |
| `.pgman/pgman.toml`, Spring `application*`, IntelliJ data sources (the checkout's) | Only when the server runs with `--project-connections`, the same deliberate act as batch's `--discovered`. A discovered connection that tunnels is refused even then. |

`connections.toml` uses the project file's `[[connections]]` shape,
plus fields only your own file may carry: `secret`, `aws_region`,
`aws_profile`, `aws_account`, `role` and `restore_confirm`
(`"clean_only"`: `restore` creates a new database on this machine
without asking; see [dump and restore](dump-restore.md#from-a-coding-agent)).

```toml
[[connections]]
name = "ledger-local"
url = "postgres://ledger@localhost:5432/ledger"
password_env = "LEDGER_LOCAL_PASSWORD"   # read from the server's environment

# Reads go to the replica: a write there is impossible, not just refused.
[[connections]]
name = "demo"
url = "postgres://demo-read-only-replica.example.rds.amazonaws.com:5432/ledger?sslmode=require"
ssh_tunnel = "ec2-user@jumphost.example"
secret = "demo/database/ledger_replica/credentials"
aws_region = "us-west-1"
aws_account = "210987654321"   # checked before the secret is read
role = "replica"

# The primary, for the pre-flight lock check only.
[[connections]]
name = "demo-primary"
url = "postgres://demo.example.rds.amazonaws.com:5432/ledger?sslmode=require"
ssh_tunnel = "ec2-user@jumphost.example"
secret = "demo/database/ledger/credentials"
aws_region = "us-west-1"
aws_account = "210987654321"
role = "primary"
```

`${…}` placeholders are not resolved in `connections.toml`. A connection
that has one is refused; use `password_env` or `secret` instead.

A tunnel stays open between calls to the same database, so a run of
calls pays the ssh handshake once. It closes after 5 minutes unused, or
when the server exits. Each call still opens its own read-only Postgres
connection through it, so nothing about a session carries over.

A tunnel runs the system `ssh` with `BatchMode=yes`, so the key must
work without a prompt: an `IdentityFile` in `~/.ssh/config` or a key
loaded with `ssh-add`. Use `sslmode=require` through a tunnel:
`verify-full` checks the certificate against the tunnel's local end.

### Secrets

`secret` names an AWS Secrets Manager secret, never its value. At each
connect pgman runs the system `aws` CLI, with the ambient profile
unless `aws_profile` names one. When `aws_account` is set, it first checks
`aws sts get-caller-identity`. A wrong account then fails before the
secret is read, instead of reading a same-named secret elsewhere. The
secret must be a JSON object with `password` and optionally `username`
(or `user`), which is the RDS shape. Its `username` replaces the url's
user. The value goes no further than the connection: it never appears in
a tool result, `doctor`, or the log. A connection with a `secret` and
also another password (`password_env`, or one in the url) is refused.
`doctor` says whether `aws` is on the server's `PATH`.

`password_env` is read from the MCP server's environment.
`claude mcp add -e VAR=value` stores that value in plain text in the
client's config, so use `secret` for anything that matters.

### Roles

| `role` | Tools |
| --- | --- |
| *(none)* | All. For a local or single-server database. |
| `replica` | All. Where reads should go. |
| `primary` | `sessions_locks` and `pending_patches` only: pgman's own fixed reads, never client SQL. A replica's sessions and locks are its own, so a pre-flight before a migration needs the primary's view. After a patch, a lagging replica can still show the old version, so "did the patch land?" is checked on the primary too. `query` is refused; it goes to the replica. `apply_patches` takes no connection name, so no role here applies to it: it names an environment's database and refuses a replica. |

Every result from a `replica` connection carries a `replica` object with
`in_recovery`, `lag_secs` (the age of the replica's last replayed change)
and a `note`. The note appears when the lag is over 5 s, and the advice is
to verify on the primary. An idle primary also grows that number, so a
large value isn't necessarily lag. It also appears when the server is
**not** in recovery at all: then a connection marked `replica` is really a
primary, and only pgman's read-only session stands between a write and
the data.

## Limits of this version

- Each `query` call opens and closes its own connection, and its own
  tunnel if it has one. `SET`, temp tables and other session state do
  not carry over between calls.
