# Running a script: `pgman run`

```
pgman run <target> <FILE> [--yes]
```

Runs a SQL script that manages its own transactions, the way `psql -f`
does, through pgman's connection (the secret read at connect, the ssh
tunnel) and its guard rails. `<target>` names a database as for
[`pgman dump`](dump-restore.md#naming-a-database); a script always runs
on the primary, never a replica.

```sql
-- fix-balances.sql
CREATE INDEX CONCURRENTLY accounts_owner_idx ON accounts (owner_id);
BEGIN;
UPDATE accounts SET balance = 0 WHERE closed;
INSERT INTO audit_log (what) VALUES ('zeroed closed accounts');
COMMIT;
\c ledgerlog
INSERT INTO events (msg) VALUES ('balances fixed');
```

```sh
pgman run staging/ledger fix-balances.sql
```

## What it checks first

Before anything connects for writing:

- Every database the script touches must be writable in `safety.toml`
  (`read_only = false`), and no statement may be one a guard set to
  `block` stops, unless you lift that for the run when asked (below).
- The script must split cleanly into statements (every quote and comment
  closed). Unicode-escaped names (`U&"…"`) and two-phase commit are
  refused.
- No transaction may be left open at a `\c` (psql would drop it with the
  connection) or at the end of the script.

## Confirming

pgman shows what will run: how many statements, how many transactions,
how many statements run outside one, which database each part runs on,
and anything the `confirm` guards would ask about (`TRUNCATE`, …). Answer
`y`, or pass `--yes` in a script.

A protected target (`protected = true`, or a name containing "prod") is
confirmed by typing its name. `--yes` doesn't answer that, and without a
terminal pgman refuses.

A database `safety.toml` keeps read-only, or a statement a guard set to
`block` stops, is put to you instead of refused: the question opens with
a warning naming each, and typing the target's name lifts them for this
one run. `safety.toml` stays as it is, and `--yes` doesn't answer it.
What the project's `.pgman/pgman.toml` `[safety]` refuses is never
lifted. Nor, on a read-only database, is anything Postgres runs even in
a read-only session: a function that acts on the server (sessions,
settings, files, replication, or one that runs a query given as text),
called in the script or named in any string or body in it; `ALTER
SYSTEM`, `CHECKPOINT`, `LOAD` and `COPY`; `CALL`; a unicode-escaped
name; or a change to `standard_conforming_strings`. A function or
procedure the script creates isn't lifted (create it beforehand). A
`DO` block is lifted when its body is quoted with `$$`, is PL/pgSQL,
and starts each statement with a query or DML (`SELECT`, `INSERT`,
`UPDATE`, `DELETE`, `MERGE`, `WITH`, `VALUES`, `TABLE`) or PL/pgSQL's
own statements (`IF`, `RAISE`, `GET DIAGNOSTICS`, `PERFORM`, `ASSERT`,
cursor statements, assignments, loops); anything else in it (`EXECUTE`,
`SET`, `GRANT`, `COMMIT`, code defined inside it…) refuses the lift.
`DO LANGUAGE 'plpgsql'`, the language named as a string, is refused
too; leave the language out. Otherwise a lift lets the script do
whatever the database role may (`SET ROLE`, `SET
session_replication_role`, or `set_config` in a `DO` body, included),
as running it with `read_only = false` would.

## While it runs

Statements run one at a time. Anything outside `BEGIN … COMMIT` commits
as it runs, so `VACUUM` and `CREATE INDEX CONCURRENTLY` work as they do in
psql. Each statement waits at most 5s for a lock (a script's own `SET
lock_timeout` overrides that), so a busy table fails the script fast
rather than queueing it behind live traffic, and runs for at most the
database's `statement_timeout_ms` from `safety.toml` (30s unless you set
it; `0` is no limit). The confirmation says both. What can't run in a
transaction — `VACUUM`, `CREATE INDEX CONCURRENTLY` — has no time limit:
it can take hours, and a concurrent build cut short is left `INVALID`. If
one fails anyway (a lock it waited for), the report says to drop the
invalid index before trying again.

If a statement fails, the script stops there and pgman says:

- **committed:** statements that ran outside a transaction, and
  transactions that reached their `COMMIT`;
- **rolled back:** the transaction that was open, and how many of its
  statements were undone;
- **not run:** everything after the failure.

Ctrl-C cancels the running statement on the server and reports the same
way.

What the server says while the script runs (`RAISE NOTICE` from a `DO`
block's checks, warnings) goes to stderr when it finishes, each with the
statement it came during.

The confirmation and the outcome go in pgman's log (`pgman::run`): the
target, the file, how it was confirmed, and what ran.

## From an agent: MCP `run`

An agent connected to `pgman mcp serve` can ask to run a script with the
`run` tool; it runs only once you confirm it in the client's prompt,
which shows the script's text and where it came from. A protected
database's script is read at a git `ref`, so what you confirm is a
committed file; `dry_run` runs it all in one transaction, rolled back.
A read-only database or a blocking guard is lifted there as here, on the
typed name. A script over 6000 characters is shown there without its
comments; one still too long isn't run on a protected database or for a
lift. See [MCP](mcp.md).

## Another database: `\c`

`\c DATABASE` (or `\connect`) on a line of its own switches the rest of
the script to another database: a second, logging database on the same
server, say. In an environment, pgman uses that environment's entry for
the database on the same server when there is one (it may have its own
secret). Otherwise it keeps the same server and credentials and swaps the
database, as psql does; a database named like prod ("prod" in it) is
then protected, so the script is confirmed by typing its name. A
database the environment doesn't list but another environment's
`safety.toml` entry names (`[databases."prod/ledger"]`) is refused: the
script would be checked under this environment's entries, not that one.
Run it against that environment, or give this one its own entry. A quoted name works (`\c "Odd name"`); another
user, host or port does not.

`\set ON_ERROR_STOP on` before any SQL, which psql scripts often start
with, is skipped: pgman always stops at the first failure. Any other psql
meta-command (`\set`, `\i`, …) is not skipped or sent: a script
containing one is refused before anything runs.

## Patches outside a transaction

A patch that can't run in a transaction (`VACUUM`, `CREATE INDEX
CONCURRENTLY`) is applied from the environments view: `P` plans it, `o`
plans it outside a transaction, confirmed by typing the environment's
name. `pgman apply` does the same from the command line; see
[environments.md](environments.md).
