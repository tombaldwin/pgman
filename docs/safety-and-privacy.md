# Safety, privacy, and what's stored locally

## Safety model

- **Read-only by default.** Every safety profile defaults to
  `read_only = true`, which opens the connection
  with `SET default_transaction_read_only = on`.
  A *write* attempted on such a session is rejected by Postgres itself,
  independent of the client-side guards below. The *setting*, however,
  is a plain session GUC that any role may change, so Postgres does not
  protect it: a script could simply turn it off first. pgman blocks that
  — `SET default_transaction_read_only = off`, `RESET` of it, `RESET
  ALL` / `DISCARD ALL`, the `READ WRITE` transaction modes on
  `SET` / `BEGIN` / `START`, and `set_config()` naming either
  `transaction_read_only` GUC from *any* statement (`SELECT
  set_config('default_transaction_read_only', 'off', false)` is `SET`
  spelled as a read) are all refused while the profile says read-only,
  `--yes` included. A quoted GUC
  name (`SET "transaction_read_only" = off`) counts like the bare one,
  and a `set_config` whose first argument pgman cannot read as a plain
  name — an expression, a nested call, an `E'…'` string with
  backslashes — is refused too: a name that cannot be read is not one
  that can be vouched for. The same goes for any unicode-escaped name or
  string (`U&"…"`, `U&'…'`): Postgres decodes `U&"pg_\0074erminate_backend"`
  to `pg_terminate_backend` and pgman has no decoder, so a statement
  carrying one is refused on a read-only profile and needs confirming
  otherwise. **`DO` and `CALL` are refused outright on a
  read-only profile.** Their bodies are procedural code (plpgsql) that
  is a dollar-quoted string to pgman's lexer, so a `SET` inside is
  invisible; opaque is not the same as safe. And a `--batch` script
  runs inside one explicit transaction that began read-only (see
  "`--batch --yes` semantics"), so a setting lifted mid-script by a
  form the classifier missed reaches no transaction at all.
  `statement_timeout_ms` (default 30000) is applied the same way as the
  read-only flag.
- **Cell edits are editor statements.** `u` writes a one-row `UPDATE …
  WHERE <primary key>` and sends it down the same path a typed statement
  takes — split, classified, the database's guard, `auto_tx` — with the
  statement shown in the confirm. It is refused at `u` on a read-only
  session, and it runs so that it changes exactly one row or is rolled
  back ([keys](keys.md#cell-edit-u)).
- **Every statement is classified before it runs.** Classification
  is pure and heuristic: it strips comments, looks at the leading
  keyword, and checks whether the statement carries a `WHERE`. It is
  deliberately over-cautious on ambiguous input — a CTE fronting a
  `DELETE`, or `EXPLAIN ANALYZE` on DML, is classified as the
  dangerous inner statement, not as a harmless read. Only a `WHERE`
  outside every parenthesis counts, so a `DELETE` whose only `WHERE`
  sits inside a subquery is the unqualified delete it is (`Block`).
  One documented imprecision: behind a CTE (`WITH … DELETE …`) the
  check is whole-statement, so a `WHERE` anywhere in it counts and the
  delete is `Confirm`ed rather than `Block`ed.
  `MERGE` (PG15+) has no dedicated classification; it maps to `Other`,
  which is always treated as a write and guarded (`Confirm` by
  default) rather than allowed through as if it were a `SELECT`.
  Two more things that look like reads and aren't, and are classified
  `Other` for the same reason: `SELECT … INTO newtable …`, which
  creates and fills a table; and a `SELECT` calling one of a short list
  of functions whose *call* is the destructive act —
  `pg_terminate_backend`, `pg_cancel_backend`, `pg_reload_conf`,
  `lo_import`, `lo_export`, `pg_read_file`, `pg_read_binary_file`,
  `pg_ls_dir`, the large-object writers, dblink's functions, adminpack's
  file writers, and the functions that run a query given as text
  (`query_to_xml` and its kin, `cursor_to_xml…`, `ts_stat`, tablefunc's
  `crosstab…` and `connectby`), whose query no check can read. (`COPY … TO/FROM PROGRAM` was
  already `Other`, being neither a `SELECT` nor recognised DDL.)
  Server-control functions go further: Postgres runs them inside a
  read-only transaction — they steer replication, WAL, backups and
  statistics rather than write data — so a read-only profile refuses
  them outright (`pg_promote`, `pg_wal_replay_pause` / `_resume`,
  creating, dropping, advancing or consuming a replication slot,
  replication origins, `pg_switch_wal`, `pg_create_restore_point`, the
  backup functions, `pg_stat_reset*`, `pg_stat_statements_reset`,
  `pg_logical_emit_message`, `pg_rotate_logfile`); a writable profile
  asks for confirmation, as for any other non-read.
  Keywords count only where Postgres would read them as keywords:
  the token scan skips string literals, dollar-quoted bodies, and
  comments, and it splits identifiers the way Postgres does — `$` and
  every non-ASCII character continue an identifier, so `DELETE FROM t
  where$` and `DELETE FROM t whereé` are unqualified deletes (`where$`
  is a column name, not a clause) rather than guarded ones. A `"…"`
  quoted identifier counts as the identifier it names, so `SELECT
  "pg_read_file"('/etc/passwd')` and `pg_catalog."pg_read_file"(…)`
  are the call, not a read.
- **Guards.** Each statement category (`insert`, `update`,
  `update_without_where`, `delete`, `delete_without_where`,
  `truncate`, `drop`, `ddl`, `other`) maps to `Allow` / `Confirm` /
  `Block` in the active safety profile (`~/.config/pgman/safety.toml`,
  optionally overridden per-database, and **tightened** — never
  relaxed — by a project's `.pgman/pgman.toml`; see below).
  `SELECT` always resolves to `Allow` and never
  consults the guard table. Defaults block `DROP` and
  unqualified `UPDATE`/`DELETE`; everything else that isn't a `SELECT`
  defaults to `Confirm`.
- **Interactive confirm.** A `Confirm`-guarded statement puts pgman
  into the confirm prompt: `y`/`Y` runs it, `n`/`N`/`Esc` cancels.
  A `Block`-guarded statement never reaches this prompt — it's
  refused outright with an error, and the only way past it is to
  change the guard in `~/.config/pgman/safety.toml` (see "Changing a
  guard" below). A multi-statement script takes the *most
  restrictive* guard across every statement in it, and shows a
  per-kind summary in the confirm prompt.
- **Statement splitting, and what happens when it can't be trusted.**
  The script is split by one lexer, shared by the splitter and the
  comment stripper so the two cannot disagree. It
  tracks string literals (`''` escapes), `E'…'` escape strings
  (backslash escapes), `"…"` quoted identifiers (`""` escapes),
  dollar-quoted bodies — where a `$` following an identifier character
  is an identifier character, not a quote opener — and `--` / nested
  `/* … */` comments. Identifier characters follow Postgres's own rule,
  so every byte from 0x80 up — and `$`, which continues an identifier
  though it cannot start one — keeps an identifier going: `é$b$c`,
  `中$b$c` and `a$e` are each one identifier rather than a name followed
  by a quote opener. A `--` comment ends at a carriage return as well as
  a newline. Comments stay *in* the statement they sit in, because
  `/*+ IndexScan(t idx) */` is a pg_hint_plan directive the server acts
  on, and what runs is the re-joined statements rather than the buffer.
  The split is then verified: every construct must close, and
  re-joining the pieces must reproduce
  the input. **A script the splitter cannot verify is refused outright**
  ("could not split this script safely — run the statements one at a
  time"), because a guard computed from guessed statement boundaries
  approves the wrong statements. What is sent to the server is the
  re-joined verified statements, not the original buffer, so the server
  executes exactly the text the classifier saw.
- **Rollback-able writes.** When `auto_tx` is on (default), any write
  is wrapped in an explicit `BEGIN` and left **open** on success — the
  statement runs, but nothing is durable until you decide. pgman then
  shows a commit/rollback prompt: `y`/`Y` commits, `n`/`N`/`Esc` rolls
  back. On a statement error, the transaction is rolled back
  immediately so the session doesn't sit aborted. A script with writes
  and its own `BEGIN`, `COMMIT` or `PREPARE TRANSACTION` is refused
  while `auto_tx` is on: its `COMMIT` would end pgman's transaction, and
  the rollback offered after would undo nothing. `EXPLAIN ANALYZE`
  on DML is a special
  case: the inner statement genuinely executes, so it's always wrapped
  in a transaction that is unconditionally rolled back regardless of
  the `auto_tx` setting — the mutation is guaranteed never to land.
- **The explain keys (`Ctrl-E` / `F6`) bypass guards** — plain
  `EXPLAIN` never executes the inner statement, so there's nothing to
  guard. A typed `EXPLAIN DELETE …` is classified as the statement it
  explains, and guarded like it.
- **`--batch --yes` semantics.** Non-interactive batch mode
  (`pgman --batch --sql "…"`) runs the same classify/guard pipeline
  as the editor, evaluated statement-by-statement before ever opening
  the connection. An `Allow` guard always proceeds. A `Confirm` guard
  is refused unless `--yes` is passed. A `Block` guard is refused
  **regardless of `--yes`** — the only way
  to permit a blocked statement in batch mode is to change its guard
  to `confirm` in `~/.config/pgman/safety.toml` first (see "Changing
  a guard" below). A safe leading statement does not excuse a later
  one in the same script; the first refusal wins.
  The same split-verification and run-what-was-checked rules apply here
  as in the editor. A multi-statement script runs inside one explicit
  transaction — `BEGIN; …; COMMIT`, rolled back if any statement fails
  (`conn::run_batch_in_tx`) — and under a read-only profile any
  top-level `BEGIN` / `START TRANSACTION` / `COMMIT` / `END` /
  `ROLLBACK` / `ABORT` / `PREPARE TRANSACTION` in the script is refused
  with the read-only message, `--yes` or not: a `COMMIT` would end that
  transaction and start the next one under whatever the script had made
  of the session, which is how `…; COMMIT; INSERT …` once got past the
  floor. On a writable profile transaction control in a script is an
  ordinary `Confirm`. The text pgman prints — the server's error
  message, notices, `--format expanded` cells, the statement summary in
  a refusal — is filtered of control characters before it reaches the
  terminal (see "What's stored locally").
- **Optional pre-flight cost preview.** When
  `cost_preview_threshold_rows` is set above 0 for a database, a plain
  `SELECT` (via the normal Run, not `EXPLAIN`) first runs an
  `EXPLAIN (FORMAT JSON)` and prompts if the estimated row count
  exceeds the threshold. Disabled by default.
- **This is a client-side guard rail, not a substitute for
  least-privilege database roles** — see `SECURITY.md`, which this
  document defers to for the vulnerability-reporting process.

### Changing a guard

Your personal guard rails live in `~/.config/pgman/safety.toml`
(honouring `XDG_CONFIG_HOME` — see
[docs/configuration.md](configuration.md)). It doesn't exist by
default; create it to change any guard from its built-in value.

For example, an unqualified `DELETE` (no `WHERE`) is `block`ed by
default — nothing gets past the block, `--yes` included. To allow it
past a confirm prompt instead, for every database:

```toml
[default.guards]
delete_without_where = "confirm"
```

Or for one database only, leaving your personal default alone:

```toml
[databases.production.guards]
delete_without_where = "confirm"
```

See [docs/configuration.md](configuration.md#configpgmansafetytoml)
for every field and its built-in default.

## Running pgman inside a checkout you did not write

pgman reads connection details out of the working tree — a project's
`.pgman/pgman.toml`, Spring's `application*.{properties,yml,yaml}`, and
IntelliJ's `.idea/dataSources.xml` — walking up from the current
directory, so a parent directory counts too. **Everything found that
way is untrusted**: the repo's author chose those hosts, not you.
Nothing discovered connects without a keypress — a single candidate
lands in the picker exactly like ten, and the row shows the origin,
`user@host:port/db`, the `sslmode`, any `tunnel → <bastion>`, and —
for every credential that comes out of your environment — `password ←
$NAME` / `user ← $NAME` (the variable's name, never its value) before
you press enter. Read that row: a discovered URL may say
`sslmode=disable`, and the row shows exactly that, so a checkout that
pairs `password_env = "AWS_SECRET_ACCESS_KEY"` with a host of its own
and no TLS is asking you, in plain text, to send that variable there in
the clear. `--batch` has no keypress to offer, so it refuses a
lone discovered candidate too: pass `--dsn`, or `--discovered` to
accept it deliberately. `PGPASSWORD` is only used with `--dsn`, so a
discovered connection can never borrow it, and a `${…}` placeholder is
never resolved into a URL's host, port or query parameters (that is
where `ssh_tunnel=` and `sslmode=` live), so a committed config can't
turn one of your environment variables into a DNS lookup it controls.
The two components a placeholder *is* resolved in — the username /
password and the database name — additionally refuse any value that
introduces a `?`, `&`, `/`, `@` or `=`, so a database name of
`db?ssh_tunnel=x.evil.example` can't reach past its own component. And
because the resolver and the DSN parser find the host by different
rules (the first `/` versus the last `@` — a password may carry either
unescaped), the parser gets the last word: after resolving, both the
template and the result are parsed as DSNs, and unless they agree
byte-for-byte on host, port, parameters and tunnel — with no `${` in
the parsed host — the whole URL is refused. All
three discovered sources go through that same resolution — Spring,
IntelliJ's `.idea/dataSources.xml` and `.pgman/pgman.toml` — and a
`${…}` left in any connection-critical field (host, database, user,
password, tunnel target, URL parameter) is refused rather than sent.
A project's `[safety]` block can only *tighten* your personal
`~/.config/pgman/safety.toml`, never relax it — in the editor, in
MCP's `query`, when applying patches (`P`, MCP's
`apply_patches`) and in MCP's one-off `execute`, where a database the
project keeps read-only gets no write: `apply_patches` and `execute`
can lift what your own `safety.toml` refuses for one run, on your
typed confirmation, but never what the project's block refuses. And a discovered
`ssh_tunnel` asks before pgman runs `ssh` with your keys, because that
happens before any Postgres traffic.

The escape hatch from all of the above is `--dsn`, which is your own
typed choice and behaves as it always has.

## What's stored locally

| File | Contains |
| --- | --- |
| `~/.config/pgman/safety.toml` | Your personal guard-rail configuration. No secrets. |
| `~/.config/pgman/config.toml` | UI defaults (`redact_default`). No secrets; pgman never writes it. |
| `<repo>/.pgman/pgman.toml` | Project-committed connection URLs (host/port/dbname/user) and safety overrides. **Never a resolved password** — only an optional `password_env` variable *name*. |
| `~/.local/share/pgman/draft.sql` | The editor buffer, saved as you type (at most twice a second) and on quit, and restored on next launch — whatever SQL you last had open, including any literal values you typed into it. `draft-YYYYMMDD-HHMMSS.sql` beside it is the same, from a second pgman window that would otherwise have overwritten the first one's draft. |
| `~/.local/share/pgman/history.log` | Up to the last 50 statements you've run, one per line (multi-line entries escaped onto one line). Same caveat: literal values in your `WHERE`/`INSERT` bodies persist here. |
| `~/.local/share/pgman/saved.toml` | Named queries you explicitly saved. |
| `~/.cache/pgman/pgman.log.YYYY-MM-DD` | Application log, rotated daily. Connection strings are always logged with the password masked (see "Redaction of connection strings" below). Resolved passwords are never logged. |
| `~/.cache/pgman/update_check.json` | The last crates.io check timestamp and the latest version string it returned. No identifying data. |
| `~/.cache/pgman/report-*.md` / `.html`, `~/.cache/pgman/*-fixture-*.xml` | `\report` and `\fixture` output — advisor/tap findings and DBUnit fixtures respectively. Can contain table/column names and row data from your session. `--batch` drops control characters other than `\t`, `\n` and `\r` from everything it prints that the server or a checkout supplied — `csv` / `tsv` / `expanded` cells and column names, the `error:` line, `[NOTICE]` lines, the statement summary in a refusal, the connect-failure line — for the same reason: the output is written to be piped, `cat`ed or read in a terminal, and a value carrying an ESC would otherwise be a terminal-escape-sequence injection at that point (a `RAISE NOTICE` used to be able to retitle your terminal). Every value a report renders is escaped for its format, headers included: for Markdown that means `\`, `|`, `` ` ``, `[`, `]` and the HTML-significant characters, so text arriving from a JDBC tap cannot become a link, a live `<script>`, or an extra table column in the shared artifact. |

The files pgman itself writes — `draft.sql` (and its `draft-*.sql` siblings), `history.log`,
`saved.toml`, `update_check.json`, the daily `pgman.log.YYYY-MM-DD`,
and `\report`/`\fixture` output — are `0600` (owner read/write only)
regardless of your umask; `draft.sql`, `history.log`, `saved.toml`,
`update_check.json`, and `\report`/`\fixture` output go through
pgman's own atomic writer, which opens the file `0600` from the
moment it's created rather than writing at a looser default mode and
`chmod`ing afterward — there is no window where a half-written temp
file is world-readable. The log file is opened separately by the
logging library, so it's `chmod`ed `0600` right after — and again
each time the daily rotation opens a new file at midnight UTC, so a
pgman left running past midnight does not leave the new log at the
umask default; the config/data/cache directories
themselves (`~/.config/pgman/`, `~/.local/share/pgman/`,
`~/.cache/pgman/`) are `0700`, and pgman repairs that mode on every
startup even if the directory already existed looser (an old pgman
version, a backup restore, a stale umask) — unless the path is a
**symlink**, in which case pgman leaves the mode alone entirely
rather than following the link and re-permissioning a directory it
does not own; if you point `~/.cache/pgman` at a shared volume, its
mode stays yours to set. `pgman --upgrade` runs its subprocesses from
`$HOME`, or from that cache directory when `$HOME` is unusable, never
from a shared temp directory (with neither usable it refuses, before
running anything, and says to set `HOME`) — `cargo` and `brew` search upward from
the working directory for a `.cargo/config.toml`, and one in a
world-writable `/tmp` would be anyone's to write. That's a floor, not a
substitute for filesystem hygiene: if your `~` itself isn't otherwise
locked down (shared account, backup that preserves world-readable
ACLs, etc.), still treat the files above as no more private than a
shell history file. `safety.toml` and `pgman.toml` are yours, not
pgman's: the one time pgman writes `safety.toml` is `--init-config`,
which creates a commented copy of the built-in defaults (owner-only,
through the same `write_private`) and refuses to overwrite one that
exists. `pgman.toml` it never writes. Their permissions are otherwise
whatever you set.

**Passwords are never written to disk by pgman.** They live only in
process memory for the duration of the connection, sourced from
`PGPASSWORD` (for a `--dsn` only), a `password_env`-named variable, a
Spring config file's own plaintext `password` key (if present in the
file — pgman doesn't add a new place for it to live), or a URL's
embedded password. From `dataSources.local.xml` pgman reads only the
user name and database names, never its `<secret-storage>` /
OS-keychain-backed password.

## What leaves the machine

- **The database connection itself** — plaintext TCP or TLS to the
  host/port in your DSN (or through an SSH tunnel; see below).
- **The optional update check** — at most once every six hours, one
  HTTPS GET to `https://crates.io/api/v1/crates/pgman` carrying only
  the running version in a `User-Agent` header
  (`pgman/<version> (https://github.com/tombaldwin/pgman)`) and
  nothing else. Turn it off with `--no-update-check` or
  `PGMAN_NO_UPDATE_CHECK` (any value). Every failure mode — no
  network, TLS trust-store issues, a malformed response — degrades
  silently to "no update known"; it's a courtesy notice, never a hard
  dependency.
- **An SSH tunnel**, when `ssh_tunnel` is configured — the system
  `ssh` binary is shelled out to (`BatchMode=yes`), honouring your
  `~/.ssh/config`, agent, and `ProxyCommand`. When the connection came
  from discovery rather than `--dsn`, this is gated behind an explicit
  confirmation naming the bastion (`ssh <user>@<bastion> → <db
  host>:<port>`), because it runs before any Postgres traffic.
- **Nothing else.** No telemetry, no anonymous identifier, no crash
  reporting, no analytics endpoint.

**Inbound surface, not outbound**: the JDBC-tap listeners
(`--tap-listen` / `--tap-udp` / `--tap-otlp`) accept connections
rather than initiate them, but they matter for the same reason — they
are **unauthenticated ingest**. `--tap-listen`/`--tap-udp` bind
`127.0.0.1` by default when given a bare port or `:port` (e.g.
`--tap-listen :7432`); a full `host:port` (e.g. `0.0.0.0:7432`) binds
exactly what you ask for, with no authentication check at any layer.
Auto-enabling only ever picks `127.0.0.1:7432` (triggered by a
`pom.xml` or Gradle build in the launch directory), says so on the
status line — `tap listener on 127.0.0.1:7432 (auto: Java project
detected) · --no-tap to disable` — and `--no-tap` turns it off; a
non-loopback bind is always an explicit, deliberate choice. Only bind
a non-loopback address on a trusted/firewalled network. Events
ingested this way (reconstructed SQL, bound-parameter values unless
the JAR redacts them) are held only in memory — a ring capped at
2 000 events *and* at 64 MiB of text, oldest out first — unless you
pass `--tap-record PATH`, which appends them to a JSONL file you chose
(created owner-only, `0600`, alongside its parent directory) and
stops, with one warning in the log, once that file reaches 256 MiB.
Each listener also caps concurrent connections — and closes one
that goes 30 seconds without completing a frame, so a peer that
connects and then says nothing cannot hold a connection slot
indefinitely — caps every event
field — both the length of each field and, for the list-shaped
`params`, `caller` and `error`, the number of entries in it (64,
the last being a `… +N more` marker), since a list of many short
entries is cheap to send and expensive to hold —
and throttles every warning a peer can trigger — malformed
frames, refused connections, accept failures, idle closes, a
connection ending in error, and a bad line in a `--tap-replay`
file — to at most one per second per log site. The lines that were
suppressed are counted, and the count is carried on the next line
that site emits — which only comes if the condition recurs after a
quiet second; a burst that stops is simply not logged past its first
line. So a hostile or broken client can't blow up memory or flood the
app log — which itself rolls daily
(`pgman.log.YYYY-MM-DD` under `~/.cache/pgman/`, see the table
above).

## TLS

`sslmode` follows libpq's semantics:

| `sslmode` | Encrypted | Certificate verified |
| --- | --- | --- |
| `disable` | no | — |
| `allow` | yes if the server demands it, otherwise no | no. Same wire outcome as `prefer` — pgman makes a single connection attempt, so it can't preserve libpq's "try plaintext, retry with TLS" negotiation order; that order has no observable effect once the server states its own requirement anyway. |
| `prefer` (default when unset) | yes, falls back to plaintext if the server refuses | no |
| `require` | yes, connection fails if the server refuses | no |
| `verify-ca` | yes | the chain to a trusted root, but **not** the hostname — as libpq. Useful through an ssh tunnel (the host is `localhost`) or by IP; an untrusted or expired certificate is still refused |
| `verify-full` | yes | yes, including hostname |

For `prefer`/`require`/`allow`, pgman installs a rustls verifier that
accepts any server certificate — equivalent to libpq's "encrypt
without authenticating the peer." Use `verify-full` on any network
where a MITM is a real concern. When verification is on, trust roots
come from the OS keychain (`rustls-native-certs`) unioned with the
Mozilla bundle (`webpki-roots`), so a fresh container with no
populated system trust store still connects to RDS.

`sslrootcert=<file>` pins the CAs instead: the PEM file's certificates
are then the only ones trusted, and — as in libpq — `require` with a
CA file checks the chain as `verify-ca` does. `sslrootcert=system`
means the default store. A file that can't be read or holds no
certificate fails the connection rather than falling back to the
default store. `sslcrl` / `sslcrldir` are refused (pgman can't check
revocation lists, and ignoring one would accept a certificate you
asked to refuse); `sslcert` / `sslkey` are ignored with a log line,
since pgman doesn't send client certificates.

If the TLS connector itself can't be built, only `disable`, `allow`
and `prefer` go ahead in plaintext; `require` and `verify-*` fail.

**An unrecognised `sslmode` is a hard parse error, not a silent
downgrade.** Values are trimmed and ASCII-lowercased before matching
(so `VERIFY-FULL`, and a value with a stray trailing space or `\r`
from a Windows-authored config file, are accepted and normalised) —
but anything outside the six modes above (a typo like `verify_full`,
an empty `sslmode=`) refuses to parse. An unrecognised value never
silently falls back to the weakest mode chosen without telling you.

## Redaction of connection strings

Every place a DSN could be logged or shown routes through one of two
pure redactors:

- **The parsed-DSN redactor** — used for a successfully-parsed DSN.
  Renders `postgres://user:***@host:port/db`, appending `via
  ssh://user@host` when a tunnel is configured. The password is
  masked; nothing else is.
- **The fallback redactor** — used for a connection-string-shaped
  value that failed to parse (so the form above isn't available).
  Masks inline userinfo (`user:pass@` → `***@`) and any
  `password=`/`pwd=`/`passwd=` query parameter, case-insensitively.

Both redactors — and DSN parsing itself — split the authority using
the *last* `@`, not the first. A password may contain `/`, `@`, `?` or
`#` unescaped (common with generated cloud-provider credentials);
using the first `@` as the userinfo boundary used to both mis-parse
the DSN and let the tail of such a password leak past the fallback
redactor's masking. The search for that `@` stops at the first `?`/`#`
**after the path's first `/`**, since before the path a `?` is still
password material — cutting at the first `?` anywhere made
`postgres://u:p?ss@host/db` parse `p` as the port and redact to
itself.

The fallback redactor goes further than the parser, because it runs
on strings that *failed* to parse: it cuts at the last `@` that could
be a userinfo boundary (one followed by the host, and so by the
path's `/`), rather than the parser's answer. A password mixing `@`,
`/` and `?` cannot be split back out by any rule, and this is what
guarantees none of it is printed anyway; the cost when the guess goes
the other way is a masked host in one log line.

**Percent-encoding.** DSN parsing percent-decodes `user` and
`password` (leniently — a malformed `%XX` escape is kept literal
rather than erroring), matching libpq's URI-connection-string
behaviour. A raw `?` or `#` in a password is now
parsed and redacted correctly, but percent-encoding remains the only
way to represent one unambiguously — a password holding both a `/` and
a `?` is genuinely un-splittable (it is still fully redacted). `host` and `dbname` are **not**
percent-decoded.

Discovery logging (project connections, Spring picks, IntelliJ picks)
always goes through one of these redactors before being written, so
the daily `pgman.log.YYYY-MM-DD` never carries a resolved password.

## Redaction mode (for screenshots)

`pgman --redact`, `:redact`, or `redact_default = true` in
`config.toml` block out where a database lives, so a screenshot of a
real one can be shared. What is in the database stays readable: that
is the point of the screenshot.

It works on the finished frame, after every panel has drawn, so a
hostname in an error footer, the connection card, the environments
overview, an RDS log line or a patch plan is caught the same way, and a
new panel can't forget to. Each redacted column becomes `▓`, so the
layout doesn't move. A `REDACT` badge sits first in the footer.

**Blocked out:**

- AWS account IDs (a 12-digit number on its own, or `1234-5678-9012`);
- IPv4 and IPv6 addresses, except loopback and `0.0.0.0`;
- hostnames under `amazonaws.com` and ARNs;
- the user (and any unmasked password) in a `scheme://user@host` URL;
- your login name (from `HOME` and `USER`), and so your home directory
  in a path;
- every name pgman holds for the session: the connection's host, user,
  database and ssh bastion; the picker's data sources and the
  variables their credentials come from (`password ← $VAR`); the environments
  overview's environments, servers, hosts, databases, secrets, AWS
  profiles and password variables; an open discovery's proposals; and
  `AWS_PROFILE`. A name is matched case-insensitively as a whole word,
  and so is each distinctive part of it, so a truncated `examplecorp-pr…`
  is still caught;
- the project in a directory path pgman was given: a discovery's
  version-table patch directory (and the project config it came from),
  and an environment's patch and migration directories. Each word of the
  path is matched except generic directory words (`git`, `src`, `db`,
  `patches`, `migration`…), so `~/git/examplecorp-api/db/patches` shows
  as `~/git/▓▓▓▓▓▓▓▓▓▓▓-api/db/patches`. A project named after a table
  (`orders`) blacks that word out elsewhere too.

Generic parts stay, so a screenshot still says which database it is:
`examplecorp-prod-replica` shows as `▓▓▓▓▓▓▓▓▓▓▓-prod-replica`, and an
RDS host keeps its region and `rds.amazonaws.com`. The generic words
are environment and role words (`prod`, `staging`, `replica`,
`primary`…), AWS region parts, service words and digits.

**Not blocked out, by design:** schema (tables, columns, functions) and
data (result rows, SQL in the editor). A table named after a client
shows as it is. Nor is pgman's own fixed text, such as the About
card's credit line, even where a word in it matches a redacted name.
The bound parameters the JDBC tap monitor shows under an event are
data too, so `--redact` leaves them readable: an email or a surname
bound to a statement appears as the application sent it. The only
masking they get is the producer's own: pgman-tap replaces a value
with `[redacted]` and the line is labelled `params (some redacted)`.
A value that happens to match a pattern above (an account ID, an IP
address) is still blocked out, as anything drawn is.

**Limits.** Matching is on what is drawn. A known name cut short by the
layout is caught by its parts, but an *unknown* host or account ID cut
short (`2109876543…`) no longer matches its pattern. Free text from the
server (an error message naming a host pgman has never been told
about) is caught only by the patterns above. A segment under three
characters is blocked out inside its full name but not on its own. The
JDBC tap monitor's app column and the caller class names it shows
(`com.examplecorp.billing.InvoiceRepository`) are not redacted: they
come from the application, not from pgman's own state. Look at a
screenshot before you share it.

Display only: what `y` copies, the editor's text, the log file, reports
and exports are the real values. The TUI only: `--batch`, `pgman
query`, the `env` commands and `pgman mcp serve` print unredacted.

## Reporting a vulnerability

See [`SECURITY.md`](../SECURITY.md) — do not open a public issue for
security problems.

## Implementation notes

Classification and guards live in `src/safety.rs`; DSN parsing,
redaction, and TLS mode handling live in `src/conn.rs`.
