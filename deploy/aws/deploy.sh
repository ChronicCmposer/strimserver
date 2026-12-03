#!/usr/bin/env bash

set -euo pipefail
# Secrets are written below (SRT passphrase); make the default creation mode
# private and never rely on a later chmod alone.
umask 077

# --- EF6: refusal observability ---------------------------------------------
# A refusal never continues silently. It names the failing stage/probe, prints
# the probe's return code and its captured output, then exits with the deploy's
# documented exit code (1 pre-M1/fatal, 3 DDNS failure, 4 DDNS timeout, 5 lock).
deploy_refuse() {
   local stage="$1" probe_rc="$2" exit_code="$3" output="${4:-}"
   printf '\n*** ERROR: %s failed (probe rc %s). ***\n' "$stage" "$probe_rc" >&2
   printf -- '--- captured output ---\n' >&2
   if [ -n "$output" ]; then
      printf '%s\n' "$output" >&2
   else
      printf '<empty>\n' >&2
   fi
   printf -- '--- end captured output ---\n' >&2
   exit "$exit_code"
}

# Run a simple command whose failure must be a refused, observable probe. The
# command's combined output is captured and handed to deploy_refuse, so a bare
# command under `set -e` can never exit without the probe's return code and
# captured output (CONTRACT §3 / EF6).
deploy_run_or_refuse() {
   local stage="$1" rc=0 output
   shift
   output="$("$@" 2>&1)" || rc=$?
   if [ "$rc" -ne 0 ]; then
      deploy_refuse "$stage" "$rc" 1 "$output"
   fi
}

# Create and verify the literal short tag a container looks up.
# The importer stores a tar's RepoTag in fully-qualified registry form
# (docker.io/library/...), while the legacy controllers pass the env's short ref
# straight to GetImage, so every imported image needs its short alias.
# `stored_pattern` selects the import's stored ref; when `short_ref` is empty the
# matched ref's own short form is the target (the controller's go/c variant). A
# missing stored ref, a failed tag, or an absent verification refuses the deploy.
tag_short_image() {
   local label="$1" stored_pattern="$2" short_ref="${3:-}"
   local stored_list_rc=0 stored_list stored_ref
   stored_list="$(timeout -k 5 30 sudo ctr -n "$CONTAINERD_NAMESPACE" images ls -q 2>&1)" \
      || stored_list_rc=$?
   if [ "$stored_list_rc" -ne 0 ]; then
      deploy_refuse "$label image name probe" "$stored_list_rc" 1 "$stored_list"
   fi
   # Non-fatal: a missing match must fall through to the empty-check refusal
   # below. `-m 1` also stops grep without SIGPIPE on a large match list.
   stored_ref="$(printf '%s\n' "$stored_list" \
      | grep -E -m 1 "$stored_pattern" || true)"
   if [ -z "$stored_ref" ]; then
      deploy_refuse "$label image name probe" 1 1 \
         "ctr -n $CONTAINERD_NAMESPACE images ls -q showed no $label image matching $stored_pattern"$'\n'"stored images:"$'\n'"$stored_list"
   fi
   # A controller import is go or c; its stored ref already ends in the exact
   # short name, so derive the alias instead of duplicating the variant choice.
   if [ -z "$short_ref" ]; then
      short_ref="${stored_ref##*/}"
   fi
   local tag_rc=0 tag_output
   tag_output="$(timeout -k 5 30 sudo ctr -n "$CONTAINERD_NAMESPACE" images tag \
      --local --skip-reference-check --force "$stored_ref" "$short_ref" 2>&1)" \
      || tag_rc=$?
   # Older ctr releases may not know --local/--skip-reference-check; retry the
   # portable form, then verify the literal short tag below.
   if [ "$tag_rc" -ne 0 ]; then
      tag_rc=0
      tag_output="$(timeout -k 5 30 sudo ctr -n "$CONTAINERD_NAMESPACE" images tag \
         --force "$stored_ref" "$short_ref" 2>&1)" || tag_rc=$?
   fi
   if [ "$tag_rc" -ne 0 ]; then
      deploy_refuse "$label short image tag" "$tag_rc" 1 "$tag_output"
   fi
   local verify_rc=0 verify_output
   verify_output="$(timeout -k 5 30 sudo ctr -n "$CONTAINERD_NAMESPACE" images ls -q 2>&1)" \
      || verify_rc=$?
   if [ "$verify_rc" -ne 0 ] \
         || ! printf '%s\n' "$verify_output" | grep -Fqx -- "$short_ref"; then
      deploy_refuse "$label short image tag verification" "$verify_rc" 1 \
         "$verify_output (expected exact $short_ref)"
   fi
}

# --- EF2: PATH under sudo / non-interactive shells ---------------------------
# The deploy runs from a non-interactive login shell and many calls go through
# sudo (secure_path). Resolve every host tool this script depends on up front
# and fail closed before any host mutation; a missing tool is reported with the
# probe's rc/output rather than surfacing halfway through the deploy.
require_host_tool() {
   local tool="$1" resolved probe_rc=0 probe_output=""
   # sudo itself is resolved from the caller PATH: we need it before we can ask
   # sudo for its secure_path view of anything else.
   if [ "$tool" = "sudo" ]; then
      if ! resolved="$(command -v "$tool" 2>/dev/null)" || [ -z "$resolved" ]; then
         deploy_refuse "required host tool 'sudo'" 1 1 \
            "command -v sudo: not found; PATH=$PATH"
      fi
      return 0
   fi
   # Resolve every other tool through sudo so the check uses sudo's secure_path
   # (the PATH the actual deploy commands run under), not the caller's PATH.
   # The first probe is non-interactive; a 127 means the probe shim (test
   # harness) does not understand -n, so retry once without it. A real missing
   # tool or a sudo that requires a password stays a hard refusal.
   resolved="$(sudo -n sh -c 'command -v "$1"' _ "$tool" 2>&1)" \
      || probe_rc=$?
   probe_output="$resolved"
   # 127/2 mean the probe shim rejected the -n flag itself (test harness), not
   # that the tool is absent; retry once without -n.
   if [ "$probe_rc" -eq 127 ] || [ "$probe_rc" -eq 2 ]; then
      probe_rc=0
      resolved="$(sudo sh -c 'command -v "$1"' _ "$tool" 2>&1)" || probe_rc=$?
      probe_output="$resolved"
   fi
   # A non-login sudo secure_path can omit /usr/sbin even though the tool is
   # installed there. EF2 allows an absolute-path fallback, so probe the
   # standard sbin/bin directories before refusing.
   if [ "$probe_rc" -ne 0 ] || [ -z "$resolved" ]; then
      local candidate
      for candidate in /usr/sbin /sbin /usr/bin /bin /usr/local/sbin /usr/local/bin; do
         if sudo -n test -x "$candidate/$tool" 2>/dev/null \
               || sudo test -x "$candidate/$tool" 2>/dev/null; then
            resolved="$candidate/$tool"
            probe_rc=0
            break
         fi
      done
   fi
   if [ "$probe_rc" -ne 0 ] || [ -z "$resolved" ]; then
      deploy_refuse "required host tool '$tool'" "$probe_rc" 1 \
         "command -v $tool under sudo secure_path: not found (probe rc ${probe_rc}); ${probe_output:-<empty>}"
   fi
}

require_host_tools() {
   local tool
   for tool in "$@"; do
      require_host_tool "$tool"
   done
}

# Every tool used by deploy.sh AND the scripts it sources (lib/nvidia.sh,
# lib/deploy.sh, fish-deploy.sh) is resolved here, before the lock/log/config
# mutations, so a missing tool fails closed (EF2/D29).
#
# This is a DATA list of tool NAMES, not a shell command line: require_host_tools
# only looks each name up (require_host_tool) and never executes it here. The
# `# tool names, not commands` marker on the final line keeps a raw line scan
# from mistaking the trailing curl/wget entries for a remote invocation.
required_host_tools=(
   sudo sh timeout pgrep flock install mountpoint systemctl ctr
   hostnamectl hostname journalctl mktemp tee date uname ls tail head rm mv
   chmod chown grep sed awk tr cat realpath find cmp cp dirname stat
   lsmod modinfo rpm nvidia-smi curl wget tar usermod sha256sum which # tool names, not commands
)
require_host_tools "${required_host_tools[@]}"

MACHINE="$(uname -m)"
if [[ "$MACHINE" == "aarch64" ]]; then
   DEPLOY_ARCH="arm64"
else
   DEPLOY_ARCH="amd64"
fi

# Which bundle shape is being deployed: v2 ships one strimserver image + a CDI
# unit; the legacy Go/C bundles ship controller/ffmpeg/mediamtx + their unit.
# Decided here, before any host mutation, so the config/import/CDI branches
# below all agree.
if [ -f "strimserver-container.tar" ]; then
   V2_BUNDLE=1
else
   V2_BUNDLE=0
fi

# The v2 unit injects the GPU through a CDI device on BOTH architectures, so
# the CDI generator is required everywhere (D24). The legacy shape only needs
# it on amd64 (its controller reads the JSON CDI spec); HEAD did not require it
# on arm64.
if [ "$V2_BUNDLE" = "1" ] || [ "$DEPLOY_ARCH" = "amd64" ]; then
   require_host_tool nvidia-ctk
fi

# Both milestones (M1/M2) are timed from this single origin: deploy.sh start.
DEPLOY_START_SECONDS=$SECONDS

# Payload root. The bundle lands in /mnt/nvme on the host; tests relocate it so
# the whole fast path can run without root or a real NVMe mount.
DEPLOY_ROOT="${DEPLOY_ROOT:-/mnt/nvme}"

# v2: one OCI image and one CDI device. The unit template carries the
# __GPU_CDI_DEVICE__ placeholder; deploy.sh renders it from this value (the
# default matches the spec generated below) so one template serves every host.
GPU_CDI_DEVICE="${GPU_CDI_DEVICE:-nvidia.com/gpu=0}"

# Non-blocking deploy lock. /run is root-owned and deploy.sh runs as ec2-user,
# so the file is created with sudo and then opened read-only (flock works on a
# read-only descriptor). DEPLOY_LOCK_FILE is a test relocation hook only.
LOCK_FILE="${DEPLOY_LOCK_FILE:-/run/strimserver-deploy.lock}"

# Pure deploy helpers live beside this script in the bundle (lib/deploy.sh) and
# in the repo (deploy/aws/lib/deploy.sh). Resolve relative to this file so both
# layouts work.
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/deploy.sh disable=SC1091
source "$script_dir/lib/deploy.sh" || deploy_refuse "deploy helper library" "$?" 1 \
   "source $script_dir/lib/deploy.sh: failed"
# Read-only reuse of the driver-floor contract. The floor is baked into the
# AMI, so deploy.sh asserts it instead of running an upgrade.
# shellcheck source=lib/nvidia.sh disable=SC1091
source "$script_dir/lib/nvidia.sh" || deploy_refuse "NVIDIA helper library" "$?" 1 \
   "source $script_dir/lib/nvidia.sh: failed"

deploy_run_or_refuse "deploy temporary directory" mkdir -p "$DEPLOY_ROOT/deploy-tmp"
export TMPDIR="$DEPLOY_ROOT/deploy-tmp"

# --- merged cleanup / interrupt trap -----------------------------------------
# State observed by the trap. The sequence below is pinned by the design:
#   1. ignore PIPE/HUP/INT/TERM so a signal during the handler cannot re-enter
#   2. stop an in-flight DDNS unit (bounded)
#   3. kill the journal follower, kill+wait tracked imports, release the flock
#   4. write the final rc to deploy-last.rc
#   5. close stdout/stderr (ends the tee's input)
#   6. wait for the tee process substitution
#   7. exit with the computed code (128+n for a signal)
tee_pid=""
follower_pid=""
import_pids=()
lock_held=0
ddns_inflight_unit=""
last_rc_file=""

# shellcheck disable=SC2329 # invoked through the EXIT/HUP/INT/TERM traps
deploy_finish() {
   local rc=$?
   trap '' PIPE HUP INT TERM

   if [ -n "$ddns_inflight_unit" ]; then
      sudo timeout -k 5 150 systemctl stop "$ddns_inflight_unit" || true
      ddns_inflight_unit=""
   fi

   if [ -n "$follower_pid" ]; then
      kill "$follower_pid" 2>/dev/null || true
      wait "$follower_pid" 2>/dev/null || true
      follower_pid=""
   fi
   if [ "${#import_pids[@]}" -gt 0 ]; then
      local import_pid
      for import_pid in "${import_pids[@]}"; do
         kill "$import_pid" 2>/dev/null || true
      done
      for import_pid in "${import_pids[@]}"; do
         wait "$import_pid" 2>/dev/null || true
      done
      import_pids=()
   fi
   if [ "$lock_held" = "1" ]; then
      flock -u 9 2>/dev/null || true
      exec 9<&-
      lock_held=0
   fi

   if [ -n "$last_rc_file" ]; then
      printf '%s\n' "$rc" >"$last_rc_file" 2>/dev/null || true
   fi

   exec 1>&- 2>&-

   if [ -n "$tee_pid" ]; then
      wait "$tee_pid" 2>/dev/null || true
   fi

   rm -rf "$TMPDIR" 2>/dev/null || true
   exit "$rc"
}
trap deploy_finish EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# Parse, don't validate: only a strict dotted-quad IPv4 reaches PUBLIC_IP.
is_dotted_quad() {
   local ip="$1" octet
   local -a octets
   [[ "$ip" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]] || return 1
   IFS=. read -r -a octets <<<"$ip"
   for octet in "${octets[@]}"; do
      ((octet >= 0 && octet <= 255)) || return 1
   done
}

# --- preamble step 1: acquire the non-blocking deploy lock -------------------
# Create the lock file root-owned and world-readable. On a rerun an earlier
# deploy may have left it 0600; chmod fixes the mode while preserving the inode,
# so flock mutual exclusion survives repeated deploys.
if [ -e "$LOCK_FILE" ]; then
   deploy_run_or_refuse "deploy lock mode" sudo chmod 0644 "$LOCK_FILE"
else
   deploy_run_or_refuse "deploy lock creation" \
      sudo install -m 0644 -o root -g root /dev/null "$LOCK_FILE"
fi
exec 9<"$LOCK_FILE"
flock_rc=0
flock -n 9 || flock_rc=$?
if [ "$flock_rc" -ne 0 ]; then
   deploy_refuse "deploy lock (another deploy is running)" "$flock_rc" 5 \
      "flock -n 9: another deploy is running; $LOCK_FILE is held"
fi
lock_held=1

# --- preamble step 1b: refuse while a SIGKILLed deploy's import is alive ------
# sudo closes fds >= 3, so an orphaned `ctr i import` does NOT inherit the lock
# descriptor. Detect it explicitly (bounded) so a rerun cannot race a
# half-finished import on the same containerd state.
# The `i[ ]import` character class is required: pgrep -f scans the argv of the
# `timeout` wrapper too, and that argv contains this pattern text (the shell
# strips the quotes). A literal ' i import' would therefore match the wrapper
# itself and fire on every run; `[ ]` still matches a real `ctr ... i import`.
if timeout -k 5 5 pgrep -f 'ctr .* i[ ]import' >/dev/null 2>&1; then
   deploy_refuse "orphaned ctr import guard (another deploy is running)" 0 5 \
      "pgrep -f 'ctr .* i[ ]import' matched; another deploy is running"
fi

# --- preamble step 2: /mnt/nvme must be a mountpoint -------------------------
# stdout only: the deploy log is not open yet and lives on this volume.
mount_rc=0
mountpoint -q /mnt/nvme || mount_rc=$?
if [ "$mount_rc" -ne 0 ]; then
   mount_output="$(mountpoint /mnt/nvme 2>&1 || true)"
   printf 'ERROR: /mnt/nvme is not a mounted filesystem; refusing to deploy.\n'
   printf 'Run setup_strimserver to mount the NVMe volume, then rerun the deploy.\n'
   deploy_refuse "/mnt/nvme mountpoint probe" "$mount_rc" 1 "$mount_output"
fi

# --- preamble step 3: open the deploy log and tee ----------------------------
LOG_DIRECTORY="$DEPLOY_ROOT/logs"
DEPLOY_LOG="$LOG_DIRECTORY/deploy-$(date -u +%Y%m%dT%H%M%SZ).log"
DEPLOY_LAST_RC="$LOG_DIRECTORY/deploy-last.rc"
deploy_run_or_refuse "deploy log directory" \
   sudo install -d -m 0755 -o root -g root "$LOG_DIRECTORY"
deploy_run_or_refuse "deploy log file" \
   sudo install -o ec2-user -g ec2-user -m 0640 /dev/null "$DEPLOY_LOG"
deploy_run_or_refuse "deploy last-rc file" \
   sudo install -o ec2-user -g ec2-user -m 0640 /dev/null "$DEPLOY_LAST_RC"
last_rc_file="$DEPLOY_LAST_RC"
# tee is a read-only observer of the deploy: it closes the lock descriptor
# (9<&-), ignores SIGHUP so a lost pty does not truncate the log, and warns
# instead of dying on a write error. $! is the bash process-substitution pid.
exec > >(trap '' HUP; exec 9<&-; exec tee -a --output-error=warn "$DEPLOY_LOG")
tee_pid=$!
printf 'deploy log: %s\n' "$DEPLOY_LOG"

# Retain the newest 10 deploy logs; prune older ones (pruning needs sudo).
old_logs=()
# shellcheck disable=SC2012 # deploy log basenames are controlled timestamps
while IFS= read -r stale_log; do
   old_logs+=("$stale_log")
done < <(ls -1t "$LOG_DIRECTORY"/deploy-*.log 2>/dev/null | tail -n +11 || true)
if [ "${#old_logs[@]}" -gt 0 ]; then
   sudo rm -f -- "${old_logs[@]}"
fi

# --- install the bundled config + tools (idempotent on re-run) ---------------
# Only install the bundled env when no config is already present: a re-run (or
# a cutover) must never overwrite an operator-injected config. The legacy Go/C
# bundles also ship transcode.sh / notify / mediamtx.yaml.template, which HEAD
# installed under /mnt/nvme; the v2 image consumes none of them, so it leaves
# any existing copies in place for rollback.
deploy_run_or_refuse "bundle config directory" mkdir -p "$DEPLOY_ROOT/config"
if [ "$V2_BUNDLE" = "0" ]; then
   deploy_run_or_refuse "bundle tools directory" mkdir -p "$DEPLOY_ROOT/bin"
fi
if [ ! -f "$DEPLOY_ROOT/config/strimserver.env" ] && [ -f "$DEPLOY_ROOT/strimserver.env" ]; then
   deploy_run_or_refuse "bundle config install" \
      mv "$DEPLOY_ROOT/strimserver.env" "$DEPLOY_ROOT/config/strimserver.env"
fi
if [ "$V2_BUNDLE" = "0" ]; then
   if [ -f "$DEPLOY_ROOT/mediamtx.yaml.template" ] && [ ! -f "$DEPLOY_ROOT/config/mediamtx.yaml.template" ]; then
      deploy_run_or_refuse "mediamtx config install" \
         mv "$DEPLOY_ROOT/mediamtx.yaml.template" "$DEPLOY_ROOT/config/mediamtx.yaml.template"
   fi
   if [ -f "$DEPLOY_ROOT/transcode.sh" ]; then
      deploy_run_or_refuse "transcode install" \
         mv "$DEPLOY_ROOT/transcode.sh" "$DEPLOY_ROOT/bin/transcode.sh"
   fi
   if [ -f "$DEPLOY_ROOT/notify" ]; then
      deploy_run_or_refuse "notify install" \
         mv "$DEPLOY_ROOT/notify" "$DEPLOY_ROOT/bin/notify"
   fi
   if [ -f "$DEPLOY_ROOT/bin/transcode.sh" ]; then
      deploy_run_or_refuse "transcode mode" chmod +x "$DEPLOY_ROOT/bin/transcode.sh"
   fi
   if [ -f "$DEPLOY_ROOT/bin/notify" ]; then
      deploy_run_or_refuse "notify mode" chmod +x "$DEPLOY_ROOT/bin/notify"
   fi
fi

# --- inject Dynamic DNS settings (ENABLE_DDNS / DDNS_HOST / DDNS_DOMAIN) ------
# The operator's Dynamic DNS settings (root .env) are transferred as a 0600 file
# by setup_strimserver, mirroring the Twitch stream key. The lib helper merges
# them into the on-box strimserver.env atomically BEFORE the refresh timer is
# enabled, so every timer-triggered start sees the right operator values. It is
# fatal when strimserver.env is missing: this must never create a truncated env
# containing only the DDNS keys.
ENV_FILE="$DEPLOY_ROOT/config/strimserver.env"
DDNS_CONFIG_FILE="$DEPLOY_ROOT/ddns-config"
if [ -s "$DDNS_CONFIG_FILE" ]; then
   printf "injecting Dynamic DNS settings...\n"
   ddns_merge_rc=0
   ddns_merge_output="$(deploy_write_ddns_env_settings "$ENV_FILE" "$DDNS_CONFIG_FILE" 2>&1)" \
      || ddns_merge_rc=$?
   if [ "$ddns_merge_rc" -ne 0 ]; then
      deploy_refuse "dynamic DNS env merge" "$ddns_merge_rc" 1 "$ddns_merge_output"
   fi
   deploy_run_or_refuse "dynamic DNS env mode" chmod 600 "$ENV_FILE"
   # scrub the transfer file
   if command -v shred >/dev/null 2>&1; then shred -u "$DDNS_CONFIG_FILE"; else rm -f "$DDNS_CONFIG_FILE"; fi
   printf "Dynamic DNS settings injected into %s\n" "$ENV_FILE"
else
   printf "\nNote: no Dynamic DNS settings transferred; using the bundled values in %s.\n" "$ENV_FILE"
fi

if [ ! -f "$ENV_FILE" ]; then
   deploy_refuse "env file presence probe" 1 1 \
      "test -f $ENV_FILE: missing from the deploy bundle"
fi

# --- preamble step 4: validate DDNS configuration before any deploy work -----
# shellcheck disable=SC1090 # operator-provided env file, not known at lint time
source "$ENV_FILE" || deploy_refuse "operator env file" "$?" 1 \
   "source $ENV_FILE: failed"
ENABLE_DDNS="${ENABLE_DDNS:-false}"
DDNS_HOST="${DDNS_HOST:-strim}"
DDNS_DOMAIN="${DDNS_DOMAIN:-}"
if [ "$ENABLE_DDNS" = "true" ]; then
   ddns_missing=""
   [ -n "$DDNS_HOST" ] || ddns_missing="DDNS_HOST"
   [ -n "$DDNS_DOMAIN" ] || ddns_missing="${ddns_missing:+$ddns_missing, }DDNS_DOMAIN"
   if [ ! -s "$DEPLOY_ROOT/ddns-password" ]; then
      ddns_missing="${ddns_missing:+$ddns_missing, }DDNS password file"
   fi
   if [ -n "$ddns_missing" ]; then
      printf '\n*** ERROR: ENABLE_DDNS=true but required Dynamic DNS configuration is missing: %s. ***\n' "$ddns_missing"
      printf 'Set it in %s (and transfer the DDNS password) before retrying.\n' "$ENV_FILE"
      deploy_refuse "Dynamic DNS configuration probe" 1 1 "missing: $ddns_missing"
   fi
fi

# --- inject Twitch stream key ------
KEY_FILE="$DEPLOY_ROOT/twitch-stream-key"
if [ -s "$KEY_FILE" ]; then
   printf "injecting twitch stream key...\n"
   TWITCH_STREAM_KEY="$(tr -d '\r\n' < "$KEY_FILE")"
   tmp="$(mktemp)"
   # drop any existing assignment, then append the injected one
   grep -v '^[[:space:]]*TWITCH_STREAM_KEY=' "$ENV_FILE" > "$tmp" || true
   printf 'TWITCH_STREAM_KEY="%s"\n' "$TWITCH_STREAM_KEY" >> "$tmp"
   deploy_run_or_refuse "Twitch key env install" mv "$tmp" "$ENV_FILE"
   deploy_run_or_refuse "Twitch key env mode" chmod 600 "$ENV_FILE"
   # scrub the transfer file
   if command -v shred >/dev/null 2>&1; then shred -u "$KEY_FILE"; else rm -f "$KEY_FILE"; fi
   printf "twitch stream key injected into %s\n" "$ENV_FILE"
else
   printf "\n*** WARNING: no Twitch stream key provided. ***\n"
   printf "Ingest, normalize, and the offline fallback will work, but egress to\n"
   printf "Twitch will fail when toggled until TWITCH_STREAM_KEY is set in\n"
   printf "%s.\n\n" "$ENV_FILE"
fi
# Enforce the env-file mode unconditionally, including the key-absent path.
deploy_run_or_refuse "operator env file mode" chmod 600 "$ENV_FILE"

# Which controller image is inside controller-container.tar. Every release
# ships FOUR bundles (Go + C controllers x amd64 + arm64); the bundle the
# operator selected is recorded here (set CONTROLLER_VARIANT when deploying a
# C bundle: c-amd64 / c-arm64). Purely informational -- the import step below
# is variant-agnostic (the image tar keeps the same name in every bundle).
: "${S3_BUCKET:=<S3_BUCKET>}"
: "${TARGET_HOSTNAME:=strimserver}"
: "${CONTROLLER_VARIANT:=go-amd64}"
printf "controller variant: %s\n" "$CONTROLLER_VARIANT"

# --- preamble step 5: resolve and validate PUBLIC_IP from IMDS ---------------
if [ ! -f "$DEPLOY_ROOT/imdslib.sh" ]; then
   deploy_refuse "IMDS helper library" 1 1 \
      "test -f $DEPLOY_ROOT/imdslib.sh: missing from the deploy bundle"
fi
# shellcheck disable=SC1091 # bundle-provided helper
source "$DEPLOY_ROOT/imdslib.sh" || deploy_refuse "IMDS helper library" "$?" 1 \
   "source $DEPLOY_ROOT/imdslib.sh: failed"
imds_rc=0
PUBLIC_IP="$(get_public_ip 2>&1)" || imds_rc=$?
INSTANCE_TYPE="$(get_instance_type 2>&1 || echo "unknown")"
rm -f "$DEPLOY_ROOT/imdslib.sh"
if [ "$imds_rc" -ne 0 ] || ! is_dotted_quad "$PUBLIC_IP"; then
   printf '\ncannot determine public IPv4 from IMDS (no public IP associated?)\n'
   deploy_refuse "IMDS public IPv4 probe" "$imds_rc" 1 \
      "get_public_ip output: ${PUBLIC_IP:-<empty>}"
fi
export PUBLIC_IP INSTANCE_TYPE

# --- preamble step 6: ensure containerd is running ---------------------------
# A unit start skipped by a condition still returns 0, so re-check is-active.
containerd_active_rc=0
timeout -k 5 10 systemctl is-active --quiet containerd || containerd_active_rc=$?
if [ "$containerd_active_rc" -ne 0 ]; then
   printf "containerd is inactive; starting it...\n"
   containerd_start_rc=0
   containerd_start_output="$(sudo timeout -k 5 30 systemctl start containerd 2>&1)" \
      || containerd_start_rc=$?
   if [ "$containerd_start_rc" -ne 0 ]; then
      deploy_refuse "containerd start" "$containerd_start_rc" 1 \
         "$containerd_start_output"
   fi
   containerd_active_rc=0
   containerd_active_output="$(timeout -k 5 10 systemctl is-active --quiet containerd 2>&1)" \
      || containerd_active_rc=$?
   if [ "$containerd_active_rc" -ne 0 ]; then
      deploy_refuse "containerd liveness re-check" "$containerd_active_rc" 1 \
         "$containerd_active_output"
   fi
   printf "containerd started.\n"
fi

# --- preamble step 7: deploy work --------------------------------------------

# --- NVIDIA GPU runtime: assert the baked driver floor ------------------------
# The AMI bakes the driver, container toolkit and persistenced wiring, so the
# deploy never upgrades the driver. The gate requires the LOADED core module to
# be at the floor AND the on-disk nvidia AND nvidia-uvm modules for the running
# kernel to report that exact loaded version AND nvidia_uvm to be loaded. A
# loaded 620 core over a stale 595 nvidia-uvm.ko (the DLAMI boot-time tarball
# restore) satisfies a proc-only check but dies at cuInit with
# CUDA_ERROR_UNKNOWN, so proc-only is not enough.
driver_rc=0
nvidia__loaded_graph_consistent "${SUDO:-sudo}" || driver_rc=$?
if [ "$driver_rc" -ne 0 ]; then
   loaded_version="$(nvidia__proc_version 2>/dev/null || true)"
   kernel_release="$(uname -r)"
   on_disk_nvidia="$(nvidia__on_disk_kernel_version "${SUDO:-sudo}" nvidia 2>/dev/null || true)"
   on_disk_uvm="$(nvidia__on_disk_kernel_version "${SUDO:-sudo}" nvidia-uvm 2>/dev/null || true)"
   if nvidia__module_loaded "${SUDO:-sudo}" nvidia_uvm; then
      uvm_state="loaded"
   else
      uvm_state="not loaded"
   fi
   printf "\n*** ERROR: the NVIDIA driver is not consistent at the required %s floor. ***\n" "$NVIDIA_DRIVER_FLOOR"
   printf "loaded=%s on-disk nvidia=%s nvidia-uvm=%s (kernel %s); nvidia_uvm is %s.\n" \
      "${loaded_version:-<unreadable>}" "${on_disk_nvidia:-<missing>}" \
      "${on_disk_uvm:-<missing>}" "$kernel_release" "$uvm_state"
   printf "This fast path expects a baked AMI that already ships the GPU driver and\n"
   printf "container toolkit. Launch a current baked AMI (the image published at the\n"
   printf "SSM parameter /strimserver/ami/baked/latest in us-east-2) instead of an\n"
   printf "older image, or run setup-gpu.sh once on a legacy host to raise the driver.\n\n"
   deploy_refuse "NVIDIA driver floor probe" "$driver_rc" 1 \
      "loaded=${loaded_version:-<unreadable>} on-disk-nvidia=${on_disk_nvidia:-<missing>} on-disk-nvidia-uvm=${on_disk_uvm:-<missing>} kernel=${kernel_release} nvidia_uvm=${uvm_state}"
fi
printf "NVIDIA driver floor satisfied (%s)\n" "$NVIDIA_DRIVER_FLOOR"

ARCH="$DEPLOY_ARCH"

# The v2 unit runs `ctr run --device nvidia.com/gpu=0` on every architecture,
# so the CDI spec is generated on amd64 AND arm64 (D24). The JSON spec is what
# the container runtime reads from the bind-mounted /var/run/cdi; keep the
# /etc/cdi copy for host-side tooling. JSON only -- a stale YAML beside the
# JSON is a same-directory duplicate conflict for the CDI cache.
# v2 requests the CDI device on every architecture; the legacy controller only
# reads the JSON spec on amd64 (HEAD behavior). Generate in exactly those cases.
if [ "$V2_BUNDLE" = "1" ] || [ "$ARCH" = "amd64" ]; then
   printf "generating the CDI device spec (%s)...\n" "$ARCH"
   deploy_run_or_refuse "CDI directory" sudo mkdir -p /var/run/cdi /etc/cdi
   deploy_run_or_refuse "stale CDI spec cleanup" \
      sudo rm -f /var/run/cdi/nvidia.yaml /var/run/cdi/nvidia.yml /var/run/cdi/nvidia.json
   cdi_rc=0
   cdi_output="$(sudo timeout -k 5 60 nvidia-ctk cdi generate --format=json \
      --output=/var/run/cdi/nvidia.json 2>&1)" || cdi_rc=$?
   if [ "$cdi_rc" -ne 0 ]; then
      deploy_refuse "CDI spec generation" "$cdi_rc" 1 "$cdi_output"
   fi
   deploy_run_or_refuse "stale /etc CDI spec cleanup" \
      sudo rm -f /etc/cdi/nvidia.yaml /etc/cdi/nvidia.yml
   deploy_run_or_refuse "CDI spec install" \
      sudo cp /var/run/cdi/nvidia.json /etc/cdi/nvidia.json
fi
# Persistenced is part of the baked GPU wiring; enabling it is idempotent and
# keeps the driver initialized between container starts.
persistenced_rc=0
persistenced_output="$(sudo timeout -k 5 30 systemctl enable --now nvidia-persistenced 2>&1)" \
   || persistenced_rc=$?
if [ "$persistenced_rc" -ne 0 ]; then
   deploy_refuse "nvidia-persistenced enable" "$persistenced_rc" 1 "$persistenced_output"
fi

# containerd
# A baked AMI already ships the canonical root/state config. Compare first and
# restart containerd ONLY when the content changes, so the fast path does no
# needless service bounce.
printf "configuring containerd...\n"
containerd_config_tmp="$(mktemp)"
containerd_config_rc=0
containerd_config_output="$(deploy_apply_containerd_config \
   /etc/containerd/config.toml "$containerd_config_tmp" sudo 2>&1)" \
   || containerd_config_rc=$?
rm -f "$containerd_config_tmp"
if [ "$containerd_config_rc" -ne 0 ]; then
   deploy_refuse "containerd config apply" "$containerd_config_rc" 1 \
      "$containerd_config_output"
fi
containerd_config_state="$containerd_config_output"
printf "containerd config %s\n" "$containerd_config_state"

# The NVMe drop-in is the condition that keeps a rebooted (unmounted) host from
# starting containerd against a missing volume. Compare-before-apply, then a
# daemon-reload only when it changed.
containerd_dropin=/etc/systemd/system/containerd.service.d/10-strimserver-nvme.conf
if ! sudo test -f "$containerd_dropin" \
      || ! sudo cmp -s "$DEPLOY_ROOT/containerd-nvme.conf" "$containerd_dropin"; then
   deploy_run_or_refuse "containerd NVMe drop-in install" \
      sudo install -D -m 644 "$DEPLOY_ROOT/containerd-nvme.conf" "$containerd_dropin"
   reload_rc=0
   reload_output="$(sudo timeout -k 5 30 systemctl daemon-reload 2>&1)" || reload_rc=$?
   if [ "$reload_rc" -ne 0 ]; then
      deploy_refuse "containerd drop-in daemon-reload" "$reload_rc" 1 "$reload_output"
   fi
fi
printf "containerd configured!\n"

# import images
# EF8: v2 reuses the existing deploy identity, CDI spec, log groups, quotas and
# service-linked roles. It adds no IAM permission and provisions no new AWS
# resource; the only change is the single strimserver image tar.
# Ordering (D32): images are imported HERE, before the systemd unit below is
# installed and enabled. The unit's ExecStart references strimserver:latest, so
# the import-before-unit order is the shipped behavior, not unit-then-import.
# Launch the imports as background jobs and join them with a single wait
# barrier, so the (independent) image tars stream concurrently instead of
# serially. The strim-ddns image joins the barrier when DDNS is enabled, so the
# post-M1 DDNS block performs no imports. A failure is collected per job with
# the failing image's rc and captured output; nothing downstream runs on a
# partial import.
printf "importing images (%s)...\n" "$CONTROLLER_VARIANT"
CONTAINERD_NAMESPACE="strimserver"
# v2 ships a single strimserver image; the v1 bundle still carries the three
# legacy tars during migration. V2_BUNDLE was decided from the payload up
# front so the import matches the config/CDI branches above.
if [ "$V2_BUNDLE" = "1" ]; then
   import_names=(strimserver)
else
   import_names=(controller ffmpeg mediamtx)
fi
if [ "$ENABLE_DDNS" = "true" ]; then
   import_names+=(strim-ddns)
fi
import_pids=()
import_logs=()
for import_name in "${import_names[@]}"; do
   import_log="$(mktemp)"
   import_logs+=("$import_log")
   timeout -k 10 600 sudo ctr -n "$CONTAINERD_NAMESPACE" i import \
      "${import_name}-container.tar" >"$import_log" 2>&1 &
   import_pids+=("$!")
done
import_failures=()
import_first_rc=0
import_failure_output=""
for import_index in "${!import_names[@]}"; do
   import_rc=0
   wait "${import_pids[$import_index]}" || import_rc=$?
   if [ "$import_rc" -ne 0 ]; then
      if [ "${#import_failures[@]}" -eq 0 ]; then
         import_first_rc="$import_rc"
      fi
      import_failures+=("${import_names[$import_index]}")
      import_failure_output+="[${import_names[$import_index]}] rc=${import_rc}"$'\n'
      import_failure_output+="$(cat "${import_logs[$import_index]}" 2>/dev/null || true)"$'\n'
   fi
done
import_pids=()
if [ "${#import_failures[@]}" -ne 0 ]; then
   printf "\n*** ERROR: failed to import image(s): %s ***\n" "${import_failures[*]}" >&2
   deploy_refuse "image import" "$import_first_rc" 1 "$import_failure_output"
fi
rm -f "${import_logs[@]}"
for import_name in "${import_names[@]}"; do
   rm -f "${import_name}-container.tar"
done
printf "images imported!\n"

# D50/D59: the transfer importer stores each tar's RepoTag under its
# fully-qualified registry form, while the units and the legacy controllers look
# up the raw short string they were configured with. Create and verify the
# literal short tag for every imported image before installing the units, so
# both the v2 `strimserver:latest` unit and the legacy ffmpeg/mediamtx stage
# containers resolve on real containerd.
for import_name in "${import_names[@]}"; do
   case "$import_name" in
      strimserver)
         tag_short_image strimserver '(^|/)strimserver:latest$' 'strimserver:latest' ;;
      controller)
         tag_short_image controller '(^|/)strimserver-controller-(go|c):latest$' ;;
      ffmpeg)
         tag_short_image ffmpeg '(^|/)ffmpeg:latest$' 'ffmpeg:latest' ;;
      mediamtx)
         tag_short_image mediamtx '(^|/)mediamtx:latest$' 'mediamtx:latest' ;;
      strim-ddns)
         tag_short_image strim-ddns '(^|/)strim-ddns:latest$' 'strim-ddns:latest' ;;
      *)
         deploy_refuse "image short tag" 1 1 \
            "unrecognized imported image: $import_name" ;;
   esac
done

# Generate the SRT passphrase first: the unit bind-mounts this file read-only,
# so it must exist with mode 0600 before the service can ever start.
SRT_PASSPHRASE_FILE="$DEPLOY_ROOT/srt-passphrase"
printf "preparing SRT passphrase...\n"
passphrase_rc=0
deploy_write_srt_passphrase "$SRT_PASSPHRASE_FILE" sudo || passphrase_rc=$?
if [ "$passphrase_rc" -ne 0 ]; then
   deploy_refuse "SRT passphrase file creation" "$passphrase_rc" 1 \
      "deploy_write_srt_passphrase $SRT_PASSPHRASE_FILE: failed"
fi
passphrase_mode_rc=0
passphrase_mode="$(sudo stat -c '%a' "$SRT_PASSPHRASE_FILE" 2>&1)" || passphrase_mode_rc=$?
if [ "$passphrase_mode_rc" -ne 0 ] || [ "$passphrase_mode" != "600" ]; then
   deploy_refuse "SRT passphrase mode probe" "$passphrase_mode_rc" 1 \
      "stat -c %a $SRT_PASSPHRASE_FILE -> ${passphrase_mode:-<empty>} (expected 600)"
fi
# D28: the passphrase value must never reach stdout, because stdout is tee'd
# into the deploy log. Read it into memory only, and below emit the encoder
# command on stderr (the operator terminal), which is not the tee'd log sink.
SRT_READ_PASSPHRASE=""
passphrase_read_rc=0
SRT_READ_PASSPHRASE="$(sudo timeout -k 5 10 cat "$SRT_PASSPHRASE_FILE" 2>&1)" \
   || passphrase_read_rc=$?
if [ "$passphrase_read_rc" -ne 0 ]; then
   deploy_refuse "SRT passphrase read" "$passphrase_read_rc" 1 \
      "cat $SRT_PASSPHRASE_FILE: failed"
fi
printf "srt passphrase file: %s (0600)\n" "$SRT_PASSPHRASE_FILE"

# systemd service file (ships inside the bundle as strimserver.service). The
# template carries the __GPU_CDI_DEVICE__ placeholder; render it here and
# refuse if any build-time placeholder survives (a broken bundle must not be
# installed as a unit that cannot start).
printf "installing systemd service file...\n"
SERVICE_SOURCE="$DEPLOY_ROOT/strimserver.service"
if [ ! -f "$SERVICE_SOURCE" ]; then
   deploy_refuse "systemd unit bundle member" 1 1 \
      "test -f $SERVICE_SOURCE: missing from the deploy bundle"
fi
SERVICE_RENDERED="$(mktemp)"
render_rc=0
sed "s|__GPU_CDI_DEVICE__|$GPU_CDI_DEVICE|g" "$SERVICE_SOURCE" >"$SERVICE_RENDERED" \
   || render_rc=$?
if [ "$render_rc" -ne 0 ]; then
   rm -f "$SERVICE_RENDERED"
   deploy_refuse "systemd unit template render" "$render_rc" 1 \
      "sed __GPU_CDI_DEVICE__ -> $GPU_CDI_DEVICE: failed"
fi
leftover_placeholders="$(grep -nE '__GPU_CDI_DEVICE__|__IMAGE__|__CONTAINER__' \
   "$SERVICE_RENDERED" 2>/dev/null || true)"
if [ -n "$leftover_placeholders" ]; then
   rm -f "$SERVICE_RENDERED"
   deploy_refuse "systemd unit template render" 1 1 "$leftover_placeholders"
fi
deploy_run_or_refuse "systemd unit install" \
   sudo install -D -m 644 "$SERVICE_RENDERED" /etc/systemd/system/strimserver.service
rm -f "$SERVICE_RENDERED" "$SERVICE_SOURCE"
reload_rc=0
reload_output="$(sudo timeout -k 5 30 systemctl daemon-reload 2>&1)" || reload_rc=$?
if [ "$reload_rc" -ne 0 ]; then
   deploy_refuse "strimserver unit daemon-reload" "$reload_rc" 1 "$reload_output"
fi
enable_rc=0
enable_output="$(sudo timeout -k 5 30 systemctl enable strimserver.service 2>&1)" \
   || enable_rc=$?
if [ "$enable_rc" -ne 0 ]; then
   deploy_refuse "strimserver unit enable" "$enable_rc" 1 "$enable_output"
fi
printf "systemd service file installed and enabled!\n"

FISH_DEPLOY_HELPER="$DEPLOY_ROOT/fish-deploy.sh"
if [ ! -f "$FISH_DEPLOY_HELPER" ]; then
   deploy_refuse "fish deploy helper" 1 1 \
      "test -f $FISH_DEPLOY_HELPER: missing from the deploy bundle"
fi
fish_deploy_rc=0
# shellcheck disable=SC1090 # bundle-provided helper
source "$FISH_DEPLOY_HELPER" || fish_deploy_rc=$?
if [ "$fish_deploy_rc" -ne 0 ]; then
   deploy_refuse "fish deploy helper" "$fish_deploy_rc" 1 \
      "source $FISH_DEPLOY_HELPER: rc=$fish_deploy_rc"
fi
rm -f "$FISH_DEPLOY_HELPER"

# htop and the experimental OpenSSH RPM are baked into the AMI by Image
# Builder; the runtime path installs neither (no dnf on the fast path).
printf "host tools are baked into the AMI; skipping runtime package installs\n"

printf "setting hostname...\n"
hostnamectl_rc=0
hostnamectl_output="$(sudo timeout -k 5 15 hostnamectl set-hostname "$TARGET_HOSTNAME" 2>&1)" \
   || hostnamectl_rc=$?
if [ "$hostnamectl_rc" -ne 0 ]; then
   deploy_refuse "hostname set" "$hostnamectl_rc" 1 "$hostnamectl_output"
fi
printf "hostname set to %s\n" "$(hostname)"

printf "creating video-files directory...\n"
VIDEO_FILES_DIRECTORY="$DEPLOY_ROOT/video-files"
deploy_run_or_refuse "video-files directory" mkdir -p "$VIDEO_FILES_DIRECTORY"
printf "video-files directory created: %s\n" "$VIDEO_FILES_DIRECTORY"

printf "configuring offline segment...\n"
OFFLINE_SEGMENT_FILE_NAME=strimserver-offline-2160p60.mp4
# Re-runnable: the bundled clip is only moved when it is still present.
if [ -f "$OFFLINE_SEGMENT_FILE_NAME" ]; then
   deploy_run_or_refuse "offline segment install" \
      mv "$OFFLINE_SEGMENT_FILE_NAME" "$VIDEO_FILES_DIRECTORY"
else
   printf "offline segment already installed; skipping the move\n"
fi
printf "offline segment configured: %s\n" "$OFFLINE_SEGMENT_FILE_NAME"

# Logs are created by the containerd shim, not by entrypoint.sh, so a process
# umask cannot set their modes on a fresh host. Pre-create the directory 0755
# (traversable by the deploy user, not writable) and the three logs 0640
# root:root, then normalize any file created later.
printf "preparing logs directory...\n"
LOGS_DIRECTORY="$DEPLOY_ROOT/logs"
logs_rc=0
logs_output="$(deploy_prepare_logs_directory "$LOGS_DIRECTORY" sudo 2>&1)" || logs_rc=$?
if [ "$logs_rc" -ne 0 ]; then
   deploy_refuse "logs directory preparation" "$logs_rc" 1 "$logs_output"
fi
printf "logs directory ready: %s\n" "$LOGS_DIRECTORY"

# --- pre-M1 DDNS setup --------------------------------------------------------
# Everything the DDNS stages need is installed/rendered/enabled BEFORE M1: the
# post-M1 DDNS block is only the two bounded starts. The operator env settings
# were written above, before the timer is enabled.
DDNS_FQDN=""
if [ "$ENABLE_DDNS" = "true" ]; then
   DDNS_FQDN="$DDNS_HOST.$DDNS_DOMAIN"
   printf "configuring %s dynamic DNS...\n" "$DDNS_FQDN"

   # 1) install the DDNS password (root:root 0600) and scrub the transfer file
   DDNS_PASSWORD_SRC="$DEPLOY_ROOT/ddns-password"
   DDNS_PASSWORD_DST=/etc/strim-ddns/password
   printf "installing DDNS password...\n"
   deploy_run_or_refuse "DDNS password install" \
      sudo install -D -m 600 -o root -g root "$DDNS_PASSWORD_SRC" "$DDNS_PASSWORD_DST"
   if command -v shred >/dev/null 2>&1; then shred -u "$DDNS_PASSWORD_SRC"; else rm -f "$DDNS_PASSWORD_SRC"; fi

   # 2) install the refresh unit + timer and the rendered verify unit
   printf "installing strim-ddns units...\n"
   deploy_run_or_refuse "strim-ddns service install" \
      sudo install -D -m 644 "$DEPLOY_ROOT/strim-ddns.service" /etc/systemd/system/strim-ddns.service
   deploy_run_or_refuse "strim-ddns timer install" \
      sudo install -D -m 644 "$DEPLOY_ROOT/strim-ddns.timer" /etc/systemd/system/strim-ddns.timer
   rm -f "$DEPLOY_ROOT/strim-ddns.service" "$DEPLOY_ROOT/strim-ddns.timer"

   DDNS_VERIFY_TEMPLATE="$script_dir/strim-ddns-verify.service.template"
   DDNS_VERIFY_UNIT="$DEPLOY_ROOT/strim-ddns-verify.service"
   if [ ! -f "$DDNS_VERIFY_TEMPLATE" ]; then
      printf 'The strim-ddns-verify unit template must ship alongside deploy.sh.\n\n'
      deploy_refuse "strim-ddns-verify unit template probe" 1 1 \
         "test -f $DDNS_VERIFY_TEMPLATE: missing from the deploy bundle"
   fi
   ddns_render_rc=0
   sed "s|__EXPECTED_IP__|$PUBLIC_IP|g" "$DDNS_VERIFY_TEMPLATE" > "$DDNS_VERIFY_UNIT" \
      || ddns_render_rc=$?
   if [ "$ddns_render_rc" -ne 0 ]; then
      deploy_refuse "strim-ddns-verify unit render" "$ddns_render_rc" 1 \
         "sed __EXPECTED_IP__ -> $PUBLIC_IP: failed"
   fi
   deploy_run_or_refuse "strim-ddns-verify unit install" \
      sudo install -D -m 644 "$DDNS_VERIFY_UNIT" /etc/systemd/system/strim-ddns-verify.service
   rm -f "$DDNS_VERIFY_UNIT"
   ddns_reload_rc=0
   ddns_reload_output="$(sudo timeout -k 5 30 systemctl daemon-reload 2>&1)" \
      || ddns_reload_rc=$?
   if [ "$ddns_reload_rc" -ne 0 ]; then
      deploy_refuse "strim-ddns unit daemon-reload" "$ddns_reload_rc" 1 "$ddns_reload_output"
   fi

   # 3) migrate hosts that enabled the old async verify unit: verify is
   #    deploy-invoked only, never enabled.
   sudo timeout -k 5 10 systemctl disable strim-ddns-verify.service || true

   # 4) arm the 6-hour refresh timer. The env file already holds the operator's
   #    DDNS settings, so a Persistent=true trigger sees the right values.
   ddns_enable_rc=0
   ddns_enable_output="$(sudo timeout -k 5 30 systemctl enable --now strim-ddns.timer 2>&1)" \
      || ddns_enable_rc=$?
   if [ "$ddns_enable_rc" -ne 0 ]; then
      deploy_refuse "strim-ddns.timer enable" "$ddns_enable_rc" 1 "$ddns_enable_output"
   fi
   printf "strim-ddns units installed and timer enabled!\n"
else
   # DDNS was disabled: remove enablement and any running units on a host that
   # previously enabled it. Bounded, idempotent, tolerant; the unit files stay on
   # disk so re-enabling needs no reinstall.
   printf "DDNS is disabled; removing any previous DDNS enablement...\n"
   sudo timeout -k 5 10 systemctl disable --now strim-ddns.timer \
      || printf "note: strim-ddns.timer was not enabled\n"
   sudo timeout -k 5 10 systemctl disable strim-ddns-verify.service \
      || printf "note: strim-ddns-verify.service was not enabled\n"
   sudo timeout -k 5 10 systemctl stop strim-ddns.service strim-ddns-verify.service \
      || printf "note: no running strim-ddns units to stop\n"
fi

# --- M1: service ready ------------------------------------------------------
# Everything except the two bounded DDNS starts and the success-only cleanup is
# done. The 60s target is warn-only; an overrun never changes the exit code.
M1_ELAPSED=$((SECONDS - DEPLOY_START_SECONDS))
if [ -n "${DEPLOY_M1_ELAPSED_OVERRIDE:-}" ]; then
   M1_ELAPSED="$DEPLOY_M1_ELAPSED_OVERRIDE"
fi
if [ "$M1_ELAPSED" -gt 60 ]; then
   printf 'M1: service ready (%ss, over 60s target)\n' "$M1_ELAPSED"
else
   printf 'M1: service ready (%ss)\n' "$M1_ELAPSED"
fi

# --- M2: blocking DDNS stages ------------------------------------------------
# This block contains ONLY the two bounded unit starts (plus their follower).
# No install, render, reload, enable, or disable runs here.
if [ "$ENABLE_DDNS" = "true" ]; then
   printf "refreshing %s -> %s...\n" "$DDNS_FQDN" "$PUBLIC_IP"
   ddns_rc=0
   ddns_inflight_unit="strim-ddns.service"
   ddns_output="$(sudo timeout -k 5 40 systemctl start strim-ddns.service 2>&1)" \
      || ddns_rc=$?
   if [ "$ddns_rc" -ne 0 ]; then
      if [ "$ddns_rc" -eq 124 ] || [ "$ddns_rc" -eq 137 ]; then
         if ! sudo timeout -k 5 150 systemctl stop strim-ddns.service; then
            printf '*** WARNING: unit may still be running; inspect systemctl status strim-ddns.service ***\n' >&2
         fi
         ddns_inflight_unit=""
         deploy_refuse "DDNS refresh (strim-ddns.service) backstop" "$ddns_rc" 4 "$ddns_output"
      fi
      ddns_inflight_unit=""
      deploy_refuse "DDNS refresh (strim-ddns.service)" "$ddns_rc" 3 "$ddns_output"
   fi
   ddns_inflight_unit=""

   printf "verifying %s (blocking)...\n" "$DDNS_FQDN"
   cursor="$(timeout -k 5 10 sudo journalctl --show-cursor -n 0 \
      | awk '/^-- cursor:/ {print $3}')"
   timeout -k 5 160 sudo journalctl --after-cursor "$cursor" -f \
      -u strim-ddns-verify.service 9<&- &
   follower_pid=$!
   ddns_rc=0
   ddns_inflight_unit="strim-ddns-verify.service"
   ddns_verify_output="$(sudo timeout -k 5 150 systemctl start \
      strim-ddns-verify.service 2>&1)" || ddns_rc=$?
   if [ "$ddns_rc" -ne 0 ]; then
      ddns_inflight_unit=""
      kill "$follower_pid" 2>/dev/null || true
      wait "$follower_pid" 2>/dev/null || true
      follower_pid=""
      if [ "$ddns_rc" -eq 124 ] || [ "$ddns_rc" -eq 137 ]; then
         if ! sudo timeout -k 5 150 systemctl stop strim-ddns-verify.service; then
            printf '*** WARNING: unit may still be running; inspect systemctl status strim-ddns-verify.service ***\n' >&2
         fi
         deploy_refuse "DDNS verify (strim-ddns-verify.service) backstop" \
            "$ddns_rc" 4 "$ddns_verify_output"
      fi
      invocation_id="$(timeout -k 5 10 systemctl show -p InvocationID \
         --value strim-ddns-verify.service 2>/dev/null || true)"
      journal_output=""
      if [ -n "$invocation_id" ]; then
         journal_output="$(timeout -k 5 15 sudo journalctl \
            _SYSTEMD_INVOCATION_ID="$invocation_id" -n 20 2>&1 || true)"
      fi
      printf 'Inspect: sudo journalctl -u strim-ddns-verify\n'
      printf 'Fix the DDNS configuration, then rerun the deploy.\n'
      deploy_refuse "DDNS verification (strim-ddns-verify.service)" "$ddns_rc" 3 \
         "${ddns_verify_output}${journal_output:+$'\n'$journal_output}"
   fi
   ddns_inflight_unit=""
   kill "$follower_pid" 2>/dev/null || true
   wait "$follower_pid" 2>/dev/null || true
   follower_pid=""
   printf "DDNS verified: %s -> %s\n" "$DDNS_FQDN" "$PUBLIC_IP"
   printf 'ssh %s "sudo systemctl start strimserver.service"\n' "$DDNS_FQDN"
else
   printf "DDNS disabled; the box is reachable by public IP only.\n"
   printf 'ssh %s "sudo systemctl start strimserver.service"\n' "$PUBLIC_IP"
fi
# Prefer the DDNS FQDN whenever it is available; fall back to the public IP.
ENCODER_HOST="${DDNS_FQDN:-$PUBLIC_IP}"
# D28: emit the encoder command on stderr (the operator's terminal), NOT on
# stdout: stdout is the tee'd deploy-log sink, so the passphrase must not touch
# it. The log therefore names only the 0600 passphrase file above.
print_encoder_command() {
   printf "configure-local-encoder.zsh --strimserver-host %s --passphrase %s\n\n" "$ENCODER_HOST" "$SRT_READ_PASSPHRASE"
}
print_encoder_command >&2

# --- success-only cleanup ----------------------------------------------------
# Reached only after every deploy step above succeeded, so a failed run keeps
# its payload for a retry. Best-effort (cannot fail the deploy) but loud.
printf "cleaning up deployment payloads...\n"
for leftover in "$DEPLOY_ROOT/lib/nvidia.sh" "$DEPLOY_ROOT/lib/deploy.sh" "$DEPLOY_ROOT/deploy.sh"; do
   rm -f "$leftover" 2>/dev/null || printf '*** WARNING: could not remove %s ***\n' "$leftover" >&2
done
if [ -d "$DEPLOY_ROOT/lib" ] && ! rmdir "$DEPLOY_ROOT/lib" 2>/dev/null; then
   printf '*** WARNING: could not remove directory %s ***\n' "$DEPLOY_ROOT/lib" >&2
fi

# M2 is literally the last output line, followed only by exit 0.
if [ "$ENABLE_DDNS" = "true" ]; then
   printf 'M2: DDNS verified, deploy complete (%ss)\n' "$((SECONDS - DEPLOY_START_SECONDS))"
else
   printf 'M2: deploy complete (DDNS disabled)\n'
fi
exit 0
