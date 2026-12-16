# agent-audit

A narrow Rust add-on for the [Microsoft Agent Governance Toolkit (AGT)](https://github.com/microsoft/agent-governance-toolkit). An agent can carry deployment health across sessions, but a remembered claim cannot authorize a rollout if the evidence no longer applies.

## What it does

- An operator admits one kind of claim, **deployment health**, by receipt ID. The verifier checks the source, exact target and revision, age, health result, and competing observations. It saves the receipt reference, not the agent's wording.
- `recall_health` rechecks the persisted claim. `record_rollout` is the only MCP tool that writes application state. It rechecks the claim in the same SQLite transaction as the simulated write.
- The [AGT Rust SDK](https://crates.io/crates/agentmesh/4.0.0) evaluates a default-deny [Rego policy](src/rollout.rego) using evidence supplied by the verifier. MCP callers can only supply the target and revision. A valid claim for another target is still insufficient if AGT does not authorize that target.
- The simulated write and its audit decision commit together. The decision records the evidence outcome, rule version, policy outcome, and whether a write happened. Repeating an authorized write for the same target and revision does not create another rollout.

## Run the demo

Requires Rust with Cargo and a C toolchain for bundled SQLite. On Windows, run from a Visual Studio Developer PowerShell.

```powershell
cargo test --locked
cargo build --locked
$db = Join-Path (Get-Location) 'demo.sqlite'
.\target\debug\agent-audit.exe init-demo $db
.\target\debug\agent-audit.exe admit $db demo build-a demo-current
```

`init-demo` requires a new file and creates a synthetic health receipt valid for five minutes. It does not contact a deployment. Configure an MCP client to launch the built executable with `serve <absolute path to demo.sqlite>` over stdio. Call `recall_health` in one session, then `record_rollout` in another, both with `{"target":"demo","revision":"build-a"}`. A fresh receipt should produce `verified` and `recorded`, respectively. After expiry the write is denied, even if the agent previously saw `verified`.

The integration tests launch separate MCP processes and verify SQLite side effects. They cover successful reuse, scope and revision changes, conflicting and expired evidence, spoofed fields, a separate AGT policy denial, and database failures.

## Deployment boundary

This is a synthetic reference implementation, not a production sandbox. The demo trusts its local SQLite database. In a real deployment, keep the database and evidence ingestion under a service identity the agent cannot use, make evidence writes available only to the authoritative source, and keep the real action reachable only through the gated service. The audit rows are not tamper-evident storage. The add-on does not control prompts, native agent memory, or the model's reasoning.

## License

This repository is [MIT-licensed](LICENSE). Dependencies, including Microsoft AGT and the MCP Rust SDK, retain their own licenses. This repository distributes source and a Cargo lockfile, not prebuilt binaries or vendored dependencies.

