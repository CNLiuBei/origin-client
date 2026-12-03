#!/bin/zsh
# 把 core/ 里的 Rust 核心编成 iPhone、模拟器和 Mac 都能链接的 OriginCoreFFI.xcframework，
# 并生成 Swift 绑定。产物放在 core/apple/OriginCore 里，Xcode 工程把它当本地 Swift 包引用。
# Rust 源码没变时直接跳过。
#   scripts/build-core.sh
#   scripts/build-core.sh --force    无条件重编
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD

package="$root/core/apple/OriginCore"
framework="$package/OriginCoreFFI.xcframework"
binding="$package/Sources/OriginCore/origin_core.swift"

if ! command -v cargo >/dev/null; then
    [[ -f $HOME/.cargo/env ]] && source "$HOME/.cargo/env"
fi
if ! command -v cargo >/dev/null; then
    echo "没有找到 cargo。先安装 Rust：https://rustup.rs" >&2
    exit 1
fi

if [[ ${1:-} != --force && -d $framework && -f $binding ]]; then
    changed=$(find core/Cargo.toml core/Cargo.lock core/origin-core scripts/build-core.sh -type f -newer "$binding" -print -quit)
    [[ -z $changed ]] && exit 0
fi

targets=(aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios aarch64-apple-darwin x86_64-apple-darwin)
if command -v rustup >/dev/null; then
    installed=$(rustup target list --installed)
    for target in $targets; do
        [[ $installed == *$target* ]] || rustup target add "$target"
    done
fi

echo "编译 Rust 核心…"
cd "$root/core"
for target in $targets; do
    cargo rustc --quiet --release --lib --crate-type staticlib --target "$target" -p origin-core
done

# 绑定从本机的动态库里读出接口来生成，和上面编出的静态库是同一份源码
cargo build --quiet --release -p origin-core
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cargo run --quiet --release -p origin-core --features bindgen --bin uniffi-bindgen -- \
    generate --library target/release/liborigin_core.dylib --language swift --out-dir "$work/swift"

# 头文件放进以模块名命名的子目录，免得和别的静态库的 module.modulemap 撞在一起
headers="$work/headers/origin_coreFFI"
mkdir -p "$headers" "$work/sim" "$work/mac"
cp "$work/swift/origin_coreFFI.h" "$headers/"
cp "$work/swift/origin_coreFFI.modulemap" "$headers/module.modulemap"

lib=liborigin_core.a
lipo -create "target/aarch64-apple-ios-sim/release/$lib" "target/x86_64-apple-ios/release/$lib" -output "$work/sim/$lib"
lipo -create "target/aarch64-apple-darwin/release/$lib" "target/x86_64-apple-darwin/release/$lib" -output "$work/mac/$lib"

rm -rf "$framework"
xcodebuild -create-xcframework \
    -library "target/aarch64-apple-ios/release/$lib" -headers "$work/headers" \
    -library "$work/sim/$lib" -headers "$work/headers" \
    -library "$work/mac/$lib" -headers "$work/headers" \
    -output "$framework" >/dev/null

mkdir -p "$(dirname "$binding")"
cp "$work/swift/origin_core.swift" "$binding"
echo "已生成 ${framework#$root/}"
