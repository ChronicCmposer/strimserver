#!/usr/bin/env bash
# deploy_rust_fake_host_test.sh -- Rust v2 fake-host deploy coverage (D31) plus the
# EF2/D29 secure-path preflight refusal (D29/D30/EF6).
#
# The v2 bundle ships ONE strimserver-container.tar and a unit that launches
# strimserver:latest with a CDI device. This test proves deploy.sh takes that
# branch (not the v1 controller/ffmpeg/mediamtx fallback), renders the unit,
# generates the CDI spec on amd64 and arm64, and cleans the payload. It also
# proves a tool missing from sudo's secure_path fails closed before the deploy
# lock/log mutate the host, with the probe rc and captured output in the error.
#
# Runs against testutil_fake_gpu.sh's deploy sandbox, so no root or /mnt/nvme.
set -uo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
deploy_sh="$script_dir/../deploy.sh"
# shellcheck source=../testutil_fake_gpu.sh disable=SC1091
source "$script_dir/../testutil_fake_gpu.sh"

failures=0
check() {
  local desc="$1"
  shift
  if "$@"; then
    printf 'ok: %s\n' "$desc"
  else
    printf 'FAIL: %s\n' "$desc" >&2
    failures=$((failures + 1))
  fi
}
has_call() { grep -Eq "$1" "${FAKE_GPU_CALLS:?}"; }
has_call_not() { ! grep -Eq "$1" "${FAKE_GPU_CALLS:?}"; }
not_in_file() { ! grep -qF -- "$1" "$2"; }
count_calls() { grep -Ec "$1" "${FAKE_GPU_CALLS:?}" || true; }

begin_case() {
  case_tmp="$(mktemp -d)"
  case_out="$case_tmp/deploy.out"
  case_path="$PATH"
  export FAKE_RPM_INSTALLED=1 FAKE_MODULES="nvidia nvidia_uvm" \
    FAKE_PROC_VERSION=620.70.06 FAKE_REPORTED_DRIVER=620.70.06
  fake_gpu_install
  fake_deploy_install
  # The Bazel sandbox PATH does not include every host tool (e.g. /usr/sbin).
  # Supply no-op shims for tools the preflight requires but this sandbox lacks;
  # real hosts have them and the preflight itself is exercised separately.
  local tool_dir="$case_tmp/preflight-tools" tool
  mkdir -p "$tool_dir"
  for tool in sudo sh timeout pgrep flock install mountpoint systemctl ctr \
      hostnamectl hostname journalctl mktemp tee date uname ls tail head rm mv \
      chmod chown grep sed awk tr cat realpath find cmp cp dirname stat \
      lsmod modinfo rpm nvidia-smi curl wget tar usermod sha256sum which \
      nvidia-ctk; do
    if ! command -v "$tool" >/dev/null 2>&1; then
      printf '#!/bin/sh\nexit 0\n' >"$tool_dir/$tool"
      chmod +x "$tool_dir/$tool"
    fi
  done
  PATH="$tool_dir:$PATH"
  export PATH
  fake_deploy_seed_baseline
}

end_case() {
  fake_deploy_cleanup
  fake_gpu_cleanup
  PATH="$case_path"
  rm -rf "$case_tmp"
  unset NVIDIA_PROC_VERSION_FILE NVIDIA_DEVICE_NODE NVIDIA_STAGE_DIR \
    NVIDIA_FIRMWARE_ROOT NVIDIA_RESUME_MARKER SUDO FAKE_ARCH FAKE_PROC_VERSION \
    FAKE_REPORTED_DRIVER FAKE_RPM_INSTALLED FAKE_MODULES FAKE_PUBLIC_IP \
    FAKE_CTR_DELAY FAKE_CTR_FAIL_IMAGE FAKE_GPU_BINDIR FAKE_GPU_CALLS \
    FAKE_GPU_STATE FAKE_DNF_ARGV FAKE_PROC_FILE FAKE_SUDO_ACTIVE \
    FAKE_DEPLOY_BINDIR FAKE_DEPLOY_ROOT FAKE_SYSROOT FAKE_DEPLOY_SLEEP_LOG \
    FAKE_CTR_STARTS FAKE_CTR_IMAGES FAKE_CTR_CONTROLLER_REF FAKE_MOUNTPOINT_RC FAKE_CONTAINERD_ACTIVE \
    FAKE_CONTAINERD_START_RC FAKE_CONTAINERD_STAY_INACTIVE \
    FAKE_DDNS_START_RC FAKE_DDNS_VERIFY_START_RC FAKE_DDNS_STOP_RC \
    FAKE_SYSTEMCTL_BLOCK_SECONDS FAKE_INVOCATION_ID DEPLOY_M1_ELAPSED_OVERRIDE \
    DEPLOY_ROOT DEPLOY_LOGS_ROOT DEPLOY_LOCK_FILE 2>/dev/null || true
}

seed_v2_payload() {
  local root="$FAKE_DEPLOY_ROOT"
  rm -f "$root"/controller-container.tar "$root"/ffmpeg-container.tar \
    "$root"/mediamtx-container.tar
  : >"$root/strimserver-container.tar"
  cat >"$root/strimserver.service" <<'UNIT'
[Unit]
Description=Strimserver
[Service]
ExecStart=/usr/bin/ctr -n strimserver run --device __GPU_CDI_DEVICE__ strimserver:latest strimserver
UNIT
}

run_deploy() {
  local rc
  ( cd "$FAKE_DEPLOY_ROOT" && bash "$deploy_sh" ) >"$case_out" 2>&1
  rc=$?
  printf '%s' "$rc"
}

# Resolve a repo-relative data file both under `bazel test` and from a checkout.
resolve_repo_file() {
  local rel="$1"
  if [ -n "${TEST_SRCDIR:-}" ] && [ -n "${TEST_WORKSPACE:-}" ] \
        && [ -f "$TEST_SRCDIR/$TEST_WORKSPACE/$rel" ]; then
    printf '%s\n' "$TEST_SRCDIR/$TEST_WORKSPACE/$rel"
  elif [ -f "$script_dir/../../../$rel" ]; then
    printf '%s\n' "$script_dir/../../../$rel"
  fi
}

# Read a quoted VALUE from an env file (first match).
env_value() {
  local name="$1" file="$2"
  sed -n "s/^$name=\"\\(.*\\)\"\$/\\1/p" "$file" | head -n 1
}

# True when the fake-ctr `images tag` for this short ref is immediately
# followed by an `images ls -q` (the helper's post-tag verification). The
# per-case expected ls count below also proves each image got its own verify,
# so a missing verify cannot hide behind the next image's probe.
tag_verified() {
  local short_ref="$1" tag_line next_ctr
  tag_line="$(grep -nE '^ctr .* images tag ' "${FAKE_GPU_CALLS:?}" \
    | grep -F -- "$short_ref" | head -n 1 | cut -d: -f1)"
  [ -n "$tag_line" ] || return 1
  next_ctr="$(awk -v start="$tag_line" \
    'NR > start && /^ctr / { print; exit }' "${FAKE_GPU_CALLS:?}")"
  case "$next_ctr" in
    *'images ls -q'*) return 0 ;;
    *) return 1 ;;
  esac
}

# Number of fake-ctr `images ls -q` probes. Each tag_short_image call makes
# exactly one pre-tag probe and one post-tag verification, so a full deploy has
# 2 * (number of imported images) of them.
ctr_ls_count() {
  grep -Ec '^ctr -n strimserver images ls -q$' "${FAKE_GPU_CALLS:?}" || true
}

# --- case 1: v2 import/render/cleanup ----------------------------------------
v2_import_case() {
  export FAKE_ARCH=x86_64
  begin_case
  seed_v2_payload
  local rc
  rc="$(run_deploy)"
  if [ "$rc" -ne 0 ]; then
    printf '\n--- deploy output (rc=%s) ---\n' "$rc" >&2
    cat "$case_out" >&2
  fi

  check "v2: deploy.sh exits 0" test "$rc" -eq 0
  check "v2: imports the single strimserver tar" \
    test "$(count_calls '^sudo ctr -n strimserver i import strimserver-container[.]tar')" -eq 1
  # shellcheck disable=SC2016 # $1 is passed to the child bash
  check "v2: does not import the v1 controller/ffmpeg/mediamtx tars" \
    bash -c '! grep -Eq "i import (controller|ffmpeg|mediamtx)-container[.]tar" "$1"' \
    _ "$FAKE_GPU_CALLS"
  check "v2: renders the host CDI device into the unit" \
    grep -q -- '--device nvidia.com/gpu=0' \
    "$FAKE_SYSROOT/etc/systemd/system/strimserver.service"
  # shellcheck disable=SC2016 # $1 is passed to the child bash
  check "v2: leaves no build-time placeholder in the installed unit" \
    bash -c '! grep -qE "__GPU_CDI_DEVICE__|__IMAGE__|__CONTAINER__" "$1"' \
    _ "$FAKE_SYSROOT/etc/systemd/system/strimserver.service"
  check "v2: installed unit launches strimserver:latest in container strimserver" \
    grep -q 'strimserver:latest strimserver' \
    "$FAKE_SYSROOT/etc/systemd/system/strimserver.service"
  check "v2: removes the bundled unit member" test ! -e "$FAKE_DEPLOY_ROOT/strimserver.service"
  check "v2: creates the short image tag the unit launches" \
    has_call 'ctr -n strimserver images tag --local .*strimserver:latest'
  check "v2: removes the imported image tar" test ! -e "$FAKE_DEPLOY_ROOT/strimserver-container.tar"
  local passphrase deploy_log
  passphrase="$(cat "$FAKE_DEPLOY_ROOT/srt-passphrase")"
  # shellcheck disable=SC2012 # deploy log basenames are controlled timestamps
  deploy_log="$(ls -1t "$FAKE_DEPLOY_ROOT"/logs/deploy-*.log | head -1)"
  check "v2: passphrase is not persisted in the deploy log" \
    not_in_file "$passphrase" "$deploy_log"
  end_case
}
check "v2 fake host imports, renders and cleans up the single image" v2_import_case

# --- case 2: arm64 also generates the CDI spec (D24) -------------------------
arm64_cdi_case() {
  export FAKE_ARCH=aarch64
  begin_case
  seed_v2_payload
  local rc
  rc="$(run_deploy)"
  if [ "$rc" -ne 0 ]; then
    printf '\n--- deploy output (rc=%s) ---\n' "$rc" >&2
    cat "$case_out" >&2
  fi

  check "arm64: deploy.sh exits 0" test "$rc" -eq 0
  check "arm64: generates the JSON CDI spec" \
    has_call 'nvidia-ctk cdi generate --format=json --output=/var/run/cdi/nvidia.json'
  check "arm64: installs the /etc/cdi copy" \
    has_call 'sudo cp /var/run/cdi/nvidia.json /etc/cdi/nvidia.json'
  check "arm64: unit still asks for the CDI device" \
    grep -q -- '--device nvidia.com/gpu=0' \
    "$FAKE_SYSROOT/etc/systemd/system/strimserver.service"
  end_case
}
check "arm64 generates and installs the CDI spec the unit requests" arm64_cdi_case

# --- case 3: a tool missing from sudo secure_path fails closed (EF2/D29) -----
preflight_missing_tool_case() {
  export FAKE_ARCH=x86_64
  begin_case
  local wrapper="$case_tmp/preflight-bin"
  mkdir -p "$wrapper"
  cat >"$wrapper/sudo" <<SHIM
#!/usr/bin/env bash
if [[ "\$*" == *"wget"* ]]; then
  printf 'simulated missing wget in secure_path\n' >&2
  exit 1
fi
args=()
for a in "\$@"; do
  [ "\$a" = "-n" ] || args+=("\$a")
done
exec "\${FAKE_DEPLOY_BINDIR:?}/sudo" "\${args[@]}"
SHIM
  chmod +x "$wrapper/sudo"
  PATH="$wrapper:$PATH"
  export PATH
  local rc
  rc="$(run_deploy)"

  check "preflight: missing tool exits non-zero" test "$rc" -ne 0
  check "preflight: names the missing tool" grep -q "required host tool 'wget'" "$case_out"
  check "preflight: prints the probe return code" grep -q 'probe rc' "$case_out"
  check "preflight: captures the probe output" \
    grep -q 'simulated missing wget in secure_path' "$case_out"
  check "preflight: does not acquire the deploy lock" \
    test ! -e "$FAKE_SYSROOT/run/strimserver-deploy.lock"
  end_case
}
check "a tool missing under sudo secure_path refuses before mutation" preflight_missing_tool_case

# --- case 4: the final unit install refuses with rc + output (EF6/D47) -------
unit_install_refusal_case() {
  export FAKE_ARCH=x86_64
  begin_case
  seed_v2_payload
  local wrapper="$case_tmp/install-fail-bin"
  mkdir -p "$wrapper"
  cat >"$wrapper/sudo" <<SHIM
#!/usr/bin/env bash
if [[ "\$*" == *"install"* && "\$*" == *"/etc/systemd/system/strimserver.service"* ]]; then
  printf 'simulated unit install failure\n' >&2
  exit 1
fi
args=()
for a in "\$@"; do
  [ "\$a" = "-n" ] || args+=("\$a")
done
exec "\${FAKE_DEPLOY_BINDIR:?}/sudo" "\${args[@]}"
SHIM
  chmod +x "$wrapper/sudo"
  PATH="$wrapper:$PATH"
  export PATH
  local rc
  rc="$(run_deploy)"

  check "unit install: failure exits non-zero" test "$rc" -ne 0
  check "unit install: names the failing stage" \
    grep -q 'systemd unit install failed' "$case_out"
  check "unit install: prints the probe return code" grep -q 'probe rc 1' "$case_out"
  check "unit install: captures the failing command output" \
    grep -q 'simulated unit install failure' "$case_out"
  check "unit install: closes the captured-output fence" \
    grep -q 'end captured output' "$case_out"
  end_case
}
check "a failing final unit install refuses with rc and captured output" \
  unit_install_refusal_case

# --- case: a legacy bundle resolves its stage-image short refs (D59) --------
# The legacy Go/C bundle imports fully-qualified controller/ffmpeg/mediamtx
# tags, while the shipped env names mediamtx:latest / ffmpeg:latest. deploy.sh
# must create and verify those literal short tags so the stage containers
# resolve on real containerd. The baseline payload already seeds the three
# legacy tars and a strimserver.service unit, and no v2 strimserver tar.
legacy_stage_refs_case() {
  export FAKE_ARCH=x86_64
  begin_case
  local rc env_example mediamtx_ref ffmpeg_ref controller_short ref
  env_example="$(resolve_repo_file core/strimserver.env.example)"
  if [ -z "$env_example" ]; then
    check "legacy: shipped env example is available" false
    end_case
    return
  fi
  mediamtx_ref="$(env_value MEDIAMTX_IMAGE_NAME "$env_example")"
  ffmpeg_ref="$(env_value FFMPEG_IMAGE_NAME "$env_example")"
  controller_short="strimserver-controller-go:latest"
  rc="$(run_deploy)"
  if [ "$rc" -ne 0 ]; then
    printf '\n--- deploy output (rc=%s) ---\n' "$rc" >&2
    cat "$case_out" >&2
  fi

  check "legacy: deploy.sh exits 0" test "$rc" -eq 0
  check "legacy: does not import a v2 strimserver tar" \
    test "$(count_calls '^sudo ctr -n strimserver i import strimserver-container[.]tar')" -eq 0
  check "legacy: imports the three stage tars" \
    test "$(count_calls '^sudo ctr -n strimserver i import (controller|ffmpeg|mediamtx)-container[.]tar')" -eq 3
  check "legacy: shipped env names a mediamtx short ref" test -n "$mediamtx_ref"
  check "legacy: shipped env names an ffmpeg short ref" test -n "$ffmpeg_ref"
  for ref in "$mediamtx_ref" "$ffmpeg_ref" "$controller_short"; do
    check "legacy: creates the $ref short tag" \
      has_call "ctr -n strimserver images tag .* $ref$"
    check "legacy: verifies $ref after tagging" tag_verified "$ref"
  done
  check "legacy: every image gets a pre-tag probe and a post-tag verify" \
    test "$(ctr_ls_count)" -eq 6
  end_case
}
check "a legacy bundle creates and verifies its stage-image short refs" \
  legacy_stage_refs_case

# --- case: a missing stored ref fails loudly, not silently (D59) ------------
# A controller import whose stored ref does not match the expected variant must
# reach deploy_refuse with the stage label, probe rc and captured output, rather
# than dying silently in the extraction pipeline after "images imported!".
legacy_missing_ref_case() {
  export FAKE_ARCH=x86_64
  export FAKE_CTR_CONTROLLER_REF='docker.io/library/unrelated-controller:latest'
  begin_case
  local rc
  rc="$(run_deploy)"
  check "missing ref: deploy.sh exits non-zero" test "$rc" -ne 0
  check "missing ref: reaches deploy_refuse, not a silent exit" \
    grep -q 'controller image name probe failed' "$case_out"
  check "missing ref: prints the probe return code" \
    grep -q 'probe rc 1' "$case_out"
  check "missing ref: names the unmatched controller image" \
    grep -q 'no controller image matching' "$case_out"
  check "missing ref: captures the images list output" \
    grep -q 'unrelated-controller:latest' "$case_out"
  check "missing ref: did reach the import completion point first" \
    grep -q 'images imported!' "$case_out"
  check "missing ref: no short tags or service install after refusal" \
    has_call_not '^ctr .* images tag'
  end_case
}
check "a missing stored image ref refuses loudly" legacy_missing_ref_case

# --- case: c controller + DDNS get their derived short refs (D59) -----------
# Proves the controller regex handles the c variant and that strim-ddns is
# short-tagged when the DDNS image joins the import batch.
legacy_c_ddns_refs_case() {
  export FAKE_ARCH=x86_64
  export FAKE_CTR_CONTROLLER_REF='docker.io/library/strimserver-controller-c:latest'
  begin_case
  printf 'ENABLE_DDNS=true\nDDNS_HOST=strim\nDDNS_DOMAIN=example.com\n' \
    >"$FAKE_DEPLOY_ROOT/config/strimserver.env"
  printf 'ddns-secret\n' >"$FAKE_DEPLOY_ROOT/ddns-password"
  local rc ref
  rc="$(run_deploy)"
  if [ "$rc" -ne 0 ]; then
    printf '\n--- deploy output (rc=%s) ---\n' "$rc" >&2
    cat "$case_out" >&2
  fi

  check "c+ddns: deploy.sh exits 0" test "$rc" -eq 0
  for ref in 'strimserver-controller-c:latest' 'strim-ddns:latest'; do
    check "c+ddns: creates the $ref short tag" \
      has_call "ctr -n strimserver images tag .* $ref$"
    check "c+ddns: verifies $ref after tagging" tag_verified "$ref"
  done
  check "c+ddns: every image gets a pre-tag probe and a post-tag verify" \
    test "$(ctr_ls_count)" -eq 8
  end_case
}
check "the c controller and DDNS images are short-tagged" \
  legacy_c_ddns_refs_case

# --- EF3: the orphan-import guard must not match its own argv ----------------
ef3_guard_no_self_match_case() {
  local line cond rc
  line="$(grep -n '^if timeout -k 5 5 pgrep -f ' "$deploy_sh" | head -1 | cut -d: -f1)"
  if [ -z "$line" ]; then
    check "EF3: orphan-import guard line found" false
    return
  fi
  cond="$(sed -n "${line}p" "$deploy_sh" | sed 's/^if //; s/; then$//')"
  ( eval "$cond" ) >/dev/null 2>&1
  rc=$?
  check "EF3: orphan-import guard does not self-match its timeout argv" \
    test "$rc" -ne 0
}
check "EF3: pgrep pattern excludes its own wrapper" ef3_guard_no_self_match_case

# --- EF5: sourced helpers are bounded ---------------------------------------
ef5_bounded_case() {
  local fish="$script_dir/../fish-deploy.sh"
  local lib="$script_dir/deploy.sh"
  check "EF5: fish download has an outer and wget timeout" \
    grep -q 'timeout -k 10 300 wget --timeout=30 --tries=3' "$fish"
  # shellcheck disable=SC2016 # the literal array expansion is the assertion
  check "EF5: containerd restart is bounded inside the sourced helper" \
    grep -qF 'timeout -k 5 60 "${restart_cmd[@]}"' "$lib"
  # shellcheck disable=SC2016 # $1 is passed to the child bash
  check "EF5: deploy.sh has no unbounded ssh/curl/wget execution" \
    bash -c '! grep -nE "(^|[;&|[:space:]])(ssh|curl|wget)([[:space:]]|$)" "$1" | grep -vE "^[0-9]+:[[:space:]]*#|printf|require_host_tools|lsmod modinfo"' _ "$deploy_sh"
}
check "EF5: every sourced network/restart wait is bounded" ef5_bounded_case

# --- EF5: the sourced waits actually execute through `timeout` ------------
# The greps above prove the literals still exist; this case sources the real
# helpers under a fake toolchain and records the argv `timeout` receives, so a
# refactor that drops the wrapper around the fish download or the containerd
# restart fails even when the literal survives elsewhere in the file.
ef5_write_timeout_shim() {
  local dir="$1"
  mkdir -p "$dir"
  cat >"$dir/timeout" <<'SHIM'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${EF5_TIMEOUT_LOG:?}"
if [ "${1:-}" = "-k" ]; then
  shift 3
fi
exec "$@"
SHIM
  chmod +x "$dir/timeout"
}

ef5_bounds_execution_case() {
  local tmp log rc fish_tools ctr_tools cfg out apply_out fish_rc
  tmp="$(mktemp -d)"
  log="$tmp/timeout.log"
  : >"$log"

  # --- sourced fish download: source fish-deploy.sh under a fake toolchain ---
  fish_tools="$tmp/fish-bin"
  ef5_write_timeout_shim "$fish_tools"
  cat >"$fish_tools/wget" <<'SHIM'
#!/usr/bin/env bash
out=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -O) out="$2"; shift 2;;
    *) shift;;
  esac
done
[ -z "$out" ] || : >"$out"
exit 0
SHIM
  chmod +x "$fish_tools/wget"
  # No-op the privileged/install and download-verification side effects so
  # sourcing the script never writes /etc or /mnt/nvme; the download bound is
  # what this case asserts.
  for tool in sha256sum tar sudo; do
    printf '#!/bin/sh\nexit 0\n' >"$fish_tools/$tool"
    chmod +x "$fish_tools/$tool"
  done
  cat >"$fish_tools/rm" <<SHIM
#!/usr/bin/env bash
for a in "\$@"; do
  case "\$a" in /mnt/nvme/*) exit 0;; esac
done
exec $(command -v rm) "\$@"
SHIM
  chmod +x "$fish_tools/rm"
  printf '#!/bin/sh\nprintf "x86_64\\n"\n' >"$fish_tools/uname"
  chmod +x "$fish_tools/uname"
  mkdir -p "$tmp/fish-work"
  printf 'prompt\n' >"$tmp/fish-work/prompt_login.fish"
  ( cd "$tmp/fish-work" && \
      PATH="$fish_tools:$PATH" EF5_TIMEOUT_LOG="$log" \
      bash -c 'source "$1"' _ "$script_dir/../fish-deploy.sh" ) \
    >"$tmp/fish.out" 2>&1
  fish_rc=$?
  check "EF5: sourced fish install sources cleanly under the fake toolchain" \
    test "$fish_rc" -eq 0
  check "EF5: fish download is executed through the 300s/30s timeout bound" \
    grep -qF -- '-k 10 300 wget --timeout=30 --tries=3' "$log"

  # --- sourced containerd restart: exercise deploy_apply_containerd_config --
  ctr_tools="$tmp/containerd-bin"
  ef5_write_timeout_shim "$ctr_tools"
  cat >"$ctr_tools/sudo" <<'SHIM'
#!/usr/bin/env bash
args=()
for a in "$@"; do
  [ "$a" = "-n" ] || args+=("$a")
done
exec "${args[@]}"
SHIM
  chmod +x "$ctr_tools/sudo"
  printf '#!/bin/sh\nexit 0\n' >"$ctr_tools/systemctl"
  chmod +x "$ctr_tools/systemctl"
  cfg="$tmp/containerd.toml"
  out="$tmp/containerd.out"
  printf 'version = 2\n' >"$cfg"
  apply_out="$(
    PATH="$ctr_tools:$PATH" EF5_TIMEOUT_LOG="$log" \
      bash -c 'source "$1"; deploy_apply_containerd_config "$2" "$3" sudo "$4"' \
      _ "$script_dir/deploy.sh" "$cfg" "$out" \
      "$script_dir/../containerd-config.toml" 2>&1
  )"
  rc=$?
  check "EF5: containerd restart helper reports a changed config" \
    grep -qx 'changed' <<<"$apply_out"
  check "EF5: containerd restart is executed through the 60s timeout bound" \
    grep -qF -- '-k 5 60 sudo systemctl restart containerd.service' "$log"
  check "EF5: containerd restart helper exited 0" test "$rc" -eq 0

  rm -rf "$tmp"
}
check "EF5: sourced fish download and containerd restart run under their bounds" \
  ef5_bounds_execution_case

# --- EF8: no new AWS provisioning -------------------------------------------
ef8_no_new_aws_case() {
  # shellcheck disable=SC2016 # $n are passed to the child bash
  check "EF8: deploy path adds no IAM/log-group/quota/service-linked-role calls" \
    bash -c '! grep -nE "aws[[:space:]]+(iam|logs|service-quotas)|create-log-group|attach-role-policy|put-retention-policy" "$1" "$2" "$3" "$4"' \
    _ "$deploy_sh" "$script_dir/../setup-gpu.sh" "$script_dir/deploy.sh" "$script_dir/nvidia.sh"
  check "EF8: deploy.sh states the existing identity/CDI are reused" \
    grep -q 'reuses the existing deploy identity, CDI spec' "$deploy_sh"
}
check "EF8: v2 provisioning reuses the existing AWS identity" ef8_no_new_aws_case

if [ "$failures" -ne 0 ]; then
  printf '\n%d check(s) failed\n' "$failures" >&2
  exit 1
fi
printf '\nall v2 fake-host deploy tests passed\n'
