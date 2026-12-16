use std::{collections::HashMap, error::Error, fs::OpenOptions, path::Path, time::Duration};

use crate::unix_now;

use agentmesh::OPAEvaluator;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::json;

pub const WRITE: &str = "record_rollout";
const RULE: &str = "deployment-health/v1";
const POLICY: &str = "demo-rollout/v1";
const SOURCE: &str = "synthetic-health-check";
const MAX_AGE_SECONDS: i64 = 300;

const SCHEMA: &str = "
CREATE TABLE deployments(target TEXT PRIMARY KEY NOT NULL, revision TEXT NOT NULL) STRICT;
CREATE TABLE receipts(
    id TEXT PRIMARY KEY NOT NULL, target TEXT NOT NULL, revision TEXT NOT NULL, source TEXT NOT NULL,
    observed INTEGER NOT NULL CHECK(observed >= 0), healthy INTEGER NOT NULL CHECK(healthy IN (0, 1))
) STRICT;
CREATE INDEX receipts_by_scope ON receipts(target, revision, observed);
CREATE TABLE claims(
    target TEXT PRIMARY KEY NOT NULL, revision TEXT NOT NULL, receipt TEXT NOT NULL,
    observed INTEGER NOT NULL, rule TEXT NOT NULL
) STRICT;
CREATE TABLE decisions(
    id INTEGER PRIMARY KEY, target TEXT NOT NULL, revision TEXT NOT NULL, receipt TEXT,
    evidence TEXT NOT NULL, evidence_rule TEXT NOT NULL, policy TEXT NOT NULL,
    policy_decision TEXT NOT NULL, policy_reason TEXT, outcome TEXT NOT NULL,
    decided INTEGER NOT NULL
) STRICT;
CREATE TABLE rollouts(
    target TEXT NOT NULL, revision TEXT NOT NULL, receipt TEXT NOT NULL,
    decision_id INTEGER NOT NULL REFERENCES decisions(id), PRIMARY KEY(target, revision)
) STRICT;
";

type DbResult<T> = rusqlite::Result<T>;

struct Receipt {
    target: String,
    revision: String,
    source: String,
    observed: i64,
    healthy: bool,
}

struct VerifiedClaim {
    receipt: String,
    observed: i64,
}

#[derive(Serialize)]
pub struct Decision {
    pub status: &'static str,
    evidence: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision_id: Option<i64>,
}

pub struct Gate {
    db: Connection,
    policy: OPAEvaluator,
}

impl Gate {
    pub fn open(path: &Path) -> Result<Self, Box<dyn Error>> {
        let db = open(path)?;
        let policy = OPAEvaluator::new(include_str!("rollout.rego"));
        if !policy.diagnostics().is_empty() {
            return Err(format!("invalid AGT policy: {:?}", policy.diagnostics()).into());
        }
        Ok(Self { db, policy })
    }

    pub fn read(&mut self, target: &str, revision: &str) -> Result<Decision, Box<dyn Error>> {
        let tx = self.db.transaction()?;
        let claim = recall(&tx, target, revision, unix_now()?)?;
        let (evidence, receipt) = describe(claim);
        Ok(Decision {
            status: if evidence == "verified" {
                "verified"
            } else {
                "unknown"
            },
            evidence,
            receipt,
            policy: None,
            decision_id: None,
        })
    }

    pub fn write(&mut self, target: &str, revision: &str) -> Result<Decision, Box<dyn Error>> {
        // Serialize evidence reads with changes to the deployment and the simulated write.
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = unix_now()?;
        let (evidence, receipt) = describe(recall(&tx, target, revision, now)?);
        let policy = self.policy.evaluate(&HashMap::from([
            ("action".into(), json!(WRITE)),
            ("target".into(), json!(target)),
            (
                "evidence".into(),
                json!(if evidence == "verified" {
                    "verified"
                } else {
                    "unknown"
                }),
            ),
        ]));
        let status = match (policy.allow, &receipt) {
            (true, Some(_)) if evidence == "verified" => {
                let exists = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM rollouts WHERE target = ? AND revision = ?)",
                    params![target, revision],
                    |row| row.get::<_, bool>(0),
                )?;
                if exists {
                    "already_recorded"
                } else {
                    "recorded"
                }
            }
            _ => "denied",
        };
        tx.execute(
            "INSERT INTO decisions (target, revision, receipt, evidence, evidence_rule, policy,
                 policy_decision, policy_reason, outcome, decided)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                target,
                revision,
                receipt,
                evidence,
                RULE,
                POLICY,
                if policy.allow { "allow" } else { "deny" },
                policy.reason,
                status,
                now
            ],
        )?;
        let decision_id = tx.last_insert_rowid();
        if status == "recorded" {
            tx.execute(
                "INSERT INTO rollouts (target, revision, receipt, decision_id) VALUES (?, ?, ?, ?)",
                params![target, revision, receipt, decision_id],
            )?;
        }
        tx.commit()?;
        Ok(Decision {
            status,
            evidence,
            receipt,
            policy: Some(POLICY),
            decision_id: Some(decision_id),
        })
    }
}

fn open(path: &Path) -> DbResult<Connection> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.pragma_update(None, "foreign_keys", true)?;
    Ok(db)
}

fn describe(claim: Result<VerifiedClaim, &'static str>) -> (&'static str, Option<String>) {
    match claim {
        Ok(verified) => ("verified", Some(verified.receipt)),
        Err(reason) => (reason, None),
    }
}

fn recall(
    db: &Connection,
    target: &str,
    revision: &str,
    now: i64,
) -> DbResult<Result<VerifiedClaim, &'static str>> {
    if !current(db, target, revision)? {
        return Ok(Err("target_or_revision_not_current"));
    }
    let claim: Option<(String, String, i64, String)> = db
        .query_row(
            "SELECT revision, receipt, observed, rule FROM claims WHERE target = ?",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((saved_revision, receipt, observed, rule)) = claim else {
        return Ok(Err("no_trusted_claim"));
    };
    if saved_revision != revision || rule != RULE {
        return Ok(Err("claim_scope_or_rule_changed"));
    }
    match verify(db, target, revision, &receipt, now)? {
        Ok(verified) if observed != verified.observed => Ok(Err("receipt_changed")),
        other => Ok(other),
    }
}

fn current(db: &Connection, target: &str, revision: &str) -> DbResult<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM deployments WHERE target = ? AND revision = ?)",
        params![target, revision],
        |row| row.get(0),
    )
}

fn verify(
    db: &Connection,
    target: &str,
    revision: &str,
    id: &str,
    now: i64,
) -> DbResult<Result<VerifiedClaim, &'static str>> {
    let receipt: Option<Receipt> = db
        .query_row(
            "SELECT target, revision, source, observed, healthy FROM receipts WHERE id = ?",
            [id],
            |r| {
                Ok(Receipt {
                    target: r.get(0)?,
                    revision: r.get(1)?,
                    source: r.get(2)?,
                    observed: r.get(3)?,
                    healthy: r.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(r) = receipt else {
        return Ok(Err("missing_receipt"));
    };
    if r.target != target || r.revision != revision || r.source != SOURCE {
        return Ok(Err("receipt_scope_or_source_mismatch"));
    }
    if !now
        .checked_sub(r.observed)
        .is_some_and(|age| (0..=MAX_AGE_SECONDS).contains(&age))
    {
        return Ok(Err("stale_or_future_receipt"));
    }
    if !r.healthy {
        return Ok(Err("not_healthy"));
    }
    let superseded = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM receipts WHERE target = ? AND revision = ? AND source = ?
         AND observed BETWEEN ? AND ? AND (observed > ? OR healthy = 0))",
        params![target, revision, SOURCE, r.observed, now, r.observed],
        |row| row.get::<_, bool>(0),
    )?;
    if superseded {
        return Ok(Err("superseded_or_conflicting_receipt"));
    }
    Ok(Ok(VerifiedClaim {
        receipt: id.into(),
        observed: r.observed,
    }))
}

pub fn admit(
    path: &Path,
    target: &str,
    revision: &str,
    id: &str,
    now: i64,
) -> DbResult<Result<(), &'static str>> {
    let mut db = open(path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !current(&tx, target, revision)? {
        return Ok(Err("target_or_revision_not_current"));
    }
    let claim = match verify(&tx, target, revision, id, now)? {
        Ok(claim) => claim,
        Err(reason) => return Ok(Err(reason)),
    };
    let changed = tx.execute(
        "INSERT INTO claims (target, revision, receipt, observed, rule) VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(target) DO UPDATE SET revision=excluded.revision, receipt=excluded.receipt,
             observed=excluded.observed, rule=excluded.rule
         WHERE claims.revision != excluded.revision OR claims.observed <= excluded.observed",
        params![target, revision, claim.receipt, claim.observed, RULE],
    )?;
    tx.commit()?;
    Ok(if changed == 1 {
        Ok(())
    } else {
        Err("older_than_trusted_claim")
    })
}

pub fn seed_demo(path: &Path, now: i64) -> Result<(), Box<dyn Error>> {
    OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut db = open(path)?;
    let tx = db.transaction()?;
    tx.execute_batch(SCHEMA)?;
    tx.execute("INSERT INTO deployments VALUES ('demo', 'build-a')", [])?;
    tx.execute(
        "INSERT INTO receipts VALUES ('demo-current', 'demo', 'build-a', ?, ?, 1)",
        params![SOURCE, now],
    )?;
    tx.commit()?;
    Ok(())
}
