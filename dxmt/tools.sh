# The DXIL host tools of wine-arm64/build.sh (arm64), against an LLVM 23 from DXMT's tools/llvm.sh (sourced). The caller
# defines die, ROOT, MTLD3D_RUST (dxmt/pins), UNIX_CPU and UNIX_LTO, and has rustup's cargo and rustc on PATH
# (dxmt/mtld3d-tools.sh); this file sets no variables. Messages go to stderr. Kept apart from tools/llvm.sh so that an
# edit to a tool never changes the translator's key (lib.sh's translator_key hashes tools/llvm.sh).

# The DXIL probe (spec §6), against the same LLVM, built from the standalone Rust crate in dxmt/tools/.
build_probe() {  # build_probe <arch> <llvm> <out-dir> <log-dir>
  (
    case "$1" in
      arm64) target=aarch64-apple-darwin ;;
      x86_64) target=x86_64-apple-darwin ;;
      *) echo "build_probe: unsupported arch $1" >&2; exit 1 ;;
    esac
    rustflags=
    case "${UNIX_CPU:-}" in
      -mcpu=*) rustflags="-Ctarget-cpu=${UNIX_CPU#-mcpu=}" ;;
    esac
    case "${UNIX_LTO:-}" in
      *-flto=thin*) lto=thin ;;
      *-flto*) lto=fat ;;
      *) lto=false ;;
    esac
    tools_target="$4/dxmt-tools-target"
    cd "$ROOT/dxmt/tools" \
    && DXMT_LLVM="$2" CARGO_TARGET_DIR="$tools_target" \
       CARGO_PROFILE_RELEASE_LTO="$lto" RUSTFLAGS="$rustflags" \
       cargo "+$MTLD3D_RUST" build --locked --offline --release --target "$target" --bin dxil-probe \
    && cp "$tools_target/$target/release/dxil-probe" "$3/dxil-probe"
  ) > "$4/dxil-probe.log" 2>&1 || die "dxil-probe failed to build; see $4/dxil-probe.log"
}

# The offline corpus tool (DXIL translator plan, Task 5), against the fork's Rust translator: airconv's static library
# (the production profile, as the images' winemetal links it, without the type oracle), built in <cargo-target-dir> from
# <dxmt-src>'s workspace (its crates fetched already: cargo runs offline), then linked by dxmt/tools' Rust binary
# against LLVM 23 and Metal/Foundation. No rustc target-cpu on airconv itself: as the images' (step 4a P10).
build_translate() {  # build_translate <arch> <llvm> <dxmt-src> <cargo-target-dir> <out-dir> <log-dir>
  [ "$1" = arm64 ] || die "build_translate: arm64 only, not $1"  # ponytail: the one caller; a Rust target per arch otherwise
  (
    target=aarch64-apple-darwin
    rustflags=
    case "${UNIX_CPU:-}" in
      -mcpu=*) rustflags="-Ctarget-cpu=${UNIX_CPU#-mcpu=}" ;;
    esac
    case "${UNIX_LTO:-}" in
      *-flto=thin*) lto=thin ;;
      *-flto*) lto=fat ;;
      *) lto=false ;;
    esac
    tools_target="$(dirname "$4")/dxmt-tools-target"
    (cd "$3" && AIRCONV_LLVM="$2" AIRCONV_XCRUN="$ROOT/wine-arm64/tools/xcrun-metal.sh" CARGO_TARGET_DIR="$4" \
      cargo "+$MTLD3D_RUST" rustc --locked --offline -p airconv --profile production --crate-type staticlib \
      --target "$target") \
    && (cd "$ROOT/dxmt/tools" \
      && DXMT_LLVM="$2" DXMT_SRC="$3" DXMT_AIRCONV_DIR="$4/$target/production" \
         CARGO_TARGET_DIR="$tools_target" CARGO_PROFILE_RELEASE_LTO="$lto" RUSTFLAGS="$rustflags" \
         cargo "+$MTLD3D_RUST" build --locked --offline --release --target "$target" \
           --features translate --bin dxil-translate) \
    && cp "$tools_target/$target/release/dxil-translate" "$5/dxil-translate"
  ) > "$6/dxil-translate.log" 2>&1 || die "dxil-translate failed to build; see $6/dxil-translate.log"
}
