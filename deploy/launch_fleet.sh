#!/usr/bin/env bash
# Launch one on-demand $MT VM + 1.2 TB disk per pass in PASSES,
# deploy, and start its single-pass campaign driver. Usage: launch_fleet.sh 2 3 4 ...
set -uo pipefail
ZONE=europe-west4-a
MT=${MT:-c3d-standard-16}   # machine family per invocation: per-family CPU quotas differ
SPOTFLAGS=""; [ "${SPOT:-0}" = "1" ] && SPOTFLAGS="--provisioning-model=SPOT --instance-termination-action=STOP"
# NOADDR=1: no external IP (needs Cloud NAT for outbound); ssh/scp go through IAP.
ADDRFLAGS=""; IAP=""; [ "${NOADDR:-0}" = "1" ] && { ADDRFLAGS="--no-address"; IAP="--tunnel-through-iap"; }
KIT=$(cd "$(dirname "$0")" && pwd)
for P in "$@"; do
  VM=saw-p$P; DISK=a26-d$P
  gcloud compute disks describe $DISK --zone $ZONE >/dev/null 2>&1 || gcloud compute disks create $DISK --zone $ZONE --type pd-balanced --size 1200GB --quiet
  gcloud compute instances describe $VM --zone $ZONE >/dev/null 2>&1 || gcloud compute instances create $VM --zone $ZONE --machine-type $MT $SPOTFLAGS $ADDRFLAGS \
    --disk name=$DISK,device-name=scratch,mode=rw --image-family debian-12 --image-project debian-cloud --boot-disk-size 20GB \
    --metadata pass-range="$P $P" --metadata-from-file startup-script=$KIT/startup-a26.sh --quiet
  (
    n=0; until gcloud compute ssh $VM --zone $ZONE $IAP --ssh-flag="-o ConnectTimeout=20" --command true >/dev/null 2>&1 || [ $n -ge 30 ]; do sleep 10; n=$((n+1)); done
    gcloud compute scp --zone $ZONE $IAP ~/.ssh/saw_deploy $KIT/setup.sh $VM:~ >/dev/null 2>&1
    gcloud compute ssh $VM --zone $ZONE $IAP --command "mkdir -p ~/.ssh && mv ~/saw_deploy ~/.ssh/ && sudo chown \$USER /mnt/scratch && bash ~/setup.sh 2>&1 | tail -1 && tmux new-session -d -s campaign \"bash ~/certified-saw-grid/deploy/run_a26.sh $P $P 2>&1 | tee -a ~/campaign.log\" && echo \"$VM: pass $P launched\"" 2>&1 | tail -1
  ) &
done
wait
echo "fleet launch finished"
