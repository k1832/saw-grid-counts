#!/usr/bin/env bash
# Fleet babysitter, meant to run detached on the desktop for the whole
# campaign (survives Claude Code session restarts):
#   setsid nohup bash deploy/fleet_watch.sh >> artifacts/fleet-watch.log 2>&1 < /dev/null &
# Every INTERVAL seconds, for each VM still present: restart it if a spot
# preemption left it TERMINATED; log the current pass/phase; and when its
# driver reports its range complete, copy ~/<art> to artifacts/, check every
# attestation says "0 failed", and only then delete the VM and its scratch
# disk. A failed attestation is logged loudly and the VM is left alone.
set -u
ZONE=europe-west4-a
INTERVAL=${INTERVAL:-900}
cd "$(dirname "$0")/.."
# name  artifact-dir   scratch-disk  local-dir        ssh-flags
FLEET=(
  "saw-campaign a26-artifacts a26-scratch artifacts/a26/p1 -"
  "saw-q0 a27-artifacts a27-d0 artifacts/a27/q0 --tunnel-through-iap"
  "saw-q1 a27-artifacts a27-d1 artifacts/a27/q1 --tunnel-through-iap"
  "saw-q2 a27-artifacts a27-d2 artifacts/a27/q2 --tunnel-through-iap"
  "saw-q3 a27-artifacts a27-d3 artifacts/a27/q3 --tunnel-through-iap"
  "saw-q4 a27-artifacts a27-d4 artifacts/a27/q4 --tunnel-through-iap"
  "saw-q5 a27-artifacts a27-d5 artifacts/a27/q5 --tunnel-through-iap"
)
log() { echo "$(date -u +%FT%TZ) $*"; }

while true; do
  STATUS=$(gcloud compute instances list --format="value(name,status)" 2>/dev/null) || { log "gcloud list failed"; sleep "$INTERVAL"; continue; }
  [ -n "$STATUS" ] || { log "no VMs left; exiting"; exit 0; }
  for entry in "${FLEET[@]}"; do
    set -- $entry
    VM=$1; ART=$2; DISK=$3; OUT=$4; FLAGS=$5; [ "$FLAGS" = - ] && FLAGS=""
    ST=$(awk -v v="$VM" '$1 == v {print $2}' <<<"$STATUS")
    [ -n "$ST" ] || continue
    if [ "$ST" = TERMINATED ]; then
      gcloud compute instances start "$VM" --zone $ZONE --quiet >/dev/null 2>&1 && log "$VM was TERMINATED (preempted?); started"
      continue
    fi
    [ "$ST" = RUNNING ] || { log "$VM status $ST"; continue; }
    TAIL=$(timeout 90 gcloud compute ssh "$VM" --zone $ZONE $FLAGS --ssh-flag="-o ConnectTimeout=20" \
      --command 'tail -c 4000 ~/campaign.log 2>/dev/null | grep -E "Range complete|Campaign complete|ATTESTATION FAILED|^=== pass|^phase" | tail -2' 2>/dev/null) || { log "$VM ssh failed"; continue; }
    LAST=$(tail -1 <<<"$TAIL" | cut -c1-90)
    if grep -q "ATTESTATION FAILED" <<<"$TAIL"; then
      log "$VM ATTESTATION FAILED — left running for inspection"
    elif grep -qE "Range complete|Campaign complete" <<<"$TAIL"; then
      mkdir -p "$OUT"
      if timeout 300 gcloud compute scp --zone $ZONE $FLAGS --recurse "$VM:~/$ART/*" "$OUT/" >/dev/null 2>&1 \
         && ls "$OUT"/pass*.attestation >/dev/null 2>&1 \
         && ! grep -L "0 failed" "$OUT"/pass*.attestation | grep -q .; then
        gcloud compute instances delete "$VM" --zone $ZONE --quiet >/dev/null 2>&1 \
          && gcloud compute disks delete "$DISK" --zone $ZONE --quiet >/dev/null 2>&1 \
          && log "$VM harvested to $OUT ($(ls "$OUT"/pass*.attestation | wc -l) attestations); VM and $DISK deleted" \
          || log "$VM harvested to $OUT but delete failed — clean up by hand"
      else
        log "$VM range complete but harvest/attestation check failed — not deleting"
      fi
    else
      log "$VM: $LAST"
    fi
  done
  sleep "$INTERVAL"
done
