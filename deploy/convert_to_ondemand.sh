#!/usr/bin/env bash
# Rebuild a spot a(27) VM as an on-demand VM on the SAME boot and scratch
# disks, so the driver resumes from its checkpoint without a re-deploy.
#   convert_to_ondemand.sh VM      e.g. convert_to_ondemand.sh saw-q0
# Use when a VM is being preempted repeatedly (each preemption costs a
# ~1.5 h re-hash plus the interrupted phase). Metadata (pass-range, driver,
# split, io-threads, startup-script) is copied from the old instance.
set -euo pipefail
ZONE=europe-west4-a; VM=$1
MT=$(gcloud compute instances describe "$VM" --zone $ZONE --format="value(machineType.basename())")
SCRATCH=$(gcloud compute instances describe "$VM" --zone $ZONE --format="value(disks[].source.basename())" | tr ';' '\n' | grep -v "^$VM$" | head -1)
META=$(gcloud compute instances describe "$VM" --zone $ZONE --format=json | python3 -c '
import json,sys; m=json.load(sys.stdin)["metadata"]["items"]
keep={"pass-range","driver","split","io-threads"}
print(",".join(f"{i[\"key\"]}={i[\"value\"]}" for i in m if i["key"] in keep))')
gcloud compute instances describe "$VM" --zone $ZONE --format=json | python3 -c '
import json,sys; m=json.load(sys.stdin)["metadata"]["items"]
print([i["value"] for i in m if i["key"]=="startup-script"][0])' > /tmp/startup-$VM.sh
echo "$VM: $MT, scratch=$SCRATCH, metadata=$META"
# Stop the driver cleanly (a checkpoint exists per phase; the current phase is redone).
gcloud compute ssh "$VM" --zone $ZONE --tunnel-through-iap --ssh-flag=-oConnectTimeout=30 \
  --command 'tmux kill-session -t campaign 2>/dev/null; pkill -x m2run 2>/dev/null; sleep 5; sync' || true
gcloud compute instances delete "$VM" --zone $ZONE --keep-disks=all --quiet
gcloud compute instances create "$VM" --zone $ZONE --machine-type "$MT" \
  --disk "name=$VM,boot=yes,auto-delete=yes" --disk "name=$SCRATCH,device-name=scratch,auto-delete=no" \
  --no-address --metadata "$META" --metadata-from-file startup-script=/tmp/startup-$VM.sh --quiet
echo "$VM recreated on-demand; the startup script relaunches the driver (resume)."
