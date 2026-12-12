# Hetzner box checklist

Bare-metal twin of `runbook-a26-gcp.md`, for a Server Auction box running a
campaign driver (`run_ham28.sh` by default, `run_a27.sh` with `DRIVER=`).
There is no metadata server here, so the driver's knobs live in
`/etc/saw-driver.env` and a systemd unit takes the place of the GCP
startup-script.

Box criteria (2026-09-11 sizing): A003763(14) wants >= 8 cores, >= 64 GB RAM,
>= 4.5 TB usable scratch; a(28) wants >= 16 Zen3+ cores, >= 128 GB and >= 8 TB.

## 1. From your workstation, once

```
scp ~/.ssh/saw_deploy root@BOX:/root/saw_deploy          # read-only GitHub key
scp deploy/setup-hetzner.sh deploy/saw-campaign.service root@BOX:/root/
```

The key is never in the repo; without it the script stops before touching
anything. The unit file is optional here (the script also takes it from the
clone), but copying it keeps the first run self-contained.

## 2. Run the setup, as root on the box

```
bash /root/setup-hetzner.sh                 # prints the drives it would wipe, stops
bash /root/setup-hetzner.sh --yes           # does it
SCRATCH_DEVS="/dev/sda /dev/sdb" bash /root/setup-hetzner.sh    # name them yourself
DRIVER=run_a27.sh PASS_RANGE="0 4" bash /root/setup-hetzner.sh --yes
```

In order it: installs packages, creates the campaign user, installs the deploy
key, builds `/mnt/scratch` (see below), sets the read-ahead window, clones and
builds the engine and runs the test suite as a gate, writes
`/etc/saw-driver.env`, then enables and starts `saw-campaign.service`.

Scratch is built from every whole disk nothing else is using: the root disk and
anything with a mounted partition (swap counts) are excluded, NVMe and SATA are
both eligible, 2-4 drives become a RAID0, a single drive is used as-is. The
array is created as `/dev/md/scratch`, recorded in `mdadm.conf` and the
initramfs, and mounted from `/etc/fstab` by UUID with `nofail,noatime`.

Re-running is safe. It formats nothing when an array or a scratch filesystem is
already there, and even on the create path it refuses any drive that carries a
partition or a signature. Expect the `mkfs.ext4` to take several minutes on a
multi-TB array; the test suite adds a few more.

## 3. Verify

```
cat /proc/mdstat                      # md/scratch active raid0, all members
df -h /mnt/scratch                    # the size you paid for
findmnt /mnt/scratch                  # SOURCE /dev/mdN, options include noatime
grep /mnt/scratch /etc/fstab          # by UUID, with nofail  -> survives reboot
cat /sys/block/mdN/queue/read_ahead_kb # 16384, and the same on each member
systemctl status saw-campaign         # active (exited); the tmux session is its child
sudo -iu k1832 tmux attach -t campaign # Ctrl-b d to detach
tail -f /home/k1832/campaign.log
```

Then do the reboot drill before you walk away: `reboot`, wait, and check
`df -h /mnt/scratch`, `systemctl status saw-campaign` and the log again. The
driver skips passes that already attested and `m2run --resume` picks the
current pass up from its last phase checkpoint.

## 4. Change the driver knobs

Edit `/etc/saw-driver.env` (DRIVER, PASS_RANGE, SPLIT, RAM_CAP, IO_THREADS),
then `systemctl restart saw-campaign`. Re-running the setup script keeps an
existing file, so your edits survive it.

SPLIT is the one you cannot change mid-pass: a resumed pass has to keep the
split it started with. To change it, let the pass finish or delete its
`/mnt/scratch/<campaign>-pN` directory first.

IO_THREADS: 16 on local NVMe, ~64 on a network volume, 4-8 on spinning disks
where concurrent spans cost seeks.

## 5. Harvest

Everything worth keeping is kilobytes in `/home/k1832/ham28-artifacts`
(`a27-artifacts` for the a(27) driver): per pass a log, a manifest, an
attestation and the residues; the terabyte arrays are deleted as each pass
attests. From your workstation:

```
scp -r root@BOX:/home/k1832/ham28-artifacts artifacts/ham28/BOX/
```

Do this before you cancel the box. With passes split across boxes, concatenate
every box's `residues-ham28.txt` before running `rnscheck`.

## 6. Stop cleanly

```
systemctl stop saw-campaign     # ExecStop kills the tmux session; systemd then
                                # reaps m2run, whose checkpoint is already on disk
pgrep -x m2run                  # expect nothing
systemctl start saw-campaign    # resumes the same pass
systemctl disable --now saw-campaign   # and stop it coming back after a reboot
```

Never `pkill -f m2run`: the pattern matches the shell you typed it in.

## 7. When something looks wrong

- Unit dead with a mount dependency error: `/mnt/scratch` is not mounted. The
  unit requires it on purpose, so a missing array can never fill the root disk.
  Fix the mount (`mount /mnt/scratch`), then `systemctl start saw-campaign`.
- Read-ahead back at 128 after a manual mount: `bash /etc/saw-readahead.sh`,
  then restart the driver. The window is copied into each open file, so it has
  to be set before `m2run` opens the arrays.
- Setup stopped at the test gate: the suite is red, nothing was installed. The
  full output is in `/home/k1832/cargo-test.log`.
- Do not `mkfs` or `mdadm --create` by hand to "fix" scratch. Re-run the setup
  script; it is the thing that knows what is safe to overwrite.

## 8. Dry-run, with no hardware

The script's disk logic can be exercised on any machine: sourcing it defines
the functions without running the installer, so a directory of fake
`lsblk`/`findmnt`/`blkid`/`mdadm` on `PATH` is enough to drive it.

```
PATH=fake/bin:$PATH MDSTAT=fixture/mdstat FSTAB=tmp/fstab MDADM_CONF=tmp/mdadm.conf \
  bash -c 'source deploy/setup-hetzner.sh; discover_scratch_devs; choose_devs'
```

`MDSTAT`, `FSTAB` and `MDADM_CONF` (and `SYSBLOCK` in the generated
`/etc/saw-readahead.sh`) exist so those paths can point at fixtures; they
default to the real ones. `bash -n deploy/setup-hetzner.sh` and
`systemd-analyze verify deploy/saw-campaign.service` are the other two checks
worth running after any edit.

## Field notes (2026-09-18, two 5950X / 2x3.84 TB NVMe auction boxes)

- The rescue system is one-shot: every trip into it needs Rescue-activate plus a
  hardware reset in Robot, and a reboot consumes it. A box that never answers
  after a fresh rescue + reset (KVM: rescue freezes after robot-ssh-keys) was a
  defective unit; Hetzner replaced server and drives on request within a day.
- installimage cannot stripe one partition while keeping the OS on a single
  drive. Working layout: `DRIVE1` only, `PART / ext4 64G` (leaves the rest of the
  drive free), then after the first boot `parted mkpart` from the first free
  sector (read it from `parted unit s print`), `mdadm --create --level=0` over
  that partition and the whole second drive, `mkfs.ext4`, and mount it at
  /mnt/scratch BEFORE running setup-hetzner.sh: the script skips arrays whose
  member shares the root disk, but accepts an already-mounted scratch and then
  persists mdadm.conf, fstab and the read-ahead rule itself.
- The kernel may renumber the NVMe drives across a reboot (the OS came up on
  nvme1n1 on one box). Always read `lsblk` after the boot; never assume nvme0n1.
- Run installimage and setup-hetzner.sh with `nohup ... &` inside the ssh
  session: an ssh session that dies mid-install has cost a run once.
