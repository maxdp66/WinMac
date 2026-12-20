#!/bin/sh
# The shader-maths defaults (native f16, fast min/max, lean f16 roundings) and the converter's bounds checks on every
# Apple family, M1 and M2 included, and a caller's value winning over each, without running Wine.
set -eu
cd "$(dirname "$0")/../../.."
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
mkdir -p "$dir/tools/macos" "$dir/target/metal"
cp tools/macos/play-main-mac.sh "$dir/tools/macos/"
cat > "$dir/target/metal/gpu-family" <<'STUB'
#!/bin/sh
echo "$FAMILY"
STUB
cat > "$dir/tools/macos/winmac.sh" <<'STUB'
#!/bin/sh
set -u
echo "$WINMAC_NATIVE_F16 $WINMAC_FAST_MINMAX $WINMAC_F16_LEAN $WINMAC_METAL_BOUNDS"
STUB
chmod +x "$dir/target/metal/gpu-family" "$dir/tools/macos/winmac.sh"
launch() {
    env -i PATH="$PATH" WINMAC_GPU=metal RAYS=0 "$@" sh "$dir/tools/macos/play-main-mac.sh" test.exe
}
for f in 1007 1008 1009 1010; do
    test "$(launch FAMILY=$f)" = '1 1 1 0'
    test "$(launch FAMILY=$f WINMAC_NATIVE_F16=0)" = '0 1 1 0'
    test "$(launch FAMILY=$f WINMAC_FAST_MINMAX=0)" = '1 0 1 0'
    test "$(launch FAMILY=$f WINMAC_NATIVE_F16=0 WINMAC_FAST_MINMAX=0 WINMAC_F16_LEAN=0 WINMAC_METAL_BOUNDS=1)" = '0 0 0 1'
done
