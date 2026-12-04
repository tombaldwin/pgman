//! `pgman run <target> <FILE>`: a SQL script that runs its own
//! transactions, through pgman's connection and guard rails.
//!
//! The script is split at its `\c DATABASE` lines and checked
//! ([`crate::query::script::plan`]) before anything connects for
//! writing: every database it touches must be writable in safety.toml,
//! and a `Block` guard refuses it. The operator then confirms the plan —
//! by typing the target's name when it is protected, which `--yes`
//! doesn't answer; `y` or `--yes` otherwise. A failure stops the script
//! and says what stayed committed.

use crate::inventory::execute::Named;
use crate::inventory::target::{self, Resolved, Want};
use crate::query::script::{self, Outcome, Plan};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const USAGE: &str = "\
usage: pgman run <target> <FILE> [--yes]

Run a SQL script that runs its own transactions (BEGIN … COMMIT), the
way psql -f does: anything outside a transaction commits as it runs.
<target> as for pgman dump (ENV[/SERVER]/DATABASE, a connection name,
or a postgres:// URL); its primary, never a replica.

`\\c DATABASE` on a line of its own switches to another database of the
same environment (or server). `\\set ON_ERROR_STOP on` before any SQL
is skipped: pgman always stops at the first failure. Any other psql
meta-command (`\\set`, `\\i`, …) is not skipped: the script is refused
before it runs.

Checked before it runs: every database must be writable in safety.toml,
a guard set to block refuses it, and no transaction may stay open at a
\\c or at the end. You confirm what it will run; a protected target is
confirmed by typing its name, which --yes doesn't answer. Each statement
waits at most 5s for a lock, and the profile's statement_timeout applies.

If a statement fails, the script stops there: what ran outside a
transaction, and transactions that reached COMMIT, stay committed; the
open one is rolled back. Ctrl-C does the same between or during
statements.

  pgman run dev/ledger fix-balances.sql";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opts {
    pub target: String,
    pub file: PathBuf,
    pub yes: bool,
}

/// Parse the arguments after `pgman run`. Pure.
pub fn parse_cli(args: &[String]) -> Result<Opts, String> {
    let mut positional = Vec::new();
    let mut yes = false;
    for a in args {
        match a.as_str() {
            "--yes" | "-y" => yes = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown option {other:?}\n\n{USAGE}"))
            }
            other => positional.push(other.to_string()),
        }
    }
    match positional.as_slice() {
        [t, f] => Ok(Opts {
            target: t.clone(),
            file: PathBuf::from(f),
            yes,
        }),
        [] | [_] => Err(format!("name a target and a script\n\n{USAGE}")),
        _ => Err(format!(
            "unexpected argument {:?}\n\n{USAGE}",
            positional[2]
        )),
    }
}

/// The largest script read: a script, not a data load.
pub const MAX_SCRIPT_BYTES: u64 = 16 * 1024 * 1024;

/// What the operator is asked, and the answer that accepts: `typed`,
/// the name to type and why, else `y`. Pure.
pub fn question(
    plan: &Plan,
    file: &str,
    base: &Resolved,
    typed: Option<(&str, &str)>,
    timeout_ms: u64,
) -> (String, String) {
    let q = described(plan, file, base, &limits(timeout_ms));
    match typed {
        Some((name, why)) => (
            format!("{q}\n{why}: type {name} to go on: "),
            name.to_string(),
        ),
        None => (format!("{q}\ngo on? [y/N] "), "y".to_string()),
    }
}

/// What a script will run, where, and within what `limits`. Pure.
pub fn described(plan: &Plan, file: &str, base: &Resolved, limits: &str) -> String {
    let first = &plan.segments[0];
    let mut q = format!(
        "run {file} on {}: {} statement(s) — {} transaction(s), {} statement(s) outside one, each committing as it runs",
        base.describe(),
        plan.statements(),
        plan.transactions,
        plan.autocommit
    );
    if first.database != base.database {
        q.push_str(&format!("\n  starting on {}", first.database));
    }
    for seg in &plan.segments[1..] {
        q.push_str(&format!(
            "\n  then on {}: {} statement(s)",
            seg.database,
            seg.statements.len()
        ));
    }
    q.push_str(&format!("\n  {limits}"));
    let confirms: Vec<String> = plan
        .segments
        .iter()
        .flat_map(|s| {
            s.confirms
                .iter()
                .map(move |c| format!("{c} on {}", s.database))
        })
        .collect();
    if !confirms.is_empty() {
        q.push_str(&format!("\n  including: {}", confirms.join(", ")));
    }
    q
}

/// The target a `\c db` segment runs on: the environment's row for `db`
/// on the same server when it lists one (it may have its own secret);
/// otherwise the same server and credentials with the database swapped,
/// as psql's `\c` does. Blocking for an environment (it is listed
/// again).
///
/// Refused when the environment doesn't list `db` but another
/// environment's safety.toml entry names it ([`foreign_entry`]): checked
/// under this environment's scope, that entry wouldn't apply.
fn segment_target(
    base: &Resolved,
    db: &str,
    safety: &crate::safety::SafetyConfig,
) -> Result<Resolved, String> {
    if db == base.database {
        return Ok(base.clone());
    }
    if let Some(env) = &base.environment {
        if let Ok(t) = target::resolve(&format!("{env}/{}/{db}", base.server), Want::Primary) {
            return Ok(t);
        }
        if let Some(key) = foreign_entry(safety, env, db) {
            return Err(format!(
                "\\c {db}: {env} doesn't list it, and safety.toml's [databases.\"{key}\"] is \
                 another environment's, which a script from {env} wouldn't be checked against. \
                 Run it against that environment, or give {env} its own entry for {db}"
            ));
        }
    }
    Ok(with_database(base, db))
}

/// The key of a safety.toml entry for `db` under an environment other
/// than `env` (`OTHER/db`, `OTHER/SERVER/db`), when `env` has none of
/// its own for it, nor a bare `db` entry (which applies under any
/// scope). Pure.
pub fn foreign_entry(safety: &crate::safety::SafetyConfig, env: &str, db: &str) -> Option<String> {
    let under = |key: &str| -> Option<String> {
        let parts: Vec<&str> = key.split('/').collect();
        match parts.as_slice() {
            [e, d] | [e, _, d] if *d == db => Some(e.to_string()),
            _ => None,
        }
    };
    let mut keys: Vec<&String> = safety.databases.keys().collect();
    keys.sort();
    if keys
        .iter()
        .any(|k| k.as_str() == db || under(k).as_deref() == Some(env))
    {
        return None;
    }
    keys.into_iter()
        .find(|k| under(k).is_some_and(|e| e != env))
        .cloned()
}

/// `base` with its database swapped for `db`: protected when `base` is,
/// or when `db`'s name says prod, as a URL naming it would be. Pure.
fn with_database(base: &Resolved, db: &str) -> Resolved {
    let mut t = base.clone();
    t.connect.dsn.dbname = db.to_string();
    t.database = db.to_string();
    t.label = db.to_string();
    if !base.protected && target::named_like_prod(db) {
        t.protected = true;
        t.protected_why = Some(format!("its database {db:?} has \"prod\" in it"));
    }
    t
}

/// What a statement may wait and take, said before the script runs.
/// Pure.
pub fn limits(timeout_ms: u64) -> String {
    limits_within(timeout_ms, "statement_timeout_ms in safety.toml")
}

/// [`limits`], the time limit's origin given. Pure.
pub fn limits_within(timeout_ms: u64, origin: &str) -> String {
    let run = if timeout_ms == 0 {
        "no time limit".to_string()
    } else {
        format!("at most {} ({origin})", human_ms(timeout_ms))
    };
    format!(
        "each statement waits at most {} for a lock and runs for {run}, unless the script sets its own; VACUUM and CONCURRENTLY have no time limit",
        crate::query::apply::LOCK_TIMEOUT
    )
}

/// `30s`, `2m`, `1500ms`. Pure.
fn human_ms(ms: u64) -> String {
    match ms {
        m if m % 60_000 == 0 => format!("{}m", m / 60_000),
        m if m % 1000 == 0 => format!("{}s", m / 1000),
        m => format!("{m}ms"),
    }
}

/// A one-line form of `stmt` for a report. Pure.
fn summary(stmt: &str) -> String {
    let one: String = stmt.split_whitespace().collect::<Vec<_>>().join(" ");
    match one.char_indices().nth(120) {
        Some((i, _)) => format!("{}…", &one[..i]),
        None => one,
    }
}

/// The report of a run that stopped in segment `seg` (on `db`) after
/// `before` statements of earlier segments, all committed. Pure.
pub fn stopped_report(
    plan: &Plan,
    seg: usize,
    db: &str,
    before: usize,
    committed_before: usize,
    o: &Outcome,
    dry: bool,
) -> String {
    let total = plan.statements();
    let statements = &plan.segments[seg].statements;
    let mut out = match (&o.failed, o.cancelled) {
        (Some((i, msg)), _) => {
            let stmt = &statements[*i];
            let tokens = crate::safety::code_tokens(stmt);
            let invalid = tokens.first().is_some_and(|t| t == "create")
                && tokens.iter().any(|t| t == "concurrently");
            format!(
                "statement {} of {total} failed on {db}: {msg}\n  statement: {}{}",
                before + i + 1,
                summary(stmt),
                if invalid {
                    "\n  a failed CREATE INDEX CONCURRENTLY leaves an INVALID index: drop it before trying again"
                } else {
                    ""
                }
            )
        }
        (None, Some(i)) => format!("cancelled before statement {} of {total}", before + i + 1),
        (None, None) => format!("stopped on {db}"),
    };
    let committed = committed_before + o.committed;
    if dry {
        out.push_str("\n  committed: nothing — a dry run rolls everything back");
    } else {
        out.push_str(&format!(
            "\n  committed: {committed} statement(s) — those outside a transaction and in transactions that reached COMMIT"
        ));
    }
    if let Some((begin, n)) = o.rolled_back.filter(|_| !dry) {
        out.push_str(&format!(
            "\n  rolled back: the transaction begun at statement {} ({n} statement(s) in it undone)",
            before + begin + 1
        ));
    }
    let not_run = total - before - o.ran - usize::from(o.failed.is_some());
    if not_run > 0 {
        out.push_str(&format!("\n  not run: the last {not_run} statement(s)"));
    }
    out
}

/// A script read and checked, each database it runs on found: what
/// the operator confirms, and what [`execute`] runs.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub plan: Plan,
    pub base: Resolved,
    /// Where each of the plan's segments runs.
    pub targets: Vec<Resolved>,
    /// Scoped to the target's environment.
    pub safety: crate::safety::SafetyConfig,
    /// The name a protected target is confirmed by typing, and why it
    /// is protected.
    pub protected: Option<(String, String)>,
    /// What safety.toml refuses that this run lifts, once the operator
    /// confirms it by typing the name ([`Prepared::confirm_name`]).
    pub lifted: Vec<String>,
}

impl Prepared {
    /// The name typed to confirm: a protected target's, else the
    /// target's environment or connection.
    pub fn confirm_name(&self) -> String {
        match &self.protected {
            Some((name, _)) => name.clone(),
            None => self
                .base
                .environment
                .clone()
                .unwrap_or_else(|| self.base.label.clone()),
        }
    }

    /// Where it runs, for people: `staging app-db/ledger`, or
    /// `ledger on app-db` outside an environment.
    pub fn place(&self) -> String {
        match &self.base.environment {
            Some(env) => format!("{env} {}/{}", self.base.server, self.base.database),
            None => self.base.describe(),
        }
    }

    /// Each connection it makes, as `user@host:port/database` (never a
    /// password), in order, once each.
    pub fn endpoints(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for t in &self.targets {
            let e = crate::inventory::execute::endpoint(t);
            if !out.contains(&e) {
                out.push(e);
            }
        }
        out
    }

    /// The warning a confirmation that lifts safety.toml opens with,
    /// when it does. Pure.
    pub fn lift_warning(&self) -> Option<String> {
        (!self.lifted.is_empty()).then(|| {
            format!(
                "WARNING, FOR THIS RUN ONLY: safety.toml refuses what follows, and confirming \
                 lifts it for this script, this once: {}. safety.toml stays as it is.",
                self.lifted.join("; ")
            )
        })
    }
}

/// Check `text` against `safety` (personal merged with the project's)
/// for the target `named`, and find each database it runs on. Nothing
/// connects for writing. With `floor`, the project's rules alone
/// (`project::project_floor`), what `safety` refuses that a lift
/// answers is planned and named in [`Prepared::lifted`]
/// ([`script::plan_lifting`]); without, it is refused.
pub async fn prepare(
    text: &str,
    named: &Named,
    safety: crate::safety::SafetyConfig,
    floor: Option<crate::safety::SafetyConfig>,
) -> Result<Prepared, String> {
    let segments = script::split(text)?;
    // As `pgman execute` finds it: a connection an environment lists is
    // named through the environment, so its safety.toml entries apply.
    let base = crate::inventory::execute::locate(named).await?;
    let safety = crate::inventory::execute::scoped(&safety, &base);
    let (plan, lifted) = match floor {
        Some(floor) => script::plan_lifting(
            &safety,
            &crate::inventory::execute::scoped(&floor, &base),
            &base.database,
            &segments,
        )?,
        None => (
            script::plan(&safety, &base.database, &segments)?,
            Vec::new(),
        ),
    };
    let mut targets = Vec::new();
    for seg in &plan.segments {
        let (b, db, s) = (base.clone(), seg.database.clone(), safety.clone());
        targets.push(
            tokio::task::spawn_blocking(move || segment_target(&b, &db, &s))
                .await
                .map_err(|e| format!("resolve task failed: {e}"))??,
        );
    }
    let protected = targets.iter().find(|t| t.protected).map(|t| {
        (
            t.environment.clone().unwrap_or_else(|| t.label.clone()),
            t.protection(),
        )
    });
    Ok(Prepared {
        plan,
        base,
        targets,
        safety,
        protected,
        lifted,
    })
}

/// A statement timeout of `ms` (0: none) held to at most `cap` when
/// there is one. Pure.
pub fn capped_timeout(ms: u64, cap: Option<u64>) -> u64 {
    match cap {
        Some(c) if ms == 0 || ms > c => c,
        _ => ms,
    }
}

/// One database's part of a run: the statements that ran, one line
/// each, and what the server said during them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Part {
    pub database: String,
    /// The first [`MAX_LISTED`] statements that ran, one line each.
    pub ran: Vec<String>,
    /// How many ran in all.
    pub ran_total: usize,
    /// The statement that failed, one line, and why.
    pub failed: Option<(String, String)>,
    /// The statement's one line, then what was said during it.
    pub notices: Vec<(String, String)>,
    pub notices_dropped: usize,
}

/// What a run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub ok: bool,
    pub dry: bool,
    /// What the command line prints: what ran and committed, or where it
    /// stopped and what stayed.
    pub summary: String,
    pub parts: Vec<Part>,
}

/// Run `p`, segment by segment, each on a connection of its own with the
/// lock timeout set ([`script::prepare_session`]) and the database's
/// statement_timeout held to `cap` when there is one. `stop` cancels
/// between statements; `cancel` receives each connection's cancel token
/// so a caller can cancel the one running. `dry`: each segment in a
/// transaction rolled back ([`script::run`]); the caller has checked
/// [`script::dry_run_refusal`].
pub async fn execute(
    p: &Prepared,
    dry: bool,
    cap: Option<u64>,
    stop: Arc<AtomicBool>,
    cancel: Arc<std::sync::Mutex<Option<tokio_postgres::CancelToken>>>,
) -> Report {
    let plan = &p.plan;
    let (mut before, mut committed, mut transactions) = (0, 0, 0);
    let mut dbs = Vec::new();
    let mut parts = Vec::new();
    let stopped = |summary: String, parts: Vec<Part>| Report {
        ok: false,
        dry,
        summary,
        parts,
    };
    for (i, (seg, t)) in plan.segments.iter().zip(&p.targets).enumerate() {
        let timeout = capped_timeout(
            p.safety.profile_for(&seg.database).statement_timeout_ms,
            cap,
        );
        let (notice_tx, mut notice_rx) = tokio::sync::mpsc::unbounded_channel();
        let connected = async {
            let opened = crate::pgtool::open(t).await?;
            let client = crate::conn::connect_via_writable_heard(
                opened.dsn.clone(),
                opened.via,
                timeout,
                notice_tx,
            )
            .await?;
            if crate::query::server::facts(&client).await?.in_recovery {
                return Err(format!(
                    "{} is a standby; a script runs on a primary",
                    t.describe()
                ));
            }
            script::prepare_session(&client).await?;
            Ok::<_, String>((opened, client))
        }
        .await;
        let connected = connected.map_err(|e| crate::pgtool::explain_connect(e, t));
        let (_opened, client) = match connected {
            Ok(c) => c,
            Err(e) if i == 0 => return stopped(e, parts),
            Err(e) => {
                let kept = if dry {
                    "nothing committed: a dry run".to_string()
                } else {
                    format!("committed: the {before} statement(s) before it")
                };
                return stopped(
                    format!(
                        "could not connect to {} for statement {} of {}: {e}\n  {kept}",
                        seg.database,
                        before + 1,
                        plan.statements()
                    ),
                    parts,
                );
            }
        };
        if let Ok(mut c) = cancel.lock() {
            *c = Some(client.cancel_token());
        }
        tracing::info!(target: "pgman::run", database = %seg.database, statements = seg.statements.len(), dry, "script segment starting");
        let s = stop.clone();
        let o = script::run(
            &client,
            &seg.statements,
            &move || s.load(Ordering::SeqCst),
            Some(&mut notice_rx),
            dry,
        )
        .await;
        parts.push(part_of(&seg.database, &seg.statements, &o));
        if o.failed.is_some() || o.cancelled.is_some() {
            tracing::warn!(target: "pgman::run", database = %seg.database, dry, "script stopped");
            return stopped(
                stopped_report(plan, i, &seg.database, before, committed, &o, dry),
                parts,
            );
        }
        before += o.ran;
        committed += o.committed;
        transactions += o.transactions;
        dbs.push(format!("{} on {}", o.ran, seg.database));
    }
    tracing::info!(target: "pgman::run", statements = before, dry, "script done");
    let summary = if dry {
        format!(
            "dry run: ran {before} statement(s) ({}), all rolled back; {transactions} transaction(s) would have committed, {} statement(s) as they ran",
            dbs.join(", "),
            plan.autocommit
        )
    } else {
        format!(
            "ran {before} statement(s) ({}): {transactions} transaction(s) committed, {} statement(s) committed as they ran",
            dbs.join(", "),
            plan.autocommit
        )
    };
    Report {
        ok: true,
        dry,
        summary,
        parts,
    }
}

/// The most statements a [`Part`] lists: a generated script can have
/// thousands.
pub const MAX_LISTED: usize = 200;

/// [`Part`] of `o`, a run of `statements` on `db`. Pure.
fn part_of(db: &str, statements: &[String], o: &Outcome) -> Part {
    let line = |i: usize| statements.get(i).map(|s| summary(s)).unwrap_or_default();
    Part {
        database: db.to_string(),
        ran: statements[..o.ran.min(statements.len())]
            .iter()
            .take(MAX_LISTED)
            .map(|s| summary(s))
            .collect(),
        ran_total: o.ran,
        failed: o.failed.as_ref().map(|(i, why)| (line(*i), why.clone())),
        notices: o
            .notices
            .iter()
            .map(|(i, n)| (line(*i), n.clone()))
            .collect(),
        notices_dropped: o.notices_dropped,
    }
}

/// The audit line for a script confirmed: where, from what (`source`:
/// the file, or the file at a commit), `how` (typed the name, ticked,
/// `--yes`) and by whom.
pub fn audit_confirmed(p: &Prepared, source: &str, dry: bool, how: &str, who: &str) {
    let databases: Vec<&str> = p
        .plan
        .segments
        .iter()
        .map(|s| s.database.as_str())
        .collect();
    tracing::info!(target: "pgman::run", place = %p.place(), endpoints = ?p.endpoints(), databases = ?databases, source = %source, statements = p.plan.statements(), protected = p.protected.is_some(), lifted = ?p.lifted, dry, confirmed = how, by = %who, os_user = %std::env::var("USER").unwrap_or_default(), "script confirmed");
}

/// The audit line for what a confirmed script did.
pub fn audit_outcome(p: &Prepared, source: &str, r: &Report) {
    if r.ok {
        tracing::info!(target: "pgman::run", place = %p.place(), endpoints = ?p.endpoints(), source = %source, dry = r.dry, summary = ?r.summary, "script ran");
    } else {
        tracing::warn!(target: "pgman::run", place = %p.place(), endpoints = ?p.endpoints(), source = %source, dry = r.dry, summary = ?r.summary, "script stopped");
    }
}

/// Run a script. The question and progress go to stderr; the result is
/// what to print.
pub async fn run_cli(opts: &Opts) -> Result<String, String> {
    let meta = std::fs::metadata(&opts.file).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!(
                "{}: no such file (the script comes after the target: pgman run <target> <FILE>)",
                opts.file.display()
            )
        } else {
            format!("{}: {e}", opts.file.display())
        }
    })?;
    if meta.len() > MAX_SCRIPT_BYTES {
        return Err(format!(
            "{} is over {} MiB; pgman run is for scripts",
            opts.file.display(),
            MAX_SCRIPT_BYTES / 1024 / 1024
        ));
    }
    let text =
        std::fs::read_to_string(&opts.file).map_err(|e| format!("{}: {e}", opts.file.display()))?;
    let personal = crate::safety::SafetyConfig::load_personal().0;
    let project = std::env::current_dir()
        .ok()
        .and_then(|cwd| crate::project::load_from(&cwd))
        .and_then(|(_, cfg)| cfg.safety);
    let safety = crate::project::merge_safety(personal.clone(), project.as_ref());
    let floor = crate::project::project_floor(&personal, project.as_ref());
    let named = crate::inventory::execute::Named::Any(opts.target.clone());
    let p = prepare(&text, &named, safety, Some(floor)).await?;
    let file = opts.file.display().to_string();
    let typed_why = match (&p.protected, p.lifted.is_empty()) {
        (Some((name, why)), _) => Some(format!("{name} is protected ({why})")),
        (None, false) => Some(format!(
            "the script needs safety.toml lifted for this run ({})",
            p.lifted.join("; ")
        )),
        (None, true) => None,
    };
    if let Some(why) = &typed_why {
        if opts.yes {
            return Err(format!(
                "{why}: it is confirmed by typing {}, which --yes doesn't answer",
                p.confirm_name()
            ));
        }
        if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            return Err(format!(
                "{why}: it is confirmed by typing {}, and stdin isn't a terminal",
                p.confirm_name()
            ));
        }
    }
    let how = if opts.yes {
        "--yes"
    } else {
        let timeout = p.safety.profile_for(&p.base.database).statement_timeout_ms;
        let name = p.confirm_name();
        let why = match &p.protected {
            Some((n, _)) => format!("{n} is protected"),
            None => "safety.toml is lifted for this run".to_string(),
        };
        let typed = typed_why.as_ref().map(|_| (name.as_str(), why.as_str()));
        let (mut prompt, accept) = question(&p.plan, &file, &p.base, typed, timeout);
        if let Some(w) = p.lift_warning() {
            prompt = format!("{w}\n{prompt}");
        }
        let ok = tokio::task::spawn_blocking(move || crate::pgtool::confirm_cli(&prompt, &accept))
            .await
            .map_err(|e| format!("prompt task failed: {e}"))??;
        if !ok {
            return Err("not confirmed; nothing ran".to_string());
        }
        if typed_why.is_some() {
            "typed the name"
        } else {
            "answered y"
        }
    };
    audit_confirmed(&p, &file, false, how, "pgman run");

    let stop = Arc::new(AtomicBool::new(false));
    let cancel: Arc<std::sync::Mutex<Option<tokio_postgres::CancelToken>>> = Default::default();
    {
        let (stop, cancel) = (stop.clone(), cancel.clone());
        tokio::spawn(async move {
            {
                crate::pgtool::interrupted().await;
                stop.store(true, Ordering::SeqCst);
                let token = cancel.lock().ok().and_then(|t| t.clone());
                if let Some(token) = token {
                    let _ = crate::conn::cancel_query(&token).await;
                }
            }
            // The cancel may never reach the server; a second Ctrl-C
            // doesn't wait for it. The server rolls back an open
            // transaction when the connection goes.
            crate::pgtool::interrupted().await;
            eprintln!("pgman run: stopped; an open transaction is rolled back by the server");
            std::process::exit(130);
        });
    }
    let r = execute(&p, false, None, stop, cancel).await;
    audit_outcome(&p, &file, &r);
    for part in &r.parts {
        for (stmt, said) in &part.notices {
            eprintln!("{said}\n  during: {stmt}");
        }
        if part.notices_dropped > 0 {
            eprintln!("({} more notice(s) not shown)", part.notices_dropped);
        }
    }
    if r.ok {
        Ok(r.summary)
    } else {
        Err(r.summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn a_target_and_a_file_parse() {
        let o = parse_cli(&args(&["dev/ledger", "x.sql", "--yes"])).unwrap();
        assert_eq!(o.target, "dev/ledger");
        assert_eq!(o.file, PathBuf::from("x.sql"));
        assert!(o.yes);
        assert!(parse_cli(&args(&["dev"]))
            .unwrap_err()
            .contains("a target and a script"));
        assert!(parse_cli(&args(&["a", "b", "c"]))
            .unwrap_err()
            .contains("unexpected"));
        assert!(parse_cli(&args(&["a", "b", "--no-transaction"])).is_err());
    }

    fn plan_of(sql: &str) -> Plan {
        let safety =
            crate::safety::SafetyConfig::parse_personal("[default]\nread_only = false\n").0;
        script::plan(&safety, "ledger", &script::split(sql).unwrap()).unwrap()
    }

    fn base() -> Resolved {
        target::from_url("postgres://u@localhost/ledger").unwrap()
    }

    #[test]
    fn the_question_says_what_runs_where_and_a_protected_one_wants_the_name() {
        let p = plan_of(
            "create table t (id int);\nBEGIN;\ntruncate t;\nCOMMIT;\n\\c ledgerlog\nselect 1;\n",
        );
        let (q, accept) = question(&p, "x.sql", &base(), None, 30_000);
        assert!(
            q.contains("5 statement(s) — 1 transaction(s), 2 statement(s) outside one"),
            "{q}"
        );
        assert!(q.contains("then on ledgerlog: 1 statement(s)"), "{q}");
        assert!(q.contains("including: TRUNCATE on ledger"), "{q}");
        assert!(q.ends_with("[y/N] ") && accept == "y", "{q}");
        assert!(
            q.contains(
                "waits at most 5s for a lock and runs for at most 30s (statement_timeout_ms"
            ),
            "{q}"
        );
        assert_eq!(human_ms(120_000), "2m");
        let (q, accept) = question(
            &p,
            "x.sql",
            &base(),
            Some(("live", "live is protected")),
            30_000,
        );
        assert!(
            q.ends_with("type live to go on: ") && accept == "live",
            "{q}"
        );
    }

    #[test]
    fn a_cap_holds_a_long_or_unlimited_timeout_to_it() {
        assert_eq!(capped_timeout(30_000, None), 30_000);
        assert_eq!(capped_timeout(0, None), 0);
        assert_eq!(capped_timeout(30_000, Some(600_000)), 30_000);
        assert_eq!(capped_timeout(0, Some(600_000)), 600_000);
        assert_eq!(capped_timeout(900_000, Some(600_000)), 600_000);
    }

    #[test]
    fn a_part_lists_what_ran_what_failed_and_what_was_said_during_which() {
        let statements: Vec<String> = ["BEGIN", "update t\n  set a = 1", "DO $$ x $$", "COMMIT"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let o = Outcome {
            ran: 2,
            failed: Some((2, "boom".into())),
            notices: vec![(1, "NOTICE: one".into()), (2, "WARNING: two".into())],
            notices_dropped: 3,
            ..Outcome::default()
        };
        let part = part_of("ledger", &statements, &o);
        assert_eq!(part.ran, ["BEGIN", "update t set a = 1"]);
        assert_eq!(part.ran_total, 2);
        let many: Vec<String> = (0..MAX_LISTED + 5).map(|i| format!("select {i}")).collect();
        let all = Outcome {
            ran: many.len(),
            ..Outcome::default()
        };
        let listed = part_of("ledger", &many, &all);
        assert_eq!(
            (listed.ran.len(), listed.ran_total),
            (MAX_LISTED, MAX_LISTED + 5)
        );
        assert_eq!(part.failed, Some(("DO $$ x $$".into(), "boom".into())));
        assert_eq!(
            part.notices,
            [
                ("update t set a = 1".to_string(), "NOTICE: one".to_string()),
                ("DO $$ x $$".to_string(), "WARNING: two".to_string())
            ]
        );
        assert_eq!(part.notices_dropped, 3);
    }

    #[test]
    fn a_dry_run_that_stops_says_nothing_was_committed() {
        let p = plan_of("BEGIN;\ninsert into t values (1);\ninsert into t values (2);\nCOMMIT;\n");
        let o = Outcome {
            ran: 2,
            failed: Some((2, "duplicate key".into())),
            rolled_back: Some((0, 1)),
            ..Outcome::default()
        };
        let r = stopped_report(&p, 0, "ledger", 0, 0, &o, true);
        assert!(r.contains("committed: nothing — a dry run"), "{r}");
        assert!(!r.contains("rolled back: the transaction"), "{r}");
    }

    #[test]
    fn another_environments_entry_for_a_database_is_found() {
        let safety = crate::safety::SafetyConfig::parse_personal(
            "[databases.\"prod/ledger\"]\nread_only = true\n[databases.\"stage/db1/ledgerlog\"]\nread_only = true\n[databases.\"dev/ledgerlog\"]\nread_only = false\n",
        )
        .0;
        assert_eq!(
            foreign_entry(&safety, "dev", "ledger").as_deref(),
            Some("prod/ledger")
        );
        assert_eq!(foreign_entry(&safety, "prod", "ledger"), None);
        // dev's own entry for it is the one that applies.
        assert_eq!(foreign_entry(&safety, "dev", "ledgerlog"), None);
        assert_eq!(
            foreign_entry(&safety, "qa", "ledgerlog").as_deref(),
            Some("dev/ledgerlog")
        );
        assert_eq!(foreign_entry(&safety, "dev", "other"), None);
        // A bare entry applies under dev's scope: dev has one.
        let bare = crate::safety::SafetyConfig::parse_personal(
            "[databases.ledger]\nread_only = false\n[databases.\"prod/ledger\"]\nread_only = true\n",
        )
        .0;
        assert_eq!(foreign_entry(&bare, "dev", "ledger"), None);
    }

    #[test]
    fn connecting_to_a_prod_named_database_makes_it_protected() {
        let t = with_database(&base(), "ledger_prod");
        assert!(t.protected && t.label == "ledger_prod" && t.connect.dsn.dbname == "ledger_prod");
        assert!(!with_database(&base(), "ledgerlog").protected);
        let mut p = base();
        p.protected = true;
        assert!(
            with_database(&p, "ledgerlog").protected,
            "a protected base stays so"
        );
    }

    #[test]
    fn a_stopped_run_says_what_stayed_committed_and_what_was_undone() {
        let p = plan_of("create table t (id int);\nBEGIN;\ninsert into t values (1);\ninsert into t values (2);\nCOMMIT;\nvacuum t;\n");
        let o = Outcome {
            ran: 3,
            committed: 1,
            transactions: 0,
            failed: Some((3, "duplicate key".into())),
            cancelled: None,
            rolled_back: Some((1, 1)),
            ..Outcome::default()
        };
        let r = stopped_report(&p, 0, "ledger", 0, 0, &o, false);
        assert!(
            r.starts_with("statement 4 of 6 failed on ledger: duplicate key"),
            "{r}"
        );
        assert!(r.contains("statement: insert into t values (2)"), "{r}");
        assert!(r.contains("committed: 1 statement(s)"), "{r}");
        assert!(
            r.contains("begun at statement 2 (1 statement(s) in it undone)"),
            "{r}"
        );
        assert!(r.contains("not run: the last 2 statement(s)"), "{r}");
    }

    #[test]
    fn a_failed_concurrent_build_says_to_drop_the_invalid_index() {
        let p = plan_of("CREATE INDEX CONCURRENTLY i ON t (v);\n");
        let o = Outcome {
            failed: Some((0, "canceling statement due to lock timeout".into())),
            ..Outcome::default()
        };
        let r = stopped_report(&p, 0, "ledger", 0, 0, &o, false);
        assert!(r.contains("leaves an INVALID index: drop it"), "{r}");
    }

    #[test]
    fn a_later_segment_counts_on_from_the_earlier_ones() {
        let p = plan_of("select 1;\nselect 2;\n\\c ledgerlog\nselect 3;\nselect 4;\n");
        let o = Outcome {
            ran: 0,
            committed: 0,
            transactions: 0,
            failed: None,
            cancelled: Some(0),
            rolled_back: None,
            ..Outcome::default()
        };
        let r = stopped_report(&p, 1, "ledgerlog", 2, 2, &o, false);
        assert!(r.starts_with("cancelled before statement 3 of 4"), "{r}");
        assert!(r.contains("committed: 2"), "{r}");
        assert!(r.contains("not run: the last 2"), "{r}");
    }
}
