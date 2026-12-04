//! A SQL script that runs its own transactions: what `pgman run` takes.
//!
//! Unlike a patch (`super::apply`), which pgman wraps in one transaction
//! of its own, a script here says where its transactions begin and end
//! (`BEGIN … COMMIT`), and anything outside them commits as it runs —
//! the way `psql -f` runs it. So pgman can say exactly what stayed
//! committed when a statement fails: the statements that ran outside a
//! transaction, and the transactions that reached their `COMMIT`. The
//! transaction open at the failure is rolled back.
//!
//! A script may switch database with psql's `\c DATABASE` on a line of
//! its own — a second database on the same server, such as a logging
//! one — so it splits into [`Segment`]s, one per database.
//! `\set ON_ERROR_STOP on` at the top is skipped (pgman always stops);
//! no other psql meta-command is read, and a transaction can't stay
//! open across a `\c` (psql would drop it with the connection).
//!
//! [`split`], [`tx_effect`] and [`plan`] are pure; [`run`] is the
//! execution on a connection the caller opened.

/// Part of a script that runs on one database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// From the `\c` that starts it; `None` for the script's start,
    /// which runs on the target's own database.
    pub database: Option<String>,
    /// The line the segment's SQL starts on (1-based).
    pub line: usize,
    pub sql: String,
}

/// A meta-command's arguments as psql reads them: separated by
/// whitespace, a double-quoted one kept whole (`""` inside for one `"`).
/// `None` for an unclosed quote. Pure.
fn meta_args(rest: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut chars = rest.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let Some(&first) = chars.peek() else {
            return Some(out);
        };
        let mut arg = String::new();
        if first == '"' {
            chars.next();
            loop {
                match chars.next()? {
                    '"' if chars.next_if_eq(&'"').is_some() => arg.push('"'),
                    '"' => break,
                    c => arg.push(c),
                }
            }
        } else {
            while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
                arg.push(c);
            }
        }
        out.push(arg);
    }
}

/// `\set ON_ERROR_STOP on` (or `true`, `yes`, `1`), which psql scripts
/// often start with, asks for what pgman always does: stop at the first
/// failure. Any other `\set` is refused: pgman can't keep going past a
/// failure, and doesn't substitute variables. Pure.
fn stops_on_error(rest: &str) -> Result<(), String> {
    match meta_args(rest).as_deref() {
        Some([name, value]) if name == "ON_ERROR_STOP" => {
            match value.to_ascii_lowercase().as_str() {
                "on" | "true" | "yes" | "1" => Ok(()),
                _ => Err(format!(
                    "\\set ON_ERROR_STOP {value}: pgman always stops at the first failure; remove the line"
                )),
            }
        }
        _ => Err(
            "\\set is a psql meta-command pgman doesn't run (only \\set ON_ERROR_STOP on, which pgman always does); pgman doesn't substitute variables"
                .to_string(),
        ),
    }
}

/// Split `text` at its `\c DATABASE` lines. `\set ON_ERROR_STOP on`
/// before any SQL is skipped (see [`stops_on_error`]); any other line starting with `\` is
/// a psql meta-command pgman doesn't run, and is refused. Pure.
pub fn split(text: &str) -> Result<Vec<Segment>, String> {
    let mut out = vec![Segment {
        database: None,
        line: 1,
        sql: String::new(),
    }];
    for (n, line) in text.lines().enumerate() {
        let lineno = n + 1;
        let trimmed = line.trim();
        let Some(meta) = trimmed.strip_prefix('\\') else {
            let seg = out.last_mut().expect("never empty");
            seg.sql.push_str(line);
            seg.sql.push('\n');
            continue;
        };
        let (cmd, rest) = meta.split_once(char::is_whitespace).unwrap_or((meta, ""));
        // Only before any SQL: later, the line could sit inside a quoted
        // string or a DO body, which skipping it would change.
        let at_top = out.len() == 1
            && crate::safety::strip_sql_comments(&out[0].sql)
                .trim()
                .is_empty();
        if cmd == "set" && at_top {
            stops_on_error(rest).map_err(|why| format!("line {lineno}: {why}"))?;
            out[0].sql.push('\n');
            continue;
        }
        if cmd != "c" && cmd != "connect" {
            return Err(format!(
                "line {lineno}: \\{cmd} is a psql meta-command pgman doesn't run; only \\c DATABASE is read"
            ));
        }
        let db = match meta_args(rest).as_deref() {
            Some([one]) if !one.is_empty() => Some(one.clone()),
            _ => None,
        }
        .ok_or_else(|| {
            format!(
                "line {lineno}: \\{cmd} takes one database name here (another user, host or port isn't followed)"
            )
        })?;
        out.push(Segment {
            database: Some(db),
            line: lineno + 1,
            sql: String::new(),
        });
    }
    Ok(out)
}

/// What a statement does to the session's transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxEffect {
    /// `BEGIN`, `START TRANSACTION`.
    Begin,
    /// `COMMIT`, `END`.
    Commit,
    /// `ROLLBACK`, `ABORT` (not `ROLLBACK TO SAVEPOINT`).
    Rollback,
    /// `COMMIT AND CHAIN` / `ROLLBACK AND CHAIN`: ends one, begins the
    /// next. `true` when it commits.
    Chain(bool),
    /// Two-phase commit (`PREPARE TRANSACTION`, `COMMIT PREPARED`…),
    /// which pgman doesn't run.
    TwoPhase,
    /// Anything else.
    None,
}

/// [`TxEffect`] of `stmt`. Pure.
pub fn tx_effect(stmt: &str) -> TxEffect {
    let toks = crate::safety::code_tokens(&crate::safety::strip_sql_comments(stmt));
    let t = |i: usize| toks.get(i).map(String::as_str);
    let chained = toks.windows(2).any(|w| w[0] == "and" && w[1] == "chain")
        && !toks
            .windows(3)
            .any(|w| w[0] == "and" && w[1] == "no" && w[2] == "chain");
    match (t(0), t(1)) {
        (Some("prepare"), Some("transaction")) => TxEffect::TwoPhase,
        (Some("commit" | "rollback"), Some("prepared")) => TxEffect::TwoPhase,
        (Some("begin"), _) | (Some("start"), Some("transaction")) => TxEffect::Begin,
        (Some("rollback"), Some("to")) | (Some("rollback"), Some("work" | "transaction"))
            if t(1) == Some("to") || t(2) == Some("to") =>
        {
            TxEffect::None
        }
        (Some("commit" | "end"), _) if chained => TxEffect::Chain(true),
        (Some("rollback" | "abort"), _) if chained => TxEffect::Chain(false),
        (Some("commit" | "end"), _) => TxEffect::Commit,
        (Some("rollback" | "abort"), _) => TxEffect::Rollback,
        _ => TxEffect::None,
    }
}

/// A segment, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub database: String,
    pub statements: Vec<String>,
    /// What safety.toml's `Confirm` guards would ask about
    /// (`super::apply::guard_confirms`), answered by the one confirmation.
    pub confirms: Vec<String>,
}

/// A script, checked and ready to confirm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub segments: Vec<Planned>,
    /// How many transactions it begins.
    pub transactions: usize,
    /// Statements that run outside any transaction, each committing as
    /// it runs (transaction control itself not counted).
    pub autocommit: usize,
}

impl Plan {
    pub fn statements(&self) -> usize {
        self.segments.iter().map(|s| s.statements.len()).sum()
    }
}

/// Check `segments` against `safety`, `target_db` being the database a
/// segment without a `\c` runs on. Refused: a database the profile
/// keeps read-only, a statement a `Block` guard stops, a script the
/// splitter can't account for, unicode-escaped names, two-phase commit,
/// and a transaction left open at a `\c` or at the end. Pure.
pub fn plan(
    safety: &crate::safety::SafetyConfig,
    target_db: &str,
    segments: &[Segment],
) -> Result<Plan, String> {
    let mut out = Vec::new();
    let mut transactions = 0;
    let mut autocommit = 0;
    let mut open_since: Option<usize> = None;
    let mut index = 0;
    for seg in segments {
        let db = seg.database.as_deref().unwrap_or(target_db);
        if let (Some(begun), Some(next)) = (open_since, &seg.database) {
            return Err(format!(
                "the transaction begun at statement {begun} is still open at \\c {next} (line {}); \
                 end it with COMMIT first",
                seg.line - 1
            ));
        }
        if seg.sql.trim().is_empty() {
            continue;
        }
        if safety.profile_for(db).read_only {
            return Err(read_only_refusal(safety, db));
        }
        let statements = crate::batch::check_statements(safety, db, &seg.sql, true, false)
            .map_err(|r| match r {
                crate::batch::Refusal::Block { kind, stmt, .. }
                | crate::batch::Refusal::Confirm { kind, stmt, .. } => {
                    format!("blocked by safety on {db}: {kind} (statement: {stmt})")
                }
                crate::batch::Refusal::Split => crate::safety::SPLIT_REFUSAL.to_string(),
                crate::batch::Refusal::ReadOnlyEscape => {
                    crate::safety::READ_ONLY_ESCAPE_REFUSAL.to_string()
                }
                crate::batch::Refusal::ServerControl => {
                    crate::safety::SERVER_CONTROL_REFUSAL.to_string()
                }
            })?;
        for s in &statements {
            index += 1;
            if let Some(why) = needs_psql(s) {
                return Err(format!("statement {index} {why}"));
            }
            if crate::safety::has_unicode_escape(s) {
                return Err(format!(
                    "statement {index} uses unicode-escaped names (U&\"…\"), which pgman can't check"
                ));
            }
            match tx_effect(s) {
                TxEffect::TwoPhase => {
                    return Err(format!(
                        "statement {index} is two-phase commit, which pgman doesn't run"
                    ))
                }
                TxEffect::Begin => {
                    if open_since.is_none() {
                        transactions += 1;
                        open_since = Some(index);
                    }
                }
                TxEffect::Commit | TxEffect::Rollback => open_since = None,
                TxEffect::Chain(_) if open_since.is_none() => {
                    // The server refuses it there; a dry run, inside a
                    // transaction of pgman's, would have it commit that.
                    return Err(format!(
                        "statement {index} is COMMIT or ROLLBACK AND CHAIN outside a transaction, which the server refuses"
                    ));
                }
                TxEffect::Chain(_) => {
                    transactions += 1;
                    open_since = Some(index);
                }
                TxEffect::None if open_since.is_none() => autocommit += 1,
                TxEffect::None => {}
            }
        }
        // The script's own BEGIN / COMMIT are what it is for, not
        // something to single out.
        let asked: Vec<String> = statements
            .iter()
            .filter(|s| !crate::safety::is_transaction_control(s))
            .cloned()
            .collect();
        out.push(Planned {
            database: db.to_string(),
            confirms: super::apply::guard_confirms(safety, db, &asked),
            statements,
        });
    }
    if let Some(begun) = open_since {
        return Err(format!(
            "the script ends inside the transaction begun at statement {begun}; end it with COMMIT"
        ));
    }
    if out.is_empty() {
        return Err("the script has no statements".to_string());
    }
    Ok(Plan {
        segments: out,
        transactions,
        autocommit,
    })
}

/// `safety` with `db` writable: statements judged as on a writable
/// session, read-only refused as itself. Pure.
fn writable_for(safety: &crate::safety::SafetyConfig, db: &str) -> crate::safety::SafetyConfig {
    let mut w = safety.clone();
    if safety.profile_for(db).read_only {
        let mut profile = safety.profile_for(db).clone();
        profile.read_only = false;
        w.databases.insert(
            safety.entry_key(db).unwrap_or_else(|| db.to_string()),
            profile,
        );
    }
    w
}

/// [`plan`], with what the operator may lift for one run: a database
/// `safety` keeps read-only, and statements a `Block` guard of its
/// stops. `floor` is the project's rules alone
/// (`project::project_floor`): what it refuses, no lift answers, and
/// nor does anything else (a script that won't split, a transaction
/// left open, two-phase commit…). The plan, and what running it lifts
/// (empty when `safety` refuses nothing). Pure.
pub fn plan_lifting(
    safety: &crate::safety::SafetyConfig,
    floor: &crate::safety::SafetyConfig,
    target_db: &str,
    segments: &[Segment],
) -> Result<(Plan, Vec<String>), String> {
    let refused = match plan(safety, target_db, segments) {
        Ok(p) => return Ok((p, Vec::new())),
        Err(e) => e,
    };
    // What no setting answers is refused as itself.
    plan(
        &crate::project::project_floor(safety, None),
        target_db,
        segments,
    )?;
    let mut p = plan(floor, target_db, segments).map_err(|e| {
        format!("{e} (set by this project's .pgman/pgman.toml, which no lift answers)")
    })?;
    let mut lifted = Vec::new();
    for seg in &mut p.segments {
        let db = seg.database.clone();
        if safety.profile_for(&db).read_only {
            // A function that acts on the server, which Postgres runs
            // even read-only, isn't what lifting read-only means: never
            // lifted, as execute never runs one. (Turning the read-only
            // setting off inside the script adds nothing: the lift opens
            // the session writable for this run.)
            if let Some((stmt, why)) = seg
                .statements
                .iter()
                .find_map(|s| acts_on_server(s).map(|why| (s, why)))
            {
                return Err(format!(
                    "{refused}. A one-run lift doesn't answer it: on {db}, which safety.toml keeps \
                     read-only, the script {why} (statement: {})",
                    crate::batch::terminal_safe(&one_line(stmt, 120))
                ));
            }
            lifted.push(format!("{db} is read-only in safety.toml"));
        }
        let writable = writable_for(safety, &db);
        for stmt in &seg.statements {
            let d = crate::safety::evaluate(&writable, &db, stmt);
            if d.guard == crate::safety::Guard::Block {
                lifted.push(format!(
                    "{} on {db}, blocked by safety.toml (statement: {})",
                    d.kind.describe(),
                    crate::batch::terminal_safe(&one_line(stmt, 120))
                ));
            }
        }
        let asked: Vec<String> = seg
            .statements
            .iter()
            .filter(|s| !crate::safety::is_transaction_control(s))
            .cloned()
            .collect();
        seg.confirms = super::apply::guard_confirms(&writable, &db, &asked);
    }
    if lifted.is_empty() {
        return Err(refused);
    }
    Ok((p, lifted))
}

/// Why `stmt` may act on the server in a way a lift of read-only must
/// not answer, if it may. Postgres runs these even read-only, so lifting
/// read-only isn't what lets them through, and a lift never does:
/// - a server-control, session, file or SQL-text function
///   (`safety::calls_server_control`, `mentions_destructive_function`)
///   called in its code, or named in any literal or body in it (a DO
///   block's, a function's, quoted however: their words are read,
///   comments included, which can only over-match);
/// - ALTER SYSTEM, CHECKPOINT, LOAD, and COPY (to or from a server file
///   or program; the client's STDIN/STDOUT is refused before);
/// - a `CALL`, whose procedure's body isn't in the script;
/// - a unicode-escaped name or string anywhere, which can't be read;
/// - in a DO block or a CREATE FUNCTION/PROCEDURE: a language other than
///   PL/pgSQL or SQL, or dynamic SQL (`EXECUTE`) or `CALL` in its body.
///
/// Pure.
pub fn acts_on_server(stmt: &str) -> Option<&'static str> {
    use crate::safety::{calls_server_control, mentions_destructive_function, SpanKind};
    const SERVER: &str = "calls a function that acts on the server (sessions, settings, files, replication, WAL, statistics, or a query given as text)";
    let code = crate::safety::code_tokens(&crate::safety::strip_sql_comments(stmt));
    let t = |i: usize| code.get(i).map(String::as_str);
    if calls_server_control(stmt) || mentions_destructive_function(stmt) {
        return Some(SERVER);
    }
    match (t(0), t(1)) {
        (Some("alter"), Some("system")) | (Some("checkpoint"), _) | (Some("load"), _) => {
            return Some("is ALTER SYSTEM, CHECKPOINT or LOAD, which act on the server")
        }
        (Some("copy"), _) => return Some("is COPY, to or from a file or program on the server"),
        (Some("call"), _) => return Some("CALLs a procedure, whose body pgman can't read"),
        _ => {}
    }
    let lower = stmt.to_ascii_lowercase();
    if lower.contains("u&\"") || lower.contains("u&'") {
        return Some("uses a unicode-escaped name or string, which pgman can't read");
    }
    // Off, the server reads backslash escapes in '…' that this lexer
    // doesn't, so a body's words would be read wrong from then on.
    if lower.contains("standard_conforming_strings") || lower.contains("backslash_quote") {
        return Some("changes how strings are read (standard_conforming_strings), which pgman reads as the server does by default");
    }
    // Every literal's text, without its quotes: a body, however quoted.
    let literals: Vec<&str> = crate::safety::scan(stmt)
        .into_iter()
        .filter_map(|sp| {
            let text = &stmt[sp.start..sp.end];
            match sp.kind {
                SpanKind::DollarQuoted => {
                    let tag = &text[..text[1..].find('$').map_or(text.len(), |n| n + 2)];
                    let rest = &text[tag.len().min(text.len())..];
                    Some(rest.strip_suffix(tag).unwrap_or(rest))
                }
                SpanKind::String => Some(text.get(1..text.len().saturating_sub(1)).unwrap_or("")),
                SpanKind::EscapeString => {
                    Some(text.get(2..text.len().saturating_sub(1)).unwrap_or(""))
                }
                _ => None,
            }
        })
        .collect();
    // Words only (not `$`, which rejoined would quote them again).
    let words = |texts: &[String]| -> Vec<String> {
        texts
            .iter()
            .flat_map(|t| {
                t.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .filter(|w| !w.is_empty())
                    .map(str::to_ascii_lowercase)
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    let all: Vec<String> = literals.iter().map(|l| l.to_string()).collect();
    let named = words(&all).join(" ");
    if calls_server_control(&named) || mentions_destructive_function(&named) {
        return Some(SERVER);
    }
    // A DO block, or CREATE [OR REPLACE] FUNCTION / PROCEDURE: code whose
    // body is one of its literals.
    let head: Vec<&str> = code
        .iter()
        .map(String::as_str)
        .filter(|w| !matches!(*w, "or" | "replace"))
        .take(2)
        .collect();
    let makes_code =
        t(0) == Some("do") || matches!(head.as_slice(), ["create", "function" | "procedure"]);
    if makes_code {
        // A function the script creates runs later, from anything that
        // calls it: a lift doesn't vouch for its body.
        if t(0) == Some("create") {
            return Some(
                "creates a function or procedure, which a one-run lift doesn't vouch for; create it beforehand",
            );
        }
        // A DO block's body is read below; one not quoted with $$ isn't
        // read as code.
        if crate::safety::scan(stmt)
            .iter()
            .any(|sp| matches!(sp.kind, SpanKind::String | SpanKind::EscapeString))
        {
            return Some(
                "is a DO block whose body isn't quoted with $$, which pgman doesn't read as code",
            );
        }
        // Each word after LANGUAGE (a column may be named language too):
        // a known other language refuses, and so does a LANGUAGE clause
        // naming neither PL/pgSQL nor SQL, or one this can't read.
        let langs: Vec<&str> = code
            .windows(2)
            .filter(|w| w[0] == "language")
            .map(|w| w[1].as_str())
            .collect();
        const OTHER: &[&str] = &[
            "c",
            "internal",
            "plperl",
            "plperlu",
            "plpython3u",
            "plpythonu",
            "plpython2u",
            "pltcl",
            "pltclu",
            "plv8",
            "plsh",
            "plr",
            "pljava",
            "pljavau",
            "plluau",
            "pllua",
        ];
        // `LANGUAGE 'plperl'` leaves LANGUAGE the DO block's last code word.
        let unread = code.last().map(String::as_str) == Some("language");
        if unread
            || langs.iter().any(|l| OTHER.contains(l))
            || (!langs.is_empty() && !langs.iter().any(|l| matches!(*l, "plpgsql" | "sql")))
        {
            return Some(
                "is code in a language other than PL/pgSQL or SQL, which pgman can't read",
            );
        }
        // An E'' string: the server decodes its escapes (\x70 for p),
        // which this doesn't, so a body's words can't be read.
        if crate::safety::scan(stmt)
            .iter()
            .any(|sp| sp.kind == SpanKind::EscapeString && stmt[sp.start..sp.end].contains('\\'))
        {
            return Some(
                "has an E'' string with backslash escapes, which pgman doesn't decode; quote the body with $$",
            );
        }
        // The body's own words: its comments taken out.
        let bodies: Vec<String> = literals
            .iter()
            .map(|l| crate::safety::strip_sql_comments(l))
            .collect();
        let body = words(&bodies);
        if body.iter().any(|w| w == "execute") {
            return Some(
                "runs dynamic SQL (EXECUTE) in a DO or function body, which pgman can't read",
            );
        }
        if body.iter().any(|w| w == "call") {
            return Some("CALLs a procedure from a DO or function body, which pgman can't read");
        }
        // Code defined inside the body (a function, trigger or rule of its
        // own, a body quoted inside it) would carry statements and a
        // language the checks below read one level deep only. A data fix
        // doesn't need it: refused.
        let body_code: Vec<String> = literals
            .iter()
            .flat_map(|l| crate::safety::code_tokens(&crate::safety::strip_sql_comments(l)))
            .collect();
        let nested = literals.iter().any(|l| {
            crate::safety::scan(l)
                .iter()
                .any(|sp| sp.kind == SpanKind::DollarQuoted)
        });
        // CREATE [OR REPLACE] [CONSTRAINT|TRUSTED|PROCEDURAL] <kind>.
        let defines = body_code.iter().enumerate().any(|(i, w)| {
            w == "create"
                && body_code[i + 1..]
                    .iter()
                    .find(|k| {
                        !matches!(
                            k.as_str(),
                            "or" | "replace" | "constraint" | "trusted" | "procedural"
                        )
                    })
                    .is_some_and(|k| {
                        matches!(
                            k.as_str(),
                            "function"
                                | "procedure"
                                | "trigger"
                                | "rule"
                                | "language"
                                | "aggregate"
                                | "operator"
                                | "cast"
                                | "extension"
                                | "event"
                        )
                    })
        });
        if nested || defines {
            return Some(
                "defines code inside a DO or function body (a function, trigger or rule of its own, or a body quoted inside it), which pgman reads one level deep only",
            );
        }
        // Statements Postgres runs read-only that act on the server, as
        // statements of the body (plpgsql runs COPY, LOAD, CHECKPOINT):
        // the body's code, its own strings taken out.
        if body_code
            .iter()
            .any(|w| matches!(w.as_str(), "copy" | "load" | "checkpoint"))
            || body_code
                .windows(2)
                .any(|w| w[0] == "alter" && w[1] == "system")
        {
            return Some(
                "runs COPY, LOAD, CHECKPOINT or ALTER SYSTEM in a DO or function body, which act on the server",
            );
        }
        // What may start a statement in the body: queries and DML, and
        // PL/pgSQL's own statements (IF, RAISE, GET DIAGNOSTICS, PERFORM,
        // assignments, loops), whose words aren't SQL statement words.
        // Any other SQL statement refuses the lift.
        if literals.iter().any(|l| refused_body_statement(l).is_some()) {
            return Some("starts a statement in its DO body that isn't a query, DML or PL/pgSQL flow (only SELECT, INSERT, UPDATE, DELETE, MERGE, WITH, VALUES, TABLE, IF, RAISE, GET DIAGNOSTICS, PERFORM, cursor statements, assignments and loops are lifted)");
        }
    }
    None
}

/// SQL statement words a DO body may start a statement with under a
/// lift: queries and DML, and the block words PL/pgSQL shares with SQL.
const BODY_STATEMENTS: &[&str] = &[
    "select", "insert", "update", "delete", "merge", "with", "values", "table", "begin", "end",
    "declare", // PL/pgSQL's cursor statements, on a cursor OPENed for a query.
    "fetch", "move", "close",
];

/// The first SQL statement word in `body` (a PL/pgSQL block) that
/// starts a statement and isn't in [`BODY_STATEMENTS`], if any: at the
/// start of each `;`-separated piece and after THEN, ELSE, LOOP, BEGIN
/// and EXCEPTION. Strings, quoted bodies and comments aren't read.
/// PL/pgSQL's own statements (RAISE, PERFORM, GET, IF, assignments…)
/// aren't SQL statement words, so pass. Pure.
fn refused_body_statement(body: &str) -> Option<String> {
    // Each word, and whether `:=` or `=` follows it: an assignment to a
    // variable, however it is named (`comment := 'x'`), not a statement.
    let mut piece: Vec<(String, bool)> = Vec::new();
    let mut pieces: Vec<Vec<(String, bool)>> = Vec::new();
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    for sp in crate::safety::scan(body) {
        if sp.kind != crate::safety::SpanKind::Code {
            continue;
        }
        let text = &body[sp.start..sp.end];
        for (n, part) in text.split(';').enumerate() {
            if n > 0 {
                pieces.push(std::mem::take(&mut piece));
            }
            let mut rest = part;
            while let Some(start) = rest.find(is_word) {
                let after = &rest[start..];
                let len = after.find(|c: char| !is_word(c)).unwrap_or(after.len());
                let next = after[len..].trim_start();
                piece.push((
                    after[..len].to_ascii_lowercase(),
                    next.starts_with(":=") || next.starts_with('='),
                ));
                rest = &after[len..];
            }
        }
    }
    pieces.push(piece);
    // Between DECLARE and its BEGIN are declarations (`comment text;`),
    // not statements, which PL/pgSQL wouldn't take there anyway.
    let mut declaring = false;
    for toks in &pieces {
        let begin = toks.iter().position(|(w, _)| w == "begin");
        // DECLARE opens a block: at a statement start only, so a column
        // named declare doesn't switch the reading off.
        let opens = toks.first().is_some_and(|(w, _)| w == "declare")
            || toks.windows(2).any(|w| {
                w[1].0 == "declare"
                    && matches!(
                        w[0].0.as_str(),
                        "then" | "else" | "loop" | "begin" | "exception"
                    )
            });
        if opens {
            declaring = true;
        }
        let first = match (declaring, begin) {
            (true, None) => continue,
            (true, Some(_)) => {
                declaring = false;
                None
            }
            (false, _) => Some(0),
        };
        let starts = first.into_iter().chain(
            toks.iter()
                .enumerate()
                .filter(|(_, (w, _))| {
                    matches!(w.as_str(), "then" | "else" | "loop" | "begin" | "exception")
                })
                .map(|(i, _)| i + 1),
        );
        for i in starts {
            let Some((w, assigned)) = toks.get(i) else {
                continue;
            };
            if !assigned
                && crate::safety::STATEMENT_KEYWORDS.contains(&w.as_str())
                && !BODY_STATEMENTS.contains(&w.as_str())
            {
                return Some(w.clone());
            }
        }
    }
    None
}

/// `s` on one line, cut at `max` characters. Pure.
fn one_line(s: &str, max: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match one.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &one[..i]),
        None => one,
    }
}

/// Why a script can't run on `db`, which `safety` keeps read-only: where
/// that comes from, and the lines that change it. Pure.
pub fn read_only_refusal(safety: &crate::safety::SafetyConfig, db: &str) -> String {
    let origin = safety.read_only_origin(db);
    if let Some(block) = origin.project.filter(|_| !origin.personal) {
        return format!(
            "{db} is kept read-only by this project's .pgman/pgman.toml ({block}), which only \
             tightens; change it there to run scripts"
        );
    }
    let why = if origin.personal_own_entry {
        "safety.toml keeps it read-only"
    } else {
        "read-only is the default"
    };
    format!(
        "{db} is read-only ({why}). To run scripts on it, set in your safety.toml \
         (pgman --init-config writes one):\n  {}\n  read_only = false",
        crate::safety::databases_table(&safety.narrowest_key(db))
    )
}

/// Why `stmt` can't be run here but would be in psql, if it can't: a
/// `COPY` to or from the client (psql streams the data; there is no one
/// here to stream it), or a psql meta-command on the same line as SQL
/// (`INSERT …; \c other`), which psql reads and the server wouldn't.
/// Pure.
pub fn needs_psql(stmt: &str) -> Option<String> {
    let trimmed = crate::safety::strip_sql_comments(stmt);
    let trimmed = trimmed.trim_start();
    if trimmed.starts_with('\\') {
        return Some(
            "is a psql meta-command after SQL on the same line; put it on a line of its own"
                .to_string(),
        );
    }
    let tokens = crate::safety::code_tokens(stmt);
    if tokens.first().is_some_and(|t| t == "copy")
        && tokens.iter().any(|t| t == "stdin" || t == "stdout")
    {
        return Some(
            "is COPY to or from the client, which needs psql to carry the data; run it there, or COPY to or from a server-side file"
                .to_string(),
        );
    }
    None
}

/// How far a segment's run got.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Statements that ran.
    pub ran: usize,
    /// Of those, the ones whose work is committed: run outside a
    /// transaction, or in one that reached its COMMIT.
    pub committed: usize,
    /// Transactions that reached their COMMIT.
    pub transactions: usize,
    /// The statement (index in the segment) that failed, and why.
    pub failed: Option<(usize, String)>,
    /// Stopped (Ctrl-C) before the statement at this index.
    pub cancelled: Option<usize>,
    /// The open transaction rolled back after a failure or cancel: the
    /// index of its BEGIN and how many statements it had run.
    pub rolled_back: Option<(usize, usize)>,
    /// What the server said while it ran (`RAISE NOTICE`, warnings): the
    /// index of the statement it came during, and the text, at most
    /// [`MAX_NOTICES`] of them.
    pub notices: Vec<(usize, String)>,
    /// Notices past [`MAX_NOTICES`], counted, not kept.
    pub notices_dropped: usize,
}

/// The most notices a run keeps, and the longest one kept whole: a
/// script that raises one per row would otherwise fill the reply.
pub const MAX_NOTICES: usize = 200;
pub const MAX_NOTICE_CHARS: usize = 1000;

/// The savepoint a dry run stands in for a script's transaction with.
pub const DRY_SAVEPOINT: &str = "pgman_dry_run";

/// Why `statements` can't be dry-run, if they can't. A dry run runs the
/// whole script in one transaction of pgman's and rolls it back, the
/// script's own transactions standing in as savepoints; so nothing that
/// can't run in a transaction (VACUUM, CONCURRENTLY…), and no
/// transaction mode a savepoint can't take (`BEGIN READ ONLY`, `SET
/// TRANSACTION …`), which the dry run would quietly drop. Pure.
pub fn dry_run_refusal(statements: &[String]) -> Option<String> {
    for (i, stmt) in statements.iter().enumerate() {
        let n = i + 1;
        if let Some(what) = super::apply::needs_no_transaction(stmt) {
            return Some(format!(
                "statement {n} is {what}, which can't run in a transaction, so it can't be dry-run"
            ));
        }
        let toks = crate::safety::code_tokens(&crate::safety::strip_sql_comments(stmt));
        let t = |i: usize| toks.get(i).map(String::as_str);
        let modes = match (t(0), t(1)) {
            (Some("set"), Some("transaction")) => true,
            (Some("set"), Some("session")) if t(2) == Some("characteristics") => true,
            (Some("begin"), Some("work" | "transaction")) => toks.len() > 2,
            (Some("begin"), _) => toks.len() > 1,
            (Some("start"), Some("transaction")) => toks.len() > 2,
            _ => false,
        };
        if modes {
            return Some(format!(
                "statement {n} sets a transaction mode, which a dry run (savepoints in one transaction) can't take; run it without dry_run"
            ));
        }
    }
    None
}

/// What a dry run sends for `stmt`, `open` saying whether the script has
/// a transaction open: its `BEGIN` becomes a savepoint, its `COMMIT`
/// releases it once deferred constraints are checked, its `ROLLBACK`
/// rolls back to it. A `BEGIN` inside a transaction or a `COMMIT` outside
/// one, which the server only warns about, sends nothing. Anything else
/// is sent as it is. Pure.
pub fn dry_steps(stmt: &str, open: bool) -> Vec<String> {
    let save = format!("SAVEPOINT {DRY_SAVEPOINT}");
    let commit = [
        "SET CONSTRAINTS ALL IMMEDIATE".to_string(),
        format!("RELEASE SAVEPOINT {DRY_SAVEPOINT}"),
    ];
    let rollback = [
        format!("ROLLBACK TO SAVEPOINT {DRY_SAVEPOINT}"),
        format!("RELEASE SAVEPOINT {DRY_SAVEPOINT}"),
    ];
    match (tx_effect(stmt), open) {
        (TxEffect::Begin, false) => vec![save],
        (TxEffect::Begin, true) => vec![],
        (TxEffect::Commit | TxEffect::Rollback, false) => vec![],
        (TxEffect::Commit, true) => commit.to_vec(),
        (TxEffect::Rollback, true) => rollback.to_vec(),
        (TxEffect::Chain(commits), true) => {
            let mut v = if commits {
                commit.to_vec()
            } else {
                rollback.to_vec()
            };
            v.push(save);
            v
        }
        // Outside a transaction [`plan`] refuses AND CHAIN; sent here it
        // would end the dry run's own transaction, committing it.
        (TxEffect::Chain(_), false) => vec![],
        _ => vec![stmt.to_string()],
    }
}

/// Take what the server has said so far into `o`, as said during
/// statement `i`.
fn take_notices(
    notices: &mut Option<&mut tokio::sync::mpsc::UnboundedReceiver<crate::conn::NoticeMsg>>,
    i: usize,
    o: &mut Outcome,
) {
    let Some(rx) = notices.as_mut() else { return };
    while let Ok(n) = rx.try_recv() {
        if o.notices.len() >= MAX_NOTICES {
            o.notices_dropped += 1;
            continue;
        }
        o.notices.push((i, notice_text(&n)));
    }
}

/// One line for a notice: its severity and message, then its detail
/// and hint, cut at [`MAX_NOTICE_CHARS`]. Server text, so made safe to
/// show. Pure.
pub fn notice_text(n: &crate::conn::NoticeMsg) -> String {
    let mut s = format!("{}: {}", n.severity, n.message);
    if let Some(d) = &n.detail {
        s.push_str(&format!(" (detail: {d})"));
    }
    if let Some(h) = &n.hint {
        s.push_str(&format!(" (hint: {h})"));
    }
    let s = crate::batch::terminal_safe(&s);
    match s.char_indices().nth(MAX_NOTICE_CHARS) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s,
    }
}

/// Set up a session for [`run`]: each statement waits at most
/// [`super::apply::LOCK_TIMEOUT`] for a lock, so a busy table fails the
/// script fast rather than queueing it behind live traffic. A script's
/// own `SET lock_timeout` overrides it.
pub async fn prepare_session(client: &tokio_postgres::Client) -> Result<(), String> {
    client
        .batch_execute(&format!(
            "SET lock_timeout = '{}'",
            super::apply::LOCK_TIMEOUT
        ))
        .await
        .map_err(|e| format!("could not set lock_timeout: {}", message(&e)))
}

/// Run `statements` in order on `client`, each through the extended
/// protocol (one command per string, as checked), stopping at the first
/// failure or when `stop` says so; an open transaction then rolls back.
/// `notices`, the receiver of the connection's notices, collects what
/// the server said during each statement.
///
/// `dry`: all of it in one transaction that is rolled back at the end,
/// the script's transactions as savepoints ([`dry_steps`]); the caller
/// has checked [`dry_run_refusal`]. The counts are then what would have
/// committed.
pub async fn run(
    client: &tokio_postgres::Client,
    statements: &[String],
    stop: &(dyn Fn() -> bool + Send + Sync),
    mut notices: Option<&mut tokio::sync::mpsc::UnboundedReceiver<crate::conn::NoticeMsg>>,
    dry: bool,
) -> Outcome {
    let mut o = Outcome::default();
    let mut open: Option<(usize, usize)> = None;
    if dry {
        if let Err(e) = client.batch_execute("BEGIN").await {
            o.failed = Some((
                0,
                format!("could not begin the dry run's transaction: {}", message(&e)),
            ));
            return o;
        }
    }
    for (i, stmt) in statements.iter().enumerate() {
        if stop() {
            o.cancelled = Some(i);
            break;
        }
        // What can't run in a transaction (VACUUM, CONCURRENTLY…) can
        // take hours, and a concurrent build cut short is left INVALID:
        // no statement timeout for it, as `apply --outside` does. The
        // lock timeout stays.
        let long = !dry && open.is_none() && super::apply::needs_no_transaction(stmt).is_some();
        let ran = if long {
            run_untimed(client, stmt).await
        } else if dry {
            let mut ran = Ok(());
            for step in dry_steps(stmt, open.is_some()) {
                ran = client.execute(step.as_str(), &[]).await.map(drop);
                if ran.is_err() {
                    break;
                }
            }
            ran
        } else {
            client.execute(stmt.as_str(), &[]).await.map(drop)
        };
        take_notices(&mut notices, i, &mut o);
        if let Err(e) = ran {
            o.failed = Some((i, message(&e)));
            break;
        }
        o.ran += 1;
        match tx_effect(stmt) {
            TxEffect::Begin if open.is_none() => open = Some((i, 0)),
            TxEffect::Commit => {
                if let Some((_, n)) = open.take() {
                    o.committed += n;
                    o.transactions += 1;
                }
            }
            TxEffect::Rollback => open = None,
            TxEffect::Chain(commits) => {
                if let Some((_, n)) = open.take() {
                    if commits {
                        o.committed += n;
                        o.transactions += 1;
                    }
                }
                open = Some((i, 0));
            }
            _ => match open.as_mut() {
                Some((_, n)) => *n += 1,
                None => o.committed += 1,
            },
        }
    }
    if let Some(tx) = open {
        if o.failed.is_some() || o.cancelled.is_some() {
            o.rolled_back = Some(tx);
            if !dry {
                let _ = client.batch_execute("ROLLBACK").await;
            }
        }
    }
    if dry {
        // Everything, whatever happened: that is what a dry run is.
        // If it can't be sent the connection is gone, and the server
        // rolls back what it had open.
        if let Err(e) = client.batch_execute("ROLLBACK").await {
            tracing::warn!(target: "pgman::run", error = %message(&e), "dry run's ROLLBACK not sent; the server rolls back on disconnect");
        }
    }
    o
}

/// `stmt` with the session's statement timeout lifted, then put back.
async fn run_untimed(
    client: &tokio_postgres::Client,
    stmt: &str,
) -> Result<(), tokio_postgres::Error> {
    let saved: String = client
        .query_one("SHOW statement_timeout", &[])
        .await?
        .get(0);
    client.batch_execute("SET statement_timeout = 0").await?;
    let ran = client.execute(stmt, &[]).await.map(drop);
    let restored = client
        .execute(
            "SELECT pg_catalog.set_config('statement_timeout', $1, false)",
            &[&saved],
        )
        .await
        .map(drop);
    ran.and(restored)
}

fn message(e: &tokio_postgres::Error) -> String {
    e.as_db_error()
        .map(|d| d.message().to_string())
        .unwrap_or_else(|| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn writable() -> crate::safety::SafetyConfig {
        crate::safety::SafetyConfig::parse_personal("[default]\nread_only = false\n").0
    }

    #[test]
    fn a_script_splits_at_its_connect_lines() {
        let segs = split("insert into a values (1);\n\\c ledgerlog\ninsert into log values (1);\n\\connect \"Odd \"\"name\"\"\"\nselect 1;\n").unwrap();
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].database, None);
        assert_eq!(segs[1].database.as_deref(), Some("ledgerlog"));
        assert_eq!(segs[1].line, 3);
        assert_eq!(segs[1].sql, "insert into log values (1);\n");
        assert_eq!(segs[2].database.as_deref(), Some("Odd \"name\""));
    }

    #[test]
    fn and_chain_outside_a_transaction_is_refused() {
        for sql in [
            "BEGIN;\nCOMMIT;\nCOMMIT AND CHAIN;\nCOMMIT;\n",
            "END AND CHAIN;\nCOMMIT;\n",
            "rollback and chain;\ncommit;\n",
        ] {
            let e = plan(&writable(), "ledger", &split(sql).unwrap()).unwrap_err();
            assert!(e.contains("AND CHAIN outside a transaction"), "{sql}: {e}");
        }
        let p = plan(
            &writable(),
            "ledger",
            &split("BEGIN;\nCOMMIT AND CHAIN;\nCOMMIT;\n").unwrap(),
        )
        .unwrap();
        assert_eq!(p.transactions, 2);
    }

    #[test]
    fn a_lift_answers_read_only_and_blocking_guards_and_nothing_else() {
        let personal = crate::safety::SafetyConfig::parse_personal(
            "[default]\nread_only = true\n[default.guards]\ndrop = \"block\"\n",
        )
        .0;
        let floor = crate::project::project_floor(&personal, None);
        let lift = |sql: &str| plan_lifting(&personal, &floor, "ledger", &split(sql).unwrap());
        let (p, lifted) = lift("BEGIN;\nupdate t set a = 1 where id = 1;\nCOMMIT;\n").unwrap();
        assert_eq!(p.statements(), 3);
        assert_eq!(lifted, ["ledger is read-only in safety.toml"]);
        let (_, lifted) = lift("drop table t;\n").unwrap();
        assert_eq!(lifted.len(), 2, "{lifted:?}");
        assert!(
            lifted[1].starts_with("DROP on ledger, blocked by safety.toml"),
            "{lifted:?}"
        );
        // Nor does a lift of read-only answer what a read-only session
        // refuses as itself.
        for sql in [
            "SELECT pg_terminate_backend(1);\n",
            "SELECT pg_promote();\n",
            "DO $$ BEGIN PERFORM pg_reload_conf(); END $$;\n",
            "DO $b$ BEGIN PERFORM PG_TERMINATE_BACKEND(1); END $b$;\n",
            "DO $$ BEGIN EXECUTE 'select 1'; END $$;\n",
            "CALL fix_things();\n",
            // Bodies quoted otherwise, and names that can't be read.
            "DO 'BEGIN PERFORM pg_terminate_backend(1); END';\n",
            "DO E'BEGIN PERFORM pg_cancel_backend(0); END';\n",
            "DO $$ BEGIN PERFORM U&\"pg_\\0074erminate_backend\"(1); END $$;\n",
            "CREATE FUNCTION f() RETURNS bool LANGUAGE sql AS 'select pg_terminate_backend(1)';\n",
            "CREATE FUNCTION f() RETURNS bool AS 'pg_terminate_backend' LANGUAGE internal;\n",
            "DO LANGUAGE plperl $$ spi_exec_query('select 1'); $$;\n",
            "DO $$ BEGIN CALL p(); END $$;\n",
            "SELECT query_to_xml('select 1', true, false, '');\n",
            "SELECT dblink_send_query('c', 'select 1');\n",
            // Statements that act on the server read-only.
            "ALTER SYSTEM SET work_mem = '4MB';\n",
            "CHECKPOINT;\n",
            "LOAD 'auto_explain';\n",
            "COPY (SELECT 1) TO PROGRAM 'cat';\n",
            "COPY t FROM '/tmp/x';\n",
            // Escapes the server decodes and this lexer wouldn't.
            "DO E'BEGIN PERFORM \\x70g_terminate_backend(1); END';\n",
            "DO E'BEGIN \\x45XECUTE ''select 1''; END';\n",
            "SET standard_conforming_strings = off;\n",
            "SELECT set_config('standard_conforming_strings', 'off', false);\n",
            // Utility statements in a body.
            "DO $$ BEGIN COPY (SELECT 1) TO PROGRAM 'cat'; END $$;\n",
            "CREATE FUNCTION f() RETURNS void LANGUAGE plpgsql AS $$ BEGIN LOAD 'x'; END $$;\n",
            "DO $$ BEGIN CHECKPOINT; END $$;\n",
            "DO LANGUAGE 'plperl' $$ 1; $$;\n",
            "DO LANGUAGE e'plperl' $$ 1; $$;\n",
            // Code defined inside a body, at any depth or quoting.
            "DO $$ BEGIN CREATE FUNCTION g() RETURNS void LANGUAGE plpgsql AS $x$ BEGIN COPY t TO PROGRAM 'cat'; END $x$; PERFORM g(); END $$;\n",
            "DO $$ BEGIN CREATE FUNCTION g() RETURNS void LANGUAGE plperlu AS $x$ system('id'); $x$; PERFORM g(); END $$;\n",
            "DO $$ BEGIN CREATE FUNCTION g() RETURNS void LANGUAGE plpgsql AS 'BEGIN COPY t TO PROGRAM ''cat''; END'; PERFORM g(); END $$;\n",
            "DO $a$ BEGIN PERFORM 1; $b$ x $b$; END $a$;\n",
            // The allowlist: any other SQL statement in a body.
            "DO $$ BEGIN SET ROLE postgres; END $$;\n",
            "DO $$ BEGIN TRUNCATE t; END $$;\n",
            "DO $$ BEGIN IF true THEN GRANT ALL ON t TO PUBLIC; END IF; END $$;\n",
            "DO $$ BEGIN NOTIFY ch; END $$;\n",
            "DO $$ BEGIN COMMIT; END $$;\n",
            "DO $$ BEGIN PERFORM 1; EXCEPTION WHEN others THEN LOCK TABLE t; END $$;\n",
            // A column named declare doesn't hide the statements after it.
            "DO $$ BEGIN PERFORM 1; SELECT declare INTO v FROM t; TRUNCATE u; END $$;\n",
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ select 1 $$;\n",
            "DO 'BEGIN PERFORM 1; END';\n",
        ] {
            let e = lift(sql).unwrap_err();
            assert!(e.contains("A one-run lift doesn't answer it"), "{sql}: {e}");
        }
        // An asserting DO block, the script this is for, is lifted.
        let (_, lifted) = lift(
            "BEGIN;\nDO $$\nDECLARE n int;\nBEGIN\n  SELECT count(*) INTO n FROM t; -- check\n  \
             IF n <> 1 THEN RAISE EXCEPTION 'expected 1, got %', n; END IF;\n  \
             DELETE FROM t USING u WHERE t.id = u.id;\n  GET DIAGNOSTICS n = ROW_COUNT;\n  \
             RAISE NOTICE 'deleted %', n;\nEND $$;\nCOMMIT;\n",
        )
        .unwrap();
        assert_eq!(lifted, ["ledger is read-only in safety.toml"]);
        // A body comment, a dollar-quoted value: not dynamic SQL. (A
        // column named execute in a body is refused: over-matching.)
        for sql in [
            "DO $$ BEGIN -- do not EXECUTE twice\n UPDATE t SET a = 1 WHERE id = 1; END $$;\n",
            "INSERT INTO notes (body) VALUES ($$please execute the plan$$);\n",
            // A trigger's string saying execute.
            "CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW WHEN (NEW.kind = 'execute') EXECUTE FUNCTION f();\n",
            "DO $$ BEGIN RAISE NOTICE 'copy %', 1; END $$;\n",
            // The statements an asserting fix is made of.
            "DO $$\nDECLARE n int := 0;\n  total int;\nBEGIN\n  total := 0;\n  \
             <<outer>> FOR r IN SELECT id FROM t LOOP\n    UPDATE t SET comment = 'x' WHERE id = r.id;\n    \
             GET DIAGNOSTICS n = ROW_COUNT;\n    total := total + n;\n  END LOOP;\n  \
             WITH d AS (DELETE FROM u WHERE id = 1 RETURNING id) SELECT count(*) INTO n FROM d;\n  \
             INSERT INTO t (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET comment = 'y';\n  \
             IF total <> 1 THEN RAISE EXCEPTION 'expected 1, got %', total;\n  \
             ELSIF total = 1 THEN RAISE NOTICE 'ok';\n  ELSE NULL;\n  END IF;\n  \
             ASSERT total = 1;\n  PERFORM 1;\nEXCEPTION WHEN others THEN RAISE;\nEND $$;\n",
            // Cursor statements; variables named like SQL statements.
            "DO $$ DECLARE c refcursor; v int; comment text; start int := 0; BEGIN \
             OPEN c FOR SELECT 1; FETCH c INTO v; MOVE c; CLOSE c; comment := 'x'; start = start + 1; END $$;\n",
        ] {
            assert!(lift(sql).is_ok(), "{sql}: {:?}", lift(sql).err());
        }
        // The session is writable for the run: turning read-only off in
        // it adds nothing.
        assert!(
            lift("SET default_transaction_read_only = off;\ninsert into t values (1);\n").is_ok()
        );
        // What no setting answers is refused as itself.
        assert!(lift("BEGIN;\nupdate t set a = 1 where id = 1;\n")
            .unwrap_err()
            .contains("ends inside the transaction"));
        // Nothing refused, nothing lifted.
        let open = writable();
        let (_, lifted) = plan_lifting(
            &open,
            &floor,
            "ledger",
            &split("insert into t values (1);\n").unwrap(),
        )
        .unwrap();
        assert!(lifted.is_empty());
        // What the project refuses, no lift answers.
        let project: crate::project::ProjectSafety =
            toml::from_str("[databases.ledger]\nread_only = true\n").unwrap();
        let tight = crate::project::project_floor(&personal, Some(&project));
        let e =
            plan_lifting(&personal, &tight, "ledger", &split("select 1;\n").unwrap()).unwrap_err();
        assert!(e.contains("no lift answers"), "{e}");
    }

    #[test]
    fn a_dry_run_stands_savepoints_in_for_the_scripts_transactions() {
        let sp = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(dry_steps("BEGIN", false), sp(&["SAVEPOINT pgman_dry_run"]));
        assert_eq!(dry_steps("BEGIN", true), sp(&[]));
        assert_eq!(
            dry_steps("COMMIT", true),
            sp(&[
                "SET CONSTRAINTS ALL IMMEDIATE",
                "RELEASE SAVEPOINT pgman_dry_run"
            ])
        );
        assert_eq!(dry_steps("end", false), sp(&[]));
        assert_eq!(dry_steps("COMMIT AND CHAIN", false), sp(&[]));
        assert_eq!(dry_steps("END AND CHAIN", false), sp(&[]));
        assert_eq!(
            dry_steps("ROLLBACK", true),
            sp(&[
                "ROLLBACK TO SAVEPOINT pgman_dry_run",
                "RELEASE SAVEPOINT pgman_dry_run"
            ])
        );
        assert_eq!(
            dry_steps("COMMIT AND CHAIN", true),
            sp(&[
                "SET CONSTRAINTS ALL IMMEDIATE",
                "RELEASE SAVEPOINT pgman_dry_run",
                "SAVEPOINT pgman_dry_run"
            ])
        );
        assert_eq!(
            dry_steps("ROLLBACK AND CHAIN", true),
            sp(&[
                "ROLLBACK TO SAVEPOINT pgman_dry_run",
                "RELEASE SAVEPOINT pgman_dry_run",
                "SAVEPOINT pgman_dry_run"
            ])
        );
        // A script's own savepoints, and everything else, go as they are.
        assert_eq!(
            dry_steps("ROLLBACK TO SAVEPOINT a", true),
            sp(&["ROLLBACK TO SAVEPOINT a"])
        );
        assert_eq!(
            dry_steps("update t set a = 1", true),
            sp(&["update t set a = 1"])
        );
    }

    #[test]
    fn a_dry_run_refuses_what_it_would_quietly_change() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            dry_run_refusal(&s(&["BEGIN", "update t set a = 1", "COMMIT"])),
            None
        );
        assert_eq!(dry_run_refusal(&s(&["begin work", "commit"])), None);
        assert_eq!(dry_run_refusal(&s(&["start transaction", "commit"])), None);
        for (stmts, why) in [
            (s(&["select 1", "vacuum t"]), "statement 2 is VACUUM"),
            (s(&["create index concurrently i on t (a)"]), "CONCURRENTLY"),
            (s(&["BEGIN READ ONLY"]), "transaction mode"),
            (
                s(&["BEGIN ISOLATION LEVEL SERIALIZABLE"]),
                "transaction mode",
            ),
            (s(&["start transaction read write"]), "transaction mode"),
            (
                s(&["BEGIN", "SET TRANSACTION READ ONLY"]),
                "statement 2 sets",
            ),
            (
                s(&["SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY"]),
                "transaction mode",
            ),
        ] {
            let got = dry_run_refusal(&stmts).unwrap_or_default();
            assert!(got.contains(why), "{stmts:?}: {got}");
        }
    }

    #[test]
    fn a_notice_is_one_safe_line_and_never_too_long() {
        let n = crate::conn::NoticeMsg {
            severity: "NOTICE".into(),
            message: "updated 3 \x1b]0;x\x07row(s)".into(),
            detail: Some("d".into()),
            hint: Some("h".into()),
        };
        let t = notice_text(&n);
        assert!(t.starts_with("NOTICE: updated 3 ]0;xrow(s)"), "{t}");
        assert!(t.ends_with(" (detail: d) (hint: h)"), "{t}");
        let long = crate::conn::NoticeMsg {
            severity: "NOTICE".into(),
            message: "é".repeat(5000),
            detail: None,
            hint: None,
        };
        assert_eq!(notice_text(&long).chars().count(), MAX_NOTICE_CHARS + 1);
    }

    #[test]
    fn on_error_stop_is_what_pgman_does_anyway() {
        for v in ["on", "ON", "true", "yes", "1"] {
            let segs = split(&format!("\\set ON_ERROR_STOP {v}\nselect 1;\n")).unwrap();
            assert_eq!(segs.len(), 1, "{v}");
            // The line is kept as a blank one, so statements keep their lines.
            assert_eq!(segs[0].sql, "\nselect 1;\n", "{v}");
        }
        let segs = split("-- the fix\n\\set ON_ERROR_STOP on\nselect 1;\n").unwrap();
        assert_eq!(segs[0].sql, "-- the fix\n\nselect 1;\n");
    }

    #[test]
    fn other_meta_commands_and_connect_options_are_refused() {
        assert!(split("\\set x 1\n").unwrap_err().contains("line 1: \\set"));
        assert!(split("\\set ON_ERROR_STOP off\n")
            .unwrap_err()
            .contains("line 1: \\set ON_ERROR_STOP off"));
        assert!(split("\\set on_error_stop on\n").is_err());
        assert!(split("\\set ON_ERROR_STOP\n").is_err());
        // After SQL it might be inside a string, so it is refused.
        assert!(split("select 1;\n\\set ON_ERROR_STOP on\n")
            .unwrap_err()
            .contains("line 2: \\set"));
        assert!(split("select 1;\n  \\i other.sql\n")
            .unwrap_err()
            .contains("line 2: \\i"));
        assert!(split("\\c\n").unwrap_err().contains("one database name"));
        assert!(split("\\c ledger app_ro db.example\n")
            .unwrap_err()
            .contains("isn't followed"));
        assert!(split("\\c \"unclosed\n")
            .unwrap_err()
            .contains("one database name"));
        assert_eq!(
            split("\\c \"two words\"\n").unwrap()[1].database.as_deref(),
            Some("two words")
        );
    }

    #[test]
    fn transaction_statements_are_told_apart() {
        assert_eq!(tx_effect("BEGIN"), TxEffect::Begin);
        assert_eq!(
            tx_effect("begin isolation level serializable"),
            TxEffect::Begin
        );
        assert_eq!(tx_effect("START TRANSACTION READ WRITE"), TxEffect::Begin);
        assert_eq!(tx_effect("COMMIT"), TxEffect::Commit);
        assert_eq!(tx_effect("end work"), TxEffect::Commit);
        assert_eq!(tx_effect("ROLLBACK"), TxEffect::Rollback);
        assert_eq!(tx_effect("abort"), TxEffect::Rollback);
        assert_eq!(tx_effect("ROLLBACK TO SAVEPOINT s"), TxEffect::None);
        assert_eq!(tx_effect("rollback work to s"), TxEffect::None);
        assert_eq!(tx_effect("SAVEPOINT s"), TxEffect::None);
        assert_eq!(tx_effect("COMMIT AND CHAIN"), TxEffect::Chain(true));
        assert_eq!(tx_effect("COMMIT AND NO CHAIN"), TxEffect::Commit);
        assert_eq!(tx_effect("rollback and chain"), TxEffect::Chain(false));
        assert_eq!(tx_effect("PREPARE TRANSACTION 'x'"), TxEffect::TwoPhase);
        assert_eq!(tx_effect("COMMIT PREPARED 'x'"), TxEffect::TwoPhase);
        assert_eq!(tx_effect("-- begin\nselect 1"), TxEffect::None);
        assert_eq!(tx_effect("insert into t values ('begin')"), TxEffect::None);
    }

    fn segs(s: &str) -> Vec<Segment> {
        split(s).unwrap()
    }

    #[test]
    fn a_plan_counts_transactions_and_what_commits_as_it_runs() {
        let p = plan(
            &writable(),
            "ledger",
            &segs("create table t (id int);\nBEGIN;\ninsert into t values (1);\nCOMMIT;\nvacuum t;\n\\c ledgerlog\nBEGIN;\nselect 1;\nCOMMIT;\n"),
        )
        .unwrap();
        assert_eq!(p.segments.len(), 2);
        assert_eq!(p.segments[0].database, "ledger");
        assert_eq!(p.segments[1].database, "ledgerlog");
        assert_eq!(p.statements(), 8);
        assert_eq!(p.transactions, 2);
        assert_eq!(p.autocommit, 2, "the CREATE and the VACUUM");
    }

    #[test]
    fn an_open_transaction_at_a_connect_or_the_end_is_refused() {
        let e = plan(
            &writable(),
            "ledger",
            &segs("BEGIN;\nselect 1;\n\\c ledgerlog\nselect 1;\nCOMMIT;\n"),
        )
        .unwrap_err();
        assert!(
            e.contains("statement 1 is still open at \\c ledgerlog (line 3)"),
            "{e}"
        );
        let e = plan(
            &writable(),
            "ledger",
            &segs("BEGIN;\ninsert into t values (1);\n"),
        )
        .unwrap_err();
        assert!(
            e.contains("ends inside the transaction begun at statement 1"),
            "{e}"
        );
    }

    #[test]
    fn a_read_only_database_or_a_blocked_statement_is_refused() {
        let mut safety = writable();
        let e = plan(
            &crate::safety::SafetyConfig::default(),
            "ledger",
            &segs("select 1;\n"),
        )
        .unwrap_err();
        assert!(
            e.contains("ledger is read-only (read-only is the default)"),
            "{e}"
        );
        assert!(e.contains("[databases.ledger]\n  read_only = false"), "{e}");
        safety
            .databases
            .insert("ledgerlog".into(), crate::safety::SafetyProfile::default());
        let e = plan(
            &safety,
            "ledger",
            &segs("select 1;\n\\c ledgerlog\nselect 1;\n"),
        )
        .unwrap_err();
        assert!(
            e.contains("ledgerlog is read-only (safety.toml keeps it read-only)"),
            "the \\c database's own profile: {e}"
        );
        let e = plan(&writable(), "ledger", &segs("drop table t;\n")).unwrap_err();
        assert!(e.contains("blocked by safety on ledger"), "{e}");
        let e = plan(&writable(), "ledger", &segs("PREPARE TRANSACTION 'x';\n")).unwrap_err();
        assert!(e.contains("two-phase"), "{e}");
        assert!(plan(&writable(), "ledger", &segs("\n\n"))
            .unwrap_err()
            .contains("no statements"));
    }

    #[test]
    fn copy_through_the_client_and_inline_meta_commands_are_refused() {
        let e = plan(&writable(), "ledger", &segs("COPY t FROM STDIN;\n")).unwrap_err();
        assert!(
            e.contains("statement 1 is COPY to or from the client"),
            "{e}"
        );
        assert!(plan(&writable(), "ledger", &segs("copy (select 1) to stdout;\n")).is_err());
        assert!(plan(&writable(), "ledger", &segs("COPY t FROM '/srv/t.csv';\n")).is_ok());
        let e = needs_psql("\\c other").unwrap();
        assert!(e.contains("line of its own"), "{e}");
        assert_eq!(needs_psql("select '\\c'"), None);
        let e = plan(
            &writable(),
            "ledger",
            &segs("insert into t values (1); \\c other\n"),
        )
        .unwrap_err();
        assert!(e.contains("line of its own") || e.contains("split"), "{e}");
    }

    #[test]
    fn a_plan_names_what_the_guards_would_ask_about() {
        let p = plan(
            &writable(),
            "ledger",
            &segs("BEGIN;\ntruncate t;\nCOMMIT;\n"),
        )
        .unwrap();
        assert_eq!(p.segments[0].confirms, vec!["TRUNCATE".to_string()]);
    }
}
