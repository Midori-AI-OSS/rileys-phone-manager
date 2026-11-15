#!/usr/bin/env bash
set -euo pipefail

sync_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
test_home=$(mktemp -d /tmp/phone-sync-test.XXXXXX)
trap 'rm -rf -- "$test_home"' EXIT

export HOME=$test_home
export PHONE_SYNC_TEST_HOME=$test_home
export PHONE_SKIP_CACHE_REFRESH=1
export XDG_CONFIG_HOME="$test_home/xdg"

assert_grouped_menu() {
  local menu_file=$1
  local desktop_file=$2

  awk -v desktop_file="$desktop_file" '
    /<Name>rileys-stuff<\/Name>/ { group_seen=1 }
    /<Include>/ && !group_seen { root_include=1 }
    group_seen && index($0, "<Filename>" desktop_file "</Filename>") {
      launcher_seen=1
    }
    END { exit (group_seen && launcher_seen && !root_include) ? 0 : 1 }
  ' "$menu_file"
}

if [[ ${PHONE_SYNC_INTERNAL:-0} != 1 ]]; then
  printf 'sync tests must run through sync.sh\n' >&2
  exit 2
fi

test -x "$sync_root/sync.sh"
test -f "$sync_root/Cargo.toml"
test -f "$sync_root/defaults/apps.toml"
test -f "$sync_root/.icons/fallback/phone-management.svg"
test -f "$sync_root/.icons/fallback/com.facebook.aura.svg"
test -f "$sync_root/packaging/phone.desktop.in"
test -f "$sync_root/packaging/phone.menu"
test -f "$sync_root/packaging/rileys-stuff.directory"
assert_grouped_menu "$sync_root/packaging/phone.menu" phone.desktop

source "$sync_root/sync.sh"
fake_binary="$test_home/phone"
printf '#!/bin/sh\nexit 0\n' >"$fake_binary"
chmod 0755 "$fake_binary"
install_files "$fake_binary"
test -f "$HOME/.local/share/applications/phone.desktop"
grep -Fxq "Name=Riley's Phone Manager" "$HOME/.local/share/applications/phone.desktop"
awk '
  /^Actions=ControlPhone;$/ {action_listed=1}
  /^\[Desktop Action ControlPhone\]$/ {action_seen=1}
  action_seen && /^Name=Control Phone$/ {action_named=1}
  action_seen && /^Icon=phone-management$/ {action_icon=1}
  action_seen && /^Exec=.*\/phone screen$/ {action_exec=1}
  END {exit !(action_listed && action_seen && action_named && action_icon && action_exec)}
' "$HOME/.local/share/applications/phone.desktop"
if grep -Fq '@HOME@' "$HOME/.local/share/applications/phone.desktop"; then
  printf 'desktop action HOME path was not substituted\n' >&2
  exit 1
fi
test -f "$HOME/.local/share/desktop-directories/rileys-stuff.directory"
grep -Fq "Name=Riley's Stuff" \
  "$HOME/.local/share/desktop-directories/rileys-stuff.directory"
assert_grouped_menu "$HOME/.config/menus/applications-merged/phone.menu" phone.desktop
uninstall_files
test -f "$HOME/.local/share/desktop-directories/rileys-stuff.directory"

mkdir -p "$XDG_CONFIG_HOME/phone/icons/fallback"
printf 'keep this icon\n' >"$XDG_CONFIG_HOME/phone/icons/fallback/user.svg"
install_fallback_icons
cmp -s \
  "$sync_root/.icons/fallback/phone-management.svg" \
  "$XDG_CONFIG_HOME/phone/icons/fallback/phone-management.svg"
cmp -s \
  "$sync_root/.icons/fallback/com.facebook.aura.svg" \
  "$XDG_CONFIG_HOME/phone/icons/fallback/com.facebook.aura.svg"
test -f "$XDG_CONFIG_HOME/phone/icons/fallback/user.svg"

mkdir -p "$HOME/.local/bin"
cat >"$HOME/.local/bin/phone" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$PHONE_SYNC_TEST_LOG"
printf 'hidden stdout\n'
printf 'hidden stderr\n' >&2
exit 42
EOF
chmod 0755 "$HOME/.local/bin/phone"
export PHONE_SYNC_TEST_LOG="$test_home/phone-sync.log"
sync_output=$(run_post_install_sync 2>&1)
test -z "$sync_output"
test "$(cat "$PHONE_SYNC_TEST_LOG")" = sync
rm -f "$HOME/.local/bin/phone"
sync_output=$(run_post_install_sync 2>&1)
test -z "$sync_output"

workflow_log="$test_home/workflow.log"
(
  run_shell_tests() { printf 'tests\n' >>"$workflow_log"; }
  run_builder() {
    printf 'build:%s\n' "$1" >>"$workflow_log"
    if [[ $1 == build ]]; then
      : >"$2/phone"
    fi
  }
  install_files() { printf 'install\n' >>"$workflow_log"; }
  install_fallback_icons() { printf 'fallbacks\n' >>"$workflow_log"; }
  run_post_install_sync() { printf 'phone-sync\n' >>"$workflow_log"; }
  run_workflow
)
test "$(cat "$workflow_log")" = $'tests\nbuild:build\ninstall\nfallbacks\nphone-sync'

for mode in --test --uninstall; do
  : >"$workflow_log"
  (
    run_shell_tests() { printf 'tests\n' >>"$workflow_log"; }
    run_builder() { printf 'build:%s\n' "$1" >>"$workflow_log"; }
    install_files() { printf 'install\n' >>"$workflow_log"; }
    install_fallback_icons() { printf 'fallbacks\n' >>"$workflow_log"; }
    run_post_install_sync() { printf 'phone-sync\n' >>"$workflow_log"; }
    uninstall_files() { printf 'uninstall\n' >>"$workflow_log"; }
    run_workflow "$mode"
  )
  if grep -Fq phone-sync "$workflow_log"; then
    printf 'unexpected phone sync for %s\n' "$mode" >&2
    exit 1
  fi
done

test -f "$HOME/.local/bin/phone" || true

generated_app="$HOME/.local/share/applications/phone-sync-test.desktop"
user_prefixed_app="$HOME/.local/share/applications/phone-sync-user-created.desktop"
user_app="$HOME/.local/share/applications/user-created.desktop"
generated_directory="$HOME/.local/share/desktop-directories/phone-sync-test.directory"
user_directory="$HOME/.local/share/desktop-directories/user-created.directory"
generated_menu="$HOME/.config/menus/applications-merged/phone-app-sync.menu"
generated_manifest="$HOME/.local/share/phone/desktop-app-sync.json"
mkdir -p \
  "$(dirname -- "$generated_app")" \
  "$(dirname -- "$user_directory")" \
  "$(dirname -- "$generated_menu")" \
  "$(dirname -- "$generated_manifest")"
printf 'X-Phone-Management-Generated=true\n' >"$generated_app"
printf 'user app with reserved prefix\n' >"$user_prefixed_app"
printf 'user app\n' >"$user_app"
printf 'X-Phone-Management-Generated=true\n' >"$generated_directory"
printf 'user directory\n' >"$user_directory"
printf '<!-- X-Phone-Management-Generated=true -->\n' >"$generated_menu"
printf '{"generated_by": "riley-phone-management"}\n' >"$generated_manifest"

PHONE_SYNC_INTERNAL=1 bash "$sync_root/sync.sh" --uninstall

test ! -e "$generated_app"
test -f "$user_prefixed_app"
test -f "$user_app"
test ! -e "$generated_directory"
test -f "$user_directory"
test ! -e "$generated_menu"
test ! -e "$generated_manifest"

printf 'sync shell checks passed\n'
