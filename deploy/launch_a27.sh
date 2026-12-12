#!/usr/bin/env bash
# a(27) fleet: spot c3d-standard-16 VMs with 2.6 TB pd-standard scratch, one
# pass RANGE each. Usage: launch_a27.sh INDEX "START END"   (idempotent)
set -uo pipefail
ZONE=europe-west4-a; KIT=$(cd "$(dirname "$0")" && pwd)
# C3D does not accept pd-standard: pair HDD scratch with c2d, SSD scratch with c3d.
MT=${MT:-c2d-standard-16}; DISK_TYPE=${DISK_TYPE:-pd-standard}
# No public IP (address quota is 8/region): outbound via Cloud NAT, ssh/scp via IAP.
IAP="--tunnel-through-iap"
I=$1; RANGE=$2; VM=saw-q$I; DISK=a27-d$I
gcloud compute disks describe $DISK --zone $ZONE >/dev/null 2>&1 || gcloud compute disks create $DISK --zone $ZONE --type $DISK_TYPE --size 2600GB --quiet
gcloud compute instances describe $VM --zone $ZONE >/dev/null 2>&1 || gcloud compute instances create $VM --zone $ZONE --machine-type $MT \
  --provisioning-model=SPOT --instance-termination-action=STOP --no-address \
  --disk name=$DISK,device-name=scratch,mode=rw --image-family debian-12 --image-project debian-cloud --boot-disk-size 20GB \
  --metadata pass-range="$RANGE",driver=run_a27.sh,split="${SPLIT:-13}" --metadata-from-file startup-script=$KIT/startup-a26.sh --quiet || exit 1
n=0; until gcloud compute ssh $VM --zone $ZONE $IAP --ssh-flag="-o ConnectTimeout=20" --command true >/dev/null 2>&1 || [ $n -ge 30 ]; do sleep 10; n=$((n+1)); done
gcloud compute scp --zone $ZONE $IAP ~/.ssh/saw_deploy $KIT/setup.sh $VM:~ >/dev/null 2>&1
gcloud compute ssh $VM --zone $ZONE $IAP --command "mkdir -p ~/.ssh && mv -f ~/saw_deploy ~/.ssh/ 2>/dev/null; sudo chown \$USER /mnt/scratch && bash ~/setup.sh 2>&1 | tail -1 && (tmux has-session -t campaign 2>/dev/null || tmux new-session -d -s campaign \"bash ~/certified-saw-grid/deploy/run_a27.sh $RANGE 2>&1 | tee -a ~/campaign.log\") && echo \"$VM: a(27) passes $RANGE launched\"" 2>&1 | tail -1
