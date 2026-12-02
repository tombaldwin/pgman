# Dump and restore

Two commands copy a remote environment into a local database for testing,
with no stored passwords and no hand-rolled tunnel script:

```sh
pgman dump staging/ledger                      # from staging's replica
pgman restore ~/.local/share/pgman/dumps/staging-ledger-latest.dump local --as ledger_copy --clean
pgman dump production --ticket APP-101         # masked: what looks personal replaced
```

Both run your own `pg_dump` / `pg_restore`. Installed with Homebrew,
pgman brings them: the formula depends on `libpq` and tells pgman where
it is. Installed with cargo, install them yourself (macOS: `brew install
libpq`; Debian/Ubuntu: `apt install postgresql-client`). pgman looks, in
order, in `--pg-bin DIR`, then `$PGMAN_PG_BIN`, then Homebrew's `libpq`
(`$HOMEBREW_PREFIX`, `/opt/homebrew`, `/usr/local`; it is keg-only, so
nothing needs linking), then `PATH`, and says which one it ran. Whichever
it finds must be at least the server's major version. pgman does the parts it
already does for the TUI: finding the database, reading the password from
AWS Secrets Manager (or `password_env`) at that moment, and opening the
ssh tunnel through the bastion.

## Naming a database

Both commands take the same `<target>`:

| Target | What it names |
|---|---|
| `staging` | the one database of environment `staging` in `environments.toml` |
| `staging/ledger` | database `ledger` of `staging` |
| `staging/ledger-db-replica/ledger` | `ledger` on one server of `staging` |
| `local` | a connection in `connections.toml` |
| `postgres://app@127.0.0.1:5432/ledger` | a URL |

An environment name wins over a connection of the same name.

## `pgman dump`

```
pgman dump <target> [FILE] [--masked | --unmasked | --schema-only]
                    [--masking FILE] [--reason TEXT] [--ticket KEY]
                    [--primary] [--format custom|plain|directory|tar]
                    [--skip-unreadable] [--pg-bin DIR] [--verbose] [-- PG_DUMP_OPTIONS...]
```

- **From the replica.** When the environment lists a replica of the
  database (and it isn't stopped), the dump is taken there, so a long read
  never weighs on the primary. `--primary` takes the primary instead.
  pgman says which server it used.
- **What the user can't read, checked first.** An application role
  often can't read everything another role owns: old partitions, a
  schema it has no `USAGE` on, a table under row-level security, large
  objects. pg_dump would stop at the first, however far into the dump.
  pgman asks the server first and refuses, naming them, before pg_dump
  starts. `--skip-unreadable` leaves exactly those out instead (each
  table named, so nothing else is; large objects all together, as
  `pg_dump -B` does), and the result says what it left out. The copy is
  then incomplete; restoring it is your call. Views it can't select from
  are no obstacle: pg_dump reads their definitions, not their rows.
- **A sequence its table needs.** pg_dump reads a table's own sequences
  (`serial` and identity columns) along with it, so a role that can read
  a table but not its sequence can't be dumped around — not even with
  `--skip-unreadable`. pgman says which, and that `GRANT SELECT ON
  SEQUENCE` (`USAGE` isn't enough) or `pg_read_all_data` fixes it.
- **Version check.** Your `pg_dump` must be at least the server's major
  version; an older one is refused before anything runs, with how to get
  a newer one.
- **No password in sight.** The password reaches `pg_dump` only as
  `PGPASSWORD` in that process's environment: never on a command line
  (which `ps` shows other users) and never in a file. Every `PG*` variable
  of your own shell is removed first, so a `PGHOST` or `PGPASSWORD` meant
  for something else can't redirect the dump or follow it there. (Your
  own user and root can read a process's environment while it runs.)
- **Through the tunnel, still verified.** pg_dump connects to the
  tunnel's local end with `host` set to the server's real name, so
  `sslmode=verify-full` checks the right certificate.
- **Never a half-written file.** The dump is written to a hidden name
  beside FILE and renamed into place only when `pg_dump` succeeds. A
  failure, or Ctrl-C, leaves an existing file as it was.
- **Private.** `pg_dump` runs with a umask of 077: the dump is readable
  by you alone from the moment it exists.
- **Names.** With no FILE, or a directory for FILE, the dump is named
  after the target — `<environment>-<database>`, or the connection's
  name — and the UTC time (`staging-ledger-20261028T140322Z.dump`), and
  `staging-ledger-latest.dump` is pointed at the newest one. A FILE you
  name is replaced when the dump succeeds, and the result says so.
- **A protected environment asks.** A dump of a protected target
  (`protected = true`, or "prod" in the name, as for restore below) asks
  why it is taken, and a raw dump of one — every row — also takes the
  environment's name typed, after a warning that it copies personal data
  to this machine. See [the dump policy](#the-dump-policy). Other targets
  are dumped without a question, as before.
- **The structure alone.** `--schema-only` dumps no rows; it never needs
  the typed name.
- **In the journal.** Every dump is recorded, with its reason: `pgman
  copies` lists them, and deletes one when you're done. See [copies](#pgman-copies).
- **Options.** Anything after `--` goes to pg_dump:
  `-- --exclude-table-data=audit_log`, `--format directory -- -j 4`. The connection and output options
  (`--dbname`, `--host`, `--file`… and their abbreviations) are pgman's
  and are refused.

When a dump fails, pgman reads pg_dump's output for the two causes worth
naming:

- **A recovery conflict.** A hot-standby replica cancels a read that holds
  back changes it is replaying from the primary ("canceling statement due
  to conflict with recovery"). Try again, at a quieter time if you can;
  if it keeps happening, take it from the primary with `--primary`, or
  raise `max_standby_streaming_delay` on the replica.
- **Permission denied.** The dump's user can't read every object it
  covers. Dump as a user that can (the owner, or one granted
  `pg_read_all_data`), or leave those objects out with
  `-- --exclude-table=…` / `--exclude-schema=…`.

## `pgman restore`

```
pgman restore <FILE> <target> [--as NAME] [--create] [--clean] [--terminate]
                              [--keep-owners] [--jobs N] [--allow-remote] [--yes]
                              [--pg-bin DIR] [--verbose] [-- PG_RESTORE_OPTIONS...]
```

- **Never a protected database.** An environment is protected with
  `protected = true`, or by default when its name contains "prod"; a
  connection is protected when an environment that lists it is, or when
  its name or its host's contains "prod"; a URL when its database or host
  does; and any target on a server a protected environment reaches (one
  of its connections' host and port, or an RDS endpoint of one of its
  instances), however it is named; and `--as NAME` with "prod" in the name is refused too. There is
  no override. `--clean` never drops `postgres`, `template0` or
  `template1`.
- **Only this machine,** unless `--allow-remote`: the target must be
  `localhost`, a loopback address or a Unix socket, and not reached
  through an ssh tunnel.
- **Into another name.** `--as NAME` restores into database `NAME` on the
  target's server, so several local copies can sit side by side.
- **Create, replace, or neither.** `--create` makes the database when it
  doesn't exist; `--clean` drops it and creates it again; with neither,
  the dump is restored into the existing database as it is. A database
  pgman makes is created from `template0` with the server's defaults,
  as `pg_restore --create` does, so extensions come from the dump: a
  user who isn't a superuser can't restore one an admin had put in
  `template1` for them.
- **Nobody else connected.** Other sessions on the database refuse the
  restore, listed by pid; `--terminate` ends them first.
- **Confirmed.** pgman shows what it will do and asks; replacing a
  database asks you to type its name. `--yes` skips the question, for
  scripts; without a terminal and without `--yes`, it refuses.
- **Owners and grants left out** (`--no-owner --no-privileges`): a dump
  of a remote environment names roles a local server rarely has.
  `--keep-owners` keeps them.
- **Errors.** pg_restore goes past errors and counts them; pgman lists
  them. A dump from a newer pg_dump sets settings an older server doesn't
  have (`SET transaction_timeout = 0` from pg_dump 17 into a 16 server);
  those are counted as harmless. So is "already exists" in a database
  the restore created, since it can only come from the new database's
  template (YugabyteDB puts a foreign server in every database): pgman
  names them and leaves them as they were. Any other error makes `pgman restore`
  exit with status 1, so a script can tell the copy is incomplete.
- **A dump is code.** pg_restore runs the schema in the dump as it is:
  restore only what you or pgman took, or someone you'd let run SQL as
  you. A masked archive's checksums catch damage, not someone who
  rewrote it and its manifest. An agent's restore (MCP) goes further:
  it takes only a dump this machine's pgman took, as it was taken, and
  restores from a private copy checked before you're asked.
- **Recorded, even half done.** A restore of a dump the journal knows —
  by its path, or by its fingerprint when it was copied or moved — is
  recorded against that copy, and the database's comment names it from
  the moment the database exists, so one that fails part-way is still
  marked and `pgman copies rm` still finds it.

Takes custom, directory and tar dumps. It doesn't take a plain SQL dump
(`--format plain`): run that with `psql` yourself, `psql -d DATABASE -f
FILE`, and none of the checks above apply.

## The dump policy

An environment in `environments.toml` can say what a dump of it may be,
and the defaults follow `protected`:

```toml
[[environments]]
name = "production"
dump = "unmasked"        # unmasked | masked | schema | never
dump_ttl = "14d"         # when pgman copies calls a copy expired: 36h, 14d, 2w
dump_reason = "required" # required | optional
unattended = false       # true: raw dumps may run without a terminal
encrypt = "kms:alias/pgman-dumps"  # kms:<key> | age:<public key> | none
```

| `dump` | A dump may be |
| --- | --- |
| `unmasked` | raw, masked, or schema only |
| `masked` | masked, or schema only |
| `schema` | schema only |
| `never` | nothing |

A protected environment's default is `masked`; anything else's is
`unmasked`. A protected environment's dumps need a reason
(`dump_reason`), and are kept 14 days before `pgman copies` calls them
expired; others need none and are kept 30.

- **The reason.** At a terminal pgman asks, offering the ticket in your
  branch's name (`feature/APP-101-invoice-rounding` offers `APP-101`;
  Enter takes it), else the last reason you gave for that target. It is
  one line of up to 120 characters: a ticket id or a few words, not
  people's names. `--reason "…"` or `--ticket APP-101` gives it instead.
  When no reason is needed, the branch's ticket is recorded anyway.
- **A raw dump of a protected environment** needs `dump = "unmasked"` on
  it in your own `environments.toml` and `--unmasked`, and **a terminal**:
  the environment's name is typed, and no flag answers that. Run from cron,
  CI, a script or an agent's shell, it is refused. A job that must take
  raw copies of one environment can be allowed to, by `unattended =
  true` on that environment in your own `environments.toml` (never a
  project file); each such dump still needs `--reason` or `--ticket`, and
  is journaled as unattended. A schema dump needs no terminal.
- **A project can lower it.** A repository's `.pgman/pgman.toml` can cap
  an environment, never raise it:

  ```toml
  [dumps.environments.production]
  dump = "schema"

  [dumps]
  ticket_keys = ["APP"]   # only these projects' keys count as tickets
  ticket_url = "https://examplecorp.atlassian.net/browse/{ticket}"
  ```

  A `pgman.toml` that is there and can't be read refuses the dump rather
  than dropping its cap. `ticket_url` makes `pgman copies` and its report
  show each ticket as a link.

## Encrypted dumps

A protected environment's rows are encrypted, to what its `encrypt` says;
until it says, its raw and masked dumps are refused with the lines that
settle it. A schema-only dump has no rows and isn't encrypted.

- **`kms:<key id, alias/… or ARN>`** for an AWS environment: each dump
  gets a fresh key, which KMS wraps (`aws kms encrypt`, in the
  environment's account, region and profile) and the dump keeps,
  wrapped, in its header. The wrap is bound to the header's fields (the
  copy, the database, when, masked or raw, protected), so a header edited
  to say something else can't be opened. Restoring is `aws kms decrypt`:
  whether you may is an IAM decision, each one is a CloudTrail line, and
  disabling the key makes every copy unreadable. The key never appears
  on a command line.
- **`age:<public key>`** for the rest: your own key, made by `pgman key
  new` and kept in pgman's config directory (`keys/`, readable by you
  alone, the format `age -d -i` reads). `pgman key list` shows them.
  Keep a copy: a dump encrypted to a key you've lost can't be opened.
  Restoring elsewhere takes the key there too, or
  `PGMAN_AGE_IDENTITY_FILE`. Keys are post-quantum (`age1pq1…`, a long
  line) since 0.5.6. A key made before that (`age1…`, classic X25519)
  still opens the dumps made with it, but pgman no longer encrypts to
  one: a dump to it is refused until you make a new key and put it in
  `encrypt`. Keep the old key in `keys/` for the old dumps.
- **`none`**: masked copies unencrypted, said on each dump. Never a raw
  copy of a protected environment.

An encrypted dump is pgman's archive (a directory) whatever it holds:
the header plain, everything else encrypted with the stock
[age](https://age-encryption.org) format, pg_dump's own output piped
through the encryptor, so no plaintext of it is written. The encryption
key is never the masking key. `pgman restore` finds the key, checks
every file's checksum, decrypts what pg_restore reads to a private file
in pgman's cache (removed when the restore ends, and said), and streams
the rows through the decryptor. An encrypted dump is pg_dump's custom
format; `--format` is refused. An encrypted raw dump is an archive like a
masked one, `<label>-latest.pgman-dump` its link, where an unencrypted
one was `<label>-latest.dump`.

- **What it protects.** The files, from anyone who reads them without
  the key: a copied laptop disk, a dump left in a shared folder. Not
  forgery: the age format encrypts but doesn't sign, so someone who
  could read an archive's public key (in its plain header) could build
  another that restores. The checksums and the header check catch
  damage and edits, not a forger. Restore what you or pgman took; an
  agent restores only copies this machine's journal knows.
- **A restore opens the key before it asks.** The decrypted copy is made
  (and a KMS key used, a CloudTrail line) while pgman reads the archive
  to plan the restore, before the confirmation; declining removes the
  copy. A restore that is killed leaves it, and the next encrypted
  restore or `pgman copies` removes it.
- **The AWS CLI's own history.** With `cli_history = enabled` in your
  AWS config, the CLI records each call's response, a KMS unwrap's
  included: leave it off on a machine that restores encrypted dumps.

A protected target that isn't an environment in your file (a connection
named for production, a raw copy restored on your machine) has nowhere
to say a key: it is dumped masked, unencrypted, and the result says so.

## Masked dumps

(For a client's DPO, [privacy.md](privacy.md) says the same with the
layers around it.)

`pgman dump production` (a protected environment), or `pgman dump
staging --masked`, takes a copy with what looks personal replaced as it
is read: the shape of the data, its volumes and its odd rows, without
the people in it. No rules file is needed for the first one.

- **What is masked.** Each column is judged by its name (whole words: an
  `age` column, not `stage`) and its type, from the catalog alone. A
  camelCase name Postgres has folded to lower case is pulled back into
  its words: `customer_dateofbirth` is a date of birth,
  `payee_banksortcode` a sort code.

  | Column | Becomes |
  | --- | --- |
  | email, login | a unique fake, `firstname.lastname.<hash>@example.test` (shortened to fit) |
  | first, last, full name (a bare `name` on a people's table) | a fake name |
  | phone, mobile | the same shape with other digits; a UK number in Ofcom's drama ranges (a value with letters in it, a bare number) |
  | postcode | its district (`SW1A 1AA` → `SW1A`) |
  | date of birth | its year, still a date |
  | IP address | an address in a documentation range (IPv6's, where the column must stay unique) |
  | password | the test password `pgman-test`, hashed as the value was (bcrypt, Spring's `{bcrypt}` and `{noop}`) |
  | someone's id elsewhere (`stripe_customer_id`); a hash of a card, an account, a user or anything above (`card_hash`) | a keyed hash |
  | secrets, tokens, sessions; special-category data (health, ethnicity, religion, gender…); identifiers and pay; addresses; free text by name (`notes`, `description`, …); a key-value table's value (`user_attribute.value`) and a bag of data (`metadata`); `text`, `json`, `bytea` and types pgman doesn't know | NULL |
  | everything else | kept |

  An array of any of these is NULLed. Where NULL can't be stored it is
  the type's empty value (`''`, `{}`, `false`, an enum's first label),
  or a hash where the column must stay unique or a reference to it
  can't be NULL. A column that references another takes its rule, so
  joins still join, unless its name says what it points at is personal:
  a family detail or a birth (`country_of_birth`, `spouse_id`, into a
  lookup or at another person), or a special category into a lookup
  named for it that references no other table but for who made a row
  and whose tenant it is (`gender_id` into `genders`). It is NULLed, and where it can't be NULL
  the plan asks the rules file to decide. Elsewhere a rules-file `null`
  on a key that can be NULL stays NULL; every column joined that way fits the shortest of
  them, and is unique if one of them is (a unique name gets a tag, kept
  when it is shortened). Migration history is kept (Flyway, Liquibase,
  Rails, Django, Alembic, Knex), and so are Odoo's models, views and
  menus (not its attachments, settings or mail servers); Spring
  Session, Django session, Keycloak session and OAuth token tables are
  dumped empty, an Envers
  `_aud` table is masked as its base table is. Large objects are left
  out. The words are English, and the identifiers British (NI number,
  NHS number, sort code): name your own in `[classify]`. A key-value
  table that holds no one's details (`property_features.value`) is kept
  by a rule on that table, with its reason.
- **The summary names every masked column**, by rule, every NULLed one,
  and every one the rules file kept, so nothing is lost or kept without
  saying; a copy with nothing masked says that too.
- **The key.** Values are replaced by a keyed hash, with a key made for
  this copy and thrown away: within the copy the same email always
  becomes the same fake (joins hold), and nothing outside it can be
  matched against it. The key never reaches the server, and a NULLed
  column's values never leave it.
- **One snapshot.** The catalog, pg_dump's archive of the schema (with no
  rows and no comments), every sequence's value and each table's rows
  are read in one repeatable-read snapshot, with no statement timeout,
  and row security off (a table you may only see part of fails rather
  than being dumped in part). It works on a standby, where a sequence
  reads up to 32 ahead of the primary's (the WAL logs them in batches):
  a restored copy's next ids skip a few, as after a crash.
- **TimescaleDB.** A database with hypertables isn't masked yet: the
  copy would come back with plain tables, without the rows of compressed
  chunks, so the plan stops and names them. `--schema-only` copies the
  shape.
- **The archive** is a directory, `production-ledger-<time>.pgman-dump`:
  a header, a manifest with every file's checksum, the schema, and each
  table's masked rows. Only `pgman restore` reads it: checksums first,
  then the tables, the rows, the sequences, and last the keys and
  indexes, so foreign keys are checked on the masked rows. pg_restore's
  errors have the row's values taken out, `--verbose` too. After `--`
  only options that leave things out are taken (`--exclude-table`,
  `--exclude-schema`, `--exclude-table-data`, and their
  `-and-children` forms), and what they leave out is left out of the
  rows and sequences as well as the schema. It carries a `.gitignore`,
  so a dump in a work tree isn't committed.
- **Where it came from.** A restored copy says so: a `pgman.provenance`
  table in its own schema (out of the application's sight; a Flyway
  clean of `public` leaves it), and the database's comment.

### The rules file

Where your team differs from the defaults goes in
`.pgman/masking/<database>.toml`, committed beside the schema and found
from the current directory (or `--masking FILE`):

```toml
version = 1
large_objects = "drop"            # or "keep"

[classify]
personal = ["handle"]             # more words that mean personal
not_personal = ["memo"]           # words that don't, here
reason = "memo holds support codes"

[tables.customers]                # public.customers
notes = { rule = "keep", reason = "reviewed: no personal data" }
contact = "email"                 # a varchar(255) the defaults couldn't tell
signup_on = { rule = "date.shift", days = 90 }   # a row's dates move together

[tables."audit.events"]
rows = "drop"
```

Rules: `keep`, `null`, `fixed` (with `value`), `password`, `hash`,
`email`, `name`, `first_name`, `last_name`, `phone`, `ip`, `postcode`,
`year`, `date.shift` (with `days`, keyed by the row's primary key); `"*"`
for every column a table's block doesn't name. A partitioned or parent
table's block reaches its partitions and children (theirs win where
they have one), and a base table's reaches its `_aud` table. Keeping
what the defaults would mask needs a `reason`. What can't be stored is
refused before anything is read: a lossy rule on a unique column, a
unique column too short to keep masked values apart, a fixed value too
long, a partition key moved, a `NOT NULL` type with no empty value, a
transformer on an array, and a masked value that a validated `CHECK`
constraint may refuse (the empty value standing in for `NULL`, a hash, a
year: pgman can't evaluate the constraint, so it names it, and a fixed
value that passes, or keep, settles it). The realistic fakes are left to
pass, and so is what passes for certain: anything under an upper bound
on its length or cardinality, and `{}` where a JSON object is asked
for. A bound on a text column's length is taken as its length, as
`varchar(n)` is.

- `pgman masking show <target>` lists every column's rule and why,
  NULLed ones first, each with the line that keeps it.
- `pgman masking check <target> [--strict]` exits 1 when the plan can't
  go as it is; `--strict` also wants every column the defaults mask
  decided in the file. It reads the catalog alone, so CI can run it
  against an empty migrated database.
- **A new or changed rules file is confirmed by the operator.** The
  first masked dump with it shows what it keeps that the defaults would
  mask, and every other rule it sets, and asks. A `postcode`, `year` or
  `date.shift` counts as keeping part of the value. A kept column also
  keeps the columns a foreign key joins to it, or the join would break;
  `pgman masking show` and the dump's summary list them. Without a
  terminal (CI, a script, an agent's shell) one that keeps something is
  refused until it has been confirmed,
  unless the environment is `unattended`. An agent's dump (MCP) uses it
  only when it is committed, as it is; when it is new or changed since
  the last confirmation, the dump's elicitation shows the file's commit
  and sha256, every column it keeps that the defaults would mask (with
  its reason, or the part it keeps) and every other rule it sets, and the
  operator confirms by typing the database's name. The agent can't
  confirm it: no tool argument does. A decline records nothing and is
  final for that database while the server runs. Either way the
  confirmation is recorded in `~/.local/share/pgman/masking.confirmed`
  with when and how and what the file kept, and in the journal (a
  `rules` event: the file, its sha256, `cli` or `mcp`). A later edit to
  the file is asked about again, and the question starts with what
  changed since: what it now also keeps, and what it no longer keeps.
  A confirmation is for that file: the same rules under another
  database's name are asked about again.

## Where dumps go

With no FILE, a dump goes to pgman's dump directory,
`~/.local/share/pgman/dumps`, readable by you alone. A raw dump of a
protected target is refused in a synced folder (iCloud Drive, with
Desktop and Documents when iCloud holds them, Dropbox, OneDrive, Google
Drive, Nextcloud); anything else written there says it leaves the
machine. Every dump, from the command line or an agent, is excluded from
Time Machine, and a protected one says so when FileVault is off.

A dump of a database pgman restored from a raw copy of a protected
environment is a dump of that environment: masked by default, raw only
as the original allows.

## `pgman copies`

```
pgman copies [list] [--all]
pgman copies show <copy>
pgman copies rm <copy> [--yes] [--terminate]
pgman copies prune [--yes] [--terminate]
pgman copies report [--since YYYY-MM-DD] [--format text|markdown|json]
```

Every dump pgman takes goes in a journal on this machine
(`~/.local/share/pgman/journal.jsonl`, readable by you alone): when, of
what, raw or schema, from a protected target or not, why, the file and
its size, when it expires, from the command line, unattended or MCP; for
a masked copy, which rules masked it (the rules file's sha256, or the
defaults) and whether you had confirmed that file; and each restore of
it, and its deletion. No data, no connection details, no
secrets.

- `pgman copies` lists the copies still on disk — their id, age, size,
  expiry (`EXPIRED` once past it) and ticket — and the dump files in the
  current directory and pgman's dump directory that the journal doesn't
  know (an older pgman's, or pg_dump's by hand).
- `pgman copies show <copy>` gives one in full, with where it was
  restored and, for a masked copy, the rules that masked it. A copy is named by the start of its id, or by its file (its
  `-latest` link too).
- `pgman copies rm <copy>` deletes the file (asking first, `[y/N]`,
  unless `--yes`), records the deletion, and points the `-latest` link at the
  newest copy left, or removes it. A link where the dump was is never
  followed. A copy already deleted by hand is recorded as gone. It also
  drops each database pgman restored from it — only one on this machine,
  not protected, whose comment names this copy, so one made since under
  the same name is kept and said so (unless someone gave it that comment
  too); sessions on it need `--terminate`. A database restored through a
  URL with a password in it is kept, and said so: pgman keeps no
  passwords, so restore through a `connections.toml` entry with
  `password_env` for `copies rm` to reach it again.
- The TUI's footer shows `EXPIRED ×N` while N copies are past their
  expiry with a file or a restored database left (counted at launch).
- `pgman copies prune` does `rm` for every copy past its expiry that
  still has a file or a restored database, oldest first, asking about
  each in turn (unless `--yes`). A copy you say no to, or one whose
  database has sessions, is kept and the rest go on.
- `pgman copies report` is the whole account, oldest first: what was
  taken, why, where it was restored, and when it was deleted. `--format
  markdown` pastes into a ticket; `--format json` is for a script.


### The journal in CloudWatch

The journal on your machine is your own record. For a client's
environment you can also send each event to a CloudWatch Logs group in
its AWS account, where the client keeps it:

```toml
[[environments]]
name = "production"
journal = { group = "/pgman/dumps" }
# region and profile default to an rds source's own; otherwise name them:
# journal = { group = "/pgman/dumps", region = "eu-west-2", profile = "prod" }
```

After each dump, restore and deletion of that environment's copies,
pgman sends what is new with your `aws` CLI: one log stream per machine
(a random id, not its name), each event as JSON with `by` set to the IAM
identity that sent it. What leaves your machine is less than the local
line: the dump file's name without its path (which holds your user
name), no server address, no data and no secrets. When the source names
an `account`, the credentials must be for it, or nothing is sent.

A send that fails (expired SSO, no permission) never fails the dump:
the result says how many events are waiting and why, and the next `pgman
dump` or `pgman copies` sends them. Each event is sent once
(`journal.sent`, beside the journal, records which). Events more than
13 days old when the group is first set aren't sent: CloudWatch refuses
them.

Developers need only this, on the group:

```json
{
  "Effect": "Allow",
  "Action": ["logs:CreateLogStream", "logs:DescribeLogStreams", "logs:PutLogEvents"],
  "Resource": "arn:aws:logs:*:123456789012:log-group:/pgman/dumps:*"
}
```

No `logs:Delete*` and no `logs:PutRetentionPolicy`: what reaches the
group can't be removed by whoever sent it. The group's retention (a year
or two is usual) and who may read it are the client's settings.

## A local copy, end to end

```sh
pgman dump production --ticket APP-101
pgman restore ~/.local/share/pgman/dumps/production-ledger-latest.pgman-dump local --as ledger_prod --clean --terminate
pgman copies rm production-ledger-latest.pgman-dump   # the file and ledger_prod, when you're done
```

The second command, run again tomorrow, replaces yesterday's copy.

## From a coding agent

`pgman mcp serve` has `dump` and `restore` tools that do the same, each
only after you confirm the call in your MCP client, giving the reason
when the environment asks for one (the agent's suggestion is filled
in; the one recorded is what you send). A protected environment is dumped masked (or schema
only) over MCP, with your committed, confirmed rules: its raw copy is
yours to take, at a terminal. And every MCP tool refuses a database
restored from a raw dump of a protected environment. `restore` takes
only a dump this machine's pgman took, masked or not (never a raw copy
of a protected environment), known by its content: a single-file dump
by the sha256 the journal recorded, a masked or encrypted archive by
its id and its manifest, which holds every file's sha256. A dump from
elsewhere, one changed since it was taken (in place, or an archive
whose manifest was rewritten), and one taken before pgman 0.5.3
recorded a dump's sha256 are refused: restore those at a terminal.
What pg_restore runs is a private copy in pgman's cache, taken and
checked before you're asked and removed afterwards, so a file the
agent changes while you read the question changes nothing. An agent can refresh
its own local copy (`restore` with `as`) without ever holding the
environment's credentials. Its files stay in the server's working
directory, and `restore` has no `--allow-remote`. See [mcp.md](mcp.md).

An agent refreshing its own copy asks you each time unless you say
otherwise: `restore_confirm = "clean_only"` on a connection in
`connections.toml` or an environment in `environments.toml` lets MCP's
`restore` create a new database there without asking (`create`, no
`clean`, nothing of that name on the server). A restore with `clean`,
into a database that exists, or anywhere protected or off this machine
is still asked about, whatever the setting says. The result says it ran
unasked, and the journal records the restore as ever. Only your own
files can set it; an environment's setting wins over its connection's.

```toml
[[connections]]
name = "local"
url = "postgres://me@localhost:5432/postgres"
restore_confirm = "clean_only"   # or "always", the default
```
