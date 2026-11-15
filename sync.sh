#!/usr/bin/env bash
set -euo pipefail

sync_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
builder_image=rust:1.97.1-bookworm

refresh_desktop_caches() {
  if [[ ${PHONE_SKIP_CACHE_REFRESH:-0} == 1 ]]; then
    return
  fi
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
  fi
  if command -v kbuildsycoca6 >/dev/null 2>&1; then
    kbuildsycoca6 >/dev/null 2>&1 || true
  fi
}

install_files() {
  local binary=$1
  local escaped_home=$HOME
  escaped_home=${escaped_home//\\/\\\\}
  escaped_home=${escaped_home//&/\\&}
  escaped_home=${escaped_home//|/\\|}

  mkdir -p \
    "$HOME/.local/bin" \
    "$HOME/.local/share/icons/hicolor/scalable/apps" \
    "$HOME/.local/share/applications" \
    "$HOME/.local/share/desktop-directories" \
    "$HOME/.config/menus/applications-merged"
  install -m 0755 "$binary" "$HOME/.local/bin/phone"
  install -m 0644 "$sync_root/.icons/fallback/phone-management.svg" \
    "$HOME/.local/share/icons/hicolor/scalable/apps/phone-management.svg"
  sed "s|@HOME@|$escaped_home|g" "$sync_root/packaging/phone.desktop.in" |
    install -m 0644 /dev/stdin "$HOME/.local/share/applications/phone.desktop"
  install -m 0644 "$sync_root/packaging/phone.menu" \
    "$HOME/.config/menus/applications-merged/phone.menu"
  install -m 0644 "$sync_root/packaging/rileys-stuff.directory" \
    "$HOME/.local/share/desktop-directories/rileys-stuff.directory"
  refresh_desktop_caches
}

install_fallback_icons() {
  local config_root=${XDG_CONFIG_HOME:-$HOME/.config}/phone
  local fallback_directory="$config_root/icons/fallback"
  local icon

  mkdir -p "$fallback_directory"
  for icon in "$sync_root"/.icons/fallback/*.svg; do
    [[ -f $icon ]] || continue
    install -m 0644 "$icon" "$fallback_directory/$(basename -- "$icon")"
  done
}

run_post_install_sync() {
  local phone="$HOME/.local/bin/phone"
  if [[ -x $phone ]]; then
    "$phone" sync >/dev/null 2>&1 || true
  fi
}

uninstall_files() {
  rm -f -- \
    "$HOME/.local/bin/phone" \
    "$HOME/.local/share/icons/hicolor/scalable/apps/phone-management.svg" \
    "$HOME/.local/share/applications/phone.desktop" \
    "$HOME/.config/menus/applications-merged/phone.menu"
  remove_generated_app_shortcuts
  refresh_desktop_caches
}

remove_generated_app_shortcuts() {
  local path
  local applications="$HOME/.local/share/applications"
  local directories="$HOME/.local/share/desktop-directories"
  local menu="$HOME/.config/menus/applications-merged/phone-app-sync.menu"
  local manifest="$HOME/.local/share/phone/desktop-app-sync.json"

  for path in "$applications"/phone-sync-*.desktop "$directories"/phone-sync-*.directory; do
    if [[ -f $path && ! -L $path ]] &&
      grep -Fq 'X-Phone-Management-Generated=true' "$path"; then
      rm -f -- "$path"
    fi
  done

  if [[ -f $menu && ! -L $menu ]] &&
    grep -Fq '<!-- X-Phone-Management-Generated=true -->' "$menu"; then
    rm -f -- "$menu"
  fi

  if [[ -f $manifest && ! -L $manifest ]] &&
    grep -Fq '"generated_by": "riley-phone-management"' "$manifest"; then
    rm -f -- "$manifest"
  fi
}

run_shell_tests() {
  PHONE_SYNC_INTERNAL=1 bash "$sync_root/tests/sync_test.sh"
}

run_builder() {
  local mode=$1
  local output_directory=${2:-}
  local container_command='mkdir -p /tmp/phone-source'
  container_command+=' && tar -C /source --exclude=./.git --exclude=./target --exclude=./.superpowers -cf /tmp/phone-source.tar .'
  container_command+=' && tar -C /tmp/phone-source -xf /tmp/phone-source.tar'
  container_command+=' && cd /tmp/phone-source'
  container_command+=' && rustup component add rustfmt clippy'
  container_command+=' && cargo fmt --all -- --check'
  container_command+=' && cargo clippy --all-targets --all-features -- -D warnings'
  container_command+=' && cargo test --all-features'
  local docker_arguments=(
    run --rm --cpus=1
    -e CARGO_HOME=/tmp/cargo-home
    -e CARGO_HTTP_TIMEOUT=300
    -e CARGO_NET_RETRY=10
    -e CARGO_TARGET_DIR=/tmp/target
    -v "$sync_root:/source:ro"
    -w /tmp
  )
  if [[ $mode == build ]]; then
    container_command+=' && cargo build --release && cp /tmp/target/release/phone /output/phone'
    docker_arguments+=(-v "$output_directory:/output")
  fi
  docker "${docker_arguments[@]}" "$builder_image" sh -c "$container_command"
}

run_workflow() {
  case ${1:-} in
    --uninstall)
      uninstall_files
      ;;
    --test|--tests)
      run_shell_tests
      run_builder test
      ;;
    "")
      run_shell_tests
      build_directory=$(mktemp -d /tmp/phone-build.XXXXXX)
      if [[ $build_directory != /tmp/phone-build.* ]]; then
        printf 'Unsafe build path: %s\n' "$build_directory" >&2
        exit 1
      fi
      trap 'rm -rf -- "$build_directory"' EXIT
      run_builder build "$build_directory"
      install_files "$build_directory/phone"
      install_fallback_icons
      run_post_install_sync
      ;;
    *)
      printf 'Usage: %s [--test|--tests|--uninstall]\n' "$0" >&2
      return 2
      ;;
  esac
}

main() {
  if [[ ${PHONE_SYNC_INTERNAL:-0} == 1 ]]; then
    run_workflow "$@"
    return
  fi

  local output_file
  local status

  printf 'Started.\n'
  if ! output_file=$(mktemp /tmp/phone-sync.XXXXXX); then
    printf 'Error: unable to create a temporary output log.\n' >&2
    return 1
  fi

  if PHONE_SYNC_INTERNAL=1 bash "$sync_root/sync.sh" "$@" >"$output_file" 2>&1; then
    rm -f -- "$output_file" || true
    printf 'Done.\n'
    return
  else
    status=$?
  fi

  printf 'Error: sync failed.\n' >&2
  cat -- "$output_file" >&2 || true
  rm -f -- "$output_file" || true
  return "$status"
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
  main "$@"
fi
