#!/usr/bin/env bash

# Write the system fish config without ever reading it back as the unprivileged
# user. deploy.sh runs under `umask 077`, so a `sudo mkdir` would leave
# /etc/fish at 0700 root:root and the file at 0600 root:root; a later
# `cat /etc/fish/config.fish ... | sudo tee` then fails to traverse/read it,
# truncating the config. Here the header + prompt are composed in a user-owned
# temp file and installed atomically with explicit modes.
fish_write_system_config() {
   local config_file="$1"
   local prompt_file="$2"
   local sudo_cmd="${3:-sudo}"
   local config_dir
   local tmp

   [[ -n "$config_file" && -n "$prompt_file" ]] || return 1

   config_dir="$(dirname "$config_file")"

   "$sudo_cmd" install -d -m 0755 "$config_dir" || return 1
   "$sudo_cmd" chmod 0755 "$config_dir" || return 1

   tmp="$(mktemp)" || return 1
   {
      printf "if status is-interactive\n"
      printf "   fish_vi_key_bindings\n"
      printf "end\n\n"
      printf "set -gx fish_color_host_remote brcyan\n"
   } > "$tmp" || { rm -f "$tmp"; return 1; }

   cat "$prompt_file" >> "$tmp" || { rm -f "$tmp"; return 1; }

   "$sudo_cmd" install -m 0644 "$tmp" "$config_file" || { rm -f "$tmp"; return 1; }

   rm -f "$tmp" || return 1
}

# Write an /etc/shells-style file containing the fish shell followed by the
# preserved original entries. deploy.sh runs under `umask 077`, so a plain
# `sudo cp` leaves /etc/shells.original at 0600 root:root and an unprivileged
# `cat` then cannot read it, truncating /etc/shells. Here the original is
# explicitly chmodded 0644 before it is read and the combined result is
# installed atomically with a fixed mode.
fish_write_system_shells() {
   local fish_shell="$1"
   local original_file="$2"
   local shells_file="$3"
   local sudo_cmd="${4:-sudo}"
   local tmp

   [[ -n "$fish_shell" && -n "$original_file" && -n "$shells_file" ]] || return 1

   if [[ ! -s "$original_file" ]]; then
      "$sudo_cmd" install -m 0644 "$shells_file" "$original_file" || return 1
   fi

   "$sudo_cmd" chmod 0644 "$original_file" || return 1

   tmp="$(mktemp)" || return 1
   {
      echo "$fish_shell"
      cat "$original_file"
   } > "$tmp" || { rm -f "$tmp"; return 1; }

   "$sudo_cmd" install -m 0644 "$tmp" "$shells_file" || { rm -f "$tmp"; return 1; }

   rm -f "$tmp" || return 1
}

# Run a privileged mutation so its failure carries the probe rc and captured
# output instead of vanishing under a caller's `set -e` (EF6). deploy.sh defines
# deploy_run_or_refuse; other consumers (e.g. tools/bandwidth-test) source this
# file without it, so fall back to an equivalent local refusal.
fish_run_or_refuse() {
   if declare -F deploy_run_or_refuse >/dev/null 2>&1; then
      deploy_run_or_refuse "$@"
      return 0
   fi
   local stage="$1" rc=0 output
   shift
   output="$("$@" 2>&1)" || rc=$?
   if [ "$rc" -ne 0 ]; then
      printf '\n*** ERROR: %s failed (probe rc %s). ***\n' "$stage" "$rc" >&2
      printf -- '--- captured output ---\n%s\n--- end captured output ---\n' \
         "${output:-<empty>}" >&2
      return "$rc"
   fi
}

# Tests source this file to exercise fish_write_system_config without running
# the network install or touching the real /etc. `return` keeps a sourced
# parent (deploy.sh) alive; `exit` handles a direct invocation.
if [[ "${FISH_DEPLOY_LIB_ONLY:-0}" == "1" ]]; then
   if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then
      return 0
   fi
   exit 0
fi

# fish is an operator convenience shell, not required by strimserver. The pinned
# release URL below is x86_64-only; on any other architecture (e.g. aarch64 on
# the g5g.2xlarge arm64 target) we skip the install loudly rather than download
# a wrong-arch binary. This script is `source`d by deploy.sh, so the guard uses
# `return` - an `exit` would kill the parent deploy.
MACHINE="$(uname -m)"
if [[ "$MACHINE" != "x86_64" && "$MACHINE" != "amd64" ]]; then
   printf "\n*** fish shell: skipped on %s ***\n" "$MACHINE"
   printf "The pinned fish 4.9.3 release URL is x86_64-only and strimserver does not\n"
   printf "ship a pinned aarch64 fish build. fish is an operator convenience shell,\n"
   printf "not required by strimserver - install it manually later if you want it:\n"
   printf "  sudo dnf install fish     # or build from https://github.com/fish-shell/fish-shell\n\n"
   return 0
fi

printf "configuring fish shell...\n"
FISH_DIST_URL="https://github.com/fish-shell/fish-shell/releases/download/4.9.3/fish-4.9.3-linux-x86_64.tar.xz"
FISH_DIST_CHECKSUM="8f643d10ad1abb0ef7072764c01ceb5cf61b2d373fda400cf60f0bad69b7e095"
FISH_TEMP_DIR="$(mktemp -d)"
FISH_DIST_FILE="$FISH_TEMP_DIR/fish-bin.tar.xz"
FISH_SYSTEM_CONFIG_FILE="/etc/fish/config.fish"
FISH_VENDOR_COMPLETIONS_DIR="/usr/share/fish/vendor_completions.d"
set -x
# EF5/D25: bound the network download. --timeout/--tries cover a stalled or
# flapping connection; the outer timeout is the hard ceiling for the whole
# transfer so a sourced helper can never hang the deploy indefinitely.
timeout -k 10 300 wget --timeout=30 --tries=3 "$FISH_DIST_URL" -O "$FISH_DIST_FILE"
echo "$FISH_DIST_CHECKSUM  $FISH_DIST_FILE" | sha256sum --check -
sudo tar -xvJf "$FISH_DIST_FILE" -C /usr/local/bin
sudo chmod 0755 /usr/local/bin/fish /usr/local/bin/fish_indent /usr/local/bin/fish_key_reader 2>/dev/null || true
fish_write_system_config "$FISH_SYSTEM_CONFIG_FILE" prompt_login.fish
rm -f /mnt/nvme/prompt_login.fish

fish_run_or_refuse "fish vendor completions directory" \
   sudo mkdir -p "$FISH_VENDOR_COMPLETIONS_DIR"
fish_run_or_refuse "fish vendor completions mode" \
   sudo chmod 0755 "$FISH_VENDOR_COMPLETIONS_DIR"

FISH_SHELL=$(which fish)
fish_write_system_shells "$FISH_SHELL" /etc/shells.original /etc/shells
sudo usermod -s "$FISH_SHELL" ec2-user
fish --version
set +x
printf "fish shell configured!\n"
rm -rf "$FISH_TEMP_DIR"

