#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
aom=${OA_AOM_ROOT:-../auto-ontology-mcp}
python=${OA_AOM_PYTHON:-$aom/.venv/bin/python}
if [ ! -x "$python" ] || ! git -C "$aom" cat-file -e 69de83eb695bfa0b0aab8032d3a267fe3a964bbb^{commit} 2>/dev/null; then
    echo "check-aom-ingest: skipped, no auto-ontology-mcp checkout with 69de83eb and a Python environment at $aom (set OA_AOM_ROOT / OA_AOM_PYTHON)" >&2
    exit 0
fi
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
git -C "$aom" archive --output="$scratch/source.tar" 69de83eb695bfa0b0aab8032d3a267fe3a964bbb src
tar -xf "$scratch/source.tar" -C "$scratch"
mkdir -p "$scratch/notes/Archive" "$scratch/v1" "$scratch/v2"
echo "See [[Alpha]]." > "$scratch/notes/Meeting.md"
echo "See [[Beta]]." > "$scratch/notes/Archive/Meeting.md"
cat > "$scratch/v1/Manual.md" <<'EOF'
---
title: Operations Manual
---

## Overview
Short summary by Naru Sol linking to [[Runbook]] with token briefmarker.

## Escalation Procedure
Step 1 (token escalationbeacon): verify the primary telemetry feed in [[Runbook]] before paging the on-call engineer.
Step 2: capture the failing request identifier, timestamp, payload digest, and retry counter from the edge gateway log.
Step 3: compare the recorded schema fingerprint against the active store snapshot so transient cache warmups are ruled out.
Step 4: isolate the affected queue partition and pause background replay jobs while preserving every pending message frame.
Step 5: record the incident timeline, affected endpoints, and customer impact summary in the operations ledger entry.
Step 6: confirm recovery across three consecutive health probes before closing the escalation with tailmarkerv1.
EOF
cat > "$scratch/v2/Manual.md" <<'EOF'
---
title: Operations Manual
---

## Overview
Short summary by Naru Sol linking to [[Runbook]] with token briefmarker.

## Escalation Procedure
Step 1 (token escalationbeacon): verify both primary and standby telemetry feeds in [[Runbook]] before paging on-call.
Step 2: capture the failing request identifier, timestamp, payload digest, and retry counter from the edge gateway log.
Step 3: compare the recorded schema fingerprint against the active store snapshot so transient cache warmups are ruled out.
Step 4: drain the affected queue partition cleanly and pause background replay jobs while keeping every pending message frame.
Step 5: record the revised timeline, affected endpoints, and customer impact summary in the operations ledger entry.
Step 6: confirm recovery across five consecutive health probes before closing the escalation with tailmarkerv2.
EOF
extract() {
    input=$1
    shift
    cargo run --locked --offline --quiet --bin ontology-anything -- extract "$input" --offline -f auto_ontology_mcp "$@"
}
extract tests/fixtures/aom/repairs.csv -m strict --schema tests/fixtures/aom/repairs.yaml > "$scratch/repairs.json"
extract tests/fixtures/record_time/contracts.csv -m strict --schema tests/fixtures/record_time/schema.yaml > "$scratch/contracts.json"
cat > "$scratch/xs_contracts.csv" <<'EOF'
name,amount,valid_from,valid_until
C7,100,2026-01-01,2026-02-10
C7,120,2026-02-10,
EOF
cat > "$scratch/xs_contracts.yaml" <<'EOF'
entity_types:
  - name: Contract
    keys: [name]
    properties:
      name: {type: string, required: true}
      amount: {type: integer}
      valid_from: {type: date}
      valid_until: {type: date}
relation_types: []
EOF
extract "$scratch/xs_contracts.csv" -m strict --schema "$scratch/xs_contracts.yaml" > "$scratch/xs_contracts.json"
uri=https://wiki.example.com/team
extract "$scratch/notes" --source-uri "$uri" > "$scratch/files.jsonl"
extract "$scratch/notes" --merge --title Reports --source-uri "$uri" > "$scratch/merged.json"
manual_uri=https://wiki.example.com/manual
extract "$scratch/v1/Manual.md" --source-uri "$manual_uri" > "$scratch/manual_v1.json"
extract "$scratch/v2/Manual.md" --source-uri "$manual_uri" > "$scratch/manual_v2.json"
mkdir -p "$scratch/library"
cat > "$scratch/library.yaml" <<'EOF'
entity_types:
  - name: Branch
    keys: [name]
    properties:
      name: {type: string, required: true}
      city: {type: string}
  - name: Member
    keys: [name]
    properties:
      name: {type: string, required: true}
      home_branch: {type: ref:Branch}
  - name: Copy
    keys: [copy_code]
    properties:
      copy_code: {type: string, required: true}
      title: {type: string}
      branch: {type: ref:Branch}
  - name: Hold
    keys: [hold_code]
    properties:
      hold_code: {type: string, required: true}
      member: {type: ref:Member}
      copy: {type: ref:Copy}
  - name: Loan
    keys: [loan_code]
    properties:
      loan_code: {type: string, required: true}
      member: {type: ref:Member}
      copy: {type: ref:Copy}
      loan_date: {type: date}
      ready_date: {type: date}
      fine_amount: {type: integer}
relation_types: []
EOF
cat > "$scratch/library/branches.csv" <<'EOF'
name,city
Central,Seoul
Harbor,Busan
EOF
cat > "$scratch/library/members.csv" <<'EOF'
name,home_branch
Naru Sol,Central
Naru Song,Harbor
Mina Park,Central
EOF
cat > "$scratch/library/copies.csv" <<'EOF'
copy_code,title,branch
CP-1,Rust in Action,Central
CP-2,Lean Proofs,Harbor
CP-3,Graph Algorithms,Central
EOF
cat > "$scratch/library/holds.csv" <<'EOF'
hold_code,member,copy
HD-1,Mina Park,CP-1
HD-2,Naru Song,CP-2
EOF
cat > "$scratch/library/loans.csv" <<'EOF'
loan_code,member,copy,loan_date,ready_date,fine_amount
LN-1,Naru Sol,CP-2,2026-04-28,2026-05-03,50
LN-2,Naru Sol,CP-1,2026-05-10,2026-05-12,80
LN-3,Naru Song,CP-3,2026-05-15,2026-06-02,30
LN-4,Naru Song,CP-1,2026-05-20,2026-06-05,20
EOF
extract "$scratch/library" --merge -m strict --schema "$scratch/library.yaml" > "$scratch/library.json"
PYTHONPATH="$scratch/src" AUTO_ONTOLOGY_HOME="$scratch/store" "$python" scripts/check_aom_ingest.py "$scratch"
