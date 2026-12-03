#!/bin/zsh
# FFmpegKit 自带的是 FFmpeg 6.1，而且只编进了一部分解码器和容器。
# 这里换成下面指定的 FFmpeg 版本，沿用 FFmpegKit 里已经编好的外部库（dav1d、gnutls、smbclient、srt、zvbi），
# iOS 上另外编一份 libbluray（macOS 用 FFmpegKit 带的），再编上 AVS2（davs2）和 AVS3（uavs3d）解码库，
# 把 FFmpeg 自带的解码器和解封装器全部打开，重编 avutil、avcodec、avformat、avfilter、swresample、swscale，
# 再替换掉 Vendor/FFmpegKit 里 iOS、iOS 模拟器、macOS 三个切片的库和头文件。
# 版本和脚本都没变时跳过。首次执行约需十几分钟。
set -e
cd "$(dirname "$0")/.."
root="$PWD"
version="n9.1"
bluray_version="1.3.4"
davs2_version="1.7"
uavs3d_version="1.2"
work="$root/build/ffmpeg"
src="$work/src-$version"
libs=(avutil swresample swscale avcodec avformat avfilter)
kit="$root/Vendor/FFmpegKit/Sources"
stamp="$kit/.origin-ffmpeg"
want="$version $(cat "$0" patches/ffmpeg.patch | shasum | cut -d' ' -f1)"

if [ -f "$stamp" ] && [ "$(cat "$stamp")" = "$want" ]; then
    exit 0
fi

echo "编译 FFmpeg $version（全部解码器）…"
mkdir -p "$work"
if [ ! -d "$src" ]; then
    git clone --depth 1 --branch "$version" https://github.com/FFmpeg/FFmpeg.git "$src"
fi
if ! (cd "$src" && git apply --reverse --check "$root/patches/ffmpeg.patch" 2>/dev/null); then
    (cd "$src" && git apply "$root/patches/ffmpeg.patch")
fi
# 与 FFmpegKit 的构建脚本一致：解码出来的画面要能直接交给 Metal
sed -i '' \
    -e 's/kCVPixelBufferOpenGLESCompatibilityKey/kCVPixelBufferMetalCompatibilityKey/g' \
    -e 's/kCVPixelBufferIOSurfaceOpenGLTextureCompatibilityKey/kCVPixelBufferMetalCompatibilityKey/g' \
    "$src/libavcodec/videotoolbox.c"

fetch() {
    local url="$1" archive="$work/dl/$2" directory="$3"
    [ -d "$directory" ] && return
    mkdir -p "$work/dl"
    [ -f "$archive" ] || curl -fL --retry 3 -o "$archive" "$url"
    tar xf "$archive" -C "$work"
}
bluray="$work/libbluray-$bluray_version"
fetch "https://download.videolan.org/pub/videolan/libbluray/$bluray_version/libbluray-$bluray_version.tar.bz2" "libbluray-$bluray_version.tar.bz2" "$bluray"

clone() {
    local url="$1" tag="$2" directory="$3"
    [ -d "$directory" ] && return
    git clone --depth 1 --branch "$tag" "$url" "$directory"
}
davs2="$work/davs2-$davs2_version"
uavs3d="$work/uavs3d-$uavs3d_version"
clone https://github.com/pkuvcl/davs2.git "$davs2_version" "$davs2"
clone https://github.com/uavs3/uavs3d.git "$uavs3d_version" "$uavs3d"

# uavs3d 用 CMake 编。机器上没有就装到构建目录里，不动系统
cmake="$(command -v cmake || true)"
if [ -z "$cmake" ]; then
    [ -x "$work/venv/bin/cmake" ] || { python3 -m venv "$work/venv" && "$work/venv/bin/pip" install -q cmake; }
    cmake="$work/venv/bin/cmake"
fi

# libbluray 在 Apple 平台上靠 DiskArbitration 找光驱挂载点，iOS 没有这个框架，也用不上：换成通用实现
cp "$bluray/src/file/mount.c" "$bluray/src/file/mount_darwin.c"

# 外部库只有编好的 framework，没有 pkg-config 文件。按切片把头文件和静态库摆成常规目录，再用一个假的 pkg-config 指过去
prepare_deps() {
    local slice="$1" deps="$2"
    rm -rf "$deps"
    mkdir -p "$deps/include" "$deps/lib" "$deps/bin"
    # macOS 的工程本来就链接了 FFmpegKit 带的 libbluray，直接用它；iOS 没有，下面自己编
    for name in libdav1d gnutls gmp nettle hogweed libsmbclient libsrt libzvbi libbluray libfreetype libfontconfig; do
        local framework="$kit/$name.xcframework/$slice/$name.framework"
        [ -d "$framework" ] || continue
        ln -s "$framework/$name" "$deps/lib/lib${name#lib}.a"
        case "$name" in
            gnutls) ln -s "$framework/Headers" "$deps/include/gnutls" ;;
            libbluray) ln -s "$framework/Headers" "$deps/include/libbluray" ;;
            libfreetype|libfontconfig) ;;
            libsmbclient) for header in "$framework"/Headers/samba-4.0/*; do ln -s "$header" "$deps/include/"; done ;;
            hogweed) ;;
            nettle) ln -s "$framework/Headers" "$deps/include/nettle" ;;
            *) for header in "$framework"/Headers/*; do ln -s "$header" "$deps/include/"; done ;;
        esac
    done
    cat > "$deps/bin/pkg-config" <<EOF
#!/bin/zsh
deps="$deps"
sdk="\$ORIGIN_SDK"
ext="\$ORIGIN_EXT"
common="-lz -liconv -lresolv -lc++ -framework Security -framework CoreFoundation -framework Foundation"
flags="" libs="" known=1
for arg in \${=*}; do
    case "\$arg" in
        libxml-2.0) flags="-I\$sdk/usr/include/libxml2"; libs="-lxml2" ;;
        dav1d) flags="-I\$deps/include"; libs="-L\$deps/lib -ldav1d" ;;
        gnutls) flags="-I\$deps/include"; libs="-L\$deps/lib -lgnutls -lhogweed -lnettle -lgmp \$common" ;;
        smbclient) flags="-I\$deps/include"; libs="-L\$deps/lib -lsmbclient -lgnutls -lhogweed -lnettle -lgmp \$common" ;;
        srt) flags="-I\$deps/include"; libs="-L\$deps/lib -lsrt -lgnutls -lhogweed -lnettle -lgmp \$common" ;;
        zvbi-0.2) flags="-I\$deps/include"; libs="-L\$deps/lib -lzvbi \$common" ;;
        davs2) flags="-I\$ext/include"; libs="-L\$ext/lib -ldavs2 -lc++" ;;
        uavs3d) flags="-I\$ext/include"; libs="-L\$ext/lib -luavs3d" ;;
        libbluray)
            if [ -e "\$ext/lib/libbluray.a" ]; then
                flags="-I\$ext/include"; libs="-L\$ext/lib -lbluray"
            else
                flags="-I\$deps/include"; libs="-L\$deps/lib -lbluray -lfontconfig -lfreetype -lxml2 -lexpat -lbz2 \$common -framework CoreText -framework CoreGraphics -framework DiskArbitration -framework IOKit"
            fi ;;
        --*|[0-9]*|">="|">"|"=") ;;
        *) known=0 ;;
    esac
done
[ \$known = 1 ] || exit 1
case " \$* " in
    *" --cflags "*) echo "\$flags" ;;
    *" --libs "*) echo "\$libs" ;;
    *" --modversion "*) echo "99.0.0" ;;
    *" --version "*) echo "0.29" ;;
esac
exit 0
EOF
    chmod +x "$deps/bin/pkg-config"
}

# 参数：切片目录名 SDK 架构 目标三元组 最低版本参数
build_arch() {
    local slice="$1" sdk="$2" arch="$3" target="$4" minflag="$5"
    local out="$work/$version/$slice/$arch" deps="$work/$version/$slice/deps"
    local sdkpath="$(xcrun --sdk "$sdk" --show-sdk-path)"
    local flags="-arch $arch -isysroot $sdkpath -target $target $minflag -fno-common"
    local -a extra
    if [ "$arch" = arm64 ]; then
        extra=(--arch=aarch64 --enable-neon --enable-asm)
    else
        # 与原来的构建一致：x86_64 不带汇编
        extra=(--arch=x86_64 --disable-neon --disable-asm)
    fi
    [ -e "$deps/lib/libzvbi.a" ] && extra+=(--enable-libzvbi)
    mkdir -p "$out"
    [ -e "$deps/lib/libbluray.a" ] || build_bluray "$sdk" "$arch" "$flags" "$out"
    build_davs2 "$sdk" "$arch" "$flags" "$out"
    build_uavs3d "$sdk" "$arch" "$sdkpath" "$flags" "$out"
    (
        cd "$out"
        export ORIGIN_SDK="$sdkpath"
        export ORIGIN_EXT="$out/ext"
        export LC_CTYPE=C
        export CC="xcrun --sdk $sdk clang"
        "$src/configure" \
            --prefix="$out/install" \
            --cc="xcrun --sdk $sdk clang" \
            --pkg-config="$deps/bin/pkg-config" \
            --extra-cflags="$flags -I$deps/include" \
            --extra-ldflags="$flags -L$deps/lib -lc++" \
            --target-os=darwin --enable-cross-compile \
            --disable-armv5te --disable-armv6 --disable-armv6t2 --disable-bzlib --disable-gray --disable-iconv \
            --disable-linux-perf --disable-shared --disable-small --disable-swscale-alpha --disable-symver --disable-xlib \
            --disable-lzma --disable-sdl2 --disable-securetransport --disable-appkit --disable-avfoundation --disable-coreimage \
            --enable-libxml2 --enable-optimizations --enable-pic --enable-runtime-cpudetect --enable-static --enable-thumb \
            --enable-version3 --enable-gpl --pkg-config-flags=--static \
            --disable-doc --disable-programs --disable-debug \
            --enable-avcodec --enable-avformat --enable-avutil --enable-network --enable-swresample --enable-swscale \
            --disable-avdevice --enable-avfilter \
            --disable-filters --enable-filter=aformat --enable-filter=amix --enable-filter=anull --enable-filter=aresample \
            --enable-filter=areverse --enable-filter=asetrate --enable-filter=atempo --enable-filter=atrim --enable-filter=boxblur \
            --enable-filter=bwdif --enable-filter=delogo --enable-filter=equalizer --enable-filter=estdif --enable-filter=firequalizer \
            --enable-filter=format --enable-filter=fps --enable-filter=gblur --enable-filter=hflip --enable-filter=hwdownload \
            --enable-filter=hwmap --enable-filter=hwupload --enable-filter=idet --enable-filter=lenscorrection --enable-filter='lut*' \
            --enable-filter=negate --enable-filter=null --enable-filter=overlay --enable-filter=palettegen --enable-filter=paletteuse \
            --enable-filter=pan --enable-filter=rotate --enable-filter=scale --enable-filter=setpts --enable-filter=superequalizer \
            --enable-filter=transpose --enable-filter=trim --enable-filter=vflip --enable-filter=volume --enable-filter=w3fdif \
            --enable-filter=yadif --enable-filter=yadif_videotoolbox --enable-filter=scale_vt --enable-filter=transpose_vt \
            --disable-devices --disable-outdevs --disable-indevs \
            --disable-d3d11va --disable-dxva2 --disable-vaapi --disable-vdpau --disable-vulkan \
            --disable-muxers --enable-muxer=flac --enable-muxer=dash --enable-muxer=hevc --enable-muxer=m4v \
            --enable-muxer=matroska --enable-muxer=mov --enable-muxer=mp4 --enable-muxer=mpegts --enable-muxer='webm*' --enable-muxer=nut \
            --disable-encoders --enable-encoder=aac --enable-encoder=alac --enable-encoder=flac --enable-encoder='pcm*' \
            --enable-encoder=movtext --enable-encoder=mpeg4 --enable-encoder=h264_videotoolbox --enable-encoder=hevc_videotoolbox \
            --enable-encoder=prores --enable-encoder=prores_videotoolbox \
            --enable-protocols --enable-bsfs --enable-demuxers --enable-decoders --enable-parsers \
            --enable-videotoolbox --enable-audiotoolbox \
            --enable-libdav1d --enable-gmp --enable-gnutls \
            --enable-libbluray --enable-protocol=bluray --enable-libdavs2 --enable-libuavs3d \
            --enable-libsmbclient --enable-protocol=libsmbclient --enable-libsrt --enable-protocol=libsrt \
            "${extra[@]}" > configure.log 2>&1 || { tail -30 configure.log; tail -40 ffbuild/config.log; exit 1; }
        make -j"$(sysctl -n hw.ncpu)" > make.log 2>&1 || { tail -40 make.log; exit 1; }
        make install >> make.log 2>&1 || { tail -40 make.log; exit 1; }
        # 自己编的外部库并进去，工程里就不用再加链接项
        libtool -static -o merged-avcodec.a libavcodec/libavcodec.a ext/lib/libdavs2.a ext/lib/libuavs3d.a 2>/dev/null
        if [ -e ext/lib/libbluray.a ]; then
            libtool -static -o merged-avformat.a libavformat/libavformat.a ext/lib/libbluray.a 2>/dev/null
        else
            cp libavformat/libavformat.a merged-avformat.a
        fi
    )
}

# 参数：SDK 架构 编译参数 输出目录。davs2 只能在自带的 build/linux 里配置，每个架构拷一份源码；
# 它在苹果平台上不用汇编，跑的是纯 C++。官方只支持 8 位，10 位的片子仍要服务器转码
build_davs2() {
    local sdk="$1" arch="$2" flags="$3" out="$4"
    [ -f "$out/ext/lib/libdavs2.a" ] && return
    local host="x86_64-apple-darwin"
    [ "$arch" = arm64 ] && host="aarch64-apple-darwin"
    rm -rf "$out/davs2"
    cp -R "$davs2" "$out/davs2"
    (
        cd "$out/davs2/build/linux"
        CC="xcrun --sdk $sdk clang++" AR="xcrun --sdk $sdk ar" RANLIB="xcrun --sdk $sdk ranlib" STRIP="xcrun --sdk $sdk strip" \
            ./configure --host="$host" --prefix="$out/ext" --disable-cli --enable-pic \
            --extra-cflags="$flags" --extra-ldflags="$flags" > configure.log 2>&1 \
            && make -j"$(sysctl -n hw.ncpu)" > make.log 2>&1 && make install > install.log 2>&1
    ) || { tail -30 "$out/davs2/build/linux/configure.log" "$out/davs2/build/linux/make.log"; exit 1; }
}

# 参数：SDK 架构 SDK路径 编译参数 输出目录。打开 10 位支持，8 位的片子也能解
build_uavs3d() {
    local sdk="$1" arch="$2" sdkpath="$3" flags="$4" out="$5"
    [ -f "$out/ext/lib/libuavs3d.a" ] && return
    local -a system
    case "$sdk" in
        macosx) system=(-DCMAKE_SYSTEM_NAME=Darwin -DCMAKE_OSX_DEPLOYMENT_TARGET=10.15) ;;
        *) system=(-DCMAKE_SYSTEM_NAME=iOS -DCMAKE_OSX_DEPLOYMENT_TARGET=13.0) ;;
    esac
    (
        "$cmake" -S "$uavs3d" -B "$out/uavs3d" -DCMAKE_BUILD_TYPE=Release -DCOMPILE_10BIT=ON -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
            -DCMAKE_OSX_SYSROOT="$sdkpath" -DCMAKE_OSX_ARCHITECTURES="$arch" -DCMAKE_SYSTEM_PROCESSOR="$arch" \
            -DCMAKE_C_FLAGS="$flags" -DCMAKE_ASM_FLAGS="$flags" -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY \
            "${system[@]}" > "$out/uavs3d-configure.log" 2>&1 \
            && "$cmake" --build "$out/uavs3d" --target uavs3d -j"$(sysctl -n hw.ncpu)" > "$out/uavs3d-make.log" 2>&1
    ) || { tail -30 "$out/uavs3d-configure.log" "$out/uavs3d-make.log"; exit 1; }
    mkdir -p "$out/ext/lib" "$out/ext/include"
    cp "$uavs3d/source/decoder/uavs3d.h" "$out/ext/include/"
    cp "$(find "$out/uavs3d" -name libuavs3d.a | head -1)" "$out/ext/lib/"
}

# 参数：SDK 架构 编译参数 输出目录。不带字体和 XML 依赖：只读片子，不做 BD-J 菜单和文本字幕渲染
build_bluray() {
    local sdk="$1" arch="$2" flags="$3" out="$4"
    [ -f "$out/ext/lib/libbluray.a" ] && return
    local host="x86_64-apple-darwin"
    [ "$arch" = arm64 ] && host="aarch64-apple-darwin"
    mkdir -p "$out/bluray"
    (
        cd "$out/bluray"
        "$bluray/configure" --host="$host" --prefix="$out/ext" --disable-shared --enable-static \
            --disable-bdjava-jar --disable-examples --disable-doxygen-doc \
            --without-libxml2 --without-freetype --without-fontconfig \
            CC="xcrun --sdk $sdk clang" CFLAGS="$flags" LDFLAGS="$flags" > configure.log 2>&1 \
            && make -j"$(sysctl -n hw.ncpu)" > make.log 2>&1 && make install > install.log 2>&1
    ) || { tail -30 "$out/bluray/configure.log" "$out/bluray/make.log"; exit 1; }
}

# 模块里放不进去的头文件：别的平台的硬件接口，以及几个只给内部用的
unusable_headers=(hwcontext_vulkan hwcontext_vdpau hwcontext_vaapi hwcontext_qsv hwcontext_opencl hwcontext_dxva2 hwcontext_d3d11va
    hwcontext_d3d12va hwcontext_cuda hwcontext_amf hwcontext_oh hwcontext_drm hwcontext_mediacodec
    xvmc vdpau qsv dxva2 d3d11va jni mediacodec)

# 参数：切片目录名，后面是这个切片的各个架构
install_slice() {
    local slice="$1"
    shift
    local first="$work/$version/$slice/$1"
    for name in "${libs[@]}"; do
        local framework="$kit/Lib$name.xcframework/$slice/Lib$name.framework"
        local binary="$(cd "$framework" && realpath "Lib$name")"
        local headers="$(cd "$framework/Headers" && pwd -P)"
        local -a inputs
        inputs=()
        for arch in "$@"; do
            # avcodec、avformat 用并入了外部解码库和 libbluray 的那一份
            if [ "$name" = avcodec ] || [ "$name" = avformat ]; then
                inputs+=("$work/$version/$slice/$arch/merged-$name.a")
            else
                inputs+=("$work/$version/$slice/$arch/lib$name/lib$name.a")
            fi
        done
        lipo -create "${inputs[@]}" -output "$binary"

        rm -rf "$headers"/*
        cp "$first/install/include/lib$name"/*.h "$headers/"
        for header in "${unusable_headers[@]}"; do rm -f "$headers/$header.h"; done
    done
    # FFmpegKit 原来的头文件里带着这次编译的 config.h，照旧放进去
    for name in avutil avcodec avformat; do
        cp "$first/config.h" "$(cd "$kit/Lib$name.xcframework/$slice/Lib$name.framework/Headers" && pwd -P)/"
    done
}

build_slice() {
    local slice="$1" sdk="$2" prefix="$3" minflag="$4"
    shift 4
    mkdir -p "$work/$version/$slice"
    prepare_deps "$slice" "$work/$version/$slice/deps"
    for arch in "$@"; do
        echo "  $slice $arch"
        build_arch "$slice" "$sdk" "$arch" "$arch-apple-$prefix" "$minflag"
    done
    install_slice "$slice" "$@"
}

build_slice ios-arm64 iphoneos ios13.0 -mios-version-min=13.0 arm64
build_slice ios-arm64_x86_64-simulator iphonesimulator ios13.0-simulator -mios-simulator-version-min=13.0 arm64 x86_64
build_slice macos-arm64_x86_64 macosx macos10.15 -mmacosx-version-min=10.15 arm64 x86_64

# FFmpegKit 的 Swift 桥接头里用到一个新版已经删掉的宏，换成它原来的值
sed -i '' 's/= AV_CH_LAYOUT_NATIVE;/= 0x8000000000000000ULL;/' "$kit/FFmpegKit/include/avutil_shim.h"

echo "$want" > "$stamp"
echo "已把 Vendor/FFmpegKit 的 FFmpeg 换成 $version"
