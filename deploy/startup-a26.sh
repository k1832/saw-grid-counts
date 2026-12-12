#!/bin/bash
# GCP startup-script: runs as root on EVERY boot (incl. restart after a
# spot preemption). Mounts the persistent scratch disk and, if the
# campaign user is already deployed, relaunches the campaign driver in
# tmux (the driver skips attested passes and resumes the current one).
set -u
DEV=/dev/disk/by-id/google-scratch
if [ -e "$DEV" ]; then
  blkid "$DEV" >/dev/null 2>&1 || mkfs.ext4 -F "$DEV"
  mkdir -p /mnt/scratch
  mountpoint -q /mnt/scratch || mount -o discard,noatime "$DEV" /mnt/scratch
fi
U=k1832
if id "$U" >/dev/null 2>&1 && [ -x "/home/$U/certified-saw-grid/deploy/run_a26.sh" ]; then
  chown "$U" /mnt/scratch
  sudo -u "$U" bash -lc 'tmux has-session -t campaign 2>/dev/null || tmux new-session -d -s campaign "bash ~/certified-saw-grid/deploy/run_a26.sh 2>&1 | tee -a ~/campaign.log"'
fi
