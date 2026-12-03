#!/usr/bin/env bash
# testutil_fake_gpu.sh -- sourceable fake NVIDIA/dnf/systemctl toolchain for
# offline tests of deploy/aws/lib/nvidia.sh and setup-gpu.sh.
#
# fake_gpu_install puts stubs first on PATH and points the recorder at a temp
# file; every stub records its argv (one call per line) to $FAKE_GPU_CALLS and
# answers the handful of commands the driver-upgrade path uses. A `sudo` shim
# is installed as `fake-sudo`: it records the argv and then `exec "$@"`, so the
# real PATH shims still answer (this is why callers pass SUDO=fake-sudo).
#
# State lives in $FAKE_GPU_STATE so a fake `dnf install` can change the driver
# version that the re-verify step observes, a fake `modprobe`/`rmmod` can move
# modules in/out of the loaded set, and a fake `systemctl stop` can flip the
# DCGM units inactive:
#   driver_version  on-disk/rpm/modinfo version (what a package install writes)
#   rpm_installed   1 when `rpm -q nvidia-open` should succeed
#   modules         newline list of loaded nvidia modules
#   dcgm_active / dcgm_exporter_active   1 when the unit is active
#   kmod_variant    "kmod" or "dkms"
#
# The loaded driver is modelled separately from the on-disk driver: the proc
# version file ($FAKE_PROC_FILE) is rewritten by `modprobe` from driver_version
# and removed by `rmmod`. That is what lets tests distinguish "disk is 620 but
# the running kernel still has 595" from "the kernel actually reloaded".
#
# Response knobs (read at call time, so tests may change them mid-run):
#   FAKE_REPORTED_DRIVER      initial on-disk driver (default 620.70.06;
#                             set to "" for a host with no detectable driver)
#   FAKE_PROC_VERSION         initial loaded version. When the variable is SET
#                             and empty, no proc file exists (unloaded host).
#                             When unset, the proc file starts at
#                             FAKE_REPORTED_DRIVER (a loaded host).
#   FAKE_PROC_VERSION_STUCK   1 -> modprobe/rmmod never touch the proc file
#   FAKE_COMPUTE_CAP          compute_cap reported by nvidia-smi (default 7.5)
#   FAKE_DNF_RC               rc for `dnf install` (offline) (default 0)
#   FAKE_DNF_DOWNLOADONLY_RC  rc for `dnf install --downloadonly` (default 0)
#   FAKE_DNF_EMPTY            1 -> a downloadonly call exits 0 but writes no RPMs
#                             (applied after token availability; overrides
#                             FAKE_DNF_DOWNLOADONLY_RC)
#   FAKE_OPTIONAL_DOWNLOAD_RC rc for a downloadonly call whose package token is
#                             an optional nvidia-fabricmanager/persistenced
#   FAKE_DNF_DOWNLOADONLY_CHMOD
#                             mode applied to the stage dir after a downloadonly
#                             call, modelling a transaction that leaves the leaf
#                             root-only again
#   FAKE_CHMOD_RC             nonzero rc for stage-targeted `chmod`; a recording
#                             fake `chmod` delegates to FAKE_REAL_CHMOD otherwise
#   FAKE_VERSIONLOCK_CP_RC    nonzero rc for a `cp` that writes a
#                             *.nvidia-upgrade.* versionlock backup
#   FAKE_VERSIONLOCK_TEE_RC   nonzero rc for a `tee` that writes a versionlock
#                             file (simulates a failed filtered write)
#   FAKE_DNF_STAGE_STDERR     text emitted on stderr by a downloadonly call
#                             (models captured DNF lock/stale-metadata errors)
#   FAKE_RPM_UNREADABLE       1 -> `rpm -K`/`-qlp`/`-qp` fail without a readable
#                             target (root-safe simulation of an access denial)
#   FAKE_DNF_CLOSURE_INCOMPLETE 1 -> stage writes only the nvidia-open meta RPM
#   FAKE_DNF_KEY_MISSING      1 -> `rpm --import` and `rpm -K` fail
#   FAKE_PKG_AVAILABLE        0 -> `dnf install --downloadonly` fails
#   FAKE_RMMOD_BUSY           1 -> `rmmod`/`modprobe -r` fail (module in use)
#   FAKE_MODPROBE_RM_PARTIAL  module name -> `modprobe -r <module>` removes that
#                             module from the loaded set but returns non-zero,
#                             modelling a softdep target removed while a held
#                             dependency blocks pruning. A later `rmmod` on the
#                             removed module then fails as "not loaded".
#   FAKE_SMI_RC               rc for nvidia-smi (default 0)
#   FAKE_SMI_MISSING          1 -> do not install an nvidia-smi shim at all
#   FAKE_RPM_INSTALLED        1 -> `rpm -q nvidia-open` succeeds
#   FAKE_RUN_MANAGED          1 -> modinfo reports a version with no RPM
#   FAKE_MODINFO_REQUIRES_ROOT 1 -> `modinfo` fails unless invoked through
#                             fake-sudo (FAKE_SUDO_ACTIVE=1), modelling a
#                             modules.dep index readable only by root
#   FAKE_UNINSTALL_RC         rc for `nvidia-uninstall` (default 0)
#   FAKE_MODPROBE_RC          rc for `modprobe` (default 0)
#   FAKE_DNF_UPGRADES_DRIVER  0 -> offline install leaves the on-disk driver
#   FAKE_HOLDER               1 -> `fuser` reports a /dev/nvidia* holder
#   FAKE_MODULE_LOADED        1 -> initial module set includes nvidia (default 1)
#   FAKE_MODULES              explicit space-separated initial module set
#   FAKE_STRIMSERVER_ACTIVE   1 -> `systemctl is-active strimserver.service`
#   FAKE_FABRICMANAGER_UNIT   1 -> `systemctl cat nvidia-fabricmanager.service`
#                                 (default 0: absent on a T4/g4dn host)
#   FAKE_FABRICMANAGER_ACTIVE 1 -> nvidia-fabricmanager active initially (default 0)
#   FAKE_PERSISTENCED_UNIT    1 -> `systemctl cat nvidia-persistenced.service`
#                                 (default 1: present on the real ML AMIs)
#   FAKE_PERSISTENCED_ACTIVE  1 -> nvidia-persistenced active initially (default 1)
#   FAKE_*_WAS_ACTIVE         seed alias for the resumed-run state files
#   FAKE_FABRICMANAGER_FRAGMENT / FAKE_PERSISTENCED_FRAGMENT
#                             FragmentPath returned by `systemctl show`
#   FAKE_UNIT_OWNER_FABRICMANAGER / FAKE_UNIT_OWNER_PERSISTENCED
#                             full NEVRA printed by `rpm -qf <fragment>`
#                             (empty, the default, means "not RPM-owned")
#   FAKE_DCGM_UNIT            1 -> `nvidia-dcgm.service` exists
#   FAKE_DCGM_EXPORTER_UNIT   1 -> `nvidia-dcgm-exporter.service` exists
#   FAKE_DCGM_ACTIVE          1 -> nvidia-dcgm active initially
#   FAKE_DCGM_EXPORTER_ACTIVE 1 -> nvidia-dcgm-exporter active initially
#   FAKE_DCGM_STUCK           1 -> stop leaves nvidia-dcgm active
#   FAKE_DCGM_EXPORTER_STUCK  1 -> stop leaves nvidia-dcgm-exporter active
#   FAKE_ARCH                 uname -m value (default x86_64)
#   FAKE_KERNEL_RELEASE       uname -r value
#   FAKE_NEVRA                value printed by `rpm -qp --qf '%{NEVRA}'`
#   FAKE_KERNEL_MODULE_VARIANT  "kmod" (default) or "dkms"
#   FAKE_DKMS_STATUS          `dkms status` output
#   FAKE_DKMS_RC              rc for `dkms` (default 0)
#   FAKE_DKMS_STATUS_RC       rc for `dkms status` only (default FAKE_DKMS_RC)
#   FAKE_DKMS_REMOVE_RC       rc for `dkms remove` only (default FAKE_DKMS_RC)
#   FAKE_DKMS_RPM             1 -> `rpm -q nvidia-open-dkms` succeeds
#   FAKE_DKMS_PAYLOAD         1 -> a staged DKMS RPM carries `dkms.conf` and no
#                                 prebuilt `.ko` (default: legacy `.ko` payload)
#   FAKE_DKMS_CONF_MISSING    1 -> the staged DKMS payload omits `dkms.conf`
#   FAKE_DKMS_TOOL_MISSING    1 -> remove the `dkms` shim from PATH
#   FAKE_DKMS_BUILD_RC        rc for `dkms build`/`dkms install` only (default
#                             FAKE_DKMS_RC); models a source build that fails
#   FAKE_DKMS_ADD_STDOUT      default 1 -> `dkms add` prints the real
#                             "Creating symlink ..." line on stdout
#   FAKE_DKMS_BUILD_STDOUT    text a failing `dkms build` emits on stdout
#   FAKE_DKMS_BUILD_STDERR    text a failing `dkms build` emits on stderr
#                             (default a generic "Build of ... failed" line)
#   FAKE_DKMS_MAKE_LOG        text written to
#                             $NVIDIA_DKMS_LIB_ROOT/<name>/<version>/build/make.log
#                             by a `dkms build` invocation
#   NVIDIA_DKMS_SRC_ROOT      root the fake `dkms` reads for a registered source
#                             tree (tests redirect it into the case temp dir)
#   FAKE_DKMS_SOURCE_LAYOUT   factory source layout materialised by
#                             `rpm2cpio`/`cpio`: "nvidia-open" (default, legacy)
#                             or "nvidia" (new package name). Selects the
#                             `/usr/src/<layout>-<version>` directory name and
#                             the default dkms.conf PACKAGE_NAME.
#   FAKE_DKMS_PACKAGE_NAME    PACKAGE_NAME written into the materialised
#                             dkms.conf; defaults to the layout name. An explicit
#                             empty value omits the key (models a malformed
#                             factory conf). `dkms add|build` rejects a token
#                             whose name/version differ from dkms.conf.
#   FAKE_DKMS_PACKAGE_VERSION PACKAGE_VERSION written into the materialised
#                             dkms.conf (default 620.70.06)
#   FAKE_DKMS_CLEANUP_RC      rc for an UNPRIVILEGED cleanup `rm` of a temp
#                             extraction tree. A clean unprivileged removal
#                             prints "Permission denied" and exits this rc, so
#                             tests can prove the library cleans up through
#                             $SUDO. A sudo-invoked rm (fake-sudo sets
#                             FAKE_SUDO_ACTIVE=1) always succeeds.
#   FAKE_DKMS_EXTRACT_MODE    mode applied to the extracted `/usr` tree after
#                             `cpio`, modelling a root-owned extract created
#                             under umask 077. Use `000` to make it genuinely
#                             inaccessible to the non-root deploying user until
#                             the library normalizes the tree with
#                             `chmod -R a+rX`. Unset leaves normal perms.
#   FAKE_DKMS_CHMOD_RC        rc for the extraction-tree `chmod -R a+rX` only;
#                             stage-tree chmods still honour FAKE_CHMOD_RC. A
#                             nonzero rc exercises the new fail-closed
#                             normalization branch (cleanup must still be
#                             sudo-routed).
#   The fake `dkms build` refuses to run unless the module source exists under
#   $NVIDIA_DKMS_SRC_ROOT and was registered by `dkms add` (or is already in
#   `dkms status`); `rpm2cpio`/`cpio` only populate that tree for a staged DKMS
#   source RPM. Both `/usr/src/nvidia-<version>` (PACKAGE_NAME=nvidia) and
#   `/usr/src/nvidia-open-<version>` (PACKAGE_NAME=nvidia-open) are valid.
#   FAKE_STAGE_INCLUDE_DKMS   1 -> the staged closure also contains a `dkms` RPM
#   FAKE_STAGE_INCLUDE_BUILD_PREREQS 1 -> the staged closure also contains the
#                             `dkms`, `kernel-devel-<kernel>` and
#                             `kernel-headers-<kernel>` RPMs
#   FAKE_STAGE_INCLUDE_KERNEL_PREREQS 1 -> the staged closure also contains the
#                             configured kernel devel/headers RPMs (AL2023
#                             `kernel6.12-*` names by default)
#   FAKE_KERNEL_PREREQ_FLAVOR "legacy" (default) or "al2023": the package
#                             naming scheme installed on the fake host and used
#                             for the staged prerequisites. Legacy names are
#                             `kernel-devel-<kernel>`/`kernel-headers-<kernel>`;
#                             AL2023 names are
#                             `kernel6.12-devel-<kernel>`/`kernel6.12-headers-<kernel>`.
#   FAKE_KERNEL_PREREQ_PREFIX explicit package prefix override for the staged
#                             devel/headers RPMs (default: `kernel` or
#                             `kernel6.12` from FAKE_KERNEL_PREREQ_FLAVOR)
#   FAKE_KERNEL_PREREQ_PKG_INSTALLED 0 -> neither devel nor headers RPM is
#                             installed on the fake host (overrides the legacy
#                             FAKE_KERNEL_*_MISSING knobs)
#   FAKE_KERNEL_BUILD_ROOT    filesystem root that models absolute /usr/src and
#                             /lib/modules lookups (default:
#                             $FAKE_GPU_STATE/kernel-root). A recording `test`
#                             shim maps those two prefixes under it so helpers
#                             that probe the real absolute paths stay hermetic.
#   FAKE_KERNEL_BUILD_TREE_PRESENT 1 -> create the running kernel's build tree
#                             even when its packages are absent; 0 -> never
#                             create it. Unset derives it from the devel/headers
#                             package state (both installed => tree present).
#   FAKE_REPOQUERY_KERNEL_DEVEL / FAKE_REPOQUERY_KERNEL_HEADERS
#   FAKE_REPOQUERY_KERNEL6_12_DEVEL / FAKE_REPOQUERY_KERNEL6_12_HEADERS
#                             newline-separated `<version>-<release>` rows for
#                             the matching `dnf repoquery --available` candidate
#   FAKE_DNF_DKMS_INSTALL_REGISTERS 1 -> the offline driver install of a DKMS
#                             payload makes `dkms status` report
#                             nvidia-open/620.70.06 for the running kernel
#                             (real `%post` behaviour), after the pre-build proof
#   FAKE_KERNEL_HEADERS_MISSING 1 -> `rpm -q kernel-headers-$(uname -r)` fails
#                             until a staged kernel-headers RPM is installed
#   FAKE_KERNEL_DEVEL_MISSING   1 -> `rpm -q kernel-devel-$(uname -r)` fails
#                             until a staged kernel-devel RPM is installed
#   FAKE_REPOQUERY_FABRICMANAGER / FAKE_REPOQUERY_PERSISTENCED
#                             newline-separated `<version>-<release>` rows for
#                             `dnf repoquery` (empty means "not available")
#   FAKE_REPOQUERY_RC         rc for `dnf repoquery` (default 0)
#   FAKE_FABRICMANAGER_START_RC / FAKE_PERSISTENCED_START_RC
#                             rc for `systemctl start <unit>` (default 0)
#   FAKE_PAYLOAD_MISSING_MODULE 1 -> `rpm -qlp` omits the running-kernel .ko
#   FAKE_STAGE_INCLUDE_SELINUX 1 -> the staged el9 closure also contains
#                             `nvidia-driver-selinux-0.1-3.el9.noarch.rpm`
#                             (an independently-versioned policy package)
#   FAKE_SELINUX_PAYLOAD_HAS_DRIVER 1 -> `rpm -qlp` lists a `.ko`/`libnvidia*.so`
#                             path for the SELinux fixture (negative exemption
#                             test); default is policy/license paths only
#
# The fake `rpm -qp` answers the header query forms `%{NAME}`/`%{name}`,
# `%{VERSION}`/`%{version}`, `%{RELEASE}`/`%{release}`, `%{ARCH}`/`%{arch}`,
# and `%{NEVRA}` (including multi-field query formats). Versions may have one,
# two, or three components (`[-:]([0-9]+([.][0-9]+)*)-`). Name, version,
# release, and arch default to values derived from the RPM filename.
#
# Per-file header overrides live at
#   $FAKE_GPU_STATE/rpm_headers/<basename>
# and are `key=value` lines using the keys `name`, `version`, `release`,
# `arch`, and `rc`. Precedence is override > filename-derived > default. An
# explicit empty value (e.g. `name=`) forces empty output. A nonzero `rc`
# prints the resolved output and then exits with that status, so both
# nonzero-with-output and empty-output failures can be modelled. Overrides are
# keyed by basename, so one fixture never affects another in the same directory.
#
# Not intended to be executed directly.

# Write a realistic /proc/driver/nvidia/version payload for a loaded driver.
fake_gpu_write_proc() {
  local version="$1" file="${FAKE_PROC_FILE:?fake_gpu_install must run first}"
  printf 'NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  %s  Release Build\n' \
    "$version" >"$file"
}

fake_gpu_install() {
  # Resolve real tools before the shims shadow them; the shims and cleanup use
  # these absolute paths so they never recurse into themselves.
  FAKE_REAL_MKDIR="$(type -P mkdir)"
  FAKE_REAL_RM="$(type -P rm)"
  FAKE_REAL_CP="$(type -P cp)"
  FAKE_REAL_CHMOD="$(type -P chmod)"
  FAKE_REAL_TEE="$(type -P tee)"
  FAKE_REAL_TEST="$(type -P test)"
  export FAKE_REAL_MKDIR FAKE_REAL_RM FAKE_REAL_CP FAKE_REAL_CHMOD FAKE_REAL_TEE \
    FAKE_REAL_TEST
  FAKE_GPU_BINDIR="$(mktemp -d)"
  FAKE_GPU_CALLS="$(mktemp)"
  FAKE_DNF_ARGV="$(mktemp)"
  FAKE_GPU_STATE="$(mktemp -d)"
  export FAKE_GPU_BINDIR FAKE_GPU_CALLS FAKE_DNF_ARGV FAKE_GPU_STATE \
    FAKE_REAL_MKDIR FAKE_REAL_RM FAKE_REAL_CP FAKE_REAL_CHMOD

  # The proc file and device node are always redirected into the state dir
  # unless a test chose its own. This keeps the library hermetic.
  if [[ -z "${NVIDIA_PROC_VERSION_FILE:-}" ]]; then
    NVIDIA_PROC_VERSION_FILE="$FAKE_GPU_STATE/proc_version"
    export NVIDIA_PROC_VERSION_FILE
  fi
  FAKE_PROC_FILE="$NVIDIA_PROC_VERSION_FILE"
  export FAKE_PROC_FILE
  if [[ -z "${NVIDIA_DEVICE_NODE:-}" ]]; then
    NVIDIA_DEVICE_NODE="$FAKE_GPU_STATE/nvidia0"
    export NVIDIA_DEVICE_NODE
  fi

  printf '%s' "${FAKE_REPORTED_DRIVER-620.70.06}" >"$FAKE_GPU_STATE/driver_version"
  printf '%s' "${FAKE_RPM_INSTALLED:-0}" >"$FAKE_GPU_STATE/rpm_installed"
  printf '%s' "${FAKE_KERNEL_MODULE_VARIANT:-kmod}" >"$FAKE_GPU_STATE/kmod_variant"
  # Kernel build prerequisites are installed unless a case forces them missing.
  # A fake `dnf install <staged RPM>` flips these back on, so the library must
  # really install the staged RPMs before it can build. The flavour selects
  # which package names answer `rpm -q`; AL2023 uses kernel6.12-* names.
  local prereq_flavor="${FAKE_KERNEL_PREREQ_FLAVOR:-legacy}"
  local prereq_prefix="${FAKE_KERNEL_PREREQ_PREFIX:-}"
  local prereq_devel prereq_headers prereq_kernel
  case "$prereq_flavor" in
    al2023) : "${prereq_prefix:=kernel6.12}" ;;
    legacy|"") : "${prereq_prefix:=kernel}" ;;
    *) : "${prereq_prefix:=kernel}" ;;
  esac
  printf '%s' "$prereq_flavor" >"$FAKE_GPU_STATE/kernel_prereq_flavor"
  printf '%s' "$prereq_prefix" >"$FAKE_GPU_STATE/kernel_prereq_prefix"

  prereq_devel=1
  prereq_headers=1
  [[ "${FAKE_KERNEL_DEVEL_MISSING:-0}" == "1" ]] && prereq_devel=0
  [[ "${FAKE_KERNEL_HEADERS_MISSING:-0}" == "1" ]] && prereq_headers=0
  if [[ "${FAKE_KERNEL_PREREQ_PKG_INSTALLED:-1}" == "0" ]]; then
    prereq_devel=0
    prereq_headers=0
  fi
  printf '%s' "$prereq_devel" >"$FAKE_GPU_STATE/kernel_devel"
  printf '%s' "$prereq_headers" >"$FAKE_GPU_STATE/kernel_headers"

  # Model the running kernel's build tree under an override root. The `test`
  # shim maps /usr/src and /lib/modules lookups here, so the library's absolute
  # probes never touch the test host. When the knob is unset, the tree follows
  # the package state (both prerequisites installed => tree present).
  FAKE_KERNEL_BUILD_ROOT="${FAKE_KERNEL_BUILD_ROOT:-$FAKE_GPU_STATE/kernel-root}"
  export FAKE_KERNEL_BUILD_ROOT
  prereq_kernel="${FAKE_KERNEL_RELEASE:-5.10.240-217.935.amzn2.x86_64}"
  if [[ "${FAKE_KERNEL_BUILD_TREE_PRESENT:-}" == "1" ]] \
      || [[ "${FAKE_KERNEL_BUILD_TREE_PRESENT:-}" != "0" \
        && "$prereq_devel" == "1" && "$prereq_headers" == "1" ]]; then
    "$FAKE_REAL_MKDIR" -p "$FAKE_KERNEL_BUILD_ROOT/usr/src/kernels/$prereq_kernel"
    : >"$FAKE_KERNEL_BUILD_ROOT/usr/src/kernels/$prereq_kernel/Makefile"
    "$FAKE_REAL_MKDIR" -p "$FAKE_KERNEL_BUILD_ROOT/lib/modules/$prereq_kernel/build"
  fi
  "$FAKE_REAL_MKDIR" -p "$FAKE_GPU_STATE/dkms"

  # Factory DKMS source layout and identity. The layout names the source
  # directory (`nvidia-<version>` vs the legacy `nvidia-open-<version>`); the
  # optional PACKAGE_NAME/PACKAGE_VERSION knobs define what the materialised
  # dkms.conf says and therefore the identity the library must derive.
  local dkms_layout="${FAKE_DKMS_SOURCE_LAYOUT:-nvidia-open}"
  local dkms_pkg_name dkms_pkg_version dkms_identity_name
  case "$dkms_layout" in
    nvidia|nvidia-open) ;;
    *)
      printf 'fake_gpu_install: unknown FAKE_DKMS_SOURCE_LAYOUT=%s\n' "$dkms_layout" >&2
      return 1
      ;;
  esac
  if [[ -n "${FAKE_DKMS_PACKAGE_NAME+x}" ]]; then
    dkms_pkg_name="$FAKE_DKMS_PACKAGE_NAME"
  else
    dkms_pkg_name="$dkms_layout"
  fi
  dkms_pkg_version="${FAKE_DKMS_PACKAGE_VERSION:-620.70.06}"
  dkms_identity_name="${dkms_pkg_name:-$dkms_layout}"
  printf '%s' "$dkms_layout" >"$FAKE_GPU_STATE/dkms_source_layout"
  printf '%s' "$dkms_pkg_name" >"$FAKE_GPU_STATE/dkms_package_name"
  printf '%s' "$dkms_pkg_version" >"$FAKE_GPU_STATE/dkms_package_version"
  printf '%s/%s\n' "$dkms_identity_name" "$dkms_pkg_version" \
    >"$FAKE_GPU_STATE/dkms_install_identity"

  printf '0' >"$FAKE_GPU_STATE/dcgm_active"
  printf '0' >"$FAKE_GPU_STATE/dcgm_exporter_active"
  [[ "${FAKE_DCGM_ACTIVE:-0}" == "1" ]] && printf '1' >"$FAKE_GPU_STATE/dcgm_active"
  [[ "${FAKE_DCGM_EXPORTER_ACTIVE:-0}" == "1" ]] && printf '1' >"$FAKE_GPU_STATE/dcgm_exporter_active"
  # Optional NVIDIA units keep their own per-unit state files so a fake
  # `systemctl start|stop` is observable by a later `is-active`. Preserve the
  # real-host defaults: persistenced exists and is active; fabricmanager is
  # absent/inactive on a T4/g4dn host. FAKE_*_WAS_ACTIVE seeds a resumed run.
  printf '%s' "${FAKE_FABRICMANAGER_WAS_ACTIVE:-${FAKE_FABRICMANAGER_ACTIVE:-0}}" \
    >"$FAKE_GPU_STATE/fabricmanager_active"
  printf '%s' "${FAKE_PERSISTENCED_WAS_ACTIVE:-${FAKE_PERSISTENCED_ACTIVE:-1}}" \
    >"$FAKE_GPU_STATE/persistenced_active"
  : >"$FAKE_GPU_STATE/modules"
  if [[ -n "${FAKE_MODULES:-}" ]]; then
    for m in $FAKE_MODULES; do printf '%s\n' "$m" >>"$FAKE_GPU_STATE/modules"; done
  elif [[ "${FAKE_MODULE_LOADED:-1}" == "1" ]]; then
    printf 'nvidia\n' >>"$FAKE_GPU_STATE/modules"
  fi
  : >"$NVIDIA_DEVICE_NODE"

  if [[ -n "${FAKE_PROC_VERSION+x}" ]]; then
    if [[ -n "$FAKE_PROC_VERSION" ]]; then
      fake_gpu_write_proc "$FAKE_PROC_VERSION"
    else
      "$FAKE_REAL_RM" -f "$FAKE_PROC_FILE"
    fi
  else
    fake_gpu_write_proc "$(cat "$FAKE_GPU_STATE/driver_version" 2>/dev/null)"
  fi

  # --- nvidia-smi -----------------------------------------------------------
  cat >"$FAKE_GPU_BINDIR/nvidia-smi" <<'SHIM'
#!/usr/bin/env bash
printf 'nvidia-smi %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
rc="${FAKE_SMI_RC:-0}"
[[ "$rc" == "0" ]] || exit "$rc"
v="$(cat "$FAKE_GPU_STATE/driver_version" 2>/dev/null)"
case "$*" in
  *driver_version*compute_cap*|*compute_cap*driver_version*)
                    [[ -n "$v" ]] || exit 1
                    printf '%s, %s\n' "$v" "${FAKE_COMPUTE_CAP:-7.5}" ;;
  *driver_version*) [[ -n "$v" ]] || exit 1; printf '%s\n' "$v" ;;
  *compute_cap*)    printf '%s\n' "${FAKE_COMPUTE_CAP:-7.5}" ;;
  *)                [[ -n "$v" ]] || exit 1
                    printf 'Fake NVIDIA-SMI\nDriver Version: %s\n' "$v" ;;
esac
SHIM

  # --- nvidia-uninstall -----------------------------------------------------
  cat >"$FAKE_GPU_BINDIR/nvidia-uninstall" <<'SHIM'
#!/usr/bin/env bash
printf 'nvidia-uninstall %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
exit "${FAKE_UNINSTALL_RC:-0}"
SHIM

  # --- dnf ------------------------------------------------------------------
  # Dispatch on the SUBCOMMAND TOKEN, never substring order: `install
  # --downloadonly` is the stage, `install` is the offline install, and the
  # legacy `download` verb is still answered for old call sites. The full argv
  # is also recorded one token per line in $FAKE_DNF_ARGV for exact flag checks.
  cat >"$FAKE_GPU_BINDIR/dnf" <<'SHIM'
#!/usr/bin/env bash
printf 'dnf %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
for a in "$@"; do printf '%s\n' "$a" >>"${FAKE_DNF_ARGV:-/dev/null}"; done

stage_dest=""
has_downloadonly=0
has_allowerasing=0
repoquery_arch=""
qf_fmt=""
declare -a pos=()
args=("$@")
i=0
while (( i < ${#args[@]} )); do
  a="${args[$i]}"
  case "$a" in
    --destdir|--arch|--qf|--queryformat)
      val="${args[$((i + 1))]:-}"
      case "$a" in
        --destdir) stage_dest="$val" ;;
        --arch) repoquery_arch="$val" ;;
        --qf|--queryformat) qf_fmt="$val" ;;
      esac
      i=$((i + 2))
      continue
      ;;
  esac
  [[ "$a" == "--downloadonly" ]] && has_downloadonly=1
  [[ "$a" == "--allowerasing" ]] && has_allowerasing=1
  case "$a" in
    -*) ;;
    *) pos+=("$a") ;;
  esac
  i=$((i + 1))
done
subcmd="${pos[0]:-}"
positionals=("${pos[@]:1}")

# An explicitly requested token is available only when its base name is in the
# configured set. The required nvidia-open meta is gated by FAKE_PKG_AVAILABLE;
# each optional package has its own repoquery result so a missing optional
# package can never make the required stage look unavailable.
token_available() {
  case "$1" in
    nvidia-open-*|nvidia-open) [[ "${FAKE_PKG_AVAILABLE:-1}" == "1" ]] ;;
    nvidia-fabricmanager-*|nvidia-fabricmanager)
      [[ -n "${FAKE_REPOQUERY_FABRICMANAGER:-}" ]] ;;
    nvidia-persistenced-*|nvidia-persistenced)
      [[ -n "${FAKE_REPOQUERY_PERSISTENCED:-}" ]] ;;
    *) return 0 ;;
  esac
}

closure_dest() {
  local dest="$1" arch="$2" incomplete="$3" variant="$4"
  "$FAKE_REAL_MKDIR" -p "$dest"
  if [[ "$arch" == "aarch64" ]]; then
    : >"$dest/nvidia-open-620.70.06-1.amzn2023.noarch.rpm"
    [[ "$incomplete" == "1" ]] && return 0
    : >"$dest/nvidia-driver-cuda-620.70.06-1.amzn2023.aarch64.rpm"
    : >"$dest/nvidia-kmod-common-620.70.06-1.amzn2023.noarch.rpm"
    : >"$dest/kmod-nvidia-open-dkms-620.70.06-1.amzn2023.aarch64.rpm"
  else
    : >"$dest/nvidia-open-3:620.70.06-1.el9.x86_64.rpm"
    [[ "$incomplete" == "1" ]] && return 0
    # nvidia-driver-selinux is an independently-versioned policy package that
    # the driver meta pulls when selinux-policy-targeted is installed.
    if [[ "${FAKE_STAGE_INCLUDE_SELINUX:-0}" == "1" ]]; then
      : >"$dest/nvidia-driver-selinux-0.1-3.el9.noarch.rpm"
    fi
    : >"$dest/nvidia-driver-620.70.06-1.el9.x86_64.rpm"
    : >"$dest/nvidia-driver-cuda-620.70.06-1.el9.x86_64.rpm"
    : >"$dest/nvidia-kmod-common-620.70.06-1.el9.x86_64.rpm"
    if [[ "$variant" == "dkms" ]]; then
      : >"$dest/kmod-nvidia-open-dkms-620.70.06-1.el9.x86_64.rpm"
    else
      : >"$dest/kmod-nvidia-open-620.70.06-1.el9.x86_64.rpm"
    fi
    # A host without a pre-installed dkms tool may receive it from the staged
    # closure; the stage then carries the tool RPM alongside the DKMS source.
    if [[ "${FAKE_STAGE_INCLUDE_DKMS:-0}" == "1" \
        || "${FAKE_STAGE_INCLUDE_BUILD_PREREQS:-0}" == "1" ]]; then
      : >"$dest/dkms-3.0.0-1.el9.noarch.rpm"
    fi
    if [[ "${FAKE_STAGE_INCLUDE_BUILD_PREREQS:-0}" == "1" ]]; then
      kernel="${FAKE_KERNEL_RELEASE:-5.10.240-217.935.amzn2.x86_64}"
      : >"$dest/kernel-devel-$kernel.x86_64.rpm"
      : >"$dest/kernel-headers-$kernel.x86_64.rpm"
    fi
    # AL2023 satisfies the same build tree with kernel6.12-devel/headers. The
    # prefix knob allows a case to model either naming scheme explicitly.
    if [[ "${FAKE_STAGE_INCLUDE_KERNEL_PREREQS:-0}" == "1" ]]; then
      kernel="${FAKE_KERNEL_RELEASE:-5.10.240-217.935.amzn2.x86_64}"
      prefix="${FAKE_KERNEL_PREREQ_PREFIX:-}"
      if [[ -z "$prefix" ]]; then
        case "$(cat "$FAKE_GPU_STATE/kernel_prereq_flavor" 2>/dev/null)" in
          al2023) prefix="kernel6.12" ;;
          *)      prefix="kernel" ;;
        esac
      fi
      : >"$dest/$prefix-devel-$kernel.x86_64.rpm"
      : >"$dest/$prefix-headers-$kernel.x86_64.rpm"
    fi
  fi
}

case "$subcmd" in
  install)
    if [[ "$has_downloadonly" == "1" ]]; then
      [[ -n "$stage_dest" ]] || exit 1
      for tok in "${positionals[@]}"; do
        if ! token_available "$tok"; then
          printf 'No match for argument: %s\n' "$tok" >&2
          exit 1
        fi
      done
      # A success that writes nothing models the user-visible empty stage
      # independently of permissions.
      if [[ "${FAKE_DNF_EMPTY:-0}" == "1" ]]; then
        exit 0
      fi
      # An optional transaction may fail on its own; the caller warns and keeps
      # the required closure.
      if [[ -n "${FAKE_OPTIONAL_DOWNLOAD_RC:-}" ]]; then
        for tok in "${positionals[@]}"; do
          case "$tok" in
            nvidia-fabricmanager-*|nvidia-persistenced-*)
              printf 'fake dnf: optional download failed: %s\n' "$tok" >&2
              exit "$FAKE_OPTIONAL_DOWNLOAD_RC" ;;
          esac
        done
      fi
      closure_dest "$stage_dest" "${FAKE_ARCH:-x86_64}" \
        "${FAKE_DNF_CLOSURE_INCOMPLETE:-0}" \
        "$(cat "$FAKE_GPU_STATE/kmod_variant" 2>/dev/null || echo kmod)"
      # An explicitly requested kernel build-prerequisite spec (resolved by
      # repoquery) is downloaded as its own RPM. Create it once even when the
      # same package also came from closure_dest.
      for tok in "${positionals[@]}"; do
        case "$tok" in
          kernel*-devel-*|kernel*-headers-*)
            base="${tok##*/}"
            [[ "$base" == *.rpm ]] || base="$base.${FAKE_ARCH:-x86_64}.rpm"
            : >"$stage_dest/$base"
            ;;
        esac
      done
      if [[ -n "${FAKE_DNF_DOWNLOADONLY_CHMOD:-}" ]]; then
        "$FAKE_REAL_CHMOD" "${FAKE_DNF_DOWNLOADONLY_CHMOD}" "$stage_dest" 2>/dev/null || true
      fi
      # Model captured DNF stderr (lock/stale-metadata diagnostics) so the
      # caller must surface it in its actionable [closure] message.
      if [[ -n "${FAKE_DNF_STAGE_STDERR:-}" ]]; then
        printf '%s\n' "$FAKE_DNF_STAGE_STDERR" >&2
      fi
      exit "${FAKE_DNF_DOWNLOADONLY_RC:-0}"
    fi
    rc="${FAKE_DNF_RC:-0}"
    # Installing a local prerequisite RPM makes that prerequisite available on
    # the fake host. The `dkms` tool comes back as the shim it was before the
    # tool-missing case removed it.
    for tok in "${positionals[@]}"; do
      case "${tok##*/}" in
        dkms-*.rpm)
          if [[ -f "$FAKE_GPU_STATE/dkms.shim" ]]; then
            "$FAKE_REAL_CP" "$FAKE_GPU_STATE/dkms.shim" "$FAKE_GPU_BINDIR/dkms"
            chmod +x "$FAKE_GPU_BINDIR/dkms"
          fi
          printf '1' >"$FAKE_GPU_STATE/dkms_tool"
          ;;
        kernel*-devel-*.rpm)
          printf '1' >"$FAKE_GPU_STATE/kernel_devel"
          kernel="${FAKE_KERNEL_RELEASE:-5.10.240-217.935.amzn2.x86_64}"
          root="${FAKE_KERNEL_BUILD_ROOT:-$FAKE_GPU_STATE/kernel-root}"
          "$FAKE_REAL_MKDIR" -p "$root/usr/src/kernels/$kernel"
          : >"$root/usr/src/kernels/$kernel/Makefile"
          ;;
        kernel*-headers-*.rpm)
          printf '1' >"$FAKE_GPU_STATE/kernel_headers"
          kernel="${FAKE_KERNEL_RELEASE:-5.10.240-217.935.amzn2.x86_64}"
          root="${FAKE_KERNEL_BUILD_ROOT:-$FAKE_GPU_STATE/kernel-root}"
          "$FAKE_REAL_MKDIR" -p "$root/lib/modules/$kernel/build"
          ;;
      esac
    done
    # Only the driver-closure install (explicit nvidia RPMs or --allowerasing)
    # swaps the reported driver; a prerequisite install must not.
    driver_install=0
    [[ "$has_allowerasing" == "1" ]] && driver_install=1
    for tok in "${positionals[@]}"; do
      case "${tok##*/}" in
        kmod-nvidia-open-*.rpm|nvidia-open-*.rpm) driver_install=1 ;;
      esac
    done
    if [[ "$rc" == "0" && "$driver_install" == "1" \
        && "${FAKE_DNF_UPGRADES_DRIVER:-1}" != "0" ]]; then
      variant="${FAKE_KERNEL_MODULE_VARIANT:-}"
      if [[ -z "$variant" ]]; then
        variant="kmod"
        for f in "${NVIDIA_STAGE_DIR:-}"/*.rpm; do
          [[ -e "$f" ]] || continue
          [[ "$f" == *kmod-nvidia-open-dkms-* ]] && variant="dkms"
        done
      fi
      printf '%s' "$variant" >"$FAKE_GPU_STATE/kmod_variant"
      printf '620.70.06' >"$FAKE_GPU_STATE/driver_version"
      printf '1' >"$FAKE_GPU_STATE/rpm_installed"
      if [[ "${FAKE_DNF_DKMS_INSTALL_REGISTERS:-0}" == "1" && "$variant" == "dkms" ]]; then
        identity="$(cat "$FAKE_GPU_STATE/dkms_install_identity" 2>/dev/null)"
        [[ -n "$identity" ]] || identity="nvidia-open/620.70.06"
        printf '%s\n' "$identity" >"$FAKE_GPU_STATE/dkms_install_registered"
      fi
    fi
    exit "$rc"
    ;;
  repoquery)
    rc="${FAKE_REPOQUERY_RC:-0}"
    [[ "$rc" == "0" ]] || exit "$rc"
    for tok in "${positionals[@]}"; do
      case "$tok" in
        *fabricmanager*) name="nvidia-fabricmanager"; rows="${FAKE_REPOQUERY_FABRICMANAGER:-}" ;;
        *persistenced*) name="nvidia-persistenced"; rows="${FAKE_REPOQUERY_PERSISTENCED:-}" ;;
        *kernel6.12-devel-*) name="kernel6.12-devel"; rows="${FAKE_REPOQUERY_KERNEL6_12_DEVEL:-}" ;;
        *kernel6.12-headers-*) name="kernel6.12-headers"; rows="${FAKE_REPOQUERY_KERNEL6_12_HEADERS:-}" ;;
        *kernel-devel-*) name="kernel-devel"; rows="${FAKE_REPOQUERY_KERNEL_DEVEL:-}" ;;
        *kernel-headers-*) name="kernel-headers"; rows="${FAKE_REPOQUERY_KERNEL_HEADERS:-}" ;;
        *) continue ;;
      esac
      arch="${repoquery_arch:-${FAKE_ARCH:-x86_64}}"
      while IFS= read -r verrel; do
        [[ -n "$verrel" ]] || continue
        ver="${verrel%%-*}"
        rel="${verrel#*-}"
        [[ "$rel" == "$verrel" ]] && rel=""
        if [[ -n "$qf_fmt" ]]; then
          out="$qf_fmt"
          out="${out//\%\{name\}/$name}"
          out="${out//\%\{version\}-%\{release\}/$verrel}"
          out="${out//\%\{version\}/$ver}"
          out="${out//\%\{release\}/$rel}"
          out="${out//\%\{arch\}/$arch}"
          printf '%b' "$out"
        else
          printf '%s %s %s\n' "$name" "$verrel" "$arch"
        fi
      done <<<"$rows"
    done
    exit 0
    ;;
  config-manager)
    exit 0
    ;;
  list)
    [[ "${FAKE_PKG_AVAILABLE:-1}" == "1" ]] && exit 0 || exit 1
    ;;
  download)
    # legacy path (must no longer be used by lib/nvidia.sh)
    [[ "${FAKE_PKG_AVAILABLE:-1}" == "1" ]] || exit 1
    [[ -n "$stage_dest" ]] || exit 1
    closure_dest "$stage_dest" "${FAKE_ARCH:-x86_64}" 0 kmod
    exit "${FAKE_DNF_RC:-0}"
    ;;
  *) exit 0 ;;
esac
SHIM

  # --- rpm ------------------------------------------------------------------
  cat >"$FAKE_GPU_BINDIR/rpm" <<'SHIM'
#!/usr/bin/env bash
# The library consumes `rpm -qlp ... | grep -q <path>` under `set -o pipefail`;
# a consumer that exits after the first match must not turn a successful listing
# into a SIGPIPE failure (pipeline status 141). Real rpm writes a small buffered
# listing, so model that by ignoring SIGPIPE.
trap '' PIPE
printf 'rpm %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
installed="$(cat "$FAKE_GPU_STATE/rpm_installed" 2>/dev/null)"
version="$(cat "$FAKE_GPU_STATE/driver_version" 2>/dev/null)"
variant="$(cat "$FAKE_GPU_STATE/kmod_variant" 2>/dev/null)"
kernel="${FAKE_KERNEL_RELEASE:-5.10.240-217.935.amzn2.x86_64}"
args="$*"

# Token-aware option scan. `-qf <file>` is a FILE query and must never be
# shadowed by the generic `-q` branch (or by `rpm -q --qf`).
has_q=0; has_f=0; file_query=0; want_name=0; qf_fmt=""
declare -a pkgs=()
skip_next=0
for a in "$@"; do
  if [[ "$skip_next" == "1" ]]; then
    skip_next=0
    qf_fmt="$a"
    case "$a" in
      *'%{NAME}'*|*'%{name}'*) want_name=1 ;;
    esac
    continue
  fi
  case "$a" in
    --import) : ;;
    --qf|--queryformat) skip_next=1; continue ;;
    --qf=*|--queryformat=*) qf_fmt="${a#*=}" ;;
    -qf) file_query=1 ;;
    -q|--query) has_q=1 ;;
    -f|--file) has_f=1 ;;
    *'%{NAME}'*|*'%{name}'*) want_name=1 ;;
  esac
  case "$a" in
    -*) ;;
    *) pkgs+=("$a") ;;
  esac
done

if [[ "$file_query" == "1" || ( "$has_q" == "1" && "$has_f" == "1" ) ]]; then
  file="${pkgs[${#pkgs[@]}-1]:-}"
  case "$file" in
    "${FAKE_FABRICMANAGER_FRAGMENT:-/usr/lib/systemd/system/nvidia-fabricmanager.service}")
      owner="${FAKE_UNIT_OWNER_FABRICMANAGER:-}" ;;
    "${FAKE_PERSISTENCED_FRAGMENT:-/usr/lib/systemd/system/nvidia-persistenced.service}")
      owner="${FAKE_UNIT_OWNER_PERSISTENCED:-}" ;;
    *fabricmanager*) owner="${FAKE_UNIT_OWNER_FABRICMANAGER:-}" ;;
    *persistenced*)  owner="${FAKE_UNIT_OWNER_PERSISTENCED:-}" ;;
    *)               owner="" ;;
  esac
  if [[ -z "$owner" ]]; then
    printf 'error: file %s is not owned by any package\n' "$file" >&2
    exit 1
  fi
  if [[ "$want_name" == "1" ]]; then
    printf '%s\n' "${owner%%-[0-9]*}"
  else
    printf '%s\n' "$owner"
  fi
  exit 0
fi

case "$args" in
  *'--import'*)
    [[ "${FAKE_DNF_KEY_MISSING:-0}" == "1" ]] && exit 1
    exit 0
    ;;
  *'-qlp'*|*'-q'*'-p'*'-l'*)
    rpmfile="${pkgs[${#pkgs[@]}-1]:-}"
    # An unreadable target must fail, exactly as the real rpm would under the
    # invoking user; FAKE_RPM_UNREADABLE keeps that simulation root-safe.
    [[ "${FAKE_RPM_UNREADABLE:-0}" == "1" || ! -r "$rpmfile" ]] && exit 1
    base="${rpmfile##*/}"
    # A per-file header override may rename the package, so the payload is
    # dispatched on the effective header name when one is present.
    ov_name=""
    if [[ -f "$FAKE_GPU_STATE/rpm_headers/$base" ]]; then
      while IFS='=' read -r key value; do
        [[ "$key" == "name" ]] && ov_name="$value"
      done <"$FAKE_GPU_STATE/rpm_headers/$base"
    fi
    selinux_policy=0
    if [[ -n "$ov_name" ]]; then
      [[ "$ov_name" == "nvidia-driver-selinux" ]] && selinux_policy=1
    else
      case "$base" in
        nvidia-driver-selinux-[0-9]*) selinux_policy=1 ;;
      esac
    fi
    if [[ "$selinux_policy" == "1" ]]; then
      if [[ "${FAKE_SELINUX_PAYLOAD_HAS_DRIVER:-0}" == "1" ]]; then
        printf '/lib/modules/%s/kernel/drivers/video/nvidia.ko\n' "$kernel"
        printf '/usr/lib64/libnvidia-ml.so.620.70.06\n'
      else
        printf '/usr/share/selinux/packages/nvidia-driver.pp.bz2\n'
        printf '/usr/share/licenses/nvidia-driver-selinux/LICENSE\n'
      fi
      exit 0
    fi
    case "$base" in
      kmod-nvidia-open-dkms-*|nvidia-open-dkms-*)
        if [[ "${FAKE_DKMS_PAYLOAD:-0}" == "1" ]]; then
          [[ "${FAKE_DKMS_CONF_MISSING:-0}" == "1" ]] && exit 0
          payload_layout="$(cat "$FAKE_GPU_STATE/dkms_source_layout" 2>/dev/null)"
          [[ -n "$payload_layout" ]] || payload_layout="nvidia-open"
          printf '/usr/src/%s-620.70.06/dkms.conf\n' "$payload_layout"
        else
          # Legacy harness default: a .ko payload (keeps the pre-DKMS caller
          # green; set FAKE_DKMS_PAYLOAD=1 to model a real DKMS source RPM).
          printf '/lib/modules/%s/kernel/drivers/video/nvidia.ko\n' "$kernel"
        fi
        ;;
      nvidia-open-*)
        # Meta RPM: never carries a kernel module.
        printf '/usr/lib/udev/rules.d/60-nvidia.rules\n'
        ;;
      kmod-nvidia-open-*)
        [[ "${FAKE_PAYLOAD_MISSING_MODULE:-0}" == "1" ]] && exit 0
        printf '/lib/modules/%s/kernel/drivers/video/nvidia.ko\n' "$kernel"
        ;;
      *)
        [[ "${FAKE_PAYLOAD_MISSING_MODULE:-0}" == "1" ]] && exit 0
        printf '/lib/modules/%s/kernel/drivers/video/nvidia.ko\n' "$kernel"
        ;;
    esac
    exit 0
    ;;
  *'-qp'*|*'-q'*'--package'*)
    # A package query reads the staged RPM's own header, not host state. Header
    # values resolve with precedence override > filename-derived > default so a
    # mismatched or independently-versioned staged RPM is visible.
    rpmfile="${pkgs[${#pkgs[@]}-1]:-}"
    [[ "${FAKE_RPM_UNREADABLE:-0}" == "1" || ! -r "$rpmfile" ]] && exit 1
    base="${rpmfile##*/}"

    # Derive name-version-release.arch from the RPM filename.
    base_noext="${base%.rpm}"
    derived_arch="${base_noext##*.}"
    [[ "$derived_arch" == "$base_noext" ]] && derived_arch="${FAKE_ARCH:-x86_64}"
    base_nover="${base_noext%.*}"
    derived_release="${base_nover##*-}"
    [[ "$derived_release" == "$base_nover" ]] && derived_release=""
    name_version="${base_nover%-*}"
    derived_name="${name_version%-*}"
    [[ "$derived_name" == "$name_version" ]] && derived_name=""
    derived_version="$version"
    if [[ "$base" =~ [-:]([0-9]+([.][0-9]+)*)- ]]; then
      derived_version="${BASH_REMATCH[1]}"
    fi
    [[ -n "$derived_name" ]] || derived_name="nvidia-open-$derived_version"

    # Per-file overrides are keyed by basename, so fixtures sharing a stage
    # directory never affect one another.
    hdr_name="$derived_name"; hdr_version="$derived_version"
    hdr_release="$derived_release"; hdr_arch="$derived_arch"; hdr_rc=0
    override="$FAKE_GPU_STATE/rpm_headers/$base"
    if [[ -f "$override" ]]; then
      while IFS='=' read -r key value; do
        case "$key" in
          name)    hdr_name="$value" ;;
          version) hdr_version="$value" ;;
          release) hdr_release="$value" ;;
          arch)    hdr_arch="$value" ;;
          rc)      hdr_rc="$value" ;;
        esac
      done <"$override"
    fi

    if [[ -n "$qf_fmt" ]]; then
      out="$qf_fmt"
      out="${out//\%\{nevra\}/${FAKE_NEVRA:-nvidia-open-3:620.70.06-1.el9.x86_64}}"
      out="${out//\%\{NEVRA\}/${FAKE_NEVRA:-nvidia-open-3:620.70.06-1.el9.x86_64}}"
      out="${out//\%\{name\}/$hdr_name}"
      out="${out//\%\{NAME\}/$hdr_name}"
      out="${out//\%\{version\}/$hdr_version}"
      out="${out//\%\{VERSION\}/$hdr_version}"
      out="${out//\%\{release\}/$hdr_release}"
      out="${out//\%\{RELEASE\}/$hdr_release}"
      out="${out//\%\{arch\}/$hdr_arch}"
      out="${out//\%\{ARCH\}/$hdr_arch}"
      printf '%b' "$out"
    else
      printf 'nvidia-open-%s\n' "$derived_version"
    fi
    [[ -z "$hdr_rc" || "$hdr_rc" == "0" ]] || exit "$hdr_rc"
    exit 0
    ;;
  *'-K'*)
    [[ "${FAKE_DNF_KEY_MISSING:-0}" == "1" ]] && exit 1
    rpmfile="${pkgs[${#pkgs[@]}-1]:-}"
    [[ "${FAKE_RPM_UNREADABLE:-0}" == "1" || ! -r "$rpmfile" ]] && exit 1
    exit 0
    ;;
  *'kmod-nvidia-open-dkms'*)
    [[ "$variant" == "dkms" && "$installed" == "1" ]] && exit 0 || exit 1
    ;;
  *'nvidia-open-dkms'*)
    [[ "${FAKE_DKMS_RPM:-0}" == "1" ]] && exit 0 || exit 1
    ;;
  *'kmod-nvidia-open'*)
    [[ "$variant" == "kmod" && "$installed" == "1" ]] && exit 0 || exit 1
    ;;
  *'kernel6.12-devel-'*|*'kernel-devel-'*)
    # Only the installed naming scheme answers `rpm -q`: an AL2023 host reports
    # kernel6.12-devel-<kernel> installed while kernel-devel-<kernel> is absent,
    # and vice versa. The two schemas MUST NOT alias each other.
    qprefix="kernel"
    [[ "$args" == *'kernel6.12-devel-'* ]] && qprefix="kernel6.12"
    iprefix="$(cat "$FAKE_GPU_STATE/kernel_prereq_prefix" 2>/dev/null)"
    [[ "$qprefix" == "$iprefix" \
      && "$(cat "$FAKE_GPU_STATE/kernel_devel" 2>/dev/null)" == "1" ]] \
      && exit 0 || exit 1
    ;;
  *'kernel6.12-headers-'*|*'kernel-headers-'*)
    qprefix="kernel"
    [[ "$args" == *'kernel6.12-headers-'* ]] && qprefix="kernel6.12"
    iprefix="$(cat "$FAKE_GPU_STATE/kernel_prereq_prefix" 2>/dev/null)"
    [[ "$qprefix" == "$iprefix" \
      && "$(cat "$FAKE_GPU_STATE/kernel_headers" 2>/dev/null)" == "1" ]] \
      && exit 0 || exit 1
    ;;
  *'-q'*)
    pkg="${pkgs[0]:-}"
    case "$pkg" in
      nvidia-open|nvidia-open.x86_64|nvidia-open.*)
        [[ "$installed" == "1" ]] || { printf 'package %s is not installed\n' "$pkg"; exit 1; }
        case "$args" in
          *'%{VERSION}'*) printf '%s\n' "$version" ;;
          *) printf 'nvidia-open-3:%s-1.el9\n' "$version" ;;
        esac
        exit 0
        ;;
      '')
        printf 'rpm: no package arguments\n' >&2
        exit 1
        ;;
      *)
        printf 'package %s is not installed\n' "$pkg" >&2
        exit 1
        ;;
    esac
    ;;
  *) exit 0 ;;
esac
SHIM

  # --- modinfo --------------------------------------------------------------
  cat >"$FAKE_GPU_BINDIR/modinfo" <<'SHIM'
#!/usr/bin/env bash
printf 'modinfo %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
[[ "${FAKE_MODINFO_MISSING:-0}" == "1" ]] && exit 1
[[ "${FAKE_MODINFO_REQUIRES_ROOT:-0}" == "1" && "${FAKE_SUDO_ACTIVE:-0}" != "1" ]] && exit 1
installed="$(cat "$FAKE_GPU_STATE/rpm_installed" 2>/dev/null)"
[[ "$installed" == "1" || "${FAKE_RUN_MANAGED:-0}" == "1" ]] || exit 1
v="$(cat "$FAKE_GPU_STATE/driver_version" 2>/dev/null)"
[[ -n "$v" ]] || exit 1
case " $* " in
  *" -n "*|*" --filename "*)
    d="$FAKE_GPU_STATE/lib/modules/${FAKE_KERNEL_RELEASE:-5.10.240-217.935.amzn2.x86_64}/kernel/drivers/video"
    "$FAKE_REAL_MKDIR" -p "$d"
    : >"$d/nvidia.ko"
    printf '%s\n' "$d/nvidia.ko"
    ;;
  *)
    printf '%s\n' "$v"
    ;;
esac
SHIM

  # --- modprobe / rmmod / depmod / lsmod / fuser ----------------------------
  cat >"$FAKE_GPU_BINDIR/modprobe" <<'SHIM'
#!/usr/bin/env bash
printf 'modprobe %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
remove=0
mod=""
for a in "$@"; do
  case "$a" in
    -r|--remove) remove=1 ;;
    -*) ;;
    *) [[ -z "$mod" ]] && mod="$a" ;;
  esac
done
if [[ "$remove" == "1" ]]; then
  [[ "${FAKE_RMMOD_BUSY:-0}" == "1" ]] && exit 1
  if [[ -n "$mod" ]] && grep -qx "$mod" "$FAKE_GPU_STATE/modules" 2>/dev/null; then
    grep -vx "$mod" "$FAKE_GPU_STATE/modules" >"$FAKE_GPU_STATE/modules.new" || true
    mv "$FAKE_GPU_STATE/modules.new" "$FAKE_GPU_STATE/modules"
  fi
  if [[ "$mod" == "nvidia" && "${FAKE_PROC_VERSION_STUCK:-0}" != "1" ]]; then
    "$FAKE_REAL_RM" -f "$NVIDIA_PROC_VERSION_FILE"
  fi
  if [[ -n "${FAKE_MODPROBE_RM_PARTIAL:-}" && "$mod" == "${FAKE_MODPROBE_RM_PARTIAL}" ]]; then
    exit 1
  fi
  exit 0
fi
rc="${FAKE_MODPROBE_RC:-0}"
[[ "$rc" == "0" ]] || exit "$rc"
if [[ "$mod" == "nvidia" ]]; then
  grep -qx nvidia "$FAKE_GPU_STATE/modules" 2>/dev/null || printf 'nvidia\n' >>"$FAKE_GPU_STATE/modules"
  if [[ "${FAKE_PROC_VERSION_STUCK:-0}" != "1" ]]; then
    v="$(cat "$FAKE_GPU_STATE/driver_version" 2>/dev/null)"
    [[ -n "$v" ]] && printf 'NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  %s  Release Build\n' "$v" >"$NVIDIA_PROC_VERSION_FILE"
  fi
else
  grep -qx "$mod" "$FAKE_GPU_STATE/modules" 2>/dev/null || printf '%s\n' "$mod" >>"$FAKE_GPU_STATE/modules"
fi
exit 0
SHIM

  cat >"$FAKE_GPU_BINDIR/rmmod" <<'SHIM'
#!/usr/bin/env bash
printf 'rmmod %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
[[ "${FAKE_RMMOD_BUSY:-0}" == "1" ]] && exit 1
for mod in "$@"; do
  # Real `rmmod` fails when the module is no longer loaded. This is what the
  # partial `modprobe -r` case exercises: the target is already gone, so the
  # fallback reports failure even though the unload succeeded.
  if ! grep -qx "$mod" "$FAKE_GPU_STATE/modules" 2>/dev/null; then
    exit 1
  fi
  if grep -qx "$mod" "$FAKE_GPU_STATE/modules" 2>/dev/null; then
    grep -vx "$mod" "$FAKE_GPU_STATE/modules" >"$FAKE_GPU_STATE/modules.new" || true
    mv "$FAKE_GPU_STATE/modules.new" "$FAKE_GPU_STATE/modules"
  fi
  if [[ "$mod" == "nvidia" && "${FAKE_PROC_VERSION_STUCK:-0}" != "1" ]]; then
    "$FAKE_REAL_RM" -f "$NVIDIA_PROC_VERSION_FILE"
  fi
done
exit 0
SHIM

  cat >"$FAKE_GPU_BINDIR/depmod" <<'SHIM'
#!/usr/bin/env bash
printf 'depmod %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
exit 0
SHIM

  cat >"$FAKE_GPU_BINDIR/lsmod" <<'SHIM'
#!/usr/bin/env bash
# The library reads this through `lsmod | grep -q` under `set -o pipefail`.
# A consumer that exits after the first match closes the pipe; ignoring SIGPIPE
# keeps the listing successful (status 0) like a small buffered real `lsmod`,
# instead of reporting a spurious pipeline status 141.
trap '' PIPE
printf 'lsmod %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
# Emit the whole listing with one write for the same reason.
out=""
while IFS= read -r m; do
  [[ -n "$m" ]] || continue
  printf -v line '%-20s 123  0\n' "$m"
  out+="$line"
done <"$FAKE_GPU_STATE/modules"
printf '%s' "$out" 2>/dev/null || true
exit 0
SHIM

  cat >"$FAKE_GPU_BINDIR/fuser" <<'SHIM'
#!/usr/bin/env bash
printf 'fuser %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
[[ "${FAKE_HOLDER:-0}" == "1" ]] && exit 0
exit 1
SHIM

  # --- dkms -----------------------------------------------------------------
  # `dkms build|install` refuses to run unless the module source exists under
  # $NVIDIA_DKMS_SRC_ROOT and has been registered with `dkms add` (or is already
  # reported by `dkms status`). This models the real pre-install proof: a staged
  # DKMS RPM that was only downloaded cannot be built.
  cat >"$FAKE_GPU_BINDIR/dkms" <<'SHIM'
#!/usr/bin/env bash
printf 'dkms %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
dkms_token() {
  local a
  for a in "$@"; do
    case "$a" in
      -*) ;;
      */*) printf '%s\n' "$a"; return 0 ;;
    esac
  done
  return 1
}
# Print a KEY="value" (or KEY=value) assignment from a dkms.conf.
dkms_conf_value() {
  local conf="$1" key="$2" line value
  [[ -f "$conf" ]] || return 1
  while IFS= read -r line; do
    line="${line#"${line%%[![:space:]]*}"}"
    line="${line#export }"
    [[ "$line" == "$key="* ]] || continue
    value="${line#*=}"
    value="${value%\"}"
    value="${value#\"}"
    printf '%s\n' "$value"
    return 0
  done <"$conf"
  return 1
}
# The factory dkms.conf is authoritative: a token whose module name or version
# disagrees with PACKAGE_NAME/PACKAGE_VERSION is rejected, so a test can prove
# the library registers the identity it discovered rather than the RPM name.
dkms_identity_ok() {
  local src="$1" mod="$2" ver="$3" conf_name conf_ver
  conf_name="$(dkms_conf_value "$src" PACKAGE_NAME)" || conf_name=""
  conf_ver="$(dkms_conf_value "$src" PACKAGE_VERSION)" || conf_ver=""
  if [[ -n "$conf_name" && "$conf_name" != "$mod" ]]; then
    printf 'Error! dkms.conf PACKAGE_NAME=%s does not match %s\n' "$conf_name" "$mod" >&2
    return 1
  fi
  if [[ -n "$conf_ver" && "$conf_ver" != "$ver" ]]; then
    printf 'Error! dkms.conf %s=%s does not match %s\n' PACKAGE_VERSION "$conf_ver" "$ver" >&2
    return 1
  fi
  return 0
}
case "$1" in
  status)
    [[ -n "${FAKE_DKMS_STATUS:-}" ]] && printf '%s\n' "$FAKE_DKMS_STATUS"
    if [[ -f "$FAKE_GPU_STATE/dkms_install_registered" ]]; then
      token="$(cat "$FAKE_GPU_STATE/dkms_install_registered")"
      if ! grep -qF "$token" <<<"${FAKE_DKMS_STATUS:-}"; then
        printf '%s, %s, x86_64: installed\n' "$token" \
          "${FAKE_KERNEL_RELEASE:-5.10.240-217.935.amzn2.x86_64}"
      fi
    fi
    exit "${FAKE_DKMS_STATUS_RC:-${FAKE_DKMS_RC:-0}}"
    ;;
  remove)
    exit "${FAKE_DKMS_REMOVE_RC:-${FAKE_DKMS_RC:-0}}"
    ;;
  add)
    token="$(dkms_token "$@")" || exit 1
    mod="${token%%/*}"
    ver="${token#*/}"
    src="${NVIDIA_DKMS_SRC_ROOT:-/usr/src}/$mod-$ver/dkms.conf"
    [[ -f "$src" ]] || exit 1
    dkms_identity_ok "$src" "$mod" "$ver" || exit 1
    mkdir -p "$FAKE_GPU_STATE/dkms"
    : >"$FAKE_GPU_STATE/dkms/$mod-$ver"
    # A real `dkms add` announces the source symlink on stdout. Modelling that
    # here keeps every caller's stdout contract honest: a library that captures
    # this output as the token will fail closed instead of building a blob.
    if [[ "${FAKE_DKMS_ADD_STDOUT:-1}" == "1" ]]; then
      printf 'Creating symlink %s/%s/%s/source -> %s/%s-%s\n' \
        "${NVIDIA_DKMS_LIB_ROOT:-/var/lib/dkms}" "$mod" "$ver" \
        "${NVIDIA_DKMS_SRC_ROOT:-/usr/src}" "$mod" "$ver"
    fi
    exit 0
    ;;
  build|install)
    token="$(dkms_token "$@")" || exit 1
    mod="${token%%/*}"
    ver="${token#*/}"
    src="${NVIDIA_DKMS_SRC_ROOT:-/usr/src}/$mod-$ver/dkms.conf"
    registered=0
    [[ -f "$FAKE_GPU_STATE/dkms/$mod-$ver" ]] && registered=1
    [[ -n "${FAKE_DKMS_STATUS:-}" ]] && grep -qF "$token" <<<"$FAKE_DKMS_STATUS" \
      && registered=1
    if [[ ! -f "$src" || "$registered" != "1" ]]; then
      printf 'Error! Could not find module source directory for %s\n' "$token" >&2
      exit 1
    fi
    dkms_identity_ok "$src" "$mod" "$ver" || exit 1
    build_rc="${FAKE_DKMS_BUILD_RC:-${FAKE_DKMS_RC:-0}}"
    if [[ -n "${FAKE_DKMS_MAKE_LOG:-}" ]]; then
      # The real dkms writes a per-module build/make.log beside the library
      # registration; tests redirect NVIDIA_DKMS_LIB_ROOT into a temp dir.
      make_dir="${NVIDIA_DKMS_LIB_ROOT:-/var/lib/dkms}/$mod/$ver/build"
      "${FAKE_REAL_MKDIR:-mkdir}" -p "$make_dir"
      printf '%s\n' "$FAKE_DKMS_MAKE_LOG" >"$make_dir/make.log"
    fi
    if [[ "$build_rc" != "0" ]]; then
      [[ -n "${FAKE_DKMS_BUILD_STDOUT:-}" ]] && printf '%s\n' "$FAKE_DKMS_BUILD_STDOUT"
      printf '%s\n' "${FAKE_DKMS_BUILD_STDERR:-Error! Build of $mod.ko failed for $ver}" >&2
    fi
    exit "$build_rc"
    ;;
  *)
    exit "${FAKE_DKMS_RC:-0}"
    ;;
esac
SHIM

  # --- rpm2cpio / cpio ------------------------------------------------------
  # A staged DKMS source RPM streams its source tree; the fake `cpio` material-
  # ises it under the current directory exactly as a leading-slash-stripping
  # real `cpio -idm` would. Only a DKMS RPM yields a payload.
  cat >"$FAKE_GPU_BINDIR/rpm2cpio" <<'SHIM'
#!/usr/bin/env bash
printf 'rpm2cpio %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
rpmfile="${*: -1}"
base="${rpmfile##*/}"
case "$base" in
  kmod-nvidia-open-dkms-*.rpm|nvidia-open-dkms-*.rpm) ;;
  *) exit 1 ;;
esac
[[ -f "$rpmfile" ]] || exit 1
layout="$(cat "$FAKE_GPU_STATE/dkms_source_layout" 2>/dev/null)"
[[ -n "$layout" ]] || layout="nvidia-open"
ver="620.70.06"
[[ "$base" =~ ([0-9]+\.[0-9]+\.[0-9]+) ]] && ver="${BASH_REMATCH[1]}"
printf '/usr/src/%s-%s/dkms.conf\n' "$layout" "$ver"
printf '/usr/src/%s-%s/kernel-open/dkms.conf\n' "$layout" "$ver"
printf '/usr/src/%s-%s/nvidia-open.mod.c\n' "$layout" "$ver"
SHIM

  cat >"$FAKE_GPU_BINDIR/cpio" <<'SHIM'
#!/usr/bin/env bash
printf 'cpio %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
# Remember where the extract landed so a test can assert the normalization
# targeted this temp tree rather than a stage directory.
[[ -n "${FAKE_GPU_STATE:-}" ]] && printf '%s' "$PWD" >"$FAKE_GPU_STATE/dkms_extract_dir"
pkg_name="$(cat "$FAKE_GPU_STATE/dkms_package_name" 2>/dev/null)"
pkg_version="$(cat "$FAKE_GPU_STATE/dkms_package_version" 2>/dev/null)"
wrote=0
while IFS= read -r path; do
  [[ -n "$path" ]] || continue
  rel="${path#/}"
  "$FAKE_REAL_MKDIR" -p "$PWD/$(dirname "$rel")"
  case "$rel" in
    */dkms.conf)
      {
        [[ -n "$pkg_name" ]] && printf 'PACKAGE_NAME="%s"\n' "$pkg_name"
        [[ -n "$pkg_version" ]] && printf 'PACKAGE_VERSION="%s"\n' "$pkg_version"
        printf 'BUILT_MODULE_NAME[0]="nvidia"\n'
        printf 'DEST_MODULE_LOCATION[0]="/kernel/drivers/video"\n'
      } >"$PWD/$rel"
      ;;
    *)
      : >"$PWD/$rel"
      ;;
  esac
  wrote=1
done
[[ "$wrote" == "1" ]] || exit 1
# A real root extract under umask 077 leaves /usr/src root-owned 0700. The
# knob models that: mode 000 makes the subtree untraversable to the deploying
# user, so only the library's sudo-chmod normalization can recover it.
if [[ -n "${FAKE_DKMS_EXTRACT_MODE:-}" && -d "$PWD/usr" ]]; then
  "${FAKE_REAL_CHMOD:-chmod}" "$FAKE_DKMS_EXTRACT_MODE" "$PWD/usr" || exit 1
fi
exit 0
SHIM

  # --- systemctl ------------------------------------------------------------
  # is-active reads the per-unit state files so a stop flips them and a
  # subsequent is-active observes the transition (used by the drain wait).
  # `cat` on an unknown unit fails; `show -p FragmentPath --value` prints a path
  # only when the unit exists.
  cat >"$FAKE_GPU_BINDIR/systemctl" <<'SHIM'
#!/usr/bin/env bash
printf 'systemctl %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
unit_state() {
  case "$1" in
    nvidia-fabricmanager.service) printf '%s' "$FAKE_GPU_STATE/fabricmanager_active" ;;
    nvidia-persistenced.service)  printf '%s' "$FAKE_GPU_STATE/persistenced_active" ;;
    nvidia-dcgm-exporter.service) printf '%s' "$FAKE_GPU_STATE/dcgm_exporter_active" ;;
    nvidia-dcgm.service)          printf '%s' "$FAKE_GPU_STATE/dcgm_active" ;;
    *) printf '' ;;
  esac
}
unit_exists() {
  case "$1" in
    nvidia-fabricmanager.service) [[ "${FAKE_FABRICMANAGER_UNIT:-0}" == "1" ]] ;;
    nvidia-persistenced.service)  [[ "${FAKE_PERSISTENCED_UNIT:-1}" == "1" ]] ;;
    nvidia-dcgm-exporter.service) [[ "${FAKE_DCGM_EXPORTER_UNIT:-0}" == "1" ]] ;;
    nvidia-dcgm.service)          [[ "${FAKE_DCGM_UNIT:-0}" == "1" ]] ;;
    containerd.service|strimserver.service) return 0 ;;
    *) return 1 ;;
  esac
}
unit_is_active() {
  local f
  f="$(unit_state "$1")"
  [[ -n "$f" && "$(cat "$f" 2>/dev/null)" == "1" ]]
}
case "$*" in
  *'show'*'InvocationID'*)
    printf '%s\n' "${FAKE_INVOCATION_ID:-0123456789abcdef0123456789abcdef}"
    exit 0 ;;
  *'show'*'FragmentPath'*)
    unit=""
    for a in "$@"; do
      case "$a" in -*) ;; *) unit="$a" ;; esac
    done
    case "$unit" in
      nvidia-fabricmanager.service)
        [[ "${FAKE_FABRICMANAGER_UNIT:-0}" == "1" ]] || exit 1
        printf '%s\n' "${FAKE_FABRICMANAGER_FRAGMENT:-/usr/lib/systemd/system/nvidia-fabricmanager.service}" ;;
      nvidia-persistenced.service)
        [[ "${FAKE_PERSISTENCED_UNIT:-1}" == "1" ]] || exit 1
        printf '%s\n' "${FAKE_PERSISTENCED_FRAGMENT:-/usr/lib/systemd/system/nvidia-persistenced.service}" ;;
      *) exit 1 ;;
    esac
    exit 0 ;;
  *'is-active'*'strimserver.service'*)
    [[ "${FAKE_STRIMSERVER_ACTIVE:-1}" == "1" ]] && exit 0 || exit 3 ;;
  *'is-active'*'containerd'*)
    state="${FAKE_CONTAINERD_ACTIVE:-1}"
    if [ -f "$FAKE_GPU_STATE/containerd_active" ]; then
      state="$(cat "$FAKE_GPU_STATE/containerd_active" 2>/dev/null)"
    fi
    [[ "$state" == "1" ]] && exit 0 || exit 3 ;;
  *'is-active'*'nvidia-fabricmanager.service'*)
    unit_exists nvidia-fabricmanager.service && unit_is_active nvidia-fabricmanager.service && exit 0 || exit 3 ;;
  *'is-active'*'nvidia-persistenced.service'*)
    unit_exists nvidia-persistenced.service && unit_is_active nvidia-persistenced.service && exit 0 || exit 3 ;;
  *'is-active'*'nvidia-dcgm-exporter.service'*)
    unit_is_active nvidia-dcgm-exporter.service && exit 0 || exit 3 ;;
  *'is-active'*'nvidia-dcgm.service'*)
    unit_is_active nvidia-dcgm.service && exit 0 || exit 3 ;;
  *'stop'*'nvidia-fabricmanager.service'*)
    printf '0' >"$FAKE_GPU_STATE/fabricmanager_active"
    exit 0 ;;
  *'stop'*'nvidia-persistenced.service'*)
    printf '0' >"$FAKE_GPU_STATE/persistenced_active"
    exit 0 ;;
  *'stop'*'nvidia-dcgm-exporter.service'*)
    [[ "${FAKE_DCGM_EXPORTER_STUCK:-0}" == "1" ]] || printf '0' >"$FAKE_GPU_STATE/dcgm_exporter_active"
    exit 0 ;;
  *'stop'*'nvidia-dcgm.service'*)
    [[ "${FAKE_DCGM_STUCK:-0}" == "1" ]] || printf '0' >"$FAKE_GPU_STATE/dcgm_active"
    exit 0 ;;
  *'start'*'nvidia-fabricmanager.service'*)
    unit_exists nvidia-fabricmanager.service || exit 1
    rc="${FAKE_FABRICMANAGER_START_RC:-0}"
    [[ "$rc" == "0" ]] || exit "$rc"
    printf '1' >"$FAKE_GPU_STATE/fabricmanager_active"
    exit 0 ;;
  *'start'*'nvidia-persistenced.service'*)
    unit_exists nvidia-persistenced.service || exit 1
    rc="${FAKE_PERSISTENCED_START_RC:-0}"
    [[ "$rc" == "0" ]] || exit "$rc"
    printf '1' >"$FAKE_GPU_STATE/persistenced_active"
    exit 0 ;;
  *'start'*'containerd'*)
    rc="${FAKE_CONTAINERD_START_RC:-0}"
    [[ "$rc" == "0" ]] || exit "$rc"
    [[ "${FAKE_CONTAINERD_STAY_INACTIVE:-0}" == "1" ]] || printf '1' >"$FAKE_GPU_STATE/containerd_active"
    exit 0 ;;
  *'stop'*'containerd'*)
    printf '0' >"$FAKE_GPU_STATE/containerd_active"
    exit 0 ;;
  *'start'*'strim-ddns-verify.service'*)
    rc="${FAKE_DDNS_VERIFY_START_RC:-0}"
    [[ "$rc" == "0" ]] || exit "$rc"
    [[ -z "${FAKE_SYSTEMCTL_BLOCK_SECONDS:-}" ]] || /bin/sleep "$FAKE_SYSTEMCTL_BLOCK_SECONDS"
    exit 0 ;;
  *'start'*'strim-ddns.service'*)
    rc="${FAKE_DDNS_START_RC:-0}"
    [[ "$rc" == "0" ]] || exit "$rc"
    [[ -z "${FAKE_SYSTEMCTL_BLOCK_SECONDS:-}" ]] || /bin/sleep "$FAKE_SYSTEMCTL_BLOCK_SECONDS"
    exit 0 ;;
  *'stop'*'strim-ddns-verify.service'*|*'stop'*'strim-ddns.service'*)
    exit "${FAKE_DDNS_STOP_RC:-0}" ;;
  *'disable'*'strim-ddns'*|*'enable'*'strim-ddns'*)
    exit 0 ;;
  *'cat'*'nvidia-dcgm-exporter.service'*|*'list-unit-files'*'nvidia-dcgm-exporter'*)
    [[ "${FAKE_DCGM_EXPORTER_UNIT:-0}" == "1" ]] && exit 0 || exit 1 ;;
  *'cat'*'nvidia-dcgm.service'*|*'list-unit-files'*'nvidia-dcgm.service'*)
    [[ "${FAKE_DCGM_UNIT:-0}" == "1" ]] && exit 0 || exit 1 ;;
  *'cat'*'nvidia-fabricmanager.service'*|*'list-unit-files'*'nvidia-fabricmanager'*)
    [[ "${FAKE_FABRICMANAGER_UNIT:-0}" == "1" ]] && exit 0 || exit 1 ;;
  *'cat'*'nvidia-persistenced.service'*|*'list-unit-files'*'nvidia-persistenced'*)
    [[ "${FAKE_PERSISTENCED_UNIT:-1}" == "1" ]] && exit 0 || exit 1 ;;
  *'cat'*'containerd.service'*|*'cat'*'strimserver.service'*)
    exit 0 ;;
  *'cat'*)
    exit 1 ;;
  *) exit 0 ;;
esac
SHIM

  # --- uname / nvidia-ctk / filesystem --------------------------------------
  # nvidia-ctk writes an absolute path under /var/run; the fs no-op keeps the
  # execution hermetic while still recording the argv the script used. mkdir,
  # rm and cp are real so the atomic stage swap can be exercised for real.
  cat >"$FAKE_GPU_BINDIR/uname" <<'SHIM'
#!/usr/bin/env bash
printf 'uname %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
case "$*" in
  *-r*) printf '%s\n' "${FAKE_KERNEL_RELEASE:-5.10.240-217.935.amzn2.x86_64}" ;;
  *-m*) printf '%s\n' "${FAKE_ARCH:-x86_64}" ;;
  *)    printf '%s\n' "${FAKE_ARCH:-x86_64}" ;;
esac
SHIM

  cat >"$FAKE_GPU_BINDIR/nvidia-ctk" <<'SHIM'
#!/usr/bin/env bash
printf 'nvidia-ctk %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
exit 0
SHIM

  cat >"$FAKE_GPU_BINDIR/mkdir" <<'SHIM'
#!/usr/bin/env bash
printf 'mkdir %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
# Create the directory when the sandbox allows it; emulate a privileged success
# for absolute system paths (e.g. /var/run/cdi) so the harness stays hermetic.
"$FAKE_REAL_MKDIR" "$@" 2>/dev/null && exit 0
exit 0
SHIM

  cat >"$FAKE_GPU_BINDIR/rm" <<'SHIM'
#!/usr/bin/env bash
printf 'rm %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
recursive=0
for a in "$@"; do
  case "$a" in
    -*[rR]*) recursive=1 ;;
  esac
done
# A privileged rm can clear a root-owned extraction tree. Model that by
# normalizing owner access first; otherwise the mode-000 model would defeat
# the sudo cleanup path that a real root shell could always perform.
if [[ "$recursive" == "1" && "${FAKE_SUDO_ACTIVE:-0}" == "1" ]]; then
  for a in "$@"; do
    case "$a" in
      -*) ;;
      *) [[ -d "$a" ]] && "${FAKE_REAL_CHMOD:-chmod}" -R u+rwX "$a" 2>/dev/null || true ;;
    esac
  done
fi
# Model an unprivileged cleanup denied on a root-owned extraction tree:
# FAKE_DKMS_CLEANUP_RC makes a non-sudo recursive `rm` of a temp tree fail
# loudly. fake-sudo sets FAKE_SUDO_ACTIVE=1, so the privileged path always
# succeeds. Non-recursive `rm -f` of a temp file created by the caller is
# unaffected.
if [[ -n "${FAKE_DKMS_CLEANUP_RC:-}" && "${FAKE_SUDO_ACTIVE:-0}" != "1" ]]; then
  if [[ "$recursive" == "1" ]]; then
    for a in "$@"; do
      case "$a" in
        -*) ;;
        "${TMPDIR:-/tmp}"/*)
          printf 'rm: cannot remove '\''%s'\'': Permission denied\n' "$a" >&2
          exit "$FAKE_DKMS_CLEANUP_RC"
          ;;
      esac
    done
  fi
fi
exec "$FAKE_REAL_RM" "$@"
SHIM

  cat >"$FAKE_GPU_BINDIR/cp" <<'SHIM'
#!/usr/bin/env bash
printf 'cp %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
# A versionlock backup is the only cp that writes a .nvidia-upgrade.* path;
# FAKE_VERSIONLOCK_CP_RC simulates a backup failure.
if [[ -n "${FAKE_VERSIONLOCK_CP_RC:-}" ]]; then
  for a in "$@"; do
    case "$a" in
      *.nvidia-upgrade.*) exit "$FAKE_VERSIONLOCK_CP_RC" ;;
    esac
  done
fi
"$FAKE_REAL_CP" "$@" 2>/dev/null && exit 0
exit 0
SHIM

  # --- tee (recording, delegating) ----------------------------------------
  # A versionlock filtered write goes through `tee`; FAKE_VERSIONLOCK_TEE_RC
  # simulates a failed filtered write while leaving marker writes intact.
  cat >"$FAKE_GPU_BINDIR/tee" <<'SHIM'
#!/usr/bin/env bash
printf 'tee %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
if [[ -n "${FAKE_VERSIONLOCK_TEE_RC:-}" ]]; then
  target="${*: -1}"
  case "$target" in
    *versionlock*) exit "$FAKE_VERSIONLOCK_TEE_RC" ;;
  esac
fi
exec "${FAKE_REAL_TEE:-tee}" "$@"
SHIM

  # --- chmod (recording, delegating) ---------------------------------------
  # Records every call so a test can prove the stage dir was normalized, honors
  # FAKE_CHMOD_RC for stage-targeted calls, and otherwise runs the real chmod.
  cat >"$FAKE_GPU_BINDIR/chmod" <<'SHIM'
#!/usr/bin/env bash
printf 'chmod %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
# FAKE_DKMS_CHMOD_RC fails only the extraction-tree normalization; stage-tree
# chmods are covered by FAKE_CHMOD_RC below.
if [[ -n "${FAKE_DKMS_CHMOD_RC:-}" ]]; then
  target="${*: -1}"
  normalize=0
  for a in "$@"; do
    [[ "$a" == *a+rX* ]] && normalize=1
  done
  if [[ "$normalize" == "1" ]]; then
    case "$target" in
      "${NVIDIA_STAGE_DIR:-/nonexistent}"*) ;;
      "${TMPDIR:-/tmp}"/*) exit "$FAKE_DKMS_CHMOD_RC" ;;
    esac
  fi
fi
if [[ -n "${NVIDIA_STAGE_DIR:-}" && -n "${FAKE_CHMOD_RC:-}" \
    && "${FAKE_CHMOD_RC:-0}" != "0" ]]; then
  target="${*: -1}"
  case "$target" in
    "${NVIDIA_STAGE_DIR}"|"${NVIDIA_STAGE_DIR}".tmp.*|"${NVIDIA_STAGE_DIR}".tmp.*/*|"${NVIDIA_STAGE_DIR}"/*)
      exit "$FAKE_CHMOD_RC" ;;
  esac
fi
exec "${FAKE_REAL_CHMOD:-chmod}" "$@"
SHIM

  # --- test (recording, path-remapping) ------------------------------------
  # The kernel build-prerequisite helpers probe absolute /usr/src and
  # /lib/modules paths through `$SUDO test`. fake-sudo execs `test`, so this
  # shim receives those arguments and maps the two system prefixes under
  # FAKE_KERNEL_BUILD_ROOT. Bash's builtin `test` in callers is unaffected.
  cat >"$FAKE_GPU_BINDIR/test" <<'SHIM'
#!/usr/bin/env bash
printf 'test %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
root="${FAKE_KERNEL_BUILD_ROOT:-}"
args=()
for a in "$@"; do
  case "$a" in
    /usr/src/*|/lib/modules/*) [[ -n "$root" ]] && a="$root$a" ;;
  esac
  args+=("$a")
done
exec "${FAKE_REAL_TEST:-/usr/bin/test}" "${args[@]}"
SHIM

  # --- fake-sudo ------------------------------------------------------------
  cat >"$FAKE_GPU_BINDIR/fake-sudo" <<'SHIM'
#!/usr/bin/env bash
printf 'sudo %s\n' "$*" >>"${FAKE_GPU_CALLS:-/dev/null}"
# Mark the privilege boundary so a delegating shim (notably `rm`) can model
# what only the privileged path is allowed to do.
export FAKE_SUDO_ACTIVE=1
exec "$@"
SHIM

  if [[ "${FAKE_SMI_MISSING:-0}" == "1" ]]; then
    "$FAKE_REAL_RM" -f "$FAKE_GPU_BINDIR/nvidia-smi"
  fi
  if [[ "${FAKE_DKMS_TOOL_MISSING:-0}" == "1" ]]; then
    # Keep the shim so a staged `dkms` RPM can install it back later.
    "$FAKE_REAL_CP" "$FAKE_GPU_BINDIR/dkms" "$FAKE_GPU_STATE/dkms.shim"
    "$FAKE_REAL_RM" -f "$FAKE_GPU_BINDIR/dkms"
  fi

  chmod +x "$FAKE_GPU_BINDIR"/*
  PATH="$FAKE_GPU_BINDIR:$PATH"
  # A real /usr/sbin/dkms may be installed on the test host; when the tool is
  # meant to be missing, drop every PATH entry that still provides one so
  # `command -v dkms` fails like it would on a host without the package.
  if [[ "${FAKE_DKMS_TOOL_MISSING:-0}" == "1" ]]; then
    local filtered="" d
    local -a path_dirs=()
    IFS=: read -r -a path_dirs <<<"$PATH"
    for d in "${path_dirs[@]}"; do
      [[ -e "$d/dkms" ]] && continue
      filtered="${filtered:+$filtered:}$d"
    done
    PATH="$filtered"
  fi
  export PATH
}

# Print the recorded calls (one per line).
fake_gpu_calls() {
  cat "${FAKE_GPU_CALLS:?fake_gpu_install must run first}"
}

# Print the recorded dnf argv tokens (one per line).
fake_dnf_argv() {
  cat "${FAKE_DNF_ARGV:?fake_gpu_install must run first}"
}

# Index of the first recorded call matching the ERE, or empty when absent.
fake_gpu_first_index() {
  local pattern="$1"
  awk -v pat="$pattern" '$0 ~ pat { print NR; exit }' "${FAKE_GPU_CALLS:?fake_gpu_install must run first}"
}

# Overwrite the reported driver version inside a live fake state dir.
fake_gpu_set_driver() {
  printf '%s' "$1" >"${FAKE_GPU_STATE:?fake_gpu_install must run first}/driver_version"
}

# Remove the fake bin + recorder + state.
fake_gpu_cleanup() {
  local rm_bin="${FAKE_REAL_RM:-rm}"
  [[ -n "${FAKE_GPU_BINDIR:-}" ]] && "$rm_bin" -rf "$FAKE_GPU_BINDIR"
  [[ -n "${FAKE_GPU_CALLS:-}" ]] && "$rm_bin" -f "$FAKE_GPU_CALLS"
  [[ -n "${FAKE_DNF_ARGV:-}" ]] && "$rm_bin" -f "$FAKE_DNF_ARGV"
  [[ -n "${FAKE_GPU_STATE:-}" ]] && "$rm_bin" -rf "$FAKE_GPU_STATE"
  return 0
}

# --- optional deploy.sh sandbox harness -------------------------------------
# Deploy-flow tests call fake_gpu_install first, then fake_deploy_install to
# layer the extra doubles deploy.sh needs: a `sudo` that records calls and
# redirects absolute system paths into a hermetic sysroot, plus ctr,
# hostnamectl, sleep and an nvidia-ctk that writes its --output file. None of
# these are installed by fake_gpu_install alone, so the NVIDIA-only suites are
# unaffected. deploy.sh is made relocatable with DEPLOY_ROOT (payload) and
# DEPLOY_LOGS_ROOT (logs) so no /mnt/nvme write is required.
#
# Knobs:
#   FAKE_CTR_DELAY       seconds (real /bin/sleep) spent inside fake `ctr import`
#   FAKE_CTR_FAIL_IMAGE  controller|ffmpeg|mediamtx|strim-ddns -> that import fails
#   FAKE_PUBLIC_IP       value the seeded IMDS stub reports (default 203.0.113.10)
#   FAKE_MOUNTPOINT_RC   rc for the recording `mountpoint` shim (default 0)
#   FAKE_CONTAINERD_ACTIVE      0 -> `systemctl is-active containerd` is inactive
#   FAKE_CONTAINERD_START_RC    rc for `systemctl start containerd` (default 0)
#   FAKE_DDNS_START_RC          rc for `systemctl start strim-ddns.service`
#   FAKE_DDNS_VERIFY_START_RC   rc for `systemctl start strim-ddns-verify.service`
#   FAKE_DDNS_STOP_RC           rc for `systemctl stop strim-ddns*.service`
#   FAKE_SYSTEMCTL_BLOCK_SECONDS  real seconds the fake DDNS starts block (signal
#                               tests: deliver a signal while a start is running)
#   FAKE_INVOCATION_ID          value for `systemctl show -p InvocationID`
#   FAKE_PGREP_RC               rc for the recording `pgrep` shim; 0 models a live
#                               in-flight `ctr ... i import` orphan (default 1)
fake_deploy_install() {
  FAKE_DEPLOY_BINDIR="$(mktemp -d)"
  FAKE_DEPLOY_ROOT="$(mktemp -d)"
  FAKE_SYSROOT="$(mktemp -d)"
  FAKE_DEPLOY_SLEEP_LOG="$(mktemp)"
  FAKE_CTR_STARTS="$(mktemp)"
  FAKE_CTR_IMAGES="$(mktemp)"
  export FAKE_DEPLOY_BINDIR FAKE_DEPLOY_ROOT FAKE_SYSROOT \
    FAKE_DEPLOY_SLEEP_LOG FAKE_CTR_STARTS FAKE_CTR_IMAGES
  : >"$FAKE_DEPLOY_SLEEP_LOG"
  : >"$FAKE_CTR_STARTS"
  : >"$FAKE_CTR_IMAGES"

  cat >"$FAKE_DEPLOY_BINDIR/sudo" <<'SHIM'
#!/usr/bin/env bash
printf 'sudo %s\n' "$*" >>"${FAKE_GPU_CALLS:?}"
# Drop owner/group flags so install(1) works for a non-root test user.
args=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|-g) shift; [ "$#" -gt 0 ] && shift ;;
    *) args+=("$1"); shift ;;
  esac
done
if [ "${args[0]:-}" = "chown" ]; then
  exit 0
fi
# Redirect absolute system paths into the hermetic sysroot before exec.
remapped=()
for a in "${args[@]}"; do
  case "$a" in
    /etc/*|/var/*|/run/*|/usr/local/*|/lib/*) a="${FAKE_SYSROOT}${a}" ;;
  esac
  remapped+=("$a")
done
exec "${remapped[@]}"
SHIM

  cat >"$FAKE_DEPLOY_BINDIR/chown" <<'SHIM'
#!/usr/bin/env bash
exit 0
SHIM

  cat >"$FAKE_DEPLOY_BINDIR/hostnamectl" <<'SHIM'
#!/usr/bin/env bash
printf 'hostnamectl %s\n' "$*" >>"${FAKE_GPU_CALLS:?}"
exit 0
SHIM

  cat >"$FAKE_DEPLOY_BINDIR/sleep" <<'SHIM'
#!/usr/bin/env bash
printf 'sleep %s\n' "$*" >>"${FAKE_DEPLOY_SLEEP_LOG:?}"
exit 0
SHIM

  cat >"$FAKE_DEPLOY_BINDIR/ctr" <<'SHIM'
#!/usr/bin/env bash
printf 'ctr %s\n' "$*" >>"${FAKE_GPU_CALLS:?}"
img=""
for a in "$@"; do
  case "$a" in
    *strimserver-container.tar) img=strimserver ;;
    *controller-container.tar) img=controller ;;
    *ffmpeg-container.tar) img=ffmpeg ;;
    *mediamtx-container.tar) img=mediamtx ;;
    *strim-ddns-container.tar) img=strim-ddns ;;
  esac
done
ref=""
case "$*" in
  *' i import '*)
    printf '%s\n' "$(date +%s%N 2>/dev/null)" >>"${FAKE_CTR_STARTS:?}"
    # Model containerd storing each tar's tag in fully-qualified form. The
    # values are assembled from parts so this test data is not mistaken for a
    # shipped container reference. The ref is recorded only after a successful
    # import below, so a simulated failure leaves no stored image.
    fq='docker.io/'
    lib='library/'
    case "$img" in
      strimserver) ref="${fq}${lib}strimserver:latest" ;;
      controller) ref="${FAKE_CTR_CONTROLLER_REF:-${fq}${lib}strimserver-controller-go:latest}" ;;
      ffmpeg) ref="${fq}${lib}ffmpeg:latest" ;;
      mediamtx) ref="${fq}${lib}mediamtx:latest" ;;
      strim-ddns) ref="${fq}${lib}strim-ddns:latest" ;;
      *) ref="" ;;
    esac
    ;;
  *'images tag '*)
    # The short destination tag is the last argv token; record it so a later
    # `images ls -q` reports the post-tag state.
    dst=""
    for a in "$@"; do dst="$a"; done
    printf '%s\n' "$dst" >>"${FAKE_CTR_IMAGES:?}"
    exit 0 ;;
  *'images ls -q'*)
    cat "${FAKE_CTR_IMAGES:?}" 2>/dev/null || true
    exit 0 ;;
esac
if [ -n "${FAKE_CTR_DELAY:-}" ]; then /bin/sleep "$FAKE_CTR_DELAY"; fi
if [ -n "${FAKE_CTR_FAIL_IMAGE:-}" ] && [ "$img" = "${FAKE_CTR_FAIL_IMAGE}" ]; then
  printf 'ctr: failed to import %s\n' "$img" >&2
  exit 1
fi
[ -z "$ref" ] || printf '%s\n' "$ref" >>"${FAKE_CTR_IMAGES:?}"
exit 0
SHIM

  cat >"$FAKE_DEPLOY_BINDIR/nvidia-ctk" <<'SHIM'
#!/usr/bin/env bash
printf 'nvidia-ctk %s\n' "$*" >>"${FAKE_GPU_CALLS:?}"
out=""
for a in "$@"; do
  case "$a" in
    --output=*) out="${a#--output=}" ;;
  esac
done
if [ -n "$out" ]; then
  target="$out"
  case "$out" in
    /etc/*|/var/*|/run/*) target="${FAKE_SYSROOT}${out}" ;;
  esac
  "${FAKE_REAL_MKDIR:-mkdir}" -p "$(dirname "$target")" 2>/dev/null || true
  printf '{"cdiVersion":"0.5.0","devices":[],"containerEdits":{}}\n' \
    >"$target" 2>/dev/null || true
fi
exit 0
SHIM

  cat >"$FAKE_DEPLOY_BINDIR/timeout" <<'SHIM'
#!/usr/bin/env bash
# Record the full argv, then execute the wrapped command with its options
# stripped, so deploy.sh's `sudo timeout -k 5 <n> systemctl ...` reaches the
# fake systemctl and its rc is observable.
printf 'timeout %s\n' "$*" >>"${FAKE_GPU_CALLS:?}"
args=("$@")
i=0
while [ "$i" -lt "${#args[@]}" ]; do
  case "${args[$i]}" in
    -k|--kill-after=*) i=$((i + 2)) ;;
    -s|--signal) i=$((i + 2)) ;;
    -*) i=$((i + 1)) ;;
    *) break ;;
  esac
done
i=$((i + 1))
if [ "$i" -ge "${#args[@]}" ]; then
  exit 0
fi
exec "${args[@]:$i}"
SHIM

  cat >"$FAKE_DEPLOY_BINDIR/journalctl" <<'SHIM'
#!/usr/bin/env bash
# Recording shim: the fake sudo logs `sudo journalctl ...`; this logs the bare
# argv too. --show-cursor emits a parseable cursor; -f returns immediately
# (never blocks the test).
printf 'journalctl %s\n' "$*" >>"${FAKE_GPU_CALLS:?}"
case " $* " in
  *' --show-cursor '*) printf '%s\n' '-- cursor: s=fakecursor;c=1' ;;
esac
exit 0
SHIM

  cat >"$FAKE_DEPLOY_BINDIR/mountpoint" <<'SHIM'
#!/usr/bin/env bash
printf 'mountpoint %s\n' "$*" >>"${FAKE_GPU_CALLS:?}"
exit "${FAKE_MOUNTPOINT_RC:-0}"
SHIM

  cat >"$FAKE_DEPLOY_BINDIR/pgrep" <<'SHIM'
#!/usr/bin/env bash
# Recording shim: the deploy's orphan-import guard runs `timeout ... pgrep -f
# 'ctr .* i import'`. FAKE_PGREP_RC=0 models a live orphan; the default (1)
# models none, so no real process scan leaks between tests.
printf 'pgrep %s\n' "$*" >>"${FAKE_GPU_CALLS:?}"
exit "${FAKE_PGREP_RC:-1}"
SHIM

  chmod +x "$FAKE_DEPLOY_BINDIR"/*
  PATH="$FAKE_DEPLOY_BINDIR:$PATH"
  export PATH
  mkdir -p "$FAKE_SYSROOT/run"
  DEPLOY_ROOT="$FAKE_DEPLOY_ROOT"
  DEPLOY_LOGS_ROOT="$FAKE_DEPLOY_ROOT/logs"
  # The lock lives under /run on the host (root-owned); relocate it into the
  # hermetic sysroot so deploy.sh's sudo touch + read-only open both work.
  DEPLOY_LOCK_FILE="$FAKE_SYSROOT/run/strimserver-deploy.lock"
  export DEPLOY_ROOT DEPLOY_LOGS_ROOT DEPLOY_LOCK_FILE
}

# Seed a standard deploy payload + canonical containerd config. Tests adjust
# individual files afterwards (e.g. ENABLE_DDNS, the loaded driver version).
fake_deploy_seed_baseline() {
  local root="$FAKE_DEPLOY_ROOT" sys="$FAKE_SYSROOT"
  "${FAKE_REAL_MKDIR:-mkdir}" -p "$root/config" "$root/bin" \
    "$sys/etc/containerd" "$sys/etc/systemd/system" "$sys/etc/cdi" \
    "$sys/var/run/cdi" "$sys/etc/strim-ddns"
  cat >"$root/imdslib.sh" <<'EOF'
get_public_ip() { printf '%s\n' "${FAKE_PUBLIC_IP-203.0.113.10}"; }
get_instance_type() { printf '%s\n' "g4dn.xlarge"; }
EOF
  : >"$root/fish-deploy.sh"
  : >"$root/bin/transcode.sh"
  : >"$root/bin/notify"
  : >"$root/strimserver.service"
  : >"$root/strimserver-offline-2160p60.mp4"
  : >"$root/controller-container.tar"
  : >"$root/ffmpeg-container.tar"
  : >"$root/mediamtx-container.tar"
  : >"$root/strim-ddns.service"
  : >"$root/strim-ddns.timer"
  printf '[Unit]\nConditionPathIsMountPoint=/mnt/nvme\n' \
    >"$root/containerd-nvme.conf"
  printf 'ENABLE_DDNS=false\nDDNS_HOST=strim\nDDNS_DOMAIN=\n' \
    >"$root/config/strimserver.env"
  printf "root='/mnt/nvme/containerd'\nstate='/mnt/nvme/containerd-state'\n\n" \
    >"$sys/etc/containerd/config.toml"
  : >"$sys/etc/resolv.conf"
  : >"$sys/etc/hosts"
}

fake_deploy_cleanup() {
  local rm_bin="${FAKE_REAL_RM:-rm}"
  [[ -n "${FAKE_DEPLOY_BINDIR:-}" ]] && "$rm_bin" -rf "$FAKE_DEPLOY_BINDIR"
  [[ -n "${FAKE_DEPLOY_ROOT:-}" ]] && "$rm_bin" -rf "$FAKE_DEPLOY_ROOT"
  [[ -n "${FAKE_SYSROOT:-}" ]] && "$rm_bin" -rf "$FAKE_SYSROOT"
  [[ -n "${FAKE_DEPLOY_SLEEP_LOG:-}" ]] && "$rm_bin" -f "$FAKE_DEPLOY_SLEEP_LOG"
  [[ -n "${FAKE_CTR_STARTS:-}" ]] && "$rm_bin" -f "$FAKE_CTR_STARTS"
  [[ -n "${FAKE_CTR_IMAGES:-}" ]] && "$rm_bin" -f "$FAKE_CTR_IMAGES"
  return 0
}
