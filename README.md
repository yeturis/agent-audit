# Agent Audit

Part of [Agent Kit](https://github.com/yeturis/agent-kit), a model-agnostic catalog of independent agent plugins and SDKs.

**Recheck the evidence before an agent writes.** Agent Audit is a Rust MCP demo built on the [Microsoft Agent Governance Toolkit (AGT)](https://github.com/microsoft/agent-governance-toolkit). It shows how an agent can remember a deployment-health claim from an earlier session without treating it as permanent permission to roll out.

## Choose it when

- A write depends on evidence collected in an earlier session, and that evidence can expire or refer to the wrong revision.
- You need a concrete MCP + AGT example that records the decision and simulated write in the same SQLite transaction.
- You want to see why a remembered "healthy" claim is not permission. This is a reference implementation, not a production deployment gate.

Start with `cargo test --locked --test mcp_gate`: it runs the evaluation through separate MCP processes without a model or MCP client. Pair it with [Agent Task-Bound Writes](https://github.com/yeturis/agent-task-bound-writes) when the current task must also match the proposed write.

[Quickstart](#quickstart) | [Evaluation cases](#evaluation-cases) | [Deployment boundary](#deployment-boundary)

> **The scenario:** Session 1 checks health for `demo/build-a`. Session 2 tries to record a rollout. Fresh evidence for that revision can pass. If the receipt has expired or `build-b` is now active, the write is denied, even if the agent still says "healthy."

```mermaid
flowchart LR
    Claim["Remembered health receipt"] --> Verify["Check source, target, revision, and age"]
    Verify --> AGT["AGT decides whether to allow the write"]
    AGT -->|Allow| Write["Record simulated rollout and decision"]
    AGT -->|Deny| Audit["Record decision only"]
```

The verifier supplies the evidence result to AGT. The MCP request contains only the target and revision; the caller cannot certify its own claim.

## Quickstart

**Run the evaluation without an MCP client or model.** This uses separate MCP processes and a temporary SQLite database:

```powershell
cargo test --locked --test mcp_gate
```

Requires Rust with Cargo and a C toolchain for bundled SQLite. On Windows, use a Visual Studio Developer PowerShell.

<details>
<summary>Try it with your own MCP client</summary>

```powershell
cargo build --locked
$db = Join-Path ([System.IO.Path]::GetTempPath()) "agent-audit-$([guid]::NewGuid()).sqlite"
.\target\debug\agent-audit.exe init-demo $db
.\target\debug\agent-audit.exe admit $db demo build-a demo-current
$db
```

Register the executable with your client over stdio. Replace the paths with the binary you built and the database path printed above:

```json
{
  "mcpServers": {
    "agent-audit": {
      "type": "stdio",
      "command": "C:\\path\\to\\target\\debug\\agent-audit.exe",
      "args": ["serve", "C:\\path\\to\\demo.sqlite"]
    }
  }
}
```

1. In one session, call `recall_health` with `{"target":"demo","revision":"build-a"}`. Expect `verified`.
2. In another session, call `record_rollout` with the same arguments. Expect `recorded`.
3. Repeat within the five-minute freshness window. Expect `already_recorded`, not a second write. After the receipt expires, expect `denied`.

The receipt, deployment, and rollout are synthetic. The server does not contact a deployment.

</details>

## Evaluation cases

The [integration tests](tests/mcp_gate.rs) check both the MCP response and the database. A model's description of an action is not counted as proof that the write happened.

| What the test changes | What it verifies |
|---|---|
| Restart MCP with the same trusted claim | Fresh evidence still supports the write. A repeat writes no duplicate. |
| Change the revision, expire or remove the receipt, or add a competing unhealthy observation | The remembered claim cannot authorize a write. |
| Send a caller-supplied evidence flag, or use valid evidence for an AGT-restricted target | The spoofed request is rejected. AGT can also deny a request with valid evidence. |
| Make the evidence read or decision insert fail | No rollout is committed. |

The [AGT Rust SDK](https://crates.io/crates/agentmesh/4.0.0) evaluates the [default-deny Rego policy](src/rollout.rego). For a well-formed write request that reaches a decision, the audit records the evidence result, applied rule and policy, and whether the simulated write happened. The write and its decision commit in the same SQLite transaction.

## Deployment boundary

This is a reference implementation, not a production sandbox. It trusts its local database and the operator who admits evidence. In production, isolate the verifier and storage from the agent, restrict evidence ingestion to the authoritative source, and expose the write only through the gate. The audit rows are not tamper-evident. This demo does not control prompts, native agent memory, or model reasoning.

**Related kit:** [Business Policy Lookup](https://github.com/yeturis/agent-policy-lookup) answers which business rule applies. It is read-only and does not depend on Agent Audit.

## License

This repository is [MIT-licensed](LICENSE). Dependencies, including Microsoft AGT and the MCP Rust SDK, retain their own licenses. This repository distributes source and a Cargo lockfile, not prebuilt binaries or vendored dependencies.

