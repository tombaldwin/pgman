//! Protocol-level tests. None of these touch the real config dir: they
//! stay on `initialize`, `ping`, `tools/list` and the error paths, and
//! the tool bodies' pure halves are tested in `tools.rs`.

use super::*;

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

fn server() -> Server {
    Server::new(Opts::default(), std::path::PathBuf::from("/nonexistent"))
}

#[test]
fn help_is_recognised_wherever_it_appears() {
    for a in [
        &["serve", "--help"][..],
        &["serve", "--read-only", "-h"],
        &["--help"],
        &["help"],
    ] {
        assert!(wants_help(&args(a)), "{a:?}");
    }
    assert!(!wants_help(&args(&["serve", "--read-only"])));
    assert!(!wants_help(&args(&[])));
}

#[test]
fn serve_is_required_and_flags_parse() {
    assert!(parse_args(&args(&[])).is_err());
    assert!(parse_args(&args(&["setup"])).is_err());
    assert_eq!(parse_args(&args(&["serve"])), Ok(Opts::default()));
    assert_eq!(
        parse_args(&args(&["serve", "--read-only", "--project-connections"])),
        Ok(Opts {
            read_only: true,
            project_connections: true
        })
    );
    assert!(parse_args(&args(&["serve", "--yes"]))
        .unwrap_err()
        .contains("unknown argument"));
}

#[test]
fn allow_writes_is_refused_rather_than_accepted_and_ignored() {
    for a in [
        "--allow-writes",
        "--allow-writes=apply_patches",
        "--allow-writes=",
    ] {
        let err = parse_args(&args(&["serve", a])).unwrap_err();
        assert!(err.contains("no blanket write switch"), "{a}: {err}");
    }
}

#[tokio::test]
async fn initialize_records_the_client_and_negotiates_the_version() {
    let s = server();
    let resp = s
        .handle_request(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2099-01-01",
                "clientInfo": {"name": "claude-code"},
                "capabilities": {"elicitation": {}}
            }
        }))
        .await
        .unwrap();
    assert_eq!(resp["result"]["protocolVersion"], PROTOCOL_VERSION);
    assert_eq!(resp["result"]["serverInfo"]["name"], "pgman");
    let text = resp["result"]["instructions"].as_str().unwrap();
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");
    assert!(
        text.contains(
            "apply_patches, execute, run and restore are the tools that write to a database"
        ),
        "{text}"
    );
    assert!(text.contains("environments_save appends"), "{text}");
    assert_eq!(s.client_info(), ("claude-code".to_string(), true));
}

#[tokio::test]
async fn elicitation_false_is_not_read_as_support() {
    let s = server();
    s.handle_request(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"capabilities": {"elicitation": false}}
    }))
    .await;
    assert!(!s.client_info().1);
}

#[tokio::test]
async fn notifications_are_never_answered() {
    let s = server();
    for req in [
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": null, "method": "tools/call"}),
    ] {
        assert_eq!(s.handle_request(&req).await, None, "{req}");
    }
}

#[tokio::test]
async fn unknown_methods_and_tools_get_the_right_error_codes() {
    let s = server();
    let r = s
        .handle_request(&json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}))
        .await
        .unwrap();
    assert_eq!(r["error"]["code"], -32601);
    let r = s
        .handle_request(&json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "drop_database", "arguments": {}}
        }))
        .await
        .unwrap();
    assert_eq!(r["error"]["code"], -32602);
}

#[tokio::test]
async fn a_tool_error_is_a_result_with_is_error_not_a_protocol_error() {
    let s = server();
    let r = s
        .handle_request(&json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": "query", "arguments": {"sql": "SELECT 1"}}
        }))
        .await
        .unwrap();
    assert_eq!(r["result"]["isError"], true);
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("'connection'"), "{text}");
}

async fn frames(input: &[u8], max: usize) -> Vec<Frame> {
    let mut r = tokio::io::BufReader::with_capacity(4, input);
    let mut out = Vec::new();
    loop {
        let f = next_frame(&mut r, max).await.unwrap();
        let eof = f == Frame::Eof;
        out.push(f);
        if eof {
            return out;
        }
    }
}

#[tokio::test]
async fn frames_split_on_newlines_and_an_unterminated_tail_still_counts() {
    assert_eq!(
        frames(b"ab\ncdefgh\nij", 100).await,
        [
            Frame::Line("ab".into()),
            Frame::Line("cdefgh".into()),
            Frame::Line("ij".into()),
            Frame::Eof
        ]
    );
}

#[tokio::test]
async fn an_over_long_frame_is_skipped_and_the_stream_stays_in_step() {
    // Capacity 4 makes the long line arrive over several fills.
    assert_eq!(
        frames(b"0123456789\nok\n", 5).await,
        [Frame::Bad, Frame::Line("ok".into()), Frame::Eof]
    );
    assert_eq!(
        frames(b"12345\n", 5).await,
        [Frame::Line("12345".into()), Frame::Eof]
    );
    assert_eq!(frames(b"0123456789", 5).await, [Frame::Bad, Frame::Eof]);
    assert_eq!(
        frames(b"\xff\xfe\nok\n", 5).await,
        [Frame::Bad, Frame::Line("ok".into()), Frame::Eof]
    );
}

#[tokio::test]
async fn serve_answers_each_request_and_exits_when_input_closes() {
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
        "not json\n",
        "[1,2]\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
    );
    let (client_end, server_end) = tokio::io::duplex(1 << 20);
    serve(
        Arc::new(server()),
        tokio::io::BufReader::new(input.as_bytes()),
        server_end,
    )
    .await;
    use tokio::io::AsyncReadExt;
    let mut out = String::new();
    let mut client_end = client_end;
    client_end.read_to_string(&mut out).await.unwrap();
    let frames: Vec<Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(frames.len(), 4, "{out}");
    assert_eq!(frames[0]["id"], 1);
    assert_eq!(frames[1]["error"]["code"], -32700);
    assert_eq!(frames[2]["error"]["code"], -32600);
    assert_eq!(frames[3]["id"], 2);
    assert_eq!(frames[3]["result"]["tools"].as_array().unwrap().len(), 19);
}

/// A question to the operator goes out as `elicitation/create`, and the
/// client's response — matched by id — comes back to the asker; closing
/// the stream ends a wait instead of leaving it hanging.
#[tokio::test]
async fn an_elicitation_goes_out_and_its_answer_comes_back() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let s = Arc::new(server());
    let err = s.elicit("q", json!({})).await.unwrap_err();
    assert!(
        err.contains("declared no elicitation")
            && err.ends_with("call again only if the operator asks"),
        "{err}"
    );
    let (mut to_server, server_in) = tokio::io::duplex(1 << 16);
    let (server_out, from_server) = tokio::io::duplex(1 << 16);
    let serving = tokio::spawn(serve(
        s.clone(),
        tokio::io::BufReader::new(server_in),
        server_out,
    ));
    let mut lines = tokio::io::BufReader::new(from_server).lines();
    to_server
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"capabilities\":{\"elicitation\":{}}}}\n")
        .await
        .unwrap();
    lines.next_line().await.unwrap().unwrap();

    let asker = {
        let s = s.clone();
        tokio::spawn(async move {
            s.elicit("Apply 2 patches?", json!({"type": "object"}))
                .await
        })
    };
    let req: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(req["method"], "elicitation/create");
    assert_eq!(req["params"]["message"], "Apply 2 patches?");
    let id = req["id"].as_str().unwrap().to_string();
    // A response to an id nobody asked about is dropped, not misdelivered.
    to_server
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"pgman-elicit-999\",\"result\":{\"action\":\"accept\"}}\n")
        .await
        .unwrap();
    let answer = json!({"jsonrpc": "2.0", "id": id, "result": {"action": "decline"}});
    to_server
        .write_all(format!("{answer}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(asker.await.unwrap().unwrap(), json!({"action": "decline"}));

    let asker = {
        let s = s.clone();
        tokio::spawn(async move { s.elicit("again?", json!({})).await })
    };
    lines.next_line().await.unwrap().unwrap();
    drop(to_server);
    let err = tokio::time::timeout(std::time::Duration::from_secs(5), asker)
        .await
        .expect("a closed stream ends the wait")
        .unwrap()
        .unwrap_err();
    assert_eq!(
        err,
        "the client went away: nothing done, nothing remembered; call again only if the operator asks"
    );
    serving.await.unwrap();
}

/// A plan emptied by its first pending patch's refusal says so: it
/// read "nothing to apply", as if the database were up to date.
#[test]
fn a_plan_refused_at_its_first_patch_is_not_nothing_to_apply() {
    use crate::inventory::patching::PatchPlan;
    let mut plan = PatchPlan {
        environment: "demo".into(),
        server: "demo".into(),
        database: "ledger".into(),
        protected: false,
        applied_max: Some(251),
        patches: Vec::new(),
        stopped_at: Some((
            "252-backfill.sql".into(),
            "blocked by safety: UPDATE without WHERE".into(),
        )),
        dir: "/src/patches".into(),
        recorded: (1..=251).collect(),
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
    let s = plan.empty_summary();
    assert!(
        s.starts_with("refused, nothing applied: 252-backfill.sql"),
        "{s}"
    );
    assert!(s.contains("UPDATE without WHERE"), "{s}");
    plan.blocked = vec![(
        "253-purge.sql".into(),
        crate::query::apply::Guarded {
            line: 4,
            kind: "DELETE without WHERE".into(),
            statement: "DELETE FROM audit".into(),
        },
    )];
    let r: serde_json::Value =
        serde_json::from_str(&tools::render_apply(&plan, None, &plan.empty_summary())).unwrap();
    assert_eq!(
        r["blocked"],
        serde_json::json!([{"file": "253-purge.sql", "line": 4, "kind": "DELETE without WHERE", "statement": "DELETE FROM audit"}])
    );
    plan.stopped_at = None;
    assert_eq!(plan.empty_summary(), "nothing to apply");
}

#[test]
fn only_an_accepted_matching_answer_confirms_a_patch_plan() {
    use crate::inventory::patching::PatchPlan;
    let mut plan = PatchPlan {
        environment: "production".into(),
        server: "production".into(),
        database: "ledger".into(),
        protected: true,
        applied_max: Some(251),
        patches: vec![crate::inventory::patching::PlannedPatch {
            file: crate::query::patches::PatchFile {
                file: "252-x.sql".into(),
                filename_number: Some(252),
                version_id: Some(252),
            },
            text: String::new(),
            statements: vec!["ALTER TABLE orders\n  DROP COLUMN notes".into()],
            outside: None,
            confirms: vec!["ALTER / DDL".into()],
            declared: Vec::new(),
            lifted: Vec::new(),
        }],
        stopped_at: Some(("253-idx.sql".into(), "CONCURRENTLY".into())),
        dir: "/src/patches".into(),
        recorded: (1..=251).collect(),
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
    let (message, schema) =
        tools::confirm_request(&plan, crate::inventory::patching::RunMode::Apply);
    assert!(message.contains("recorded up to 251"), "{message}");
    assert!(
        message.contains("Not included: 253-idx.sql (CONCURRENTLY)"),
        "{message}"
    );
    assert!(message.contains("type its name"), "{message}");
    // What the guards would have asked about one by one is put to the
    // operator answering for all of it at once.
    assert!(
        message.contains(
            " 1 statement(s) your guard rails would normally ask about: ALTER / DDL in 252-x.sql. \
             This one confirmation answers them all."
        ),
        "{message}"
    );
    let result: Value = serde_json::from_str(&tools::render_apply(&plan, None, "")).unwrap();
    assert_eq!(
        result["guard_confirms"],
        json!("1 statement(s) your guard rails would normally ask about: ALTER / DDL in 252-x.sql")
    );
    let mut quiet = plan.clone();
    quiet.patches[0].confirms.clear();
    assert!(
        !tools::confirm_request(&quiet, crate::inventory::patching::RunMode::Apply)
            .0
            .contains("guard rails"),
        "nothing to name, nothing said"
    );
    let result: Value = serde_json::from_str(&tools::render_apply(&quiet, None, "")).unwrap();
    assert_eq!(result["guard_confirms"], Value::Null);
    assert!(
        message.contains("files in /src/patches") && message.contains("\n  DROP COLUMN notes;"),
        "every line that will run is shown: {message}"
    );
    plan.below_recorded = vec!["7-old.sql".into()];
    assert!(
        tools::confirm_request(&plan, crate::inventory::patching::RunMode::Apply)
            .0
            .contains("WARNING, not included: 7-old.sql — pending but numbered below"),
        "a skipped gap is put to the operator"
    );
    let result: Value =
        serde_json::from_str(&tools::render_apply(&plan, None, "applied 0 patch(es)")).unwrap();
    assert_eq!(result["below_recorded"], json!(["7-old.sql"]));
    let report = crate::inventory::patching::ApplyReport {
        recorded_after: Some(252),
        ..Default::default()
    };
    let result: Value =
        serde_json::from_str(&tools::render_apply(&plan, Some(&report), "")).unwrap();
    assert_eq!(result["recorded_after"], json!(252));
    // A dry run and a copy say what they do, and are confirmed the same.
    use crate::inventory::patching::{CopyNote, RunMode};
    let (dry, dry_schema) = tools::confirm_request(&plan, RunMode::DryRun);
    assert!(
        dry.starts_with("DRY RUN 1 patch(es) to production"),
        "{dry}"
    );
    assert!(
        dry.contains("rolled back") && dry.contains("same locks"),
        "{dry}"
    );
    assert_eq!(dry_schema, schema, "a protected one still takes its name");
    let (copy, _) = tools::confirm_request(&plan, RunMode::Copy);
    assert!(
        copy.starts_with("Apply 1 patch(es) to a COPY of production"),
        "{copy}"
    );
    assert!(
        copy.contains("TEMPLATE") && copy.contains("dropped"),
        "{copy}"
    );
    plan.protected = false;
    assert_eq!(
        tools::confirm_request(&plan, RunMode::DryRun).1["properties"]["apply"]["title"],
        json!("Dry-run these patches (rolled back)")
    );
    plan.protected = true;
    let report = crate::inventory::patching::ApplyReport {
        mode: RunMode::Copy,
        copy: Some(CopyNote {
            name: "ledger_pgman_copy_7".into(),
            dropped: Err("in use".into()),
        }),
        ..report
    };
    let result: Value =
        serde_json::from_str(&tools::render_apply(&plan, Some(&report), "")).unwrap();
    assert_eq!(result["mode"], json!("copy"));
    assert_eq!(
        result["copy"],
        json!({"name": "ledger_pgman_copy_7", "dropped": false, "drop_error": "in use"})
    );
    // SQL past what the question shows takes the name typed, even where
    // a tick would do: nobody was shown what the tick answers for.
    let shown = plan.patches[0].statements.clone();
    plan.protected = false;
    plan.patches[0].statements = vec!["x".repeat(7000)];
    let (message, cut_schema) =
        tools::confirm_request(&plan, crate::inventory::patching::RunMode::Apply);
    assert!(
        message.contains("read the files before confirming"),
        "{message}"
    );
    assert!(
        message.contains("production has more SQL than this question shows: type its name"),
        "{message}"
    );
    assert_eq!(cut_schema["required"], json!(["environment"]));
    assert!(tools::confirmed(
        &plan,
        &json!({"action": "accept", "content": {"apply": true}})
    )
    .is_err());
    plan.patches[0].statements = shown;
    plan.protected = true;
    assert_eq!(schema["required"], json!(["environment"]));
    let ok = json!({"action": "accept", "content": {"environment": "production"}});
    assert_eq!(tools::confirmed(&plan, &ok), Ok(()));
    for bad in [
        json!({"action": "accept", "content": {"environment": "Production"}}),
        json!({"action": "accept", "content": {"apply": true}}),
        json!({"action": "decline"}),
        json!({"action": "cancel", "content": {"environment": "production"}}),
        json!({}),
    ] {
        assert!(tools::confirmed(&plan, &bad).is_err(), "{bad}");
    }
    plan.protected = false;
    let (_, schema) = tools::confirm_request(&plan, crate::inventory::patching::RunMode::Apply);
    assert_eq!(schema["required"], json!(["apply"]));
    assert_eq!(schema["properties"]["apply"]["default"], json!(true));
    assert_eq!(
        tools::confirmed(
            &plan,
            &json!({"action": "accept", "content": {"apply": true}})
        ),
        Ok(())
    );
    assert!(tools::confirmed(
        &plan,
        &json!({"action": "accept", "content": {"apply": false}})
    )
    .is_err());
    // A patch allowing itself past a block guard: said, and the name typed.
    plan.patches[0].declared = vec![crate::query::apply::Guarded {
        line: 3,
        kind: "DROP".into(),
        statement: "DROP TABLE legacy".into(),
    }];
    let (message, schema) = tools::confirm_request(&plan, RunMode::Apply);
    assert!(
        message.contains(
            "WARNING: these statements are ones your guards block, and their patches allow them \
             (`-- pgman: allow`): 252-x.sql: DROP at line 3 (DROP TABLE legacy)."
        ),
        "{message}"
    );
    assert!(
        message.contains(
            "production runs statements its guards block, which their patches allow: type its name"
        ),
        "{message}"
    );
    assert_eq!(schema["required"], json!(["environment"]));
    assert!(tools::confirmed(
        &plan,
        &json!({"action": "accept", "content": {"apply": true}})
    )
    .is_err());
    assert_eq!(tools::confirmed(&plan, &ok), Ok(()));
    // The operator's one-run lift: said first and loudly, and typed.
    plan.patches[0].declared.clear();
    plan.protected = false;
    plan.lift = true;
    plan.read_only_lifted = true;
    plan.patches[0].lifted = vec![crate::query::apply::Guarded {
        line: 4,
        kind: "DELETE without WHERE".into(),
        statement: "DELETE FROM audit".into(),
    }];
    let (message, schema) = tools::confirm_request(&plan, RunMode::Apply);
    assert!(
        message.contains(
            "WARNING, FOR THIS RUN ONLY: pgman's safety settings refuse what follows, and \
             confirming lifts that for these patches, this once: 'ledger' is read-only; \
             252-x.sql: DELETE without WHERE at line 4 (DELETE FROM audit)."
        ),
        "{message}"
    );
    assert!(
        message.contains(
            "production runs what its safety settings refuse, for this run only: type its name"
        ),
        "{message}"
    );
    assert_eq!(schema["required"], json!(["environment"]));
    assert!(tools::confirmed(
        &plan,
        &json!({"action": "accept", "content": {"apply": true}})
    )
    .is_err());
    assert_eq!(tools::confirmed(&plan, &ok), Ok(()));
    let result: Value = serde_json::from_str(&tools::render_apply(&plan, None, "")).unwrap();
    assert_eq!(
        result["lifted_for_this_run"],
        json!([
            "'ledger' is read-only",
            "252-x.sql: DELETE without WHERE at line 4 (DELETE FROM audit)"
        ])
    );
}

#[tokio::test]
async fn apply_patches_is_refused_read_only_or_without_elicitation() {
    let call = json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": "apply_patches", "arguments": {"environment": "e", "server": "s", "database": "d"}}
    });
    let ro = Server::new(
        Opts {
            read_only: true,
            ..Opts::default()
        },
        std::path::PathBuf::from("/nonexistent"),
    );
    let r = ro.handle_request(&call).await.unwrap();
    assert_eq!(r["result"]["isError"], true);
    assert!(r["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("--read-only"));
    let r = server().handle_request(&call).await.unwrap();
    assert!(r["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("needs a client that supports elicitation"));
}

#[tokio::test]
async fn execute_is_refused_read_only_or_without_elicitation() {
    let call = json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": "execute", "arguments": {"environment": "e", "server": "s", "database": "d", "sql": "DELETE FROM t WHERE id = 1"}}
    });
    let ro = Server::new(
        Opts {
            read_only: true,
            ..Opts::default()
        },
        std::path::PathBuf::from("/nonexistent"),
    );
    let r = ro.handle_request(&call).await.unwrap();
    assert_eq!(r["result"]["isError"], true);
    assert!(r["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("execute is refused: the server was started with --read-only"));
    let r = server().handle_request(&call).await.unwrap();
    assert!(r["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("execute needs a client that supports elicitation"));
}

#[tokio::test]
async fn dump_and_restore_are_refused_read_only_or_without_elicitation() {
    for (tool, arguments) in [
        ("dump", json!({"target": "staging"})),
        ("restore", json!({"file": "x.dump", "target": "local"})),
    ] {
        let call = json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}
        });
        let ro = Server::new(
            Opts {
                read_only: true,
                ..Opts::default()
            },
            std::path::PathBuf::from("/nonexistent"),
        );
        let r = ro.handle_request(&call).await.unwrap();
        assert_eq!(r["result"]["isError"], true, "{tool}");
        let text = |r: &Value| {
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert!(text(&r).contains("--read-only"), "{tool}: {}", text(&r));
        let r = server().handle_request(&call).await.unwrap();
        assert!(
            text(&r).contains("needs a client that supports elicitation"),
            "{tool}: {}",
            text(&r)
        );
    }
}

#[test]
fn the_confirmation_names_the_ref_its_commit_and_the_sources_warnings() {
    use crate::inventory::patching::RunMode;
    let mut plan = crate::demo::patch_plan("demo", "demo-primary", "ledger", false);
    plan.source = crate::patch_source::Source::Commit {
        git_ref: "demo-12".into(),
        sha: "5a17c0de2".repeat(4) + "abcd",
    };
    let (message, _) = crate::mcp::tools::confirm_request(&plan, RunMode::Apply);
    assert!(
        message.starts_with(&format!(
            "Apply {} patch(es) from demo-12 (5a17c0de2) to demo demo-primary/ledger",
            plan.patches.len()
        )),
        "{message}"
    );
    assert!(
        message.contains(&format!("files in {} at demo-12 (5a17c0de2)", plan.dir)),
        "{message}"
    );
    assert!(!message.contains("about where these files came from"));
    plan.source = Default::default();
    plan.source_warnings = vec!["not committed: 9-new.sql".into()];
    let (message, _) = crate::mcp::tools::confirm_request(&plan, RunMode::Apply);
    assert!(
        message.contains("WARNING, about where these files came from: not committed: 9-new.sql."),
        "{message}"
    );
    assert!(!message.contains(" from demo-12"));
    // A checkout's working tree is named as such, with its branch.
    plan.checkout = Some("branch feature-x at 5a17c0de2".into());
    let (message, _) = crate::mcp::tools::confirm_request(&plan, RunMode::Apply);
    assert!(
        message.contains("patch(es) from the checkout's working tree (branch feature-x at 5a17c0de2, uncommitted changes included) to demo"),
        "{message}"
    );
}

/// execute's record of a mis-answered question is one per database: a
/// decline on another database leaves it, a confirmation of another
/// statement leaves it, and only that statement confirmed (whatever its
/// rows) or a decline on that database forgets it.
#[test]
fn a_mis_answered_execute_is_remembered_per_database() {
    let s = server();
    let (billing, ledger) = (
        "postgres://app@db1:5432/billing",
        "postgres://app@db1:5432/ledger",
    );
    s.record_unconfirmed_execute(billing, ("UPDATE a SET x = 1".into(), 1));
    s.record_unconfirmed_execute(ledger, ("UPDATE b SET y = 2".into(), 1));
    s.forget_unconfirmed_execute(ledger, None);
    assert_eq!(s.unconfirmed_execute(ledger), None);
    assert_eq!(
        s.unconfirmed_execute(billing),
        Some(("UPDATE a SET x = 1".into(), 1))
    );
    s.forget_unconfirmed_execute(billing, Some("UPDATE a SET x = 2"));
    assert!(s.unconfirmed_execute(billing).is_some());
    s.forget_unconfirmed_execute(billing, Some("UPDATE a SET x = 1"));
    assert_eq!(s.unconfirmed_execute(billing), None);
}
