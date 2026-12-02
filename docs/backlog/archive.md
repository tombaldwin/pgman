# pgman backlog — archive

Completed pgman work, moved out of `BACKLOG.md` so that file holds only
open items. Newest at the top within each section.

## Done

Historical record. Newest at the top within each section.

### 2026-12-02 Encrypted dumps on post-quantum age keys *(see CHANGELOG → Unreleased)*

- RUSTSEC-2026-0620 (curve25519-dalek 4.1.3 through age 0.11) turned
  cargo-deny red. Tom: move to age 0.13 now rather than ignore it.
- Dumps are encrypted to `age::pq` keys; classic X25519 keys open old
  dumps only, and a classic `encrypt` setting is refused at the dump
  with how to make a new key.

### 2026-11-17 MCP execute follow-ups *(see CHANGELOG → Unreleased)*

- Named connections: `execute` takes `connection`, resolved as `pgman
  dump` resolves a target, protected by the same rules.
- The run's standby check is tested (`run_on`, a plan whose database
  turns out a standby when the run connects).
- `pgman execute`, the command-line twin.
- `UPDATE … FROM` and `DELETE … USING` are counted, as a semi-join.

### 2026-11-13 backlog pass *(see CHANGELOG → Unreleased)*

- The sessions panel stays open on a failed load (CockroachDB's `q`
  quitting pgman).
- `I`, `:fixture` and cell edit refuse a subquery, function or CTE as
  their table.
- MCP's read-only refusal says why (`query`, `explain`).
- A refused cell save opens the editor again with the value; a
  no-row-matched edit names row-level security.
- The connection card's render test under a long HOME.
- Result diff: no NULL key; `'NULL'` text quoted; a partial side says
  so; `D` pins afresh over another table's A; the same columns in
  another order line up.
- Filtering after scrolling down shows the matches from the top.
- The schema wizard's cut detail strip says how many lines are cut.
- `pgman copies prune`, and the TUI's `EXPIRED ×N` footer badge.
- The rules digest, and whether it was confirmed, in a masked dump's
  journal event and `copies show`.
- Schema diff (`pgman diff`, MCP `schema_diff`, a dry run) compares
  CHECKs, views' definitions and functions.
- A rules file asked about again says what it now also keeps and no
  longer keeps; a confirmation is journalled (`rules`).
- MCP `schema_lint` runs the advisor, with its evidence; `\report`
  carries the evidence too.
- ADV002 raises `work_mem` for the role it can help.
- Protection resolves each name once per run, for at most 2 s.
- A cell edit's confirm names a column shown under another name both
  ways.
- A standby's read-only pin is asked again at the next connect.
- Log4j's bracketed logger (`DEBUG [org.hibernate.SQL] select …`) is read.
- The wizard's live checks and advisor wait for an open transaction to
  end.
- `JOIN … ON` offers a multi-column foreign key as one predicate.
- Killed by evidence: "cell edit compares the FROM table by name only:
  a same-named view earlier on the search path is bypassed" (v0.2.0
  panel). The server names the view, not the table under it, as the
  columns' origin, so the edit is refused as a view;
  `u_refuses_a_view_that_shadows_its_table` pins it on a real server.
- An edited cell is sorted and filtered by its new value.
- Classifier: a number measuring a secret (`access_token_lifespan`) is
  kept (an interval or date already was), and isn't a location either
  (`geo_status_timeout`); `store_fname` isn't a first name; a flag
  named for pay (`pay_invoices_online`) is kept.
- Killed by evidence: "a tab switched away from mid-save keeps its old
  snapshot". A tab can't be switched, opened or closed while a query
  runs (the save is one), and the commit prompt takes the keys while an
  edit waits; `tabs_hold_still_while_a_query_runs_or_an_edit_waits`
  now pins both.
- `Ctrl-C` cancels an edit waiting from row detail too (the grid's
  already did).
- An unqualified FROM resolves along the session's search path (the
  INSERT yank, `:fixture`, cell edit); `:fixture` keeps a schema other
  than `public`.
- Killed by evidence: "the schema reload has no `lock_timeout`
  backstop" (v0.2.1 polish). Filed at 15:12 on 2026-10-24 and fixed at
  17:23 the same day by 2f2aa5b (`schema::fetch_bounded`, pinned by
  `a_reload_behind_a_catalog_lock_gives_up_and_says_why`); the entry
  stayed.
- ADV003, autovacuum behind: `VACUUM (VERBOSE)`, not a lower scale
  factor. Killed by evidence, its other half: the `ALTER TABLE … SET
  (autovacuum…)` doesn't queue behind a reader (SHARE UPDATE EXCLUSIVE;
  it ran at once beside an open SELECT on the test server).
- Killed by evidence: "a static environment's primary row is never
  probed" (v0.2.0 panel). 130c4c3, the day before, links a static
  replica to its primary and reads the primary through it, as
  docs/environments.md says: the primary's row says `via replica`, and
  isn't connected to by design.

### Release plan history (from PLAN.md, 2026-11-12)

PLAN.md's windows from v0.2.1 to v0.5.2, as they stood.

#### Where we were (2026-10-28)


**v0.2.1 is released** (2026-10-25): GitHub release (Latest), crates.io,
and the Homebrew tap, with the in-repo formula to match. v0.2.0 and
v0.1.0 went out on 2026-10-24 and 2026-10-22. The release flow is the
one in `docs/development.md`: one bump commit (Cargo.toml, Cargo.lock,
CHANGELOG heading and links), tag on a green SHA, draft from
`release.yml`, publish on Tom's go, then the formula.

v0.2.1 went: a four-reviewer panel, two fix branches merged on main, a
re-review of the fixes (two MEDs: the reload's lock bound racing
earlier work, a reload aborting the operator's transaction), fixed, and
a re-check GO. The phases and panels up to v0.2.0 are in
`docs/backlog/archive.md` → Release plan history.


#### Encrypted dumps (phase 2b), the panel's leftovers, polish (2026-11-02)

On Tom's "all 3". Merged to main, unreleased:
- **Phase 2b:** `encrypt = "kms:…" | "age:…" | "none"`, `pgman key new|list`,
  masked and raw dumps encrypted with the header bound to the encrypted
  manifest, and restore through a private temp copy. A protected
  environment's raw and masked dumps need `encrypt`. Tom chose age 0.11
  with two build-time advisories ignored. A Fable panel (crypto and
  data path, then a closing reviewer) found a forged archive naming a
  path to delete and plaintext left by a killed restore; both fixed, GO.
- **The v0.4.4 panel's masking leftovers:** hash names, sub-lookups,
  text-keyed lookups, translations by language.
- **Polish:** the tap's narrow views, the connection-lost card's FATAL
  paths, `demo.gif` re-recorded from a scratch HOME.
Then, from a client's first MCP dump and restore: the confirmation box
starts ticked (Claude Code re-showed an unticked required box until the
300s wait ran out), questions and answers logged, unreadable partitions
counted by parent, the restore's grants note, and discovered names
explained. Released as v0.5.0 on Tom's "go" (2026-11-02): minor, as a
protected environment's dumps now need `encrypt`.

#### Production-twin patching; rules confirmed over MCP (2026-11-11)

On Tom's "build all 4": safety.toml keys by `ENV/DATABASE` and
`ENV/SERVER/DATABASE`, every blocked statement listed in a plan,
`-- pgman: allow <guard>` in a patch, and MCP's one-run lift of a
refusal (never past a project's own rules). Then, on the client Lead's
ask with Tom's go, MCP's `dump` confirms a new or changed committed
masking rules file by the database's name typed. Released as v0.5.2 on
Tom's "go".

#### The MCP Registry listing (2026-11-09)

On Tom's ask, passed on by agentlink: `server.json` (a cargo package,
`pgman mcp serve`), the README's visible `mcp-name:` line, and a
release job publishing to registry.modelcontextprotocol.io after
crates.io. Released as v0.5.1 on Tom's "go", the job's first real run.

#### Lookup keys, key-value values, card hashes; CI's crash (2026-10-31)

On Tom's "go" after v0.4.3. On main, unreleased: a key into a lookup of
personal answers NULLed rather than following the lookup's keep (the
client's plan hashed five special-category keys in step with their
lookups, so they still joined), a key-value table's value and a bag of
data NULLed (Keycloak's SMTP password), card/account/user hashes
rehashed, an Odoo preset. CI prints the test server's log on failure
and gives it a 512 MB /dev/shm; the concurrent index test has its own
database. A Fable panel (two reviewers, a closing one, and a re-check
of its fixes) found a rules-file null still hashed and joined, lookup
keys unlinked far too widely (a health schema's staff keys), audited and
tenant-scoped lookups missed, and Keycloak's session notes kept; all
fixed. Released as v0.4.4 on the panel's GO (2026-10-31).

#### The classifier on open-source schemas, and a client's rules file (2026-10-30)

On Tom's "both". `masking show` over GitLab, Keycloak, Odoo 18, Synapse
and AdventureWorks found leaks (an employee's national ID, hashes of a
card's last digits, a login id, external ids, pay words), noise, and 850
CHECK "problems" on GitLab that the masked value passes for certain. On
main, unreleased: CHECKs that only bound a length pass and bound the
fit (GitLab 850 → 87 real), the leak vocabulary, a hash of something
guessable rehashed, settings and free-text words on flags kept,
framework presets. The rest is in BACKLOG.md (masked dumps). A reviewed
`.pgman/masking/<db>.toml` is drafted on a branch of the client's repo,
not pushed; Tom confirms it at a terminal before its first dump.
A Fable panel (three reviewers, then a closing one on the fixes) found
privacy regressions in the new rules, a short unique column passing the
plan, and domain CHECKs unread; all fixed. Released as v0.4.3 on the
panel's GO (2026-10-31).

#### The first masked dump of a real schema (2026-10-30)

On Tom's "staging": `masking show`, a masked dump, a restore and `copies
rm` against a client's demo environment, with the journal to CloudWatch.
Found and fixed on main, unreleased: folded camelCase names kept as they
were (dates of birth, phones, bank and passport numbers: a leak), a
masked value a CHECK constraint refuses stopping the restore, and `copies
rm`'s unexplained "password missing". CloudWatch carried every event.
Released as v0.4.2 on Tom's go (2026-10-30).

#### v0.4.1 released (2026-10-29)

Compatibility fixes from checking pgman against PostgreSQL 10–17,
YugabyteDB, TimescaleDB, PostGIS and Supabase in docker: slow queries
on 12, masked dumps on 10 and 11, restores into YugabyteDB, extension
schemas out of the lint, masked dumps refusing TimescaleDB hypertables,
and LINT101's index column. Released on Tom's "release".

#### 0. v0.3.1 released (2026-10-28)

The Homebrew formula depends on libpq and its wrapper names it in
PGMAN_PG_BIN; dump and restore look in --pg-bin, PGMAN_PG_BIN,
Homebrew's libpq, then PATH. Published on Tom's ask: GitHub release,
crates.io, the tap (11e8b14). Checked with a real `brew upgrade pgman`
(it pulled libpq in; a dump with libpq off PATH found it).

#### v0.3.0 released (2026-10-28)

`pgman dump`, `restore`, `run`, `apply` and MCP `dump` / `restore`, on
Tom's go. Published 2026-10-28: GitHub release, crates.io, the Homebrew
tap (with a libpq caveat). The panel (four reviewers) and its re-checks
are in `docs/backlog/archive.md`; what they left for later is in
BACKLOG.md → From the dump/restore review.

#### 1. Masked dumps and the life of a copy — phases 1, 1b, 2a in v0.4.0

`docs/design/masked-dumps.md`, third draft (2026-10-28): two review
passes (four Fable reviewers, then the same four plus a fresh one) and
Tom's decisions. Masked by default with built-in rules (undecided columns
NULLed, or the type's empty value, and named); encrypted from phase 2b;
every copy tracked from dump to deletion with a reason and a journal,
local and to CloudWatch; kept from an MCP-only agent. Thirteen decisions
made, plus `unattended = true` (Tom: allow it, operator level only).

Phase 1 built 2026-10-28, unreleased: the dump policy (`src/policy.rs`),
the typed name and reason for protected dumps, `--schema-only`,
`--reason`, `--ticket` (from the branch), MCP protected dumps schema
only, the journal (`src/journal.rs`) and `pgman copies` list, show, rm,
report (`src/copies.rs`). The design note's "Phase 1 as built" says
where it differs.

Phase 1b built 2026-10-29, unreleased: the journal to CloudWatch
(`src/journal_send.rs`).

Phase 2a built 2026-10-29 on the `masking` branch, not merged: masked
dumps and their restore, the rules file, `masking show`/`check`, the
protected default to masked, MCP masked dumps with confirmed rules and
no raw protected copies, `copies rm` dropping databases, the dump
directory and synced-folder checks, the leak test, `docs/privacy.md`.
The design note's "Phase 2a as built" lists what differs and what is
left (in BACKLOG.md). A four-reviewer Fable panel (leaks, archive and
restore, policy and MCP, a hand-driven session) found three blockers
and a dozen HIGH/MEDIUMs, fixed on the branch ("After the review
panel" in the design note); merged and released as v0.4.0 on Tom's go
(2026-10-29). Next: 2b (encryption).


### 2026-10-24 v0.2.1 window *(done, PLAN.md)*

#### 1. Housekeeping · mechanical · done on `housekeeping-0.2.1`

This file rewritten; done phases archived; stale backlog items dropped.

#### 2. First impressions · behaviour

The rough edges a new user meets in the first minute, from the v0.2.0
panel. One commit each; a snapshot pins each visible fix.

- **F-key-only hints**: start card `F4 JDBC tap` / `· F4 to look`, help
  heading `F3 notify`; show `:tap` / `:notify` beside them.
- **README's feature list** doesn't mention cell editing or paging; the
  README `demo.gif` shows 0.1.0's chrome; crates.io's README has relative
  `docs/` links that don't resolve there.
- **`--demo` writes `pgman.log`** although "no disk writes" is claimed.
- **The title's date reads as unexplained** (`pgman 0.1.0 · 2026-10-22`
  on a later day). Say it is the release date, or drop it.
- **Result diff title at 80 cols** cuts off `key: id (primary key)`; put
  the key before the query text.
- **`:fixture`'s status is elided mid-note** at 160 columns, eating
  "(fetched rows only · more not fetched)".
- **Schema wizard detail pane wraps mid-word** at 80x24 / 60x16, and its
  header's last column reads `tit`.
- **The result title is cut by the border at 80 columns** when a filter
  is active and the counts reach five digits.
- **Tap polish**: the N+1 row's caller is cut at the border without `…`;
  the start card at 60x16 drops hint rows with no "more" marker;
  docs/tap.md's "JAR backpressure" label puzzles an OTLP-only user.

#### 3. Correctness from the v0.2.0 panel · behaviour

- **Connect hangs behind an ACCESS EXCLUSIVE lock.** Bootstrap's catalog
  reads (`pg_get_indexdef`) wait forever ("connecting…") with no
  `lock_timeout`, and backends pile up behind it.
- **Lost during a running query, card and footer disagree**: the card
  says `the connection to the server closed` while the footer has the
  query's `terminating connection due to administrator command`. Let a
  57P01/57P02 `QueryFailed` behind the card refresh its reason; the
  late-Booted closed-client path drops the forwarder's FATAL too.
- **The header says `Session: writable` on a standby** in the paging
  view's status; read the pinned read-only state there too.

### 2026-10-22 NULL cells *(done, see docs/backlog/null-cells.md)*
- NULL and the empty string look the same (release panel M1): grid
  cells are `Option<String>`; NULL draws as a dimmed `NULL`
  (`theme.null_cell`), an empty string as nothing in the grid and
  `(empty string)` in row / cell detail; the `I` yank writes `NULL`
  vs `''`; CSV writes NULL unquoted and `''` as `""`, TSV writes `\N`,
  Grid JSON `null`; sort is NULLS LAST ascending / FIRST descending;
  `/null` and `f null` find NULLs; the diff and the DBUnit capture
  keep them apart.
- Found on the way: the `I` yank wrote number- and boolean-looking
  text bare (`007` came back `7`) and its column names unquoted;
  `quote_ident` never quoted reserved keywords; `F` on a NULL built
  `WHERE id = NULL`; an attribute-less fixture row was not SQL.

### 2026-10-21 backlog pass *(all done, see CHANGELOG → The backlog pass)*
- `\df [pattern]`; schema-browser indexes, `p` sample rows, `d` DDL
  copy (covers both DDL items); LINT107; JOIN … ON foreign-key
  completion.
- `sslmode=verify-ca` chain-only verifier; NUMERIC / date / array cells
  in the `T` / `L` panels (text protocol); non-ASCII dollar-quote tags;
  `has_where` counts only a top-level `WHERE`; streaming update-check
  cap; `P`'s RDS resolve guard test.
- Release-panel polish: multi-line error footer, connection card paths
  wrapped whole, `--demo` tap quiet at launch, `--upgrade` refuses with
  no private directory, `--batch` repairs directory permissions,
  `pgman query 'SQL' [--json]`.
- Killed by evidence: `Q` / `/` silent no-ops (already said so; now
  guarded by a render test); the tap memo's generation counter (already
  `App::tap_generation`); `:about` (exists); IntelliJ local passwords
  (IntelliJ keeps them in the OS keychain, never the XML).
- The integration suite names everything it creates `pgman_it_<what>_<pid>`
  and drops it when the test binary exits (plus anything a killed run
  left); the ~400 relations already leaked were dropped by hand.
- Verified by hand: `--tap-record` creates its file 0600 and new
  directories 0700, and tightens a pre-existing 0644 file (macOS; the
  same `open(2)` / `fchmod` calls on Linux).

### 2026-09-02 grooming catch-up
- **psql backslash command routing — extras.** `\l` (database list) and
  `\x` (expanded row view) now ship alongside `\d` / `\dt` / `\dn` / `\?`
  / `\q` / `\timing` (see Done → Editor); `\df` (functions) is still
  missing and stays open in `BACKLOG.md`. *(done 2026-09-02, see
  CHANGELOG)*

### Dependency + CI catch-up — 2026-08-24 *(all done)*

Brought pgman level with ebman, which had just done the same work and
made most of this cheap.

- [x] **ratatui 0.30 / crossterm 0.29 via tb-tui-common 0.2.0.** Zero
  code changes. The wall of type errors a naive bump produces is a
  two-versions-in-one-tree clash (tb-tui-common 0.1.3 pinned ratatui
  ^0.29, and 0.30 moved types into ratatui-core), not an API migration.
  The evidence that matters for a TUI bump is the 16 committed insta
  render snapshots, every one of which matched the 0.29-accepted layout.
  Confirmed that harness can fail: renaming one pane title fails 11 of
  the 16.
- [x] **All 7 dependabot PRs closed** (#3, #5, #6, #7, #8, #13, #16).
  Taken locally rather than merged so fallout landed in the same commit
  — criterion 0.8 deprecated `black_box`, which needed a follow-up edit.
- [x] **`toml` 1.1 (spec 1.1.0), with a guard test.** pgman differs from
  ebman here: it *writes* TOML in `saved::save_to`, so emitting 1.1-only
  syntax would mean a saved-query file that an older pgman cannot load —
  silent data loss on a downgrade. Checked rather than assumed: 1.1
  still emits 1.0-style escapes inside a multi-line basic string. Pinned
  by test. The first version of that test was worthless and only the
  mutation run exposed it — it called `toml::to_string_pretty` directly,
  so it pinned the crate rather than pgman's write path.
- [x] **cargo-deny green for the first time since 2026-07-25.**
  RUSTSEC-2026-0194 and -0195, two denial-of-service paths in quick-xml
  0.36, fixed by moving to 0.42 rather than waived. Six majors but
  mechanical: quick-xml went str-based, so the `from_utf8` round-trips
  collapse and `BytesText::unescape()` becomes the infallible
  `xml10_content()`. One change is *not* mechanical — attribute values
  now undergo XML attribute-value normalisation, so a literal newline in
  an attribute collapses to a space. That does not touch our own files
  (we write `&#10;`, which the spec exempts) but does change how we read
  another tool's fixture. Both halves pinned.
- [x] **Removed a dead deny.toml waiver.** RUSTSEC-2024-0436 suppressed
  `paste`, pulled in transitively by ratatui 0.29. The 0.30 bump dropped
  it, so cargo-deny was flagging the exception itself as unused.
- [x] **Pinned `candor-scan` to 0.31.0.** It was unversioned, so the
  DB-boundary gate moved underfoot — a newer scanner classifies the same
  source differently and the job can go red on a commit that changed no
  code. That happened in tb-tui-common this week. Verified the pin keeps
  the gate green before committing it.
- [x] **`.candor/deps/`** (272 dirs of transient scan cache) was
  untracked but not ignored, one `git add -A` from being committed.
- [x] **Integration job green, and the refusal it hid now covered.** Two
  tests had been failing since 2026-07-25, refused by pgman's own safety
  gate: they run `BEGIN; SELECT 1; COMMIT` and a `DO $$ .. $$` block,
  both correctly classified `Other`. The tests predate the 2026-06-12
  tightening in 4a2ac6e and were never updated. Fixed with `--yes` and a
  comment on each. But that removed something: those two were, by
  accident, the only end-to-end evidence the binary honours the gate —
  they were covering it *by failing*. Added
  `batch_refuses_a_guarded_statement_without_yes`, mutation-verified.
  This is the ebman 0.14.0 class of bug (`lint --fix` bypassing
  `safety.envs.*.read_only`), which is why it was worth closing.

- [x] **Server notices could be lost on exit in batch mode** — the real
  bug the red integration job was hiding. `batch::run` drained the
  notice channel in a detached `tokio::spawn` and returned without
  sequencing the two, so a `RAISE NOTICE` / `RAISE WARNING`, a "relation
  already exists, skipping", or constraint context could vanish whenever
  process exit won the race. Silently, which is worse than not printing
  it. Now holds the JoinHandle and awaits it (bounded 2s) after dropping
  the client, on **both** exit paths. Proving it took care, because the
  race does not reproduce locally — the test passes 20/20 on the unfixed
  code. Made deterministic by delaying the printer 200ms: the old shape
  then fails with the exact CI error, the fixed shape passes. Worth
  noting how it surfaced: it had been sitting behind the safety refusal
  for two months, because the test that would have caught it never got
  as far as its own assertion.

### Second full-codebase review (post-decomposition) *(all fixed)*
A max-effort review of the whole tree (9 finder angles + per-finding
verification + a sweep). 14 real bugs found and fixed on
`fix/review-findings-2`; 5 candidates were verified false and dropped.
Shipped fixes:
- **Editor crash**: Ctrl-Z/Ctrl-Y after Tab-completion left the
  completion cycle's stale byte offsets live → next Tab `replace_range`
  panicked. Undo/redo now clear the cycle.
- **`--batch` bypassed the safety guards**: the CLI path ran SQL with
  only `read_only`/`statement_timeout`, never the per-statement
  `Guard`. Now routes every split statement through
  `check_batch_safety` (Block refuses; Confirm needs the new `--yes`).
- **Stale `grid_view.source` after reconnect** → `I` (row→INSERT)
  emitted SQL against the previous DB's table. `reset_grid_view` now
  clears `source` (and bookmarks).
- **`split_statements` ignored dollar-quoting** → a `;` in a
  `CREATE FUNCTION $$…$$` body shattered/over-guarded it. Splitter +
  comment-stripper are now dollar-quote aware.
- **`query_running` stuck forever** after a mid-query reconnect (the
  reset message was dropped as stale). Cleared in `start_connect`.
- **Schema cache never refreshed after DDL** — completion/browser/lint/
  FK-nav went stale until reconnect. A DDL `QueryOk` (or the commit of a
  wrapped DDL) now spawns a background `schema::fetch` →
  `SchemaRefreshed`.
- **Bookmarks** were a flat App map keyed by raw row index → resolved
  against unrelated results / other tabs. Now per-tab (in `TabSnapshot`)
  and cleared on grid replacement.
- **`centered_pct` u16 overflow** panicked / mis-rendered overlays on
  713+ column terminals. Now computes in u32.
- **Auto-refresh reset the Sessions/Slow-Queries cursor to 0** every
  tick. Now clamps (preserves) the selection.
- **Plain-EXPLAIN error caret off-by-one** (subtracted 23 for a 22-char
  prefix). Fixed to 22.
- **`subst` ignored double-quoted identifiers** → a `?`/`$N` in a quoted
  column name miscounted/corrupted. Now tracked like single quotes.
- **OTLP `ts_unix_micros` unclamped** while duration was capped → one
  hostile span poisoned the N+1 time window. Derived from start + capped
  duration.
- **Raw `ssh_tunnel` param logged** via `tracing::warn!` — the one
  connection-string value escaping redaction. Value dropped from the log.
- **Dead no-op loop** in `from_parse::parse_from_tables_resolved` removed.
- Cleanup pass (follow-up, behavior-preserving — verified by the test +
  snapshot suite):
  - **`ListCursorNav` applied** to the 7 tap-monitor handlers + row-detail,
    result-diff, and cell-detail-json panels via a `CursorAt { cursor, len }`
    adapter + an `apply_list_nav_key` helper (the j/k/g/G/PageUp/PageDown
    clamp lives once now). `schema_browser` and `explain_tree` left as-is —
    their nav is intertwined with bespoke keys (`[`/`]`/`+`/toggle) and, for
    explain, converting would *add* paging it didn't have (a behavior change).
  - **Bootstrap parallelised** — `schema::fetch`'s four catalog queries, and
    the top-level version probe + bootstrap query + schema fetch, now run
    concurrently via `tokio::join!` (pipelined on the one connection),
    collapsing ~6 serial round-trips toward one. Cuts time-to-interactive on
    a tunnelled/high-latency link.
  - **Editor highlight memoised** — `draw_editor` caches the lex+classify
    spans keyed on the buffer text (cleared on schema change), so the
    O(identifiers × schema) classify no longer re-runs every frame (≈9fps
    during animation) for an unchanged buffer. `Span` is `Copy`, so the
    cache hit is a cheap clone.
  - **`is_cost_checkable` NOT folded into `safety::classify`** *(evaluated —
    declined)*. They answer different questions: `classify` is the safety
    router; `is_cost_checkable` decides whether an `EXPLAIN`-cost preview is
    worth/possible. Folding would regress its deliberate `SHOW` exclusion
    (you can't `EXPLAIN SHOW`) and drop its cost-preview-specific `LIMIT`
    self-bounded check. The minor keyword-extraction overlap isn't worth a
    behavior regression.

### Credentials & config

- **Spring profile-specific overrides.** `application-<profile>.yml`
  (and `.properties` / `bootstrap*`) now overlay the base
  `application.yml` per datasource prefix, matching Spring's
  profile semantics — a profile that sets only a password (or
  only a URL) inherits the rest from the base and produces a
  complete pick, where before it produced none. Pure core in
  `creds::spring`: new `SpringDatasourcePartial` (url/username/
  password all optional) + `parse_properties_partials` /
  `parse_yaml_partials` (unfiltered, url-optional — so a
  password-only prefix still surfaces); `parse_properties_all`
  refactored to sit on top of the partials + the JDBC-URL
  filter (output unchanged, 17 existing tests still green);
  `merge_partials(base, profile)` overlays by prefix (profile's
  non-empty fields win, base fills the rest, profile-only
  prefixes appended); `split_config_name(stem)` → `(family,
  Option<profile>)`. `main.rs` discovery is thin glue: two
  passes (accumulate bases, then merge each profile over its
  family's base — two passes because `application-prod.yml`
  can sort before `application.properties` across the `.`/`-`
  boundary), emitting picks via `jdbc_to_dsn` + `Dsn::parse`.
  8 new tests (password-only prefix emitted, partials keep
  non-jdbc unlike `_all`, merge overlays password + inherits
  url, empty overlay value doesn't clobber, profile-only prefix
  appended, profile url overrides base, `split_config_name`,
  yaml overlay end-to-end).

### JDBC tap

- **Gaps found building pgman-tap (2026-10-22).** The List view shows
  the focused query's bound `params`, with a `params (some redacted)`
  marker when `params_redacted` is set (`TapEvent::params_summary`,
  pure; the detail rows are reserved on a COMMIT row too, so the list
  doesn't change height under the cursor). The OTLP ingest stamps a
  span's `startTimeUnixNano` — `ts_unix_micros` is the statement's
  start on the wire, now documented — so back-to-back spans no longer
  inflate the Pools view's peak. The monitor's status line follows
  events that arrive while it is open (`TapHealth::monitor_status`)
  instead of reading "no events yet" for the session.
- **L2 — pool-saturation gauge (live view).** Fifth
  TapMonitor view (`List → Hotspots → Callers → Transactions
  → Pools → NplusOne → Baseline`), groups the ring by
  connection-pool name. New `PoolStats` + `group_by_pool` in
  `tap/insights.rs`: per-pool query count, error count,
  distinct-connection breadth, peak in-flight concurrency
  (pure `peak_concurrency` sweep-line over each query's
  `[ts, ts+duration]` interval, +1-before-−1 at equal
  timestamps so point queries register and adjacency doesn't
  under-count), total busy time, p95. Untagged traffic lands
  in `<unknown>` so the rollup is total-conserving; non-query
  events skipped. Sort: most-contended first (peak desc →
  distinct-conns desc → busy desc → pool asc). Wired through
  `App::current_pools` / `tap_pools_cursor` /
  `on_tap_monitor_pools_key` / `cycle_tap_view`, the
  `draw_tap_monitor_pools` renderer, and the report (Markdown
  + HTML Connection-pools section + `report_snapshot`).
  Cheatsheet bumped to "7 views". The `saturation %` vs a
  configured HikariCP max is deferred — no max is derivable
  from query events; it waits on the JAR shipping `pool-max`
  in its heartbeat. 18 new tests (5 `peak_concurrency`:
  empty / disjoint / full-overlap / zero-duration / partial;
  7 `group_by_pool`: bucketing / unknown bucket / skip
  non-query / errors+distinct-conns / contention sort /
  empty; 1 pools-view navigate+clear; 2 report pools section
  render + empty placeholder; updated the view-cycle tests to
  seven views and the HTML-sections test to include
  Connection pools).

- **Refactor — decompose `ui.rs` + DRY scroll math.** The
  5,200-line render module was split into `src/ui/` with
  `ui.rs` kept as the module root (the `draw` dispatcher,
  chrome — header / body / footer / tab-bar / splash — and the
  shared helpers `centered` / `centered_pct` / `scroll_offset` /
  `bordered` / format + `pub(crate)` helpers and tests). The
  panel renderers moved out byte-identical (only a relocation +
  `pub(super)`) into `ui/editor.rs` (editor + completion popup),
  `ui/results.rs` (grid, row/cell detail, result-diff),
  `ui/schema.rs` (schema browser + lint), `ui/panels.rs`
  (about / help / confirm / log-pick / conn-pick / explain-tree /
  slow-queries / sessions / saved-queries + prompts /
  notifications / error-detail), and `ui/tap.rs` (the
  `draw_tap_monitor*` family + tap-only helpers). Each child is
  `use super::*;`. The submodule is named `results` (not `grid`)
  to avoid clashing with `crate::grid`. Also extracted the
  inlined scroll-offset idiom (`if c >= v { c+1-v } else { 0 }`)
  into one `scroll_offset(cursor, visible)` helper and replaced
  16 exact-match sites; non-matching variants (reserved-header
  rows, three-branch cell-detail scroll) left inline. 1 new
  unit test; all insta snapshots unchanged (render byte-for-byte
  identical). Build + 1,099 tests green.

- **Refactor — split `tap.rs` into a directory.** The single
  file had grown past 4,300 lines, mixing wire schema, L1
  transports (TCP / UDP / OTLP / replay), and L2 insights
  (Hotspots / Callers / Transactions / N+1 / baseline diff)
  in one module. Split into `src/tap/` with `mod.rs` (schema
  + `parse` + `forward_or_drop` + drop atomics + the shared
  `now_unix_micros`), `insights.rs` (Hotspots / Callers /
  Transactions / diff / N+1 detector), `replay.rs`
  (`parse_replay_line` / `record_line` / `run_replay_file`),
  `otlp.rs` (OTLP parser + HTTP server), and `listener.rs`
  (TCP + UDP listeners). `pub use submod::*;` keeps the
  public API identical so every callsite (and the ~237
  tests still in `mod.rs`) is unchanged. Build green, all
  tests pass. Tests remain in `mod.rs` for now — moving
  them alongside their submodules is a follow-up.

- **L2 — pool column in Transactions view + report.**
  `TxnStats` gains `pool: Option<String>` (populated from
  the first event in the bucket that carries one). Both
  the live `Mode::TapMonitor` Transactions render and the
  report's Transactions section (Markdown + HTML) add a
  Pool column. Surfaces "did this write hit the replica
  pool by mistake?" as long as pools have meaningful
  names. Partial credit toward read-replica awareness;
  full classification still waits on the JAR to ship
  `pool_role`. 3 new tests (group_by_txn carries pool
  from first-with-pool event, distinct pools stay in
  distinct buckets, report renders Pool column +
  populated value in both Markdown and HTML).

- **Report polish: HTML parity + summary block.** Pulled
  the HTML renderer up to feature parity with Markdown by
  adding the missing Callers / Transactions / Baseline-
  diff sections. New pure `SummaryStats` + `summary_stats`
  helper shared by both renderers — total events, unique
  fingerprints, N+1 + lint counts, total + open
  transactions, baseline label ("none captured" / "no
  changes vs baseline" / "N changed fingerprint(s)").
  Summary block renders at the top of both formats so a
  reader gets the gist before scrolling. 5 new tests
  (event-count + baseline-label derivations, open-txn
  count, markdown summary block placement before
  divider, HTML has all six section headings, HTML
  summary inline count).

- **`--tap-record <path>` capture sink.** Pair to
  `--tap-replay`: every event flowing through the adapter
  task is teed to a JSONL append-only file. New
  `Serialize` derives on `TapEvent` / `TapKind` /
  `TxnOutcome`; new `record_line(event)` pure helper
  ensures `received_at_unix_micros` is dropped on
  serialize (it's `#[serde(skip)]`), so the capture is
  clock-skew-safe across hosts. The replay path
  re-stamps on receive — captured + replayed events are
  indistinguishable from live ones downstream. Adapter
  task opens the file once in append mode, writes each
  event on its own line, flushes per-event so a Ctrl-C
  doesn't lose the tail. Write failures log + drop the
  record (live pipeline is the priority). Startup warning
  when `--tap-record` is set without any source transport
  (would otherwise silently produce nothing). Adapter is
  spawned only when at least one source is configured;
  the record sink rides on it. 3 new tests
  (round-trip-via-replay, received_at-not-serialized,
  heartbeat-and-txn-boundary-kinds round trip).

- **L1 — UDP listener (opt-in transport).** Companion
  to the TCP listener for cases where the JVM side must
  never block on telemetry (production critical paths)
  and lossy delivery is fine. New `run_udp_listener(addr,
  tx)` in `src/tap.rs` — `tokio::net::UdpSocket::bind`,
  recv loop, decode each datagram via the existing
  `tap::parse`, stamp `received_at_unix_micros`, forward
  through `tx`. `TAP_UDP_MAX_DATAGRAM = 64 KiB` so a
  hostile or misbehaving sender can't push us into
  oversize allocations. Parse failures logged via
  `tracing::warn` and dropped — one bad datagram never
  takes out the listener. CLI: new `--tap-udp <addr>`
  flag (same address parser as `--tap-listen`); shares
  the same `tap::TapEvent → AppMsg::TapEvent` adapter
  task as the TCP listener so the App side is transport-
  agnostic. 3 new tests (decodes-one-event end-to-end via
  real loopback sockets, drops-malformed-and-keeps-
  serving, serves-multiple-in-succession).

- **L6 — report export.** New `src/report.rs` module:
  pure `render_markdown` / `render_html` over a
  `ReportSnapshot` (title / generated_at / connection /
  lint_findings / hotspots / callers / transactions /
  nplus1 / baseline_diff). `format_for_path(path)` picks
  HTML for `.html`/`.htm`, Markdown otherwise. Every
  section always appears even when empty so a diff of two
  reports surfaces additions cleanly. Markdown escapes
  pipes / backticks / newlines; HTML escapes `<>&"`.
  Backslash dispatcher in app.rs adds `BackslashCmd::
  Report(Option<String>)` + `dispatch_report` that
  snapshots state via `App::report_snapshot()`, renders,
  and writes via `tui_common::util::write_atomic`. Default
  path is `cache_dir/report-<unix-secs>.md`. Standard
  `\report` / `\report <path>` shape; status-line confirms
  the write. New `format_unix_secs_utc(secs)` pure helper
  with civil-from-days conversion (Howard Hinnant's
  algorithm) — no chrono dep. Cheatsheet entry added; help
  snapshot regenerated. 13 new tests (10 pure
  `render_markdown` / `render_html` / format detection /
  HTML escaping / Markdown escaping / empty-section
  placeholders / hotspots + lint tables, 3 integration:
  `\report` writes markdown, `\report report.html` writes
  HTML, format_unix_secs_utc pins epoch / leap-year
  anchors).

- **L2 — transaction view.** Sixth TapMonitor view groups
  events by synthetic `txn` id (fallback `conn` for
  autocommit traffic). New `TxnStats` struct in
  `src/tap.rs` (`txn`, `conn`, `app`, `statement_count`,
  `error_count`, `distinct_fingerprints`,
  `last_fingerprint`, `first_ts_unix_micros`,
  `last_ts_unix_micros`, `span_micros`,
  `total_query_micros`, `outcome: Option<TxnOutcome>`).
  `group_by_txn(events)` walks the ring once, bucketing
  query events by key (prefers `txn`, falls back to
  `conn` for autocommit) and closing each bucket with the
  matching `TxnBoundary` event. Events with neither txn
  nor conn are dropped; orphan boundary events with no
  preceding queries are dropped. Sort: open transactions
  first (span desc — longest-held are most diagnostic),
  then closed (statement_count desc). Pgman side:
  `TapView::Transactions` is the 4th stop in the new
  6-view cycle (List → Hotspots → Callers → Transactions
  → NplusOne → Baseline → List), `current_txns()` on App,
  `tap_txns_cursor`. UI: `draw_tap_monitor_txns` renders
  state / stmts / distinct fingerprints / span / db-time
  / txn-or-conn · last sql. Open in health_yellow,
  rollbacks in red, commits default. 13 new tests
  (12 pure group_by_txn covering per-txn bucketing,
  boundary closes, commit-vs-rollback, open-before-closed
  sort, span-desc, statement_count-desc, autocommit-via-
  conn fallback, drop-ungroupable, drop-orphan-boundary,
  heartbeat-skip, distinct fingerprints, empty input;
  1 view+key integration).

- **L2 — baseline diff view.** Captures the current
  hotspots snapshot on `Shift-B`, then renders the diff
  vs the live ring as a fifth TapMonitor view. New
  `HotspotDiff` + `DiffKind` (New / Regressed /
  Disappeared / Unchanged) in `src/tap.rs`; pure
  `diff_hotspots(baseline, current, include_unchanged)`
  iterates the union of fingerprints, classifies each per
  the regression threshold (`BASELINE_REGRESSION_FACTOR =
  2×` current vs baseline p95), sorts regressed-first then
  new then disappeared, ties broken on fingerprint for
  determinism. Zero-baseline-p95 doesn't false-positive as
  a regression.
  App side: `TapBaseline { captured_at, event_count,
  hotspots }` struct, `tap_baseline: Option<TapBaseline>`
  on App, `tap_baseline_cursor` for navigation,
  `capture_tap_baseline()` (Shift-B handler, universal
  across all five views), `current_baseline_diff()` method.
  `TapView::Baseline` is the fifth stop in the `v` cycle.
  `c` clears the ring but preserves the captured snapshot
  (operator might want to re-fill the ring against the
  same baseline post-deploy); recapture is the second
  `Shift-B`.
  UI: `draw_tap_monitor_baseline` shows a two-line header
  with capture age (`baseline_age_label` formats as
  Xs/Xm/Xh ago) + capture stats + current ring state,
  then a table of changed fingerprints with `change`
  label, `Δcalls` signed delta, `current calls`, `Δp95`
  as a factor (`2.5×`), `current p95`, fingerprint.
  Regressions in `health_red`, new in `health_green`,
  disappeared in `health_yellow`. Empty-baseline state
  prompts "Press Shift-B from any tap view to freeze the
  current hotspots." Empty-diff state ("nothing changed")
  in `health_green` as a positive signal. 14 new tests
  (9 pure `diff_hotspots` covering new / regressed-≥2× /
  small-regression-no-flag / disappeared / sort ordering /
  include-unchanged / empty inputs / fingerprint tiebreak
  / zero-baseline-no-divbyzero, 5 view+key integration
  covering Shift-B capture from any view, diff after
  capture flags new fingerprint, `c` preserves baseline,
  recapture overwrites, 5-view cycle including baseline,
  + 2 render-path tests).

- **Auto-enable `--tap-listen` in Java projects + setup
  hint empty state.** Two small UX wins on the "open
  pgman in a Java project and it just works" path:
  - main.rs threads a `java_project_detected` flag from
    the existing `creds::spring::detect_java_project`
    call; when set + no `--tap-listen` explicit, the
    `--tap-listen` value defaults to `":7432"`. Startup
    log says "Java project detected — auto-enabling
    --tap-listen :7432 (pass --tap-listen explicitly to
    override)" so the auto-bind is never invisible. OTLP
    stays opt-in because its standard port (4318)
    collides with the OTel collector and surprise-binding
    would steal traffic.
  - `tap_setup_hint_lines(theme)` in ui.rs renders the
    no-JAR empty state with two copy-pastable routes:
    Route 1 (OpenTelemetry — flag + env vars; works
    today), Route 2 (pgman-tap — `build.gradle` +
    `application.yml` snippets, honestly flagged "JAR is
    in development — Route 1 works today"). The
    pgman-tap-connected case keeps the original
    one-liner. 2 new tests (pure hint composition + a
    render-path integration check confirming both routes
    appear).

- **OTLP-over-HTTP peer ingest.** Fast path to a populated
  tap panel for any JVM already running the OpenTelemetry
  Java agent — no pgman-tap JAR needed. New listener +
  pure parser in `src/tap.rs`:
  - `parse_otlp_json(body)` walks an
    `ExportTraceServiceRequest`, maps each span whose
    `db.system=postgresql` + `db.statement` set onto a
    `TapEvent` (sql, duration computed from start/end
    UnixNano, status.code=2 → error chain, service.name
    from resource attributes → `app`). Spans without
    `db.statement` (connection open/close) or with a
    different `db.system` are silently skipped; returns
    `(events, skipped_count)` so the listener can log a
    one-line summary. `params_redacted: true` on every
    OTLP-sourced event so the operator knows values were
    stripped by the agent (typical OTel default for PII).
  - `run_otlp_listener(addr, tx)` async task with a
    minimal HTTP/1.1 server: accepts only
    `POST /v1/traces` with `application/json`. Returns
    405 for non-POST, 404 for other paths, 415 with the
    `OTEL_EXPORTER_OTLP_PROTOCOL=http/json` hint when the
    operator picks the wrong protobuf default, 400 with a
    useful message for malformed bodies, 200 + `{}` on
    success (the empty `ExportTraceServiceResponse` that
    OTel collectors expect).
  - Header parser is case-insensitive (RFC), caps the
    header section at 16 KiB, body cap at 16 MiB. Bigger
    bodies get rejected before we allocate. No keep-alive,
    no chunked encoding — OTel exporters always use
    Content-Length, so v1 stays minimal.
  - CLI: new `--tap-otlp [host:port|:port|port]` flag that
    spawns the listener before the TUI. The existing
    `--tap-listen` (TCP for the JAR) and the new
    `--tap-otlp` share one adapter task that translates
    `tap::TapEvent → AppMsg::TapEvent` so the tap module
    stays App-agnostic and the App side doesn't need to
    care which transport produced an event.
  - 19 new tests (12 pure parser covering happy path,
    non-Postgres filter, missing-statement skip, numeric
    UnixNano, error status with + without message, multi-
    span resource, empty/missing top-level, malformed
    body / non-utf8, no service.name; 7 HTTP server
    covering case-insensitive headers, oversize-body
    rejection, truncated-headers handling, end-to-end
    routing, 405/404/415/400 error paths, trailing-slash
    normalization, real-socket round trip).
  - Operator setup: set
    `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=http://localhost:4318`
    + `OTEL_EXPORTER_OTLP_PROTOCOL=http/json` on the JVM,
    start pgman with `--tap-otlp :4318` — live queries in
    the panel without any pgman-tap JAR.

- **L2 — per-caller rollup.** Fourth TapMonitor view
  groups by innermost caller frame (`caller[0]`). New
  `CallerStats` struct in `src/tap.rs`
  (`caller`, `count`, `error_count`, `total/p50/p95/p99
  micros`, `distinct_fingerprints`, `last_fingerprint`,
  `last_app`). `group_by_caller(events, sort)` buckets and
  computes per-bucket nearest-rank percentiles, routing
  events with no caller frame to `UNKNOWN_CALLER` so the
  rollup is total-conserving. `sort_callers` shares
  `HotspotSort` with the Hotspots view (TotalTime /
  CallCount / P95Latency). Pgman side: `TapView::Callers`
  is the third view in the L1/L2 cycle (`v` now rotates
  `List → Hotspots → Callers → NplusOne → List`).
  `current_callers()` on App; `tap_callers_cursor` for
  navigation; `s` cycles the sort with a status flash. UI:
  `draw_tap_monitor_callers` renders calls / err / p50 /
  p95 / distinct-fingerprints / caller · last-fingerprint;
  errored rows in health_red, focused row highlighted.
  Empty-state message references the `<unknown>` bucket so
  operators know events without caller capture still
  appear. 9 new tests (8 pure grouping/percentile/sort
  covering caller bucketing, unknown fallback, distinct
  fingerprints, non-query filtering, error count + p50/p95,
  mean, total-conservation invariant, sort-in-place; 2
  view-cycle + key navigation including sort cycle + clear
  reset).

- **L2 — live N+1 detection.** Bursts of
  `(txn-or-conn, fingerprint)` matching the offline
  classifier's signature (5+ events within 200ms) surface
  in a third TapMonitor view. New `NplusOneFinding` struct
  + `detect_nplus1(events, window_micros, min_repeats)`
  pure function in `src/tap.rs`. Algorithm: bucket events
  by `(group_key, fingerprint)` where `group_key` prefers
  `txn`, falls back to `conn` so autocommit traffic still
  groups, then walks each bucket sorted by `ts_unix_micros`
  with a two-pointer sliding window to find the longest
  run ≥ `min_repeats` inside the time window. Heartbeat /
  TxnBoundary events skipped. Default window 200ms
  (`NPLUS1_WINDOW_MICROS`), default threshold 5
  (`NPLUS1_MIN_REPEATS`) — matches the offline classifier's
  operating point. Pgman side: `TapView::NplusOne` is the
  third view in the L1/L2 cycle (`v` now rotates
  `List → Hotspots → NplusOne → List`). `current_nplus1()`
  on App computes findings on demand from the ring;
  `tap_nplus1_cursor` navigates the rendered list. UI:
  `draw_tap_monitor_nplus1` renders calls / span / group
  (txn or conn) / caller · fingerprint per row, in
  health-yellow so findings stand out from the
  recency/hotspots views. 11 new tests (10 pure
  detect_nplus1 covering threshold edges, window
  boundaries, separate-txn / separate-fingerprint isolation,
  autocommit-via-conn fallback, longest-run preservation,
  non-query filtering, sort ordering, empty input; 1 view-
  cycle integration; 1 cursor + clear integration).

- **L2 — hot-template grouping.** First insight on top of
  the L1 ring. New `Hotspot` struct in `src/tap.rs`
  (`fingerprint`, `example_sql`, `count`, `error_count`,
  `total_micros`, `p50/p95/p99_micros`, `distinct_callers`,
  `last_caller`, `last_app`). `group_hotspots(events, sort)`
  buckets by SQL fingerprint via the existing
  `query::nplus1::fingerprint` (literals collapsed to `?`,
  case-folded, whitespace normalised), then computes
  nearest-rank percentiles per bucket. `HotspotSort`
  cycles `TotalTime → CallCount → P95Latency → TotalTime`;
  `sort_hotspots` resorts in place without re-aggregating.
  Heartbeat / TxnBoundary events skipped (they don't carry
  SQL). Pgman side: `TapView` enum (`List` / `Hotspots`)
  on App, `tap_sort` + `tap_hotspots_cursor`. `v` toggles
  view (mnemonic; vim's g/G stays as top/bottom within a
  view); `s` cycles sort in hotspots view. `c` clears the
  ring from either view and resets both cursors. UI:
  `draw_tap_monitor` dispatches to `draw_tap_monitor_list`
  (existing L1 view) or `draw_tap_monitor_hotspots` (new):
  per-row calls / err / p50 / p95 / p99 / fingerprint +
  last caller. Title bar shows current view + sort label.
  21 new tests (14 pure grouping/percentile/sort, 5
  view-toggle + key bindings, 2 render-path integration).

- **L1 — receive + render.** Pgman-side ingestion of the
  JDBC tap event stream landed end-to-end. New
  `src/tap.rs` module:
  - `TapEvent` schema (v=1) with kind discriminator
    (`query` / `heartbeat` / `txn_boundary`), shared
    context (`app`, `pool`, `conn`, `txn`),
    Query-specific fields (`sql`, `params`,
    `params_redacted`, `duration_micros`, `rows`,
    `error: Vec<String>` cause chain,
    `caller: Vec<String>` short stack), Heartbeat field
    (`dropped_events_total`), and TxnBoundary field
    (`txn_outcome: Commit | Rollback`). `received_at_unix_micros`
    is `#[serde(skip)]` and stamped by the listener so a
    skewed JVM clock is recoverable. Unknown fields
    silently ignored (forward-compat).
  - `parse(bytes)` enforces version + per-kind required
    fields; never panics on malformed input.
  - TCP length-prefixed listener (`run_tcp_listener`,
    `read_frame` helper) accepts the JAR's
    `writeInt(len); write(json)` framing. Per-connection
    parse failures are logged via `tracing::warn!` and
    the connection continues; a clean EOF at a frame
    boundary closes cleanly.
  - App side: `Mode::TapMonitor` + ring buffer
    (`tap_events: VecDeque<TapEvent>`, `TAP_CAP = 2000`,
    cursor-following eviction), `AppMsg::TapEvent`
    (NOT generation-gated — the listener is independent
    of the DB connection so events survive reconnects),
    `TapHealth` for liveness + dropped-events tracking
    (heartbeats update health without polluting the ring).
  - UI: `draw_tap_monitor` panel (time · duration · app ·
    SQL preview), F4 universal keybinding from any mode,
    footer hint, cheatsheet entry, status-line summary
    that distinguishes "JAR connected, no traffic"
    (heartbeats arrived, ring empty) from "no tap yet."
    `TAP` chrome badge lights once any event lands.
    `format_duration(micros)` pure helper renders µs /
    ms / s.
  - CLI: `--tap-listen [host:port|:port|port]`. Listener
    + adapter spawned before the TUI; adapter translates
    `tap::TapEvent` into `AppMsg::TapEvent` so the tap
    module stays App-agnostic. `parse_tap_addr` accepts
    bare port / `:port` for ergonomics and rejects
    garbage with a useful message.
  - Tests: 31 tap-module (schema parsing across kinds,
    forward-compat ignored fields, framing edge cases,
    TCP round-trip end-to-end), 8 app-handler (ring +
    cap + eviction-cursor invariant, kind routing,
    F4 universal, status summary, key navigation +
    clear + close), 5 CLI (`parse_tap_addr` shapes),
    1 ui (`format_duration` units).

### Schema browser

- **Table sizes in the detail pane.** Third-pass fetch
  (alongside the existing `SCHEMA_SQL` + `CONSTRAINTS_SQL`)
  using `pg_relation_size` + `pg_total_relation_size`. New
  `TableSize { table_bytes, total_bytes }` + cache field
  `table_sizes`. Detail pane renders `size: total 4.20 GiB ·
  heap 1.82 GiB` above the columns list. New
  `format_bytes(u64)` pure helper uses IEC units (KiB / MiB /
  GiB / TiB). 2 new tests.
- **Column type + NOT NULL info.** `SCHEMA_SQL` extended to pull
  `format_type(atttypid, atttypmod)` and `attnotnull` alongside
  the column name. New `ColumnMeta { name, type_name, not_null }`
  + `columns_meta_by_table: HashMap<(schema, table),
  Vec<ColumnMeta>>` on `SchemaCache`, populated in the same
  fetch pass. Schema browser Column rows now render `· id :
  integer NOT NULL`; the detail pane shows `type:` + `nullable:`
  lines. Falls back to the bare-name render when the cache lacks
  metadata. The existing `columns_by_table` is kept untouched so
  identifier completion stays on its narrow data path. 2 new
  tests.

### Schema wizard

- **LINT104 + LINT105 — bloat & missing-comment checks.** Two
  more live checks slotted into `fetch_live`:
  - **LINT104** (MED) tables with > 20% dead-tuple ratio (and
    at least 1000 live rows so dev databases don't drown the
    panel in noise). Detail shows the actual ratio so operators
    triage by severity. Suggestion: `VACUUM (VERBOSE, ANALYZE)
    <schema>.<table>;`.
  - **LINT105** (LOW) tables with no `obj_description` —
    operators discovering the schema have no in-band docs.
    Template suggestion: `COMMENT ON TABLE <schema>.<table>
    IS '…';`.
  4 new tests (2 builders + 2 SQL smoke checks).
- **LINT102 / LINT103 / LINT106 — three more live checks.**
  Building on the LINT101 plumbing, the live-query pass now also
  surfaces:
  - **LINT102** (MED) indexes with `idx_scan = 0` in
    `pg_stat_user_indexes`, excluding indexes backing UNIQUE / PK
    constraints. Detail carries a "confirm stats are warm before
    dropping" caveat; SQL suggestion is `DROP INDEX …;`.
  - **LINT103** (MED) tables with two or more indexes sharing
    the exact same `indkey` tuple. Strict equality (an index on
    `(a)` and one on `(a, b)` are NOT flagged — one might be a
    legitimate smaller lookup). No SQL suggestion: picking which
    of the duplicates to drop is judgment, not mechanical.
  - **LINT106** (HIGH) schemas mixing `timestamp` (no tz) and
    `timestamptz` columns. Almost always a forgotten `WITH TIME
    ZONE` in a migration that silently corrupts stored values
    across sessions in different timezones.
  `fetch_live` was restructured to run each check
  *independently* — one permission-denied (e.g. read on
  `pg_stat_user_indexes`) no longer kills the others. Partial
  failures log via `tracing::warn` and drop from the return; only
  total failure (every check errored) surfaces as Err. 4 new
  builder tests + 1 SQL-constants smoke check.
- **LINT101 — FK without leading-column index.** First live-
  query check on top of the wizard's pure-cache pass. New
  `query::lint::FK_WITHOUT_INDEX_SQL` joins `pg_constraint` /
  `pg_class` / `pg_namespace` and filters by `NOT EXISTS`-ing a
  `pg_index` row whose leading column matches `conkey[1]`. Async
  fetcher `lint::fetch_live(client)` is wired through a new
  `AppMsg::LiveLintLoaded` variant; `start_schema_lint` spawns
  it alongside setting the pure findings, and the handler merges
  the result into `schema_lint_findings`, re-sorts by severity,
  and clamps the cursor. Drop-silently if the operator already
  left the panel; surface a status hint (not an error) if the
  catalog query failed (e.g. permission denied). Each finding
  carries a ready-to-yank `CREATE INDEX ON <schema>.<table>
  (col_list);` suggestion. 5 new tests (pure builder ×2,
  handler merge / late-arrival / failure).
- **`W` opens a schema-lint panel.** New `query::lint` pure
  module + `Mode::SchemaLint`. Runs four checks against the
  cached catalog (sub-millisecond, no live queries) and lists
  findings sorted high → low severity:
  - **LINT001** (HIGH) tables with no PRIMARY KEY / UNIQUE
    constraint (carries a ready-to-yank `ALTER TABLE … ADD
    PRIMARY KEY (…);` suggestion).
  - **LINT002** (MED) mixed-case identifiers — schema, table,
    or column names with any uppercase letter, which Postgres
    will then require everyone to `"…"`-quote forever.
  - **LINT003** (MED) tables or columns named after a SQL
    reserved keyword (`user`, `order`, `select`, …).
  - **LINT004** (LOW) a single schema mixes snake_case and
    mixed-case naming conventions.
  Findings carry `severity`, stable code, fully-qualified
  `object`, free-text `detail`, and an optional SQL
  `suggestion` (yankable via `y`). Split panel: top half lists
  findings (severity-coloured pills); bottom half shows the
  focused finding's detail + suggestion. Keys: j/k navigate,
  g/G top/bottom, PageUp/Down by 10, `y` yank suggestion, `r`
  re-run, q/esc close. Footer + cheatsheet + first-entry tip
  cover it. 10 new tests (7 pure-logic, 3 handler) + 1 insta
  snapshot. Live-query checks (FK without index, unused
  indexes, bloated tables, missing comments) deferred as
  follow-ups — they need `pg_index` / `pg_stat_user_indexes` /
  `pg_stat_user_tables` fetches the cache doesn't carry yet.

### Schema browser navigation

- **`[` / `]` jump by schema, `+` / `−` expand-all / collapse-
  all, PageUp / PageDown.** A fully-expanded tree was a j/k slog
  past every column; `]` now jumps to the next Schema row (and `[`
  to the previous), skipping over table internals in one stroke.
  `+` expands every schema + table in the cache; `−` collapses
  everything and re-clamps the cursor to the new tail. PageUp /
  PageDown move 10 rows at a time. New pure `Direction` enum and
  `next_schema_row_idx(rows, from, dir)` helper for the jump,
  6 new tests, footer hint + first-entry tip + cheat-sheet
  refreshed.

### Performance / DBA

- **Streaming results — v1.** Both `conn::run_statement` and
  `conn::run_query` now drive their fetches through a shared
  `stream_rows` helper that pulls from a `query_raw` `RowStream`
  and stops at `grid::MAX_ROWS` instead of materializing the full
  result. The helper peeks one extra row to detect overflow and
  sets `Grid.truncated`. UI surfaces this in two places: the
  result-table title gets a `· capped at 1000` suffix, and the
  post-query status line carries the same hint so the operator
  sees it without needing the grid focused. 3 new tests (status
  flagged when truncated, status unchanged when not, render shows
  the cap in the title). v2 (page-beyond-cap) is now in the open
  backlog under Performance.
- **LISTEN / NOTIFY arrivals panel (F3).** Capture
  `tokio_postgres::AsyncMessage::Notification` in the existing
  connection-poll loop (previously discarded) and forward it
  through a new `notification_tx` channel parallel to the
  notices channel. New `NotificationMsg { channel, pid,
  payload }`, `AppMsg::Notification`, App ring buffer capped at
  `NOTIFICATION_CAP = 200`, `Mode::Notifications` panel
  rendering channel/pid/payload columns. `c` clears, `y` yanks
  the focused payload, `F3` opens from anywhere (same universal
  pattern as F1/F2). Operator subscribes via `LISTEN <chan>` in
  the editor; the server-side subscribe goes through unchanged
  — we only added the surface for the arrivals. Each connect
  gets its own notification_rx so stale events from a prior
  session can't leak. 3 new tests (ring cap, F3-from-any-mode,
  clear).
- **Auto-refresh ticker (`R`) for SlowQueries / Sessions panels.**
  Toggles a `5 s` polling cycle that re-loads `pg_stat_statements`
  / `pg_stat_activity` without keypresses. Hot path: extends
  `wants_animation` (so the frame clock keeps ticking) and the
  main loop's tick fires `tick_auto_refresh` alongside
  `tick_watch`. Gated on `!query_running` so the refresh never
  stacks on top of an in-flight query. Status flashes
  `auto-refresh on (5s)` / `off`. 3 new tests (toggle, gated-by-
  disabled, gated-by-query-running).
- **`K` terminate session in the active-sessions panel.** New
  `Mode::ConfirmTerminate` + `App::pending_terminate: Option<i32>`
  carry the target pid through a y/n confirmation modal. On
  confirm, `SELECT pg_terminate_backend($1)` fires async; on
  success, the panel auto-refreshes via the existing
  `AppMsg::SessionsLoaded` round-trip; on failure the standard
  error pipeline surfaces it. Cancel (n/esc) returns to the
  sessions list with a "terminate cancelled" status. Footer
  hint + first-entry tip + cheatsheet refreshed. 4 new tests
  (open + cancel paths, empty-list guard, pid carried through).

### Result grid

- **Result diff (`Mode::ResultDiff`).** `D` in Normal pins the
  current grid as baseline A; the next `D` diffs the current
  grid (B) against it and opens the diff view. New pure
  `query::row_diff` module: `diff_rows(rows_a, rows_b, key)` →
  `RowDiff { added, removed, changed, unchanged }` keyed by
  either `RowKey::Columns` (strong mode — reports per-cell
  old→new deltas on matched keys) or `RowKey::FullRow` (a
  mutation reads as remove+add). `infer_key_column` picks the
  leftmost column unique across *both* result sets without
  touching the catalog — a PK / id column satisfies this by
  definition, so the common "re-ran the same query" case gets
  change-detection for free; the App falls back to full-row
  keying when column layouts differ or no column is unique.
  Diff state snapshots both sides (`ResultDiffState`) so the
  view is stable; baseline persists across diffs for iterative
  work. In the view: j/k navigate (removed → changed → added,
  unchanged summarised), `r` re-pins B as the new A, `c`
  clears the pin, q/esc close. Renderer colour-codes
  red/yellow/green and shows the inferred key in the title.
  22 new tests (15 pure `row_diff`: identical / add+remove /
  changed-with-cell-deltas / only-differing-cells / full-row
  mutation / full-row match / duplicate-key pairing / empty A
  / empty B / both-empty / key inference: leftmost-unique /
  id-preference / none-when-not-unique / empty-side /
  zero-cols; 6 App: empty-grid error, pin baseline, diff with
  inferred key, full-row fallback on column mismatch, `r`
  re-pin, `c` clear; 1 render-path). Follow-up: key on the
  real catalog PK once the schema cache carries PK columns.

- **Vim-style bookmarks (`m<a-z>` / `'<a-z>`).** Two pending-key
  flags on App (`pending_mark_set`, `pending_mark_jump`) consume
  the next keystroke in Normal as the bookmark letter. Set
  captures the current `(visible row idx, col idx)` into a
  `HashMap<char, GridBookmark>`. Jump moves both cursors back,
  clamping to the current column count and reporting "row not
  visible in current filter" when the bookmark's row has been
  filtered out. Session-local (not persisted). Cheatsheet
  refreshed. 4 new tests (set, jump, jump-to-unset, m-followed-
  by-non-letter cancels silently).

- **Find within grid (`f`).** New `Mode::GridFind`, distinct
  from `/` filter — find HIGHLIGHTS / jumps to matching cells
  instead of hiding non-matching rows. Pure helper
  `compute_grid_find_matches(grid, visible_rows, needle)`
  returns row-major `(visible_row_idx, col_idx)` pairs;
  case-insensitive substring; honours the current filter
  (matches drawn from the visible-rows subset). `n` / `N` cycle
  through matches with wraparound; Enter accepts, Esc clears.
  Footer hint + terminal cursor positioning added for the new
  typing mode. 5 new tests (3 pure helper + 2 handler flows).

### Errors & diagnostics

- **Rich error overlay (F2).** `conn::QueryErr` extended with a
  new `detail: Option<QueryErrDetail>` carrying severity / code
  / detail / hint / where / schema / table / column / data_type
  / constraint extracted from `tokio_postgres::DbError`. The
  `AppMsg::QueryFailed` variant carries the detail through; the
  handler stashes it on `App::last_error_detail`. F2 from any
  non-detail mode opens `Mode::ErrorDetail` — a labelled overlay
  rendering each field as a `label: value` line (with the message
  / detail / hint wrapped to the popup width). Severity pill at
  the top of the overlay is red. Cleared on the next successful
  query (`AppMsg::QueryOk` zeros it). The footer's `⚠`-prefixed
  error line gets a `· F2 detail` suffix when detail is
  available so the affordance is discoverable. 3 tests (open
  on F2, no-op when no error, OK clears detail).

### Result grid

- **FK navigation (`F`).** With a single-table SELECT result
  focused on a column that's an FK, `F` opens a new tab with
  `SELECT * FROM <parent>.<table> WHERE <parent_col> = <value>
  LIMIT 100;` pre-loaded in the editor (F5 to run). New
  `cache.fk_edges: Vec<FkEdge>` populated by a new fetch pass
  (`FK_EDGES_SQL`) — uses `WITH ORDINALITY` to zip `conkey`
  with `confkey` so multi-column FKs map column-pair-by-pair.
  New helper `cache.fk_edge_for_child(schema, table, col)`
  does the case-insensitive lookup. Multi-tab makes "go back"
  trivial: close the new tab → originating result is right
  there. 5 new tests (2 cache-level + 3 handler).

### Tabs

- **Multi-tab v1 (shared connection).** New `TabSnapshot`
  carries per-tab editor + result-grid state; App grows
  `tabs: Vec<TabSnapshot>` + `active_tab: usize`. The active
  tab's state lives in App's existing fields — switch
  snapshots out / loads in. **Existing code is untouched** —
  multi-tab is invisible to every read site. Shared across
  tabs: connection, schema cache, history, saved queries,
  notifications, error state, theme, safety profile.
  Universal keys (work in every non-typing mode):
  - `Ctrl-T` new tab (cap `TAB_CAP = 9`)
  - `Ctrl-W` close active (no-op on last; blocked during a
    running query, like switch)
  - `Ctrl-Tab` next · `Ctrl-Shift-Tab` previous
  - `Alt-1`..`Alt-9` jump directly to tab N
  Tab bar renders one line under the header — and only when
  tabs.len() > 1, so the single-tab default UX is byte-
  identical. Tab labels auto-derive from each buffer's first
  non-blank line (truncated to 20 chars). Cheatsheet gets a
  dedicated "tabs" section. 7 new tests (open / cycle / close
  with neighbour-load / close-only-tab guard / cap / alt-jump
  / query-running guard).

### Editor

- **Per-database DBUnit `clean_mode`.** The apply script
  (`Ctrl-D`) now picks its table-clean strategy from the
  per-database safety profile instead of hardcoding `TRUNCATE`.
  `CleanMode` gains `Serialize`/`Deserialize` (+ `Default` =
  `Truncate`) and serialises as `clean_mode = "truncate"` /
  `"delete_from"`; `SafetyProfile` gains a `clean_mode` field
  (default `Truncate`, so existing setups are unchanged).
  `load_dbunit_fixture` looks it up via
  `safety_config.profile_for(dbname)`. Lets a database without
  TRUNCATE privilege opt into `DELETE FROM` per-db. 4 new tests
  (default is truncate, absent-in-TOML defaults, per-db
  `delete_from` override + unlisted-db fallback, plus two app
  tests: apply uses the configured mode / defaults to truncate).

- **`\fixture` — capture current result as a DBUnit fixture.**
  The reverse of the existing apply script: `\fixture` (or
  `\fixture <path>`) snapshots the current result grid into a
  FlatXmlDataSet (`<dataset><table col="val".../></dataset>`).
  New pure `dbunit::generate_flat_xml` (inverse of
  `parse_flat_xml`, with attribute escaping — `&<>"` plus
  newline/tab/CR as numeric entities — so a round-trip is
  exact) + `dbunit::fixture_from_rows(table, columns, rows)`
  (position-aligned, short rows padded). Backslash command
  `BackslashCmd::Fixture(Option<String>)`; `dispatch_fixture`
  requires a non-empty single-table result (uses `grid_source`
  for the element name), writes atomically, default path
  `<cache>/<table>-fixture-<stamp>.xml` with the table name
  sanitised so it can't escape the cache dir. Help cheatsheet +
  snapshot updated. NULL caveat documented: a captured grid
  can't tell SQL NULL from empty string, so every column is
  emitted (empty → `col=""`). 11 new tests (5 pure dbunit:
  round-trip, escaping round-trip, column alignment + short-row
  pad, from-rows→generate→parse, empty fixture; 1 backslash
  parse; 3 app dispatch: writes parseable dataset to an
  explicit path, errors without a source table, errors on an
  empty grid).

- **Saved queries v2 — in-panel rename + search.** Two
  additions to the saved-queries panel. **Rename** (`r`):
  opens `Mode::RenameQueryPrompt` pre-filled with the focused
  entry's name; Enter commits via a new position-preserving
  `SavedQueries::rename(from, to)` (`Ok(true)` renamed /
  `Ok(false)` source gone / `Err(RenameError::Exists)` refuses
  to clobber another entry), persists, and returns to the
  list; empty names and collisions keep the prompt open with a
  status hint; Esc cancels. **Search** (`/`): opens
  `Mode::SavedQueriesFilter`, a live substring filter
  (case-insensitive, matches name OR body) backed by the pure
  `app::filter_saved_indices`; the panel renders only matches
  with a `/<term> (N/M shown)` title, and a new
  `visible_saved_indices` / `focused_saved_index` pair maps the
  cursor through the filter so load / delete / rename act on
  the right entry. Filter clears on close / accept-then-reopen.
  15 new tests (4 `SavedQueries::rename`: position-preserving /
  missing-source / collision-refused / same-name-noop; 4
  `filter_saved_indices`: blank-all / name-ci / body / no-match;
  5 app-flow: filter narrows + focus mapping, esc clears,
  backspace widens, rename prefill, rename empty-rejected,
  rename collision-refused, rename esc; 2 render: live-filtered
  panel with count, rename prompt prefilled). Persistence
  paths (rename/delete `save_to`) stay covered at the `saved`
  module level with explicit temp paths, not through the
  handlers — consistent with the existing delete/save tests.

- **Saved queries v2 — `:param` load-time prompts.** Loading a
  saved query whose body contains `:name` placeholders now opens
  `Mode::ParamPrompt` and collects one value per distinct
  placeholder before substituting and loading into the editor.
  New pure `query::params` module: a single SQL-aware scanner
  backs both `extract_params` (distinct names, first-appearance
  order) and `substitute_params` (verbatim replacement). The
  scanner skips `::` casts, `:=`, single-quoted strings (with
  `''` escapes), double-quoted identifiers, and line / block
  comments, and requires an identifier-start after the colon so
  `:1` isn't a placeholder. App side: `ParamPrompt` state +
  `load_saved_query` (branches on whether params exist) +
  `load_sql_into_editor` (shared load path) +
  `on_param_prompt_key` (take/put-back to avoid borrow conflict
  on completion); empty values are rejected, Esc cancels back to
  the list. `draw_param_prompt` shows progress (`2/3`), the
  values already entered, and the live input with a placed
  cursor. 26 new tests (18 pure params: ordering / dedup / cast
  skip / cast-then-param / string / quoted-ident / line+block
  comment / `:=` / digit-after-colon / escaped-quote / empty,
  plus substitute: verbatim / repeats / unmapped-intact /
  no-touch-casts-strings / no-params / unicode-span; 7 App:
  no-param direct load, enters prompt, sequential collect +
  substitute, repeated-param fills both, empty rejected, esc
  cancels, backspace edits; 1 render-path). Substitution is
  verbatim (operator owns quoting; still routes through
  `safety.rs` on run).

- **Saved queries v1.** New `saved.rs` pure module
  (`SavedQuery { name, body }`, `SavedQueries::{ upsert, remove,
  get }`, atomic TOML round-trip via `save_to` / `load_from`).
  Stored at `util::data_dir()/saved.toml`. Loaded on startup,
  persisted on quit AND after every save / delete (the on-quit
  write is the safety net, not the primary). New
  `Mode::SavedQueries` panel + `Mode::SaveQueryPrompt` modal:
  - `Ctrl-S` from Editor → name prompt (pre-filled with a
    sanitised default derived from the buffer's first 40 chars
    via `default_query_name`).
  - Enter persists; Esc cancels.
  - `Q` from Normal (or `Ctrl-O` from Editor) opens the list.
  - `Enter` loads the focused entry into the editor; `d` deletes.
  Split-panel render: list of `name · body-preview` on top, full
  body of the focused entry below (wrapped). Footer + cheatsheet
  + Normal-mode hint advertise `Q` / `Ctrl-S` / `Ctrl-O`. 11
  new tests (5 pure-module + 6 handler flows).
- **History entry deletion (`Ctrl-D` in reverse-i-search).**
  When a match is shown, Ctrl-D removes that entry from the
  in-memory `history` ring (the persistence side picks up the
  shorter ring on the next quit, so disk catches up). Re-steps
  the search from the end so the next match (or "no match")
  surfaces. Useful after pasting a query with inline secrets.
  Cheatsheet + footer hint refreshed. 1 new test.
- **Bracket autoclose + line-comment toggle.** Three new pure
  helpers in app.rs:
  - `editor_insert_pair(buffer, cursor, c)` — typing `(` /
    `[` / `{` inserts the matching close and positions the
    cursor between the pair.
  - `editor_maybe_skip_close(buffer, cursor, c)` — typing
    `)` / `]` / `}` over a matching close-char already at the
    cursor just advances past it (so `(` `)` produces `()` with
    the cursor outside).
  - `editor_toggle_line_comment(buffer, cursor)` — `Ctrl-/`
    toggles a `-- ` line comment at the start of the focused
    line. Removes the marker if already present, inserts it
    otherwise. Cursor preserved relative to the line's content.
  Crossterm reports Ctrl-/ as either `Char('/')` or `Char('_')`
  depending on terminal — both accepted. 8 new tests on the pure
  helpers. Cheatsheet section refreshed.
- **Quote autoclose (`'` / `"`).** Two new pure helpers:
  - `editor_maybe_pair_quote(buffer, cursor, c)` — pairs a
    quote and seats the cursor between, gated by a conservative
    neighbour-check (`prev` and `next` must each be EOB,
    whitespace, or punctuation that isn't `_`/alnum/the same
    quote). The gate keeps the feature out of SQL `''` escaping
    inside string literals and out of contractions like `it's`
    in comments — typing a quote there falls through to a
    literal insert.
  - `editor_maybe_skip_quote(buffer, cursor, c)` — same skip-
    over idea as the close-bracket helper but with the same
    prev-char gate as `pair_quote`. Inside a SQL string literal
    (`'don|'`, prev is `n`) skip refuses so the operator can
    build `'don''t'` via a normal `''` escape; at a quote-
    boundary (`''` with cursor between, prev is `'`) skip fires
    and the cursor exits the pair.
  Editor's `KeyCode::Char(c)` branch tries skip-quote first,
  then pair-quote, then literal insert — so typing `'` at EOF
  produces `''` with the cursor between, a second `'` exits
  the pair, typing `'` inside `it` produces `it'` (literal),
  and typing `'` inside `'don|'` produces `'don''` (the SQL
  escape). 12 new tests (6 pair-quote + 3 skip-quote + 3
  end-to-end via `on_key`).
- **psql backslash command routing.** Editor buffers starting
  with `\` are intercepted by `request_run` before the
  safety/spawn path and dispatched as meta-commands:
  - `\d` → open schema browser. `\d <name>` → opens it with the
    schema-browser filter pre-populated to `<name>`, so the
    operator sees the matching schema/table/column with its
    ancestors immediately (existing filter UX surfaces the path).
  - `\dt` / `\dn` → schema browser (default view).
  - `\?` / `\h` → open the help cheatsheet (Editor anchor).
  - `\q` / `\quit` → quit.
  - `\timing [on|off]` → toggle elapsed-ms in the post-run
    status footer. New `query_started: Option<Instant>` field
    captured at `spawn_run` and read in QueryOk; cleared on
    QueryFailed.
  - `\xyz` (unknown) → actionable error in `last_error`, buffer
    not sent to the server.
  Pure parser in new `query::backslash` module (`BackslashCmd`
  enum + `parse_backslash_command`). 7 parser tests + 6 dispatch
  tests + cheatsheet section refreshed.

### Discoverability

- **F1 opens help from any mode.** Previously only `?` from
  Normal worked, so an operator stuck in the editor couldn't
  reach the cheatsheet without esc-ing first. `F1` is now a
  universal handler at the top of `on_key`; closes on F1 / esc
  / `?` / `q` and **restores the mode you came from** (not Normal)
  via a new `help_origin` field. Brand-new `help_anchor_for(Mode)`
  picks the section heading that matches your origin, and
  `draw_help` pre-scrolls the cheatsheet there — open help from
  the schema browser and you land on its keys directly.
- **Cheatsheet brought current.** New `help_body()` builder
  emits sections + an `anchor → line index` map. Covers
  everything shipped this batch and the last several: undo/redo,
  schema-browser `/` filter and `s` / `i` yanks, LogPick cluster
  toggle, slow queries / sessions panels, JSON cell-detail tree,
  persistent history, EXPLAIN tree, the lot.
- **Footer always advertises `F1 help`.** Mode hints get a
  global ` · F1 help` suffix unless the mode already mentions
  help (Help, Confirm, TxDecision, the typing-input modes).
  Operators see the affordance everywhere they look without
  having to know to look.
- **First-entry mode tip.** Each non-trivial mode flashes a
  one-line tip into the status footer on its first open in the
  session (`tip · / filter · enter expand · s yank SELECT · i
  yank INSERT · F1 full keys` for Schema Browser, similar for
  ExplainTree / SlowQueries / Sessions / LogPick / RowDetail /
  CellDetail). Subsequent visits stay quiet via a per-mode
  `mode_seen: HashSet<Mode>` flag. 4 new tests + 7 snapshots
  re-accepted for the new footer / cheatsheet layout.

### Editor

- **Undo / redo.** New `editor_undo` / `editor_redo` rings on App
  (`Vec<UndoEntry>`, capped at `UNDO_CAP = 100`). `on_editor_key`
  now wraps the original handler: snapshots `(buffer, cursor)`
  pre-mutation, calls the inner, pushes the snapshot to the undo
  ring iff the buffer changed. Coalescing: consecutive char-
  inserts within `UNDO_COALESCE_WINDOW = 500ms` merge into one
  undo step (so `qwerty` is one undo, not six). Backspace / Enter
  / paste / paste / Ctrl-U are non-coalescing — each is its own
  step. New mutation invalidates redo (divergent edit = new
  history branch). Pure `should_coalesce_undo(last_kind,
  last_end, new_kind, now, window)` helper for testability. 10
  new tests.

### Connection & chrome

- **Kitty-protocol keyboard disambiguation.** Tui::enter pushes
  `KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES` so
  terminals supporting the protocol (kitty, alacritty, wezterm,
  foot, ghostty, recent xterm) reliably deliver `Ctrl-Enter` as
  `KeyCode::Enter + CONTROL` instead of folding it into plain
  Enter. Best-effort: terminals without the protocol silently
  ignore the enable sequence and F5 remains the universal run
  shortcut. Flags popped on `suspend()` (`\e` external editor)
  and re-pushed on `resume()`.

### Shared crate adoption

- **Migrated to `tb-tui-common` 0.1.0.** New crates.io dep
  consumed under the name `tui_common`. Three duplicated modules
  retired from pgman's local source:
  - `src/font_probe.rs` — deleted; `pgman::font_probe` is now a
    re-export of `tui_common::font_probe` so call sites
    (`font_probe::resolve_icons_setting`, `AutoResolved`, the
    detectors) stay untouched.
  - `theme::IconStyle` — re-exports `tui_common::theme::IconStyle`
    instead of defining it locally. The pgman-specific `Theme`
    struct stays (it carries the colour palette).
  - `util::parse_bool` — dropped (no callers in pgman; ebman has
    its own copy via the same crate).
  - `util::write_atomic` — initially kept local with the pid +
    nanos temp-suffix fix from the code-review pass; **upstreamed
    in `tb-tui-common` 0.1.1** and the local copy retired. pgman
    callers go directly through `tui_common::util::write_atomic`.

### Persistence & safety

- **Persistent query history.** Bash-style line-oriented file at
  `util::data_dir()/history.log`. Multi-line SQL escaped to one
  line via `\\` / `\\n` (round-trip tested). Loaded on startup
  via `app::load_history` and persisted on graceful quit
  alongside the editor draft. Cap matches the in-memory ring
  (`HISTORY_CAP = 50`). 5 new tests.
- **Pre-flight cost preview.** New `SafetyProfile::
  cost_preview_threshold_rows` (default 0 = disabled, opt-in
  via safety.toml). When a plain `RunKind::Run` SELECT / WITH /
  TABLE / VALUES query without a `LIMIT` lands, the run path
  first sends `EXPLAIN (FORMAT JSON)`. If the top node's
  `Plan Rows` exceeds the threshold, the existing
  `pending_run` / `Mode::Confirm` machinery opens a prompt
  ("cost preview: estimated 4,200,000 rows (threshold N) —
  proceed?"). Under threshold, the run proceeds with a status
  hint. EXPLAIN failures fall through (the real query will fail
  with the same error). New `AppMsg::CostPreviewLoaded`; pure
  `is_cost_checkable` + `format_row_estimate`; 4 unit tests on
  the pure parts.

### Reconstruction

- **LogPick cluster view (`c` toggle).** New `LogPickView` enum +
  `log_pick_clusters` cache let the picker flip between "all
  queries" (one row per reconstructed query) and "N+1 clusters"
  (one row per fingerprint with its repeat count). `c` toggles
  the view, resets the cursor, and updates the status line. Enter
  in the cluster view loads the cluster's example SQL into the
  editor. Footer hint advertises the new key. 3 new tests cover
  the visible-len, the cursor reset on toggle, and the Enter →
  editor flow in the cluster view.
- **LogPick session summary header.** New pure
  `nplus1::summarize(queries)` + `SessionSummary::one_line()`
  surface a one-line triage view above the picker rows: `N queries
  · M N+1 cluster(s) (K of N repeated)`, plus a second line
  showing the top cluster's leader SQL with `(×count)`. Timing-
  independent (per-query durations are a separate backlog item).
  3 new tests covering empty input, multi-cluster aggregation, and
  singular/plural wording.
- **Hibernate `format_sql=true` multi-line reassembly.** Continuation
  lines (`looks_like_continuation`: leading whitespace + no `[…]`
  bracket, non-empty) are appended to the most-recently-opened
  thread's open SQL. `finalize` trims trailing whitespace and skips
  records that ended up empty. Works under multi-thread interleaving
  because Hibernate prints the formatted output atomically per log
  call — the chunk for one thread is contiguous. 5 new tests (the
  multi-line reassembly, the multi-thread non-interference case, the
  empty-with-no-continuations drop, plus `looks_like_continuation`
  acceptance and rejection coverage).
- **pglog header detection is now string-literal-safe.**
  `split_record` no longer treats a level-shaped token anywhere in
  the line as a record header. A header must follow a `[<digits>] `
  pid bracket that appears near the start of the line (cap 80
  chars) with no preceding `'` (heuristic for "we're inside a SQL
  string literal continuation"). Anchored `LEVEL:` at the very
  start of a line still works (pid-less logs). Reproducer + 4 new
  edge-case tests pin the fix.

### Completion

- **`nextval('|')` literal-context completion.** New pure helper
  `detect_nextval_literal(buf, cursor)` walks `'` toggles to find
  the open string under the cursor, then checks the head for
  `<word-boundary>nextval(<ws>` (case-insensitive). When detected,
  `extract_identifier` synthesizes an `Identifier` so the editor's
  replace range tracks the in-string partial, and `candidates_for`
  short-circuits to `cache.sequences` (filtered by prefix; public
  sequences bare, others schema-qualified). 8 unit tests cover the
  detector edge cases (case-insensitive, word-boundary,
  closed-string, comment-cases, not-nextval-context) plus the
  end-to-end candidate emission.
- **CREATE TABLE column-type completion.** Inside the column-
  definition list, the classifier now alternates between two new
  `ClauseContext` variants: `CreateTableColumns` (column-name
  position — empty candidate list so we don't mis-suggest existing
  column names for fresh ones) and `CreateTableColumnType` (TYPE_NAMES
  filtered by prefix). The flip happens on the first identifier in
  a column-name slot; `,` returns to the column-name slot. Supports
  `CREATE TEMP TABLE` / `CREATE UNLOGGED TABLE` / `CREATE TABLE IF
  NOT EXISTS` via a `pending_create_kind` flag that survives the
  intermediate keywords. 5 unit tests.
- **Unicode-aware identifier walker.** `extract_identifier` now
  walks `char_indices()` (forward + backward) and accepts any
  Unicode alphabetic codepoint plus `_` as an identifier-
  continuation character. `café`, `naïve`, `пользователь` and CJK
  identifiers complete end-to-end. Backward walk crosses `.` to
  resolve `schema.table.col`. Numeric-literal rejection still keys
  off ASCII digits so `1.5` doesn't get mis-parsed.

### Schema browser

- **In-tree filter (`/`).** New `Mode::SchemaBrowserFilter` +
  `schema_browser_filter: Option<String>` on App. `/` opens a
  live incremental filter; typing narrows the tree in place,
  Enter accepts, Esc clears. Pure `filter_schema_browser_rows`
  keeps ancestor rows visible when a deeper descendant matches
  (so a matching column still shows its parent table + schema)
  and forces all schemas/tables open while filtering. 8 new
  tests covering the pure filter and the key flow.
- **One-key SELECT / INSERT template yanks.** With a Table /
  Column / Constraint row focused, `s` copies a
  `SELECT * FROM <schema>.<table> LIMIT 100;` template to the
  clipboard; `i` copies a column-aware `INSERT INTO … (cols…)
  VALUES (NULL, …);` template. Identifiers needing it get
  Postgres-style `"…"` quoting via a new `quote_ident` pure
  helper. Footer hint advertises the new keys. 6 unit tests
  (builders + negative-path handler tests).
- **Table drill-down (columns + constraints).** Enter on a Table
  row in the schema browser toggles a third tree level showing the
  table's columns (catalog order) followed by its unique / primary-
  key constraints (alphabetical). The `expanded` set keys schemas
  by name and tables by `"schema.table"` (helper:
  `schema_browser_table_key`). Table rows now carry `expanded`,
  `column_count`, `constraint_count`; the renderer shows a ▶/▼
  marker on each Table row and the counts in the summary line.
  Indexes are deferred — the cache lacks the table-of-owner
  linkage. Collapsing a schema clamps the cursor so it can't drift
  past the new last row. 4 unit tests + the existing schema-browser
  snapshot re-accepted.

### UX

- **`[RO]` / `[TX]` status badges.** Persistent pills in the
  footer when the connection is read-only (per safety profile)
  or an auto-tx is open. Stable order, both can stack. New
  `footer_badges` pure helper; 3 unit tests; existing render
  snapshots re-accepted with the badge prepended.
- **Editor cursor + footer-input cursor.** `Mode::Editor` and the
  two footer-typing modes (`GridFilter`, `HistorySearch`) now place
  the real terminal cursor at the typed position via
  `Frame::set_cursor_position`. The existing reversed-block in the
  editor stays as a fallback for terminals that blink the OS cursor
  off during long pauses.
- **Esc-as-no-op in Normal and ConnPick** (already implemented; now
  pinned by tests so the behaviour can't drift). Only `q` /
  `Ctrl-C` quit; reflex Esc from inside an overlay can no longer
  abandon the session.

### Result grid

- **Cell-truncation marker.** New `grid::truncate_cell_parts`
  returns the kept text + the `…` suffix separately. The grid
  renderer styles the suffix with `theme.accent` + bold so
  truncated cells visibly signal that RowDetail / CellDetail
  will reveal the rest. Existing `truncate_cell` kept as a
  round-trip-equivalent thin wrapper; 4 new tests pin the
  parts logic.
- **JSON path navigator in CellDetail.** When a cell parses as a
  JSON object or array, CellDetail flips from wrapped-text into a
  collapsible tree: j/k navigate, Enter / Space / h / l
  expand/collapse the focused container, `y` yanks the jq-style
  path (`.foo[0].bar`, `.` for root). Scalars and non-JSON cells
  fall back to the existing renderer. Pure logic in
  `query::json_cell` (parse + flatten with a `collapsed: HashSet`),
  rendered by `ui::render_json_tree`; auto-scrolls the popup to
  keep the cursor row visible. 10 unit tests (parser + flatten +
  open/close + navigation + collapse) and one insta snapshot.
- **Yank focused row as INSERT** (`I`). Builds `INSERT INTO <s>.<t>
  (col, …) VALUES (…)` for the focused row when the source query
  is a single-table SELECT (joins / no-FROM / aggregates surface an
  actionable error). Pure helpers `infer_single_source_table` and
  `format_sql_literal` (NULL for empty, unquoted for
  numerics/booleans, single-quote escape via `''` doubling).
  `last_run_sql` + `grid_source` captured at query dispatch so the
  inference runs at yank time.

### Foundations (M0)

- **Scaffold.** Repo, `Cargo.toml`, lib+bin split, `CLAUDE.md`. Lifted
  `theme.rs` + `util.rs` from ebman. Pure modules implemented with
  tests: `safety` (statement classification + per-DB guards),
  `query::subst` (placeholder substitution), `query::nplus1`
  (fingerprint + clustering), `query::reconstruct` (shared types),
  `conn` (DSN parsing), `creds::spring` (`.properties` parsing +
  Java-project detection), `splash`.
- **TUI event loop** (`app.rs`, `app/msg.rs`, `ui.rs`, `tui.rs`). One
  frame clock, gated on splash / loading.
- **`splash.rs`** — animated elephant, dismissed on keypress or
  connect. 3-second minimum kept across the ConnPick path.
  Trunk-tip animation + occasional blink.
- **`font_probe.rs`** — lifted from ebman; resolves `auto` → IconStyle.
- **`conn.rs`** — real connection via `tokio-postgres`; applies safety
  session settings (`default_transaction_read_only`,
  `statement_timeout`).
- **`grid.rs`** — results grid type + column-width / truncation
  helpers.
- **TLS via `tokio-postgres-rustls`** — connector tries native trust
  roots (`rustls-native-certs`) then falls back to Mozilla's
  `webpki-roots` so RDS / managed Postgres "just works". `sslmode=`
  URL param honoured (`disable` / `prefer` (default) / `require` /
  `verify-*`).
- **Panic hook** restores the terminal (alt-screen + raw-mode off)
  before the default hook prints the backtrace.
- **Scrollable help overlay** (j/k/g/G + PageUp/PageDown,
  "↑/↓ N more" hints).
- **Diagnostic connection-failure view** — target DSN, source /
  origin (`--dsn flag` / `auto-picked IntelliJ data source 'x'`),
  full error chain (walks `Error::source` so "Connection refused"
  actually appears), and an actionable hint for known failure modes
  (refused / timeout / DNS / auth / missing db / TLS-required). Plus
  `r` retry and `p` re-open picker keys.
- **Project config at `.pgman/pgman.toml`** (intended for git):
  named `[[connections]]` feed the startup picker; `[safety]`
  overrides merge with the global `~/.config/pgman/safety.toml`
  per-key. Passwords come from `PGPASSWORD` / per-connection
  `password_env`, never the file.
- **IntelliJ data-source discovery** — pre-TUI scan of
  `.idea/dataSources.xml` + `.idea/dataSources.local.xml` (merged by
  UUID; local file's `<user-name>` and schema-mapping db names fill
  in for the committed file). One postgres source → auto-DSN;
  multiple → `Mode::ConnPick` picker. Per-database disambiguation
  when schema-mapping has multiple.
- **Spring properties / YAML / bootstrap discovery** — scans
  `src/main/resources/{application,bootstrap}*.{properties,yml,yaml}`,
  emits one pick per `<prefix>.url` + `.username` + `.password`
  triple. YAML support via a focused YAML → dot-notation flattener
  (handles nested mappings, comments, quoted scalars; skips lists /
  anchors). Credentials read from file but only redacted DSNs are
  logged.
- **Row-detail modal** (Enter on a grid row): psql `\x`-style
  expanded view, one labelled value per column, values wrapped.
  Field cursor (j/k) with auto-scroll; `y` yanks the focused value
  via `arboard`.
- **Per-cell zoom** from RowDetail (`Enter` on a focused field) opens
  `Mode::CellDetail` — a larger popup showing the single value
  wrapped + scrollable.
- **`:about` overlay** (`A` key) — same content as splash (elephant +
  version + credits).
- **SSH tunnel built-in** — `[[connections]]` entries gain an
  `ssh_tunnel = "user@bastion"` field; the `--dsn` URL accepts
  `?ssh_tunnel=user@bastion[:port]`. A new `tunnel` module shells
  out to the system `ssh` (subprocess, `-N -L 127.0.0.1:LOCAL:
  REMOTE_HOST:REMOTE_PORT bastion -o BatchMode=yes`) and the
  tunnel handle lives in `Booted` so the App keeps the ssh process
  alive for the session. `tokio-postgres`'s `hostaddr` field lets
  us connect to the local end while TLS still verifies against the
  real server name. Provenance: `redacted()` appends `via
  ssh://user@bastion` and a tunnel-failure error surfaces a
  dedicated `connect_hint` ("try `ssh -v` manually — we run with
  BatchMode=yes"). 13 unit tests covering parsing + the param /
  config plumbing.

### Query reconstruction (M1)

- `query/reconstruct.rs` — shared `ReconstructedQuery` type.
- `query/subst.rs` — `?` + `$N` parameter substitution.
- `query/hibernate.rs` — HB5 + HB6 log parsing, thread-grouped.
- `query/pglog.rs` — Postgres / RDS log parsing
  (`statement` / `parse`-`bind`-`execute`).
- `query/nplus1.rs` — fingerprint + clustering.
- `query/jdbc.rs` — pasted SQL + `TYPE:value` parameter lines.

### Editor (M2)

- **SQL editor** — multi-line buffer with cursor, multi-byte safe.
  Up / Down preserve preferred char-column. Home / End act per line.
  Editor pane grows dynamically (3-row min, 12-row cap) and scrolls
  long buffers to follow the cursor (`clamp_editor_scroll`).
- **Run paths** — `Ctrl-R` / `F5` to run, `Ctrl-E` / `F6` EXPLAIN,
  `Ctrl-A` / `F7` EXPLAIN ANALYZE. Persistent `tokio-postgres` client
  held by `App`; subsequent queries reuse the session.
- **Safety routing** — every run goes through `safety::evaluate`:
  `Block` rejects, `Confirm` opens a modal, `Allow` runs. `auto_tx`
  wraps DML in `BEGIN` / `COMMIT`.
- **DML-aware EXPLAIN ANALYZE** — writes wrap in `BEGIN` /
  `ROLLBACK` so the mutation never lands.
- **Multi-statement run** — `safety::split_statements` splits on `;`
  outside strings / comments. Most-restrictive guard wins; routed
  through `conn::run_batch` / `run_batch_in_tx_open`.
- **Commit / rollback prompt for `auto_tx`** —
  `conn::run_in_tx_open` leaves the tx open; `Mode::TxDecision`
  blocks input until `y` commits or `n` / `esc` rolls back.
- **Affected-row count** for non-row-returning statements via
  `conn::run_statement`.
- **Query history** — 50-entry ring buffer; `Ctrl-P` / `Ctrl-N`
  navigate; live draft preserved on `Ctrl-N` past newest.
- **Log import** — `Ctrl-L` / `F8` parses the buffer through
  `hibernate::parse` + `pglog::parse`; `Mode::LogPick` lists
  reconstructed queries; Enter loads `runnable_sql` into the editor.
- **DBUnit fixtures** — `dbunit::parse_flat_xml` reads a
  FlatXmlDataSet; `generate_clean` / `generate_inserts` /
  `generate_apply_script` produce a `TRUNCATE` (or `DELETE FROM`) +
  `INSERT` script in correct FK order. `Ctrl-D` / `F9` reads the
  buffer as a fixture path and replaces it with the apply script.
- **Bracketed paste** — terminal wraps pasted text in escape codes;
  crossterm delivers `Event::Paste(String)` instead of streaming
  each char. CRLF / CR normalised to LF.

### psql parity (table-stakes credibility gaps)

The eight basics every Postgres user expects on day one. Shipped as a
unified pass after the SSH-tunnel work.

- **Cancel running query** (Ctrl-C) — sends a PostgreSQL
  `CancelRequest` via `tokio_postgres::CancelToken`; the original
  `execute` future resolves with the cancellation error and lands as
  the normal `QueryFailed` message. In tunneled sessions the cancel
  TCP inherits the parent `Config` so it rides through the same ssh
  forward. Top-level Ctrl-C still quits in non-Editor modes; in
  Editor it cancels mid-query or no-ops on idle.
- **Error position cursor jump** — `conn::QueryErr` extracts
  `as_db_error().position()` from `tokio_postgres::Error`; the
  `QueryFailed` handler converts the 1-indexed char position to a
  byte offset (multibyte-safe via `char_indices`) and moves the
  editor cursor. EXPLAIN / EXPLAIN ANALYZE wrappers shift the
  position back by the wrapper prefix so the cursor lands inside
  the user's buffer.
- **History search (Ctrl-R)** — new `Mode::HistorySearch` +
  `HistorySearchState`. Reverse-incremental substring match
  (case-insensitive). Buffer mirrors the current match so the
  operator previews before Enter. Ctrl-R again walks older. Esc
  restores the pre-search snapshot. Bash-style status:
  `(reverse-i-search) 'q'` / `(failed reverse-i-search) 'q'`. Run
  rebinds to F5-only + Ctrl-Enter / Ctrl-J to free Ctrl-R.
- **`\watch` / repeat query** (Ctrl-W) — re-runs the buffer (or
  last history entry) every 2 s, routed through the same safety
  pipeline. Any key stops. Refused during an open auto_tx so we
  can't pile up runs on a paused session.
- **NOTICE / WARNING / RAISE surfacing** — connection driver
  switched from `connection.await` to `Connection::poll_message`,
  intercepting `AsyncMessage::Notice` and forwarding via an
  unbounded channel. App pumps through `AppMsg::Notice` to a
  bounded ring buffer (50 entries) + status footer; tracing
  captures detail / hint at info level.
- **`\e` external editor** (Ctrl-X) — pending-flag pattern: editor
  key handler sets the flag; main `run()` loop suspends the TUI
  (new `Tui::suspend` / `Tui::resume`), writes the buffer to a
  per-pid temp file, execs `$EDITOR` (multi-word like `code --wait`
  split on whitespace; falls back to `$VISUAL`, then `vi`), reads
  back on save. Always resumes the TUI even if the editor errored.
- **Connection switching mid-session** — `c` in Normal mode opens
  the existing `ConnPick` picker. Cancels any in-flight query
  first. The picker's Enter handler already does the reconnect
  (`start_connect` after swapping `self.dsn`); on Booted the new
  client + tunnel land and the old tunnel drops on a worker
  thread.
- **Batch / pipe mode** — `pgman --batch --sql "…" --format
  csv|tsv|json|expanded`. SQL via `--sql` or stdin. New
  `conn::connect_only` skips the schema fetch / bootstrap that
  the TUI needs. `batch::run` writes the formatted result to
  stdout; notices go to stderr. Exit 0 on success, 1 on query
  failure, 2 on connect / arg failure. Pure formatters
  (`format_csv` / `tsv` / `json` / `expanded`) are unit-tested
  with RFC-4180 quoting, control-char escaping, and `\x`-style
  column padding.

### Editor — authoring polish

Three quality-of-life features after the psql-parity sweep.

- **Semantic syntax highlighting.** New `query::highlight` module:
  pure two-pass lex + classify. Keywords / functions / strings /
  comments / numbers / identifiers via hand-rolled lexer (handles
  `'`-escapes, dollar-quoted `$tag$ … $tag$`, nested block
  comments, multi-byte safe). Identifiers then resolve against the
  schema cache + in-scope tables / aliases / CTEs / virtual columns
  — known stays default-coloured, unknown turns red (typo flag).
  Loose resolution: any cache hit anywhere counts. Theme grows two
  fields (`syn_string`, `syn_unknown`) for the dark / light /
  high-contrast variants; everything else reuses existing colours.
  The editor render walks per-line spans and overlays the cursor's
  REVERSED glyph on top of whatever syntax colour it sits in. 17
  unit tests cover the lexer.
- **Auto-save editor buffer.** `util::data_dir()` (new helper —
  `~/.local/share/pgman`) holds `draft.sql`; on quit we
  `write_atomic` the current buffer there, on startup `main` reads
  it back and seeds `editor_buffer` + cursor. Empty buffer clears
  the persisted draft so a deliberate clean-out survives a restart.
  Load lives in `main.rs` (not `App::new`) so unit tests don't
  pull a live developer's draft from disk.
- **`pg_format` buffer reformat (Ctrl-F).** Subprocess to
  `pg_format` (the standard `pgformatter` Perl tool); buffer
  piped to stdin, prettyprinted output replaces the editor. Missing
  binary surfaces an actionable error (`brew install pgformatter
  or apt install pgformatter`). Done inline since pg_format is
  sub-second; spawn_blocking would just add plumbing.

### Performance / DBA — slow queries + active sessions

- **`T` slow queries panel** (Mode::SlowQueries). Loads from
  `pg_stat_statements` via a tagged catalog query
  (`/* pgman:slow */ … LIMIT 50`). Pure parser in
  `query::slow_queries::parse` resolves columns by name so a future
  Postgres rename doesn't silently mangle the result. Renders as
  `total_ms / mean_ms / calls / rows / query`; the focused row's
  full SQL appears in a detail strip below. Enter copies the SQL
  into the editor for tuning; `r` refreshes; `q/esc` close.
  Failure path detects "relation does not exist" and appends a
  hint pointing at `CREATE EXTENSION pg_stat_statements`.
- **`L` active sessions panel** (Mode::Sessions). Loads
  `pg_stat_activity` with `pg_blocking_pids()` joined in; blocked
  rows sort to the top and render in red. Columns:
  `pid / user/app / state / age(s) / blocked / query`. `r`
  refreshes; `q/esc` close. Self-exclusion via
  `pid <> pg_backend_pid()` so the panel doesn't list itself.
- Both panels go through a new `AppMsg::SlowQueriesLoaded` /
  `AppMsg::SessionsLoaded` round-trip (generation-tagged like the
  other messages); the catalog queries skip the safety pipeline
  since they're admin reads.
- 7 unit tests on the pure parsers (`slow_queries` + `sessions`)
  + 5 App-side handler tests + 2 insta snapshots.

### Schema browser

- **`S` schema browser** — new `Mode::SchemaBrowser` overlay. Left
  pane: tree of schemas → tables (collapsed by default; Enter
  toggles each schema). Right pane: details for the focused
  row — `schema: X · N tables` for schemas, `schema.table` with
  column list + constraint list (from `cache.constraints`) for
  tables. Pure flatten helper (`flatten_schema_browser`) — no
  live queries, served entirely from the schema cache. j/k
  navigate, Enter expand, g/G jump, q/esc close. Five unit tests
  + one insta snapshot. Live DDL / sample-rows / table size are
  follow-ups in the Open section above.

### EXPLAIN plan visualizer

- **EXPLAIN plan visualizer** — Ctrl-E / Ctrl-A now send
  `EXPLAIN (FORMAT JSON) …` / `EXPLAIN (ANALYZE, FORMAT JSON) …`,
  parse the JSON via new `query::explain::parse`, and pop a
  dedicated `Mode::ExplainTree`. The tree renders one node per
  line with indent + expand/collapse glyph (`▼` / `▶` / `·` for
  leaves), node-type-aware stats (actual time / cost; actual rows
  / plan rows), and the *hottest* node (highest `Actual Total
  Time` under ANALYZE, else `Total Cost`) is red-bolded so the
  bottleneck pops at a glance. j/k navigate; Enter toggles
  collapse on the focused subtree; g/G jump to root/last; q/Esc
  close. Per-node `extras` (Filter, Index Cond, Hash Cond, …)
  show under the focused row only — keeps the tree readable.

### Result grid — sort / filter / export

- **Sort by column.** `h` / `l` (and Left / Right) move the column
  cursor — the focused header reverses so it's obvious which column
  is targeted. `s` cycles: off → ASC → DESC → off. Snapshots the
  raw row order before the first sort so the "off" state restores
  it without re-running the query. Numeric-aware compare via
  `grid::cmp_cells` (so `2` sorts before `10`); empty strings (NULL
  renderings) sort last per Postgres's default `NULLS LAST`.
- **Live row filter (`/`).** `Mode::GridFilter` — each char updates
  `grid_filter` and rebuilds the visible-row index in place; the
  status footer shows `filter: /pat · m/N row(s)`. Case-
  insensitive substring across every cell. `n` / `N` step through
  matches in the visible order. Enter accepts; Esc clears.
- **Export to clipboard (`Y`).** Serialises the *visible* rows
  (post-sort, post-filter) via the existing `batch::format_csv`
  formatter and pushes to the system clipboard via `arboard`.
  Status shows the copied row count.
- **RowDetail / CellDetail correctness through filter+sort.** New
  `App::selected_grid_row_idx()` maps the visible cursor index
  through `grid_visible_rows` to the actual `grid.rows` index;
  all three downstream features (row detail, cell zoom, cell
  yank) go through it so a filtered or sorted view never opens
  the wrong row.

### Completion

The largest section. Built bottom-up: tokenizer → FROM parser →
clause classifier (scope-stack) → completion engine, all pure-tested.

**Core engine**
- Schema cache fetched at connect via `pg_catalog` (best-effort —
  permission failure → empty cache → completion disabled cleanly).
  Now includes sequences, indexes, and `pg_constraint` rows for
  unique / primary keys.
- Tab cycles candidates; `alias.col` only offers the aliased
  table's columns; `schema.|` only offers that schema's tables;
  bare-identifier completion is biased toward columns of tables in
  the current FROM / JOIN scope (including subquery FROMs after the
  cursor).
- 3-segment qualified completion (`schema.table.col`).
- Popup overlay anchored under the editor, up to 8 visible rows,
  auto-scroll, active row highlighted.
- Esc during a cycle restores the originally-typed prefix.

**Grammar awareness**
- `query::clause` classifier scans tokens of the current statement
  and returns `ClauseContext` + an optional write target. Tolerant
  of mid-typed buffers.
- Scope-stack: subquery `(...)` no longer leaks ctx after `)`;
  `WITH cte AS (SELECT em` classifies correctly inside the body.
- Branches: `StatementStart`, `TableRef`, `SelectList`, `Predicate`,
  `HavingPredicate`, `OrderOrGroup`, `InsertColumns(t)`,
  `UpdateAssign(t)`, `Values`, `ExplainOptions`, `VacuumOptions`,
  `GucParameter`, `GucValue`, `TypeName`, `ConstraintName`,
  `DropTarget(DropKind::{Table|Index|Sequence})`.
- UPDATE / DELETE write target folded into in-scope so WHERE
  completion works without a FROM.

**Vocabulary** — single source of truth at `query::vocabulary`.
Module-level tests assert "all entries uppercase (or lowercase for
GUCs / types / values), no dups". Adding a function / operator is a
one-line append.
- Aggregate / scalar / window functions in SelectList.
- Predicate operators (`LIKE`, `IN`, `BETWEEN`, `IS NULL`, `EXISTS`,
  `IS DISTINCT FROM`, `SIMILAR TO`, …).
- JOIN variants (`INNER JOIN`, `LEFT OUTER JOIN`, `NATURAL JOIN`,
  `LATERAL JOIN`, …).
- DDL verbs, session keywords, perms, Postgres catalog helpers
  (`PG_SIZE_PRETTY`, `VERSION`, `TXID_CURRENT`, …), string /
  numeric / array / JSON families.
- `EXPLAIN (...)` options, `VACUUM (...)` / `ANALYZE (...)` options
  (shared list).
- `SHOW` / `SET` GUC parameters + values (`on` / `off` / `true` /
  `false` / `default`).
- `CAST(expr AS |)` type names (~40 entries).
- `INSERT … ON CONFLICT (col) DO UPDATE SET col = EXCLUDED.col` —
  EXCLUDED registered as a virtual table; constraint names scoped
  to the write target.
- `DROP TABLE / INDEX / SEQUENCE / VIEW / MATERIALIZED VIEW`,
  `REINDEX <kind> name`.
- `COPY tab (col_list)`, `TRUNCATE tab`.

**CTE / subquery column inference**
- `extract_ctes` returns `Vec<CteDef>` with inferred columns.
  Explicit `WITH foo(a, b) AS …` lists win; otherwise the body's
  SELECT list is parsed.
- `parse_from_tables` registers subquery aliases
  (`FROM (SELECT ...) sub`) and stores inferred columns on the
  `TableRefInQuery.virtual_columns` field.
- `SELECT *` expansion in CTE / subquery bodies via
  `SelectItem::{Named, Star, StarOf}` + the resolved variants
  (`resolve_select_columns`, `extract_ctes_resolved`,
  `parse_from_tables_resolved`).
- UNION column inference is implicit — extractor stops at UNION so
  only the first arm's columns survive.

**Continuations** — `vocabulary::continuations` lists what naturally
follows each ClauseContext (`AFTER_TABLE_REF`, `AFTER_PREDICATE`,
…). Surfaced as Keyword candidates AFTER identifiers so the cycle
prioritises columns / tables / aliases. In SelectList, FROM ranks
BEFORE FORMAT.

**UX polish**
- Case preservation — `sel|` → `select`; `SEL|` → `SELECT`.
- Longest-common-prefix expansion — Bash-style two-phase Tab. First
  Tab on `t_|` against `t_users`, `t_user_logs`, `t_user_roles`
  expands to `t_user_`; second Tab picks the first match.
- Live narrowing while typing — narrowing keys (chars, Backspace,
  Delete) keep the cycle alive and refresh the candidate list. Esc
  still undoes back to the pre-Tab state.
- Exact-match auto-commit — typing the full name + Tab dismisses
  the popup. Honours the cache's canonical case (`USERS` → `users`).
- Column candidates show owning table in popup — `email (column · u)`
  or `email (column · users)`. Aliases show their underlying table.
  Non-public tables show their schema.
- Footer hint switches to `type to narrow · tab cycle · esc undo`
  while the popup is up.
- Bold the matched prefix in popup rows.
- Auto-trigger after `.` — `users.|` pops the column list with no
  Tab. Numeric literals (`3.14`) excluded by char-aware lookup.
- Auto-trigger after identifier-introducing keywords + space
  (`FROM `, `JOIN `, `WHERE `, `AND `, …) opens the popup.
- Tab on whitespace / empty prefix opens the context-aware popup
  with no auto-insert.
- Function completions insert `NAME(` so the cursor lands inside.
- Ctrl-Space alias for Tab — industry-standard "open popup"
  shortcut.
- Fuzzy / subsequence fallback when prefix-anchored returns nothing
  and the typed prefix is ≥3 chars. Ranked by match tightness;
  capped at 30 results. Qualified prefixes narrow to the qualifier's
  children.

### ebman survey

Survey of the sibling `ebman` project's `src/` to decide what's worth lifting.
The lifts themselves are in [Open → Reuse from ebman]; the survey
itself is done.
- Adopt ebman's splash *rendering* but NOT its 3s minimum duration —
  overlap with connect, keep instantly dismissable.

### 0.1.1 review panel (2026-10-23)

- The help overlay is a section list plus one section, with a `/`
  filter across sections, `:help <topic>` Tab completion and `:help
  all` for the old flat page (`docs/backlog/help-overlay.md`).
- Postgres-log FATAL / PANIC + STATEMENT pairs are reconstructed like
  ERROR ones; csvlog, jsonlog, p6spy and datasource-proxy logs are read.

### 0.1.2 backlog run (2026-10-23)

- Tap List: Enter opens the whole focused event (kind, timing, pool /
  conn / txn, full SQL, every parameter, cause chain, caller stack) as
  a scrollable overlay (`docs/backlog/tap-event-detail.md`).
- Tap status counts commits/rollbacks, so a boundary-only stream no
  longer reads "no events yet"; the `TAP` badge lights on any event.
- `docs/tap.md`: the JDBC tap for pgman users — ways in, the v1 field
  table, limits, the two drop counts, record/replay, redaction.
- A long typed footer pattern keeps its prompt head and the cursor,
  showing the pattern's tail.
- Config advisor: ADV001–005 (cache hit ratio, temp spills, dead
  tuples with their autovacuum cause, lock-wait chains, forced
  checkpoints) in the schema wizard, each with evidence, the stats
  window, current → suggested setting, restart need and the RDS /
  Aurora parameter-group key; `e` yanks the evidence query.
- Paging past `MAX_ROWS`: `M` fetches the next 1000 rows of a plain
  SELECT through a server-side cursor, closed on idle / other work /
  the end (`docs/backlog/paging.md`).
- Cell editing: `u` edits the focused cell as a one-row UPDATE keyed
  on the table's primary key, with the column found from the server's
  RowDescription origin, routed through `safety.rs` and rolled back
  unless exactly one row changed (`docs/backlog/cell-editing.md`).
- Result diff keys on the table's real primary key when both sides
  come from the same columns of one table.

## Release plan history (PLAN.md, 2026-09-02 → v0.2.0)

The phases and panels PLAN.md carried up to the v0.2.0 release, moved
here when it was rewritten on 2026-10-24.

### Phase 0 — make CI honest · mechanical · **done 2026-09-02**

Landed as six commits (`e096403`..`83a5b00`): CI renamed and hardened,
clippy cleared and denied, MSRV 1.94.1 gated, machete added, deps
unyanked, webpki-roots 1.0, CLAUDE.md lifted. Not yet pushed, so CI has
not run the new workflow; the first push is the verification. The
dependabot PR #17 closes itself on that push.

What it was:

1. `cargo update -p chacha20`; merge dependabot #17 (webpki-roots 1.0 —
   it failed on deny, not on build; re-check after the update).
2. Fix the 31 clippy warnings; flip CI to `-D warnings`. Pin the
   fmt/clippy toolchain (ebman: `dtolnay/rust-toolchain@1.96.0`).
3. Declare `rust-version`; add ebman's `msrv` job (build **and** test)
   and `cargo-machete`. `permissions: contents: read`.
4. Rename `test.yml` → `ci.yml` (the ported release gate greps for it);
   update the README badge.
5. CLAUDE.md / CONTRIBUTING: the green gate is `cargo fmt --all` →
   `cargo clippy --all-targets -- -D warnings` → `cargo test`. Lift
   ebman's CLAUDE.md upgrades that apply: separate commits for review
   fixes, "widening an allowlist is a stop condition", PLAN / BACKLOG
   split, Done → archive.

### Phase 1 — the product bar · behaviour · **done 2026-09-02** (gif deferred to Phase 4)

Landed as 24 commits after Phase 0. All nine snapshot-visible defects
fixed with pinning snapshots, plus three the sweep found (confirm modal
and "blocked by safety" showed Rust enum syntax; schema-browser tree
bled into its details; status lines clipped mid-word). The size sweep
(`tests/sizes.rs`, 36 screens × 4 sizes) is a CI gate with an empty
allowlist. The start card is the real landing screen and the bootstrap
feeds it. The wedge is discoverable: pasted logs are recognised, the
card names F8 and F4, and `--log PATH` opens straight into the picks.
Keyword completion and `\l \x \c \i` close the psql gaps the audit
found. Error lines say what to do next.

Still open from this phase: the sixty-second wedge recording (needs
`vhs`, lands with the README in Phase 4) and a timed first-minute run
against a real database (do it once the update check exists in Phase
3, since that is the one thing that could delay the first frame).

What it was:

1. **Fix the nine snapshot-visible defects above.** Each gets a
   snapshot that pins the fix.
2. **Size sweep.** Every screen and overlay in `--demo` at 80×24,
   100×30, 120×40, 200×50: nothing truncates a value without an
   ellipsis, no overlay wider than the terminal, no hint clipped
   mid-word, no border collision. ebman's snapshot-at-every-size
   harness (`9a0b9ca`) is the model — port the approach, not the file.
3. **First-minute path, timed.** `cd spring-app && pgman` → picker →
   connected → something useful on screen. Target under five seconds
   on a local DB and no blank frame at any point; the splash must
   never delay the picker. Then `?` must read as a keymap, not a wall.
4. **The wedge in sixty seconds.** One end-to-end that sells the
   product and works flawlessly in demo mode: paste a Hibernate log
   fragment → reconstructed, runnable SQL → run it → N+1 cluster
   flagged. That flow is the README gif, the product page hero and
   the first thing in `docs/`. If any step is awkward, that is the
   highest-priority bug in the repo.
5. **Table-stakes audit against pgcli / psql.** Not to match them, but
   so nothing basic is *worse*: completion latency, `\d`-family
   coverage, transaction state visibility, error caret position,
   paste of a multi-statement script, Ctrl-C cancel. List what is
   worse; fix what is cheap; document the rest as known.
6. **Error surfaces.** Every "actionable error" path is tested; check
   that the *text* is actually actionable (what happened, what to do,
   one line each) and that the F2 detail overlay is discoverable from
   the footer when there is an error.

### Phase 2 — release machinery · mechanical · **done 2026-09-02**

Ported from ebman in six commits: `release.yml` (CI-green gate, four
targets, attestation, draft release, crates.io on publish, minus the
MCP registry job), `Formula/pgman.rb` with placeholder shas,
`scripts/update-formula.sh` (creates the tap entry on first run),
`panic = "abort"` and a crate `exclude`, `build.rs` reading the release
date out of CHANGELOG.md into the About overlay, `docs/development.md`.
The crate packages at 276 files / 600 KiB. **Not yet done, needs you:**
`gh secret set CARGO_REGISTRY_TOKEN` on the pgman repo (ebman has one).

What it was:

1. `.github/workflows/release.yml` from ebman, `s/ebman/pgman/`, minus
   the `mcp_registry` job. Keep: `ci-green` gate, 4 targets, provenance
   attestation, draft release, `crates_io` on `release: published`.
2. `Formula/pgman.rb` + `scripts/update-formula.sh` (no `curl` dep;
   the `test do` matches `pgman <version>` — the ` · beta` suffix in
   `--version` still matches). Tap entry in `../homebrew-tap`.
3. Cargo.toml: `exclude = ["target", "fuzz"]`, `rust-version`.
   `panic = "abort"` is safe (`tui.rs` only uses `set_hook`) but optional.
4. Optional: ebman's `build.rs` release-date-from-CHANGELOG for About.
5. `CARGO_REGISTRY_TOKEN` repo secret before the first tag.

### Phase 3 — an upgrade story that survives a binary install · behaviour · **done 2026-09-02**

Three commits: `update_check.rs` (channel detection from the executable
path, crates.io `max_stable_version` via reqwest with a 10 s timeout,
a six-hour cache under the cache dir, all pure parts tested); the check
spawns only after the first frame is drawn and is off for `--demo`,
`--batch`, `--no-update-check` and `PGMAN_NO_UPDATE_CHECK`, with a test
that pins the order; a `⬆ x.y.z` header badge and two About lines
(channel, update command); `--upgrade` runs the right command for
checkout, cargo and Homebrew installs and points standalone binaries
at the releases page. reqwest adds ~170 transitive crates; deny and
machete stay green. Also this phase: a history scan found one fixture
lifted from a real project (a password-shaped value and a project's
database names) — neutralised at HEAD; **the history rewrite is a
maintainer decision, see the session summary.**

What it was:

1. Port ebman's `update_check.rs`: `InstallChannel` from the executable
   path, crates.io `max_version` poll, per-channel upgrade command,
   surfaced in an overlay rather than a status line.
2. `--upgrade`: keep the checkout path when `CARGO_MANIFEST_DIR` is a
   real git tree; otherwise print the channel's command and exit
   non-zero.
3. Take `reqwest` (rustls-tls) as ebman does; the check is opt-out,
   time-boxed, and never blocks the first frame.
4. Tests: channel detection, version comparison, response parsing,
   unreachable → silent.

### Phase 4 — docs and going public · behaviour · **done 2026-09-03**

Landed: seven docs pages and ARCHITECTURE.md, the README for the
binary-install era, the demo re-recorded end to end (start card →
paste → reconstruct → run → rows, 765 KiB), BACKLOG.md groomed to open
items (2467 → 649 lines, Done in `docs/backlog/archive.md`), the 0.1.0
entry annotated. Found and fixed on the way: files were not owner-only
(now 0600/0700); unresolved Spring placeholders became hostnames (now
resolved from the environment or refused with a message); the in-app
help lacked two sections; four house conventions had no guard (now
`tests/guards.rs`); `--demo` could not run a query; the JDBC paste
route was dead code the README advertised. History scan: one fixture
lifted from a real project, neutralised at HEAD.

Done since: history rewritten (a client fixture removed from 214
commits) and force-pushed; `CARGO_REGISTRY_TOKEN` set; the repo is
public with `main` protected against force-push and deletion.

**Remaining, and yours:** hand the product page the hero gif, the
install commands and the GitHub link; drop "Coming soon". Then
Release day below.

What it was:

1. **CHANGELOG**: the first tag is **v0.1.0** (never published, so no
   bump); on release day fold Unreleased into `[0.1.0] — <date>`.
2. **README**: regenerate `demo.gif` from the Phase 1 wedge flow;
   rewrite Install (brew tap / cargo install / tarball) and Upgrade.
3. **docs/**: `keys.md`, `commands.md`, `configuration.md`,
   `safety-and-privacy.md` (what is stored locally, TLS semantics,
   tap listeners), `development.md`, and a `logs-to-sql.md` walkthrough.
4. **ARCHITECTURE.md** module map.
5. **BACKLOG grooming**: Done → `docs/backlog/archive.md`; strip done
   items out of Open.
6. **Secrets scan** of full history, then flip public, branch
   protection, required checks. Flip *before* tagging: the arm64 Linux
   runner and attestations are for public repos.
7. Hand the product page what it needs: hero gif, install command,
   GitHub link, drop "Coming soon".

### Release panel — 2026-09-03 · **Fable panel: GO WITH FIXES, last batch landing**

Five Opus reviewers ran four rounds (three NO-GOs, ~60 findings, all
fixed with guards demonstrated failing). Then a four-reviewer Fable
panel on the same angles found what Opus had missed: the placeholder
resolver and the DSN parser disagreed on where a host starts; the
read-only floor was liftable by `set_config`, a quoted GUC, `DO`, or a
mid-script `COMMIT`; and, driving the release binary against a live
server by hand, a 100 % CPU hang on the first guarded write, `?` for
every non-text column type, and quote autoclose corrupting typed
literals. All fixed with tmux captures before and after. The product
reviewer's second pass: fourteen of fifteen verified, one partial (a
second site of the "blames a safety.toml that does not exist" hint),
six tolerate-level items — the final batch in flight. Lesson recorded
in the memory note: a review that only reads code and snapshots misses
the first five minutes against a real server.

### Done since the release panel (2026-09-03 → 2026-10-20)

Collapsed from their working notes; the detail is in git history and
CHANGELOG.md.

- **Hands-on UX round** (2026-09-03): Enter runs a `;`-terminated
  statement, a five-line editor, zoom and sizing, an always-visible tab
  bar, built-in formatting, plain-key bindings for iTerm (`] [`, digits,
  `z`, `+ - 0`) with on-screen hints.
- **MCP server, Parts A and B** (2026-10-19): `doctor`, `connections`,
  `query`, `sessions_locks`, `pending_patches`, Secrets Manager
  credentials, `primary` / replica roles. Smoke-tested read-only against
  examplecorp local and demo; Prod untouched.
- **Environments** (2026-10-19): the `E` overview as home, `rds` /
  `static` / `docker` sources, connect from a row, AWS discovery (TUI,
  CLI, MCP), opt-in probes through replicas with one ssh per bastion,
  the backlog batch (bold headers, tunnel cache, auto-probe, docker).
- **Engineer batch** (PR #42, 2026-10-20): upgrade targets, migration
  tools, blocked/long sessions, lag trend, drift (`v`), RDS log errors
  (`l`), `schema_lint`, and applying patches (`P`, `apply_patches`)
  after a Fable safety review whose eleven findings were each fixed in
  their own commit.

### Robustness pass — 2026-10-20 · review · **done** (`robustness-pass`, then `robustness-ux`)

Tom: "anything else you can do for a few hours to make things as useful
and robust as possible. Maybe a review?" Four Fable reviewers, read-only,
in parallel: a hand-driven tmux session (`--demo` and the test Postgres),
MCP security, environments correctness, and robustness plus docs drift.
Findings are verified, fixed one per commit with a CAUGHT where a guard
is added, and anything deferred goes to BACKLOG.md with a reason.

Landed: two security HIGHs (`U&"…"` escaped names past the classifier,
reproduced against a real server; MCP results without a byte budget),
replica lag on a quiet primary, `--batch`'s silent 1000-row cap,
`:connect` echoing a password, `:readonly` lying about the live session,
conflicting `sslmode`s, a 10 s connect timeout, Hibernate `show_sql`
lines, find eating `n`, Flyway baselines, cursor-by-name on refresh,
probes keeping their last reading, the demo's dead panels, and more.
A streaming standby now runs in the test compose (and CI uses it).

Then the backlog it left (Tom: "do 1-6", branch `robustness-ux`): plain
keys for F2–F4 and a second press for `ctrl-c` / `ctrl-w`, a `WATCH`
badge, stale errors cleared by later successes, a schema reload, `\d`
that says when nothing matches, the two completion bugs, the small-UX
list, IPv6 DSN hosts, a capped `\i`, a working `--log -`, and the seven
environments findings (two forks in worktrees took the last two).
Killed by evidence: "no grid cursor after a run until Esc" — the row
highlight and the header's column cursor are there in the editor and
after Esc alike (checked in tmux against `--demo`). The few that
remain are under "From the robustness pass" in BACKLOG.md.

### Backlog pass — 2026-10-21 · behaviour · **done** (`backlog-work`)

Tom: "work through the backlog". The tractable open items, in three
worktree batches (polish, correctness, schema / editor) plus the main
line; the detail is in CHANGELOG → The backlog pass and the archive.
Every guard has a CAUGHT.

Killed by evidence: `Q` / `/` silent no-ops, the tap memo counter,
`:about`, IntelliJ local passwords (see the archive). Skipped, each
with its reason in BACKLOG.md: Flyway `classpath:` (wants a
per-environment `project` key), TextInput adoption (architecture),
copying a live database (Tom's decision). Not attempted, as features
that each want a design note: cell editing, paging past `MAX_ROWS`,
per-tab connections, keymap customisation, the help overlay's
sections, the JDBC tap layers, v2.

### v0.1.0 release panel — 2026-10-22 · review · **fixes in progress**

A release panel ran on 2026-10-22 against the public repo. Its findings
are being fixed one per commit on `release-panel-fixes`, in parallel
worktrees: code fixes in some (the first to land blocks server-control
functions on a read-only profile), text in another (the unbuilt pgman-tap library no longer presented as
installable, the MCP write surface described as it is, the `--git`
install's upgrade caveat, `beta` used throughout for maturity, the
1000-row grid cap documented, `demo.gif` out of the crate). Anything
deferred goes to BACKLOG.md with a reason.

### Release day

From the release-risk reviewer. In order; each step waits on the one
before it.

0. README banner, badge, Install and Upgrade sections; docs/development.md
   "Not published yet" (the Distribution list); the `Formula/pgman.rb`
   header comment: all flipped to released, in one commit.
1. CHANGELOG `## [Unreleased]` → `## [0.1.0] — 2026-10-DD` (em dash,
   ISO date; the release workflow greps for it exactly). Add a new empty
   `## [Unreleased]` above it, and keep the link refs.
2. Check the crates.io token's scope is publish-new: the crate doesn't
   exist yet. If the token is restricted to crate names, `pgman` must
   be one of them.
3. Land it via PR, and wait for `ci.yml` to go green on the merge SHA on
   `main`.
4. Run `cargo publish --dry-run --locked` and `cargo package --list` on
   that SHA.
5. `git tag v0.1.0 <sha> && git push origin v0.1.0` — not `--tags`.
6. Watch `release.yml`: a draft release with 4 tarballs, `.sha256` files
   and attestations.
7. `gh attestation verify` on one tarball; run `--version` and check the
   About date.
8. `gh release edit v0.1.0 --draft=false` publishes to crates.io. If that
   fails: `gh workflow run release.yml -f tag=v0.1.0`.
9. `cargo install pgman --locked` in a clean dir; check the crates.io
   page renders.
10. `scripts/update-formula.sh v0.1.0`, push the tap, PR the in-repo
    formula, and run `brew install` / `brew test`.
11. The product page.

### Tom's decisions — 2026-10-22

Post-release, each an item in BACKLOG.md → "After v0.1.0":

- Require CI checks on `main`. Branch protection has none today.
- Pin GitHub Actions to commit SHAs.
- The two TLS backends in the build (aws-lc-rs and ring): settle on one.

### 2026-10-25 v0.2.1 released

Panel (four reviewers, GO with notes) → `panel-db` and `panel-ui` fix
branches merged on main → re-review found two MEDs (a pager `Hold` that
did not wait for earlier `Db` work still running, so a reload's
`lock_timeout` bound could land in the operator's transaction; a reload
inside an open transaction that could abort it) plus `pg_catalog`
qualification of `apply_patches`' restore and the sessions terminate →
fixed with CAUGHT lines → re-check GO. Tagged on ca9f096; published
2026-10-25; tap 42d1d7e.

### 2026-10-28 v0.3.0 released

Built the same day on Tom's go: `pgman dump` / `restore` / `run` /
`apply` and MCP `dump` / `restore`. One reviewer (13 findings, fixed),
a real-environment smoke test (found the unreadable-objects pre-flight),
then a four-reviewer panel: release risk GO-with-notes; security,
DBA and first-time user NO-GO (a symlink planted at the dump's partial
path, protection by spelling, owned sequences, restore's error count
under --jobs). Fixed, re-checked (two security residuals: the directory
format's path, address spellings; two DBA RLS edges), fixed, re-verified
GO. Tagged on e554d69; published 2026-10-28; tap 4309d58.

### 2026-10-28 v0.3.1 released

Tom: the formula should depend on libpq, and pgman find it without
linking. depends_on "libpq"; a write_env_script wrapper sets
PGMAN_PG_BIN to libpq's opt_bin (a user's own value wins); the lookup is
--pg-bin, PGMAN_PG_BIN, Homebrew's libpq, PATH, then `brew --prefix
libpq`. One Fable release reviewer, GO with notes (two fixed before the
tag). Tagged on cf44576; published 2026-10-28; tap 11e8b14; verified by
upgrading this Mac's brew install from 0.1.0.

