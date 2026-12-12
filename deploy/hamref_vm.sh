#!/usr/bin/env bash
# One high-memory VM for the second-implementation check of a Hamiltonian
# count that does not fit the desktop (hamref corner w=23 needs ~90 GB).
#   hamref_vm.sh VARIANT W "SCHED0 SCHED1 ..."     e.g. hamref_vm.sh corner 23 "0 1"
# Creates saw-hamref (n2d-highmem-16, 128 GB, on-demand, no scratch disk),
# builds hamref from origin/main with the deploy key, runs the schedule
# primes one after another in tmux, appending to ~/hamref.txt. Harvest with
#   gcloud compute scp saw-hamref:~/hamref.txt ... ; then delete the VM.
set -euo pipefail
ZONE=europe-west4-a; VM=saw-hamref; MT=${MT:-n2d-highmem-16}
V=$1; W=$2; SCHED=$3
gcloud compute instances describe $VM --zone $ZONE >/dev/null 2>&1 || \
gcloud compute instances create $VM --zone $ZONE --machine-type $MT \
  --image-family=ubuntu-2404-lts-amd64 --image-project=ubuntu-os-cloud \
  --boot-disk-size 30GB --no-address --quiet
n=0; until gcloud compute ssh $VM --zone $ZONE --tunnel-through-iap --ssh-flag="-o ConnectTimeout=20" --command true >/dev/null 2>&1 || [ $n -ge 30 ]; do sleep 10; n=$((n+1)); done
gcloud compute scp --zone $ZONE --tunnel-through-iap ~/.ssh/saw_deploy $VM:~/.ssh/saw_deploy
gcloud compute ssh $VM --zone $ZONE --tunnel-through-iap --command "set -e
  chmod 600 ~/.ssh/saw_deploy
  sudo apt-get -qq update && sudo apt-get -qq install -y build-essential git tmux >/dev/null
  [ -x ~/.cargo/bin/cargo ] || curl -sSf https://sh.rustup.rs | sh -s -- -y -q
  export PATH=\$HOME/.cargo/bin:\$PATH
  export GIT_SSH_COMMAND='ssh -i ~/.ssh/saw_deploy -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new'
  [ -d ~/certified-saw-grid ] || git clone -q git@github.com:k1832/certified-saw-grid.git
  cd ~/certified-saw-grid && git pull -q --ff-only && cd engine-rs && cargo build --release --bin hamref 2>&1 | tail -1
  tmux new-session -d -s hamref \"for i in $SCHED; do echo \\\"# $V w=$W schedule \\\$i code=\\\$(git rev-parse --short HEAD) \\\$(date -u)\\\"; ./target/release/hamref $V $W --mod-schedule \\\$i; done >> ~/hamref.txt 2>&1; echo DONE >> ~/hamref.txt\"
  echo launched"
