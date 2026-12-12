#!/usr/bin/env bash
# Bare-metal (Hetzner) setup: RAID0 the two NVMe drives at /mnt/scratch,
# install toolchain, clone read-only via ~/.ssh/saw_deploy, build, test gate.
# Run as root on a fresh Debian/Ubuntu image; creates the unprivileged user.
set -euo pipefail
U=${CAMPAIGN_USER:-k1832}
id "$U" >/dev/null 2>&1 || { useradd -m -s /bin/bash "$U"; echo "$U ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/$U; }
apt-get update -qq && apt-get install -y -qq build-essential git curl python3 mdadm tmux
# Scratch: every NVMe namespace that is not the root disk.
if ! mountpoint -q /mnt/scratch; then
  ROOTDEV=$(findmnt -n -o SOURCE / | sed -E 's/p?[0-9]+$//; s#/dev/##')
  DEVS=$(ls /dev/nvme?n1 | grep -v "$ROOTDEV" || true)
  N=$(echo "$DEVS" | grep -c . || true)
  [ "$N" -ge 1 ] || { echo "no spare NVMe found" >&2; exit 1; }
  if [ "$N" -ge 2 ]; then mdadm --create /dev/md0 --level=0 --raid-devices="$N" $DEVS --run; TARGET=/dev/md0; else TARGET=$DEVS; fi
  mkfs.ext4 -F -E lazy_itable_init=0,lazy_journal_init=0 "$TARGET"
  mkdir -p /mnt/scratch && mount -o discard,noatime "$TARGET" /mnt/scratch
fi
chown "$U" /mnt/scratch
sudo -u "$U" bash -lc '
  set -e
  command -v cargo >/dev/null || curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y -q
  source ~/.cargo/env
  chmod 600 ~/.ssh/saw_deploy
  export GIT_SSH_COMMAND="ssh -i ~/.ssh/saw_deploy -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new"
  [ -d ~/certified-saw-grid ] || git clone git@github.com:k1832/certified-saw-grid.git ~/certified-saw-grid
  cd ~/certified-saw-grid/engine-rs && cargo build --release --bins && cargo test --release 2>&1 | tail -3
'
echo "SETUP OK: $(nproc) cpus, $(free -g | awk '/Mem/ {print $2}') GB RAM, scratch: $(df -h /mnt/scratch | tail -1)"
