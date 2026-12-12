#!/usr/bin/env bash
# Bare-metal setup for a rented box (Hetzner Server Auction, Ubuntu 24.04 or
# Debian 12). Stripes the spare drives into /mnt/scratch, builds the engine,
# and installs the campaign as a systemd unit so a reboot relaunches it: the
# driver skips attested passes and m2run resumes the current one.
#
# BEFORE THE FIRST RUN push the read-only GitHub deploy key (never committed)
# and this kit, from your workstation:
#     scp ~/.ssh/saw_deploy root@BOX:/root/saw_deploy
#     scp deploy/setup-hetzner.sh deploy/saw-campaign.service root@BOX:/root/
# Then, as root on the box:
#     bash /root/setup-hetzner.sh --yes                 # auto-pick spare drives
#     SCRATCH_DEVS="/dev/sda /dev/sdb" bash /root/setup-hetzner.sh
#     DRIVER=run_a27.sh PASS_RANGE="0 4" bash /root/setup-hetzner.sh --yes
#
# Every step is idempotent and re-runnable. The script formats NOTHING unless
# there is no md array and no scratch filesystem to reuse AND every chosen
# drive is free of partitions and of any blkid/wipefs signature; without --yes
# (or an explicit SCRATCH_DEVS) it prints the drives it would wipe and stops.
#
# Env knobs, all optional:
#   CAMPAIGN_USER  unprivileged user to create and run as       (k1832)
#   SCRATCH_DEVS   whole disks to stripe, space separated       (auto-discovered)
#   DRIVER         deploy/<driver> the unit launches            (run_ham28.sh)
#   PASS_RANGE     pass range handed to the driver              ("0 7")
#   SPLIT RAM_CAP IO_THREADS  driver knobs                      (13, 20G, 16)
#   READ_AHEAD_KB  scratch read-ahead window, KB                (16384)
#   DEPLOY_KEY     where the scp'd key landed                   (/root/saw_deploy)
set -euo pipefail

U=${CAMPAIGN_USER:-k1832}
MNT=/mnt/scratch
FSTAB=${FSTAB:-/etc/fstab}   # overridden by the dry-run in deploy/HETZNER.md
DEPLOY_KEY=${DEPLOY_KEY:-/root/saw_deploy}
REPO_URL=${REPO_URL:-git@github.com:k1832/certified-saw-grid.git}
DRIVER=${DRIVER:-run_ham28.sh}
PASS_RANGE=${PASS_RANGE:-0 7}
SPLIT=${SPLIT:-13}
RAM_CAP=${RAM_CAP:-20G}
IO_THREADS=${IO_THREADS:-16}
READ_AHEAD_KB=${READ_AHEAD_KB:-16384}
SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ASSUME_YES=0
INITRAMFS_STALE=0
SCRATCH_TARGET=
SCRATCH_UUID=
BUSY=
DEVS=()

die() { echo "setup-hetzner: $*" >&2; exit 1; }
say() { echo "== $*"; }
devpath() { case "$1" in /*) echo "$1";; *) echo "/dev/$1";; esac; }

# --------------------------------------------------------------------------
# Disk discovery.
# --------------------------------------------------------------------------

# Whole disks that are already in use: the root filesystem's stack plus anything
# with a mounted partition (lsblk prints [SWAP] as the mountpoint of an active
# swap area, so swap counts as mounted). lsblk --inverse walks a stacked device
# (md, LVM) down to the physical disks underneath it, which is what makes this
# correct on the usual Hetzner install: root on an md RAID1 over both NVMes.
busy_disks() {
  local leaf
  { findmnt -n -o SOURCE / | sed 's/\[.*\]$//'
    lsblk -rno NAME,MOUNTPOINT | awk 'NF > 1 {print $1}'
  } | while read -r leaf; do
        lsblk -rnso NAME,TYPE "$(devpath "$leaf")" 2>/dev/null | awk '$2 == "disk" {print $1}' || true
      done | sort -u
}

refresh_busy() { BUSY=$(busy_disks); }
is_busy() { grep -qxF -- "$1" <<<"$BUSY"; }

# Whole disks nothing is using: the RAID0 candidates. NVMe and SATA alike, so a
# box with 2x8 TB HDD next to its NVMe root pair works.
discover_scratch_devs() {
  local d
  refresh_busy
  for d in $(lsblk -rdno NAME,TYPE | awk '$2 == "disk" {print $1}'); do
    if ! is_busy "$d"; then echo "/dev/$d"; fi
  done
}

# The arrays the kernel has assembled. Read from /proc/mdstat rather than
# globbed out of /dev so it sees an array whatever name it came back under;
# MDSTAT is pointed at a fixture by the dry-run harness in deploy/HETZNER.md.
md_devices() { awk '/^md/ {print "/dev/" $1}' "${MDSTAT:-/proc/mdstat}" 2>/dev/null || true; }

# The device that already carries a scratch filesystem, if any: an md array (or
# a lone spare disk) with an ext4 signature, sitting only on disks nothing else
# uses. Finding one is what keeps a re-run from mkfs'ing over a live campaign,
# and it is the reboot case too -- an array can come back as /dev/md127.
find_existing_scratch() {
  local dev under d cands
  refresh_busy
  for dev in $(md_devices); do
    [ "$(blkid -s TYPE -o value "$dev" 2>/dev/null || true)" = ext4 ] || continue
    under=$(lsblk -rnso NAME,TYPE "$dev" 2>/dev/null | awk '$2 == "disk" {print $1}' || true)
    [ -n "$under" ] || continue
    for d in $under; do
      if is_busy "$d"; then continue 2; fi
    done
    echo "$dev"
    return 0
  done
  # No array. A single spare that already holds ext4 is reused as-is; with more
  # than one spare the situation is ambiguous, so the signature gate in
  # create_scratch refuses and asks the operator instead.
  cands=$(discover_scratch_devs)
  if [ "$(grep -c . <<<"$cands" || true)" = 1 ] && [ -n "$cands" ]; then
    if [ "$(blkid -s TYPE -o value "$cands" 2>/dev/null || true)" = ext4 ]; then
      echo "$cands"
      return 0
    fi
  fi
  return 1
}

# Pick the drives to stripe: explicit list wins, and either way nothing that is
# in use can be chosen.
choose_devs() {
  local d
  if [ -n "${SCRATCH_DEVS:-}" ]; then
    read -r -a DEVS <<<"$SCRATCH_DEVS"
    refresh_busy
    for d in "${DEVS[@]}"; do
      [ -b "$d" ] || die "$d is not a block device"
      [ "$(lsblk -dnro TYPE "$d" 2>/dev/null || true)" = disk ] || die "$d is not a whole disk"
      if is_busy "$(basename "$d")"; then die "$d holds the root filesystem or a mounted partition"; fi
    done
  else
    mapfile -t DEVS < <(discover_scratch_devs)
    [ ${#DEVS[@]} -ge 1 ] || die "no spare drive found. Check lsblk and name them: SCRATCH_DEVS=\"/dev/sda /dev/sdb\" bash $0"
    [ ${#DEVS[@]} -le 4 ] || die "found ${#DEVS[@]} spare drives (${DEVS[*]}); this script stripes at most 4 automatically. Name the ones you want with SCRATCH_DEVS=..."
  fi
}

# Destructive path. Only reached when there is no array and no filesystem to
# reuse; it still refuses any drive that carries a partition or a signature.
create_scratch() {
  local d n sigs parts
  choose_devs
  n=${#DEVS[@]}
  say "scratch: ${n} candidate drive(s): ${DEVS[*]}"
  lsblk -dno NAME,SIZE,MODEL "${DEVS[@]}" || true
  if [ "$ASSUME_YES" != 1 ] && [ -z "${SCRATCH_DEVS:-}" ]; then
    die "the drives above would be WIPED and striped into $MNT.
Re-run with --yes, or name them yourself: SCRATCH_DEVS=\"${DEVS[*]}\" bash $0"
  fi
  for d in "${DEVS[@]}"; do
    sigs=$(wipefs -n -i -O TYPE "$d" 2>/dev/null | tr '\n' ' ' || true)
    sigs="$sigs$(blkid -p -s TYPE -o value "$d" 2>/dev/null || true)"
    parts=$(lsblk -rno NAME "$d" 2>/dev/null | tail -n +2 | tr '\n' ' ' || true)
    [ -z "${sigs// /}" ] || die "$d already carries data (signature: ${sigs}). Refusing to format.
If it really is scratch: wipefs -a $d, then re-run."
    [ -z "${parts// /}" ] || die "$d already carries partitions (${parts}). Refusing to format."
  done
  if [ "$n" -ge 2 ]; then
    say "scratch: mdadm --create RAID0 over $n drives"
    # Created by name, not as /dev/md0: the box's root array often owns the low
    # numbers already, and the ARRAY line below plus the UUID in fstab make the
    # device number irrelevant anyway.
    mdadm --create /dev/md/scratch --name=scratch --level=0 --raid-devices="$n" "${DEVS[@]}" --run
    udevadm settle || true
    SCRATCH_TARGET=$(readlink -f /dev/md/scratch || true)
    [ -b "$SCRATCH_TARGET" ] || die "mdadm reported success but /dev/md/scratch is not a block device"
  else
    SCRATCH_TARGET=${DEVS[0]}
  fi
  # -F is safe here and only here: every candidate was just proven signature-free.
  say "scratch: mkfs.ext4 $SCRATCH_TARGET (minutes on a multi-TB array)"
  mkfs.ext4 -F -E lazy_itable_init=0,lazy_journal_init=0 "$SCRATCH_TARGET"
}

# Without an ARRAY line in mdadm.conf and in the initramfs, the array can come
# back under a different name after a reboot and a re-run of this script would
# see "no array". The fstab entry is by UUID, so the mount itself survives
# either way.
persist_mdadm_conf() {
  local conf=${MDADM_CONF:-} line uuid scan
  if [ -z "$conf" ]; then
    conf=/etc/mdadm/mdadm.conf
    [ -d /etc/mdadm ] || conf=/etc/mdadm.conf
  fi
  touch "$conf"
  scan=$(mdadm --detail --scan 2>/dev/null || true)
  # Silence here would mean the array is not recorded anywhere and would not
  # come back after a reboot, which is the whole point of this function.
  [ -n "$scan" ] || die "mdadm --detail --scan printed nothing: the array would not survive a reboot"
  while read -r line; do
    [ -n "$line" ] || continue
    uuid=$(grep -oE 'UUID=[^ ]+' <<<"$line" || true)
    if [ -n "$uuid" ] && grep -qF "$uuid" "$conf"; then continue; fi
    echo "$line" >> "$conf"
    INITRAMFS_STALE=1
  done <<<"$scan"
  if [ "$INITRAMFS_STALE" = 1 ]; then
    say "mdadm.conf updated ($conf), refreshing the initramfs"
    if command -v update-initramfs >/dev/null; then update-initramfs -u; fi
  fi
}

# nofail: a dead scratch drive must never cost the box its boot. noatime: the
# campaign writes hundreds of TB and reads nothing back for its atime.
ensure_fstab() {
  local uuid=$1 line
  line="UUID=$uuid $MNT ext4 defaults,noatime,nofail,x-systemd.device-timeout=30 0 2"
  if grep -qxF "$line" "$FSTAB"; then
    say "fstab: entry already present"
    return 0
  fi
  [ -f "$FSTAB.saw.bak" ] || cp "$FSTAB" "$FSTAB.saw.bak"
  # Drop any earlier entry for this mountpoint (the UUID changes when the array
  # is recreated) and append the current one. Comments are kept as they are.
  awk -v m="$MNT" '$0 ~ /^[[:space:]]*#/ || $2 != m' "$FSTAB" > "$FSTAB.saw.new"
  { cat "$FSTAB.saw.new"; echo "$line"; } > "$FSTAB"
  rm -f "$FSTAB.saw.new"
  say "fstab: $line"
  systemctl daemon-reload
}

setup_scratch() {
  mkdir -p "$MNT"
  if mountpoint -q "$MNT"; then
    SCRATCH_TARGET=$(findmnt -no SOURCE "$MNT")
    say "scratch: already mounted from $SCRATCH_TARGET"
  else
    # An array from an earlier boot can exist without being started; assembling
    # first is what puts create_scratch out of reach.
    mdadm --assemble --scan >/dev/null 2>&1 || true
    SCRATCH_TARGET=$(find_existing_scratch || true)
    if [ -n "$SCRATCH_TARGET" ]; then
      say "scratch: reusing the existing filesystem on $SCRATCH_TARGET (no mkfs)"
    else
      create_scratch
    fi
  fi
  case "$SCRATCH_TARGET" in /dev/md*) persist_mdadm_conf ;; esac
  local uuid
  uuid=$(blkid -c /dev/null -s UUID -o value "$SCRATCH_TARGET" 2>/dev/null || true)
  [ -n "$uuid" ] || die "no filesystem UUID on $SCRATCH_TARGET"
  ensure_fstab "$uuid"
  if ! mountpoint -q "$MNT"; then
    mount "$MNT"   # no options given on purpose: this proves the fstab line works
    mountpoint -q "$MNT" || die "mount $MNT failed"
  fi
  chown "$U" "$MNT"
  SCRATCH_UUID=$uuid
}

# 16 MB read-ahead on the array and on each member drive. At the 128 KB default
# a buffered sequential read issues one window per device round trip -- 25 MB/s
# measured on the GCP fleet, and the md driver also resets the window when it
# starts an array. The window is copied into each struct file at open(), so it
# has to be right BEFORE the driver opens an array file: hence both a udev rule
# (boot) and the unit's ExecStartPre (driver start).
install_readahead() {
  local member_uuid= member
  # From the array, not from DEVS: on a reused array DEVS is empty. Every member
  # of an md array carries the array UUID, so one member is enough for the rule.
  member=$(lsblk -rnso NAME,TYPE "$SCRATCH_TARGET" 2>/dev/null | awk '$2 == "disk" {print $1; exit}' || true)
  if [ "${SCRATCH_TARGET#/dev/md}" != "$SCRATCH_TARGET" ] && [ -n "$member" ]; then
    member_uuid=$(blkid -c /dev/null -s UUID -o value "/dev/$member" 2>/dev/null || true)
  fi
  cat > /etc/saw-readahead.sh <<EOF
#!/bin/bash
# Generated by deploy/setup-hetzner.sh; edits here are overwritten.
# Sets the read-ahead window on $MNT's array and its member drives. See the
# unit's ExecStartPre: the window is captured per open file, so it must be set
# before the campaign driver starts.
set -u
KB=\${READ_AHEAD_KB:-$READ_AHEAD_KB}
src=\$(findmnt -no SOURCE $MNT 2>/dev/null || true)
[ -n "\$src" ] || exit 0
for k in \$(lsblk -rnso KNAME "\$src" 2>/dev/null); do
  q=\${SYSBLOCK:-/sys/block}/\$k/queue/read_ahead_kb
  if [ -w "\$q" ]; then echo "\$KB" > "\$q"; fi
done
exit 0
EOF
  chmod 755 /etc/saw-readahead.sh
  mkdir -p /etc/udev/rules.d
  {
    echo "# Generated by deploy/setup-hetzner.sh. Read-ahead for $MNT only: the"
    echo "# root array keeps the default. See /etc/saw-readahead.sh for why."
    echo "ACTION==\"add|change\", SUBSYSTEM==\"block\", ENV{ID_FS_UUID}==\"$SCRATCH_UUID\", ATTR{queue/read_ahead_kb}=\"$READ_AHEAD_KB\""
    if [ -n "$member_uuid" ]; then
      echo "ACTION==\"add|change\", SUBSYSTEM==\"block\", ENV{ID_FS_TYPE}==\"linux_raid_member\", ENV{ID_FS_UUID}==\"$member_uuid\", ATTR{queue/read_ahead_kb}=\"$READ_AHEAD_KB\""
    fi
  } > /etc/udev/rules.d/99-saw-readahead.rules
  udevadm control --reload-rules || true
  bash /etc/saw-readahead.sh
}

install_deploy_key() {
  local dst="$UHOME/.ssh/saw_deploy"
  if [ ! -f "$dst" ]; then
    [ -f "$DEPLOY_KEY" ] || die "no deploy key at $DEPLOY_KEY or $dst.
From your workstation:  scp ~/.ssh/saw_deploy root@<this box>:$DEPLOY_KEY"
    install -d -m 700 -o "$U" "$UHOME/.ssh"
    install -m 600 -o "$U" "$DEPLOY_KEY" "$dst"
  fi
  chown "$U" "$dst"
  chmod 600 "$dst"
}

# The gate (CLAUDE.md sec 8): a red suite stops the deploy before the campaign
# unit is installed. `set -eo pipefail` inside is what makes the tail honest --
# without it the pipeline's status is tail's and a failed suite deploys.
build_and_test() {
  sudo -u "$U" bash -lc '
    set -eo pipefail
    command -v cargo >/dev/null || curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y -q
    source "$HOME/.cargo/env"
    export GIT_SSH_COMMAND="ssh -i ~/.ssh/saw_deploy -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new"
    [ -d ~/certified-saw-grid ] || git clone '"$REPO_URL"' ~/certified-saw-grid
    cd ~/certified-saw-grid/engine-rs
    cargo build --release --bins
    for b in m2run m3verify rnscheck; do
      [ -x "target/release/$b" ] || { echo "missing binary: $b"; exit 1; }
    done
    cargo test --release 2>&1 | tee ~/cargo-test.log | tail -5
  ' || die "build or test gate FAILED (full output in $UHOME/cargo-test.log); campaign unit NOT installed"
}

# No metadata server on bare metal: the driver's knobs live in a file the unit
# reads. Kept if it already exists -- a resumed pass must keep the SPLIT it
# started with.
write_driver_env() {
  if [ -e /etc/saw-driver.env ]; then
    say "unit env: keeping the existing /etc/saw-driver.env"
    sed 's/^/   /' /etc/saw-driver.env
    return 0
  fi
  cat > /etc/saw-driver.env <<EOF
# Read by saw-campaign.service. A resumed pass MUST keep the SPLIT it was
# started with. After editing: systemctl restart saw-campaign
DRIVER="$DRIVER"
PASS_RANGE="$PASS_RANGE"
SPLIT="$SPLIT"
RAM_CAP="$RAM_CAP"
IO_THREADS="$IO_THREADS"
READ_AHEAD_KB="$READ_AHEAD_KB"
EOF
  chmod 644 /etc/saw-driver.env
  say "unit env: /etc/saw-driver.env written (DRIVER=$DRIVER PASS_RANGE=\"$PASS_RANGE\" SPLIT=$SPLIT RAM_CAP=$RAM_CAP IO_THREADS=$IO_THREADS)"
}

install_unit() {
  local src env_driver
  env_driver=$(awk -F'"' '/^DRIVER=/ {print $2}' /etc/saw-driver.env)
  [ -x "$UHOME/certified-saw-grid/deploy/$env_driver" ] || die "driver $env_driver is not in the clone; fix DRIVER in /etc/saw-driver.env"
  src=$UHOME/certified-saw-grid/deploy/saw-campaign.service
  [ -f "$src" ] || src=$SELF_DIR/saw-campaign.service
  [ -f "$src" ] || die "saw-campaign.service not found in the clone or next to this script"
  sed "s/^User=.*/User=$U/" "$src" > /etc/systemd/system/saw-campaign.service
  systemctl daemon-reload
  systemctl enable --now saw-campaign.service
}

summary() {
  say "SETUP OK"
  echo "   host:    $(nproc) cpus, $(free -g | awk '/Mem/ {print $2}') GB RAM"
  echo "   scratch: $(df -h "$MNT" | tail -1)"
  echo "   fstab:   $(findmnt -no SOURCE,OPTIONS --fstab "$MNT")"
  grep -E '^md' /proc/mdstat || echo "   mdstat:  no md array (single-drive scratch)"
  for k in $(lsblk -rnso KNAME "$SCRATCH_TARGET" 2>/dev/null); do
    if [ -r "/sys/block/$k/queue/read_ahead_kb" ]; then
      echo "   read_ahead_kb $k: $(cat "/sys/block/$k/queue/read_ahead_kb")"
    fi
  done
  echo "   unit:    saw-campaign $(systemctl is-enabled saw-campaign.service 2>&1), $(systemctl is-active saw-campaign.service 2>&1)"
  echo "   watch:   sudo -u $U tmux attach -t campaign   |   tail -f $UHOME/campaign.log"
}

# --------------------------------------------------------------------------
# Everything above is definitions; sourcing the script stops here, which is how
# the dry-run in deploy/HETZNER.md exercises the disk discovery against a fake
# /dev listing.
# --------------------------------------------------------------------------
[ "${BASH_SOURCE[0]}" = "$0" ] || return 0

for a in "$@"; do
  case "$a" in
    --yes|-y) ASSUME_YES=1 ;;
    *) die "unknown argument: $a (only --yes)" ;;
  esac
done

[ "$(id -u)" = 0 ] || die "run as root"
[ -f "$DEPLOY_KEY" ] || [ -f "/home/$U/.ssh/saw_deploy" ] || die "no deploy key.
From your workstation:  scp ~/.ssh/saw_deploy root@<this box>:$DEPLOY_KEY
(the read-only GitHub key; it is never committed). Then re-run."

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
# mdadm's postinst asks a debconf question about the root array; noninteractive
# above keeps that from hanging an unattended run.
apt-get install -y -qq build-essential git curl python3 mdadm tmux

id "$U" >/dev/null 2>&1 || {
  useradd -m -s /bin/bash "$U"
  echo "$U ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/"$U"
  chmod 440 /etc/sudoers.d/"$U"
}
UHOME=$(getent passwd "$U" | cut -d: -f6)
[ -d "$UHOME" ] || die "no home directory for $U"

install_deploy_key
setup_scratch
install_readahead
build_and_test
write_driver_env
install_unit
summary
