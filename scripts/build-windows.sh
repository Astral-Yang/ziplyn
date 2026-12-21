#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$HOME/.cargo/env"
export CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target"
target=x86_64-pc-windows-gnu
export PATH="$HOME/.cache/ziplyn-cross/usr/bin:$PATH"
work="$CARGO_TARGET_DIR/ziplyn-gnu"
mkdir -p "$work/include"
for tool in python3 x86_64-w64-mingw32-{gcc,g++,ar,windres,objdump}; do
  command -v "$tool" >/dev/null || { echo "Missing $tool (Debian: g++-mingw-w64-x86-64-posix)" >&2; exit 1; }
done
cargo fetch --locked --target "$target"
# unrar_sys 0.5.8 uses host cfg(windows) in build.rs, omitting isnt.cpp on WSL.
rar=$(cargo metadata --locked --format-version 1 --filter-platform "$target" | python3 -c 'import json,sys,os; print(os.path.dirname(next(p["manifest_path"] for p in json.load(sys.stdin)["packages"] if p["name"]=="unrar_sys" and p["version"]=="0.5.8")))')
kernel=$(x86_64-w64-mingw32-gcc -print-file-name=libkernel32.a)
inc=$(realpath "$(dirname "$kernel")/../include")
for h in PowrProf.h Wbemidl.h; do ln -sf "$inc/${h,,}" "$work/include/$h"; done
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++ AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar
export CXXFLAGS_x86_64_pc_windows_gnu="-I$work/include"
# Match UnRAR's os.hpp before MinGW headers supply their own defaults.
x86_64-w64-mingw32-g++ -O2 -std=c++14 -D_WIN32_WINNT=_WIN32_WINNT_WINXP -DRARDLL -I"$work/include" -c "$rar/vendor/unrar/isnt.cpp" -o "$work/isnt.o"
for lib in pthread winpthread stdc++ gcc_s; do file=$(x86_64-w64-mingw32-g++ -print-file-name=lib$lib.a); if [[ -f "$file" ]]; then ln -sf "$file" "$work/lib$lib.a"; fi; done
cat > "$work/ziplyn-gcc" <<'EOF'
#!/bin/sh
case " $* " in
  *" -shared "*) exec x86_64-w64-mingw32-gcc -static-libgcc "$@" ;;
  *unrar_sys*) exec x86_64-w64-mingw32-gcc -L"$(dirname "$0")" "$(dirname "$0")/isnt.o" "$@" -lpowrprof -lshell32 -static -lstdc++ -lpthread -lmingwex -lmsvcrt -lkernel32 ;;
  *) exec x86_64-w64-mingw32-gcc "$@" -static -lpthread -lmingwex -lmsvcrt -lkernel32 ;;
esac
EOF
chmod +x "$work/ziplyn-gcc"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$work/ziplyn-gcc"
if [[ ${1:-} == test ]]; then
  cat > "$work/run-tests" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
dir=$(wslpath -u "$(powershell.exe -NoProfile -Command '$env:LOCALAPPDATA' | tr -d '\r')")/Ziplyn-DevCheck
mkdir -p "$dir"
exe=$(mktemp "$dir/tests-XXXXXXXX.exe")
trap 'rm -f -- "$exe"' EXIT
cp "$1" "$exe"
shift
"$exe" "$@"
EOF
  chmod +x "$work/run-tests"
  export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER="$work/run-tests"
fi
if (( $# )); then cargo "$1" --target "$target" --locked "${@:2}"; exit; fi
cargo build --locked --release --target "$target" -p ziplyn-desktop
exe="$CARGO_TARGET_DIR/$target/release/ziplyn.exe"
file "$exe"
x86_64-w64-mingw32-objdump -p "$exe" | grep 'DLL Name'
if [[ ${ZIPLYN_TEST:-} == 1 ]]; then
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(wslpath -w "$PWD/scripts/test-windows.ps1")" -Source "$(wslpath -w "$exe")"
fi
