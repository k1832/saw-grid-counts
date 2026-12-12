#!/usr/bin/env bash
# VM-side setup for the a(26) campaign. Debian 12. Run as the default user.
# Expects the read-only deploy key at ~/.ssh/saw_deploy (pushed via scp).
set -euo pipefail

sudo apt-get update -qq
sudo apt-get install -y -qq build-essential git curl python3 mdadm tmux

# Rust
if ! command -v cargo >/dev/null; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y -q
fi
source "$HOME/.cargo/env"

# RAID0 the local SSDs -> /mnt/scratch
if [ ! -d /mnt/scratch ]; then
  DEVS=$(ls /dev/disk/by-id/google-local-nvme-ssd-* 2>/dev/null || true)
  N=$(echo "$DEVS" | grep -c . || true)
  if [ "$N" -ge 2 ]; then
    sudo mdadm --create /dev/md0 --level=0 --raid-devices="$N" $DEVS
    sudo mkfs.ext4 -F -E lazy_itable_init=0,lazy_journal_init=0 /dev/md0
    sudo mkdir -p /mnt/scratch && sudo mount -o discard,noatime /dev/md0 /mnt/scratch
  elif [ "$N" -eq 1 ]; then
    sudo mkfs.ext4 -F $DEVS
    sudo mkdir -p /mnt/scratch && sudo mount -o discard,noatime $DEVS /mnt/scratch
  else
    echo "no local SSDs found; create a pd-balanced disk and mount it at /mnt/scratch" >&2
    exit 1
  fi
  sudo chown "$USER" /mnt/scratch
fi

# Clone read-only via deploy key and build
chmod 600 ~/.ssh/saw_deploy
export GIT_SSH_COMMAND="ssh -i ~/.ssh/saw_deploy -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new"
[ -d ~/certified-saw-grid ] || git clone git@github.com:k1832/certified-saw-grid.git ~/certified-saw-grid
cd ~/certified-saw-grid/engine-rs
cargo build --release --bins

# Sanity gate: the fast suite must be green before any campaign
cargo test --release 2>&1 | tail -20
echo "SETUP OK: $(nproc) cpus, scratch: $(df -h /mnt/scratch | tail -1)"
