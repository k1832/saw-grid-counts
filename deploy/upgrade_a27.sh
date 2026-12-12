#!/usr/bin/env bash
# Upgrade a running a(27) VM to the engine at origin/main and relaunch its
# driver through the startup script (reboot), optionally restarting its pass
# from scratch under a new bucket split.
#   upgrade_a27.sh VM            keep scratch: the driver resumes from its checkpoint
#   upgrade_a27.sh VM --restart SPLIT
#                                wipe /mnt/scratch/a27-p* and set metadata split=SPLIT
# The build happens on the VM from the pulled commit, so the manifest's code=
# line names a commit that exists on origin.
set -euo pipefail
ZONE=europe-west4-a; IAP="--tunnel-through-iap"
VM=$1; MODE=${2:-}; SPLIT=${3:-}
SSH="gcloud compute ssh $VM --zone $ZONE $IAP --ssh-flag=-oConnectTimeout=30 --command"
KIT=$(cd "$(dirname "$0")" && pwd)
# The VM carries the startup script it was created with; push the current one
# so metadata additions (split) take effect on the reset below.
gcloud compute instances add-metadata "$VM" --zone $ZONE --metadata-from-file startup-script="$KIT/startup-a26.sh" --quiet
if [ "$MODE" = --restart ]; then
  [ -n "$SPLIT" ] || { echo "--restart needs SPLIT"; exit 1; }
  gcloud compute instances add-metadata "$VM" --zone $ZONE --metadata split="$SPLIT" --quiet
fi
# The VM pulls with the read-only deploy key setup.sh installed; fail loudly
# if the pull or the build does not happen, before anything is wiped or reset.
# Build BEFORE stopping the driver (a failed build then costs nothing), with
# pipefail so cargo's exit status is not masked, and prove the new binary is
# the one on disk by looking for a flag string only the new code has
# (m2run has no --help; it would parse it as N and panic). `git
# checkout -- .` first: a hard reset once left zero-length files behind.
BUILD=$($SSH 'set -eo pipefail; export PATH=$HOME/.cargo/bin:$PATH
  export GIT_SSH_COMMAND="ssh -i ~/.ssh/saw_deploy -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new"
  cd ~/certified-saw-grid && git checkout -q -- . && git pull -q --ff-only && cd engine-rs && cargo build --release --bin m2run --bin m3verify --bin rnscheck 2>&1 | tail -3
  grep -q -a -- "--io-threads" ./target/release/m2run
  sync
  echo "built $(git -C ~/certified-saw-grid rev-parse --short HEAD)"' 2>&1) || true
echo "$BUILD" | grep -v "NumPy\|please see\|^WARNING: *$\|^$"
# (captured rather than tee'd to /dev/stderr: under systemd-run there is no stderr device)
grep -q "^built " <<<"$BUILD" || { echo "$VM: pull/build FAILED, not touching it"; exit 1; }
$SSH 'tmux kill-session -t campaign 2>/dev/null || true; pkill -x m2run 2>/dev/null || true; sleep 5; ! pgrep -x m2run >/dev/null' || { echo "$VM: driver still running"; exit 1; }
if [ "$MODE" = --restart ]; then
  $SSH 'rm -rf /mnt/scratch/a27-p*; [ -d ~/a27-artifacts ] && mv ~/a27-artifacts ~/a27-artifacts.aborted-$(date -u +%s); mv ~/campaign.log ~/campaign.log.aborted-$(date -u +%s) 2>/dev/null; sync; true'
fi
# Relaunch the driver exactly as the startup script would, without a reboot:
# a hard reset here once threw away the files the build had just written.
$SSH 'M=http://metadata.google.internal/computeMetadata/v1/instance/attributes; H="Metadata-Flavor: Google"
  RANGE=$(curl -sf -H "$H" $M/pass-range); DRIVER=$(curl -sf -H "$H" $M/driver); SPLIT=$(curl -sf -H "$H" $M/split || true); IOT=$(curl -sf -H "$H" $M/io-threads || true)
  tmux new-session -d -s campaign "${SPLIT:+SPLIT=$SPLIT }${IOT:+IO_THREADS=$IOT }bash ~/certified-saw-grid/deploy/$DRIVER $RANGE 2>&1 | tee -a ~/campaign.log"
  sleep 3; tmux has-session -t campaign && echo "relaunched driver=$DRIVER range=$RANGE split=${SPLIT:-default} io-threads=${IOT:-default}"' || { echo "$VM: relaunch FAILED"; exit 1; }
