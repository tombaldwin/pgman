//! Per-database safety guard rails for statements run from the editor.
//!
//! pgman connects to production databases. Every statement the user runs is
//! classified (`classify`) and checked against a per-database `SafetyProfile`
//! (`evaluate`), which decides whether to allow it, confirm it, block it, and
//! whether to wrap it in a rollback-able transaction.
//!
//! `classify` is pure and heuristic — it strips comments and inspects the
//! leading keyword. On ambiguous input (CTEs, `EXPLAIN ANALYZE`) it over-guards
//! by design: a false "this is dangerous" only costs a keypress, a false "this
//! is safe" costs production data.
//!
//! `has_where` counts only a `WHERE` outside every parenthesis, so a `DELETE`
//! whose only `WHERE` sits in a subquery is the unqualified delete it is. One
//! known imprecision remains: behind a CTE (`WITH … DELETE …`) the check is
//! still whole-statement, because the CTE's own DML sits in parentheses too.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// What kind of statement a piece of SQL is — the classification the guards
/// key off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    Select,
    Insert,
    Update {
        has_where: bool,
    },
    Delete {
        has_where: bool,
    },
    Truncate,
    Drop,
    /// `ALTER` / `CREATE` / `GRANT` / `VACUUM` / other DDL & maintenance.
    AlterDdl,
    /// Anything unrecognised — treated as a write, cautiously.
    Other,
}

impl StatementKind {
    /// Anything that is not a plain `SELECT`. Unknown statements count as writes.
    /// The auto-tx wrap (see [`evaluate`]) keys off this, so every write —
    /// DML, DDL, and `Other` (e.g. MERGE) — gets a rollback-able transaction.
    pub fn is_write(self) -> bool {
        !matches!(self, StatementKind::Select)
    }

    /// An operator-facing phrase for this classification — what the confirm
    /// modal shows in place of the enum's `Debug` form. Never contains `{`
    /// or `}`; see `describe_never_leaks_debug_braces` in the tests below.
    pub fn describe(&self) -> String {
        match self {
            StatementKind::Select => "SELECT".to_string(),
            StatementKind::Insert => "INSERT".to_string(),
            StatementKind::Update { has_where: true } => "UPDATE with WHERE".to_string(),
            StatementKind::Update { has_where: false } => "UPDATE without WHERE".to_string(),
            StatementKind::Delete { has_where: true } => "DELETE with WHERE".to_string(),
            StatementKind::Delete { has_where: false } => "DELETE without WHERE".to_string(),
            StatementKind::Truncate => "TRUNCATE".to_string(),
            StatementKind::Drop => "DROP".to_string(),
            StatementKind::AlterDdl => "ALTER / DDL".to_string(),
            StatementKind::Other => "other statement".to_string(),
        }
    }
}

/// Action a guard rail takes for a statement category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Guard {
    /// Run without prompting.
    Allow,
    /// Require an explicit confirmation keypress first.
    Confirm,
    /// Refuse to run.
    Block,
}

/// Guard rails per statement category. Configurable per database in
/// `~/.config/pgman/safety.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Guards {
    pub insert: Guard,
    pub update: Guard,
    /// An `UPDATE` with no `WHERE` clause — touches every row.
    pub update_without_where: Guard,
    pub delete: Guard,
    /// A `DELETE` with no `WHERE` clause — empties the table.
    pub delete_without_where: Guard,
    pub truncate: Guard,
    pub drop: Guard,
    pub ddl: Guard,
    pub other: Guard,
}

impl Default for Guards {
    fn default() -> Self {
        use Guard::*;
        Self {
            insert: Confirm,
            update: Confirm,
            update_without_where: Block,
            delete: Confirm,
            delete_without_where: Block,
            truncate: Confirm,
            drop: Block,
            ddl: Confirm,
            other: Confirm,
        }
    }
}

/// Safety settings for one database (or the default for unlisted databases).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyProfile {
    /// Open the connection with `default_transaction_read_only = on`.
    pub read_only: bool,
    /// Session `statement_timeout`, in milliseconds. `0` disables it.
    pub statement_timeout_ms: u64,
    /// Wrap writes in an explicit transaction and prompt commit/rollback.
    pub auto_tx: bool,
    pub guards: Guards,
    /// Row-count threshold above which a SELECT triggers a pre-flight
    /// `EXPLAIN` cost preview + Confirm prompt before running. `0`
    /// disables the check entirely. Default: disabled — the value is
    /// opt-in per profile so existing setups don't change UX.
    pub cost_preview_threshold_rows: u64,
    /// Which table-clean strategy the DBUnit apply script
    /// (`Ctrl-D`) uses for this database. `truncate` (default,
    /// fast, needs the privilege) or `delete_from` (works without
    /// TRUNCATE privilege, respects triggers).
    pub clean_mode: crate::dbunit::CleanMode,
}

impl Default for SafetyProfile {
    fn default() -> Self {
        Self {
            read_only: true,
            statement_timeout_ms: 30_000,
            auto_tx: true,
            guards: Guards::default(),
            cost_preview_threshold_rows: 0,
            clean_mode: crate::dbunit::CleanMode::Truncate,
        }
    }
}

/// Top-level safety config: a default profile plus per-database overrides,
/// keyed by `DATABASE`, `ENV/DATABASE` or `ENV/SERVER/DATABASE` — the
/// target syntax `pgman apply` takes. A bare name applies on every
/// server; a qualified key only where the session is placed in that
/// environment ([`SafetyConfig::scoped`]), and wins over the bare one.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyConfig {
    pub default: SafetyProfile,
    pub databases: HashMap<String, SafetyProfile>,
    /// The environment (and server) the session is on, when pgman knows
    /// it: qualified keys are matched against it. Never read from or
    /// written to a file.
    #[serde(skip)]
    pub scope: Option<Scope>,
    /// Where `read_only` came from once a project's `[safety]` block
    /// was merged in (`project::merge_safety`): per database the merge
    /// touched, and for `[default]` when the project set one. Empty
    /// without a project. Never read from or written to a file.
    #[serde(skip)]
    pub read_only_origins: HashMap<String, ReadOnlyOrigin>,
    #[serde(skip)]
    pub default_read_only_origin: Option<ReadOnlyOrigin>,
}

/// Where a session is, for matching qualified `[databases.*]` keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope {
    pub environment: String,
    pub server: Option<String>,
}

/// Which file made a database read-only, so a refusal names the file
/// and section to change: the personal `safety.toml` (or the built-in
/// default without one), the project's `.pgman/pgman.toml`, or both.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadOnlyOrigin {
    /// The personal side has `read_only` on for the database.
    pub personal: bool,
    /// ... from the database's own `[databases.<db>]` entry, not
    /// `[default]`.
    pub personal_own_entry: bool,
    /// The project block that has `read_only` on — `[safety.default]`
    /// or `[safety.databases.<db>]` — when one does.
    pub project: Option<String>,
}

impl SafetyConfig {
    /// This config placed in `environment` (on `server`, when known), so
    /// `ENV/DATABASE` and `ENV/SERVER/DATABASE` keys for it apply.
    /// Replaces any earlier scope. Pure.
    pub fn scoped(&self, environment: &str, server: Option<&str>) -> SafetyConfig {
        SafetyConfig {
            scope: Some(Scope {
                environment: environment.to_string(),
                server: server.map(str::to_string),
            }),
            ..self.clone()
        }
    }

    /// This config placed nowhere: bare keys only. Pure.
    pub fn unscoped(&self) -> SafetyConfig {
        SafetyConfig {
            scope: None,
            ..self.clone()
        }
    }

    /// The `[databases.*]` key that holds `db`'s entry here, most
    /// specific first: `ENV/SERVER/DATABASE`, `ENV/DATABASE`, then the
    /// bare name. `None` when the database has no entry and `[default]`
    /// applies. Pure.
    pub fn entry_key(&self, db: &str) -> Option<String> {
        let mut keys = Vec::new();
        if let Some(scope) = &self.scope {
            if let Some(server) = &scope.server {
                keys.push(format!("{}/{server}/{db}", scope.environment));
            }
            keys.push(format!("{}/{db}", scope.environment));
        }
        keys.push(db.to_string());
        keys.into_iter().find(|k| self.databases.contains_key(k))
    }

    /// The profile for `db`, falling back to `default` when the database has no
    /// entry ([`SafetyConfig::entry_key`]).
    pub fn profile_for(&self, db: &str) -> &SafetyProfile {
        self.entry_key(db)
            .and_then(|k| self.databases.get(&k))
            .unwrap_or(&self.default)
    }

    /// `[databases.*]` keys that can never match: more than
    /// `ENV/SERVER/DATABASE`, or an empty part (`"demo/"`). Sorted. Pure.
    pub fn unmatchable_keys(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = self
            .databases
            .keys()
            .map(String::as_str)
            .filter(|k| parse_key(k).is_none())
            .collect();
        keys.sort_unstable();
        keys
    }

    /// What [`SafetyConfig::unmatchable_keys`] finds, said once. Pure.
    pub fn unmatchable_warning(&self) -> Option<String> {
        let keys = self.unmatchable_keys();
        (!keys.is_empty()).then(|| {
            format!(
                "safety.toml: {} match nothing — a [databases.*] key is DATABASE, \
                 ENV/DATABASE or ENV/SERVER/DATABASE (e.g. [databases.\"demo/ledger\"])",
                keys.iter()
                    .map(|k| format!("[databases.\"{k}\"]"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    }

    /// Where `db`'s `read_only` came from. Without a project merge
    /// everything is the personal side's: its own entry when it has
    /// one, else `[default]`. Pure.
    pub fn read_only_origin(&self, db: &str) -> ReadOnlyOrigin {
        match self.entry_key(db) {
            Some(key) => self.read_only_origin_of_key(&key),
            None => self
                .read_only_origins
                .get(db)
                .cloned()
                .unwrap_or_else(|| self.read_only_origin_of_default()),
        }
    }

    /// The key that makes `db` writable here with the least reach: its
    /// own qualified entry when it has one; else `ENV/DATABASE` when the
    /// session is placed in an environment; else the bare name. Pure.
    pub fn narrowest_key(&self, db: &str) -> String {
        match (self.entry_key(db), &self.scope) {
            (Some(own), _) if own.contains('/') => own,
            (_, Some(scope)) => format!("{}/{db}", scope.environment),
            _ => db.to_string(),
        }
    }

    /// [`SafetyConfig::read_only_origin`] for the entry `key`, which
    /// exists. Pure.
    pub fn read_only_origin_of_key(&self, key: &str) -> ReadOnlyOrigin {
        if let Some(origin) = self.read_only_origins.get(key) {
            return origin.clone();
        }
        ReadOnlyOrigin {
            personal: self.databases.get(key).is_some_and(|p| p.read_only),
            personal_own_entry: true,
            project: None,
        }
    }

    /// Where `[default]`'s `read_only` came from. Pure.
    pub fn read_only_origin_of_default(&self) -> ReadOnlyOrigin {
        self.default_read_only_origin
            .clone()
            .unwrap_or(ReadOnlyOrigin {
                personal: self.default.read_only,
                personal_own_entry: false,
                project: None,
            })
    }

    /// The operator's personal `safety.toml` under `util::config_dir()`.
    /// A missing file is the built-in defaults with no complaint; a file
    /// that doesn't parse is ALSO the defaults — which are read-only, so
    /// this fails closed — and the parse error comes back alongside so a
    /// caller can say why the operator's settings aren't in force.
    pub fn load_personal() -> (SafetyConfig, Option<String>) {
        let path = crate::util::config_file("safety.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse_personal(&text),
            Err(_) => (SafetyConfig::default(), None),
        }
    }

    /// The pure half of [`SafetyConfig::load_personal`].
    pub fn parse_personal(text: &str) -> (SafetyConfig, Option<String>) {
        match toml::from_str::<SafetyConfig>(text) {
            Ok(cfg) => {
                let warning = cfg.unmatchable_warning();
                (cfg, warning)
            }
            Err(e) => (
                SafetyConfig::default(),
                Some(format!("safety.toml parse error ({e}); using defaults")),
            ),
        }
    }
}

/// A `[databases.*]` key as (environment, server, database): `ledger`,
/// `demo/ledger` or `demo/demo-b/ledger`. `None` for one that can never
/// match: more parts, or an empty one. Pure.
pub fn parse_key(key: &str) -> Option<(Option<&str>, Option<&str>, &str)> {
    let parts: Vec<&str> = key.split('/').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    match parts[..] {
        [db] => Some((None, None, db)),
        [env, db] => Some((Some(env), None, db)),
        [env, server, db] => Some((Some(env), Some(server), db)),
        _ => None,
    }
}

/// Whether the entry `key` applies everywhere `wider` does, or more
/// narrowly: the same database, and the same environment and server
/// where `wider` names them. Pure.
pub fn key_within(key: &str, wider: &str) -> bool {
    match (parse_key(key), parse_key(wider)) {
        (Some((env, server, db)), Some((w_env, w_server, w_db))) => {
            db == w_db
                && w_env.is_none_or(|w| env == Some(w))
                && w_server.is_none_or(|w| server == Some(w))
        }
        _ => false,
    }
}

/// The TOML table header for the `[databases.*]` entry `key`:
/// `[databases.ledger]`, `[databases."demo/ledger"]`. Pure.
pub fn databases_table(key: &str) -> String {
    if key
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        format!("[databases.{key}]")
    } else {
        format!(
            "[databases.\"{}\"]",
            key.replace('\\', "\\\\").replace('"', "\\\"")
        )
    }
}

/// The file `--init-config` writes to `~/.config/pgman/safety.toml`
/// (`util::config_file("safety.toml")`) when none exists yet — every
/// field spelled out and commented with its built-in default, so a
/// first-time user has something to edit rather than a blank page.
/// Parsing this must produce exactly `SafetyConfig::default()`; see
/// `main.rs`'s `default_safety_toml_round_trips_to_the_real_default`
/// test.
pub const DEFAULT_SAFETY_TOML: &str = r#"# pgman's personal safety config — see docs/configuration.md
#
# [default] is the profile for any database with no entry of its own.
# Every field below shows its built-in default — delete or edit only
# the ones you want to change; anything left out falls back to this
# same default.

[default]
# Open the connection with `default_transaction_read_only = on`. A
# write attempted on a read-only session is rejected by Postgres
# itself, on top of the client-side guards below.
read_only = true

# Session `statement_timeout`, in milliseconds. 0 disables it.
statement_timeout_ms = 30000

# Wrap writes (anything that isn't a plain SELECT) in an explicit
# transaction and leave it open on success — pgman then prompts
# commit (y) / rollback (n / Esc) before you can run anything else.
auto_tx = true

# Row-count threshold above which a SELECT triggers a pre-flight
# EXPLAIN cost preview + confirm prompt. 0 disables the check
# (default) — opt-in per profile.
cost_preview_threshold_rows = 0

# Which strategy `\fixture` apply (Ctrl-D) uses to empty a table
# before inserting: "truncate" (fast, needs TRUNCATE privilege) or
# "delete_from" (slower, works without it, respects triggers).
clean_mode = "truncate"

# Per-statement-category guard: "allow" | "confirm" | "block".
[default.guards]
insert = "confirm"
update = "confirm"
update_without_where = "block"   # UPDATE with no WHERE — touches every row
delete = "confirm"
delete_without_where = "block"   # DELETE with no WHERE — empties the table
truncate = "confirm"
drop = "block"
ddl = "confirm"                  # ALTER / CREATE / GRANT / VACUUM / …
other = "confirm"                # anything unrecognised (e.g. MERGE)

# Per-database override. A field left out takes the built-in default
# shown above, not your edits to [default]. Uncomment and edit to
# tighten a specific database, e.g.:
#
# [databases.production]
# read_only = true
# statement_timeout_ms = 5000
#
# [databases.production.guards]
# truncate = "block"
#
# A bare name applies on every server. ENV/DATABASE or
# ENV/SERVER/DATABASE (environments.toml's names) applies in that
# environment alone, and wins there over the bare name:
#
# [databases."demo/ledger"]
# read_only = false
"#;

/// The outcome of checking one statement against a database's profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub kind: StatementKind,
    pub guard: Guard,
    /// Run inside an explicit transaction the user can roll back.
    pub wrap_in_tx: bool,
    /// The connection is read-only; the server will reject this write outright.
    pub blocked_by_read_only: bool,
    /// The statement would turn the session's read-only property OFF. Forces
    /// `guard` to `Block` and carries its own message
    /// ([`READ_ONLY_ESCAPE_REFUSAL`]) — the category guard is not the reason.
    pub read_only_escape: bool,
    /// A read-only profile, and the statement calls a server-control
    /// function ([`calls_server_control`]): something Postgres's own
    /// read-only mode lets through. Forces `guard` to `Block` with its own
    /// message ([`SERVER_CONTROL_REFUSAL`]).
    pub server_control: bool,
}

/// Classify a single SQL statement. Pure and heuristic — see the module docs.
pub fn classify(sql: &str) -> StatementKind {
    let stripped = strip_sql_comments(sql);
    let trimmed = stripped.trim_start();
    let first: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_lowercase();
    // Keywords are only keywords in code. `UPDATE t SET note = 'where'` has no
    // WHERE clause, and reading one there would downgrade the guard from
    // `update_without_where` (Block) to `update` (Confirm). Nor is a WHERE
    // in a subquery the statement's own: `DELETE FROM t USING (SELECT … WHERE
    // …) s` deletes every row of `t`.
    let has_where = word_present_at_top_level(&stripped, "where");

    let kind = match first.as_str() {
        "select" | "table" | "values" | "show" => StatementKind::Select,
        "insert" => StatementKind::Insert,
        "update" => StatementKind::Update { has_where },
        "delete" => StatementKind::Delete { has_where },
        "truncate" => StatementKind::Truncate,
        "drop" => StatementKind::Drop,
        "alter" | "create" | "comment" | "grant" | "revoke" | "reindex" | "vacuum" | "analyze"
        | "analyse" | "cluster" | "refresh" => StatementKind::AlterDdl,
        // MERGE (PG15+) can INSERT / UPDATE / DELETE. We have no dedicated
        // kind for it, so it maps to `Other` — which `is_write()` reports as
        // a write and which guards as `Confirm` by default. Listed explicitly
        // (rather than falling through `_`) so a reader sees it's intentional
        // and the regression test pins it as a write.
        "merge" => StatementKind::Other,
        // `DO` and `CALL` run procedural code. A plpgsql body is a
        // dollar-quoted string to this classifier, so whatever it does is
        // invisible here: `Other` (Confirm by default) — and, while the
        // profile is read-only, a refusal in its own right (see
        // `attempts_read_only_escape`).
        "do" | "call" => StatementKind::Other,
        // `EXPLAIN ANALYZE <dml>` *executes* the DML — classify the inner
        // statement, not the EXPLAIN wrapper.
        "explain" => explained(trimmed).map_or(StatementKind::Other, classify),
        // A CTE can front any DML. Over-guard: if the body mentions a
        // destructive verb, treat the whole statement as that verb.
        "with" => classify_cte(&stripped, word_present_in_code(&stripped, "where")),
        "" => StatementKind::Other,
        _ => StatementKind::Other,
    };

    // Two things that look like a read but aren't. Both can only *raise* the
    // classification off `Select`, never lower anything.
    if matches!(kind, StatementKind::Select) {
        // `SELECT … INTO newtable …` creates a table and fills it. It is a
        // write, and `Allow`ing it because the statement starts `SELECT` is
        // exactly the mistake this guard exists to prevent.
        if word_present_in_code(&stripped, "into") {
            return StatementKind::Other;
        }
        // A `SELECT` whose payload is a side effect: killing sessions,
        // reloading config, reading or writing server-side files, steering
        // replication or WAL.
        if mentions_destructive_function(&stripped) || calls_server_control(&stripped) {
            return StatementKind::Other;
        }
        // A unicode-escaped name could be any function: unreadable here.
        if has_unicode_escape(&stripped) {
            return StatementKind::Other;
        }
    }
    kind
}

/// Every word a Postgres statement can start with — the first keyword of
/// each command in the SQL Commands reference (`ABORT` … `WITH`), as the
/// grammar's top-level `stmt` rule accepts them. Lower-case, sorted.
pub const STATEMENT_KEYWORDS: &[&str] = &[
    "abort",
    "alter",
    "analyse",
    "analyze",
    "begin",
    "call",
    "checkpoint",
    "close",
    "cluster",
    "comment",
    "commit",
    "copy",
    "create",
    "deallocate",
    "declare",
    "delete",
    "discard",
    "do",
    "drop",
    "end",
    "execute",
    "explain",
    "fetch",
    "grant",
    "import",
    "insert",
    "listen",
    "load",
    "lock",
    "merge",
    "move",
    "notify",
    "prepare",
    "reassign",
    "refresh",
    "reindex",
    "release",
    "reset",
    "revoke",
    "rollback",
    "savepoint",
    "security",
    "select",
    "set",
    "show",
    "start",
    "table",
    "truncate",
    "unlisten",
    "update",
    "vacuum",
    "values",
    "with",
];

/// The statement's leading word, as typed, when it is a word but not one
/// any Postgres statement starts with ([`STATEMENT_KEYWORDS`]) — `selec`
/// in `selec 1`. `None` for a recognised keyword, or a statement that
/// doesn't open with a word (`(select 1)`, empty). Wording only: it never
/// changes [`classify`], so an unrecognised statement stays guarded. Pure.
pub fn unrecognised_statement_word(sql: &str) -> Option<String> {
    let stripped = strip_sql_comments(sql);
    let word: String = stripped
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    let known = word.is_empty()
        || STATEMENT_KEYWORDS
            .binary_search(&word.to_ascii_lowercase().as_str())
            .is_ok();
    (!known).then_some(word)
}

/// `true` if `sql` has a `U&"…"` identifier or a `U&'…'` string. Postgres
/// decodes their escapes (`U&"pg_\0074erminate_backend"` is
/// `pg_terminate_backend`, `UESCAPE` picks another escape character) and
/// this classifier has no decoder, so what they name can't be read: like
/// an `E'…'` string with backslashes, opaque is not safe. Pure.
pub(crate) fn has_unicode_escape(sql: &str) -> bool {
    scan(sql).iter().any(|s| {
        matches!(s.kind, SpanKind::Ident | SpanKind::String)
            && s.start >= 2
            && sql.as_bytes()[s.start - 2..s.start].eq_ignore_ascii_case(b"u&")
    })
}

/// Server-side functions whose *call* is the destructive act, so a statement
/// carrying one is never a plain read however it starts. Short and explicit
/// rather than a pattern: a false positive here only costs a keypress, and an
/// unlisted function is no worse off than before.
const DESTRUCTIVE_FUNCTIONS: &[&str] = &[
    "pg_terminate_backend",
    "pg_cancel_backend",
    "pg_reload_conf",
    "lo_import",
    "lo_export",
    // The client-side large-object writers: any role with the privilege
    // can call these, and each creates, changes or deletes stored data.
    "lo_creat",
    "lo_create",
    "lo_from_bytea",
    "lo_put",
    "lowrite",
    "lo_truncate",
    "lo_truncate64",
    "lo_unlink",
    "pg_read_file",
    "pg_read_binary_file",
    "pg_ls_dir",
    // Built-ins that run a query given as text, through SPI: the name
    // they call is a string literal no check here reads, so they are
    // EXECUTE spelled as a function.
    "query_to_xml",
    "query_to_xmlschema",
    "query_to_xml_and_xmlschema",
    "cursor_to_xml",
    "cursor_to_xmlschema",
    "ts_stat",
    // tablefunc's: the same, the query their first argument.
    "crosstab",
    "crosstab2",
    "crosstab3",
    "crosstab4",
    "connectby",
    // dblink's, by name (a prefix would take a column `dblink_id`): a
    // connection of its own, writable whatever this session is, running
    // SQL text.
    "dblink",
    "dblink_exec",
    "dblink_connect",
    "dblink_connect_u",
    "dblink_disconnect",
    "dblink_open",
    "dblink_fetch",
    "dblink_close",
    "dblink_send_query",
    "dblink_get_result",
    "dblink_cancel_query",
    "dblink_get_connections",
    "dblink_is_busy",
    "dblink_error_message",
    "dblink_get_notify",
    // adminpack's file writers (`pg_file_settings` is a view to read).
    "pg_file_write",
    "pg_file_rename",
    "pg_file_unlink",
    "pg_file_sync",
];

/// `true` if `sql`'s code (not its string literals) calls one of
/// [`DESTRUCTIVE_FUNCTIONS`].
pub(crate) fn mentions_destructive_function(sql: &str) -> bool {
    let toks = code_tokens(sql);
    toks.iter()
        .any(|t| DESTRUCTIVE_FUNCTIONS.contains(&t.as_str()))
}

/// Server-control functions Postgres runs inside a read-only transaction:
/// they steer replication, WAL, backups and statistics rather than write
/// data, so `default_transaction_read_only` never stops them. On a replica
/// `pg_wal_replay_pause()` stops it applying WAL and `pg_promote()` makes it
/// a primary; `pg_drop_replication_slot()` loses a CDC consumer's place.
const SERVER_CONTROL_FUNCTIONS: &[&str] = &[
    "pg_promote",
    "pg_switch_wal",
    "pg_create_restore_point",
    "pg_backup_start",
    "pg_backup_stop",
    "pg_start_backup",
    "pg_stop_backup",
    "pg_logical_emit_message",
    "pg_rotate_logfile",
    "pg_log_backend_memory_contexts",
    "pg_stat_statements_reset",
    // The `get_` forms consume the slot, a CDC consumer's changes with
    // it; the `peek_` forms are the reads.
    "pg_logical_slot_get_changes",
    "pg_logical_slot_get_binary_changes",
    "pg_sync_replication_slots",
    // Not a family: `pg_replication_origin_status` is a view to read.
    "pg_replication_origin_create",
    "pg_replication_origin_drop",
    "pg_replication_origin_advance",
    "pg_replication_origin_session_setup",
    "pg_replication_origin_session_reset",
    "pg_replication_origin_xact_setup",
    "pg_replication_origin_xact_reset",
];

/// Name families of [`SERVER_CONTROL_FUNCTIONS`], so a function added in a
/// later Postgres is caught without a new entry: `(prefix, suffix)`.
const SERVER_CONTROL_FAMILIES: &[(&str, &str)] = &[
    // pg_wal_replay_pause / _resume
    ("pg_wal_replay_", ""),
    // pg_create_physical_/_logical_, pg_drop_, pg_copy_*_replication_slot
    ("pg_", "_replication_slot"),
    ("pg_replication_slot_", ""),
    // pg_stat_reset, pg_stat_reset_shared, _single_table_counters, …
    ("pg_stat_reset", ""),
];

/// `true` if `sql`'s code (not its string literals) calls a server-control
/// function. Pure.
pub fn calls_server_control(sql: &str) -> bool {
    code_tokens(sql).iter().any(|t| {
        // `pg_stat_get_replication_slot()` reads statistics.
        if t.starts_with("pg_stat_get_") {
            return false;
        }
        SERVER_CONTROL_FUNCTIONS.contains(&t.as_str())
            || SERVER_CONTROL_FAMILIES
                .iter()
                .any(|(pre, suf)| t.starts_with(pre) && t.ends_with(suf))
    })
}

/// The refusal for a server-control function under a read-only profile.
pub const SERVER_CONTROL_REFUSAL: &str = "blocked: this calls a server-control function \
     (replication, WAL, backup or statistics), which Postgres runs even in a read-only \
     session · set read_only = false for this database in safety.toml to allow it";

fn classify_cte(stripped: &str, has_where: bool) -> StatementKind {
    if word_present_in_code(stripped, "delete") {
        StatementKind::Delete { has_where }
    } else if word_present_in_code(stripped, "update") {
        StatementKind::Update { has_where }
    } else if word_present_in_code(stripped, "insert") {
        StatementKind::Insert
    } else {
        StatementKind::Select
    }
}

/// The message shown when a statement would turn the session's read-only
/// property off. Read-only is the profile's decision, not the script's.
pub const READ_ONLY_ESCAPE_REFUSAL: &str =
    "this session is read-only by safety.toml; the setting cannot be changed from inside it";

/// The session GUCs that carry the read-only floor: `transaction_read_only`
/// is the current transaction's, `default_transaction_read_only` every later
/// one's. `read_only = true` sets the latter at connect.
const READ_ONLY_GUCS: &[&str] = &["default_transaction_read_only", "transaction_read_only"];

/// `true` if `sql` would lift the read-only property the profile asked for —
/// or runs code that might, which this classifier cannot see into.
///
/// `read_only = true` is applied at connect as
/// `SET default_transaction_read_only = on`, and the docs claim a write on
/// such a session is "rejected by Postgres itself". That is true of writes —
/// and useless if the script can simply turn the setting off first. Postgres
/// does not reject *that*: `default_transaction_read_only` is a plain session
/// GUC any role may change. So the client has to.
///
/// Covers the ways back out: assigning the GUC anything but a truthy value,
/// `RESET`ting it (or `RESET ALL` / `DISCARD ALL`, which take it with them),
/// the `READ WRITE` transaction modes on `SET`/`BEGIN`/`START`, and
/// `set_config()` naming either GUC — from *any* statement, because
/// `SELECT set_config('default_transaction_read_only', 'off', false)` is
/// `SET` spelled as a read, and it was classified as one. A quoted
/// identifier names the GUC as surely as the bare form does
/// (`SET "transaction_read_only" = off`), so quoted identifiers are tokens
/// here. And `DO` / `CALL` run procedural code whose body is a dollar-quoted
/// string to this lexer: a `SET` inside it is invisible, so both count as an
/// attempt outright. Opaque is not the same as safe.
pub fn attempts_read_only_escape(sql: &str) -> bool {
    let stripped = strip_sql_comments(sql);
    // `SET U&"default_transaction_read_\006Fnly" = off`,
    // `SELECT U&"set_\0063onfig"(…)`: names this can't read.
    if set_config_names_read_only_guc(&stripped) || has_unicode_escape(&stripped) {
        return true;
    }
    let toks = code_tokens(&stripped);
    let Some(first) = toks.first().map(String::as_str) else {
        return false;
    };
    if matches!(first, "do" | "call") {
        return true;
    }
    if !matches!(first, "set" | "reset" | "begin" | "start" | "discard") {
        return false;
    }
    // `SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE`,
    // `SET TRANSACTION READ WRITE`, `BEGIN READ WRITE`,
    // `START TRANSACTION READ WRITE`.
    if toks.windows(2).any(|w| w[0] == "read" && w[1] == "write") {
        return true;
    }
    // `RESET ALL` / `DISCARD ALL` put every session GUC back to its default,
    // read-only included.
    if matches!(first, "reset" | "discard") && toks.get(1).map(String::as_str) == Some("all") {
        return true;
    }
    let Some(pos) = toks
        .iter()
        .position(|t| READ_ONLY_GUCS.contains(&t.as_str()))
    else {
        return false;
    };
    if first == "reset" {
        return true;
    }
    // `SET <guc> [=|TO] <value>` — the punctuation is not tokenised, so skip a
    // literal `TO` and look at what follows. Anything that isn't plainly
    // truthy counts as an escape: a value we can't read is not a value we can
    // vouch for.
    let mut value = toks.get(pos + 1).map(String::as_str);
    if value == Some("to") {
        value = toks.get(pos + 2).map(String::as_str);
    }
    !matches!(value, Some("on" | "true" | "1")) && !set_to_truthy_literal(&stripped)
}

/// `SET <guc> = 'on'` (or `TO 'true'`): the read-only GUC set to a quoted
/// truthy value and nothing after it, which keeps the floor. Pure.
fn set_to_truthy_literal(sql: &str) -> bool {
    let toks = call_tokens(sql);
    let Some(pos) = toks
        .iter()
        .position(|t| matches!(t, CallTok::Word(w) if READ_ONLY_GUCS.contains(&w.as_str())))
    else {
        return false;
    };
    let rest = match &toks[pos + 1..] {
        [CallTok::Opaque, rest @ ..] => rest,
        [CallTok::Word(to), rest @ ..] if to == "to" => rest,
        _ => return false,
    };
    matches!(rest, [CallTok::Literal(v)] if matches!(v.trim(), "on" | "true" | "1"))
}

/// `true` if `sql` is a transaction-control statement: `BEGIN`, `START
/// TRANSACTION`, `COMMIT`, `END`, `ROLLBACK`, `ABORT`, `PREPARE TRANSACTION`
/// (and the `PREPARED` forms of the last three, which start the same way).
///
/// `--batch` runs a script inside one explicit transaction
/// (`conn::run_batch_in_tx`) and, under a read-only profile, refuses these
/// (`batch::check_batch_safety`): a `COMMIT` in the script would end that
/// transaction, and the next one would begin under whatever the script had
/// made of the session. `…; COMMIT; INSERT …` was the way past the floor
/// once `default_transaction_read_only` had been lifted.
pub fn is_transaction_control(sql: &str) -> bool {
    let toks = code_tokens(&strip_sql_comments(sql));
    match toks.first().map(String::as_str) {
        Some("begin" | "start" | "commit" | "end" | "rollback" | "abort") => true,
        Some("prepare") => toks.get(1).map(String::as_str) == Some("transaction"),
        _ => false,
    }
}

/// Whether `sql` may run behind a server-side cursor
/// (`query::paging`, docs/backlog/paging.md): a statement
/// [`classify`] calls `Select`, that `DECLARE … CURSOR FOR` accepts —
/// it starts `SELECT`, `TABLE`, `VALUES` or `WITH`, so not `SHOW` or an
/// `EXPLAIN` — and that takes no row locks. A locking clause (`FOR
/// UPDATE` / `FOR NO KEY UPDATE` / `FOR SHARE` / `FOR KEY SHARE`)
/// anywhere in the code, a subquery's included, would hold its locks for
/// as long as the cursor stays open.
///
/// And it calls no function outside [`PAGEABLE_FUNCTIONS`], a short list
/// of built-ins that read and never write. Behind a cursor a function
/// runs only for the rows fetched, and its writes stay uncommitted while
/// the cursor is open: `SELECT log_visit(id) FROM t` over 3000 rows would
/// run 1001 times, not 3000, and nobody else would see even those until
/// the cursor closed. Any other call — a user function, `nextval`, a
/// name qualified by any schema but `pg_catalog` — runs the old way,
/// unpaged, every row computed and committed at once. A listed name a
/// schema has its own function for is caught at run time, by
/// `query::paging`'s probe ([`pageable_calls`], [`shadowing_sql`]). A
/// function a *view* calls, a column-notation call (`t.f`) and a user
/// operator are out of sight here (docs/backlog/paging.md says so).
/// Over-matching only costs paging. Pure.
pub fn is_pageable_select(sql: &str) -> bool {
    if !matches!(classify(sql), StatementKind::Select) {
        return false;
    }
    let toks = code_tokens(&strip_sql_comments(sql));
    if !matches!(
        toks.first().map(String::as_str),
        Some("select" | "table" | "values" | "with")
    ) {
        return false;
    }
    !toks
        .windows(2)
        .any(|w| w[0] == "for" && matches!(w[1].as_str(), "update" | "share" | "no" | "key"))
        && calls_only_pageable_functions(&strip_sql_comments(sql))
}

/// The functions a statement may call and still run behind the result
/// cursor ([`is_pageable_select`]): built-ins Postgres marks immutable or
/// stable, which read and never write, so running them for only the
/// fetched rows changes nothing anyone can see. Deliberately short — a
/// function missing here only costs paging. Not `nextval`, `setval`,
/// `random`, `clock_timestamp`, `pg_sleep`, `gen_random_uuid`,
/// `set_config` or any `pg_*` admin call: each is volatile.
pub const PAGEABLE_FUNCTIONS: &str = concat!(
    // aggregates
    "count sum avg min max array_agg string_agg bool_and bool_or every json_agg jsonb_agg ",
    "json_object_agg jsonb_object_agg stddev stddev_pop stddev_samp variance var_pop ",
    "var_samp percentile_cont percentile_disc mode ",
    // window functions
    "row_number rank dense_rank percent_rank cume_dist ntile lag lead first_value ",
    "last_value nth_value ",
    // conditionals
    "coalesce nullif greatest least ",
    // strings
    "lower upper initcap length char_length character_length octet_length substring ",
    "substr position strpos trim btrim ltrim rtrim lpad rpad left right repeat replace ",
    "reverse split_part concat concat_ws format starts_with translate regexp_replace ",
    "regexp_match regexp_matches regexp_split_to_array regexp_split_to_table ",
    "string_to_array array_to_string md5 encode decode to_hex chr ascii quote_ident ",
    "quote_literal quote_nullable ",
    // numbers
    "abs ceil ceiling floor round trunc mod div power sqrt exp ln log sign width_bucket ",
    // dates and times
    "now statement_timestamp transaction_timestamp age date_trunc date_part date_bin ",
    "extract make_date make_time make_timestamp make_timestamptz make_interval to_char ",
    "to_date to_timestamp to_number justify_days justify_hours justify_interval isfinite ",
    // arrays and set-returning
    "array_length array_lower array_upper array_position array_positions array_append ",
    "array_prepend array_cat array_remove array_replace cardinality unnest ",
    "generate_series generate_subscripts ",
    // json
    "to_json to_jsonb row_to_json json_build_object jsonb_build_object json_build_array ",
    "jsonb_build_array jsonb_pretty json_typeof jsonb_typeof json_array_length ",
    "jsonb_array_length json_extract_path jsonb_extract_path json_extract_path_text ",
    "jsonb_extract_path_text json_each jsonb_each json_each_text jsonb_each_text ",
    "json_object_keys jsonb_object_keys json_array_elements jsonb_array_elements ",
    "json_array_elements_text jsonb_array_elements_text jsonb_set jsonb_strip_nulls ",
    // types
    "pg_typeof format_type current_setting ",
);

/// Words a `(` follows that are not function calls: keywords that take a
/// parenthesised list or subquery (`IN (`, `EXISTS (`, `OVER (`, `AS (`),
/// and type names that take a modifier (`::numeric(10, 2)`).
const NOT_A_CALL_BEFORE_PAREN: &str = concat!(
    "select from where join lateral on using in exists any all some array row values as ",
    "materialized and or not by over filter group partition having when then else case is ",
    "like ilike similar between union intersect except distinct limit offset first next ",
    "cast cube rollup sets with recursive returns window numeric decimal varchar char ",
    "character varying bit time timestamp timestamptz timetz interval float ",
);

/// `true` if every function `sql` calls is one of [`PAGEABLE_FUNCTIONS`]
/// — unqualified or qualified by `pg_catalog`.
fn calls_only_pageable_functions(sql: &str) -> bool {
    pageable_calls(sql).is_some()
}

/// The [`PAGEABLE_FUNCTIONS`] names `sql` calls unqualified, sorted and
/// without repeats, or `None` if it calls anything else. A word before
/// `(` is a call unless it is in [`NOT_A_CALL_BEFORE_PAREN`], follows
/// `AS` (a column-alias list, `AS g(i)`), or names a CTE's columns
/// (`x(a) AS (`).
///
/// The names matter because an unqualified call is resolved by the
/// server, by signature, across `search_path`: a schema's own
/// `log(text)` wins over `pg_catalog.log`, which has no text overload,
/// and may write. `query::paging` asks the server whether any schema
/// but `pg_catalog` has a function by one of these names before it
/// pages ([`shadowing_sql`]). Pure.
pub fn pageable_calls(sql: &str) -> Option<Vec<String>> {
    let toks = call_tokens(sql);
    let word = |i: usize| match toks.get(i) {
        Some(CallTok::Word(w)) => Some(w.as_str()),
        _ => None,
    };
    let mut unqualified = Vec::new();
    for i in 0..toks.len() {
        let Some(w) = word(i) else {
            continue;
        };
        if toks.get(i + 1) != Some(&CallTok::Punct('(')) {
            continue;
        }
        if i >= 1 && toks[i - 1] == CallTok::Dot {
            if i >= 2 && word(i - 2) == Some("pg_catalog") && listed(PAGEABLE_FUNCTIONS, w) {
                continue;
            }
            return None;
        }
        if listed(NOT_A_CALL_BEFORE_PAREN, w)
            || (i >= 1 && word(i - 1) == Some("as"))
            || names_cte_columns(&toks, i + 1)
        {
            continue;
        }
        if !listed(PAGEABLE_FUNCTIONS, w) {
            return None;
        }
        unqualified.push(w.to_string());
    }
    unqualified.sort();
    unqualified.dedup();
    Some(unqualified)
}

/// A query answering whether any schema but `pg_catalog` has a function
/// named one of `names` (compared lower-cased, so a quoted `"Log"`
/// counts too): if one does, an unqualified call may reach it, and the
/// statement runs unpaged. `false` for no names. Only names on
/// [`PAGEABLE_FUNCTIONS`] are put in the query — plain lower-case words,
/// nothing to quote. Its own calls are `pg_catalog`-qualified, for the
/// reason `query::paging::probe_sql`'s are. Pure.
pub fn shadowing_sql(names: &[String]) -> String {
    let list: Vec<String> = names
        .iter()
        .filter(|n| listed(PAGEABLE_FUNCTIONS, n))
        .map(|n| format!("'{n}'"))
        .collect();
    if list.is_empty() {
        return "false".into();
    }
    format!(
        "EXISTS (SELECT 1 FROM pg_catalog.pg_proc p \
         WHERE pg_catalog.lower(p.proname) IN ({}) \
         AND p.pronamespace <> 'pg_catalog'::regnamespace)",
        list.join(", ")
    )
}

/// Whether `word` is one of the space-separated words of `list`.
fn listed(list: &str, word: &str) -> bool {
    list.split_ascii_whitespace().any(|w| w == word)
}

/// Whether the `(` at `open` starts a CTE's column list: its `)` is
/// followed by `AS (`, `AS MATERIALIZED` or `AS NOT MATERIALIZED`. A call
/// can be followed by `AS` (an alias) but never by `AS (`.
fn names_cte_columns(toks: &[CallTok], open: usize) -> bool {
    let mut depth = 0usize;
    for (j, t) in toks.iter().enumerate().skip(open) {
        match t {
            CallTok::Punct('(') => depth += 1,
            CallTok::Punct(')') => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let as_follows = matches!(toks.get(j + 1), Some(CallTok::Word(w)) if w == "as");
                    let body_follows = match toks.get(j + 2) {
                        Some(CallTok::Punct('(')) => true,
                        Some(CallTok::Word(w)) => w == "materialized" || w == "not",
                        _ => false,
                    };
                    return as_follows && body_follows;
                }
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod pageable_tests {
    use super::{is_pageable_select, pageable_calls, shadowing_sql};

    /// The unqualified built-in names a statement calls are what the
    /// server is asked about: a schema may have its own `log(text)`.
    /// `pg_catalog.`-qualified calls are the built-in and aren't asked
    /// about; a call off the list is `None`.
    #[test]
    fn pageable_calls_names_what_the_server_resolves() {
        let v = |xs: &[&str]| Some(xs.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(pageable_calls("SELECT * FROM t"), v(&[]));
        assert_eq!(
            pageable_calls("SELECT log('row ' || i), LOG(2, 8), count(*) FROM generate_series(1, 3) i GROUP BY 1"),
            v(&["count", "generate_series", "log"])
        );
        assert_eq!(
            pageable_calls("SELECT pg_catalog.lower(name) FROM t"),
            v(&[])
        );
        assert_eq!(pageable_calls("SELECT \"Log\"(1)"), v(&["log"]));
        assert_eq!(
            pageable_calls("SELECT x FROM generate_series(1, 2) AS g(x)"),
            v(&["generate_series"])
        );
        assert_eq!(pageable_calls("SELECT log_visit(1)"), None);
        assert_eq!(pageable_calls("SELECT public.log('x')"), None);
    }

    /// The shadowing query lists the names lower-case, compares
    /// lower-cased, skips pg_catalog, and is a bare `false` with nothing
    /// to ask. A name off the list never reaches the SQL.
    #[test]
    fn shadowing_sql_asks_about_the_listed_names_only() {
        let names = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(shadowing_sql(&[]), "false");
        let q = shadowing_sql(&names(&["count", "log"]));
        assert!(
            q.contains("pg_catalog.lower(p.proname) IN ('count', 'log')"),
            "{q}"
        );
        assert!(
            q.contains("p.pronamespace <> 'pg_catalog'::regnamespace"),
            "{q}"
        );
        assert_eq!(shadowing_sql(&names(&["x'); DROP TABLE t; --"])), "false");
        assert_eq!(shadowing_sql(&names(&["log_visit"])), "false");
    }

    #[test]
    fn plain_reads_page() {
        for sql in [
            "SELECT * FROM t",
            "select id from t order by id",
            "TABLE t",
            "VALUES (1), (2)",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "-- a comment first\nSELECT 1",
            "SELECT substring(name FROM 1 FOR 3) FROM t",
            "SELECT 'for update' FROM t",
            // Calls that only read.
            "SELECT count(*), max(id), avg(n) FROM t",
            "SELECT lower(name), coalesce(a, 0) FROM t WHERE upper(code) = 'A'",
            "SELECT g FROM generate_series(1, 3000) g",
            "SELECT x FROM generate_series(1, 3) AS g(x)",
            "SELECT pg_catalog.lower(name) FROM t",
            "SELECT id::numeric(10, 2), CAST(id AS varchar(10)) FROM t",
            "SELECT * FROM t WHERE id IN (1, 2) AND EXISTS (SELECT 1) OR NOT (a)",
            "SELECT row_number() OVER (PARTITION BY a ORDER BY b) FROM t",
            "SELECT count(*) FILTER (WHERE a) FROM t",
            "SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY n) FROM t",
            "WITH x(a) AS (SELECT 1) SELECT a FROM x",
            "WITH x(a) AS MATERIALIZED (SELECT 1) SELECT a FROM x",
            "SELECT t.id, now() FROM t",
            "SELECT 'log_visit(1)', $$nextval('s')$$ FROM t",
            "SELECT 1 -- log_visit(1)\nFROM t",
        ] {
            assert!(is_pageable_select(sql), "{sql}");
        }
    }

    /// Behind a cursor a function runs only for the fetched rows and its
    /// writes stay uncommitted while the cursor is open, so a call pgman
    /// can't vouch for runs unpaged.
    #[test]
    fn a_call_that_may_write_does_not_page() {
        for sql in [
            "SELECT log_visit(i) FROM generate_series(1, 3000) i",
            "SELECT id FROM t WHERE audit_row(t.id)",
            "SELECT count(log_visit(id)) FROM t",
            "SELECT * FROM log_rows(3)",
            "SELECT x FROM t, LATERAL log_visit(t.id) x",
            "SELECT \"log_visit\"(1)",
            "SELECT log_visit(1) AS y FROM t",
            "WITH x AS (SELECT log_visit(1)) SELECT * FROM x",
            "SELECT * FROM t WHERE id IN (SELECT log_visit(id) FROM u)",
            // Volatile built-ins.
            "SELECT nextval('s') FROM t",
            "SELECT random() FROM t",
            "SELECT clock_timestamp() FROM t",
            "SELECT pg_sleep(1)",
            // A schema's own `lower` or `count` is not the built-in.
            "SELECT public.lower(name) FROM t",
            "SELECT app.count(*) FROM t",
            "SELECT \"app\".\"count\"(*) FROM t",
        ] {
            assert!(!is_pageable_select(sql), "{sql}");
        }
    }

    #[test]
    fn locks_writes_and_non_queries_do_not_page() {
        for sql in [
            "SELECT * FROM t FOR UPDATE",
            "SELECT * FROM t FOR NO KEY UPDATE",
            "SELECT * FROM t FOR SHARE",
            "SELECT * FROM t FOR KEY SHARE",
            "SELECT * FROM (SELECT * FROM t FOR UPDATE) s",
            "SHOW search_path",
            "EXPLAIN SELECT 1",
            "SELECT * INTO t2 FROM t",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "INSERT INTO t VALUES (1)",
            "SELECT pg_terminate_backend(42)",
            "",
        ] {
            assert!(!is_pageable_select(sql), "{sql}");
        }
    }
}

/// A token of [`call_tokens`]: just enough structure to find a function
/// call in code and read its first argument.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CallTok {
    /// An identifier, keyword or number in code, or a quoted identifier
    /// with its quotes removed — lower-cased either way. (Postgres would
    /// keep a quoted identifier's case; folding it can only over-match,
    /// which is the safe direction.)
    Word(String),
    /// A `'…'` or `$tag$…$tag$` literal with its quotes removed,
    /// lower-cased.
    Literal(String),
    /// `(`, `)` or `,`.
    Punct(char),
    /// A `.`: what qualifies a name (`pg_catalog.lower`). In an
    /// argument it is as unreadable as [`CallTok::Opaque`].
    Dot,
    /// Anything else: an operator, a `::`, an `E'…'` string with
    /// backslash escapes (`E'\164ransaction_read_only'` spells a GUC in
    /// octal, and this classifier has no unescaper), an unterminated
    /// dollar-quote. Its presence in an argument marks the argument as one
    /// that cannot be read.
    Opaque,
}

/// Lex `sql` into [`CallTok`]s. Comments contribute nothing.
fn call_tokens(sql: &str) -> Vec<CallTok> {
    let mut out = Vec::new();
    for span in scan(sql) {
        let text = &sql[span.start..span.end];
        match span.kind {
            SpanKind::Code => {
                let b = text.as_bytes();
                let mut i = 0;
                while i < b.len() {
                    if is_ident_cont_byte(b[i]) {
                        // Bytes from 0x80 up are all identifier bytes, so
                        // the run only ever ends at an ASCII byte — a char
                        // boundary.
                        let start = i;
                        while i < b.len() && is_ident_cont_byte(b[i]) {
                            i += 1;
                        }
                        out.push(CallTok::Word(text[start..i].to_ascii_lowercase()));
                        continue;
                    }
                    match b[i] {
                        b'(' | b')' | b',' => out.push(CallTok::Punct(b[i] as char)),
                        b'.' => out.push(CallTok::Dot),
                        b';' => {}
                        c if c.is_ascii_whitespace() => {}
                        _ => out.push(CallTok::Opaque),
                    }
                    i += 1;
                }
            }
            SpanKind::Ident => out.push(CallTok::Word(unquote_ident(text).to_ascii_lowercase())),
            SpanKind::String => {
                out.push(CallTok::Literal(unquote_string(text).to_ascii_lowercase()))
            }
            SpanKind::EscapeString => {
                // `E'…'`: the `E` off, then a plain string — unless it
                // carries a backslash, which needs an unescaper.
                let body = &text[1..];
                out.push(if body.contains('\\') {
                    CallTok::Opaque
                } else {
                    CallTok::Literal(unquote_string(body).to_ascii_lowercase())
                });
            }
            SpanKind::DollarQuoted => out.push(match unquote_dollar(text, span.terminated) {
                Some(body) => CallTok::Literal(body.to_ascii_lowercase()),
                None => CallTok::Opaque,
            }),
            SpanKind::LineComment | SpanKind::BlockComment => {}
        }
    }
    out
}

/// `true` if `sql` calls `set_config()` with a first argument that names one
/// of [`READ_ONLY_GUCS`] — as a string literal or a dollar-quoted literal,
/// in any case — or with a first argument this classifier cannot read: a
/// column (an identifier, quoted or not), an expression, a nested call, an
/// escape string with backslashes. A name that cannot be read is not one that can be
/// vouched for. `pg_catalog.set_config(…)` and `"set_config"(…)` count too.
fn set_config_names_read_only_guc(sql: &str) -> bool {
    let toks = call_tokens(sql);
    let mut i = 0;
    while i + 1 < toks.len() {
        let is_call = matches!(&toks[i], CallTok::Word(w) if w == "set_config")
            && toks[i + 1] == CallTok::Punct('(');
        i += 1;
        if !is_call {
            continue;
        }
        // The first argument: everything up to the `,` or `)` at depth 0.
        let mut depth = 0usize;
        let mut arg: Vec<&CallTok> = Vec::new();
        for t in &toks[i + 1..] {
            match t {
                CallTok::Punct(',') | CallTok::Punct(')') if depth == 0 => break,
                CallTok::Punct('(') => depth += 1,
                CallTok::Punct(')') => depth -= 1,
                _ => {}
            }
            arg.push(t);
        }
        let names_guc = match arg.as_slice() {
            [] => false,
            [CallTok::Literal(s)] => READ_ONLY_GUCS.contains(&s.trim()),
            // A bare or quoted word is a column, whatever it is called:
            // the name is its value, which can be anything
            // (`set_config(n, 'off', false) FROM (SELECT '…' AS n) s`).
            _ => true,
        };
        if names_guc {
            return true;
        }
    }
    false
}

/// The name inside a `"…"` quoted identifier: quotes off, `""` undoubled. An
/// unterminated one keeps everything after the opening quote.
fn unquote_ident(text: &str) -> String {
    let body = text.strip_prefix('"').unwrap_or(text);
    let body = body.strip_suffix('"').unwrap_or(body);
    body.replace("\"\"", "\"")
}

/// The text of a `'…'` literal: quotes off, `''` undoubled. An unterminated
/// one keeps everything after the opening quote.
fn unquote_string(text: &str) -> String {
    let body = text.strip_prefix('\'').unwrap_or(text);
    let body = body.strip_suffix('\'').unwrap_or(body);
    body.replace("''", "'")
}

/// The body of a terminated `$tag$…$tag$` literal. `None` when the tag
/// cannot be read or the literal never closed.
fn unquote_dollar(text: &str, terminated: bool) -> Option<String> {
    let tag_len = dollar_tag_at(text.as_bytes(), 0)?;
    if !terminated || text.len() < 2 * tag_len {
        return None;
    }
    Some(text[tag_len..text.len() - tag_len].to_string())
}

#[cfg(test)]
mod read_only_floor_tests {
    use super::*;

    #[test]
    fn set_config_on_either_guc_is_an_escape_from_any_statement() {
        for sql in [
            "SELECT set_config('default_transaction_read_only', 'off', false)",
            "SELECT set_config('transaction_read_only', 'off', true)",
            "select SET_CONFIG('DEFAULT_TRANSACTION_READ_ONLY', 'off', false)",
            "SELECT pg_catalog.set_config('default_transaction_read_only', 'off', false)",
            "SELECT \"set_config\"('default_transaction_read_only', 'off', false)",
            "SELECT set_config($$default_transaction_read_only$$, 'off', false)",
            "SELECT set_config($q$transaction_read_only$q$, 'off', false)",
            "SELECT set_config(\"default_transaction_read_only\", 'off', false)",
            "SELECT set_config(default_transaction_read_only, 'off', false)",
            "SELECT set_config(' default_transaction_read_only ', 'off', false)",
            "SELECT set_config(E'default_transaction_read_only', 'off', false)",
            "WITH x AS (SELECT set_config('default_transaction_read_only', 'off', false)) \
             SELECT 1",
            "SELECT 1 WHERE set_config('transaction_read_only', 'off', false) = 'off'",
            "SELECT /* c */ set_config /* c */ ( -- c\n 'transaction_read_only', 'off', false)",
        ] {
            assert!(attempts_read_only_escape(sql), "{sql}");
        }
    }

    #[test]
    fn a_set_config_argument_that_cannot_be_read_is_an_escape() {
        for sql in [
            "SELECT set_config('default_' || 'transaction_read_only', 'off', false)",
            "SELECT set_config(lower('DEFAULT_TRANSACTION_READ_ONLY'), 'off', false)",
            "SELECT set_config(E'default\\137transaction_read_only', 'off', false)",
            "SELECT set_config((SELECT 'default_transaction_read_only'), 'off', false)",
            "SELECT set_config(t.name, 'off', false) FROM t",
            // A column's value is the name: anything at all.
            "SELECT set_config(n, 'off', false) FROM (SELECT 'default_transaction_read_only' AS n) s",
            "SELECT set_config(name, 'off', false) FROM pg_settings WHERE name = 'default_transaction_read_only'",
            "SELECT set_config(\"n\", 'off', false) FROM (VALUES ('transaction_read_only')) v(n)",
        ] {
            assert!(attempts_read_only_escape(sql), "{sql}");
        }
    }

    #[test]
    fn set_config_on_another_guc_is_not_an_escape() {
        for sql in [
            "SELECT set_config('application_name', 'pgman', false)",
            "SELECT set_config('search_path', 'default_transaction_read_only', false)",
            "SELECT set_config()",
            "SELECT current_setting('default_transaction_read_only')",
            "SELECT 'set_config(''default_transaction_read_only'', ''off'', false)'",
            "SELECT * FROM t WHERE note = 'set_config(' -- default_transaction_read_only",
            "SELECT set_config_at, x FROM t",
        ] {
            assert!(!attempts_read_only_escape(sql), "{sql}");
        }
    }

    #[test]
    fn a_quoted_guc_name_is_still_the_guc() {
        for sql in [
            "SET \"transaction_read_only\" = off",
            "SET \"default_transaction_read_only\" TO off",
            "SET \"Default_Transaction_Read_Only\" = off",
            "RESET \"default_transaction_read_only\"",
        ] {
            assert!(attempts_read_only_escape(sql), "{sql}");
        }
        assert!(!attempts_read_only_escape(
            "SET \"default_transaction_read_only\" = on"
        ));
    }

    #[test]
    fn a_quoted_truthy_value_keeps_the_floor() {
        for sql in [
            "SET default_transaction_read_only = 'on'",
            "SET default_transaction_read_only TO 'true'",
            "SET transaction_read_only = ' ON '",
        ] {
            assert!(!attempts_read_only_escape(sql), "{sql}");
        }
        for sql in [
            "SET default_transaction_read_only = 'off'",
            "SET default_transaction_read_only = 'on' || 'x'",
            "SET default_transaction_read_only = $$off$$",
        ] {
            assert!(attempts_read_only_escape(sql), "{sql}");
        }
    }

    #[test]
    fn do_and_call_are_opaque_and_count_as_an_attempt() {
        for sql in [
            "DO $$ BEGIN SET default_transaction_read_only = off; END $$",
            "do $body$ begin perform 1; end $body$",
            "DO LANGUAGE plpgsql $$ BEGIN NULL; END $$",
            "CALL lift_the_floor()",
            "call pg_catalog.some_proc(1)",
        ] {
            assert!(attempts_read_only_escape(sql), "{sql}");
            assert_eq!(classify(sql), StatementKind::Other, "{sql}");
        }
        // The statement kinds, not the words.
        assert!(!attempts_read_only_escape(
            "SELECT do_it, call_count FROM t"
        ));
    }

    #[test]
    fn every_lift_is_a_block_under_a_read_only_profile_whatever_the_kind() {
        let cfg = SafetyConfig::default();
        assert!(
            cfg.default.read_only,
            "fixture: the default profile is read-only"
        );
        for sql in [
            "SELECT set_config('default_transaction_read_only', 'off', false)",
            "SET \"transaction_read_only\" = off",
            "DO $$ BEGIN SET default_transaction_read_only = off; END $$",
            "CALL lift_the_floor()",
        ] {
            let d = evaluate(&cfg, "any", sql);
            assert_eq!(d.guard, Guard::Block, "{sql}");
            assert!(d.read_only_escape, "{sql}");
        }
        let d = evaluate(
            &cfg,
            "any",
            "SELECT current_setting('default_transaction_read_only')",
        );
        assert_eq!(d.guard, Guard::Allow, "reading the setting is a read");
    }

    #[test]
    fn transaction_control_is_recognised_at_the_top_level_only() {
        for sql in [
            "BEGIN",
            "begin;",
            "BEGIN READ WRITE",
            "START TRANSACTION",
            "COMMIT",
            "END",
            "end transaction",
            "ROLLBACK",
            "rollback to savepoint s",
            "ABORT",
            "PREPARE TRANSACTION 'x'",
            "COMMIT PREPARED 'x'",
            "/* c */ COMMIT -- c",
        ] {
            assert!(is_transaction_control(sql), "{sql}");
        }
        for sql in [
            "SELECT 1",
            "SAVEPOINT s",
            "RELEASE SAVEPOINT s",
            "PREPARE q AS SELECT 1",
            "SELECT 'COMMIT'",
            "DO $$ BEGIN COMMIT; END $$",
            "SELECT commit_id FROM t",
            "",
        ] {
            assert!(!is_transaction_control(sql), "{sql}");
        }
    }

    #[test]
    fn unquoting_helpers_undouble_and_survive_unterminated_input() {
        assert_eq!(unquote_ident("\"a\"\"b\""), "a\"b");
        assert_eq!(unquote_ident("\"abc"), "abc");
        assert_eq!(unquote_string("'a''b'"), "a'b");
        assert_eq!(unquote_string("'abc"), "abc");
        assert_eq!(unquote_string("''"), "");
        assert_eq!(unquote_dollar("$$x$$", true).as_deref(), Some("x"));
        assert_eq!(unquote_dollar("$t$x$t$", true).as_deref(), Some("x"));
        assert_eq!(unquote_dollar("$$x", false), None);
        assert_eq!(unquote_dollar("$$$$", true).as_deref(), Some(""));
        // A bare opener is not a literal, whatever the caller claims.
        assert_eq!(unquote_dollar("$$", true), None);
    }
}

/// The `[*.guards]` key that decides `kind`: `drop`,
/// `update_without_where`… `None` for a `SELECT`, which no guard
/// decides. Pure.
pub fn guard_name(kind: StatementKind) -> Option<&'static str> {
    Some(match kind {
        StatementKind::Select => return None,
        StatementKind::Insert => "insert",
        StatementKind::Update { has_where: true } => "update",
        StatementKind::Update { has_where: false } => "update_without_where",
        StatementKind::Delete { has_where: true } => "delete",
        StatementKind::Delete { has_where: false } => "delete_without_where",
        StatementKind::Truncate => "truncate",
        StatementKind::Drop => "drop",
        StatementKind::AlterDdl => "ddl",
        StatementKind::Other => "other",
    })
}

/// Every `[*.guards]` key, as [`guard_name`] gives them.
pub const GUARD_NAMES: [&str; 9] = [
    "insert",
    "update",
    "update_without_where",
    "delete",
    "delete_without_where",
    "truncate",
    "drop",
    "ddl",
    "other",
];

/// The guard for `kind` under `profile`.
pub fn guard_for(profile: &SafetyProfile, kind: StatementKind) -> Guard {
    let g = &profile.guards;
    match kind {
        StatementKind::Select => Guard::Allow,
        StatementKind::Insert => g.insert,
        StatementKind::Update { has_where: true } => g.update,
        StatementKind::Update { has_where: false } => g.update_without_where,
        StatementKind::Delete { has_where: true } => g.delete,
        StatementKind::Delete { has_where: false } => g.delete_without_where,
        StatementKind::Truncate => g.truncate,
        StatementKind::Drop => g.drop,
        StatementKind::AlterDdl => g.ddl,
        StatementKind::Other => g.other,
    }
}

/// `true` if running `sql` could change the schema cache (tables, columns,
/// indexes, sequences, FK edges) — i.e. any statement in the script is DDL
/// (`CREATE`/`ALTER`/`DROP`/`GRANT`/…). Used to trigger a background schema
/// re-fetch after an editor run so completion / browser / lint / FK-nav stay
/// current. DML and `TRUNCATE` don't change structure, so they don't count.
pub fn changes_schema(sql: &str) -> bool {
    split_statements(sql)
        .iter()
        .any(|s| matches!(classify(s), StatementKind::AlterDdl | StatementKind::Drop))
}

/// Check a statement against the profile for `db`.
pub fn evaluate(config: &SafetyConfig, db: &str, sql: &str) -> Decision {
    evaluate_in_session(config, db, sql, false)
}

/// [`evaluate`] for a session that may be read-only by more than its
/// profile: `:readonly on`, or a standby's pin. Turning read-only off
/// from inside such a session (`SET default_transaction_read_only =
/// off`, `BEGIN READ WRITE`, …) is blocked as it is under a read-only
/// profile — confirmed, it used to write while the header still said
/// read-only. `:readonly off` is the way out the operator is offered.
pub fn evaluate_in_session(
    config: &SafetyConfig,
    db: &str,
    sql: &str,
    session_read_only: bool,
) -> Decision {
    let profile = config.profile_for(db);
    let kind = classify(sql);
    let pinned = profile.read_only || session_read_only;
    let read_only_escape = pinned && attempts_read_only_escape(sql);
    let server_control = pinned && calls_server_control(&strip_sql_comments(sql));
    Decision {
        kind,
        // The escape overrides the category guard: whatever `other` is set to,
        // a read-only profile is not negotiable from inside the session.
        guard: if read_only_escape || server_control {
            Guard::Block
        } else {
            guard_for(profile, kind)
        },
        wrap_in_tx: profile.auto_tx && kind.is_write(),
        blocked_by_read_only: profile.read_only && kind.is_write(),
        read_only_escape,
        server_control,
    }
}

// ---------------------------------------------------------------------------
// The statement lexer
// ---------------------------------------------------------------------------
//
// `split_statements` and `strip_sql_comments` used to carry a hand-rolled
// scanner each. They disagreed — one tracked `'…'` and `$tag$…$tag$`, neither
// tracked `"…"` quoted identifiers, and both treated *any* `$` as a
// dollar-quote opener even where Postgres reads it as an ordinary identifier
// character. A script like `SELECT 1 AS a$b$c; DROP TABLE users` therefore
// split into two statements instead of two-plus-a-DROP, and the DROP rode
// along inside a fragment that classified as `Select` → `Allow`.
//
// Both now run off ONE scanner, [`scan`], so they cannot drift apart again.

/// What a [`Span`] of the input is, lexically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpanKind {
    /// Ordinary SQL text — this is the only kind `;` splits on and the only
    /// kind keywords are matched in.
    Code,
    /// `'…'` string literal (`''` escapes the quote).
    String,
    /// `E'…'` escape-string literal (backslash escapes, plus `''`).
    EscapeString,
    /// `"…"` quoted identifier (`""` escapes the quote).
    Ident,
    /// `$tag$ … $tag$` dollar-quoted body, tag included.
    DollarQuoted,
    /// `-- …` to end of line.
    LineComment,
    /// `/* … */`, nesting as Postgres does.
    BlockComment,
}

impl SpanKind {
    /// A span whose contents are literal data, not SQL syntax: no splitting,
    /// no comment stripping, no keyword matching inside it.
    fn is_quoted(self) -> bool {
        matches!(
            self,
            SpanKind::String | SpanKind::EscapeString | SpanKind::Ident | SpanKind::DollarQuoted
        )
    }

    fn is_comment(self) -> bool {
        matches!(self, SpanKind::LineComment | SpanKind::BlockComment)
    }

    /// A short name for the construct, for `SplitError`'s log detail.
    fn name(self) -> &'static str {
        match self {
            SpanKind::Code => "code",
            SpanKind::String => "string literal",
            SpanKind::EscapeString => "escape string literal",
            SpanKind::Ident => "quoted identifier",
            SpanKind::DollarQuoted => "dollar-quoted body",
            SpanKind::LineComment => "line comment",
            SpanKind::BlockComment => "block comment",
        }
    }
}

/// One lexical run of the input. Spans tile the input exactly: concatenating
/// `sql[start..end]` over the returned spans reproduces `sql`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) kind: SpanKind,
    /// Byte offset of the first byte of the span.
    pub(crate) start: usize,
    /// Byte offset one past the last byte of the span.
    pub(crate) end: usize,
    /// `false` when the input ended before the span's closing delimiter — an
    /// unterminated `'`, `"`, `$tag$`, or `/*`. A line comment is always
    /// terminated (end-of-input closes it).
    pub(crate) terminated: bool,
}

/// Lex `sql` into quoted / comment / code spans. The single source of truth
/// for "is this `;` a statement separator?" and "is this `--` a comment?".
///
/// Postgres rules implemented here:
/// - `'…'` with `''` as the escaped quote; `E'…'` (case-insensitive `E`, and
///   only when the `E` is not itself part of a longer identifier) additionally
///   honours backslash escapes, so `E'\''` is one literal.
/// - `"…"` quoted identifiers with `""` as the escaped quote. A `;`, `--`, or
///   `$$` inside one is part of the name, not syntax.
/// - `$tag$ … $tag$` dollar-quoting, where the tag is empty or matches
///   `[A-Za-z_][A-Za-z0-9_]*`, **and** the opening `$` is not preceded by an
///   identifier character. Postgres allows `$` inside an identifier after the
///   first character, so the `$b$` in `a$b$c` opens nothing.
/// - `--` to end of line, and `/* … */` which nests.
pub(crate) fn scan(sql: &str) -> Vec<Span> {
    let b = sql.as_bytes();
    let mut spans: Vec<Span> = Vec::new();
    let mut code_start = 0usize;
    let mut i = 0usize;

    // Close the run of plain code that ends just before `at`.
    fn flush_code(spans: &mut Vec<Span>, code_start: usize, at: usize) {
        if at > code_start {
            spans.push(Span {
                kind: SpanKind::Code,
                start: code_start,
                end: at,
                terminated: true,
            });
        }
    }

    while i < b.len() {
        let c = b[i];

        // `E'…'` / `e'…'` — an escape string, but only when the `E` stands
        // alone (`table_e'x'` is not a thing, but `some_e` followed by a
        // literal would be, so check the preceding byte). `$` counts here:
        // `a$e` is one identifier to Postgres, so `a$e'\'` is that identifier
        // followed by an *ordinary* string in which `\` is not an escape.
        if (c == b'E' || c == b'e')
            && b.get(i + 1) == Some(&b'\'')
            && !i.checked_sub(1).is_some_and(|p| is_ident_cont_byte(b[p]))
        {
            flush_code(&mut spans, code_start, i);
            let (end, terminated) = scan_quoted_string(b, i + 2, true);
            spans.push(Span {
                kind: SpanKind::EscapeString,
                start: i,
                end,
                terminated,
            });
            i = end;
            code_start = i;
            continue;
        }

        match c {
            b'\'' => {
                flush_code(&mut spans, code_start, i);
                let (end, terminated) = scan_quoted_string(b, i + 1, false);
                spans.push(Span {
                    kind: SpanKind::String,
                    start: i,
                    end,
                    terminated,
                });
                i = end;
                code_start = i;
            }
            b'"' => {
                flush_code(&mut spans, code_start, i);
                let (end, terminated) = scan_quoted_ident(b, i + 1);
                spans.push(Span {
                    kind: SpanKind::Ident,
                    start: i,
                    end,
                    terminated,
                });
                i = end;
                code_start = i;
            }
            b'$' => {
                // Only a `$` that is NOT continuing an identifier can open a
                // dollar-quote. `a$b$c` is one identifier to Postgres.
                let after_ident = i.checked_sub(1).is_some_and(|p| is_ident_cont_byte(b[p]));
                match if after_ident {
                    None
                } else {
                    dollar_tag_at(b, i)
                } {
                    Some(tag_len) => {
                        flush_code(&mut spans, code_start, i);
                        let (end, terminated) = scan_dollar_body(b, i, tag_len);
                        spans.push(Span {
                            kind: SpanKind::DollarQuoted,
                            start: i,
                            end,
                            terminated,
                        });
                        i = end;
                        code_start = i;
                    }
                    // `$1` (a positional parameter), `a$b`, a bare `$` — code.
                    None => i += 1,
                }
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                flush_code(&mut spans, code_start, i);
                let mut end = i + 2;
                // Postgres ends a `--` comment at either newline byte, so a
                // lone `\r` (classic-Mac line endings, a pasted log) closes it
                // just as `\n` does.
                while end < b.len() && b[end] != b'\n' && b[end] != b'\r' {
                    end += 1;
                }
                // The newline itself stays code, so stripping a line comment
                // still leaves the line break behind.
                spans.push(Span {
                    kind: SpanKind::LineComment,
                    start: i,
                    end,
                    terminated: true,
                });
                i = end;
                code_start = i;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                flush_code(&mut spans, code_start, i);
                let (end, terminated) = scan_block_comment(b, i);
                spans.push(Span {
                    kind: SpanKind::BlockComment,
                    start: i,
                    end,
                    terminated,
                });
                i = end;
                code_start = i;
            }
            _ => i += 1,
        }
    }
    flush_code(&mut spans, code_start, b.len());
    spans
}

/// Is `b` a byte Postgres would accept as *continuing* an identifier?
///
/// Postgres's `ident_cont` is `[A-Za-z0-9_$\200-\377]` — every byte from 0x80
/// up is an identifier character, because a multibyte identifier (`é`, `中`)
/// reaches the lexer as its raw UTF-8 bytes. Restricting this to ASCII made
/// pgman see an identifier *end* in the middle of one, so the `E'…'` and
/// dollar-quote guards both fired where Postgres would not — and a `DROP`
/// after `é$b$` lexed into a dollar-quoted body and slipped past its guard.
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Postgres's full `ident_cont` class, `[A-Za-z0-9_$\200-\377]` — the same
/// set as [`is_ident_byte`] plus `$`.
///
/// `$` continues an identifier but cannot *start* one, which is why the two
/// predicates are separate. Every "does an identifier end at the byte to my
/// left" lookback wants this one, and both such lookbacks — the `E'…'` guard
/// and the dollar-quote guard — use it.
fn is_ident_cont_byte(b: u8) -> bool {
    is_ident_byte(b) || b == b'$'
}

/// Scan from just past the opening `'` to just past the closing one. `escapes`
/// enables backslash escapes (`E'…'`). Returns `(end, terminated)`.
fn scan_quoted_string(b: &[u8], mut i: usize, escapes: bool) -> (usize, bool) {
    while i < b.len() {
        match b[i] {
            b'\\' if escapes => i += 2, // `\'`, `\\`, `\n`, … — skip the pair
            b'\'' => {
                if b.get(i + 1) == Some(&b'\'') {
                    i += 2; // `''` — an escaped quote, still inside
                } else {
                    return (i + 1, true);
                }
            }
            _ => i += 1,
        }
    }
    (b.len(), false)
}

/// Scan from just past the opening `"` to just past the closing one.
fn scan_quoted_ident(b: &[u8], mut i: usize) -> (usize, bool) {
    while i < b.len() {
        if b[i] == b'"' {
            if b.get(i + 1) == Some(&b'"') {
                i += 2; // `""` — an escaped quote, still inside
            } else {
                return (i + 1, true);
            }
        } else {
            i += 1;
        }
    }
    (b.len(), false)
}

/// If `b[i..]` opens a dollar-quote (`$$` or `$tag$`), return the byte length
/// of the opening tag. The caller has already ruled out a `$` that continues
/// an identifier.
fn dollar_tag_at(b: &[u8], i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'$') {
        return None;
    }
    let mut j = i + 1;
    while let Some(&c) = b.get(j) {
        if c == b'$' {
            return Some(j + 1 - i);
        }
        let first = j == i + 1;
        // Postgres's `dolq_start` is `[A-Za-z\200-\377_]` and `dolq_cont`
        // adds `0-9`: every byte from 0x80 up counts, so a multibyte tag
        // (`$é$`, `$函数$`) opens a quote exactly as it does on the server.
        let ok = (c != b'$' && is_ident_byte(c)) && (!first || !c.is_ascii_digit());
        if !ok {
            return None;
        }
        j += 1;
    }
    None
}

/// Scan a dollar-quoted body whose opening tag starts at `start` and is
/// `tag_len` bytes long, through the matching close tag.
fn scan_dollar_body(b: &[u8], start: usize, tag_len: usize) -> (usize, bool) {
    let tag = &b[start..start + tag_len];
    let mut i = start + tag_len;
    while i + tag_len <= b.len() {
        if b[i] == b'$' && &b[i..i + tag_len] == tag {
            return (i + tag_len, true);
        }
        i += 1;
    }
    (b.len(), false)
}

/// Scan `/* … */`, honouring Postgres's nesting.
fn scan_block_comment(b: &[u8], start: usize) -> (usize, bool) {
    let mut depth = 0usize;
    let mut i = start;
    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return (i, true);
            }
        } else {
            i += 1;
        }
    }
    (b.len(), false)
}

/// Close the statement accumulated in `current`, pushing it onto `result`.
/// A segment holding only comments and whitespace is *not* a statement — it
/// is dropped rather than handed to the classifier, which would score a bare
/// `-- note` as `Other` and demand confirmation for a trailing comment.
fn flush_statement(current: &mut String, has_code: &mut bool, result: &mut Vec<String>) {
    if *has_code {
        let trimmed = current.trim();
        if !trimmed.is_empty() {
            result.push(trimmed.to_string());
        }
    }
    current.clear();
    *has_code = false;
}

/// Append a run of plain code to the statement being built, ending a
/// statement at every top-level `;` in it.
fn push_code(current: &mut String, has_code: &mut bool, result: &mut Vec<String>, text: &str) {
    for part in text.split_inclusive(';') {
        match part.strip_suffix(';') {
            Some(before) => {
                current.push_str(before);
                *has_code |= !before.trim().is_empty();
                flush_statement(current, has_code, result);
            }
            None => {
                current.push_str(part);
                *has_code |= !part.trim().is_empty();
            }
        }
    }
}

/// Split a SQL script on `;` outside string literals, quoted identifiers,
/// dollar-quoted bodies, and SQL comments. Returns the trimmed, non-empty
/// statements in order. Used by the editor's multi-statement run path (DBUnit
/// scripts, hand-written batches).
///
/// Comments stay **in** the statement they sit in. They are not decoration:
/// `/*+ IndexScan(t idx) */ SELECT * FROM t` is a pg_hint_plan hint, and
/// [`split_verified`]'s callers execute the statements this returns rather
/// than the original buffer — so dropping the comment here would silently
/// change the plan the server runs. A comment contributes nothing to the
/// classifier either way, because that runs off [`scan`]'s code spans; and
/// [`canonical_for_compare`] still drops comments, so the verification
/// re-join is unaffected.
///
/// Runs off [`scan`], so it agrees with [`strip_sql_comments`] by construction.
/// Prefer [`split_verified`] on any path that then *runs* the statements: it
/// refuses a script this splitter cannot account for, rather than guessing.
pub fn split_statements(sql: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut current = String::new();
    // Whether `current` holds anything the server would execute. Comments
    // ride along but do not, on their own, make a statement.
    let mut has_code = false;
    for span in scan(sql) {
        let text = &sql[span.start..span.end];
        match span.kind {
            SpanKind::LineComment => current.push_str(text),
            SpanKind::BlockComment if span.terminated => current.push_str(text),
            SpanKind::BlockComment => {
                current.push(' ');
                // An unterminated `/*` must not swallow the rest of the
                // script: swallowing could hide a destructive verb and get a
                // fragment misclassified as a harmless SELECT. Keep the text
                // as code (Postgres rejects the unterminated comment anyway).
                push_code(&mut current, &mut has_code, &mut result, &text[2..]);
            }
            SpanKind::Code => push_code(&mut current, &mut has_code, &mut result, text),
            // A quoted span is never empty and is always executable text.
            _ => {
                current.push_str(text);
                has_code = true;
            }
        }
    }
    flush_statement(&mut current, &mut has_code, &mut result);
    result
}

/// Why [`split_verified`] refused to vouch for a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitError {
    /// A `'`, `"`, `$tag$`, or `/*` was never closed. Names the construct,
    /// for the log — the operator-facing text is [`SPLIT_REFUSAL`].
    Unterminated(&'static str),
    /// Re-joining the split pieces didn't reproduce the input — the splitter
    /// dropped or moved something and cannot be trusted about this script.
    Mismatch,
}

/// The one message the operator sees for any split failure. Deliberately
/// uniform: which construct confused the lexer is a detail for the log, and
/// the remedy is the same either way.
pub const SPLIT_REFUSAL: &str =
    "refusing to run: could not split this script safely — run the statements one at a time";

impl std::fmt::Display for SplitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(SPLIT_REFUSAL)
    }
}

/// Split `sql` and *verify* the split before handing it to a guard: every
/// quote/comment must close, and re-joining the pieces with `;` must reproduce
/// the input once comments and inter-token whitespace are normalised away.
///
/// This is the fail-closed entry point. A classifier that is fed the wrong
/// statement boundaries approves the wrong statements, so a script the lexer
/// cannot account for is refused outright rather than run on a guess. Callers
/// must also **execute the returned statements**, not the original string —
/// otherwise the server runs text the classifier never saw.
pub fn split_verified(sql: &str) -> Result<Vec<String>, SplitError> {
    let spans = scan(sql);
    if let Some(bad) = spans
        .iter()
        .find(|s| !s.terminated && (s.kind.is_quoted() || s.kind.is_comment()))
    {
        return Err(SplitError::Unterminated(bad.kind.name()));
    }
    let statements = split_statements(sql);
    let rejoined = join_verified(&statements);
    if canonical_for_compare(&rejoined) != canonical_for_compare(sql) {
        return Err(SplitError::Mismatch);
    }
    // The re-join is what executes, so it must split back into exactly the
    // statements the classifier saw. This is the check that catches a
    // separator being swallowed by the tail of a statement — which is how
    // `UPDATE … WHERE id=1 --` followed by `; OR true` once reached the
    // server as `WHERE id=1 OR true`.
    if split_statements(&rejoined) != statements {
        return Err(SplitError::Mismatch);
    }
    Ok(statements)
}

/// The one way verified statements are joined back into the script that
/// executes. `"\n;\n"`: the newline BEFORE the `;` ends any `-- line
/// comment` the statement finishes with, so the separator can never land
/// inside it; the newline after keeps the next statement's own leading
/// comment (if any) on its own line. Every executor — batch, the TUI's
/// multi-statement path, and `split_verified`'s self-check — uses this, so
/// what was checked is what runs.
pub fn join_verified(statements: &[String]) -> String {
    statements.join("\n;\n")
}

#[cfg(test)]
mod join_tests {
    use super::*;

    #[test]
    fn a_trailing_line_comment_cannot_swallow_the_separator() {
        // `UPDATE … WHERE id=1 --` then `; OR true`: joined with `";\n"` the
        // `;` sat inside the comment and the server ran `WHERE id=1 OR true`.
        let sql = "UPDATE t SET v='PWNED' WHERE id=1 --\n; OR true";
        let statements = split_verified(sql).expect("splits");
        assert_eq!(statements.len(), 2, "{statements:?}");
        let joined = join_verified(&statements);
        assert_eq!(split_statements(&joined), statements);
        assert!(joined.contains("--\n;\n"), "{joined:?}");
    }

    #[test]
    fn a_legitimate_script_with_a_trailing_comment_round_trips() {
        let sql = "DELETE FROM t WHERE id=1 --x\n; INSERT INTO t VALUES (3)";
        let statements = split_verified(sql).expect("splits");
        assert_eq!(statements.len(), 2);
        assert_eq!(split_statements(&join_verified(&statements)), statements);
    }
}

/// A comparison form for [`split_verified`]: comments dropped, whitespace and
/// `;` removed from code, quoted spans kept byte-for-byte. Two scripts with
/// the same canonical form contain the same statements in the same order.
fn canonical_for_compare(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    for span in scan(sql) {
        let text = &sql[span.start..span.end];
        match span.kind {
            SpanKind::LineComment | SpanKind::BlockComment => {}
            SpanKind::Code => out.extend(text.chars().filter(|c| !c.is_whitespace() && *c != ';')),
            _ => out.push_str(text),
        }
    }
    out
}

/// Remove `-- line` and `/* block */` comments, leaving string literals,
/// quoted identifiers, and dollar-quoted bodies intact (a `--` inside a
/// `$$ … $$` function body — or inside `"a--b"` — is data, not a comment).
/// The byte offset of `stmt`'s first character that isn't space or a
/// comment: where the statement itself starts, after any comment lines
/// leading it. `stmt.len()` when there is none. Pure.
pub fn code_start(stmt: &str) -> usize {
    scan(stmt)
        .iter()
        .find_map(|span| match span.kind {
            SpanKind::LineComment | SpanKind::BlockComment => None,
            SpanKind::Code => {
                let text = &stmt[span.start..span.end];
                let lead = text.len() - text.trim_start().len();
                (lead < text.len()).then_some(span.start + lead)
            }
            _ => Some(span.start),
        })
        .unwrap_or(stmt.len())
}

pub(crate) fn strip_sql_comments(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    for span in scan(sql) {
        let text = &sql[span.start..span.end];
        match span.kind {
            // The span stops before the newline, which stays in the following
            // code span — so the line break survives the strip.
            SpanKind::LineComment => {}
            SpanKind::BlockComment => {
                out.push(' ');
                // See `split_statements`: an unterminated `/*` keeps its text
                // so a destructive verb behind it still reaches the classifier.
                if !span.terminated {
                    out.push_str(&text[2..]);
                }
            }
            _ => out.push_str(text),
        }
    }
    out
}

/// `sql` without its comments, for a person to read: comments taken out
/// as [`strip_sql_comments`] takes them, then lines left blank dropped
/// and trailing whitespace trimmed — but only outside quoted text, so a
/// string literal, quoted identifier or dollar-quoted body keeps every
/// byte, blank lines and trailing spaces included. Pure.
pub(crate) fn code_for_reading(sql: &str) -> String {
    // The text without comments, and for each byte whether it is quoted.
    let mut text = String::with_capacity(sql.len());
    let mut quoted: Vec<bool> = Vec::with_capacity(sql.len());
    for span in scan(sql) {
        let part = &sql[span.start..span.end];
        let (keep, q) = match span.kind {
            SpanKind::LineComment => ("", false),
            SpanKind::BlockComment if span.terminated => (" ", false),
            // Unclosed: its text stays, as `strip_sql_comments` keeps it.
            SpanKind::BlockComment => (&part[2..], true),
            SpanKind::Code => (part, false),
            _ => (part, true),
        };
        text.push_str(keep);
        quoted.extend(std::iter::repeat_n(q, keep.len()));
    }
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        let body = line.strip_suffix('\n').unwrap_or(line);
        let q = &quoted[start..start + body.len()];
        // Trailing whitespace outside quoted text goes; inside stays.
        let mut cut = body.len();
        for (i, c) in body.char_indices().rev() {
            if c.is_whitespace() && !q[i] {
                cut = i;
            } else {
                break;
            }
        }
        let kept = &body[..cut];
        let ends_quoted = line.ends_with('\n') && quoted[end - 1];
        if !kept.is_empty() || q.iter().any(|b| *b) || ends_quoted {
            out.push_str(kept);
            out.push('\n');
        }
        start = end;
    }
    out
}

/// The identifier-shaped tokens of `s`, as Postgres would lex them: maximal
/// runs of `ident_cont` characters — `[A-Za-z0-9_$]` and every non-ASCII
/// character, whose bytes are all `>= 0x80` (see [`is_ident_cont_byte`]).
///
/// Splitting on `[^A-Za-z0-9_]` instead ended an identifier at a `$` or at
/// the first non-ASCII byte, so `DELETE FROM t where$` and `DELETE FROM t
/// whereé` — one identifier each to the server — read as having a `WHERE`
/// here: Confirm rather than Block, and every row gone. Punctuation the
/// lexer treats as its own token (`.`, `(`, `=`) still splits, and a
/// positional parameter `$1` comes out as its own token, which matches no
/// keyword.
fn ident_tokens(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$' || !c.is_ascii()))
        .filter(|t| !t.is_empty())
}

/// `true` if `word` appears in `haystack` as a whole token (case-insensitive).
pub(crate) fn word_present(haystack: &str, word: &str) -> bool {
    ident_tokens(haystack).any(|tok| tok.eq_ignore_ascii_case(word))
}

/// `true` if `word` appears as a whole token in the *code* of `sql` — ignoring
/// string literals, quoted identifiers, dollar-quoted bodies, and comments.
/// `SELECT * FROM t WHERE note = 'into the woods'` does not mention `INTO`.
pub(crate) fn word_present_in_code(sql: &str, word: &str) -> bool {
    scan(sql)
        .into_iter()
        .filter(|s| s.kind == SpanKind::Code)
        .any(|s| word_present(&sql[s.start..s.end], word))
}

/// `true` if `word` appears as a whole token in the code of `sql` outside
/// every parenthesis. Parentheses count only in code, so one inside a string
/// or comment moves nothing. Only unbalanced parentheses can mislead it, and
/// the server rejects those statements anyway.
pub(crate) fn word_present_at_top_level(sql: &str, word: &str) -> bool {
    let mut depth = 0usize;
    for span in scan(sql).into_iter().filter(|s| s.kind == SpanKind::Code) {
        let text = &sql[span.start..span.end];
        let mut seg_start = 0;
        for (i, c) in text.char_indices() {
            if c == '(' || c == ')' {
                if depth == 0 && word_present(&text[seg_start..i], word) {
                    return true;
                }
                depth = if c == '(' {
                    depth + 1
                } else {
                    depth.saturating_sub(1)
                };
                seg_start = i + 1;
            }
        }
        if depth == 0 && word_present(&text[seg_start..], word) {
            return true;
        }
    }
    false
}

/// The lower-cased identifier-ish tokens of `sql`'s code spans, in order,
/// plus each `"…"` quoted identifier as one token with its quotes removed.
/// String literals, dollar-quoted bodies and comments contribute nothing, so
/// a keyword only counts where Postgres would read it as one — while a quoted
/// identifier is still an identifier: `SET "transaction_read_only" = off`
/// names the GUC as surely as the bare form does, and `"pg_read_file"(…)`
/// calls the function. (Postgres would keep a quoted identifier's case;
/// folding it can only over-match, which is the safe direction.)
pub(crate) fn code_tokens(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    for span in scan(sql) {
        let text = &sql[span.start..span.end];
        match span.kind {
            SpanKind::Code => out.extend(ident_tokens(text).map(|t| t.to_ascii_lowercase())),
            SpanKind::Ident => out.push(unquote_ident(text).to_ascii_lowercase()),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod code_for_reading_tests {
    use super::*;

    #[test]
    fn comments_and_blank_code_lines_go_and_quoted_text_keeps_every_byte() {
        assert_eq!(
            code_for_reading("-- why\n\nBEGIN;   \n/* a\nb */ select 1; -- tail\n\nCOMMIT;\n"),
            "BEGIN;\n  select 1;\nCOMMIT;\n"
        );
        // Trailing spaces and blank lines inside a literal stay.
        assert_eq!(
            code_for_reading("insert into t values ('alpha   \n\nbeta');  \n"),
            "insert into t values ('alpha   \n\nbeta');\n"
        );
        // A dollar body and a quoted identifier, likewise.
        assert_eq!(
            code_for_reading("DO $$\n  -- keep  \n\n$$;\nselect \"a  \n\";\n"),
            "DO $$\n  -- keep  \n\n$$;\nselect \"a  \n\";\n"
        );
        // An unclosed block comment keeps its text.
        assert_eq!(
            code_for_reading("select 1; /* drop table t;"),
            "select 1;  drop table t;\n"
        );
        // CRLF: the CR goes with the line's trailing whitespace.
        assert_eq!(
            code_for_reading("select 1;\r\n-- x\r\nselect 2;\r\n"),
            "select 1;\nselect 2;\n"
        );
    }
}

#[cfg(test)]
mod ident_token_tests {
    use super::*;

    #[test]
    fn a_dollar_or_a_non_ascii_character_continues_the_identifier() {
        // `where$` and `whereé` are single identifiers to Postgres, so
        // neither statement has a WHERE clause — each deletes every row.
        for sql in [
            "DELETE FROM t where$",
            "DELETE FROM t whereé",
            "DELETE FROM t where$1",
            "DELETE FROM t WHERE中",
            "UPDATE t SET a = 1 where$",
        ] {
            let kind = classify(sql);
            assert!(
                matches!(
                    kind,
                    StatementKind::Delete { has_where: false }
                        | StatementKind::Update { has_where: false }
                ),
                "{sql}: {kind:?}"
            );
        }
        // A real WHERE beside a parameter marker or a non-ASCII column is
        // still a WHERE.
        for sql in [
            "DELETE FROM t WHERE id = $1",
            "DELETE FROM t WHERE é = 1",
            "DELETE FROM t WHERE$1 = 1",
        ] {
            let kind = classify(sql);
            let has_where = matches!(
                kind,
                StatementKind::Delete { has_where: true }
                    | StatementKind::Update { has_where: true }
            );
            // `WHERE$1` is the identifier `where$1` — no clause. The other
            // two have one.
            assert_eq!(has_where, !sql.contains("WHERE$1"), "{sql}: {kind:?}");
        }
    }

    #[test]
    fn a_quoted_destructive_function_is_still_the_call() {
        for sql in [
            "SELECT \"pg_read_file\"('/etc/passwd')",
            "SELECT pg_catalog.\"pg_read_file\"('/etc/passwd')",
            "SELECT \"pg_catalog\".\"pg_terminate_backend\"(1)",
            "SELECT \"PG_READ_FILE\"('/etc/passwd')",
        ] {
            assert_eq!(classify(sql), StatementKind::Other, "{sql}");
        }
        // The name inside a string literal is data.
        assert_eq!(classify("SELECT 'pg_read_file'"), StatementKind::Select);
    }

    #[test]
    fn a_where_inside_parentheses_is_not_the_statements_own() {
        for sql in [
            "DELETE FROM t USING (SELECT id FROM u WHERE u.x = 1) s",
            "UPDATE t SET a = (SELECT b FROM c WHERE c.id = 1)",
            "DELETE FROM t USING (SELECT ')' AS p WHERE true) s",
            "DELETE FROM t USING (SELECT 1 /* ) */ WHERE true) s",
        ] {
            assert!(
                !word_present_at_top_level(sql, "where"),
                "{sql} has no WHERE of its own"
            );
        }
        for sql in [
            "DELETE FROM t WHERE id IN (SELECT id FROM u)",
            "DELETE FROM t USING (SELECT 1) s WHERE t.id = s.id",
            "UPDATE t SET a = (1) WHERE id = 2",
        ] {
            assert!(word_present_at_top_level(sql, "where"), "{sql}");
        }
        assert_eq!(
            classify("DELETE FROM t USING (SELECT id FROM u WHERE u.x = 1) s"),
            StatementKind::Delete { has_where: false }
        );
        assert_eq!(
            classify("UPDATE t SET a = (SELECT b FROM c WHERE c.id = 1)"),
            StatementKind::Update { has_where: false }
        );
        // Behind a CTE the check stays whole-statement (see the module docs).
        assert_eq!(
            classify("WITH d AS (DELETE FROM t WHERE id = 1 RETURNING *) SELECT * FROM d"),
            StatementKind::Delete { has_where: true }
        );
    }

    #[test]
    fn ident_tokens_follow_the_lexer() {
        assert_eq!(
            ident_tokens("a$b c.d é1 $1 x=y 中$z").collect::<Vec<_>>(),
            vec!["a$b", "c", "d", "é1", "$1", "x", "y", "中$z"]
        );
        assert!(word_present("delete from t", "DELETE"));
        assert!(!word_present("delete$ from t", "delete"));
        assert!(!word_present("deleteé from t", "delete"));
        assert_eq!(
            code_tokens("SELECT \"Quoted\", plain$1 FROM \"a\"\"b\""),
            vec!["select", "quoted", "plain$1", "from", "a\"b"]
        );
    }
}

/// Given a string starting with `EXPLAIN`, return the inner statement — the
/// slice from the first statement keyword onward. Falls back to the slice after
/// the `EXPLAIN` token so recursion in `classify` always makes progress.
/// The statement an `EXPLAIN …` wraps, every EXPLAIN in front stripped
/// in a loop, never by recursion: `explain explain … select` is one
/// pass however many there are. None when stripping gets nowhere —
/// `explain8` starts with the letters but isn't the keyword — which
/// recursing on would never end (the fuzzer's first find). Pure.
fn explained(trimmed: &str) -> Option<&str> {
    let mut s = trimmed;
    loop {
        let next = strip_explain_prefix(s).trim_start();
        if next.len() >= s.len() {
            return None;
        }
        let first: String = next
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect::<String>()
            .to_ascii_lowercase();
        if first != "explain" {
            return Some(next);
        }
        s = next;
    }
}

fn strip_explain_prefix(s: &str) -> &str {
    const STMT_KW: &[&str] = &[
        "select", "insert", "update", "delete", "with", "values", "table",
    ];
    let bytes = s.as_bytes();
    let mut after_explain = 0usize;
    // Every EXPLAIN before the first other word goes in one pass.
    let mut leading = true;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = s[start..i].to_ascii_lowercase();
            if word == "explain" && leading {
                after_explain = i;
            } else if STMT_KW.contains(&word.as_str()) {
                return &s[start..];
            } else {
                leading = false;
            }
        } else {
            i += 1;
        }
    }
    &s[after_explain..]
}

#[cfg(test)]
mod tests {

    /// The fuzzer's first find: `explain8` starts with EXPLAIN's letters,
    /// the stripper saw no EXPLAIN word, and classify recursed on the same
    /// text until the stack ran out. And a long run of EXPLAINs is a loop,
    /// not a recursion as deep as the run.
    #[test]
    fn explain_like_words_and_long_runs_of_explain_end() {
        for sql in ["explain8", "EXPLAIN_x", "explainfoo(1)", "explain"] {
            assert_eq!(classify(sql), StatementKind::Other, "{sql}");
        }
        let many = "explain ".repeat(200_000) + "delete from t";
        assert_eq!(classify(&many), StatementKind::Delete { has_where: false });
        // No statement keyword after them: still one pass, not one per
        // EXPLAIN over the whole text.
        let merge = "explain ".repeat(200_000) + "merge into t using s on true";
        assert_eq!(classify(&merge), StatementKind::Other);
        assert_eq!(
            classify("EXPLAIN ANALYZE DELETE FROM t WHERE id = 1"),
            StatementKind::Delete { has_where: true }
        );
        assert_eq!(
            classify("explain (costs off) select 1"),
            StatementKind::Select
        );
    }

    /// `U&"…"` names a function or GUC with unicode escapes that Postgres
    /// decodes and this classifier doesn't: `U&"pg_\0074erminate_backend"`
    /// is `pg_terminate_backend`. Found by the 2026-10-20 MCP review, which
    /// ran it through `query` against a real server.
    #[test]
    fn unicode_escaped_names_are_opaque_not_safe() {
        for sql in [
            r#"SELECT U&"pg_\0074erminate_backend"(pg_backend_pid())"#,
            r#"select u&"pg_\0072ead_file"('/etc/hostname')"#,
            r#"SELECT U&"pg_!0072ead_file" UESCAPE '!' ('/etc/hostname')"#,
            r#"SELECT U&'\0041' AS a"#,
        ] {
            assert_eq!(classify(sql), StatementKind::Other, "{sql}");
        }
        for sql in [
            r#"SELECT U&"set_\0063onfig"('default_transaction_read_only', 'off', false)"#,
            r#"SET U&"default_transaction_read_\006Fnly" = off"#,
        ] {
            assert!(attempts_read_only_escape(sql), "{sql}");
        }
        // Plain spellings are unaffected; `&` alone is an operator.
        assert_eq!(classify("SELECT 1 & 3, 'U&x'"), StatementKind::Select);
        assert!(!attempts_read_only_escape("SELECT a FROM \"U&t\""));
    }

    use super::*;

    #[test]
    fn a_personal_safety_toml_that_does_not_parse_falls_back_to_read_only_and_says_why() {
        let (cfg, warning) = SafetyConfig::parse_personal("[default]\nread_only = \"nope\"\n");
        assert!(cfg.default.read_only, "a broken file must fail closed");
        let warning = warning.expect("a parse failure is reported, not swallowed");
        assert!(warning.contains("safety.toml"), "{warning}");

        let (cfg, warning) = SafetyConfig::parse_personal("[default]\nread_only = false\n");
        assert!(!cfg.default.read_only);
        assert_eq!(warning, None);
    }

    /// A key written like a target (`"demo/ledger"`) can never match a
    /// database name: accepted by the parser, so said, not ignored.
    #[test]
    fn a_key_that_is_not_a_target_is_said_to_match_nothing() {
        let text = "[databases.\"demo/ledger\"]\nread_only = false\n\
                    [databases.\"a/b/c/ledger\"]\nread_only = false\n\
                    [databases.\"demo/\"]\nread_only = false\n\
                    [databases.ledger]\nread_only = true\n";
        let (cfg, warning) = SafetyConfig::parse_personal(text);
        assert_eq!(cfg.unmatchable_keys(), ["a/b/c/ledger", "demo/"]);
        let warning = warning.expect("an unmatchable key is reported");
        assert!(
            warning.contains("[databases.\"a/b/c/ledger\"], [databases.\"demo/\"] match nothing"),
            "{warning}"
        );
        assert!(
            !warning.contains("[databases.\"demo/ledger\"],"),
            "{warning}"
        );
        let refused = crate::query::apply::check_patch(&cfg, "ledger", "SELECT 1", false)
            .unwrap_err()
            .why;
        assert!(
            refused.contains("a/b/c/ledger"),
            "the refusal says why it was ignored: {refused}"
        );
    }

    #[test]
    fn a_qualified_key_applies_in_its_environment_alone() {
        let text = "[databases.ledger]\nread_only = true\nstatement_timeout_ms = 1\n\
                    [databases.\"demo/ledger\"]\nread_only = false\nstatement_timeout_ms = 2\n\
                    [databases.\"demo/demo-b/ledger\"]\nread_only = false\nstatement_timeout_ms = 3\n";
        let (cfg, warning) = SafetyConfig::parse_personal(text);
        assert_eq!(warning, None);
        let timeout = |c: &SafetyConfig| c.profile_for("ledger").statement_timeout_ms;
        // Placed nowhere, or elsewhere: the bare name.
        assert_eq!(timeout(&cfg), 1);
        assert!(cfg.profile_for("ledger").read_only);
        assert_eq!(timeout(&cfg.scoped("live", Some("demo-b"))), 1);
        // In demo: ENV/DATABASE, and ENV/SERVER/DATABASE on its server.
        assert_eq!(timeout(&cfg.scoped("demo", Some("demo-a"))), 2);
        assert_eq!(timeout(&cfg.scoped("demo", None)), 2);
        assert_eq!(timeout(&cfg.scoped("demo", Some("demo-b"))), 3);
        assert_eq!(
            cfg.scoped("demo", Some("demo-b"))
                .entry_key("ledger")
                .as_deref(),
            Some("demo/demo-b/ledger")
        );
        // A scope replaces the last one, and unscoped drops it.
        let moved = cfg.scoped("demo", Some("demo-b")).scoped("live", None);
        assert_eq!(timeout(&moved), 1);
        assert_eq!(timeout(&cfg.scoped("demo", None).unscoped()), 1);
        // Another database is untouched: [default].
        assert_eq!(cfg.scoped("demo", None).entry_key("other"), None);
        assert_eq!(
            cfg.scoped("demo", None).read_only_origin("ledger"),
            ReadOnlyOrigin {
                personal: false,
                personal_own_entry: true,
                project: None
            }
        );
    }

    #[test]
    fn a_key_is_within_a_wider_one_for_the_same_database() {
        assert_eq!(parse_key("ledger"), Some((None, None, "ledger")));
        assert_eq!(
            parse_key("demo/b/ledger"),
            Some((Some("demo"), Some("b"), "ledger"))
        );
        assert_eq!(parse_key("demo//ledger"), None);
        assert!(key_within("demo/b/ledger", "ledger"));
        assert!(key_within("demo/b/ledger", "demo/ledger"));
        assert!(key_within("demo/ledger", "demo/ledger"));
        assert!(!key_within("ledger", "demo/ledger"));
        assert!(!key_within("live/ledger", "demo/ledger"));
        assert!(!key_within("demo/a/ledger", "demo/b/ledger"));
        assert!(!key_within("demo/other", "ledger"));
        assert!(!key_within("x/y/z/ledger", "ledger"));
    }

    #[test]
    fn a_databases_table_is_quoted_when_it_has_to_be() {
        assert_eq!(databases_table("ledger"), "[databases.ledger]");
        assert_eq!(
            databases_table("demo/ledger"),
            "[databases.\"demo/ledger\"]"
        );
        assert_eq!(databases_table("a\"b"), "[databases.\"a\\\"b\"]");
        let (cfg, _) = SafetyConfig::parse_personal(&format!(
            "{}\nread_only = false\n",
            databases_table("a\"b/l")
        ));
        assert!(
            cfg.databases.contains_key("a\"b/l"),
            "{:?}",
            cfg.databases.keys()
        );
    }

    #[test]
    fn classifies_basic_statements() {
        assert_eq!(classify("SELECT * FROM users"), StatementKind::Select);
        assert_eq!(classify("INSERT INTO t VALUES (1)"), StatementKind::Insert);
        assert_eq!(classify("TRUNCATE TABLE audit"), StatementKind::Truncate);
        assert_eq!(classify("DROP TABLE legacy"), StatementKind::Drop);
        assert_eq!(
            classify("ALTER TABLE t ADD COLUMN c int"),
            StatementKind::AlterDdl
        );
    }

    #[test]
    fn delete_distinguishes_where_clause() {
        assert_eq!(
            classify("DELETE FROM users WHERE id = 5"),
            StatementKind::Delete { has_where: true }
        );
        assert_eq!(
            classify("delete from users"),
            StatementKind::Delete { has_where: false }
        );
    }

    #[test]
    fn update_distinguishes_where_clause() {
        assert_eq!(
            classify("UPDATE t SET x = 1"),
            StatementKind::Update { has_where: false }
        );
        assert_eq!(
            classify("UPDATE t SET x = 1 WHERE id = 2"),
            StatementKind::Update { has_where: true }
        );
    }

    #[test]
    fn ignores_leading_comments_and_whitespace() {
        assert_eq!(
            classify("  -- cleanup job\n  DELETE FROM sessions"),
            StatementKind::Delete { has_where: false }
        );
        assert_eq!(
            classify("/* nightly */ TRUNCATE staging"),
            StatementKind::Truncate
        );
    }

    #[test]
    fn explain_analyze_classifies_the_inner_statement() {
        // The EXPLAIN footgun: ANALYZE on a DML executes it.
        assert_eq!(
            classify("EXPLAIN ANALYZE DELETE FROM t WHERE id = 1"),
            StatementKind::Delete { has_where: true }
        );
        assert_eq!(
            classify("EXPLAIN (FORMAT JSON) SELECT 1"),
            StatementKind::Select
        );
    }

    #[test]
    fn cte_fronting_a_delete_is_treated_as_a_delete() {
        assert_eq!(
            classify("WITH old AS (SELECT id FROM t) DELETE FROM t USING old"),
            StatementKind::Delete { has_where: false }
        );
        assert_eq!(
            classify("WITH x AS (SELECT 1) SELECT * FROM x"),
            StatementKind::Select
        );
    }

    #[test]
    fn comment_hidden_keyword_does_not_fool_classifier() {
        // `where` only appears inside a comment — not a real WHERE clause.
        assert_eq!(
            classify("DELETE FROM t -- where id = 1"),
            StatementKind::Delete { has_where: false }
        );
    }

    #[test]
    fn default_guards_block_the_dangerous_things() {
        let p = SafetyProfile::default();
        assert_eq!(guard_for(&p, StatementKind::Select), Guard::Allow);
        assert_eq!(guard_for(&p, StatementKind::Drop), Guard::Block);
        assert_eq!(
            guard_for(&p, StatementKind::Delete { has_where: false }),
            Guard::Block
        );
        assert_eq!(
            guard_for(&p, StatementKind::Delete { has_where: true }),
            Guard::Confirm
        );
        assert_eq!(guard_for(&p, StatementKind::Truncate), Guard::Confirm);
    }

    #[test]
    fn evaluate_wraps_writes_and_flags_read_only() {
        let cfg = SafetyConfig::default();
        let d = evaluate(&cfg, "anydb", "DELETE FROM t WHERE id = 1");
        assert_eq!(d.kind, StatementKind::Delete { has_where: true });
        assert_eq!(d.guard, Guard::Confirm);
        assert!(d.wrap_in_tx, "DML should be wrapped in a transaction");
        assert!(d.blocked_by_read_only, "default profile is read-only");

        let s = evaluate(&cfg, "anydb", "SELECT 1");
        assert!(!s.wrap_in_tx);
        assert!(!s.blocked_by_read_only);
        assert_eq!(s.guard, Guard::Allow);
    }

    #[test]
    fn split_statements_separates_on_semicolons_outside_strings() {
        let sql = "begin; insert into t values ('a;b'); update t set x = 1; commit";
        let parts = split_statements(sql);
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], "begin");
        assert_eq!(parts[1], "insert into t values ('a;b')");
        assert_eq!(parts[2], "update t set x = 1");
        assert_eq!(parts[3], "commit");
    }

    #[test]
    fn split_statements_keeps_dollar_quoted_body_intact() {
        // The `;` inside the plpgsql body must NOT split the statement —
        // otherwise the body fragments get mis-classified (e.g. a bare
        // `DELETE FROM t` → Block) and a valid CREATE FUNCTION is refused.
        let sql = "CREATE FUNCTION f() RETURNS void AS $$ BEGIN DELETE FROM t; END; $$ LANGUAGE plpgsql; SELECT 1";
        let parts = split_statements(sql);
        assert_eq!(parts.len(), 2);
        assert_eq!(
            parts[0],
            "CREATE FUNCTION f() RETURNS void AS $$ BEGIN DELETE FROM t; END; $$ LANGUAGE plpgsql"
        );
        assert_eq!(parts[1], "SELECT 1");
        // And the whole thing classifies as DDL, not a delete.
        assert_eq!(classify(&parts[0]), StatementKind::AlterDdl);
    }

    #[test]
    fn split_statements_handles_tagged_dollar_quotes() {
        // `$func$` tag, and a `$1` positional param that must NOT be
        // mistaken for a dollar-quote opener.
        let sql = "CREATE FUNCTION g(int) RETURNS int AS $func$ SELECT $1; $func$ LANGUAGE sql; DROP TABLE t";
        let parts = split_statements(sql);
        assert_eq!(parts.len(), 2);
        assert!(parts[0].contains("SELECT $1;"));
        assert_eq!(parts[1], "DROP TABLE t");
    }

    #[test]
    fn strip_comments_leaves_dashes_inside_dollar_body_alone() {
        // A `--` inside a dollar-quoted body is data, not a comment.
        let out = strip_sql_comments("SELECT $$ a -- b\n c $$");
        assert!(out.contains("a -- b"), "got: {out:?}");
    }

    #[test]
    fn split_statements_keeps_comments_and_skips_empty_segments() {
        // Empty segments (`;;;`) are dropped; comments are not — they stay
        // attached to the statement whose segment they fall in.
        let sql = "-- header\nselect 1;\n\n/* block */\nselect 2;;;";
        let parts = split_statements(sql);
        assert_eq!(
            parts,
            vec![
                "-- header\nselect 1".to_string(),
                "/* block */\nselect 2".to_string()
            ]
        );
        assert_eq!(classify(&parts[1]), StatementKind::Select);
    }

    // --- lexer: the security-review reproductions ------------------------

    /// The reproduction. `$` after an identifier character is an identifier
    /// character to Postgres, not a dollar-quote opener. The old splitter read
    /// `$b$` as opening a quote, swallowed the rest of the script into a
    /// fragment starting `SELECT`, classified it `Select` -> `Allow`, and let
    /// the `DROP` through.
    #[test]
    fn dollar_inside_an_identifier_does_not_open_a_dollar_quote() {
        let sql = "SELECT 1; SELECT 1 AS a$b$c; DROP TABLE users";
        let parts = split_statements(sql);
        assert_eq!(
            parts,
            vec![
                "SELECT 1".to_string(),
                "SELECT 1 AS a$b$c".to_string(),
                "DROP TABLE users".to_string(),
            ]
        );
        let kinds: Vec<StatementKind> = parts.iter().map(|s| classify(s)).collect();
        assert_eq!(
            kinds,
            vec![
                StatementKind::Select,
                StatementKind::Select,
                StatementKind::Drop
            ]
        );
    }

    /// The second reproduction. `--` inside a quoted identifier is part of the
    /// name; the old comment stripper treated it as a line comment and ate the
    /// rest of the line, including the `"` that would have re-balanced things.
    #[test]
    fn a_comment_marker_inside_a_quoted_identifier_is_part_of_the_name() {
        let sql = r#"SELECT 1; SELECT * FROM "a--b"; DROP TABLE users"#;
        let parts = split_statements(sql);
        assert_eq!(
            parts,
            vec![
                "SELECT 1".to_string(),
                r#"SELECT * FROM "a--b""#.to_string(),
                "DROP TABLE users".to_string(),
            ]
        );
        let kinds: Vec<StatementKind> = parts.iter().map(|s| classify(s)).collect();
        assert_eq!(
            kinds,
            vec![
                StatementKind::Select,
                StatementKind::Select,
                StatementKind::Drop
            ]
        );
        // And the stripper agrees - it runs off the same scanner.
        assert_eq!(strip_sql_comments(sql), sql);
    }

    /// The third reproduction. To Postgres every byte from 0x80 up continues
    /// an identifier, so `é$b$c` is one identifier and the `$b$` in it opens
    /// nothing. Treating the identifier as ending at the `é` made the `$`
    /// look free-standing: `$b$` opened a dollar-quote, the `DROP` landed
    /// inside the body, and the whole script classified `Select` -> `Allow`.
    #[test]
    fn a_non_ascii_identifier_byte_does_not_end_the_identifier() {
        // `é` is two UTF-8 bytes, `中` three — both must behave the same.
        for name in ["é", "中"] {
            let sql =
                format!("SELECT 1; SELECT 1 AS {name}$b$c; DROP TABLE users; SELECT 1 AS x$b$y");
            let parts = split_statements(&sql);
            assert_eq!(
                parts,
                vec![
                    "SELECT 1".to_string(),
                    format!("SELECT 1 AS {name}$b$c"),
                    "DROP TABLE users".to_string(),
                    "SELECT 1 AS x$b$y".to_string(),
                ],
                "{name}: expected four statements"
            );
            let kinds: Vec<StatementKind> = parts.iter().map(|s| classify(s)).collect();
            assert_eq!(
                kinds,
                vec![
                    StatementKind::Select,
                    StatementKind::Select,
                    StatementKind::Drop,
                    StatementKind::Select,
                ],
                "{name}: the DROP must classify as Drop"
            );
            // And the guard that consumes the classification blocks it.
            assert_eq!(
                guard_for(&SafetyProfile::default(), kinds[2]),
                Guard::Block,
                "{name}: Drop is Block by default"
            );
        }
    }

    /// The same byte class drives the `E'…'` guard. `éE'…'` is an identifier
    /// followed by an *ordinary* string literal — the `E` continues the name,
    /// so backslash escapes are off. Postgres agrees: it reports the whole
    /// `'\''; DROP TABLE users; --'` as one token, so this is one statement
    /// and the `DROP` in it is literal text, not a statement to run.
    #[test]
    fn a_non_ascii_byte_before_e_keeps_it_an_ordinary_string() {
        let sql = r"SELECT 1 AS éE'\''; DROP TABLE users; --'";
        assert_eq!(split_statements(sql), vec![sql.to_string()]);
        assert_eq!(classify(sql), StatementKind::Select);
        // The span is a plain String, not an EscapeString: nothing in the
        // script is a dollar-quote or an escape literal.
        let kinds: Vec<SpanKind> = scan(sql).into_iter().map(|s| s.kind).collect();
        assert_eq!(kinds, vec![SpanKind::Code, SpanKind::String]);
        // An ASCII letter before the `E` still ends the identifier the same
        // way, so this is about the byte class and not about `E` itself.
        assert_eq!(
            split_statements(r"SELECT 1 AS aE'\''; DROP TABLE users; --'").len(),
            1
        );
    }

    #[test]
    fn a_line_comment_ends_at_a_carriage_return_too() {
        // Postgres ends `--` at `\r` as well as `\n`. A CR-terminated comment
        // must not swallow the statement that follows it.
        let sql = "SELECT 1; -- note\rDROP TABLE users";
        let parts = split_statements(sql);
        assert_eq!(
            parts,
            vec![
                "SELECT 1".to_string(),
                "-- note\rDROP TABLE users".to_string()
            ]
        );
        // The comment rides along, but it ends at the `\r` — so the `DROP`
        // after it is code the classifier sees.
        assert_eq!(classify(&parts[1]), StatementKind::Drop);
        // CRLF is unaffected: the comment ends at the `\r`, both bytes stay.
        assert_eq!(split_statements("SELECT 1; -- note\r\nSELECT 2").len(), 2);
    }

    /// `$` is an identifier-*continue* byte to Postgres, so `a$e` is one
    /// identifier and the `e` in it cannot introduce an `E'…'` escape string.
    /// Reading it as one made `\'` an escaped quote instead of a closing one,
    /// so the literal ran on to the end of the script and swallowed the
    /// `DELETE` — the whole thing lexed as a single `Select`. The server
    /// disagrees: it reports `type "a$e" does not exist`, which is only
    /// reachable if `a$e` is an identifier and `'\'` a complete literal.
    #[test]
    fn a_dollar_inside_an_identifier_does_not_start_an_escape_string() {
        let sql = r"SELECT a$e'\';DELETE FROM t;--'";
        let parts = split_statements(sql);
        assert_eq!(
            parts,
            vec![r"SELECT a$e'\'".to_string(), "DELETE FROM t".to_string()],
            "the DELETE must be its own statement"
        );
        // The trailing `--'` is a comment, not a third statement — and an
        // unqualified DELETE is `Block` by default.
        assert_eq!(
            classify(&parts[1]),
            StatementKind::Delete { has_where: false }
        );
        assert_eq!(
            guard_for(&SafetyProfile::default(), classify(&parts[1])),
            Guard::Block
        );
        // And the verifier vouches for the split rather than refusing it.
        assert_eq!(split_verified(sql).unwrap(), parts);
    }

    // --- comments belong to the statement they sit in ---------------------

    #[test]
    fn a_planner_hint_survives_the_split() {
        // `/*+ … */` is pg_hint_plan input, not decoration. Both callers run
        // the statements `split_verified` returns, so dropping the comment
        // here would silently change the plan the server picks.
        let sql = "/*+ IndexScan(t idx) */ SELECT * FROM t; SELECT 2";
        let parts = split_statements(sql);
        assert_eq!(
            parts,
            vec![
                "/*+ IndexScan(t idx) */ SELECT * FROM t".to_string(),
                "SELECT 2".to_string(),
            ]
        );
        // The classifier is unaffected — it reads code spans, not comments.
        assert_eq!(classify(&parts[0]), StatementKind::Select);
        assert_eq!(split_verified(sql).unwrap(), parts);
    }

    #[test]
    fn a_comment_only_segment_is_not_a_statement() {
        // Keeping comments must not turn a trailing `-- note` into a bare
        // statement: it would classify `Other` and demand confirmation.
        assert_eq!(
            split_statements("SELECT 1; -- trailing note"),
            vec!["SELECT 1".to_string()]
        );
        assert_eq!(
            split_statements("/* leading */ ; SELECT 1"),
            vec!["SELECT 1".to_string()]
        );
        assert_eq!(
            split_statements("-- nothing but a comment"),
            Vec::<String>::new()
        );
        // A comment attaches to the statement that follows it in its segment.
        assert_eq!(
            split_statements("-- header\nSELECT 1"),
            vec!["-- header\nSELECT 1".to_string()]
        );
    }

    #[test]
    fn a_statement_ending_in_a_line_comment_still_verifies() {
        // The re-join has to use `";\n"`, the separator the callers execute
        // with. Joined with a bare `";"` the separator lands *inside* the
        // trailing line comment, the canonical forms diverge, and a perfectly
        // ordinary script is refused.
        let sql = "SELECT 1 -- why\n; SELECT 2";
        let parts = split_verified(sql).expect("must not be refused");
        assert_eq!(
            parts,
            vec!["SELECT 1 -- why".to_string(), "SELECT 2".to_string()]
        );
    }

    // --- lexer: the rest of the constructs -------------------------------

    #[test]
    fn a_semicolon_inside_a_quoted_identifier_is_not_a_separator() {
        let sql = r#"SELECT * FROM "a;b""#;
        assert_eq!(split_statements(sql), vec![sql.to_string()]);
    }

    #[test]
    fn doubled_quote_escapes_inside_a_quoted_identifier() {
        // `"a""b;c"` is the single identifier `a"b;c`.
        let sql = r#"SELECT * FROM "a""b;c"; DROP TABLE users"#;
        assert_eq!(
            split_statements(sql),
            vec![
                r#"SELECT * FROM "a""b;c""#.to_string(),
                "DROP TABLE users".to_string(),
            ]
        );
    }

    #[test]
    fn escape_strings_honour_backslash_escapes() {
        // In `E'...'` a `\'` does NOT close the literal, so the `;` stays
        // inside it and the whole thing is one statement.
        let sql = r"SELECT E'a\'; DROP TABLE users --' AS x";
        assert_eq!(split_statements(sql), vec![sql.to_string()]);
        assert_eq!(classify(sql), StatementKind::Select);
        // A lower-case `e` prefix behaves the same.
        assert_eq!(split_statements(r"SELECT e'a\'; b' ; SELECT 2").len(), 2);
    }

    #[test]
    fn an_e_that_ends_an_identifier_does_not_start_an_escape_string() {
        // `date'2020-01-01'` is a typed literal: the `e` belongs to `date`, so
        // this is an ordinary string and `\` is not an escape.
        let sql = r"SELECT date'2020-01-01'; SELECT 2";
        assert_eq!(split_statements(sql).len(), 2);
    }

    #[test]
    fn block_comments_nest() {
        let sql = "SELECT 1 /* outer /* inner */ still comment */, 2; SELECT 3";
        assert_eq!(
            split_statements(sql),
            vec![
                "SELECT 1 /* outer /* inner */ still comment */, 2".to_string(),
                "SELECT 3".to_string()
            ]
        );
    }

    #[test]
    fn comment_markers_inside_a_string_literal_are_data() {
        let sql = "SELECT '-- not a comment', '/* nor this */'; SELECT 2";
        assert_eq!(split_statements(sql).len(), 2);
        assert_eq!(strip_sql_comments(sql), sql);
    }

    #[test]
    fn a_positional_parameter_is_not_a_dollar_quote() {
        let sql = "SELECT * FROM t WHERE id = $1; DROP TABLE users";
        let parts = split_statements(sql);
        assert_eq!(parts.len(), 2);
        assert_eq!(classify(&parts[1]), StatementKind::Drop);
    }

    #[test]
    fn a_tag_that_is_not_an_identifier_does_not_open_a_dollar_quote() {
        // `$9x$` is not a legal dollar-quote tag (digit lead), so the `;`
        // after it still separates statements.
        let sql = "SELECT $9x$ ; DROP TABLE users";
        let parts = split_statements(sql);
        assert_eq!(parts.len(), 2);
        assert_eq!(classify(&parts[1]), StatementKind::Drop);
    }

    #[test]
    fn a_multibyte_tag_opens_a_dollar_quote_as_postgres_does() {
        // `$é$` and `$函数$` are legal tags (`dolq_start` takes every byte
        // from 0x80 up), so the `;` inside is data and the body stays whole.
        for tag in ["$é$", "$函数$", "$_é1$"] {
            let sql = format!("DO {tag} BEGIN PERFORM 1; END {tag}; DROP TABLE users");
            let parts = split_statements(&sql);
            assert_eq!(parts.len(), 2, "{tag}: {parts:?}");
            assert!(parts[0].ends_with(tag), "{tag}: {parts:?}");
            assert_eq!(classify(&parts[1]), StatementKind::Drop);
        }
        // A digit still cannot lead, multibyte or not.
        let parts = split_statements("SELECT $1é$ ; DROP TABLE users");
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn the_scanner_tiles_the_input_exactly() {
        // Every byte belongs to exactly one span, in order - the property the
        // two consumers rely on to stay in agreement.
        for sql in [
            r#"SELECT 'a', "b--c", $t$ d; $t$, E'\'' /* x /* y */ z */ -- tail"#,
            "SELECT 1; DROP TABLE t",
            "",
            "'unterminated",
        ] {
            let spans = scan(sql);
            let mut at = 0usize;
            for s in &spans {
                assert_eq!(s.start, at, "gap or overlap in {sql:?}");
                at = s.end;
            }
            assert_eq!(at, sql.len(), "spans must reach the end of {sql:?}");
        }
    }

    // --- split_verified: fail closed ------------------------------------

    #[test]
    fn split_verified_accepts_an_ordinary_script() {
        let sql = "SELECT 1; -- note\nUPDATE t SET x = 1 WHERE id = 2;";
        assert_eq!(
            split_verified(sql).unwrap(),
            vec![
                "SELECT 1".to_string(),
                "-- note\nUPDATE t SET x = 1 WHERE id = 2".to_string(),
            ]
        );
    }

    #[test]
    fn split_verified_refuses_an_unterminated_quote() {
        // The lexer cannot know where this statement ends, so it must not
        // pretend to: guards computed from guessed boundaries approve the
        // wrong statements.
        for sql in [
            "SELECT 1; SELECT 'oops",
            r#"SELECT 1; SELECT * FROM "oops"#,
            "SELECT 1; SELECT $t$ oops",
            "SELECT 1; /* oops",
        ] {
            let err = split_verified(sql).unwrap_err();
            assert!(
                matches!(err, SplitError::Unterminated(_)),
                "{sql:?} should be refused as unterminated, got {err:?}"
            );
            assert_eq!(err.to_string(), SPLIT_REFUSAL);
        }
    }

    #[test]
    fn split_verified_rejoin_preserves_a_dollar_quoted_body_byte_for_byte() {
        // The batch paths execute the RE-JOIN, not the original buffer, so a
        // function body — semicolons, comment markers, blank lines and all —
        // has to survive the round trip unchanged.
        let body = "\nBEGIN\n  -- a comment; with a semicolon\n  RETURN 'a''b';\nEND\n";
        let sql = format!(
            "SELECT 1;\nCREATE FUNCTION f() RETURNS text AS $fn${body}$fn$ LANGUAGE plpgsql;"
        );
        let parts = split_verified(&sql).unwrap();
        assert_eq!(parts.len(), 2);
        assert!(
            parts[1].contains(&format!("$fn${body}$fn$")),
            "the body must survive verbatim, got {:?}",
            parts[1]
        );
        let rejoined = join_verified(&parts);
        assert!(rejoined.contains(&format!("$fn${body}$fn$")));
    }

    #[test]
    fn split_verified_rejoin_drops_only_separators() {
        // Separators and empty segments go; comments stay with their
        // statement, including a trailing one that ends the segment.
        let sql = "SELECT 1; /* x */ SELECT 2 -- tail\n; SELECT 3";
        let parts = split_verified(sql).unwrap();
        assert_eq!(
            parts,
            vec![
                "SELECT 1".to_string(),
                "/* x */ SELECT 2 -- tail".to_string(),
                "SELECT 3".to_string()
            ]
        );
        // Every statement still classifies off its code, not its comments.
        assert!(parts.iter().all(|s| classify(s) == StatementKind::Select));
    }

    // --- classifier gaps the security review found -----------------------

    #[test]
    fn select_into_is_a_write_not_a_read() {
        // `SELECT … INTO t2 …` creates and fills a table. Allowing it because
        // the statement starts `SELECT` is the whole failure mode.
        for sql in [
            "SELECT * INTO new_users FROM users",
            "select id, email into temp_dump from users where id < 100",
            "WITH x AS (SELECT 1) SELECT * INTO dump FROM x",
        ] {
            assert_eq!(classify(sql), StatementKind::Other, "{sql}");
            assert!(classify(sql).is_write(), "{sql}");
        }
        // …and the default guard says Confirm + rollback-able transaction.
        let cfg = SafetyConfig::default();
        let d = evaluate(&cfg, "db", "SELECT * INTO new_users FROM users");
        assert_eq!(d.guard, Guard::Confirm);
        assert!(d.wrap_in_tx);
    }

    #[test]
    fn into_inside_a_literal_does_not_make_a_select_a_write() {
        // The keyword only counts where Postgres would read it as one.
        assert_eq!(
            classify("SELECT * FROM t WHERE note = 'into the woods'"),
            StatementKind::Select
        );
        assert_eq!(classify(r#"SELECT * FROM "into""#), StatementKind::Select);
    }

    #[test]
    fn server_control_functions_are_blocked_on_a_read_only_profile() {
        let read_only = SafetyConfig::default();
        assert!(read_only.default.read_only, "fixture: read-only default");
        let mut writable = SafetyConfig::default();
        writable.default.read_only = false;
        for sql in [
            "SELECT pg_wal_replay_pause()",
            "select pg_wal_replay_resume()",
            "SELECT pg_promote()",
            "SELECT pg_promote(true, 60)",
            "SELECT pg_create_physical_replication_slot('s')",
            "SELECT pg_create_logical_replication_slot('s', 'pgoutput')",
            "SELECT pg_copy_logical_replication_slot('a', 'b')",
            "SELECT pg_drop_replication_slot('s')",
            "SELECT pg_replication_slot_advance('s', '0/0')",
            "SELECT pg_switch_wal()",
            "SELECT pg_create_restore_point('x')",
            "SELECT pg_backup_start('x')",
            "SELECT pg_start_backup('x')",
            "SELECT pg_stat_reset()",
            "SELECT pg_stat_reset_shared('bgwriter')",
            "SELECT pg_stat_statements_reset()",
            "SELECT pg_replication_origin_create('o')",
            "SELECT pg_logical_emit_message(true, 'p', 'm')",
            "SELECT * FROM pg_logical_slot_get_changes('s', NULL, NULL)",
            "SELECT * FROM pg_logical_slot_get_binary_changes('s', NULL, NULL)",
            "SELECT pg_sync_replication_slots()",
            "SELECT \"pg_promote\"()",
            "SELECT pg_catalog.pg_promote()",
            "WITH x AS (SELECT pg_drop_replication_slot('s')) SELECT * FROM x",
        ] {
            assert_eq!(classify(sql), StatementKind::Other, "{sql}");
            let d = evaluate(&read_only, "db", sql);
            assert!(d.server_control && d.guard == Guard::Block, "{sql}: {d:?}");
            // Writable: an ordinary Confirm, like any other non-read.
            let d = evaluate(&writable, "db", sql);
            assert!(
                !d.server_control && d.guard == Guard::Confirm,
                "{sql}: {d:?}"
            );
        }
        // Reads that only look like them.
        for sql in [
            "SELECT * FROM pg_replication_slots",
            "SELECT * FROM pg_replication_origin_status",
            "SELECT pg_get_wal_replay_pause_state()",
            "SELECT pg_is_wal_replay_paused()",
            "SELECT stats_reset FROM pg_stat_bgwriter",
            "SELECT * FROM pg_logical_slot_peek_changes('s', NULL, NULL)",
            "SELECT * FROM pg_stat_get_replication_slot('s')",
            "SELECT * FROM audit WHERE fn = 'pg_promote'",
        ] {
            assert_eq!(classify(sql), StatementKind::Select, "{sql}");
            let d = evaluate(&read_only, "db", sql);
            assert!(!d.server_control && d.guard == Guard::Allow, "{sql}: {d:?}");
        }
    }

    #[test]
    fn destructive_functions_are_not_plain_selects() {
        for sql in [
            "SELECT pg_terminate_backend(1234)",
            "select pg_cancel_backend(pid) from pg_stat_activity",
            "SELECT pg_reload_conf()",
            "SELECT lo_import('/etc/passwd')",
            "SELECT lo_export(1, '/tmp/out')",
            "SELECT lo_from_bytea(0, '\\x4869')",
            "SELECT lo_put(16400, 0, 'x')",
            "SELECT lo_unlink(16400)",
            "SELECT lo_creat(-1)",
            "SELECT lo_create(0)",
            "SELECT lowrite(fd, 'x') FROM t",
            "SELECT lo_truncate(fd, 0) FROM t",
            "SELECT lo_truncate64(fd, 0) FROM t",
            "SELECT pg_read_file('/etc/passwd')",
            "SELECT pg_ls_dir('/')",
            "SELECT * FROM dblink('dbname=x', 'select 1') AS t(a int)",
            "SELECT dblink_connect('c', 'dbname=postgres')",
            "SELECT dblink_send_query('c', 'select 1')",
            "SELECT pg_file_write('/tmp/x', 'y', false)",
            // These run the query in the string, whatever it calls.
            "SELECT query_to_xml('select pg_cancel_backend(0)', true, false, '')",
            "SELECT * FROM ts_stat('select 1')",
            "SELECT cursor_to_xml('c', 1, true, false, '')",
            "SELECT * FROM crosstab('select 1, 2, 3') AS t(a int, b int)",
            "SELECT * FROM connectby('t', 'id', 'parent', '1', 0) AS t(id int)",
        ] {
            assert_eq!(classify(sql), StatementKind::Other, "{sql}");
        }
        // Names that merely start like one are reads.
        for sql in [
            "SELECT dblink_id, dblink_queue FROM jobs",
            "SELECT * FROM pg_file_settings",
        ] {
            assert_eq!(classify(sql), StatementKind::Select, "{sql}");
        }
        // Confirm, not Allow — the guard table's `other`.
        let cfg = SafetyConfig::default();
        assert_eq!(
            evaluate(&cfg, "db", "SELECT pg_terminate_backend(1)").guard,
            Guard::Confirm
        );
        // A column merely *named* like one, in a literal, is still a read.
        assert_eq!(
            classify("SELECT * FROM audit WHERE fn = 'pg_terminate_backend'"),
            StatementKind::Select
        );
    }

    #[test]
    fn copy_to_program_is_a_write() {
        // Already covered by the `_ => Other` arm, pinned here because it is
        // arbitrary shell execution and must never drift into Select.
        for sql in [
            "COPY t TO PROGRAM 'sh -c \"rm -rf /\"'",
            "COPY t FROM PROGRAM 'curl evil'",
        ] {
            assert_eq!(classify(sql), StatementKind::Other, "{sql}");
            assert!(classify(sql).is_write(), "{sql}");
        }
    }

    // --- read-only cannot be turned off from inside the session -----------

    #[test]
    fn read_only_cannot_be_flipped_from_inside_the_session() {
        let cfg = SafetyConfig::default();
        assert!(cfg.default.read_only, "the default profile is read-only");
        for sql in [
            "SET default_transaction_read_only = off",
            "set default_transaction_read_only to false",
            "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
            "SET TRANSACTION READ WRITE",
            "RESET default_transaction_read_only",
            "RESET ALL",
            "DISCARD ALL",
            "BEGIN READ WRITE",
            "START TRANSACTION READ WRITE",
        ] {
            let d = evaluate(&cfg, "db", sql);
            assert!(d.read_only_escape, "{sql} should be an escape attempt");
            assert_eq!(d.guard, Guard::Block, "{sql} must be blocked");
        }
    }

    #[test]
    fn tightening_or_reading_the_setting_is_not_an_escape() {
        for sql in [
            "SET default_transaction_read_only = on",
            "SET default_transaction_read_only TO true",
            "BEGIN READ ONLY",
            "BEGIN",
            "SET statement_timeout = 5000",
            "SHOW default_transaction_read_only",
        ] {
            assert!(
                !attempts_read_only_escape(sql),
                "{sql} should not count as an escape"
            );
        }
    }

    #[test]
    fn the_escape_guard_only_applies_while_the_profile_is_read_only() {
        // On a writable profile there is nothing to protect: the statement
        // falls back to its ordinary category guard.
        let mut cfg = SafetyConfig::default();
        cfg.default.read_only = false;
        let d = evaluate(&cfg, "db", "SET default_transaction_read_only = off");
        assert!(!d.read_only_escape);
        assert_eq!(d.guard, Guard::Confirm, "the `other` guard, as before");
    }

    /// A writable profile in a read-only session (`:readonly on`, a
    /// standby's pin) blocks the escape too, and the server-control
    /// calls; a writable session under it doesn't.
    #[test]
    fn a_read_only_session_blocks_the_escape_whatever_the_profile() {
        let mut cfg = SafetyConfig::default();
        cfg.default.read_only = false;
        for sql in [
            "SET default_transaction_read_only = off",
            "BEGIN READ WRITE",
            "SELECT set_config('default_transaction_read_only', 'off', false)",
        ] {
            let d = evaluate_in_session(&cfg, "db", sql, true);
            assert!(d.read_only_escape, "{sql}");
            assert_eq!(d.guard, Guard::Block, "{sql}");
            assert!(
                !evaluate_in_session(&cfg, "db", sql, false).read_only_escape,
                "{sql}"
            );
        }
        let d = evaluate_in_session(&cfg, "db", "SELECT pg_stat_reset()", true);
        assert!(d.server_control);
        assert_eq!(d.guard, Guard::Block);
    }

    #[test]
    fn an_escape_hidden_mid_script_still_blocks_the_batch() {
        // The batch path takes the most restrictive guard across statements,
        // so a `SET … = off` tucked between two reads blocks the whole script.
        let cfg = SafetyConfig::default();
        let sql = "SELECT 1; SET default_transaction_read_only = off; SELECT 2";
        let worst = split_verified(sql)
            .unwrap()
            .iter()
            .map(|s| evaluate(&cfg, "db", s).guard)
            .max_by_key(|g| match g {
                Guard::Allow => 0,
                Guard::Confirm => 1,
                Guard::Block => 2,
            });
        assert_eq!(worst, Some(Guard::Block));
    }

    #[test]
    fn per_database_overrides_with_partial_config() {
        let toml = r#"
            [default]
            statement_timeout_ms = 60000

            [databases.prod]
            read_only = true

            [databases.prod.guards]
            truncate = "block"
        "#;
        let cfg: SafetyConfig = toml::from_str(toml).expect("parse safety config");

        // Default profile: explicit timeout, everything else from defaults.
        assert_eq!(cfg.default.statement_timeout_ms, 60_000);
        assert!(cfg.default.read_only);

        // prod: the guards table is partial — truncate overridden, the rest
        // fall back to defaults.
        let prod = cfg.profile_for("prod");
        assert_eq!(prod.guards.truncate, Guard::Block);
        assert_eq!(prod.guards.delete, Guard::Confirm);
        assert_eq!(prod.guards.drop, Guard::Block);

        // Unlisted database falls back to the default profile.
        let other = cfg.profile_for("scratch");
        assert_eq!(other.statement_timeout_ms, 60_000);
    }

    #[test]
    fn clean_mode_defaults_to_truncate() {
        let cfg = SafetyConfig::default();
        assert_eq!(cfg.default.clean_mode, crate::dbunit::CleanMode::Truncate);
        // Absent from TOML → default Truncate.
        let cfg: SafetyConfig = toml::from_str("[databases.prod]\nread_only = true\n").unwrap();
        assert_eq!(
            cfg.profile_for("prod").clean_mode,
            crate::dbunit::CleanMode::Truncate
        );
    }

    #[test]
    fn changes_schema_detects_ddl_only() {
        assert!(changes_schema("CREATE TABLE foo (id int)"));
        assert!(changes_schema("ALTER TABLE bar ADD COLUMN baz text"));
        assert!(changes_schema("DROP TABLE qux"));
        // DML and TRUNCATE don't change structure.
        assert!(!changes_schema("INSERT INTO t VALUES (1)"));
        assert!(!changes_schema("DELETE FROM t WHERE id = 1"));
        assert!(!changes_schema("TRUNCATE t"));
        assert!(!changes_schema("SELECT * FROM t"));
        // A mixed batch where ANY statement is DDL counts.
        assert!(changes_schema(
            "INSERT INTO t VALUES (1); ALTER TABLE t ADD c int"
        ));
    }

    #[test]
    fn merge_is_treated_as_a_write_not_select() {
        // MERGE (PG15+) can INSERT/UPDATE/DELETE — it must never reach
        // Guard::Allow as a SELECT does.
        let k = classify("MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN DELETE");
        assert_eq!(k, StatementKind::Other);
        assert!(k.is_write());
        let cfg = SafetyConfig::default();
        let d = evaluate(
            &cfg,
            "db",
            "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN DELETE",
        );
        assert_ne!(d.guard, Guard::Allow, "MERGE must be guarded, not allowed");
    }

    #[test]
    fn unterminated_block_comment_does_not_hide_a_write() {
        // An unclosed `/*` must not swallow a trailing destructive verb
        // and downgrade the statement to a harmless SELECT.
        let k = classify("WITH x AS (SELECT 1) /* note\nINSERT INTO logs SELECT * FROM x");
        assert_eq!(
            k,
            StatementKind::Insert,
            "write behind an unclosed comment must still classify as a write"
        );
        // A normal closed comment still strips cleanly.
        assert_eq!(classify("SELECT 1 /* harmless */"), StatementKind::Select);
    }

    #[test]
    fn clean_mode_parses_per_database_override() {
        let toml = r#"
            [databases.legacy]
            clean_mode = "delete_from"
        "#;
        let cfg: SafetyConfig = toml::from_str(toml).expect("parse safety config");
        assert_eq!(
            cfg.profile_for("legacy").clean_mode,
            crate::dbunit::CleanMode::DeleteFrom
        );
        // Unlisted db still defaults to Truncate.
        assert_eq!(
            cfg.profile_for("other").clean_mode,
            crate::dbunit::CleanMode::Truncate
        );
    }

    #[test]
    fn describe_reads_as_an_operator_facing_phrase() {
        assert_eq!(StatementKind::Select.describe(), "SELECT");
        assert_eq!(StatementKind::Insert.describe(), "INSERT");
        assert_eq!(
            StatementKind::Update { has_where: false }.describe(),
            "UPDATE without WHERE"
        );
        assert_eq!(
            StatementKind::Update { has_where: true }.describe(),
            "UPDATE with WHERE"
        );
        assert_eq!(
            StatementKind::Delete { has_where: false }.describe(),
            "DELETE without WHERE"
        );
        assert_eq!(
            StatementKind::Delete { has_where: true }.describe(),
            "DELETE with WHERE"
        );
        assert_eq!(StatementKind::Truncate.describe(), "TRUNCATE");
        assert_eq!(StatementKind::Drop.describe(), "DROP");
        assert_eq!(StatementKind::AlterDdl.describe(), "ALTER / DDL");
        assert_eq!(StatementKind::Other.describe(), "other statement");
    }

    #[test]
    fn describe_never_leaks_debug_braces() {
        // The bug this exists to stop: `format!("{:?}", kind)` on a
        // struct-like variant (e.g. `Delete { has_where: false }`) puts
        // Rust's `Debug` syntax straight in front of the user.
        let all = [
            StatementKind::Select,
            StatementKind::Insert,
            StatementKind::Update { has_where: false },
            StatementKind::Update { has_where: true },
            StatementKind::Delete { has_where: false },
            StatementKind::Delete { has_where: true },
            StatementKind::Truncate,
            StatementKind::Drop,
            StatementKind::AlterDdl,
            StatementKind::Other,
        ];
        for kind in all {
            let d = kind.describe();
            assert!(
                !d.contains('{') && !d.contains('}'),
                "describe() leaked Debug syntax for {kind:?}: {d:?}"
            );
        }
    }

    #[test]
    fn statement_keywords_are_sorted_lowercase_and_unique() {
        // `unrecognised_statement_word` binary-searches the list.
        let mut sorted = STATEMENT_KEYWORDS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, STATEMENT_KEYWORDS);
        assert!(STATEMENT_KEYWORDS
            .iter()
            .all(|k| k.chars().all(|c| c.is_ascii_lowercase())));
    }

    #[test]
    fn every_keyword_classify_knows_is_a_statement_keyword() {
        for sql in [
            "select 1",
            "table t",
            "values (1)",
            "show all",
            "insert into t values (1)",
            "update t set a = 1",
            "delete from t",
            "truncate t",
            "drop table t",
            "alter table t add c int",
            "create table t ()",
            "comment on table t is 'x'",
            "grant select on t to r",
            "revoke select on t from r",
            "reindex table t",
            "vacuum",
            "analyze",
            "analyse",
            "cluster t",
            "refresh materialized view v",
            "merge into t using s on true when matched then delete",
            "do $$ begin end $$",
            "call p()",
            "explain select 1",
            "with x as (select 1) select * from x",
            "begin",
            "commit",
            "rollback",
            "set search_path = x",
            "copy t to stdout",
            "listen c",
            "lock table t",
        ] {
            assert_eq!(unrecognised_statement_word(sql), None, "{sql}");
        }
    }

    #[test]
    fn a_typo_d_leading_word_is_reported_as_typed() {
        assert_eq!(
            unrecognised_statement_word("selec 1;"),
            Some("selec".into())
        );
        assert_eq!(
            unrecognised_statement_word("  SELCT * from t"),
            Some("SELCT".into())
        );
        assert_eq!(
            unrecognised_statement_word("-- note\n/* x */ updte t set a = 1"),
            Some("updte".into())
        );
        // Case doesn't make a keyword unknown.
        assert_eq!(unrecognised_statement_word("SeLeCt 1"), None);
        // Not opening with a word: nothing to call a typo.
        assert_eq!(unrecognised_statement_word("(select 1)"), None);
        assert_eq!(unrecognised_statement_word(""), None);
        assert_eq!(unrecognised_statement_word("   "), None);
    }

    #[test]
    fn an_unrecognised_statement_stays_guarded() {
        // The wording changes; the safety invariant does not.
        assert_eq!(classify("selec 1"), StatementKind::Other);
        let d = evaluate(&SafetyConfig::default(), "db", "selec 1");
        assert_eq!(d.guard, Guard::Confirm);
    }
}
