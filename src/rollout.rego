package agent_audit.rollout

default allow := false

allow if {
    input.action == "record_rollout"
    input.target == "demo"
    input.evidence == "verified"
}
