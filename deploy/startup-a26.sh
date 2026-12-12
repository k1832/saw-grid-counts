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
  # Persistent disks have ~5 ms latency and the default 128 KB read-ahead
  # window, so a buffered sequential read proceeds one 128 KB request per
  # round trip (~25 MB/s measured on pd-standard AND pd-balanced). A 16 MB
  # window lets the same reads stream at the disk's throughput cap. The
  # window is copied into each file at open(), so this must precede the driver.
  echo 16384 > "/sys/block/$(basename "$(readlink -f "$DEV")")/queue/read_ahead_kb"
fi
U=k1832
if id "$U" >/dev/null 2>&1 && [ -x "/home/$U/certified-saw-grid/deploy/run_a26.sh" ]; then
  chown "$U" /mnt/scratch
  # Pass range from instance metadata (attribute pass-range, e.g. "3 3"); default all.
  RANGE=$(curl -sf -H "Metadata-Flavor: Google" "http://metadata.google.internal/computeMetadata/v1/instance/attributes/pass-range" 2>/dev/null || echo "0 9")
  # Which campaign driver (run_a26.sh, run_a27.sh, ...) also comes from metadata.
  DRIVER=$(curl -sf -H "Metadata-Flavor: Google" "http://metadata.google.internal/computeMetadata/v1/instance/attributes/driver" 2>/dev/null || echo "run_a26.sh")
  # Bucket split for the driver (run_a27.sh reads SPLIT). Per VM because a
  # resumed pass must keep the split it was started with.
  SPLIT=$(curl -sf -H "Metadata-Flavor: Google" "http://metadata.google.internal/computeMetadata/v1/instance/attributes/split" 2>/dev/null || echo "")
  # Concurrent span reads per unit (m2run --io-threads); network SSD needs ~64 outstanding.
  IOT=$(curl -sf -H "Metadata-Flavor: Google" "http://metadata.google.internal/computeMetadata/v1/instance/attributes/io-threads" 2>/dev/null || echo "")
  sudo -u "$U" bash -lc "tmux has-session -t campaign 2>/dev/null || tmux new-session -d -s campaign \"${SPLIT:+SPLIT=$SPLIT }${IOT:+IO_THREADS=$IOT }bash ~/certified-saw-grid/deploy/$DRIVER $RANGE 2>&1 | tee -a ~/campaign.log\""
fi
