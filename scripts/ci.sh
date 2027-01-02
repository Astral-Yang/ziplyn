#!/usr/bin/env bash
# Unified, platform-aware CI entrypoint shared by GitHub Actions and local dev.
#
# Examples:
#   scripts/ci.sh                                  # Full CI for current platform
#   scripts/ci.sh fast                             # Quick local gate: fmt + icons + clippy
#   scripts/ci.sh fmt clippy test                  # Run selected steps in order
#   scripts/ci.sh --offline --skip boundaries check
#   scripts/ci.sh test -- -p ziplark-core --test conflict
#   scripts/ci.sh test -- --nocapture
#   scripts/ci.sh --platform windows build         # Native on Windows, WSL MinGW cross-build on Linux
#   scripts/ci.sh --platform macos --dry-run all   # Inspect exact commands for another platform
#
# Environment:
#   WIN_TARGET       Windows Rust target (default: x86_64-pc-windows-msvc)
#   CARGO_TARGET_DIR Optional Cargo target directory (default: target)
#   DEB_VERSION      Version string for Linux .deb verification (default: 1.0.0)
#   CARGO_NET_OFFLINE Set to true to avoid network access in Cargo
set -euo pipefail
umask 0022

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

# Make local rustup/cargo available in non-interactive shells if needed.
if ! command -v cargo >/dev/null 2>&1 && [[ -f "$HOME/.cargo/env" ]]; then
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi

PLATFORM="auto"
DRY_RUN=0
OFFLINE=0
TARGET_DIR_ARG=""
STEPS=()
SKIP_STEPS=()
EXTRA_ARGS=()

usage() {
  cat <<'EOF'
Usage: scripts/ci.sh [OPTIONS] [STEP...] [-- CARGO_ARGS...]

Options:
  --platform <auto|linux|macos|windows>  Override target CI platform (default: auto)
  --target-dir <DIR>                     Override CARGO_TARGET_DIR
  --offline                              Export CARGO_NET_OFFLINE=true for offline runs
  --skip <STEP>                          Skip a step (repeatable)
  --dry-run                              Print commands without executing them
  -h, --help                             Show this help message

Steps (one or more; default: all):
  all         Run full CI pipeline for the selected platform
  fast        Quick local gate (fmt, icons, clippy; no network boundaries or release build)
  fmt         Run cargo fmt --check on desktop and shell-ext
  boundaries  Run scripts/check-boundaries.py (linux)
  icons       Run platform icon verification checks
  clippy      Run cargo clippy with -D warnings
  check       Run CI check bundle (fmt, boundaries, icons, clippy per platform)
  test        Run tests (pass extra cargo args after --)
  build       Build release binaries for the platform
  package     Verify Linux .deb packaging (linux only)
  smoke       Run Windows PE import & runtime smoke test (windows only)

Cross-platform note:
  Running --platform windows from Linux/WSL delegates build/test/clippy to
  scripts/build-windows.sh (MinGW x86_64-pc-windows-gnu).
EOF
}

is_known_step() {
  case "$1" in
    all|fast|fmt|boundaries|icons|clippy|check|test|build|package|smoke) return 0 ;;
    *) return 1 ;;
  esac
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --platform)
      [[ $# -ge 2 ]] || { echo "Missing value for --platform" >&2; exit 2; }
      PLATFORM="$2"
      shift 2
      ;;
    --target-dir)
      [[ $# -ge 2 ]] || { echo "Missing value for --target-dir" >&2; exit 2; }
      TARGET_DIR_ARG="$2"
      shift 2
      ;;
    --skip)
      [[ $# -ge 2 ]] || { echo "Missing value for --skip" >&2; exit 2; }
      is_known_step "$2" || { echo "Unknown step for --skip: $2" >&2; exit 2; }
      SKIP_STEPS+=("$2")
      shift 2
      ;;
    --offline)
      OFFLINE=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      EXTRA_ARGS=("$@")
      break
      ;;
    *)
      if is_known_step "$1"; then
        STEPS+=("$1")
        shift
      else
        echo "Unknown argument: $1" >&2
        usage >&2
        exit 2
      fi
      ;;
  esac
done

if [[ ${#STEPS[@]} -eq 0 ]]; then
  STEPS=("all")
fi

detect_host_os() {
  case "$(uname -s)" in
    Linux*) echo "linux" ;;
    Darwin*) echo "macos" ;;
    MINGW*|MSYS*|CYGWIN*) echo "windows" ;;
    *)
      echo "Unsupported OS: $(uname -s). Pass --platform linux|macos|windows." >&2
      exit 2
      ;;
  esac
}

HOST_OS="$(detect_host_os)"
if [[ "$PLATFORM" == "auto" ]]; then
  PLATFORM="$HOST_OS"
fi

case "$PLATFORM" in
  linux|macos|windows) ;;
  *)
    echo "Unsupported platform: $PLATFORM (expected linux, macos, or windows)" >&2
    exit 2
    ;;
esac

if [[ -n "$TARGET_DIR_ARG" ]]; then
  export CARGO_TARGET_DIR="$TARGET_DIR_ARG"
fi
if [[ "$OFFLINE" -eq 1 ]]; then
  export CARGO_NET_OFFLINE=true
fi

IS_WSL_WIN_CROSS=0
if [[ "$HOST_OS" == "linux" && "$PLATFORM" == "windows" ]]; then
  IS_WSL_WIN_CROSS=1
fi

WIN_TARGET="${WIN_TARGET:-x86_64-pc-windows-msvc}"
DEB_VERSION="${DEB_VERSION:-1.0.0}"
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
TEST_PKGS=(-p ziplark-core -p ziplark-cli -p ziplark-mcp -p ziplyn-desktop -p ziplyn-shell-ext)
CLIPPY_PKGS=(-p ziplyn-desktop -p ziplyn-shell-ext)
RELEASE_BINS=(-p ziplyn-desktop -p ziplark-cli -p ziplark-mcp)

should_skip() {
  local needle="$1" s
  for s in "${SKIP_STEPS[@]+"${SKIP_STEPS[@]}"}"; do
    if [[ "$s" == "$needle" ]]; then
      return 0
    fi
  done
  return 1
}

run_cmd() {
  if [[ "$DRY_RUN" -eq 1 ]]; then
    printf '  [dry-run]'
    printf ' %q' "$@"
    printf '\n'
    return 0
  fi
  "$@"
}

require_cmd() {
  local tool="$1" hint="${2:-}"
  if [[ "$DRY_RUN" -eq 1 ]]; then
    return 0
  fi
  if ! command -v "$tool" >/dev/null 2>&1; then
    if [[ -n "$hint" ]]; then
      echo "Missing required tool '$tool' ($hint)" >&2
    else
      echo "Missing required tool '$tool'" >&2
    fi
    exit 1
  fi
}

SUMMARY=()
log_step() {
  echo ""
  echo "==> [$PLATFORM] $1"
}

timed_step() {
  local name="$1" fn="$2"
  if should_skip "$name"; then
    echo ""
    echo "==> [$PLATFORM] Skipping step: $name"
    SUMMARY+=("$name=skipped")
    return 0
  fi
  local t0 t1
  t0="$(date +%s)"
  "$fn"
  t1="$(date +%s)"
  SUMMARY+=("$name=$((t1 - t0))s")
}

extra_args_select_packages() {
  local a
  for a in "${EXTRA_ARGS[@]+"${EXTRA_ARGS[@]}"}"; do
    case "$a" in
      -p|--package|--workspace) return 0 ;;
    esac
  done
  return 1
}

do_fmt() {
  log_step "Format check"
  case "$PLATFORM" in
    linux|macos)
      run_cmd cargo fmt "${CLIPPY_PKGS[@]}" -- --check
      ;;
    windows)
      echo "No standalone fmt step on Windows CI (run on Linux/macOS or --platform linux fmt)."
      ;;
  esac
}

do_boundaries() {
  log_step "Check dependency boundaries and notices"
  case "$PLATFORM" in
    linux)
      require_cmd python3 "install python3"
      run_cmd python3 scripts/check-boundaries.py
      ;;
    macos|windows)
      echo "Skipping boundaries check on $PLATFORM (run on Linux CI or --skip boundaries)."
      ;;
  esac
}

do_icons() {
  log_step "Verify icons"
  case "$PLATFORM" in
    linux)
      require_cmd python3 "install python3"
      run_cmd python3 -B packaging/test_app_icons.py
      run_cmd python3 -B packaging/test_file_icons.py
      ;;
    macos)
      require_cmd python3 "install python3"
      run_cmd bash packaging/macos/test-file-icons.sh
      run_cmd python3 -B packaging/test_app_icons.py
      ;;
    windows)
      echo "No standalone icon step on Windows CI (covered by tests)."
      ;;
  esac
}

do_clippy() {
  case "$PLATFORM" in
    linux|macos)
      log_step "Clippy check (zero warnings)"
      run_cmd cargo clippy "${CLIPPY_PKGS[@]}" --all-targets --no-deps -- -D warnings
      ;;
    windows)
      if [[ "$IS_WSL_WIN_CROSS" -eq 1 ]]; then
        log_step "Clippy check (WSL MinGW cross -> x86_64-pc-windows-gnu)"
        run_cmd bash scripts/build-windows.sh clippy "${CLIPPY_PKGS[@]}" --all-targets --no-deps -- -D warnings
      else
        log_step "Clippy check ($WIN_TARGET)"
        run_cmd cargo clippy --target "$WIN_TARGET" "${CLIPPY_PKGS[@]}" --all-targets --no-deps -- -D warnings
      fi
      ;;
  esac
}

do_test() {
  log_step "Run tests"
  local args=()
  if extra_args_select_packages; then
    args=("${EXTRA_ARGS[@]}")
  elif [[ ${#EXTRA_ARGS[@]} -gt 0 ]]; then
    if [[ "${EXTRA_ARGS[0]}" == "--" ]]; then
      args=("${TEST_PKGS[@]}" "${EXTRA_ARGS[@]}")
    else
      args=("${TEST_PKGS[@]}" -- "${EXTRA_ARGS[@]}")
    fi
  else
    args=("${TEST_PKGS[@]}")
  fi

  case "$PLATFORM" in
    linux|macos)
      if [[ "$PLATFORM" == "linux" && -n "${XDG_RUNTIME_DIR:-}" && ! -w "$XDG_RUNTIME_DIR" ]]; then
        # Read-only XDG_RUNTIME_DIR breaks Unix single-instance socket tests;
        # unset it so cpui-desktop falls back to a private temp dir.
        run_cmd env -u XDG_RUNTIME_DIR cargo test "${args[@]}"
      else
        run_cmd cargo test "${args[@]}"
      fi
      ;;
    windows)
      if [[ "$IS_WSL_WIN_CROSS" -eq 1 ]]; then
        run_cmd bash scripts/build-windows.sh test "${args[@]}"
      else
        run_cmd cargo test --target "$WIN_TARGET" "${args[@]}"
      fi
      ;;
  esac
}

do_build() {
  case "$PLATFORM" in
    linux)
      log_step "Build release binaries"
      run_cmd cargo build --release "${RELEASE_BINS[@]}"
      ;;
    macos)
      log_step "Cross-compile macOS arm64 release binaries"
      require_cmd rustup "needed to add aarch64-apple-darwin target"
      require_cmd lipo "comes with Xcode Command Line Tools"
      run_cmd rustup target add aarch64-apple-darwin
      run_cmd cargo build --release --target aarch64-apple-darwin "${RELEASE_BINS[@]}"
      for bin in ziplyn ziplark ziplark-mcp; do
        run_cmd lipo "$TARGET_DIR/aarch64-apple-darwin/release/$bin" -verify_arch arm64
      done
      ;;
    windows)
      if [[ "$IS_WSL_WIN_CROSS" -eq 1 ]]; then
        log_step "Build Windows release binary via WSL MinGW (scripts/build-windows.sh)"
        run_cmd bash scripts/build-windows.sh
      else
        log_step "Build Windows release binaries ($WIN_TARGET)"
        run_cmd cargo build --release --target "$WIN_TARGET" "${RELEASE_BINS[@]}" -p ziplyn-shell-ext
      fi
      ;;
  esac
}

do_package() {
  case "$PLATFORM" in
    linux)
      log_step "Verify Linux .deb packaging"
      require_cmd dpkg "Debian/Ubuntu packaging tool"
      require_cmd dpkg-deb "Debian/Ubuntu packaging tool"
      require_cmd readelf "install binutils"
      if [[ "$DRY_RUN" -eq 1 ]]; then
        echo "  [dry-run] readelf -h $TARGET_DIR/release/ziplyn (verify ELF machine matches dpkg arch)"
        echo "  [dry-run] bash packaging/linux/package-deb.sh $TARGET_DIR/release/ziplyn $DEB_VERSION dist <arch>"
        echo "  [dry-run] dpkg-deb --info / --extract and cmp LICENSE NOTICE THIRD_PARTY_LICENSES.md"
        return 0
      fi
      local arch elf_machine machine deb deb_arch unpacked
      arch="$(dpkg --print-architecture)"
      case "$arch" in
        amd64) elf_machine="X86-64" ;;
        arm64) elf_machine="AArch64" ;;
        *)
          echo "Unexpected Debian architecture: $arch" >&2
          exit 1
          ;;
      esac
      machine="$(readelf -h "$TARGET_DIR/release/ziplyn" | grep -F 'Machine:')"
      echo "ziplyn ELF $machine"
      echo "$machine" | grep -qF "$elf_machine"
      bash packaging/linux/package-deb.sh "$TARGET_DIR/release/ziplyn" "$DEB_VERSION" dist "$arch"
      deb="dist/ziplyn_${DEB_VERSION}_${arch}.deb"
      test -s "$deb"
      deb_arch="$(dpkg-deb --field "$deb" Architecture)"
      echo "Packaged $deb (Architecture: $deb_arch)"
      test "$deb_arch" = "$arch"
      dpkg-deb --info "$deb"
      unpacked="$(mktemp -d)"
      trap 'rm -rf "${unpacked:-}"; trap - RETURN' RETURN
      dpkg-deb --extract "$deb" "$unpacked"
      for file in LICENSE NOTICE THIRD_PARTY_LICENSES.md; do
        cmp "$file" "$unpacked/usr/share/doc/ziplyn/$file"
      done
      ;;
    macos|windows)
      echo "Step 'package' is only applicable on linux (current: $PLATFORM)." >&2
      exit 2
      ;;
  esac
}

do_smoke() {
  case "$PLATFORM" in
    windows)
      if [[ "$IS_WSL_WIN_CROSS" -eq 1 ]]; then
        log_step "Run Windows smoke test from WSL (ZIPLYN_TEST=1 scripts/build-windows.sh)"
        if [[ "$DRY_RUN" -eq 1 ]]; then
          echo "  [dry-run] ZIPLYN_TEST=1 bash scripts/build-windows.sh"
        else
          ZIPLYN_TEST=1 bash scripts/build-windows.sh
        fi
      else
        log_step "Clean-machine PE import & runtime smoke test"
        require_cmd pwsh "install PowerShell 7+"
        run_cmd pwsh scripts/windows-smoke.ps1 -BinDir "$TARGET_DIR/$WIN_TARGET/release" -GuiBin ziplyn.exe
      fi
      ;;
    linux|macos)
      echo "Step 'smoke' is only applicable on windows (current: $PLATFORM)." >&2
      exit 2
      ;;
  esac
}

expand_and_run() {
  local step="$1"
  case "$step" in
    fmt) timed_step fmt do_fmt ;;
    boundaries) timed_step boundaries do_boundaries ;;
    icons) timed_step icons do_icons ;;
    clippy) timed_step clippy do_clippy ;;
    test) timed_step test do_test ;;
    build) timed_step build do_build ;;
    package) timed_step package do_package ;;
    smoke) timed_step smoke do_smoke ;;
    fast)
      timed_step fmt do_fmt
      timed_step icons do_icons
      timed_step clippy do_clippy
      ;;
    check)
      case "$PLATFORM" in
        linux)
          timed_step fmt do_fmt
          timed_step boundaries do_boundaries
          timed_step icons do_icons
          timed_step clippy do_clippy
          ;;
        macos)
          timed_step fmt do_fmt
          timed_step icons do_icons
          timed_step clippy do_clippy
          ;;
        windows)
          timed_step clippy do_clippy
          ;;
      esac
      ;;
    all)
      case "$PLATFORM" in
        linux)
          timed_step fmt do_fmt
          timed_step boundaries do_boundaries
          timed_step icons do_icons
          timed_step clippy do_clippy
          timed_step test do_test
          timed_step build do_build
          timed_step package do_package
          ;;
        macos)
          timed_step fmt do_fmt
          timed_step icons do_icons
          timed_step clippy do_clippy
          timed_step test do_test
          timed_step build do_build
          ;;
        windows)
          timed_step clippy do_clippy
          timed_step test do_test
          if [[ "$IS_WSL_WIN_CROSS" -eq 1 ]]; then
            timed_step smoke do_smoke
          else
            timed_step build do_build
            timed_step smoke do_smoke
          fi
          ;;
      esac
      ;;
  esac
}

for step in "${STEPS[@]}"; do
  expand_and_run "$step"
done

echo ""
if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "DRY RUN [$PLATFORM]: ${SUMMARY[*]}"
else
  echo "PASS [$PLATFORM]: ${SUMMARY[*]}"
fi
