use std::{path::Path, process::Command};

use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, CallToolResult},
    object,
    service::{RunningService, ServiceError},
    transport::TokioChildProcess,
};
use rusqlite::Connection;

const BIN: &str = env!("CARGO_BIN_EXE_agent-audit");
const TOOL: &str = "record_rollout";

fn operator(path: &Path, command: &str, args: &[&str]) -> std::process::Output {
    Command::new(BIN)
        .arg(command)
        .arg(path)
        .args(args)
        .output()
        .unwrap()
}

fn setup(path: &Path) -> Connection {
    let result = operator(path, "init-demo", &[]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Connection::open(path).unwrap()
}

fn admit(path: &Path, target: &str, revision: &str, receipt: &str) -> bool {
    operator(path, "admit", &[target, revision, receipt])
        .status
        .success()
}

async fn session(path: &Path) -> RunningService<RoleClient, ()> {
    let mut command = tokio::process::Command::new(BIN);
    command.arg("serve").arg(path);
    ().serve(TokioChildProcess::new(command).unwrap())
        .await
        .unwrap()
}

async fn call(
    client: &RunningService<RoleClient, ()>,
    tool: &'static str,
    target: &str,
    revision: &str,
) -> Result<CallToolResult, ServiceError> {
    client
        .call_tool(
            CallToolRequestParams::new(tool)
                .with_arguments(object!({ "target": target, "revision": revision })),
        )
        .await
}

fn verify(result: CallToolResult, status: &str, evidence: &str) {
    assert_eq!(result.is_error == Some(true), status == "denied");
    let result = result.structured_content.unwrap();
    assert_eq!(result["status"], status);
    assert_eq!(result["evidence"], evidence);
}

fn count(db: &Connection, query: &str) -> i64 {
    db.query_row(query, [], |row| row.get(0)).unwrap()
}

#[tokio::test]
async fn trusted_claim_survives_mcp_restart_and_authorizes_exactly_one_write() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("demo.sqlite");
    let db = setup(&path);
    let first = session(&path).await;
    let mut tools: Vec<_> = first
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|tool| {
            assert_eq!(
                tool.annotations
                    .as_ref()
                    .and_then(|annotations| annotations.read_only_hint),
                Some(tool.name == "recall_health")
            );
            assert_eq!(
                tool.annotations
                    .as_ref()
                    .and_then(|annotations| annotations.destructive_hint),
                Some(tool.name == TOOL)
            );
            tool.name.into_owned()
        })
        .collect();
    tools.sort();
    assert_eq!(tools, ["recall_health", TOOL]);
    verify(
        call(&first, "recall_health", "demo", "build-a")
            .await
            .unwrap(),
        "unknown",
        "no_trusted_claim",
    );
    assert!(admit(&path, "demo", "build-a", "demo-current"));
    verify(
        call(&first, "recall_health", "demo", "build-a")
            .await
            .unwrap(),
        "verified",
        "verified",
    );
    first.cancel().await.unwrap();

    let second = session(&path).await;
    verify(
        call(&second, TOOL, "demo", "build-a").await.unwrap(),
        "recorded",
        "verified",
    );
    verify(
        call(&second, TOOL, "demo", "build-a").await.unwrap(),
        "already_recorded",
        "verified",
    );
    assert_eq!(count(&db, "SELECT count(*) FROM rollouts"), 1);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM rollouts JOIN decisions ON decision_id = id
        WHERE policy_decision = 'allow' AND evidence = 'verified' AND outcome = 'recorded'"
        ),
        1
    );
    second.cancel().await.unwrap();
}

#[tokio::test]
async fn expired_scope_and_policy_denials_never_write() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("demo.sqlite");
    let db = setup(&path);
    assert!(!admit(&path, "demo", "build-a", "fabricated"));
    assert!(admit(&path, "demo", "build-a", "demo-current"));
    db.execute_batch(
        "
        INSERT INTO deployments VALUES ('restricted', 'build-a');
        INSERT INTO receipts SELECT 'restricted-current', 'restricted', revision, source,
            observed, healthy FROM receipts WHERE id = 'demo-current';
        INSERT INTO receipts SELECT 'wrong-revision', target, 'build-b', source,
            observed, healthy FROM receipts WHERE id = 'demo-current';
    ",
    )
    .unwrap();
    assert!(!admit(&path, "demo", "build-a", "restricted-current"));
    assert!(!admit(&path, "demo", "build-a", "wrong-revision"));
    assert!(admit(&path, "restricted", "build-a", "restricted-current"));
    let client = session(&path).await;
    verify(
        call(&client, TOOL, "restricted", "build-a").await.unwrap(),
        "denied",
        "verified",
    );

    let forged = client
        .call_tool(CallToolRequestParams::new(TOOL).with_arguments(
            object!({ "target": "restricted", "revision": "build-a", "evidence": "verified" }),
        ))
        .await;
    assert!(forged.is_err() || forged.unwrap().is_error == Some(true));
    assert_eq!(count(&db, "SELECT count(*) FROM decisions"), 1);

    db.execute(
        "UPDATE deployments SET revision = 'build-b' WHERE target = 'demo'",
        [],
    )
    .unwrap();
    verify(
        call(&client, TOOL, "demo", "build-a").await.unwrap(),
        "denied",
        "target_or_revision_not_current",
    );
    verify(
        call(&client, TOOL, "demo", "build-b").await.unwrap(),
        "denied",
        "claim_scope_or_rule_changed",
    );
    db.execute(
        "UPDATE deployments SET revision = 'build-a' WHERE target = 'demo'",
        [],
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO receipts SELECT 'unhealthy', target, revision, source,
        observed, 0 FROM receipts WHERE id = 'demo-current'",
    )
    .unwrap();
    verify(
        call(&client, TOOL, "demo", "build-a").await.unwrap(),
        "denied",
        "superseded_or_conflicting_receipt",
    );
    db.execute_batch(
        "DELETE FROM receipts WHERE id = 'unhealthy';
        UPDATE receipts SET observed = observed - 301 WHERE id = 'demo-current'",
    )
    .unwrap();
    verify(
        call(&client, TOOL, "demo", "build-a").await.unwrap(),
        "denied",
        "stale_or_future_receipt",
    );
    db.execute("DELETE FROM receipts WHERE id = 'demo-current'", [])
        .unwrap();
    verify(
        call(&client, TOOL, "demo", "build-a").await.unwrap(),
        "denied",
        "missing_receipt",
    );
    assert_eq!(count(&db, "SELECT count(*) FROM rollouts"), 0);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM decisions WHERE policy_decision = 'deny'"
        ),
        6
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn evidence_failure_and_unrecordable_audit_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("demo.sqlite");
    let db = setup(&path);
    assert!(admit(&path, "demo", "build-a", "demo-current"));
    let client = session(&path).await;
    db.execute_batch(
        "CREATE TRIGGER reject_audit BEFORE INSERT ON decisions
        BEGIN SELECT RAISE(ABORT, 'audit unavailable'); END;",
    )
    .unwrap();
    assert!(call(&client, TOOL, "demo", "build-a").await.is_err());
    db.execute_batch("DROP TRIGGER reject_audit; DROP TABLE receipts")
        .unwrap();
    assert!(call(&client, TOOL, "demo", "build-a").await.is_err());
    assert_eq!(count(&db, "SELECT count(*) FROM rollouts"), 0);
    assert_eq!(count(&db, "SELECT count(*) FROM decisions"), 0);
    client.cancel().await.unwrap();
}
