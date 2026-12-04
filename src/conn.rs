//! Connection specs, DSN parsing, and the live `tokio-postgres` connection.
//!
//! `Dsn::parse` is pure and tested. `connect_and_bootstrap` / `run_query` do
//! the async I/O — kept thin. Plain TCP for now; TLS (RDS) is a follow-up.

use crate::grid::Grid;
use std::fmt;
use std::sync::Arc;

/// A parsed `postgres://` connection string. Its `Debug` leaves the
/// password out, so a `{:?}` in a log line can't leak it.
#[derive(Clone, PartialEq, Eq)]
pub struct Dsn {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub password: Option<String>,
    pub dbname: String,
    pub params: Vec<(String, String)>,
    /// Optional SSH-tunnel target. Set from the URL param
    /// `ssh_tunnel=[user@]host[:port]` or from a project-config
    /// `Connection.ssh_tunnel`. When present, `connect_and_bootstrap`
    /// opens the tunnel first and rewrites the wire connect to
    /// `127.0.0.1:<local-port>`.
    pub ssh_tunnel: Option<crate::tunnel::SshTunnelSpec>,
}

impl fmt::Debug for Dsn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let params: Vec<(&str, &str)> = self
            .params
            .iter()
            .map(|(k, v)| {
                let v = if k.eq_ignore_ascii_case("password") {
                    "<redacted>"
                } else {
                    v.as_str()
                };
                (k.as_str(), v)
            })
            .collect();
        f.debug_struct("Dsn")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("dbname", &self.dbname)
            .field("params", &params)
            .field("ssh_tunnel", &self.ssh_tunnel)
            .finish()
    }
}

/// A server-side notice (the unified shape we surface for any
/// `RAISE NOTICE` / `RAISE WARNING` / `RAISE INFO` from a function,
/// trigger, or DO block). Plain data — App stores recent ones and
/// renders them in the status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeMsg {
    pub severity: String,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
}

/// A message's severity as the protocol's non-localized word (`FATAL`,
/// `NOTICE`, …) when the server sent one (9.6+), else the localized
/// field: under a non-English `lc_messages` the latter is a translation
/// (`SCHWERWIEGEND`), which [`NoticeMsg::ends_session`] would not know.
/// Pure.
pub fn severity_word(parsed: Option<tokio_postgres::error::Severity>, localized: &str) -> String {
    parsed.map_or_else(|| localized.to_string(), |s| s.to_string())
}

impl NoticeMsg {
    /// A `FATAL` or `PANIC`: not a notice but the error the server ends
    /// the session with, sent unasked as the connection closes. Pure.
    pub fn ends_session(&self) -> bool {
        matches!(self.severity.as_str(), "FATAL" | "PANIC")
    }
}

/// One LISTEN/NOTIFY arrival: the channel the operator
/// subscribed to with `LISTEN <chan>`, the publisher's backend
/// pid, and the payload (often empty). Surfaced in
/// `Mode::Notifications` (the `N` panel) — App stores a ring
/// buffer of recent ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationMsg {
    pub channel: String,
    pub pid: i32,
    pub payload: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DsnError {
    /// No `scheme://` prefix.
    MissingScheme,
    /// Scheme is something other than `postgres` / `postgresql`.
    BadScheme(String),
    /// Nothing after the scheme.
    MissingHost,
    /// The `:port` component didn't parse as a `u16`.
    BadPort(String),
    /// `sslmode=<value>` (trimmed, lowercased) wasn't one of the
    /// recognised modes. A typo or wrong separator here must never
    /// fall through to a weaker mode — see `apply_ssl_mode`.
    UnknownSslMode(String),
    /// `sslmode` given twice with different values. pgman used the
    /// first, libpq the last: `?sslmode=disable&sslmode=verify-full`
    /// meant no TLS to one and verified TLS to the other.
    ConflictingSslMode,
    /// A `[` host with no closing `]`, something other than `:port`
    /// after the `]`, or an empty `[]`. Left to the resolver, a
    /// half-bracketed host failed as a DNS lookup.
    BadBracketedHost(String),
}

impl fmt::Display for DsnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DsnError::MissingScheme => write!(f, "missing 'postgres://' scheme"),
            DsnError::BadScheme(s) => write!(f, "unsupported scheme {s:?} (expected postgres)"),
            DsnError::MissingHost => write!(f, "no host in connection string"),
            DsnError::BadPort(p) => write!(f, "invalid port {p:?}"),
            DsnError::UnknownSslMode(v) => write!(
                f,
                "unknown sslmode {v:?} — use one of disable, allow, prefer, require, verify-ca, verify-full"
            ),
            DsnError::ConflictingSslMode => {
                write!(f, "sslmode is given twice with different values — keep one")
            }
            DsnError::BadBracketedHost(h) => write!(
                f,
                "malformed bracketed host {h:?} — write an IPv6 host as [::1] or [::1]:5432"
            ),
        }
    }
}

impl std::error::Error for DsnError {}

/// A failed query — the human-readable message plus, when Postgres
/// sent one, the 1-indexed character position of the syntax error
/// within the submitted SQL. The position lets the editor jump the
/// cursor to the offending token.
///
/// Display elides the position so existing call sites that just
/// `.to_string()` keep working unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueryErr {
    pub msg: String,
    pub position: Option<u32>,
    /// Rich fields extracted from the server-side `DbError` when
    /// the error came from Postgres. All `None` for non-Postgres
    /// failures (TLS, IO, our own validation) or when the server
    /// didn't populate the field. Surfaced by the "rich error
    /// overlay" key (`Ctrl-E` after a failure).
    pub detail: Option<QueryErrDetail>,
}

/// Postgres `DbError` fields worth showing in a rich overlay.
/// Mirrors the libpq error message anatomy: a one-line summary
/// (in `msg`) plus optional `detail` / `hint` / `where` /
/// affected-object identifiers (`schema`, `table`, `column`,
/// `constraint`, `data_type`) for FK / constraint / type errors.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueryErrDetail {
    /// Five-letter SQLSTATE code (`23505` = unique_violation, …).
    pub code: Option<String>,
    /// `ERROR` / `FATAL` / `PANIC` / etc.
    pub severity: Option<String>,
    /// Secondary message providing more context.
    pub detail: Option<String>,
    /// Operator-actionable hint.
    pub hint: Option<String>,
    /// `where:` context — the call site that raised it.
    pub r#where: Option<String>,
    pub schema: Option<String>,
    pub table: Option<String>,
    pub column: Option<String>,
    pub data_type: Option<String>,
    pub constraint: Option<String>,
}

impl QueryErrDetail {
    /// A `FATAL` or `PANIC` the statement got back instead of a result
    /// (`pg_terminate_backend` is 57P01 `terminating connection due to
    /// administrator command`): the server ended the session with it, as
    /// [`NoticeMsg::ends_session`] says of one that arrives unasked. Pure.
    pub fn ends_session(&self) -> bool {
        matches!(self.severity.as_deref(), Some("FATAL" | "PANIC"))
    }
}

impl QueryErr {
    /// Build a position-less error — for non-Postgres failures (TLS,
    /// IO, our own validation).
    pub fn msg(msg: impl Into<String>) -> Self {
        Self {
            msg: msg.into(),
            position: None,
            detail: None,
        }
    }
}

impl From<tokio_postgres::Error> for QueryErr {
    fn from(e: tokio_postgres::Error) -> Self {
        let db = e.as_db_error();
        let position = db.and_then(|d| d.position()).map(|p| match p {
            tokio_postgres::error::ErrorPosition::Original(n)
            | tokio_postgres::error::ErrorPosition::Internal { position: n, .. } => *n,
        });
        let detail = db.map(|d| QueryErrDetail {
            code: Some(d.code().code().to_string()),
            // The English word whatever `lc_messages` says, so
            // `ends_session` reads it.
            severity: Some(severity_word(d.parsed_severity(), d.severity())),
            detail: d.detail().map(str::to_string),
            hint: d.hint().map(str::to_string),
            r#where: d.where_().map(str::to_string),
            schema: d.schema().map(str::to_string),
            table: d.table().map(str::to_string),
            column: d.column().map(str::to_string),
            data_type: d.datatype().map(str::to_string),
            constraint: d.constraint().map(str::to_string),
        });
        // When DbError carries a message itself, prefer it (no `db
        // error: ERROR:` wrapping) so the message line is clean.
        // Fall through to the default Display for non-server errors.
        let msg = db
            .map(|d| d.message().to_string())
            .unwrap_or_else(|| e.to_string());
        // A read-only refusal (SQLSTATE 25006) is explained by the
        // caller, which knows why the session is read-only — the
        // profile, a standby, `:readonly on`, or none of pgman's doing
        // (`explain_read_only_refusal`).
        Self {
            msg,
            position,
            detail,
        }
    }
}

/// The read-only explanation when there is no `safety.toml` to point at:
/// read-only is the built-in default, and the fix is to write the file.
/// Shared by the server-side refusal hint (SQLSTATE `25006`) and the
/// client-side escape refusal (`:readonly off`,
/// `app::read_only_escape_refusal`), so the two paths cannot drift.
pub const READ_ONLY_DEFAULT_HINT: &str = "read-only by default · pgman --init-config writes safety.toml; set read_only = false for this database";

/// The two halves of a read-only refusal's explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReadOnlyHint {
    /// The `hint:` line appended to the message — what the footer and
    /// `--batch` stderr show. Names `safety.toml` but never its full
    /// path: at 80 columns a path made the footer three rows and was
    /// cut anyway.
    footer: String,
    /// Where the setting lives, full path and all, for the F2 overlay
    /// (and `--batch`, which prints the detail's hint) — `None` when
    /// there is no file to point at.
    detail: Option<String>,
}

/// Why a session is read-only, as far as pgman knows — what a
/// read-only refusal (SQLSTATE `25006`) is explained by. The server's
/// message is the same whatever the reason, so the caller, which knows
/// the session, says which ([`ReadOnlyCause::for_session`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOnlyCause {
    /// The server is a standby (`pg_is_in_recovery()`): it refuses
    /// every write, whatever pgman's settings say.
    Standby,
    /// An environment lists the server as a replica, and pgman opened
    /// the session read-only for it.
    ReplicaPin,
    /// pgman's safety profile for the database: `read_only = true` set
    /// `default_transaction_read_only = on` at connect. `safety_toml`
    /// is the personal file when it exists; without one the profile is
    /// the built-in default.
    Profile {
        safety_toml: Option<std::path::PathBuf>,
    },
    /// [`Self::Profile`], where this project's `.pgman/pgman.toml`
    /// turned `read_only` on in `block` (`[safety.databases.<db>]` or
    /// `[safety.default]`) — and `personal` when the personal side has
    /// it on as well.
    Project {
        safety_toml: Option<std::path::PathBuf>,
        personal: bool,
        block: String,
    },
    /// `:readonly on` in this session.
    Toggle,
    /// `--target` opened it read-only, for the reason given (a protected
    /// environment, no `--primary`).
    Target(String),
    /// None of pgman's settings: a `SET`, `BEGIN READ ONLY`, or the
    /// role's or database's `default_transaction_read_only` — or, when
    /// `standby_unknown`, a standby pgman didn't ask about.
    Elsewhere { standby_unknown: bool },
}

impl ReadOnlyCause {
    /// The cause for a session on `db`: a standby first (nothing pgman
    /// changes lifts it), then a replica pin, the profile, `:readonly
    /// on`, and otherwise none of pgman's. `in_recovery` is `None` when
    /// the server wasn't asked (`--batch`). Pure — the caller checks
    /// whether `safety.toml` exists.
    pub fn for_session(
        cfg: &crate::safety::SafetyConfig,
        db: &str,
        safety_toml: Option<std::path::PathBuf>,
        in_recovery: Option<bool>,
        replica_pin: bool,
        toggle_on: bool,
    ) -> Self {
        if in_recovery == Some(true) {
            Self::Standby
        } else if replica_pin {
            Self::ReplicaPin
        } else if cfg.profile_for(db).read_only {
            let origin = cfg.read_only_origin(db);
            match origin.project {
                Some(block) => Self::Project {
                    safety_toml,
                    personal: origin.personal,
                    block,
                },
                None => Self::Profile { safety_toml },
            }
        } else if toggle_on {
            Self::Toggle
        } else {
            Self::Elsewhere {
                standby_unknown: in_recovery.is_none(),
            }
        }
    }
}

/// The footer's half of a read-only refusal on a standby.
pub const READ_ONLY_STANDBY_HINT: &str =
    "the server is a standby (in recovery) and refuses every write · connect to its primary to write";

/// Hint for a read-only-transaction refusal (SQLSTATE `25006`): why the
/// session is read-only, rather than leaving the operator to guess —
/// and never `safety.toml` unless the profile is what made it so. For
/// the profile: `safety.toml` and its key when the file exists (its
/// full path goes to the detail, not the one-row footer), and
/// [`READ_ONLY_DEFAULT_HINT`] when the profile is the built-in default
/// — naming a file that is not there sent the operator looking for it.
/// Pure — pattern-matched on the SQLSTATE code, falling back to the
/// message text when the server didn't populate `detail` (e.g. a
/// `simple_query` error path that skips it).
fn read_only_refusal_hint(
    detail: Option<&QueryErrDetail>,
    msg: &str,
    cause: &ReadOnlyCause,
) -> Option<ReadOnlyHint> {
    let is_read_only_refusal = detail.and_then(|d| d.code.as_deref()) == Some("25006")
        || msg.to_ascii_lowercase().contains("read-only transaction");
    if !is_read_only_refusal {
        return None;
    }
    let hint = |footer: &str, detail: Option<String>| ReadOnlyHint {
        footer: footer.to_string(),
        detail,
    };
    Some(match cause {
        ReadOnlyCause::Standby => hint(READ_ONLY_STANDBY_HINT, None),
        ReadOnlyCause::ReplicaPin => hint(
            "read-only: the environment lists this server as a replica · connect to its primary to write",
            None,
        ),
        ReadOnlyCause::Profile { safety_toml: None } => hint(READ_ONLY_DEFAULT_HINT, None),
        ReadOnlyCause::Profile {
            safety_toml: Some(path),
        } => hint(
            READ_ONLY_FILE_HINT,
            Some(format!(
                "read_only = true in {} · set read_only = false for this database there and restart pgman to write",
                path.display()
            )),
        ),
        ReadOnlyCause::Project {
            safety_toml,
            personal,
            block,
        } => {
            // Who else holds it read-only: nobody, safety.toml, or the
            // built-in default (no safety.toml yet).
            let (also, personal_detail) = match (personal, safety_toml) {
                (false, _) => (String::new(), String::new()),
                (true, Some(path)) => (
                    "safety.toml and ".to_string(),
                    format!("\nread_only = true in {} too", path.display()),
                ),
                (true, None) => (
                    "default and by ".to_string(),
                    "\npgman --init-config writes safety.toml, where read_only = false is needed too"
                        .to_string(),
                ),
            };
            ReadOnlyHint {
                footer: format!(
                    "read-only by {also}.pgman/pgman.toml ({block}) — see docs/configuration.md"
                ),
                detail: Some(format!(
                    "read_only = true in this project's .pgman/pgman.toml {block} · set read_only = false \
                     there and restart pgman to write (safety.toml can't loosen it){personal_detail}"
                )),
            }
        }
        ReadOnlyCause::Toggle => hint("read-only by :readonly on · :readonly off to write", None),
        ReadOnlyCause::Target(why) => hint(&format!("read-only by --target: {why}"), None),
        ReadOnlyCause::Elsewhere { standby_unknown } => hint(
            if *standby_unknown {
                READ_ONLY_ELSEWHERE_OR_STANDBY_HINT
            } else {
                READ_ONLY_ELSEWHERE_HINT
            },
            Some(
                "pgman's profile for this database is writable · SHOW default_transaction_read_only, \
                 SELECT pg_catalog.pg_is_in_recovery(), and the role's and database's settings \
                 (ALTER ROLE / ALTER DATABASE … SET) say where it comes from"
                    .to_string(),
            ),
        ),
    })
}

/// The footer's half of a read-only refusal when `safety.toml` exists:
/// the file by name, never its path (see [`ReadOnlyHint::footer`]).
pub const READ_ONLY_FILE_HINT: &str =
    "read-only by safety.toml (read_only) — see docs/configuration.md";

/// The footer's half of a read-only refusal that pgman's settings did
/// not cause, on a server known not to be a standby.
pub const READ_ONLY_ELSEWHERE_HINT: &str =
    "read-only, but not by pgman's safety.toml: a SET, BEGIN READ ONLY, or a role or database default";

/// [`READ_ONLY_ELSEWHERE_HINT`] where pgman didn't ask whether the
/// server is a standby (`--batch`).
pub const READ_ONLY_ELSEWHERE_OR_STANDBY_HINT: &str =
    "read-only, but not by pgman's safety.toml: a standby, a SET, BEGIN READ ONLY, or a role or database default";

/// `msg` and `detail` with a read-only refusal's explanation added: the
/// short `hint:` line on the message, the longer half in the detail's
/// hint (see [`read_only_refusal_hint`]). Anything else passes through
/// untouched. Pure.
pub fn explain_read_only_refusal(
    mut msg: String,
    mut detail: Option<QueryErrDetail>,
    cause: &ReadOnlyCause,
) -> (String, Option<QueryErrDetail>) {
    if let Some(hint) = read_only_refusal_hint(detail.as_ref(), &msg, cause) {
        msg.push('\n');
        msg.push_str("hint: ");
        msg.push_str(&hint.footer);
        if let Some(full) = hint.detail {
            attach_detail_hint(&mut detail, full);
        }
    }
    (msg, detail)
}

/// Put pgman's own `hint` into the error's detail for the F2 overlay —
/// after the server's, when it sent one. A refusal with no server
/// detail at all (the message-text fallback) gets a detail of its own.
fn attach_detail_hint(detail: &mut Option<QueryErrDetail>, hint: String) {
    let d = detail.get_or_insert_with(QueryErrDetail::default);
    d.hint = Some(match d.hint.take() {
        Some(server) => format!("{server}\n{hint}"),
        None => hint,
    });
}

impl std::fmt::Display for QueryErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for QueryErr {}

impl Dsn {
    /// Parse a `postgres://user:pass@host:port/dbname?k=v` connection string.
    ///
    /// Defaults: port `5432`, host `localhost`, dbname `postgres`.
    ///
    /// Userinfo (user/password) is split from the authority with
    /// [`split_authority`] — see that function for the exact rule that
    /// lets a password contain `/` or `@` unescaped. `user`/`password`
    /// are then percent-decoded leniently (a malformed `%XX` escape is
    /// passed through literally rather than erroring) — this matches
    /// libpq's URI-connection-string behaviour, and is the only way a
    /// password can contain a literal `?` or `#` (those can't appear
    /// raw in the authority; they start the query/fragment). `host`
    /// and `dbname` are **not** percent-decoded.
    ///
    /// Every query-param value is trimmed of surrounding whitespace.
    /// `sslmode=` is additionally validated against
    /// [`KNOWN_SSLMODES`] (case-insensitively) and normalised to its
    /// canonical lowercase form — an unrecognised value is a hard
    /// `Err(DsnError::UnknownSslMode)`, never a value that quietly
    /// falls through to a weaker mode at connect time.
    ///
    /// An IPv6 host is written in brackets (`[::1]`, `[::1]:5433`), as
    /// in any URL; `host` holds it without them (see `split_host_port`
    /// and, for the way back, [`host_port`]).
    pub fn parse(dsn: &str) -> Result<Dsn, DsnError> {
        let dsn = dsn.trim();
        let (scheme, rest) = dsn.split_once("://").ok_or(DsnError::MissingScheme)?;
        match scheme.to_ascii_lowercase().as_str() {
            "postgres" | "postgresql" => {}
            other => return Err(DsnError::BadScheme(other.to_string())),
        }
        if rest.is_empty() {
            return Err(DsnError::MissingHost);
        }

        let (userinfo, hostport, path_and_query) = split_authority(rest);
        // A `#fragment` isn't meaningful for a postgres DSN — drop it
        // (and anything after it) before splitting path from query.
        let path_and_query = path_and_query.split('#').next().unwrap_or("");
        let (path, query) = match path_and_query.strip_prefix('/') {
            Some(after_slash) => match after_slash.split_once('?') {
                Some((p, q)) => (p, Some(q)),
                None => (after_slash, None),
            },
            None => match path_and_query.strip_prefix('?') {
                Some(q) => ("", Some(q)),
                None => ("", None),
            },
        };
        let (user, password) = match userinfo {
            Some(ui) => match ui.split_once(':') {
                Some((u, p)) => (opt(percent_decode(u)), opt(percent_decode(p))),
                None => (opt(percent_decode(ui)), None),
            },
            None => (None, None),
        };
        let (host, port) = split_host_port(hostport)?;

        let host = if host.is_empty() {
            "localhost".to_string()
        } else {
            host.to_string()
        };
        let dbname = if path.is_empty() {
            "postgres".to_string()
        } else {
            path.to_string()
        };
        // Trim whitespace off both key and value — a `?sslmode=require `
        // (trailing space) or `sslmode=require\r` (stray CR from a
        // Windows-authored `.env`/config file) is a real value some
        // sources hand us, and it shouldn't be treated as an unrecognised
        // one just because of incidental whitespace.
        let raw_params: Vec<(String, String)> = match query {
            Some(q) => q
                .split('&')
                .filter(|s| !s.is_empty())
                .map(|kv| match kv.split_once('=') {
                    Some((k, v)) => (k.trim().to_string(), v.trim().to_string()),
                    None => (kv.trim().to_string(), String::new()),
                })
                .collect(),
            None => Vec::new(),
        };

        // Split out `ssh_tunnel=` if present so the rest of the params
        // list stays Postgres-only. Parse failures fall back to "no
        // tunnel" with a tracing warning rather than failing the DSN —
        // a typo in the tunnel spec shouldn't lock the operator out of
        // a connection that might be reachable directly.
        //
        // Duplicate `ssh_tunnel=` keys: first-set-wins (whether valid
        // or not) so the resolution doesn't depend on later occurrences
        // — typical URL-param convention.
        //
        // `sslmode=` is different: unlike a stray/duplicate tunnel
        // param, a bad `sslmode` is a *security* setting, and the
        // whole point of this validation is that it must never be
        // silently swallowed — so every occurrence is validated
        // strictly and normalised to its canonical lowercase form
        // (`apply_ssl_mode` then matches on that verbatim, with no
        // further case/whitespace handling of its own).
        let mut params: Vec<(String, String)> = Vec::with_capacity(raw_params.len());
        let mut ssh_tunnel: Option<crate::tunnel::SshTunnelSpec> = None;
        let mut saw_tunnel_key = false;
        for (k, v) in raw_params {
            if k.eq_ignore_ascii_case("ssh_tunnel") {
                if saw_tunnel_key {
                    // Don't log the raw value — it's the one connection-string
                    // param that would otherwise escape redaction. The spec is
                    // host/user only (no password by design), but keeping it out
                    // of the log preserves the uniform "never log connection
                    // string contents" discipline.
                    tracing::warn!("ignoring duplicate ssh_tunnel param; first occurrence wins");
                    continue;
                }
                saw_tunnel_key = true;
                match crate::tunnel::SshTunnelSpec::parse(&v) {
                    Ok(spec) => ssh_tunnel = Some(spec),
                    Err(e) => {
                        tracing::warn!("ignoring malformed ssh_tunnel param: {e}");
                    }
                }
            } else if k.eq_ignore_ascii_case("sslmode") {
                let lower = v.to_ascii_lowercase();
                if !KNOWN_SSLMODES.contains(&lower.as_str()) {
                    return Err(DsnError::UnknownSslMode(v));
                }
                if params
                    .iter()
                    .any(|(pk, pv)| pk.eq_ignore_ascii_case("sslmode") && *pv != lower)
                {
                    return Err(DsnError::ConflictingSslMode);
                }
                params.push((k, lower));
            } else {
                params.push((k, v));
            }
        }

        Ok(Dsn {
            host,
            port,
            user,
            password,
            dbname,
            params,
            ssh_tunnel,
        })
    }

    /// A human-readable form with the password masked — safe to log or show in
    /// the UI (see CLAUDE.md "never log credentials"). Appends the SSH
    /// tunnel target when one is configured so provenance lines surface
    /// the path the operator is actually taking (no creds, just the
    /// bastion host).
    pub fn redacted(&self) -> String {
        let userinfo = match (&self.user, &self.password) {
            (Some(u), Some(_)) => format!("{u}:***@"),
            (Some(u), None) => format!("{u}@"),
            (None, _) => String::new(),
        };
        let tunnel = match &self.ssh_tunnel {
            Some(s) => format!(" via ssh://{}", s.to_display()),
            None => String::new(),
        };
        format!(
            "postgres://{userinfo}{}/{}{tunnel}",
            host_port(&self.host, self.port),
            self.dbname
        )
    }
}

/// Split a DSN authority's `host[:port]` into the host and the port
/// (5432 when absent). A bracketed host is an IPv6 literal: the
/// brackets go and the colons inside them are not a port separator.
/// An unbracketed host with more than one colon is a bare IPv6 address
/// with no port — `::1` read as host `:` port `1` was the other way
/// this went wrong.
fn split_host_port(hostport: &str) -> Result<(&str, u16), DsnError> {
    let port = |p: &str| {
        p.parse::<u16>()
            .map_err(|_| DsnError::BadPort(p.to_string()))
    };
    if let Some(inner) = hostport.strip_prefix('[') {
        let bad = || DsnError::BadBracketedHost(hostport.to_string());
        let (host, after) = inner.split_once(']').ok_or_else(bad)?;
        if host.is_empty() {
            return Err(bad());
        }
        return match after {
            "" => Ok((host, 5432)),
            _ => match after.strip_prefix(':') {
                Some(p) => Ok((host, port(p)?)),
                None => Err(bad()),
            },
        };
    }
    if hostport.contains(']') {
        return Err(DsnError::BadBracketedHost(hostport.to_string()));
    }
    if hostport.matches(':').count() > 1 {
        return Ok((hostport, 5432));
    }
    match hostport.rsplit_once(':') {
        Some((h, p)) => Ok((h, port(p)?)),
        None => Ok((hostport, 5432)),
    }
}

/// `host:port` for display and for `ssh -L`, with an IPv6 host put back
/// in the brackets `split_host_port` took off, so `::1` port 5432
/// reads `[::1]:5432`, not `::1:5432`.
pub fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn opt(s: impl Into<String>) -> Option<String> {
    let s = s.into();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Split the portion of a connection URL after `scheme://` into
/// `(userinfo, authority, path_and_query)`.
///
/// The naive "authority ends at the first `/`" rule (what both
/// `Dsn::parse` and `redact_url` used to do) breaks the moment a
/// password contains `/` or `@` — both are valid, unescaped, in a
/// postgres/JDBC password. So is `?`, and so is `#`.
///
/// The rule: the *last* `@` is the userinfo/host boundary, so an
/// unescaped `@` inside the password is absorbed into userinfo rather
/// than mistaken for the boundary; the authority then ends at the
/// first `/`, `?`, or `#` at-or-after that boundary.
///
/// What bounds the search for that `@` is the delicate part. Cutting
/// at the first `?` or `#` anywhere in the string — the previous rule
/// — mis-parses `postgres://u:p?ss@h/d`: the cut lands *before* the
/// real `@`, so the userinfo is missed entirely and `u:p` is read as
/// `host:port`. A `?` is only a query separator once the path has
/// begun, so the search runs to the first `?`/`#` that follows the
/// first `/`, and to the end of the string when there is no `/` at
/// all.
///
/// That last clause is deliberately the *unsafe-to-parse, safe-to-
/// redact* choice. In a path-less URL a `?` could equally start the
/// query (`…@host?sslmode=disable`, common) or sit inside the password
/// (`u:p?ss@host`, rare), and nothing in the string distinguishes
/// them. Scanning the whole string resolves the tie towards "it was
/// the password", because the cost of guessing wrong that way is a
/// wrongly-masked host in a log line, while guessing the other way
/// prints the password. `redact_url` closes the remaining gap outright.
///
/// Returns `authority` as `host[:port]` (userinfo already stripped)
/// and `path_and_query` as everything from the authority's end to the
/// end of the string (starting with `/`, `?`, `#`, or empty).
fn split_authority(rest: &str) -> (Option<&str>, &str, &str) {
    let at_search_end = match rest.find('/') {
        // Past the path's first `/`, a `?`/`#` really does open the
        // query — an `@` beyond it belongs to a parameter value.
        Some(p) => rest[p..]
            .find(['?', '#'])
            .map(|i| p + i)
            .unwrap_or(rest.len()),
        None => rest.len(),
    };
    let last_at = rest[..at_search_end].rfind('@');
    let search_start = last_at.map(|p| p + 1).unwrap_or(0);
    let authority_end = rest[search_start..]
        .find(['/', '?', '#'])
        .map(|i| search_start + i)
        .unwrap_or(rest.len());
    let userinfo = last_at.map(|p| &rest[..p]);
    let authority = &rest[search_start..authority_end];
    let path_and_query = &rest[authority_end..];
    (userinfo, authority, path_and_query)
}

/// Percent-decode a URI component leniently: a malformed or truncated
/// `%XX` escape (bad hex digits, or `%` with fewer than two
/// characters after it) is copied through literally rather than
/// erroring. This is credential material from a connection string,
/// not a strict URI — refusing to connect over one stray `%` would be
/// worse than leaving it un-decoded. Non-UTF8 byte sequences produced
/// by decoding (e.g. a raw `%FF`) are replaced per
/// `String::from_utf8_lossy` rather than panicking.
fn percent_decode(s: &str) -> String {
    // Byte-level throughout (no `&s[..]` string slicing) — the input
    // may be arbitrary bytes reinterpreted as UTF-8 (fuzzed / hostile
    // input), and a `%` can legitimately sit right before a multibyte
    // character. Slicing on a computed offset there would land
    // mid-codepoint and panic; comparing raw bytes never does.
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Mask inline credentials in a connection-URL-shaped string so it is
/// safe to log when it can't be parsed into a [`Dsn`] (where
/// [`Dsn::redacted`] would otherwise be used). Scrubs both forms a
/// postgres/JDBC URL can carry a secret in:
///   - userinfo: `scheme://user:pass@host` → `scheme://***@host`
///   - query param: `?password=secret` / `&pwd=…` → `password=***`
///
/// Best-effort and conservative. Used only on the logging/error path for
/// strings that failed to parse; never reconstruct a real DSN from it.
pub fn redact_url(url: &str) -> String {
    // 1. Userinfo between "://" and the authority.
    //
    // `split_authority` is the parser's rule, and it is right whenever
    // the DSN can be parsed at all — but this function's whole job is
    // the strings that could NOT be parsed, so it cannot stop there. A
    // password mixing `@`, `/` and `?` defeats any split (`u:@/?@h/d`
    // — which `@` is the delimiter?), and `split_authority` picking
    // the earlier one would leave the rest of the password in the log.
    //
    // So redaction cuts at the *last* `@` that could be a userinfo
    // boundary, falling back to the parser's answer when none does.
    // The test for "could be": a userinfo `@` is followed by the host
    // and therefore by the path's `/`, while an `@` in a query
    // parameter value sits past the path and has no `/` after it. With
    // no `/` anywhere there is no path, so the `@` cannot be inside a
    // query that follows one.
    //
    // Ties go to masking. Being wrong costs a host name in one log
    // line; being wrong the other way prints a password.
    let mut out = String::with_capacity(url.len());
    let tail = if let Some(scheme_end) = url.find("://") {
        let after = scheme_end + 3;
        out.push_str(&url[..after]);
        let rest = &url[after..];
        let (userinfo, authority, path_and_query) = split_authority(rest);
        let cut = rest
            .rfind('@')
            .filter(|at| rest[at + 1..].contains('/') || !rest[..*at].contains('/'))
            .or_else(|| userinfo.map(|u| u.len()));
        match cut {
            Some(at) => {
                out.push_str("***@");
                &rest[at + 1..]
            }
            None => {
                out.push_str(authority);
                path_and_query
            }
        }
    } else {
        url
    };
    out.push_str(tail);
    // 2. password-bearing query params.
    mask_password_params(out)
}

/// Replace the value of any `password=` / `pwd=` / `passwd=` query
/// parameter (case-insensitive key) with `***`. Indices are taken from
/// an ASCII-lowercased copy, whose byte length matches the original, so
/// they map back exactly.
fn mask_password_params(s: String) -> String {
    let lower = s.to_ascii_lowercase();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for key in ["password=", "pwd=", "passwd="] {
        let mut from = 0;
        while let Some(rel) = lower[from..].find(key) {
            let val_start = from + rel + key.len();
            let val_end = s[val_start..]
                .find('&')
                .map(|i| val_start + i)
                .unwrap_or(s.len());
            ranges.push((val_start, val_end));
            from = val_end;
        }
    }
    if ranges.is_empty() {
        return s;
    }
    ranges.sort_unstable();
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    for (vs, ve) in ranges {
        if vs < cursor {
            continue; // nested/overlapping match already covered
        }
        out.push_str(&s[cursor..vs]);
        out.push_str("***");
        cursor = ve;
    }
    out.push_str(&s[cursor..]);
    out
}

/// The databases on the server and their sizes, for the start card.
/// Sizing a database needs CONNECT on it, which RDS's own `rdsadmin`
/// never grants: only those the user may connect to are sized.
pub const BOOTSTRAP_SQL: &str = "select datname as database, \
    case when has_database_privilege(datname, 'CONNECT') \
         then pg_database_size(datname) end as size \
    from pg_database where not datistemplate order by datname";

/// A successful connection's bootstrap result.
pub struct Booted {
    pub server_version: String,
    /// `pg_is_in_recovery()`: the server is a standby (a read replica).
    /// `None` when the probe failed. Every connection asks — `:connect`
    /// and `--dsn` included, not only an environment that names a
    /// replica.
    pub in_recovery: Option<bool>,
    pub grid: Grid,
    /// The live client — handed to `App` so subsequent queries run on the
    /// same session (and the read-only / statement-timeout settings stick).
    pub client: Arc<tokio_postgres::Client>,
    /// Snapshot of the database catalog used by Tab-completion. Empty
    /// when the catalog query failed (e.g. permissions) — that just
    /// disables completion, the connection itself is still usable.
    pub schema_cache: crate::query::schema::SchemaCache,
    /// SSH tunnel keeping the connection alive when `dsn.ssh_tunnel`
    /// was set. App must hold this for as long as `client` lives —
    /// dropping the tunnel SIGTERMs the ssh subprocess, which closes
    /// the local forward and (typically) terminates the postgres
    /// connection. `None` when the connection is direct.
    pub tunnel: Option<crate::tunnel::SshTunnel>,
    /// The `FATAL` one of the bootstrap's own reads (the version probe,
    /// the database list) got back instead of its answer, and swallowed
    /// ([`session_ending_error`]): the server's reason, should the
    /// session be closed by the time the App sees it. The notice
    /// channel's close knows only that it closed.
    pub ended_by: Option<QueryErr>,
}

/// Connect to `dsn`, apply the safety session settings, then run `bootstrap_sql`
/// and return its result.
///
/// TLS is negotiated via tokio-postgres' standard SSL flow (SSLRequest →
/// server S/N → handshake or plaintext continue). The mode follows the
/// `sslmode` URL param:
///
/// - `disable`              — plaintext only
/// - `prefer` (default)     — try TLS; fall back to plaintext on N
/// - `require` / `verify-*` — TLS required; fail if server says N
///
/// Trust roots come from the OS keychain via `rustls-native-certs`,
/// falling back to the Mozilla root bundle (`webpki-roots`) so a fresh
/// container without an installed trust store still connects to RDS.
/// Drive a `tokio_postgres::Connection` and surface its async messages.
///
/// We replace the standard `tokio::spawn(connection.await)` pattern
/// with a manual `poll_message` loop so server-emitted notices —
/// `RAISE NOTICE`, `RAISE WARNING`, `RAISE INFO` from functions or
/// `DO` blocks — get a path back to the App instead of being silently
/// dropped by the standard driver. `LISTEN`/`NOTIFY` is plumbed
/// through the same path on the eventual `LISTEN/NOTIFY` feature; for
/// now we discard `Notification` messages.
///
/// Generic over the stream type so it works for both the TLS and
/// NoTls connect branches.
fn spawn_connection_driver<S, T>(
    mut connection: tokio_postgres::Connection<S, T>,
    notice_tx: tokio::sync::mpsc::UnboundedSender<NoticeMsg>,
    notification_tx: tokio::sync::mpsc::UnboundedSender<NotificationMsg>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        use std::pin::Pin;
        use std::task::Poll;
        futures::future::poll_fn(|cx| -> Poll<()> {
            loop {
                match Pin::new(&mut connection).poll_message(cx) {
                    Poll::Ready(Some(Ok(msg))) => match msg {
                        tokio_postgres::AsyncMessage::Notice(notice) => {
                            let n = NoticeMsg {
                                severity: severity_word(
                                    notice.parsed_severity(),
                                    notice.severity(),
                                ),
                                message: notice.message().to_string(),
                                detail: notice.detail().map(|s| s.to_string()),
                                hint: notice.hint().map(|s| s.to_string()),
                            };
                            let _ = notice_tx.send(n);
                        }
                        tokio_postgres::AsyncMessage::Notification(notif) => {
                            // LISTEN / NOTIFY arrival — forward into
                            // the App's notification ring via the
                            // dedicated channel.
                            let n = NotificationMsg {
                                channel: notif.channel().to_string(),
                                pid: notif.process_id(),
                                payload: notif.payload().to_string(),
                            };
                            let _ = notification_tx.send(n);
                        }
                        // `AsyncMessage` is #[non_exhaustive]; ignore
                        // anything we don't recognise.
                        _ => {}
                    },
                    Poll::Ready(Some(Err(e))) => {
                        // An error the server sent with no request
                        // waiting for it: the FATAL a terminated backend
                        // says goodbye with (`pg_terminate_backend`, a
                        // recovery conflict, an idle timeout). Its
                        // `Display` is only "db error"; the message is
                        // the reason the session ended, so it is logged
                        // and handed on — the notice channel's close
                        // tells the App the connection is gone, and
                        // this is what it says why.
                        match e.as_db_error() {
                            Some(db) => {
                                tracing::warn!(
                                    "postgres connection error: {} {}: {}",
                                    db.severity(),
                                    db.code().code(),
                                    db.message()
                                );
                                let _ = notice_tx.send(NoticeMsg {
                                    severity: severity_word(db.parsed_severity(), db.severity()),
                                    message: db.message().to_string(),
                                    detail: db.detail().map(str::to_string),
                                    hint: db.hint().map(str::to_string),
                                });
                            }
                            None => {
                                tracing::warn!("postgres connection error: {}", chain_message(&e))
                            }
                        }
                        return Poll::Ready(());
                    }
                    Poll::Ready(None) => return Poll::Ready(()),
                    Poll::Pending => return Poll::Pending,
                }
            }
        })
        .await;
    });
}

/// Connect to `dsn` and apply the safety session settings, but skip
/// the bootstrap-query + schema-cache fetch that the TUI needs. Used
/// by batch / pipe mode (`--batch`), which exits as soon as the
/// operator's SQL finishes — paying the schema-fetch cost there
/// would just delay scripted runs for nothing.
pub async fn connect_only(
    dsn: Dsn,
    read_only: bool,
    statement_timeout_ms: u64,
    notice_tx: tokio::sync::mpsc::UnboundedSender<NoticeMsg>,
    notification_tx: tokio::sync::mpsc::UnboundedSender<NotificationMsg>,
) -> Result<
    (
        Arc<tokio_postgres::Client>,
        Option<crate::tunnel::SshTunnel>,
    ),
    String,
> {
    let (client, tunnel) = connect_inner(
        dsn,
        None,
        read_only,
        statement_timeout_ms,
        notice_tx,
        notification_tx,
    )
    .await?;
    Ok((Arc::new(client), tunnel))
}

/// A read-only connection through a forward someone else already opened
/// (`tunnel::SshTunnel::open_many`): TCP goes to `127.0.0.1:<via>`,
/// while `dsn.host` stays the name TLS checks. `dsn.ssh_tunnel` must be
/// unset — the caller owns the tunnel. Notices are dropped.
/// Set the live session's `default_transaction_read_only`: every
/// transaction from the next one on opens read-only (or not). The one in
/// progress, if any, keeps what it began with — callers refuse while one
/// is open.
pub async fn set_session_read_only(
    client: &tokio_postgres::Client,
    on: bool,
) -> Result<(), String> {
    let sql = if on {
        "SET default_transaction_read_only = on"
    } else {
        "SET default_transaction_read_only = off"
    };
    client.batch_execute(sql).await.map_err(|e| {
        e.as_db_error()
            .map(|d| d.message().to_string())
            .unwrap_or_else(|| e.to_string())
    })
}

/// How long a connect waits for the server to answer — the same budget
/// the ssh tunnel gets.
pub const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

pub async fn connect_via(
    dsn: Dsn,
    via: Option<u16>,
    statement_timeout_ms: u64,
) -> Result<Arc<tokio_postgres::Client>, String> {
    if dsn.ssh_tunnel.is_some() {
        return Err("connect_via: the caller opens the tunnel".to_string());
    }
    let (notice_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let (notification_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let (client, _) = connect_inner(
        dsn,
        via,
        true,
        statement_timeout_ms,
        notice_tx,
        notification_tx,
    )
    .await?;
    Ok(Arc::new(client))
}

/// [`connect_via`], writable: for `pgman restore`'s own statements
/// (`CREATE DATABASE`, ending other sessions), on a target the caller
/// has already checked may be written to.
pub async fn connect_via_writable(
    dsn: Dsn,
    via: Option<u16>,
    statement_timeout_ms: u64,
) -> Result<Arc<tokio_postgres::Client>, String> {
    let (notice_tx, _) = tokio::sync::mpsc::unbounded_channel();
    connect_via_writable_heard(dsn, via, statement_timeout_ms, notice_tx).await
}

/// [`connect_via_writable`], with the server's notices (`RAISE NOTICE`,
/// warnings) sent to `notice_tx`: for a script whose output is part of
/// its result.
pub async fn connect_via_writable_heard(
    dsn: Dsn,
    via: Option<u16>,
    statement_timeout_ms: u64,
    notice_tx: tokio::sync::mpsc::UnboundedSender<NoticeMsg>,
) -> Result<Arc<tokio_postgres::Client>, String> {
    if dsn.ssh_tunnel.is_some() {
        return Err("connect_via_writable: the caller opens the tunnel".to_string());
    }
    let (notification_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let (client, _) = connect_inner(
        dsn,
        via,
        false,
        statement_timeout_ms,
        notice_tx,
        notification_tx,
    )
    .await?;
    Ok(Arc::new(client))
}

/// Send `token`'s cancel request: plaintext, as servers accept it, or —
/// when the session's `sslmode` requires TLS, which tokio-postgres then
/// insists on for the cancel too — over TLS without checking the
/// certificate. The request carries only the backend's cancel key, which
/// can stop that one session's statement and nothing else; verifying
/// would also need the session's root store for no gain. Before this,
/// `NoTls` failed outright under `sslmode=require` / `verify-*` (RDS),
/// so Ctrl-C / Esc never reached the server.
pub async fn cancel_query(token: &tokio_postgres::CancelToken) -> Result<(), String> {
    match token.cancel_query(tokio_postgres::NoTls).await {
        Ok(()) => Ok(()),
        Err(plain) => {
            let tls = build_tls_connector(TlsVerify::Nothing, &RootSource::Default)
                .map_err(|e| format!("{plain}; and TLS for the cancel: {e}"))?;
            token
                .cancel_query(tls)
                .await
                .map_err(|e| format!("{plain}; over TLS: {e}"))
        }
    }
}

/// The longest one of the connect's own catalog reads waits for a lock
/// (`lock_timeout`) before it gives up and the connect goes on without it.
pub const BOOTSTRAP_LOCK_TIMEOUT: &str = "2s";

/// What [`bound_lock_timeout`] did to the session's `lock_timeout`, for
/// [`restore_lock_timeout`] to undo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockBound {
    /// Left alone: it already waits no longer than the bound, or the
    /// bound failed (logged).
    Unchanged,
    /// Left alone because the session is inside a transaction (the
    /// operator's `BEGIN`): a session-level `SET` there is undone by a
    /// rollback and lasts past the reads, so the reads go unbounded.
    InTransaction,
    /// Bounded. `RESET` puts back the value the session started with
    /// (the role's, the database's, the server's or the client's): no
    /// `SET` had changed it.
    Reset,
    /// Bounded over the session's own `SET lock_timeout`: put that
    /// value back.
    Restore(String),
}

/// One round trip: the session's `lock_timeout`, where it came from, and
/// whether the session is outside a transaction (the first command of
/// its own — see `query::paging::probe_sql`); then the bound, when it is
/// outside one and waits longer than [`BOOTSTRAP_LOCK_TIMEOUT`] (or
/// forever). `OFFSET 0` keeps the old value read before the `set_config`
/// runs; `CASE` runs that only when the bound applies.
///
/// The idle test holds only because this goes as its own simple query:
/// sent in one string after a `BEGIN`, it would share that statement's
/// `statement_timestamp` and read as idle inside the transaction.
fn lock_bound_sql() -> String {
    format!(
        "SELECT old.idle, old.v, old.src, \
                CASE WHEN old.idle AND old.v::interval \
                          NOT BETWEEN interval '1 ms' AND interval '{BOOTSTRAP_LOCK_TIMEOUT}' \
                     THEN pg_catalog.set_config('lock_timeout', '{BOOTSTRAP_LOCK_TIMEOUT}', false) END \
         FROM (SELECT pg_catalog.statement_timestamp() = pg_catalog.transaction_timestamp() AS idle, \
                      pg_catalog.current_setting('lock_timeout') AS v, \
                      (SELECT source FROM pg_catalog.pg_settings WHERE name = 'lock_timeout') AS src \
               OFFSET 0) old"
    )
}

/// [`lock_bound_sql`]'s answer, from its four text columns. No answer
/// (the read failed) leaves it unchanged. Pure.
fn read_lock_bound(row: Option<[Option<&str>; 4]>) -> LockBound {
    let Some([idle, old, source, applied]) = row else {
        return LockBound::Unchanged;
    };
    if idle != Some("t") {
        return LockBound::InTransaction;
    }
    match (applied, old) {
        (None, _) | (_, None) => LockBound::Unchanged,
        (Some(_), Some(old)) if source == Some("session") => LockBound::Restore(old.to_string()),
        (Some(_), Some(_)) => LockBound::Reset,
    }
}

/// Bound the session's `lock_timeout` to [`BOOTSTRAP_LOCK_TIMEOUT`] for
/// pgman's own catalog reads — unless it already waits no longer than
/// that, or the session is inside a transaction ([`LockBound`]). Works on
/// a standby and in a read-only session; a failure is logged and leaves
/// it unbounded.
async fn bound_lock_timeout(client: &tokio_postgres::Client) -> LockBound {
    // Simple protocol: one round trip, no prepare.
    match client.simple_query(&lock_bound_sql()).await {
        Ok(msgs) => read_lock_bound(msgs.iter().find_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => {
                Some([0, 1, 2, 3].map(|i| r.try_get(i).ok().flatten()))
            }
            _ => None,
        })),
        Err(e) => {
            tracing::warn!("bounding lock_timeout for pgman's catalog reads failed: {e}");
            LockBound::Unchanged
        }
    }
}

/// Undo [`bound_lock_timeout`].
async fn restore_lock_timeout(client: &tokio_postgres::Client, bound: &LockBound) {
    let res = match bound {
        LockBound::Unchanged | LockBound::InTransaction => return,
        LockBound::Reset => client.batch_execute("RESET lock_timeout").await,
        LockBound::Restore(old) => client
            .query_one(
                "SELECT pg_catalog.set_config('lock_timeout', $1, false)",
                &[old],
            )
            .await
            .map(|_| ()),
    };
    if let Err(e) = res {
        tracing::warn!("restoring lock_timeout after pgman's catalog reads failed: {e}");
    }
}

/// Run `reads` — pgman's own catalog reads — with the session's
/// `lock_timeout` bounded to [`BOOTSTRAP_LOCK_TIMEOUT`], then put it back
/// before anything of the operator's runs: their statements wait for
/// locks as long as the session's own setting says. Inside a transaction
/// the reads go unbounded ([`LockBound::InTransaction`]).
///
/// The caller keeps every other statement off the session until this
/// returns (the connect: nothing else runs yet; a reload:
/// `query::paging::ExclusiveDb`). One that ran in between would wait
/// only as long as the bound — and a `BEGIN` there would put the
/// restore inside the operator's transaction, where a rollback undoes it.
pub async fn with_lock_bound<T>(
    client: &tokio_postgres::Client,
    reads: impl std::future::Future<Output = T>,
) -> (T, LockBound) {
    let bound = bound_lock_timeout(client).await;
    if bound == LockBound::InTransaction {
        tracing::info!("pgman's catalog reads run unbounded by lock_timeout: inside a transaction");
    }
    let out = reads.await;
    restore_lock_timeout(client, &bound).await;
    (out, bound)
}

/// [`with_lock_bound`], but inside a transaction `reads` never run:
/// `None`. There they would run in the operator's transaction, and one
/// the server cancels (`statement_timeout`, a permission gap) aborts it,
/// uncommitted work and all. What a reload of the schema runs.
pub async fn outside_tx_with_lock_bound<T>(
    client: &tokio_postgres::Client,
    reads: impl std::future::Future<Output = T>,
) -> Option<T> {
    let bound = bound_lock_timeout(client).await;
    if bound == LockBound::InTransaction {
        return None;
    }
    let out = reads.await;
    restore_lock_timeout(client, &bound).await;
    Some(out)
}

pub async fn connect_and_bootstrap(
    dsn: Dsn,
    read_only: bool,
    statement_timeout_ms: u64,
    bootstrap_sql: String,
    notice_tx: tokio::sync::mpsc::UnboundedSender<NoticeMsg>,
    notification_tx: tokio::sync::mpsc::UnboundedSender<NotificationMsg>,
) -> Result<Booted, String> {
    let (client, tunnel) = connect_inner(
        dsn,
        None,
        read_only,
        statement_timeout_ms,
        notice_tx,
        notification_tx,
    )
    .await?;
    let client = Arc::new(client);
    // The schema fetch skips relations under another session's ACCESS
    // EXCLUSIVE lock; this bounds what it can't see coming (a lock taken
    // between its look and its read, one on a catalog) so a connect never
    // sits at "connecting…" behind a migration.
    //
    // The version probe, the bootstrap query, and the schema-cache fetch are
    // independent reads — run them concurrently (pipelined on the one
    // connection) instead of serially, cutting time-to-interactive on a
    // high-latency / tunnelled link.
    let ((version_res, grid_res, schema_cache), _) = with_lock_bound(&client, async {
        tokio::join!(
            client.query_one(
                "SELECT pg_catalog.current_setting('server_version'), pg_catalog.pg_is_in_recovery()",
                &[]
            ),
            run_query(&client, &bootstrap_sql),
            crate::query::schema::fetch(&client),
        )
    })
    .await;
    let (version_row, version_err) = match version_res {
        Ok(row) => (Some(row), None),
        Err(e) => (None, Some(QueryErr::from(e))),
    };
    let ended_by = session_ending_error([version_err, grid_res.as_ref().err().cloned()]);
    let server_version = version_row
        .as_ref()
        .and_then(|row| row.try_get::<usize, String>(0).ok())
        .unwrap_or_else(|| "unknown".to_string());
    let in_recovery = version_row
        .as_ref()
        .and_then(|row| row.try_get::<usize, bool>(1).ok());
    // A standby is pinned read-only however it was reached
    // (`App::note_server_role`); make the session say so too, as a
    // read-only profile's does, before any statement of the operator's
    // can run. Then a standby promoted under pgman, or a `SET … = off`
    // that got past the guard, still writes nothing while the header
    // says read-only. Recovery refuses writes anyway, so a failed SET
    // is logged, not fatal.
    if in_recovery == Some(true) && !read_only {
        if let Err(e) = set_session_read_only(&client, true).await {
            tracing::warn!("pinning the standby's session read-only failed: {e}");
        }
    }
    // The list only feeds the start card: a server that won't give it
    // up still gives the operator a connection.
    let grid = grid_res.unwrap_or_else(|e| {
        tracing::warn!("database list unavailable: {e}");
        Grid::default()
    });
    Ok(Booted {
        server_version,
        in_recovery,
        grid,
        client,
        schema_cache,
        tunnel,
        ended_by,
    })
}

/// The first of `errors` — what the bootstrap's reads got back and
/// would otherwise only log — that ended the session (a `FATAL` or
/// `PANIC`, [`QueryErrDetail::ends_session`]). Pure.
pub fn session_ending_error(
    errors: impl IntoIterator<Item = Option<QueryErr>>,
) -> Option<QueryErr> {
    errors
        .into_iter()
        .flatten()
        .find(|e| e.detail.as_ref().is_some_and(QueryErrDetail::ends_session))
}

/// Shared connect path for both `connect_only` and
/// `connect_and_bootstrap`. Opens the SSH tunnel (if any), builds the
/// `tokio_postgres::Config`, runs the handshake (TLS or NoTls
/// fallback), spawns the notice-aware connection driver, and applies
/// the read-only / statement-timeout session settings. Returns a raw
/// (non-Arc) client so callers can choose how to wrap it.
async fn connect_inner(
    dsn: Dsn,
    via: Option<u16>,
    read_only: bool,
    statement_timeout_ms: u64,
    notice_tx: tokio::sync::mpsc::UnboundedSender<NoticeMsg>,
    notification_tx: tokio::sync::mpsc::UnboundedSender<NotificationMsg>,
) -> Result<(tokio_postgres::Client, Option<crate::tunnel::SshTunnel>), String> {
    // Open the SSH tunnel (if configured) BEFORE building the
    // postgres Config — the host/port we hand to tokio-postgres point
    // at the local forward, not the real Postgres server. The tunnel
    // handle lives in `Booted` so the App keeps it alive for the
    // session.
    //
    // `spawn_blocking` because `SshTunnel::open` polls with
    // `TcpStream::connect_timeout` and `thread::sleep`, which would
    // block the tokio reactor if called inline.
    let tunnel = match dsn.ssh_tunnel.clone() {
        Some(spec) => {
            let remote_host = dsn.host.clone();
            let remote_port = dsn.port;
            let opened = tokio::task::spawn_blocking(move || {
                crate::tunnel::SshTunnel::open(&spec, &remote_host, remote_port)
            })
            .await
            .map_err(|e| format!("ssh tunnel task panicked: {e}"))??;
            tracing::info!(
                "SSH tunnel up — 127.0.0.1:{} → {}",
                opened.local_port,
                host_port(&dsn.host, dsn.port)
            );
            Some(opened)
        }
        None => None,
    };

    let mut cfg = tokio_postgres::Config::new();
    match tunnel.as_ref().map(|t| t.local_port).or(via) {
        Some(local_port) => {
            // `host` is the canonical name — used for TLS SNI and cert
            // verification — and stays as the real server we'd be
            // talking to without the tunnel. `hostaddr` overrides
            // where the TCP connection actually goes: 127.0.0.1 +
            // the local forward port. That keeps TLS-through-the-
            // tunnel working without disabling hostname checks.
            cfg.host(&dsn.host)
                .hostaddr(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
                .port(local_port)
                .dbname(&dsn.dbname);
        }
        None => {
            cfg.host(&dsn.host).port(dsn.port).dbname(&dsn.dbname);
        }
    }
    if let Some(user) = &dsn.user {
        cfg.user(user);
    }
    if let Some(password) = &dsn.password {
        cfg.password(password);
    }
    cfg.application_name(application_name(&dsn));
    // A host that drops packets would otherwise hold "connecting…" until
    // the OS gives up (75 s on macOS, minutes on Linux).
    cfg.connect_timeout(CONNECT_TIMEOUT);
    let roots = root_source(&dsn)?;
    let verify = apply_ssl_mode(&mut cfg, &dsn, &roots);

    // Connect with TLS when we can build a connector. Falling back to
    // NoTls when connector init itself fails (rare: a crypto-provider
    // or verifier build error) is allowed only where plaintext was
    // acceptable anyway — never for `require` or `verify-*`. The
    // connection driver is spawned inside each branch because its
    // stream type depends on which connector ran the handshake.
    let client = match build_tls_connector(verify, &roots) {
        Ok(connector) => {
            let (client, connection) = cfg
                .connect(connector)
                .await
                .map_err(|e| chain_message(&e))?;
            spawn_connection_driver(connection, notice_tx.clone(), notification_tx.clone());
            client
        }
        Err(tls_err) if !plaintext_fallback_allowed(verify, cfg.get_ssl_mode()) => {
            return Err(format!("TLS setup failed: {tls_err}"));
        }
        Err(tls_err) => {
            // TLS connector setup failed. Fall back to NoTls so localhost
            // / dev databases still connect; the operator will see the
            // warning in the log if they were expecting TLS.
            tracing::warn!("TLS connector init failed ({tls_err}); falling back to plaintext");
            let (client, connection) = cfg
                .connect(tokio_postgres::NoTls)
                .await
                .map_err(|e| chain_message(&e))?;
            spawn_connection_driver(connection, notice_tx.clone(), notification_tx.clone());
            client
        }
    };

    // Safety session settings — applied before any query runs.
    if read_only {
        client
            .batch_execute("SET default_transaction_read_only = on")
            .await
            .map_err(|e| chain_message(&e))?;
    }
    if statement_timeout_ms > 0 {
        client
            .batch_execute(&format!("SET statement_timeout = {statement_timeout_ms}"))
            .await
            .map_err(|e| chain_message(&e))?;
    }

    Ok((client, tunnel))
}

/// Run `sql` and collect the result into a `Grid`, handling both row-returning
/// statements (`SELECT`, `EXPLAIN`, `SHOW`, …) and non-row-returning ones
/// (`UPDATE`, `DELETE`, DDL). Non-row statements yield a single-cell grid with
/// the affected-row count.
///
/// Row-returning statements run over the *text* wire format
/// ([`stream_text_rows`]) so every column type renders as psql prints
/// it — a timestamptz, numeric, uuid, json, array, interval, bytea,
/// money or inet cell used to come back as `?` because the binary
/// path decoded only bool / int / float / text. `prepare` (Parse +
/// Describe, no execution) still supplies the column shape and decides
/// the branch; the statement executes exactly once either way. Rows
/// are capped at `grid::MAX_ROWS`; if the underlying result is larger,
/// the returned `Grid` carries `truncated: true` so the renderer can
/// surface that.
pub async fn run_statement(client: &tokio_postgres::Client, sql: &str) -> Result<Grid, QueryErr> {
    run_statement_with_origins(client, sql)
        .await
        .map(|(grid, _)| grid)
}

/// [`run_statement`], plus where each result column came from
/// ([`column_origins`]) — the editor's plain run keeps them so a cell
/// can be edited. Empty for a statement that returns no rows.
pub async fn run_statement_with_origins(
    client: &tokio_postgres::Client,
    sql: &str,
) -> Result<(Grid, Vec<Option<crate::grid::ColumnOrigin>>), QueryErr> {
    let stmt = client.prepare(sql).await.map_err(QueryErr::from)?;
    let columns = stmt.columns();
    let origins = column_origins(columns);
    if columns.is_empty() {
        let affected = client.execute(&stmt, &[]).await.map_err(QueryErr::from)?;
        let grid = Grid {
            columns: vec!["status".to_string()],
            rows: vec![vec![Some(format!("{affected} row(s) affected"))]],
            truncated: false,
        };
        Ok((grid, origins))
    } else {
        let column_names: Vec<String> = columns.iter().map(|c| c.name().to_string()).collect();
        let (rows, truncated) = stream_text_rows(client, sql, column_names.len()).await?;
        let grid = Grid {
            columns: column_names,
            rows,
            truncated,
        };
        Ok((grid, origins))
    }
}

/// Each column's table OID and attnum from the RowDescription, `None`
/// for one no table column backs. `tokio_postgres` already turns the
/// wire's zero OID into `None`; a non-positive attnum (a system column
/// such as `ctid`) is no column an UPDATE can set either.
pub(crate) fn column_origins(
    columns: &[tokio_postgres::Column],
) -> Vec<Option<crate::grid::ColumnOrigin>> {
    columns
        .iter()
        .map(|c| match (c.table_oid(), c.column_id()) {
            (Some(table_oid), Some(attnum)) if attnum > 0 => {
                Some(crate::grid::ColumnOrigin { table_oid, attnum })
            }
            _ => None,
        })
        .collect()
}

/// Stream a row-returning statement over the simple-query (text)
/// protocol into grid cells, stopping at `grid::MAX_ROWS`. Every
/// type arrives already rendered by the server — no client-side
/// decoder to be missing. Returns `(rows, truncated)`, `truncated`
/// being `true` iff at least one row existed past the cap.
async fn stream_text_rows(
    client: &tokio_postgres::Client,
    sql: &str,
    n_columns: usize,
) -> Result<(Vec<Vec<crate::grid::Cell>>, bool), QueryErr> {
    use futures::StreamExt;
    let stream = client.simple_query_raw(sql).await.map_err(QueryErr::from)?;
    let mut stream = Box::pin(stream);
    let mut out: Vec<Vec<crate::grid::Cell>> = Vec::new();
    let mut truncated = false;
    while let Some(msg) = stream.next().await {
        let tokio_postgres::SimpleQueryMessage::Row(row) = msg.map_err(QueryErr::from)? else {
            continue;
        };
        if out.len() >= crate::grid::MAX_ROWS {
            truncated = true;
            break;
        }
        out.push(text_row_cells(&row, n_columns));
    }
    Ok((out, truncated))
}

/// One text-wire row as grid cells, lined up with the `n_columns`
/// Describe promised. Reads only what the row carries (see
/// `run_statement_typed`): `SimpleQueryRow::get` panics past the row's
/// own width. SQL NULL stays `None`, never the empty string. Shared with
/// `query::paging`, whose `FETCH` rows arrive the same way.
pub(crate) fn text_row_cells(
    row: &tokio_postgres::SimpleQueryRow,
    n_columns: usize,
) -> Vec<crate::grid::Cell> {
    let cells: Vec<Option<String>> = (0..row.columns().len())
        .map(|i| row.try_get(i).ok().flatten().map(str::to_string))
        .collect();
    project_cells(cells, n_columns)
}

/// Column names + Postgres [`Type`]s, plus the text-wire value of every
/// cell (`None` for SQL NULL), for `--batch --format json`'s typed
/// path ([`batch::run_statement_typed_json`]). Unlike `run_statement`,
/// which renders every cell to a display `String` and loses the
/// NULL-vs-empty-string / numeric-vs-text distinction on the way,
/// this keeps the `Type` so the caller can decide what belongs in
/// quotes.
///
/// [`batch::run_statement_typed_json`]: crate::batch::run_statement_typed_json
pub struct TypedRows {
    pub columns: Vec<(String, tokio_postgres::types::Type)>,
    /// One entry per result row; each inner `Vec` aligned with `columns`.
    /// Empty when `affected` is `Some` (a DDL/DML statement with no
    /// `RETURNING` — nothing to type).
    pub rows: Vec<Vec<Option<String>>>,
    /// `Some(n)` for a non-row-returning statement (`client.execute`'s
    /// affected-row count); `None` for a row-returning one.
    pub affected: Option<u64>,
}

/// Line up one result row's cells with the column list Describe
/// promised: extra cells are dropped, missing ones become SQL NULL.
///
/// The two are read a round trip apart — `prepare` describes the shape,
/// `simple_query` fetches the data — so a view redefined in between (or
/// any other concurrent DDL) can return a row narrower or wider than
/// the header. The JSON writer pairs `columns[i]` with `cells[i]` and
/// must get a rectangle; a short row used to reach it as a panic
/// instead.
fn project_cells(mut cells: Vec<Option<String>>, n_columns: usize) -> Vec<Option<String>> {
    cells.resize(n_columns, None);
    cells
}

/// Run a single statement and collect it into [`TypedRows`]. `client
/// .prepare` gives the column shape via Parse+Describe (no
/// execution); a row-returning statement then runs over the *text*
/// wire format via `client.simple_query` — so int/float/numeric
/// values never need a binary decoder pgman doesn't have
/// (`tokio-postgres` has no `FromSql<String>` for `NUMERIC`). Exactly
/// one execution happens either way.
pub async fn run_statement_typed(
    client: &tokio_postgres::Client,
    sql: &str,
) -> Result<TypedRows, QueryErr> {
    run_statement_typed_capped(client, sql, None)
        .await
        .map(|(typed, _)| typed)
}

/// [`run_statement_typed`] with an optional row cap. The second value is
/// `true` iff at least one row existed past `cap` — the rows are
/// streamed (`simple_query_raw`) and the stream is dropped at `cap + 1`,
/// so a cap bounds what pgman holds, not just what it returns. The
/// server may still finish sending the rest of the result to a socket
/// nobody reads; `statement_timeout` is what bounds that.
pub async fn run_statement_typed_capped(
    client: &tokio_postgres::Client,
    sql: &str,
    cap: Option<usize>,
) -> Result<(TypedRows, bool), QueryErr> {
    use futures::StreamExt;
    let stmt = client.prepare(sql).await.map_err(QueryErr::from)?;
    let columns: Vec<(String, tokio_postgres::types::Type)> = stmt
        .columns()
        .iter()
        .map(|c| (c.name().to_string(), c.type_().clone()))
        .collect();
    if columns.is_empty() {
        let affected = client.execute(&stmt, &[]).await.map_err(QueryErr::from)?;
        let typed = TypedRows {
            columns: Vec::new(),
            rows: Vec::new(),
            affected: Some(affected),
        };
        return Ok((typed, false));
    }
    let stream = client.simple_query_raw(sql).await.map_err(QueryErr::from)?;
    let mut stream = Box::pin(stream);
    let mut rows = Vec::new();
    let mut truncated = false;
    while let Some(msg) = stream.next().await {
        if let tokio_postgres::SimpleQueryMessage::Row(row) = msg.map_err(QueryErr::from)? {
            if cap.is_some_and(|cap| rows.len() >= cap) {
                truncated = true;
                break;
            }
            // `columns` came from Parse+Describe; these cells come from
            // a second round trip. A view redefined in between narrows
            // the row, and `SimpleQueryRow::get` *panics* out of range
            // — aborting `--batch --format json` mid-document. Read
            // only what the row actually carries and let
            // `project_cells` pad the rest with SQL NULL.
            rows.push(text_row_cells(&row, columns.len()));
        }
    }
    let typed = TypedRows {
        columns,
        rows,
        affected: None,
    };
    Ok((typed, truncated))
}

/// Open a transaction and run `sql`. On success the transaction is **left
/// open** — the caller (usually the App's commit/rollback prompt) decides
/// `COMMIT` or `ROLLBACK`. On error the transaction is rolled back immediately
/// so the session doesn't sit aborted.
pub async fn run_in_tx_open(client: &tokio_postgres::Client, sql: &str) -> Result<Grid, QueryErr> {
    client
        .batch_execute("BEGIN")
        .await
        .map_err(QueryErr::from)?;
    match run_statement(client, sql).await {
        Ok(grid) => Ok(grid),
        Err(e) => {
            let _ = client.batch_execute("ROLLBACK").await;
            Err(e)
        }
    }
}

/// Run a multi-statement script (`;`-separated) via the simple query
/// protocol. Returns a single-row "status" grid since `batch_execute` does
/// not yield row sets.
pub async fn run_batch(client: &tokio_postgres::Client, sql: &str) -> Result<Grid, QueryErr> {
    client.batch_execute(sql).await.map_err(QueryErr::from)?;
    Ok(status_grid("batch executed"))
}

/// Run a multi-statement script inside one explicit transaction —
/// `BEGIN; <script>; COMMIT` — rolled back if any statement fails.
/// `--batch`'s executor.
///
/// The simple-query protocol already runs a multi-statement string in an
/// implicit transaction, so for a script with no transaction control of
/// its own this changes nothing on the wire. The wrapper exists for
/// `batch::check_batch_safety`'s sake, which under a read-only profile
/// refuses any top-level `COMMIT` / `END` / `ROLLBACK` / `BEGIN` / `START
/// TRANSACTION` in the script. Together they pin the whole script to one
/// transaction that began read-only: a `default_transaction_read_only`
/// lifted mid-script (however the classifier missed it) only reaches the
/// *next* transaction, and there is none.
///
/// The TUI's multi-statement path deliberately does not use this — a
/// `BEGIN; UPDATE …` typed there under `auto_tx = false` is meant to stay
/// open for the operator's own `COMMIT`.
pub async fn run_batch_in_tx(client: &tokio_postgres::Client, sql: &str) -> Result<Grid, QueryErr> {
    match client.batch_execute(&wrap_in_transaction(sql)).await {
        Ok(()) => Ok(status_grid("batch executed")),
        Err(e) => {
            // An error mid-script leaves the transaction aborted; end it
            // rather than drop the connection with one open.
            let _ = client.batch_execute("ROLLBACK").await;
            Err(QueryErr::from(e))
        }
    }
}

/// The script [`run_batch_in_tx`] sends. Pure so the shape is testable.
/// The newline before the `;` ends a `-- line comment` the last statement
/// may finish with — the same reason `safety::join_verified`'s separator
/// is `"\n;\n"` — so the `COMMIT` can never be commented out.
pub fn wrap_in_transaction(sql: &str) -> String {
    format!("BEGIN;\n{sql}\n;\nCOMMIT")
}

#[cfg(test)]
mod batch_tx_tests {
    use super::wrap_in_transaction;
    use crate::safety::split_statements;

    #[test]
    fn the_wrapper_brackets_the_script_and_survives_a_trailing_line_comment() {
        assert_eq!(
            wrap_in_transaction("SELECT 1\n;\nSELECT 2"),
            "BEGIN;\nSELECT 1\n;\nSELECT 2\n;\nCOMMIT"
        );
        // The last statement ends in a line comment: the `COMMIT` still
        // splits out as its own statement rather than vanishing into it.
        let wrapped = wrap_in_transaction("SELECT 1 -- trailing");
        assert_eq!(
            split_statements(&wrapped),
            vec!["BEGIN", "SELECT 1 -- trailing", "COMMIT"]
        );
    }
}

/// Run a multi-statement script inside an explicit transaction that is
/// **left open** on success (caller commits or rolls back). On error in the
/// batch, rolls back immediately.
pub async fn run_batch_in_tx_open(
    client: &tokio_postgres::Client,
    sql: &str,
) -> Result<Grid, QueryErr> {
    client
        .batch_execute("BEGIN")
        .await
        .map_err(QueryErr::from)?;
    match client.batch_execute(sql).await {
        Ok(()) => Ok(status_grid("batch ran — awaiting commit/rollback")),
        Err(e) => {
            let _ = client.batch_execute("ROLLBACK").await;
            Err(QueryErr::from(e))
        }
    }
}

fn status_grid(msg: &str) -> Grid {
    Grid {
        columns: vec!["status".to_string()],
        rows: vec![vec![Some(msg.to_string())]],
        truncated: false,
    }
}

/// Commit an open transaction.
pub async fn tx_commit(client: &tokio_postgres::Client) -> Result<(), QueryErr> {
    client.batch_execute("COMMIT").await.map_err(QueryErr::from)
}

/// Roll back an open transaction.
pub async fn tx_rollback(client: &tokio_postgres::Client) -> Result<(), QueryErr> {
    client
        .batch_execute("ROLLBACK")
        .await
        .map_err(QueryErr::from)
}

/// Run `sql` inside an explicit transaction that is *always* rolled back —
/// used for `EXPLAIN ANALYZE` on DML so the mutation never lands.
pub async fn run_in_tx_rollback(
    client: &tokio_postgres::Client,
    sql: &str,
) -> Result<Grid, QueryErr> {
    client
        .batch_execute("BEGIN")
        .await
        .map_err(QueryErr::from)?;
    let result = run_statement(client, sql).await;
    let _ = client.batch_execute("ROLLBACK").await;
    result
}

/// How a one-row edit ([`run_single_row_update`]) left the transaction
/// once the row had changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditTx {
    /// Committed: the change is in the database.
    Committed,
    /// `auto_tx`: pgman's own transaction is still open, for the
    /// operator's commit or rollback.
    LeftOpen,
    /// The operator had a transaction of their own open (a `BEGIN` from
    /// the editor); the change is inside it, not committed yet.
    InOperatorTx,
}

/// What a one-row edit sent back: the column's value as the server
/// stored and renders it (`RETURNING`), and how the transaction stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleRowUpdate {
    pub value: Option<String>,
    pub tx: EditTx,
}

/// Whether the session is inside a transaction block, an aborted one
/// included: a `BEGIN` typed into the editor, which pgman doesn't track.
/// Asked the way [`run_single_row_update`] asks, with a savepoint
/// released at once; outside a block that fails with `25P01` and
/// changes nothing.
pub async fn in_transaction(client: &tokio_postgres::Client) -> bool {
    match client.batch_execute("SAVEPOINT pgman_probe").await {
        Ok(()) => {
            let _ = client.batch_execute("RELEASE SAVEPOINT pgman_probe").await;
            true
        }
        Err(e) => e.code() != Some(&tokio_postgres::error::SqlState::NO_ACTIVE_SQL_TRANSACTION),
    }
}

/// The savepoint [`run_single_row_update`] brackets an edit with when
/// the session is already inside a transaction.
const EDIT_SAVEPOINT: &str = "pgman_cell_edit";

/// Run a cell edit's `UPDATE … RETURNING col` so that it changes exactly
/// one row or nothing (`query::cell_edit::check_one_row`).
///
/// It runs inside a transaction of its own — or, when the operator
/// already has one open (pgman does not track a `BEGIN` typed into the
/// editor), inside a savepoint, so that undoing the edit can never take
/// the operator's earlier work with it. `SAVEPOINT` is how it tells:
/// outside a transaction block it fails with `25P01`, and the edit
/// begins its own. Any count but one, or any error, is rolled back (to
/// the savepoint) before the error comes back. On success: a savepoint
/// is released and the operator's transaction stays open; with
/// `keep_open` (`auto_tx`) pgman's transaction is left for the commit /
/// rollback prompt; otherwise it commits.
///
/// Before any of that, the table and columns `sql` names must still be
/// the ones `edit`'s result was read from
/// (`query::cell_edit::check_identity`); a schema cache older than a
/// rename is rolled back, not written to the wrong column.
pub async fn run_single_row_update(
    client: &tokio_postgres::Client,
    sql: &str,
    edit: &crate::query::cell_edit::CellEdit,
    keep_open: bool,
) -> Result<SingleRowUpdate, QueryErr> {
    let nested = match client
        .batch_execute(&format!("SAVEPOINT {EDIT_SAVEPOINT}"))
        .await
    {
        Ok(()) => true,
        Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::NO_ACTIVE_SQL_TRANSACTION) => {
            client
                .batch_execute("BEGIN")
                .await
                .map_err(QueryErr::from)?;
            false
        }
        Err(e) => return Err(QueryErr::from(e)),
    };
    let outcome = async {
        let mut value = None;
        let mut rows = 0;
        for msg in client.simple_query(sql).await.map_err(QueryErr::from)? {
            match msg {
                tokio_postgres::SimpleQueryMessage::Row(row) if rows == 0 => {
                    value = row.try_get(0).ok().flatten().map(str::to_string);
                }
                tokio_postgres::SimpleQueryMessage::CommandComplete(n) => rows = n,
                _ => {}
            }
        }
        crate::query::cell_edit::check_one_row(rows).map_err(QueryErr::msg)?;
        // The UPDATE named its table and columns from the schema cache,
        // which may predate a rename. Now that it holds its lock (no
        // ALTER TABLE can commit until this transaction ends), ask the
        // server what the attnums the result was read from are called.
        // `pg_identify_object_as_address` reads the catalog as of now,
        // not as of the transaction's snapshot, so it sees what the
        // UPDATE itself resolved even inside a REPEATABLE READ block.
        let expected = crate::query::cell_edit::expected_identity(edit);
        let attnums: Vec<i32> = expected.iter().map(|(n, _)| i32::from(*n)).collect();
        let server = client
            .query(
                "SELECT n::int2, (pg_catalog.pg_identify_object_as_address('pg_catalog.pg_class'::pg_catalog.regclass, $1::oid, n)).object_names \
                 FROM pg_catalog.unnest($2::int4[]) AS n",
                &[&edit.table_oid, &attnums],
            )
            .await
            .map_err(QueryErr::from)?
            .iter()
            .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
            .collect::<Result<Vec<crate::query::cell_edit::ServerName>, tokio_postgres::Error>>()
            .map_err(QueryErr::from)?;
        crate::query::cell_edit::check_identity(edit, &server).map_err(QueryErr::msg)?;
        Ok(value)
    }
    .await;
    let value = match outcome {
        Ok(value) => value,
        Err(e) => {
            let undo = if nested {
                format!(
                    "ROLLBACK TO SAVEPOINT {EDIT_SAVEPOINT}; RELEASE SAVEPOINT {EDIT_SAVEPOINT}"
                )
            } else {
                "ROLLBACK".to_string()
            };
            let _ = client.batch_execute(&undo).await;
            return Err(e);
        }
    };
    let tx = if nested {
        client
            .batch_execute(&format!("RELEASE SAVEPOINT {EDIT_SAVEPOINT}"))
            .await
            .map_err(QueryErr::from)?;
        EditTx::InOperatorTx
    } else if keep_open {
        EditTx::LeftOpen
    } else {
        // A failed COMMIT has already ended the transaction.
        client
            .batch_execute("COMMIT")
            .await
            .map_err(QueryErr::from)?;
        EditTx::Committed
    };
    Ok(SingleRowUpdate { value, tx })
}

/// Run `sql` and collect the result into a `Grid` (capped at `grid::MAX_ROWS`).
///
/// Streams via `query_raw` and sets `Grid.truncated` if more rows existed
/// past the cap.
///
/// Errors come back as [`QueryErr`] — the server's message with its
/// SQLSTATE / detail / hint — not `tokio_postgres::Error`'s bare
/// `db error` Display. The panel loads (`T`, `L`) show the message in
/// the footer and the rest behind F2; a missing `pg_stat_statements`
/// is only recognisable from the message.
pub async fn run_query(client: &tokio_postgres::Client, sql: &str) -> Result<Grid, QueryErr> {
    let stmt = client.prepare(sql).await.map_err(QueryErr::from)?;
    let columns: Vec<String> = stmt
        .columns()
        .iter()
        .map(|c| c.name().to_string())
        .collect();
    // Text wire, like the editor's path: every column type (NUMERIC,
    // timestamps, arrays, enums) arrives rendered by the server, so no
    // client-side decoder can be missing.
    let (rows, truncated) = stream_text_rows(client, sql, columns.len()).await?;
    Ok(Grid {
        columns,
        rows,
        truncated,
    })
}

/// Terminate the backend with `pid` via `pg_terminate_backend`. A
/// data-layer primitive so the parameterised `Db` call stays out of the
/// app layer (the session-terminate confirm flow lives in the UI, but
/// the query runs here).
pub async fn terminate_backend(client: &tokio_postgres::Client, pid: i32) -> Result<(), String> {
    client
        .query_opt("SELECT pg_catalog.pg_terminate_backend($1)", &[&pid])
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The exact set of `sslmode` values `Dsn::parse` accepts (after
/// trimming and ASCII-lowercasing). Anything else — a typo, the wrong
/// separator (`verify_full`), wrong case surviving some other way, an
/// empty value — is a hard parse error. See `apply_ssl_mode`: the
/// previous behaviour silently downgraded an unrecognised value to
/// `prefer` (encrypt-without-verifying, falls back to plaintext), which
/// is a strictly weaker guarantee than most of the other five modes —
/// exactly the kind of security setting that must never fail open.
pub(crate) const KNOWN_SSLMODES: [&str; 6] = [
    "disable",
    "allow",
    "prefer",
    "require",
    "verify-ca",
    "verify-full",
];

/// The `application_name` every pgman connection identifies itself with
/// in `pg_stat_activity` (and a DBA's grep of it): `pgman/<version>`,
/// unless the DSN carries its own `application_name=` — libpq honours
/// that parameter and an operator who set it meant it. Pure / testable.
pub fn application_name(dsn: &Dsn) -> String {
    dsn.params
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case("application_name") && !v.is_empty())
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| format!("pgman/{}", env!("CARGO_PKG_VERSION")))
}

/// Apply `sslmode` from `dsn.params` to a `tokio_postgres::Config` and
/// return how much of the server's certificate the TLS connector should
/// check. Matches libpq's semantics:
///
/// - `disable`              → plaintext only (no verify regardless)
/// - `allow`                → encrypt if the server demands it, don't
///   verify. libpq's `allow` tries plaintext first and retries with
///   TLS only if refused; pgman makes a single connection attempt, so
///   there's no "try order" to preserve — we get the same eventual
///   encryption state as `prefer` either way, just not libpq's
///   negotiation *order* preference (which has no observable effect
///   once the server states its own requirement).
/// - `prefer` / `require`   → encrypt without verifying — works against
///   self-signed dev databases. `require` differs from `prefer` only in
///   the connector's handling when the server says no: `require` fails.
/// - `verify-ca`            → encrypt AND verify the chain to a trusted
///   root, but not the hostname ([`ChainOnlyVerifier`]) — what libpq's
///   `verify-ca` does, and what a server reached through a tunnel or
///   by IP needs.
/// - `verify-full`          → the chain AND the hostname.
///
/// With an `sslrootcert` file ([`RootSource::File`]), `require` checks
/// the chain as `verify-ca` does — libpq's rule: naming a CA means it
/// is to be checked.
///
/// `Dsn::parse` validates `sslmode` against [`KNOWN_SSLMODES`] before
/// this ever runs, so every arm below except the last is reachable
/// only with a value from that exact set — the `unreachable!` is a
/// tripwire for that invariant, not a real code path.
fn apply_ssl_mode(cfg: &mut tokio_postgres::Config, dsn: &Dsn, roots: &RootSource) -> TlsVerify {
    use tokio_postgres::config::SslMode;
    let mode = dsn
        .params
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("sslmode"))
        .map(|(_, v)| v.as_str());
    match mode {
        Some("disable") => {
            cfg.ssl_mode(SslMode::Disable);
            TlsVerify::Nothing
        }
        Some("allow") | Some("prefer") | None => {
            cfg.ssl_mode(SslMode::Prefer);
            TlsVerify::Nothing
        }
        Some("require") => {
            cfg.ssl_mode(SslMode::Require);
            match roots {
                RootSource::File(_) => TlsVerify::Chain,
                RootSource::Default => TlsVerify::Nothing,
            }
        }
        Some("verify-ca") => {
            cfg.ssl_mode(SslMode::Require);
            TlsVerify::Chain
        }
        Some("verify-full") => {
            cfg.ssl_mode(SslMode::Require);
            TlsVerify::ChainAndHostname
        }
        Some(other) => {
            unreachable!("Dsn::parse should have rejected sslmode={other:?}")
        }
    }
}

/// Whether a connection whose TLS connector couldn't be built may go
/// ahead in plaintext: only when the operator's `sslmode` already
/// accepted plaintext (`disable`, `allow`, `prefer`) and nothing was to
/// be verified. `require` and `verify-*` fail closed.
fn plaintext_fallback_allowed(verify: TlsVerify, mode: tokio_postgres::config::SslMode) -> bool {
    use tokio_postgres::config::SslMode;
    verify == TlsVerify::Nothing && matches!(mode, SslMode::Disable | SslMode::Prefer)
}

/// How much of the server's certificate the TLS handshake checks —
/// `apply_ssl_mode`'s reading of `sslmode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TlsVerify {
    /// `disable` / `allow` / `prefer` / `require`: encrypt (when the
    /// server agrees) without checking who answered.
    Nothing,
    /// `verify-ca`: the chain must reach a trusted root; any hostname.
    Chain,
    /// `verify-full`: the chain and the hostname.
    ChainAndHostname,
}

/// Build a `MakeRustlsConnect` for the Postgres TLS handshake, checking
/// as much of the server's certificate as `verify` says
/// ([`server_verifier`]). Not verifying (sslmode=require / prefer)
/// matches libpq's "encrypt without verifying" — without it,
/// self-signed dev DBs would fail the handshake.
fn build_tls_connector(
    verify: TlsVerify,
    source: &RootSource,
) -> Result<tokio_postgres_rustls::MakeRustlsConnect, String> {
    let roots = match (verify, source) {
        (TlsVerify::Nothing, _) => rustls::RootCertStore::empty(),
        (_, RootSource::Default) => trusted_roots(),
        (_, RootSource::File(path)) => roots_from_file(path)?,
    };
    tls_connector(verify, roots)
}

/// Where a verifying handshake's trusted roots come from — libpq's
/// `sslrootcert`. Absent, empty or `system` (PostgreSQL 16's spelling)
/// is [`trusted_roots`]; anything else is a PEM file whose CAs are
/// then the *only* ones trusted, as libpq does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RootSource {
    Default,
    File(std::path::PathBuf),
}

/// Read `sslrootcert` (and refuse the TLS parameters pgman can't honour)
/// from `dsn`. Ignoring `sslcrl` would accept a revoked certificate the
/// operator asked to refuse, so it is an error rather than a no-op;
/// client certificates (`sslcert` / `sslkey`) only matter to a server
/// that asks for one, which then says so itself.
fn root_source(dsn: &Dsn) -> Result<RootSource, String> {
    let param = |name: &str| {
        dsn.params
            .iter()
            .find(|(k, v)| k.eq_ignore_ascii_case(name) && !v.is_empty())
            .map(|(_, v)| v.as_str())
    };
    for name in ["sslcrl", "sslcrldir"] {
        if param(name).is_some() {
            return Err(format!(
                "{name} is not supported — pgman can't check certificate revocation lists"
            ));
        }
    }
    for name in ["sslcert", "sslkey"] {
        if param(name).is_some() {
            tracing::warn!("{name} is ignored: pgman doesn't send client certificates");
        }
    }
    Ok(match param("sslrootcert") {
        None | Some("system") => RootSource::Default,
        Some(path) => RootSource::File(std::path::PathBuf::from(path)),
    })
}

/// The CA certificates in the PEM file at `path`, as a root store. A
/// file that can't be read or holds no certificate is an error: the
/// operator pinned a CA, and connecting without it would quietly trust
/// a different set.
fn roots_from_file(path: &std::path::Path) -> Result<rustls::RootCertStore, String> {
    use rustls::pki_types::pem::PemObject;
    let shown = path.display();
    let bytes = std::fs::read(path).map_err(|e| format!("sslrootcert {shown}: {e}"))?;
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls::pki_types::CertificateDer::pem_slice_iter(&bytes) {
        let cert = cert.map_err(|e| format!("sslrootcert {shown}: {e}"))?;
        roots
            .add(cert)
            .map_err(|e| format!("sslrootcert {shown}: {e}"))?;
    }
    if roots.is_empty() {
        return Err(format!("sslrootcert {shown}: no certificate in the file"));
    }
    Ok(roots)
}

/// [`build_tls_connector`] with the trusted roots given, so the
/// handshake tests can trust a fixture CA instead of the OS store.
fn tls_connector(
    verify: TlsVerify,
    roots: rustls::RootCertStore,
) -> Result<tokio_postgres_rustls::MakeRustlsConnect, String> {
    // Install the crypto provider once per process — rustls 0.23 needs
    // one before any ClientConfig is built. ring is the only provider
    // compiled in (Cargo.toml), and the one reqwest's update check uses.
    static CRYPTO_INIT: std::sync::Once = std::sync::Once::new();
    CRYPTO_INIT.call_once(|| {
        // Ignore the result: re-installing after another caller already
        // did is fine; first-write wins.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });

    let config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(server_verifier(verify, roots)?)
        .with_no_client_auth();
    Ok(tokio_postgres_rustls::MakeRustlsConnect::new(config))
}

/// The roots a verifying handshake trusts: the OS keychain (corporate
/// CAs) plus Mozilla's `webpki-roots` bundle (RDS, containers without a
/// populated native store).
fn trusted_roots() -> rustls::RootCertStore {
    let mut root_store = rustls::RootCertStore::empty();
    match rustls_native_certs::load_native_certs() {
        r if !r.certs.is_empty() => {
            let (added, _ignored) = root_store.add_parsable_certificates(r.certs);
            tracing::debug!("loaded {added} native root cert(s)");
            if !r.errors.is_empty() {
                // Surface load errors as warn-level — a denied
                // keychain prompt on macOS otherwise silently drops
                // corporate CAs and the operator can't figure out
                // why the connection later fails with UnknownIssuer.
                for e in &r.errors {
                    tracing::warn!("native-certs partial load error: {e}");
                }
            }
        }
        r => {
            if !r.errors.is_empty() {
                for e in &r.errors {
                    tracing::warn!("native-certs load error: {e}");
                }
            } else {
                tracing::debug!("no native root certs available; relying on webpki-roots");
            }
        }
    }
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    root_store
}

/// The certificate verifier for `verify`, trusting `roots`: none at all
/// ([`NoVerifier`]), the chain only ([`ChainOnlyVerifier`]), or rustls's
/// WebPKI verifier, which checks the chain and the hostname — what
/// `with_root_certificates` builds. Split from [`build_tls_connector`]
/// so the choice can be tested against fixture certificates.
fn server_verifier(
    verify: TlsVerify,
    roots: rustls::RootCertStore,
) -> Result<std::sync::Arc<dyn rustls::client::danger::ServerCertVerifier>, String> {
    Ok(match verify {
        TlsVerify::Nothing => std::sync::Arc::new(NoVerifier),
        TlsVerify::Chain => std::sync::Arc::new(ChainOnlyVerifier::new(roots)?),
        TlsVerify::ChainAndHostname => {
            rustls::client::WebPkiServerVerifier::builder(std::sync::Arc::new(roots))
                .build()
                .map_err(|e| format!("TLS verifier: {e}"))?
        }
    })
}

/// `sslmode=verify-ca`: rustls's own WebPKI verifier, with exactly one
/// of its refusals waived — the certificate not naming the host.
///
/// That waiver is safe only because of the order the WebPKI verifier
/// checks in: the chain to a trusted root (and its validity period)
/// first, the name last. A `NotValidForName` therefore means everything
/// else already passed; any other error — unknown issuer, expired, bad
/// signature — still refuses. Signature checks during the handshake go
/// to the inner verifier unchanged.
#[derive(Debug)]
struct ChainOnlyVerifier(std::sync::Arc<rustls::client::WebPkiServerVerifier>);

impl ChainOnlyVerifier {
    fn new(roots: rustls::RootCertStore) -> Result<Self, String> {
        rustls::client::WebPkiServerVerifier::builder(std::sync::Arc::new(roots))
            .build()
            .map(Self)
            .map_err(|e| format!("TLS verifier: {e}"))
    }
}

impl rustls::client::danger::ServerCertVerifier for ChainOnlyVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        use rustls::CertificateError::{NotValidForName, NotValidForNameContext};
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        {
            Err(rustls::Error::InvalidCertificate(
                NotValidForName | NotValidForNameContext { .. },
            )) => Ok(rustls::client::danger::ServerCertVerified::assertion()),
            other => other,
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// Rustls verifier that accepts any server cert. Used for
/// `sslmode=require` / `prefer` — encrypts the wire but doesn't
/// validate the peer. Matches libpq's semantics for those modes.
#[derive(Debug)]
struct NoVerifier;

impl rustls::client::danger::ServerCertVerifier for NoVerifier {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        use rustls::SignatureScheme::*;
        vec![
            RSA_PKCS1_SHA256,
            RSA_PKCS1_SHA384,
            RSA_PKCS1_SHA512,
            RSA_PSS_SHA256,
            RSA_PSS_SHA384,
            RSA_PSS_SHA512,
            ECDSA_NISTP256_SHA256,
            ECDSA_NISTP384_SHA384,
            ECDSA_NISTP521_SHA512,
            ED25519,
        ]
    }
}

/// Flatten an error and its `source()` chain into a single string —
/// `"top: cause1: cause2"`. tokio-postgres' Display only emits the top
/// level ("error connecting to server"); the actually-useful cause
/// ("Connection refused", "no such host", "password authentication failed")
/// is on the source chain.
pub fn chain_message(err: &(dyn std::error::Error + 'static)) -> String {
    let mut out = err.to_string();
    let mut src = err.source();
    while let Some(e) = src {
        let next = e.to_string();
        // Some libraries already include the cause in their own Display.
        // Avoid the visual stutter ("X: X: …") by skipping a duplicate tail.
        if !out.ends_with(&next) {
            out.push_str(": ");
            out.push_str(&next);
        }
        src = e.source();
    }
    out
}

/// Best-effort actionable hint for a connection-error string. Returns a
/// short imperative sentence the operator can read and act on, or `None`
/// when nothing in the message looks familiar. Pure — pattern-match only.
pub fn connect_hint(err: &str, dsn: &Dsn) -> Option<String> {
    let lower = err.to_ascii_lowercase();
    // SSH-tunnel failures come back from `SshTunnel::open` before we
    // ever talk to Postgres — surface concrete next steps. The
    // patterns match the error strings we emit ourselves.
    if lower.contains("ssh exited before the tunnel was ready")
        || lower.contains("ssh tunnel didn't open")
        || lower.contains("failed to spawn ssh")
    {
        let target = dsn
            .ssh_tunnel
            .as_ref()
            .map(|s| s.to_display())
            .unwrap_or_else(|| "(unknown)".to_string());
        return Some(format!(
            "ssh tunnel via {target} didn't come up. try `ssh -v {target}` manually — pgman runs with BatchMode=yes so an unloaded key / agent will fail fast"
        ));
    }
    if lower.contains("connection refused") {
        return Some(format!(
            "nothing is listening at {}. is the server running, and is the port right?",
            host_port(&dsn.host, dsn.port)
        ));
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return Some(format!(
            "{} didn't answer in time. VPN / firewall / security group blocking?",
            host_port(&dsn.host, dsn.port)
        ));
    }
    if lower.contains("no such host")
        || lower.contains("failed to lookup")
        || lower.contains("name or service not known")
        || lower.contains("nodename nor servname")
    {
        return Some(format!(
            "host {:?} doesn't resolve. typo, or missing /etc/hosts / DNS entry?",
            dsn.host
        ));
    }
    if lower.contains("password authentication failed") {
        // Telling an operator whose DSN already carried a password to
        // "pass user:pass in --dsn" sends them in a circle. The DSN
        // knows whether one was supplied; the value itself is never
        // shown.
        return Some(if dsn.password.is_some() {
            format!(
                "wrong password for user {:?} — the DSN (or its credential source) supplied one; check that value, or which user / database it belongs to",
                dsn.user.as_deref().unwrap_or("")
            )
        } else {
            "wrong password. set PGPASSWORD before launching pgman, or pass user:pass in --dsn"
                .to_string()
        });
    }
    // The server's wording, or the client's own ("password missing"),
    // before it even asked: the first thing a psql user without a
    // .pgpass meets.
    if lower.contains("no password was provided")
        || lower.contains("requires password")
        || lower.contains("password missing")
    {
        return Some(
            "server demands a password: pass it in the DSN (user:pass@host), set PGPASSWORD \
             before launching pgman, or give the connection a password_env or secret in \
             connections.toml"
                .to_string(),
        );
    }
    if lower.contains("role") && lower.contains("does not exist") {
        return Some(format!(
            "user {:?} doesn't exist on the server. check spelling / `\\du`",
            dsn.user.as_deref().unwrap_or("")
        ));
    }
    if lower.contains("database") && lower.contains("does not exist") {
        return Some(format!(
            "database {:?} doesn't exist on the server. check spelling / `\\l`",
            dsn.dbname
        ));
    }
    if lower.contains("ssl") || lower.contains("tls") {
        return Some(
            "server requires TLS but pgman currently connects with NoTls (BACKLOG: TLS support)"
                .to_string(),
        );
    }
    None
}

#[cfg(test)]
mod tests {

    /// The bound is undone the way it was made: `RESET` over a value no
    /// `SET` gave, the operator's own value back over one theirs did;
    /// nothing at all inside a transaction, where the bound was never
    /// set, or when it wasn't needed or its read failed.
    #[test]
    fn a_lock_bound_is_undone_the_way_it_was_made() {
        let row = |idle, old, src, applied| Some([Some(idle), Some(old), Some(src), applied]);
        assert_eq!(
            read_lock_bound(row("t", "0", "default", Some("2s"))),
            LockBound::Reset
        );
        assert_eq!(
            read_lock_bound(row("t", "0", "user", Some("2s"))),
            LockBound::Reset
        );
        assert_eq!(
            read_lock_bound(row("t", "1min", "session", Some("2s"))),
            LockBound::Restore("1min".into())
        );
        assert_eq!(
            read_lock_bound(row("t", "500ms", "session", None)),
            LockBound::Unchanged
        );
        assert_eq!(
            read_lock_bound(row("f", "0", "default", None)),
            LockBound::InTransaction
        );
        assert_eq!(read_lock_bound(None), LockBound::Unchanged);
    }

    /// Two sslmodes that disagree are refused: which one wins differs
    /// between pgman and libpq, and the loser could be the TLS one.
    #[test]
    fn conflicting_sslmodes_are_refused() {
        assert_eq!(
            Dsn::parse("postgres://h/db?sslmode=disable&sslmode=verify-full").unwrap_err(),
            DsnError::ConflictingSslMode
        );
        // The same value twice is harmless.
        assert!(Dsn::parse("postgres://h/db?sslmode=require&SSLMODE=Require").is_ok());
    }

    #[test]
    fn a_dsns_debug_never_shows_its_password() {
        let mut d = Dsn::parse("postgres://app:hunter2@db:5432/shop").unwrap();
        d.params.push(("password".into(), "hunter3".into()));
        let shown = format!("{d:?} {d:#?}");
        assert!(
            !shown.contains("hunter2") && !shown.contains("hunter3"),
            "{shown}"
        );
        assert!(
            shown.contains("<redacted>") && shown.contains("app"),
            "{shown}"
        );
    }

    use super::*;

    /// The bootstrap keeps the swallowed error that ended the session —
    /// the first FATAL or PANIC — and none of the rest: an ERROR (the
    /// database list refused), a failure with no server fields, nothing.
    #[test]
    fn the_bootstrap_keeps_the_first_error_that_ended_the_session() {
        let err = |msg: &str, severity: Option<&str>| QueryErr {
            msg: msg.into(),
            position: None,
            detail: severity.map(|s| QueryErrDetail {
                severity: Some(s.into()),
                ..Default::default()
            }),
        };
        let fatal = err(
            "terminating connection due to administrator command",
            Some("FATAL"),
        );
        assert_eq!(
            session_ending_error([None, Some(fatal.clone())]),
            Some(fatal.clone())
        );
        assert_eq!(
            session_ending_error([
                Some(err("permission denied", Some("ERROR"))),
                Some(fatal.clone())
            ]),
            Some(fatal.clone()),
            "an ERROR first is not the reason"
        );
        let panic = err("the server panicked", Some("PANIC"));
        assert_eq!(
            session_ending_error([Some(panic.clone()), Some(fatal)]),
            Some(panic)
        );
        assert_eq!(
            session_ending_error([Some(err("permission denied", Some("ERROR"))), None]),
            None
        );
        assert_eq!(
            session_ending_error([Some(err("connection closed", None))]),
            None,
            "no server fields, no FATAL"
        );
        assert_eq!(session_ending_error([None, None]), None);
    }

    /// The parting FATAL is told by the protocol's own word, not the
    /// translation a German server sends in the localized field.
    #[test]
    fn severity_is_the_protocols_word_when_the_server_sent_it() {
        use tokio_postgres::error::Severity;
        assert_eq!(
            severity_word(Some(Severity::Fatal), "SCHWERWIEGEND"),
            "FATAL"
        );
        assert_eq!(severity_word(Some(Severity::Notice), "HINWEIS"), "NOTICE");
        assert_eq!(severity_word(None, "FATAL"), "FATAL");
        let n = NoticeMsg {
            severity: severity_word(Some(Severity::Fatal), "SCHWERWIEGEND"),
            message: "Verbindung wird abgebrochen".into(),
            detail: None,
            hint: None,
        };
        assert!(n.ends_session());
    }

    #[test]
    fn project_cells_pads_a_row_narrower_than_its_header() {
        // The shape a view redefined between Parse/Describe and
        // simple_query produces: three columns promised, two returned.
        assert_eq!(
            project_cells(vec![Some("1".into()), None], 3),
            vec![Some("1".into()), None, None],
            "the missing cell must arrive as SQL NULL, not as a panic"
        );
    }

    #[test]
    fn project_cells_drops_a_row_wider_than_its_header() {
        assert_eq!(
            project_cells(vec![Some("1".into()), Some("2".into())], 1),
            vec![Some("1".into())]
        );
    }

    #[test]
    fn project_cells_leaves_a_matching_row_alone() {
        // NULL and the empty string stay two different cells.
        let cells = vec![Some("a".into()), None, Some(String::new())];
        assert_eq!(project_cells(cells.clone(), 3), cells);
        assert!(project_cells(Vec::new(), 0).is_empty());
    }

    #[test]
    fn parses_full_dsn() {
        let d = Dsn::parse("postgres://alice:s3cret@db.example.com:6543/orders").unwrap();
        assert_eq!(d.host, "db.example.com");
        assert_eq!(d.port, 6543);
        assert_eq!(d.user.as_deref(), Some("alice"));
        assert_eq!(d.password.as_deref(), Some("s3cret"));
        assert_eq!(d.dbname, "orders");
    }

    #[test]
    fn applies_defaults() {
        let d = Dsn::parse("postgresql://localhost/").unwrap();
        assert_eq!(d.host, "localhost");
        assert_eq!(d.port, 5432);
        assert_eq!(d.dbname, "postgres");
        assert!(d.user.is_none());
        assert!(d.password.is_none());
    }

    #[test]
    fn parses_user_without_password() {
        let d = Dsn::parse("postgres://reader@host:5432/app").unwrap();
        assert_eq!(d.user.as_deref(), Some("reader"));
        assert!(d.password.is_none());
    }

    #[test]
    fn parses_query_params() {
        let d = Dsn::parse("postgres://h/db?sslmode=require&application_name=pgman").unwrap();
        assert_eq!(
            d.params,
            vec![
                ("sslmode".to_string(), "require".to_string()),
                ("application_name".to_string(), "pgman".to_string()),
            ]
        );
    }

    #[test]
    fn rejects_missing_and_bad_scheme() {
        assert_eq!(
            Dsn::parse("db.example.com/orders"),
            Err(DsnError::MissingScheme)
        );
        assert_eq!(
            Dsn::parse("mysql://h/db"),
            Err(DsnError::BadScheme("mysql".to_string()))
        );
    }

    #[test]
    fn rejects_bad_port() {
        assert_eq!(
            Dsn::parse("postgres://h:not-a-port/db"),
            Err(DsnError::BadPort("not-a-port".to_string()))
        );
    }

    #[test]
    fn a_bracketed_ipv6_host_parses_with_or_without_a_port() {
        let d = Dsn::parse("postgres://u@[::1]/db").unwrap();
        assert_eq!(
            (d.host.as_str(), d.port, d.dbname.as_str()),
            ("::1", 5432, "db")
        );
        assert_eq!(d.user.as_deref(), Some("u"));
        let d = Dsn::parse("postgres://u:p@[fe80::1]:5433/db?sslmode=disable").unwrap();
        assert_eq!((d.host.as_str(), d.port), ("fe80::1", 5433));
        assert_eq!(d.redacted(), "postgres://u:***@[fe80::1]:5433/db");
        // A bare IPv6 address is a host, not host `:` port `1`.
        let d = Dsn::parse("postgres://::1/db").unwrap();
        assert_eq!((d.host.as_str(), d.port), ("::1", 5432));
    }

    #[test]
    fn a_malformed_bracketed_host_is_a_parse_error_not_a_lookup() {
        for bad in [
            "postgres://u@[::1/db",
            "postgres://u@[]:5432/db",
            "postgres://u@[::1]x/db",
            "postgres://u@::1]/db",
        ] {
            assert!(
                matches!(Dsn::parse(bad), Err(DsnError::BadBracketedHost(_))),
                "{bad}: {:?}",
                Dsn::parse(bad)
            );
        }
        assert_eq!(
            Dsn::parse("postgres://[::1]:nope/db"),
            Err(DsnError::BadPort("nope".to_string()))
        );
    }

    #[test]
    fn host_port_brackets_only_an_ipv6_host() {
        assert_eq!(host_port("::1", 5432), "[::1]:5432");
        assert_eq!(host_port("db.internal", 6543), "db.internal:6543");
        assert_eq!(host_port("10.0.0.1", 5432), "10.0.0.1:5432");
    }

    // --- Security-review: sslmode is validated, never silently downgraded ---

    #[test]
    fn rejects_uppercase_sslmode_separator_typo() {
        // Was: byte-exact match missed this, fell through to the
        // `Prefer` + no-op-verifier fallback with only a `tracing::warn!`
        // the operator would never see behind the alternate screen.
        // `verify_full` (underscore, not a case variant) is a genuine
        // typo — it must be rejected, not guessed at.
        assert_eq!(
            Dsn::parse("postgres://h/d?sslmode=verify_full"),
            Err(DsnError::UnknownSslMode("verify_full".to_string()))
        );
    }

    #[test]
    fn rejects_empty_sslmode() {
        assert_eq!(
            Dsn::parse("postgres://h/d?sslmode="),
            Err(DsnError::UnknownSslMode(String::new()))
        );
    }

    #[test]
    fn rejects_garbage_sslmode() {
        assert_eq!(
            Dsn::parse("postgres://h/d?sslmode=yolo"),
            Err(DsnError::UnknownSslMode("yolo".to_string()))
        );
    }

    #[test]
    fn accepts_uppercase_sslmode_case_insensitively() {
        // Wrong CASE is not a typo — `VERIFY-FULL` unambiguously means
        // `verify-full`, so it's accepted (and normalised), not
        // rejected. This is the actual security fix: before, this
        // fell through to the silent-downgrade fallback instead of
        // being treated as the strict mode it obviously is.
        let d = Dsn::parse("postgres://h/d?sslmode=VERIFY-FULL").unwrap();
        assert_eq!(
            d.params,
            vec![("sslmode".to_string(), "verify-full".to_string())]
        );
    }

    #[test]
    fn accepts_sslmode_with_trailing_whitespace_or_cr() {
        // A stray trailing space or CR (Windows-authored config /
        // .env files) is whitespace noise, not a typo — trim it and
        // accept the mode it clearly names. The whitespace sits
        // *before* a following `&param`, not at the very end of the
        // DSN string, so this exercises the per-value trim in the
        // params loop rather than `Dsn::parse`'s outer `dsn.trim()`
        // (which would mask the bug by trimming the whole string).
        let d = Dsn::parse("postgres://h/d?sslmode=verify-full &application_name=x").unwrap();
        assert_eq!(
            d.params,
            vec![
                ("sslmode".to_string(), "verify-full".to_string()),
                ("application_name".to_string(), "x".to_string()),
            ]
        );
        let d2 = Dsn::parse("postgres://h/d?sslmode=verify-full\r&application_name=x").unwrap();
        assert_eq!(
            d2.params,
            vec![
                ("sslmode".to_string(), "verify-full".to_string()),
                ("application_name".to_string(), "x".to_string()),
            ]
        );
    }

    #[test]
    fn accepts_allow_sslmode() {
        let d = Dsn::parse("postgres://h/d?sslmode=allow").unwrap();
        assert_eq!(d.params, vec![("sslmode".to_string(), "allow".to_string())]);
    }

    #[test]
    fn ssh_tunnel_url_param_extracted_into_field_and_dropped_from_params() {
        let dsn = Dsn::parse(
            "postgres://app@db.internal:5432/app?sslmode=require&ssh_tunnel=tom@bastion:2222",
        )
        .unwrap();
        let spec = dsn.ssh_tunnel.as_ref().expect("ssh_tunnel set");
        assert_eq!(spec.user.as_deref(), Some("tom"));
        assert_eq!(spec.host, "bastion");
        assert_eq!(spec.port, Some(2222));
        // The non-tunnel param survives; the tunnel param is filtered
        // out so apply_ssl_mode etc. don't see a stale key.
        assert!(dsn
            .params
            .iter()
            .any(|(k, v)| k == "sslmode" && v == "require"));
        assert!(!dsn.params.iter().any(|(k, _)| k == "ssh_tunnel"));
    }

    #[test]
    fn malformed_ssh_tunnel_param_warns_and_leaves_field_unset() {
        // Malformed tunnel doesn't fail the DSN — operator may still
        // reach the db directly. Field stays None, the param is
        // dropped, and the warning lands in tracing.
        let dsn = Dsn::parse("postgres://db/app?ssh_tunnel=:bad-port:99999").unwrap();
        assert!(dsn.ssh_tunnel.is_none());
        assert!(!dsn.params.iter().any(|(k, _)| k == "ssh_tunnel"));
    }

    #[test]
    fn redacted_appends_ssh_tunnel_when_present() {
        let dsn = Dsn::parse("postgres://app:pw@db/app?ssh_tunnel=tom@bastion").unwrap();
        let s = dsn.redacted();
        assert!(s.contains("***"), "password should be masked: {s}");
        assert!(
            s.contains("via ssh://tom@bastion"),
            "tunnel target should appear: {s}"
        );
    }

    #[test]
    fn redact_url_masks_userinfo_and_password_params() {
        // Inline userinfo.
        assert_eq!(
            super::redact_url("postgres://user:s3cret@host:5432/db"),
            "postgres://***@host:5432/db"
        );
        // JDBC scheme + password query param (no userinfo).
        assert_eq!(
            super::redact_url("jdbc:postgresql://host/db?user=app&password=s3cret"),
            "jdbc:postgresql://host/db?user=app&password=***"
        );
        // Both userinfo and a trailing password param, mid-query.
        assert_eq!(
            super::redact_url("postgres://u:p@host/db?password=abc&sslmode=require"),
            "postgres://***@host/db?password=***&sslmode=require"
        );
        // pwd= alias.
        assert_eq!(
            super::redact_url("postgresql://host/db?pwd=hunter2"),
            "postgresql://host/db?pwd=***"
        );
        // Nothing to redact — passes through unchanged.
        assert_eq!(
            super::redact_url("postgres://host:5432/db?sslmode=disable"),
            "postgres://host:5432/db?sslmode=disable"
        );
        // Garbage that failed to parse still gets userinfo scrubbed.
        assert_eq!(
            super::redact_url("postgres://admin:letmein@:notaport/x"),
            "postgres://***@:notaport/x"
        );
        // Crucially: the raw secret never survives.
        for masked in [
            super::redact_url("postgres://u:topsecret@h/d"),
            super::redact_url("jdbc:postgresql://h/d?password=topsecret"),
        ] {
            assert!(!masked.contains("topsecret"), "leak: {masked}");
        }
    }

    // --- Security-review repros: passwords containing `/` or `@` ----------

    #[test]
    fn redact_url_masks_jdbc_password_containing_slash() {
        // Was: unchanged (LEAK) — the naive "authority ends at the
        // first '/'" rule cut the authority at the '/' inside the
        // password, leaving "ss@db.host/app" past the "userinfo" scan
        // window entirely unmasked.
        let masked = super::redact_url("jdbc:postgresql://svc:pa/ss@db.host/app");
        assert_eq!(masked, "jdbc:postgresql://***@db.host/app");
        assert!(!masked.contains("pa/ss"), "leak: {masked}");
    }

    #[test]
    fn redact_url_masks_password_containing_at() {
        // Was: "postgres://***@ssw0rd@db.host/app" (LEAK) — matching
        // the FIRST '@' left the rest of the password, "ssw0rd@", in
        // the output. The fix takes the LAST '@' before the path.
        let masked = super::redact_url("postgres://svc:p@ssw0rd@db.host/app");
        assert_eq!(masked, "postgres://***@db.host/app");
        assert!(!masked.contains("ssw0rd"), "leak: {masked}");
    }

    #[test]
    fn redact_url_masks_password_containing_question_mark_or_hash() {
        // Was: unchanged (LEAK). The userinfo scan cut the string at
        // the FIRST '?' or '#' anywhere in it — which, for a password
        // holding one, landed before the real '@'. No userinfo was
        // found, so nothing was masked, and `redact_url` is exactly
        // what runs on a URL that failed to parse, on its way to the
        // log.
        for (raw, want) in [
            ("postgres://u:p?ss@h/d", "postgres://***@h/d"),
            ("postgres://u:p#ss@h/d", "postgres://***@h/d"),
            (
                "postgres://svc:pa?s#s@db.host:5432/app",
                "postgres://***@db.host:5432/app",
            ),
            // No path at all — the ambiguous shape, resolved towards
            // masking.
            ("postgres://u:p?ss@h", "postgres://***@h"),
            // A password mixing '/' with '?' cannot be parsed back
            // out, but it must still never be printed.
            ("postgres://u:p/s?s@h:5432/d", "postgres://***@h:5432/d"),
            // Found by `redact_url_never_leaks_any_raw_password`: with
            // '@', '/' and '?' all in the password, `split_authority`
            // picks the FIRST '@' as the boundary and the rest of the
            // password ("/?") survived past the mask. Redaction cuts
            // at the last plausible '@', not the parser's.
            ("postgres://u:@/?@h:5432/d", "postgres://***@h:5432/d"),
        ] {
            let masked = super::redact_url(raw);
            assert_eq!(masked, want, "for {raw}");
            assert!(!masked.contains("ss"), "leak: {masked}");
        }
    }

    #[test]
    fn redact_url_leaves_an_at_sign_in_a_query_parameter_alone() {
        // The other side of the rule: once the path has begun, a '?'
        // really does start the query, so an '@' in a parameter value
        // is not a userinfo boundary and the host stays readable.
        assert_eq!(
            super::redact_url("postgres://db.host:5432/app?application_name=svc@box"),
            "postgres://db.host:5432/app?application_name=svc@box"
        );
    }

    #[test]
    fn parses_password_containing_question_mark_or_hash() {
        // Was: user=None, host="u", port parse of "p" -> DsnError, so
        // the string fell through to `redact_url` unparsed.
        let d = Dsn::parse("postgres://u:p?ss@h/d").unwrap();
        assert_eq!(d.user.as_deref(), Some("u"));
        assert_eq!(d.password.as_deref(), Some("p?ss"));
        assert_eq!(d.host, "h");
        assert_eq!(d.dbname, "d");

        let d = Dsn::parse("postgres://svc:pa#ss@db.host:5432/app").unwrap();
        assert_eq!(d.password.as_deref(), Some("pa#ss"));
        assert_eq!(d.host, "db.host");
        assert_eq!(d.port, 5432);
        assert_eq!(d.dbname, "app");
    }

    #[test]
    fn a_query_parameter_is_not_mistaken_for_userinfo() {
        // The bound on the userinfo search has to stop at the query
        // once a path has begun, or `@` in a parameter value would be
        // read as the credential boundary.
        let d = Dsn::parse("postgres://db.host:5432/app?application_name=svc@box").unwrap();
        assert_eq!(d.user, None);
        assert_eq!(d.password, None);
        assert_eq!(d.host, "db.host");
        assert_eq!(d.dbname, "app");
    }

    #[test]
    fn parses_password_containing_slash_and_colon() {
        // Was: host="app:pa", dbname="ss@db.host:5432/orders" — the
        // authority/path split (on the first '/') ran before the
        // userinfo split, so a '/' inside the password was mistaken
        // for the path separator.
        let d = Dsn::parse("postgres://app:pa:1234/ss@db.host:5432/orders").unwrap();
        assert_eq!(d.user.as_deref(), Some("app"));
        assert_eq!(d.password.as_deref(), Some("pa:1234/ss"));
        assert_eq!(d.host, "db.host");
        assert_eq!(d.port, 5432);
        assert_eq!(d.dbname, "orders");
        let r = d.redacted();
        assert!(!r.contains("pa:1234/ss"), "leak: {r}");
        assert!(!r.contains("app:pa"), "leak: {r}");
    }

    #[test]
    fn parses_password_containing_embedded_at() {
        let d = Dsn::parse("postgres://svc:p@ssw0rd@db.host/app").unwrap();
        assert_eq!(d.user.as_deref(), Some("svc"));
        assert_eq!(d.password.as_deref(), Some("p@ssw0rd"));
        assert_eq!(d.host, "db.host");
        assert_eq!(d.dbname, "app");
    }

    #[test]
    fn belt_and_braces_redacted_host_never_carries_colon_or_at() {
        // However mangled the userinfo, `host` must come out clean —
        // if it ever picked up a stray ':' or '@' from a misparsed
        // password, `redacted()` would echo raw credential material.
        for dsn_str in [
            "postgres://svc:p@ssw0rd@db.host/app",
            "postgres://app:pa:1234/ss@db.host:5432/orders",
            "postgres://user:s3cr3t/with/slashes@db.example.com:5432/orders",
        ] {
            let d = Dsn::parse(dsn_str).unwrap();
            assert!(
                !d.host.contains(':') && !d.host.contains('@'),
                "dirty host {:?} from {dsn_str}",
                d.host
            );
            let r = d.redacted();
            if let Some(pw) = &d.password {
                assert!(!r.contains(pw.as_str()), "redacted() leaked password: {r}");
            }
        }
    }

    #[test]
    fn userinfo_is_percent_decoded() {
        // libpq decodes percent-escapes in a URI's userinfo; pgman
        // matches that so a password containing `?` or `#` (which
        // can't appear raw — they start the query/fragment) can still
        // be expressed by the caller via percent-encoding.
        let d = Dsn::parse("postgres://al%69ce:p%40ss%3Fw0rd@h:5432/d").unwrap();
        assert_eq!(d.user.as_deref(), Some("alice"));
        assert_eq!(d.password.as_deref(), Some("p@ss?w0rd"));
    }

    #[test]
    fn percent_decode_is_lenient_about_malformed_escapes() {
        // A stray '%' or a truncated/non-hex escape passes through
        // literally rather than erroring the whole DSN.
        assert_eq!(super::percent_decode("100%"), "100%");
        assert_eq!(super::percent_decode("100%2"), "100%2");
        assert_eq!(super::percent_decode("100%zz"), "100%zz");
        assert_eq!(super::percent_decode("a%20b"), "a b");
    }

    #[test]
    fn percent_decode_never_panics_on_percent_before_multibyte_char() {
        // Regression guard: slicing the hex digits by byte offset
        // instead of comparing raw bytes would panic here, because
        // the second "hex" byte lands mid-codepoint of 'é' (2 bytes).
        let _ = super::percent_decode("%aé");
        let _ = super::percent_decode("%a\u{1F600}");
    }

    #[test]
    fn apply_ssl_mode_maps_url_params_to_tokio_postgres_modes() {
        use super::TlsVerify;
        use tokio_postgres::config::SslMode;
        fn parsed(s: &str) -> (tokio_postgres::Config, TlsVerify) {
            let dsn = Dsn::parse(s).unwrap();
            let mut cfg = tokio_postgres::Config::new();
            let verify = super::apply_ssl_mode(&mut cfg, &dsn, &super::RootSource::Default);
            (cfg, verify)
        }
        // Default — no sslmode in URL — is Prefer, no verify.
        let (cfg, v) = parsed("postgres://h/d");
        assert_eq!(cfg.get_ssl_mode(), SslMode::Prefer);
        assert_eq!(v, TlsVerify::Nothing);

        let (cfg, v) = parsed("postgres://h/d?sslmode=disable");
        assert_eq!(cfg.get_ssl_mode(), SslMode::Disable);
        assert_eq!(v, TlsVerify::Nothing);

        let (cfg, v) = parsed("postgres://h/d?sslmode=prefer");
        assert_eq!(cfg.get_ssl_mode(), SslMode::Prefer);
        assert_eq!(v, TlsVerify::Nothing);

        // `require`: encrypt, no verify (libpq semantics).
        let (cfg, v) = parsed("postgres://h/d?sslmode=require");
        assert_eq!(cfg.get_ssl_mode(), SslMode::Require);
        assert_eq!(v, TlsVerify::Nothing, "sslmode=require should not verify");

        // verify-* upgrades to Require AND turns verification on;
        // only verify-full checks the hostname.
        let (cfg, v) = parsed("postgres://h/d?sslmode=verify-full");
        assert_eq!(cfg.get_ssl_mode(), SslMode::Require);
        assert_eq!(v, TlsVerify::ChainAndHostname);

        let (cfg, v) = parsed("postgres://h/d?sslmode=verify-ca");
        assert_eq!(cfg.get_ssl_mode(), SslMode::Require);
        assert_eq!(v, TlsVerify::Chain);

        // `allow`: same wire outcome as `prefer` (see apply_ssl_mode's
        // doc comment for why pgman can't preserve libpq's
        // plaintext-first negotiation order).
        let (cfg, v) = parsed("postgres://h/d?sslmode=allow");
        assert_eq!(cfg.get_ssl_mode(), SslMode::Prefer);
        assert_eq!(v, TlsVerify::Nothing);
    }

    #[test]
    fn only_a_plaintext_tolerant_sslmode_falls_back_to_plaintext() {
        use super::{plaintext_fallback_allowed, TlsVerify};
        for (url, allowed) in [
            ("postgres://h/d", true),
            ("postgres://h/d?sslmode=disable", true),
            ("postgres://h/d?sslmode=allow", true),
            ("postgres://h/d?sslmode=prefer", true),
            ("postgres://h/d?sslmode=require", false),
            ("postgres://h/d?sslmode=verify-ca", false),
            ("postgres://h/d?sslmode=verify-full", false),
        ] {
            let dsn = Dsn::parse(url).unwrap();
            let mut cfg = tokio_postgres::Config::new();
            let verify = super::apply_ssl_mode(&mut cfg, &dsn, &super::RootSource::Default);
            assert_eq!(
                plaintext_fallback_allowed(verify, cfg.get_ssl_mode()),
                allowed,
                "{url}"
            );
        }
        // A verifying mode never falls back, whatever the wire mode says.
        assert!(!plaintext_fallback_allowed(
            TlsVerify::Chain,
            tokio_postgres::config::SslMode::Prefer
        ));
    }

    #[test]
    fn sslrootcert_and_revocation_params_are_read_not_ignored() {
        use super::{root_source, RootSource};
        let src = |url: &str| root_source(&Dsn::parse(url).unwrap());
        assert_eq!(src("postgres://h/d"), Ok(RootSource::Default));
        assert_eq!(src("postgres://h/d?sslrootcert="), Ok(RootSource::Default));
        assert_eq!(
            src("postgres://h/d?sslrootcert=system"),
            Ok(RootSource::Default)
        );
        assert_eq!(
            src("postgres://h/d?sslmode=verify-full&sslrootcert=/etc/ssl/ca.pem"),
            Ok(RootSource::File("/etc/ssl/ca.pem".into()))
        );
        assert_eq!(
            src("postgres://h/d?SSLROOTCERT=ca.pem"),
            Ok(RootSource::File("ca.pem".into()))
        );
        for p in ["sslcrl=crl.pem", "sslcrldir=/etc/crl"] {
            let err = src(&format!("postgres://h/d?sslmode=verify-full&{p}")).unwrap_err();
            assert!(err.contains("not supported"), "{p}: {err}");
        }
        // Client certificates are ignored (with a log line), not refused.
        assert_eq!(
            src("postgres://h/d?sslcert=c.pem&sslkey=k.pem"),
            Ok(RootSource::Default)
        );
    }

    /// libpq: `require` with a CA file checks the chain, as `verify-ca`.
    #[test]
    fn require_with_an_sslrootcert_file_checks_the_chain() {
        use super::{apply_ssl_mode, RootSource, TlsVerify};
        let dsn = Dsn::parse("postgres://h/d?sslmode=require&sslrootcert=ca.pem").unwrap();
        let file = RootSource::File("ca.pem".into());
        let mut cfg = tokio_postgres::Config::new();
        assert_eq!(apply_ssl_mode(&mut cfg, &dsn, &file), TlsVerify::Chain);
        // prefer stays unverified, as in libpq.
        let dsn = Dsn::parse("postgres://h/d?sslmode=prefer&sslrootcert=ca.pem").unwrap();
        assert_eq!(apply_ssl_mode(&mut cfg, &dsn, &file), TlsVerify::Nothing);
        // verify-full is still the hostname check too.
        let dsn = Dsn::parse("postgres://h/d?sslmode=verify-full&sslrootcert=ca.pem").unwrap();
        assert_eq!(
            apply_ssl_mode(&mut cfg, &dsn, &file),
            TlsVerify::ChainAndHostname
        );
    }

    /// The verify-ca verifier against real certificates
    /// (`tests/fixtures/tls`, made with openssl, valid to 2126): a leaf
    /// for `db.internal.test` signed by `ca.pem`, and one with the same
    /// name signed by a CA nobody trusts.
    mod verify_ca {
        use rustls::client::danger::ServerCertVerifier;
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};

        fn cert(pem: &[u8]) -> CertificateDer<'static> {
            CertificateDer::from_pem_slice(pem).unwrap()
        }

        fn roots() -> rustls::RootCertStore {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let mut roots = rustls::RootCertStore::empty();
            roots
                .add(cert(include_bytes!("../tests/fixtures/tls/ca.pem")))
                .unwrap();
            roots
        }

        fn check(
            verifier: &dyn ServerCertVerifier,
            leaf: &[u8],
            host: &str,
        ) -> Result<(), rustls::Error> {
            let now = UnixTime::since_unix_epoch(std::time::Duration::from_secs(1_800_000_000));
            let name = ServerName::try_from(host.to_string()).unwrap();
            verifier
                .verify_server_cert(&cert(leaf), &[], &name, &[], now)
                .map(|_| ())
        }

        const TRUSTED: &[u8] = include_bytes!("../tests/fixtures/tls/leaf-ca.pem");
        const UNTRUSTED: &[u8] = include_bytes!("../tests/fixtures/tls/leaf-other-ca.pem");

        const CA_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/ca.pem");

        /// `sslrootcert=<file>`: the file's CA is trusted, and only it —
        /// the same leaf the OS store would never vouch for passes, and
        /// one from another CA is refused.
        #[test]
        fn an_sslrootcert_file_is_the_trust_store() {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let roots = super::super::roots_from_file(std::path::Path::new(CA_FILE)).unwrap();
            assert_eq!(roots.len(), 1);
            let v = super::super::ChainOnlyVerifier::new(roots).unwrap();
            assert!(check(&v, TRUSTED, "db.internal.test").is_ok());
            assert!(check(&v, UNTRUSTED, "db.internal.test").is_err());
        }

        #[test]
        fn an_unusable_sslrootcert_file_is_an_error_not_the_default_store() {
            use super::super::roots_from_file;
            let missing = roots_from_file(std::path::Path::new("/nonexistent/pgman/ca.pem"));
            assert!(missing.unwrap_err().starts_with("sslrootcert /nonexistent"));
            // A readable file with no certificate in it.
            let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
            let empty = roots_from_file(std::path::Path::new(manifest)).unwrap_err();
            assert!(empty.contains("no certificate"), "{empty}");
            // And the connector build surfaces it, so `connect` fails
            // closed instead of trusting the default store.
            let source = super::super::RootSource::File("/nonexistent/pgman/ca.pem".into());
            assert!(
                super::super::build_tls_connector(super::super::TlsVerify::Chain, &source).is_err()
            );
        }

        #[test]
        fn a_trusted_chain_passes_whatever_host_was_dialled() {
            let v = super::super::ChainOnlyVerifier::new(roots()).unwrap();
            assert!(check(&v, TRUSTED, "db.internal.test").is_ok());
            // Through a tunnel the host is `localhost`; by IP, an address.
            assert!(check(&v, TRUSTED, "localhost").is_ok());
            assert!(check(&v, TRUSTED, "10.0.0.5").is_ok());
        }

        #[test]
        fn an_untrusted_chain_is_still_refused() {
            let v = super::super::ChainOnlyVerifier::new(roots()).unwrap();
            let err = check(&v, UNTRUSTED, "db.internal.test").unwrap_err();
            assert!(
                matches!(
                    err,
                    rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)
                ),
                "{err:?}"
            );
            // A wrong name must not paper over an untrusted chain either.
            assert!(check(&v, UNTRUSTED, "localhost").is_err());
        }

        #[test]
        fn an_expired_certificate_is_still_refused() {
            let v = super::super::ChainOnlyVerifier::new(roots()).unwrap();
            let later = UnixTime::since_unix_epoch(std::time::Duration::from_secs(5_000_000_000));
            let name = ServerName::try_from("localhost").unwrap();
            let err = v
                .verify_server_cert(&cert(TRUSTED), &[], &name, &[], later)
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    rustls::Error::InvalidCertificate(rustls::CertificateError::Expired)
                        | rustls::Error::InvalidCertificate(
                            rustls::CertificateError::ExpiredContext { .. }
                        )
                ),
                "{err:?}"
            );
        }

        #[test]
        fn each_sslmode_gets_the_verifier_it_names() {
            use super::super::{server_verifier, TlsVerify};
            let v = |mode| server_verifier(mode, roots()).unwrap();
            // verify-full: the chain and the name.
            let full = v(TlsVerify::ChainAndHostname);
            assert!(check(full.as_ref(), TRUSTED, "db.internal.test").is_ok());
            assert!(check(full.as_ref(), TRUSTED, "localhost").is_err());
            assert!(check(full.as_ref(), UNTRUSTED, "db.internal.test").is_err());
            // verify-ca: the chain, any name.
            let ca = v(TlsVerify::Chain);
            assert!(check(ca.as_ref(), TRUSTED, "localhost").is_ok());
            assert!(check(ca.as_ref(), UNTRUSTED, "db.internal.test").is_err());
            // require / prefer: nothing checked.
            let none = v(TlsVerify::Nothing);
            assert!(check(none.as_ref(), UNTRUSTED, "localhost").is_ok());
        }
    }

    /// Real TLS handshakes, end to end: pgman's connector, driven by
    /// tokio-postgres, against an in-process server that speaks just
    /// enough of the Postgres protocol — the SSLRequest, then a rustls
    /// server session — to read the startup message *over TLS* and
    /// answer with an ErrorResponse. The Docker test servers run without
    /// SSL, so this is the one place a handshake, the crypto provider's
    /// key exchange and signature checks, and the sslmode verifiers all
    /// run for real. The certificates are made per test with rcgen (no
    /// key is ever committed): a P-256 CA, and a leaf for
    /// `db.internal.test` it signs.
    mod handshake {
        use super::super::{build_tls_connector, tls_connector, TlsVerify};
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        use std::io::{Read, Write};

        /// What the server says once it has read the startup message;
        /// the client seeing it proves application data crossed the
        /// encrypted channel both ways.
        const GREETING: &str = "pgman tls handshake test: startup message received";

        /// A throwaway CA and the server certificate it signed.
        struct Pki {
            ca: CertificateDer<'static>,
            leaf: CertificateDer<'static>,
            leaf_key: PrivateKeyDer<'static>,
        }

        fn pki() -> Pki {
            pki_named("pgman handshake test ca")
        }

        /// A PKI whose CA is called `ca_name`. Two CAs need two names: a
        /// verifier finds the issuer by name, so a namesake would fail as a
        /// bad signature rather than an unknown issuer.
        fn pki_named(ca_name: &str) -> Pki {
            use rcgen::{
                BasicConstraints, CertificateParams, CertifiedIssuer, DnType,
                ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
            };
            let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
            ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
            ca.distinguished_name.push(DnType::CommonName, ca_name);
            let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();

            let mut leaf = CertificateParams::new(vec!["db.internal.test".to_string()]).unwrap();
            leaf.distinguished_name
                .push(DnType::CommonName, "db.internal.test");
            leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
            let leaf_key = KeyPair::generate().unwrap();
            let leaf_cert = leaf.signed_by(&leaf_key, &ca).unwrap();
            Pki {
                ca: ca.der().clone(),
                leaf: leaf_cert.der().clone(),
                leaf_key: PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
            }
        }

        fn roots(ca: &CertificateDer<'static>) -> rustls::RootCertStore {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(ca.clone()).unwrap();
            roots
        }

        /// Accept one connection on an ephemeral port and play the
        /// server's side, presenting `pki`'s leaf. Returns the port and
        /// a handle yielding the startup message's bytes, or why the
        /// server gave up.
        fn serve_once(pki: &Pki) -> (u16, std::thread::JoinHandle<Result<Vec<u8>, String>>) {
            let chain = vec![pki.leaf.clone()];
            let key = pki.leaf_key.clone_key();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let handle = std::thread::spawn(move || {
                let (mut tcp, _) = listener.accept().map_err(|e| e.to_string())?;
                let timeout = Some(std::time::Duration::from_secs(10));
                tcp.set_read_timeout(timeout).map_err(|e| e.to_string())?;
                // SSLRequest: length 8, code 80877103. Answer 'S'.
                let mut req = [0u8; 8];
                tcp.read_exact(&mut req).map_err(|e| e.to_string())?;
                if req != [0, 0, 0, 8, 4, 210, 22, 47] {
                    return Err(format!("not an SSLRequest: {req:?}"));
                }
                tcp.write_all(b"S").map_err(|e| e.to_string())?;

                let config = rustls::ServerConfig::builder()
                    .with_no_client_auth()
                    .with_single_cert(chain, key)
                    .map_err(|e| e.to_string())?;
                let conn = rustls::ServerConnection::new(std::sync::Arc::new(config))
                    .map_err(|e| e.to_string())?;
                let mut tls = rustls::StreamOwned::new(conn, tcp);

                // StartupMessage: Int32 length (itself included), then the body.
                let mut len = [0u8; 4];
                tls.read_exact(&mut len).map_err(|e| e.to_string())?;
                let len = u32::from_be_bytes(len) as usize;
                let mut startup = vec![0u8; len.saturating_sub(4)];
                tls.read_exact(&mut startup).map_err(|e| e.to_string())?;

                // ErrorResponse: 'E', Int32 length, fields, terminator.
                let mut fields = Vec::new();
                for (code, value) in [(b'S', "FATAL"), (b'C', "08000"), (b'M', GREETING)] {
                    fields.push(code);
                    fields.extend_from_slice(value.as_bytes());
                    fields.push(0);
                }
                fields.push(0);
                let mut msg = vec![b'E'];
                msg.extend_from_slice(&(fields.len() as u32 + 4).to_be_bytes());
                msg.extend_from_slice(&fields);
                tls.write_all(&msg).map_err(|e| e.to_string())?;
                tls.flush().map_err(|e| e.to_string())?;
                tls.conn.send_close_notify();
                let _ = tls.flush();
                Ok(startup)
            });
            (port, handle)
        }

        /// Connect to `serve_once`'s server with `connector`, naming the
        /// server `host` (SNI, and the name verify-full checks) while
        /// dialling 127.0.0.1. Ok(server's message) or Err(client error).
        async fn connect(
            connector: tokio_postgres_rustls::MakeRustlsConnect,
            port: u16,
            host: &str,
        ) -> Result<String, String> {
            let mut cfg = tokio_postgres::Config::new();
            cfg.host(host)
                .hostaddr(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
                .port(port)
                .user("pgman_tls")
                .dbname("pgman_tls")
                .ssl_mode(tokio_postgres::config::SslMode::Require)
                .connect_timeout(std::time::Duration::from_secs(10));
            match cfg.connect(connector).await {
                Ok(_) => Err("the test server never accepts a login".into()),
                Err(e) => match e.as_db_error() {
                    Some(db) => Ok(db.message().to_string()),
                    None => Err(super::super::chain_message(&e)),
                },
            }
        }

        /// The handshake completed: the server read the startup message
        /// through TLS and the client read the server's reply.
        fn assert_talked(client: Result<String, String>, server: Result<Vec<u8>, String>) {
            assert_eq!(client.as_deref(), Ok(GREETING));
            let startup = server.expect("server side of the handshake");
            let text = String::from_utf8_lossy(&startup);
            assert!(text.contains("user\0pgman_tls\0"), "{text:?}");
        }

        /// Read an SSLRequest on `tcp`, answer 'S' and take the TLS
        /// handshake with `pki`'s leaf.
        fn accept_tls(
            mut tcp: std::net::TcpStream,
            pki_chain: Vec<CertificateDer<'static>>,
            key: PrivateKeyDer<'static>,
        ) -> Result<rustls::StreamOwned<rustls::ServerConnection, std::net::TcpStream>, String>
        {
            tcp.set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .map_err(|e| e.to_string())?;
            let mut req = [0u8; 8];
            tcp.read_exact(&mut req).map_err(|e| e.to_string())?;
            if req != [0, 0, 0, 8, 4, 210, 22, 47] {
                return Err(format!("not an SSLRequest: {req:?}"));
            }
            tcp.write_all(b"S").map_err(|e| e.to_string())?;
            let config = rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(pki_chain, key)
                .map_err(|e| e.to_string())?;
            let conn = rustls::ServerConnection::new(std::sync::Arc::new(config))
                .map_err(|e| e.to_string())?;
            Ok(rustls::StreamOwned::new(conn, tcp))
        }

        /// The backend key [`serve_login_then_cancel`] hands out.
        const PID: u32 = 4242;
        const SECRET: u32 = 0x5ec2e7;

        /// What [`serve_login_then_cancel`]'s server thread returns: the
        /// cancel request's (code, pid, secret).
        type CancelSeen = std::thread::JoinHandle<Result<(u32, u32, u32), String>>;

        /// Accept a TLS login (any user, no password) and answer it with
        /// backend key [`PID`]/[`SECRET`] and ready-for-query, then accept a
        /// second TLS connection and return the cancel request read on it:
        /// (code, pid, secret).
        fn serve_login_then_cancel(pki: &Pki) -> (u16, CancelSeen) {
            let chain = vec![pki.leaf.clone()];
            let key = pki.leaf_key.clone_key();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let handle = std::thread::spawn(move || {
                let (tcp, _) = listener.accept().map_err(|e| e.to_string())?;
                let mut tls = accept_tls(tcp, chain.clone(), key.clone_key())?;
                let mut len = [0u8; 4];
                tls.read_exact(&mut len).map_err(|e| e.to_string())?;
                let mut startup = vec![0u8; (u32::from_be_bytes(len) as usize).saturating_sub(4)];
                tls.read_exact(&mut startup).map_err(|e| e.to_string())?;
                let mut out = Vec::new();
                out.extend_from_slice(&[b'R', 0, 0, 0, 8, 0, 0, 0, 0]);
                out.extend_from_slice(&[b'K', 0, 0, 0, 12]);
                out.extend_from_slice(&PID.to_be_bytes());
                out.extend_from_slice(&SECRET.to_be_bytes());
                out.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
                tls.write_all(&out).map_err(|e| e.to_string())?;
                tls.flush().map_err(|e| e.to_string())?;
                // A plaintext try comes first and gives up at the TLS
                // step; the cancel is on a later connection.
                for _ in 0..4 {
                    let (tcp, _) = listener.accept().map_err(|e| e.to_string())?;
                    let Ok(mut cancel) = accept_tls(tcp, chain.clone(), key.clone_key()) else {
                        continue;
                    };
                    let mut req = [0u8; 16];
                    if cancel.read_exact(&mut req).is_err() {
                        continue;
                    }
                    let word = |i: usize| u32::from_be_bytes(req[i..i + 4].try_into().unwrap());
                    if word(0) != 16 {
                        return Err(format!("not a cancel request: {req:?}"));
                    }
                    drop(tls);
                    return Ok((word(4), word(8), word(12)));
                }
                Err("no cancel request arrived".to_string())
            });
            (port, handle)
        }

        /// A session opened with `sslmode=require` is cancelled over TLS:
        /// tokio-postgres refuses a plaintext cancel for it, which is what
        /// left the editor's ctrl-c (and pgman run's, and the patch
        /// runner's) unable to stop a statement on RDS.
        #[tokio::test]
        async fn a_session_that_requires_tls_is_cancelled_over_tls() {
            let (port, server) = serve_login_then_cancel(&pki());
            let mut cfg = tokio_postgres::Config::new();
            cfg.host("x")
                .hostaddr(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
                .port(port)
                .user("pgman_tls")
                .dbname("pgman_tls")
                .ssl_mode(tokio_postgres::config::SslMode::Require)
                .connect_timeout(std::time::Duration::from_secs(10));
            let (client, connection) = cfg
                .connect(
                    build_tls_connector(TlsVerify::Nothing, &super::super::RootSource::Default)
                        .unwrap(),
                )
                .await
                .expect("the fake server's login");
            tokio::spawn(connection);
            let token = client.cancel_token();
            assert!(
                token.cancel_query(tokio_postgres::NoTls).await.is_err(),
                "the premise: plaintext is refused for this session"
            );
            super::super::cancel_query(&token)
                .await
                .expect("cancel sent");
            let (code, pid, secret) = tokio::task::spawn_blocking(move || server.join().unwrap())
                .await
                .unwrap()
                .expect("the server read a cancel request");
            assert_eq!((code, pid, secret), (80877102, PID, SECRET));
        }

        #[tokio::test]
        async fn sslmode_require_handshakes_with_any_certificate() {
            let (port, server) = serve_once(&pki());
            // The production builder, as `connect` calls it.
            let client = connect(
                build_tls_connector(TlsVerify::Nothing, &super::super::RootSource::Default)
                    .unwrap(),
                port,
                "x",
            )
            .await;
            assert_talked(client, server.join().unwrap());
        }

        #[tokio::test]
        async fn sslmode_verify_full_handshakes_with_a_trusted_named_certificate() {
            let pki = pki();
            let (port, server) = serve_once(&pki);
            let connector = tls_connector(TlsVerify::ChainAndHostname, roots(&pki.ca)).unwrap();
            let client = connect(connector, port, "db.internal.test").await;
            assert_talked(client, server.join().unwrap());
        }

        #[tokio::test]
        async fn sslmode_verify_ca_handshakes_whatever_host_was_dialled() {
            let pki = pki();
            let (port, server) = serve_once(&pki);
            let connector = tls_connector(TlsVerify::Chain, roots(&pki.ca)).unwrap();
            let client = connect(connector, port, "localhost").await;
            assert_talked(client, server.join().unwrap());
        }

        #[tokio::test]
        async fn sslmode_verify_full_refuses_a_certificate_for_another_name() {
            let pki = pki();
            let (port, server) = serve_once(&pki);
            let connector = tls_connector(TlsVerify::ChainAndHostname, roots(&pki.ca)).unwrap();
            let err = connect(connector, port, "localhost").await.unwrap_err();
            assert!(err.contains("not valid for name"), "{err}");
            assert!(
                server.join().unwrap().is_err(),
                "server must not get the startup message"
            );
        }

        #[tokio::test]
        async fn sslmode_verify_ca_refuses_an_untrusted_chain() {
            let (port, server) = serve_once(&pki());
            // A CA that did not sign the server's certificate.
            let other = pki_named("some other ca");
            let connector = tls_connector(TlsVerify::Chain, roots(&other.ca)).unwrap();
            let err = connect(connector, port, "db.internal.test")
                .await
                .unwrap_err();
            assert!(err.contains("UnknownIssuer"), "{err}");
            assert!(
                server.join().unwrap().is_err(),
                "server must not get the startup message"
            );
        }
    }

    #[test]
    fn rejects_empty_authority() {
        assert_eq!(Dsn::parse("postgres://"), Err(DsnError::MissingHost));
    }

    #[test]
    fn redacted_masks_password() {
        let d = Dsn::parse("postgres://alice:s3cret@h:5432/orders").unwrap();
        let r = d.redacted();
        assert!(r.contains("alice"), "user shown: {r}");
        assert!(!r.contains("s3cret"), "password leaked: {r}");
        assert!(r.contains("***"));
    }

    // A tiny test-only error type with a source() — enough to exercise the
    // chain walker without depending on tokio-postgres being live.
    #[derive(Debug)]
    struct StubErr {
        msg: &'static str,
        src: Option<Box<dyn std::error::Error + 'static>>,
    }
    impl std::fmt::Display for StubErr {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.msg)
        }
    }
    impl std::error::Error for StubErr {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.src.as_deref()
        }
    }

    #[test]
    fn chain_message_concatenates_top_and_cause() {
        let inner = StubErr {
            msg: "Connection refused (os error 61)",
            src: None,
        };
        let outer = StubErr {
            msg: "error connecting to server",
            src: Some(Box::new(inner)),
        };
        assert_eq!(
            chain_message(&outer),
            "error connecting to server: Connection refused (os error 61)"
        );
    }

    #[test]
    fn chain_message_handles_no_source() {
        let only = StubErr {
            msg: "boom",
            src: None,
        };
        assert_eq!(chain_message(&only), "boom");
    }

    #[test]
    fn chain_message_avoids_duplicate_tail() {
        // Some libraries bake the cause into Display already; don't end up
        // with "io error: ECONNREFUSED: ECONNREFUSED".
        let inner = StubErr {
            msg: "ECONNREFUSED",
            src: None,
        };
        let outer = StubErr {
            msg: "io error: ECONNREFUSED",
            src: Some(Box::new(inner)),
        };
        assert_eq!(chain_message(&outer), "io error: ECONNREFUSED");
    }

    fn dsn_for(host: &str, db: &str, user: Option<&str>) -> Dsn {
        Dsn {
            host: host.to_string(),
            port: 5432,
            user: user.map(|s| s.to_string()),
            password: None,
            dbname: db.to_string(),
            params: Vec::new(),
            ssh_tunnel: None,
        }
    }

    #[test]
    fn connect_hint_recognises_refused() {
        let d = dsn_for("db.local", "x", None);
        let h = connect_hint("Connection refused (os error 61)", &d).unwrap();
        assert!(h.contains("db.local"), "got: {h}");
        assert!(h.contains("5432"), "got: {h}");
    }

    #[test]
    fn connect_hint_recognises_dns_failure() {
        let d = dsn_for("missing-host", "x", None);
        let h = connect_hint("failed to lookup address info", &d).unwrap();
        assert!(h.contains("missing-host"), "got: {h}");
    }

    #[test]
    fn connect_hint_recognises_auth_failure() {
        let d = dsn_for("h", "x", Some("alice"));
        let h = connect_hint("password authentication failed for user \"alice\"", &d).unwrap();
        assert!(h.to_lowercase().contains("password"), "got: {h}");
        assert!(h.contains("pass user:pass in --dsn"), "got: {h}");
    }

    #[test]
    fn connect_hint_does_not_suggest_supplying_a_password_the_dsn_already_carried() {
        let mut d = dsn_for("h", "x", Some("alice"));
        d.password = Some("hunter2".into());
        let h = connect_hint("password authentication failed for user \"alice\"", &d).unwrap();
        assert!(h.contains("wrong password for user \"alice\""), "got: {h}");
        assert!(h.contains("supplied one"), "got: {h}");
        assert!(!h.contains("pass user:pass"), "got: {h}");
        assert!(!h.contains("hunter2"), "the value must never surface: {h}");
    }

    #[test]
    fn connect_hint_names_where_a_missing_password_comes_from() {
        let d = Dsn::parse("postgres://alice@db/app").unwrap();
        for err in [
            "invalid configuration: password missing",
            "fe_sendauth: no password was provided",
        ] {
            let h = connect_hint(err, &d).unwrap();
            assert!(
                h.contains("PGPASSWORD") && h.contains("password_env"),
                "{err}: {h}"
            );
        }
    }

    #[test]
    fn connect_hint_recognises_missing_database() {
        let d = dsn_for("h", "ghost", None);
        let h = connect_hint("database \"ghost\" does not exist", &d).unwrap();
        assert!(h.contains("ghost"), "got: {h}");
    }

    #[test]
    fn connect_hint_returns_none_for_unknown_errors() {
        let d = dsn_for("h", "x", None);
        assert!(connect_hint("something weird happened", &d).is_none());
    }

    #[test]
    fn connect_hint_recognises_ssh_tunnel_failure() {
        let mut d = dsn_for("db.internal", "app", None);
        d.ssh_tunnel = Some(crate::tunnel::SshTunnelSpec {
            user: Some("tom".into()),
            host: "bastion".into(),
            port: None,
        });
        let h = connect_hint(
            "ssh exited before the tunnel was ready (status 255): permission denied",
            &d,
        )
        .expect("ssh tunnel failure should map to a hint");
        assert!(
            h.contains("tom@bastion"),
            "hint should name the target: {h}"
        );
        assert!(
            h.contains("ssh -v"),
            "hint should suggest manual verify: {h}"
        );
    }

    #[test]
    fn application_name_defaults_to_pgman_and_its_version() {
        let d = Dsn::parse("postgres://h/db").unwrap();
        assert_eq!(
            application_name(&d),
            format!("pgman/{}", env!("CARGO_PKG_VERSION"))
        );
        // An empty value is no value.
        let d = Dsn::parse("postgres://h/db?application_name=").unwrap();
        assert!(application_name(&d).starts_with("pgman/"));
    }

    #[test]
    fn application_name_honours_the_dsn_parameter() {
        let d = Dsn::parse("postgres://h/db?application_name=svc@box").unwrap();
        assert_eq!(application_name(&d), "svc@box");
        let d = Dsn::parse("postgres://h/db?Application_Name=svc").unwrap();
        assert_eq!(application_name(&d), "svc");
    }

    #[tokio::test]
    async fn connect_via_refuses_a_dsn_that_would_open_its_own_tunnel() {
        let dsn = Dsn::parse("postgres://db.internal/app?ssh_tunnel=bastion").unwrap();
        assert!(dsn.ssh_tunnel.is_some());
        let err = connect_via(dsn, Some(1), 1000).await.unwrap_err();
        assert!(err.contains("the caller opens the tunnel"), "{err}");
    }

    #[test]
    fn read_only_refusal_hint_names_the_file_in_the_footer_and_its_path_in_the_detail() {
        let detail = QueryErrDetail {
            code: Some("25006".to_string()),
            ..Default::default()
        };
        let path = std::path::Path::new("/home/op/.config/pgman/safety.toml");
        let h = read_only_refusal_hint(
            Some(&detail),
            "cannot execute UPDATE in a read-only transaction",
            &profile(Some(path)),
        )
        .expect("25006 should map to a hint");
        assert_eq!(h.footer, READ_ONLY_FILE_HINT);
        assert!(h.footer.contains("safety.toml"), "got: {h:?}");
        assert!(h.footer.contains("read_only"), "got: {h:?}");
        assert!(h.footer.contains("docs/configuration.md"), "got: {h:?}");
        // The one-row footer never carries the path; the detail does.
        assert!(!h.footer.contains("/home/op"), "path in the footer: {h:?}");
        let full = h.detail.expect("the detail names the path");
        assert!(
            full.contains("/home/op/.config/pgman/safety.toml"),
            "got: {full}"
        );
        assert!(full.contains("read_only = false"), "got: {full}");
        assert!(!h.footer.contains("--init-config"), "got: {}", h.footer);
    }

    #[test]
    fn read_only_refusal_hint_says_how_to_get_a_file_when_there_is_none() {
        // A default profile has no safety.toml on disk: pointing at a
        // path that does not exist sent the operator looking for it.
        let detail = QueryErrDetail {
            code: Some("25006".to_string()),
            ..Default::default()
        };
        let h = read_only_refusal_hint(
            Some(&detail),
            "cannot execute UPDATE in a read-only transaction",
            &profile(None),
        )
        .expect("25006 should map to a hint");
        assert_eq!(h.footer, READ_ONLY_DEFAULT_HINT);
        assert!(h.footer.contains("--init-config"), "got: {h:?}");
        assert!(h.footer.contains("read_only = false"), "got: {h:?}");
        assert_eq!(h.detail, None, "no file, no path to name");
    }

    #[test]
    fn read_only_refusal_hint_falls_back_to_message_text_without_detail() {
        // `simple_query`'s error path doesn't always populate `detail`;
        // the message text alone must still be recognised — on both
        // branches.
        let msg = "cannot execute INSERT in a read-only transaction";
        let path = std::path::Path::new("/x/safety.toml");
        let h = read_only_refusal_hint(None, msg, &profile(Some(path)))
            .expect("message text alone should map to a hint");
        assert_eq!(h.footer, READ_ONLY_FILE_HINT);
        let h = read_only_refusal_hint(None, msg, &profile(None))
            .expect("message text alone should map to a hint");
        assert_eq!(h.footer, READ_ONLY_DEFAULT_HINT);
    }

    #[test]
    fn attach_detail_hint_follows_the_servers_hint_and_creates_a_detail_when_there_is_none() {
        let mut none = None;
        attach_detail_hint(&mut none, "ours".to_string());
        assert_eq!(none.and_then(|d| d.hint).as_deref(), Some("ours"));
        let mut server = Some(QueryErrDetail {
            code: Some("25006".to_string()),
            hint: Some("theirs".to_string()),
            ..Default::default()
        });
        attach_detail_hint(&mut server, "ours".to_string());
        let d = server.unwrap();
        assert_eq!(d.hint.as_deref(), Some("theirs\nours"));
        assert_eq!(d.code.as_deref(), Some("25006"), "the rest is kept");
    }

    #[test]
    fn read_only_refusal_hint_none_for_unrelated_errors() {
        let detail = QueryErrDetail {
            code: Some("42601".to_string()), // syntax_error
            ..Default::default()
        };
        let path = std::path::Path::new("/x/safety.toml");
        for cause in [
            profile(Some(path)),
            profile(None),
            ReadOnlyCause::Standby,
            ReadOnlyCause::Elsewhere {
                standby_unknown: true,
            },
        ] {
            assert!(read_only_refusal_hint(
                Some(&detail),
                "syntax error at or near \"FROM\"",
                &cause
            )
            .is_none());
            assert!(
                read_only_refusal_hint(None, "relation \"t\" does not exist", &cause).is_none()
            );
        }
    }

    /// The profile as the cause, `safety_toml` the file when it exists.
    fn profile(safety_toml: Option<&std::path::Path>) -> ReadOnlyCause {
        ReadOnlyCause::Profile {
            safety_toml: safety_toml.map(std::path::Path::to_path_buf),
        }
    }

    /// A refusal pgman's profile didn't cause never names safety.toml as
    /// the reason: a standby says so, `:readonly on` says how to undo
    /// it, a replica pin names the replica, and anything else says it
    /// isn't pgman's setting — with a standby among the suspects only
    /// when nobody asked the server.
    #[test]
    fn read_only_refusal_hint_blames_safety_toml_only_for_the_profile() {
        let detail = QueryErrDetail {
            code: Some("25006".to_string()),
            ..Default::default()
        };
        let msg = "cannot execute UPDATE in a read-only transaction";
        let footer = |cause: ReadOnlyCause| {
            read_only_refusal_hint(Some(&detail), msg, &cause)
                .expect("25006 maps to a hint")
                .footer
        };
        assert_eq!(footer(ReadOnlyCause::Standby), READ_ONLY_STANDBY_HINT);
        assert_eq!(
            footer(ReadOnlyCause::Toggle),
            "read-only by :readonly on · :readonly off to write"
        );
        assert!(footer(ReadOnlyCause::ReplicaPin).contains("replica"));
        assert_eq!(
            footer(ReadOnlyCause::Target("live/ledger is protected".into())),
            "read-only by --target: live/ledger is protected"
        );
        assert_eq!(
            footer(ReadOnlyCause::Elsewhere {
                standby_unknown: false
            }),
            READ_ONLY_ELSEWHERE_HINT
        );
        assert_eq!(
            footer(ReadOnlyCause::Elsewhere {
                standby_unknown: true
            }),
            READ_ONLY_ELSEWHERE_OR_STANDBY_HINT
        );
        for cause in [
            ReadOnlyCause::Standby,
            ReadOnlyCause::Toggle,
            ReadOnlyCause::ReplicaPin,
        ] {
            let f = footer(cause.clone());
            assert!(!f.contains("safety.toml"), "{cause:?}: {f}");
        }
        assert!(!READ_ONLY_ELSEWHERE_HINT.contains("standby"));
        assert!(READ_ONLY_ELSEWHERE_HINT.contains("not by pgman's safety.toml"));
        let detail_hint = read_only_refusal_hint(
            Some(&detail),
            msg,
            &ReadOnlyCause::Elsewhere {
                standby_unknown: false,
            },
        )
        .and_then(|h| h.detail)
        .expect("says where to look");
        assert!(detail_hint.contains("SHOW default_transaction_read_only"));
    }

    /// A profile the project's `.pgman/pgman.toml` made read-only: the
    /// footer names that file and block, the detail says safety.toml
    /// can't loosen it — and, when the personal side is read-only too,
    /// that it needs changing as well.
    #[test]
    fn a_project_made_read_only_refusal_names_the_project_file() {
        let detail = QueryErrDetail {
            code: Some("25006".to_string()),
            ..Default::default()
        };
        let msg = "cannot execute UPDATE in a read-only transaction";
        let hint = |personal, safety_toml: Option<&str>| {
            read_only_refusal_hint(
                Some(&detail),
                msg,
                &ReadOnlyCause::Project {
                    safety_toml: safety_toml.map(std::path::PathBuf::from),
                    personal,
                    block: "[safety.databases.ledger]".into(),
                },
            )
            .expect("25006 maps to a hint")
        };
        let only = hint(false, Some("/x/safety.toml"));
        assert_eq!(
            only.footer,
            "read-only by .pgman/pgman.toml ([safety.databases.ledger]) — see docs/configuration.md"
        );
        let d = only.detail.unwrap();
        assert!(d.contains("safety.toml can't loosen it"), "{d}");
        assert!(!d.contains("/x/safety.toml"), "{d}");
        let both = hint(true, Some("/x/safety.toml"));
        assert!(both
            .footer
            .starts_with("read-only by safety.toml and .pgman/pgman.toml"));
        assert!(both
            .detail
            .unwrap()
            .contains("read_only = true in /x/safety.toml too"));
        let default_too = hint(true, None);
        assert!(default_too
            .footer
            .starts_with("read-only by default and by .pgman/pgman.toml"));

        // `for_session` picks it from the merge's record.
        let mut writable = crate::safety::SafetyConfig::default();
        writable.default.read_only = false;
        let project = crate::project::ProjectSafety {
            default: None,
            databases: [(
                "ledger".to_string(),
                crate::safety::SafetyProfile::default(),
            )]
            .into_iter()
            .collect(),
        };
        let cfg = crate::project::merge_safety(writable, Some(&project));
        assert_eq!(
            ReadOnlyCause::for_session(&cfg, "ledger", None, Some(false), false, false),
            ReadOnlyCause::Project {
                safety_toml: None,
                personal: false,
                block: "[safety.databases.ledger]".into(),
            }
        );
        assert_eq!(
            ReadOnlyCause::for_session(&cfg, "other", None, Some(false), false, false),
            ReadOnlyCause::Elsewhere {
                standby_unknown: false
            }
        );
    }

    /// The order a session's cause is decided in: a standby whatever
    /// else holds, then the replica pin, the profile, `:readonly on`.
    #[test]
    fn a_sessions_read_only_cause_is_the_strongest_reason_that_holds() {
        let mut writable = crate::safety::SafetyConfig::default();
        writable.default.read_only = false;
        let read_only = crate::safety::SafetyConfig::default();
        let file = Some(std::path::PathBuf::from("/x/safety.toml"));
        let cause = |cfg: &crate::safety::SafetyConfig, rec, pin, toggle| {
            ReadOnlyCause::for_session(cfg, "ledger", file.clone(), rec, pin, toggle)
        };
        assert_eq!(
            cause(&read_only, Some(true), true, true),
            ReadOnlyCause::Standby
        );
        assert_eq!(
            cause(&writable, Some(true), false, false),
            ReadOnlyCause::Standby
        );
        assert_eq!(
            cause(&read_only, Some(false), true, true),
            ReadOnlyCause::ReplicaPin
        );
        assert_eq!(
            cause(&read_only, None, false, true),
            ReadOnlyCause::Profile {
                safety_toml: file.clone()
            }
        );
        assert_eq!(
            cause(&writable, Some(false), false, true),
            ReadOnlyCause::Toggle
        );
        assert_eq!(
            cause(&writable, Some(false), false, false),
            ReadOnlyCause::Elsewhere {
                standby_unknown: false
            }
        );
        assert_eq!(
            cause(&writable, None, false, false),
            ReadOnlyCause::Elsewhere {
                standby_unknown: true
            }
        );
    }
}
