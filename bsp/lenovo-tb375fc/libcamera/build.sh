#!/bin/bash
# SPDX-FileCopyrightText: 2026 buntOS contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# 이 기기의 앞 카메라를 아는 libcamera를 꾸러미로 만든다. 카메라는 센서(SC820CS) → seninf → camsv1의 비디오 노드로
# 원시 Bayer 프레임만 내고 ISP가 없어, libcamera의 simple 파이프라인과 소프트 ISP가 맡는다. Debian의 libcamera는
# 우리 미디어 장치(드라이버 이름 mt6897-camsv)를 모르므로 패치가 그 이름을 simple 파이프라인의 목록에 더한다.
# 이미지와 같은 Debian 스냅숏(image/mkosi.conf의 Snapshot=)의 컨테이너에서 Debian 소스(패치 포함)에 이 폴더의 패치를
# 얹어 빌드한다. 꾸러미는 /opt/libcamera에 넣고 ld.so.conf로 Debian의 libcamera보다 먼저 찾게 한다. 그래서 PipeWire와
# GStreamer처럼 libcamera.so.0.7을 쓰는 프로그램이 모두 이 판을 쓴다. 패치가 libcamera에 들어간 판을 Debian이 내면
# 이 폴더와 mkosi.conf의 buntos-libcamera를 지운다.
# 사용법: bsp/lenovo-tb375fc/libcamera/build.sh [--prepare]   (빌드 VM에서)
#         --prepare: 빌드 의존성과 소스를 담은 컨테이너만 만들고 원본 소스를 work/src-orig에 꺼낸다
# 출력: ~/buntos-build/tb375fc/libcamera-deb/buntos-libcamera_<판>_arm64.deb (mkosi.conf의 PackageDirectories)
set -euo pipefail

debian_version=0.7.2-1
package_version=$debian_version+buntos1

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../../.." && pwd)
build_root=${BUNTOS_BUILD_DIR:-$HOME/buntos-build}/tb375fc
work=$build_root/libcamera
out=$build_root/libcamera-deb
mkdir -p "$work" "$out"

# 컨테이너는 docker나 rootless nerdctl로 띄운다. rootless에서는 컨테이너의 root가 이 사용자다
if ! command -v docker >/dev/null; then
	docker() { nerdctl "$@"; }
fi
release=$(sed -n 's/^Release=//p' "$repo/image/mkosi.conf")
base=$(sed -n 's/^base=//p' "$repo/tools/image/cargo-debian.sh")
snapshot=$(sed -n 's/^Snapshot=//p' "$repo/image/mkosi.conf")

# 빌드 의존성과 Debian 소스를 담은 컨테이너 이미지 (처음 한 번 만든다). 소스는 apt가 서명된 스냅숏의 Sources로 확인한다
image="buntos-libcamera-build:$(printf '%s\n' "$base" "$release" "$snapshot" "$debian_version" | sha256sum | cut -c1-16)"
if ! docker image inspect "$image" >/dev/null 2>&1; then
	mkdir -p "$work/apt/archives"
	name=buntos-libcamera-build-$$
	# shellcheck disable=SC2016 # 컨테이너 안의 bash가 펼친다
	docker run --name "$name" --volume "$work/apt/archives:/var/cache/apt/archives" \
		--env RELEASE="$release" --env SNAPSHOT="$snapshot" --env DEBIAN_VERSION="$debian_version" \
		"$base" bash -euo pipefail -c '
rm -f /etc/apt/sources.list /etc/apt/sources.list.d/* /etc/apt/apt.conf.d/docker-clean
keyring=$(ls /usr/share/keyrings/debian-archive-keyring.pgp /usr/share/keyrings/debian-archive-keyring.gpg 2>/dev/null | head -n 1)
cat >/etc/apt/apt.conf.d/90buntos <<CONF
Binary::apt::APT::Keep-Downloaded-Packages "true";
APT::Sandbox::User "root";
Acquire::Retries "8";
Acquire::Queue-Mode "access";
CONF
cat >/etc/apt/sources.list.d/buntos-snapshot.sources <<SOURCES
Types: deb deb-src
URIs: http://snapshot.debian.org/archive/debian/$SNAPSHOT/
Suites: $RELEASE
Components: main
Signed-By: $keyring
Check-Valid-Until: no
SOURCES
export DEBIAN_FRONTEND=noninteractive
apt-get -q update
apt-get -q -y --allow-downgrades dist-upgrade
apt-get -q -y --no-install-recommends install ca-certificates build-essential dpkg-dev fakeroot
apt-get -q -y --no-install-recommends build-dep "libcamera=$DEBIAN_VERSION"
mkdir /src
cd /src
apt-get -q -y --only-source source "libcamera=$DEBIAN_VERSION"
chmod -R a+rX /src
' >&2 || {
		docker rm "$name" >/dev/null 2>&1 || true
		exit 1
	}
	docker commit "$name" "$image" >/dev/null
	docker rm "$name" >/dev/null
fi

if [[ "${1:-}" == --prepare ]]; then
	rm -rf "$work/src-orig"
	docker run --rm --volume "$work:/work" "$image" bash -euo pipefail -c '
cp -R /src/libcamera-*/ /work/src-orig
chmod -R a+rwX /work/src-orig'
	echo "$work/src-orig"
	exit 0
fi

rm -rf "$work/patches"
mkdir -p "$work/patches"
cp "$here"/*.patch "$work/patches/"

# 파이프라인은 이 기기의 카메라(simple)와 USB 카메라(uvcvideo)만, IPA는 소프트 ISP의 것(simple)만 빌드한다. GStreamer
# 플러그인과 V4L2 호환 층, Python 바인딩은 Debian의 꾸러미가 그대로 이 라이브러리를 쓰므로 빌드하지 않는다(같은 소스라
# ABI가 같다). 소프트 ISP는 EGL과 GLES가 있으면 GPU로 디베이어한다(softisp-gpu=auto)
# shellcheck disable=SC2016 # 컨테이너 안의 bash가 펼친다
docker run --rm --volume "$work:/work" --volume "$out:/out" --workdir /work \
	--env DEBIAN_VERSION="$debian_version" --env PACKAGE_VERSION="$package_version" \
	"$image" bash -euo pipefail -c '
export DEBIAN_FRONTEND=noninteractive
rm -rf src build pkg
cp -R /src/libcamera-*/ /work/src
cd /work/src
for patch in /work/patches/*.patch; do
	patch -p1 --no-backup-if-mismatch <"$patch"
done
meson setup /work/build --prefix=/opt/libcamera --libdir=lib --libexecdir=libexec --buildtype=release \
	-Dpipelines=simple,uvcvideo -Dipas=simple -Dcam=enabled -Dqcam=disabled -Dgstreamer=disabled \
	-Dv4l2=disabled -Dpycamera=disabled -Dlc-compliance=disabled -Ddocumentation=disabled -Dtest=false \
	-Dtracing=disabled -Dandroid=disabled -Dudev=enabled -Dsoftisp-gpu=auto >/work/meson-setup.log
grep -E "Pipelines|IPA modules|softisp|EGL|GLES|Enabled|cam application" /work/meson-setup.log | head -n 20 || true
ninja -C /work/build >/work/ninja.log
pkg=/work/pkg
DESTDIR=$pkg meson install -C /work/build --no-rebuild >/work/install.log
# 실행에 쓰지 않는 개발 파일은 뺀다
rm -rf "$pkg/opt/libcamera/include" "$pkg/opt/libcamera/lib/pkgconfig"
mkdir -p "$pkg/etc/ld.so.conf.d" "$pkg/usr/share/doc/buntos-libcamera" "$pkg/DEBIAN"
echo /opt/libcamera/lib >"$pkg/etc/ld.so.conf.d/00-opt-libcamera.conf"
cp debian/copyright "$pkg/usr/share/doc/buntos-libcamera/copyright"
printf "activate-noawait ldconfig\n" >"$pkg/DEBIAN/triggers"
# 의존성은 바이너리에서 읽는다
mkdir -p /work/dep/debian
printf "Source: buntos-libcamera\n\nPackage: buntos-libcamera\nArchitecture: arm64\n" >/work/dep/debian/control
cd /work/dep
mapfile -t bins < <(find "$pkg/opt/libcamera" -type f \( -name "*.so*" -o -perm -u+x \) -exec readelf -h {} \; -print 2>/dev/null | grep "^/work/pkg")
depends=$(dpkg-shlibdeps -O --ignore-missing-info -l"$pkg/opt/libcamera/lib" "${bins[@]}" 2>/dev/null | sed -n "s/^shlibs:Depends=//p")
cd /work
size=$(du -sk "$pkg" | cut -f1)
cat >"$pkg/DEBIAN/control" <<CONTROL
Package: buntos-libcamera
Version: $PACKAGE_VERSION
Architecture: arm64
Maintainer: buntOS contributors
Section: libs
Priority: optional
Installed-Size: $size
Depends: $depends
Description: libcamera that knows the TB375FC front camera
 libcamera $DEBIAN_VERSION with the MediaTek MT6897 camsv in the simple
 pipeline handler (software ISP) and a sensor helper for the SmartSens
 SC820CS, in /opt/libcamera and found before the libcamera of Debian.
 The cam application is /opt/libcamera/bin/cam.
CONTROL
rm -f /out/buntos-libcamera_*.deb
dpkg-deb --root-owner-group --build "$pkg" "/out/buntos-libcamera_${PACKAGE_VERSION}_arm64.deb" >/dev/null
# 꾸러미가 이미지의 Debian에 깔리고 라이브러리를 다 찾는지 본다
apt-get -q -y --no-install-recommends install "/out/buntos-libcamera_${PACKAGE_VERSION}_arm64.deb" >/dev/null
ldconfig
if ldd /opt/libcamera/bin/cam | grep "not found"; then
	exit 1
fi
ldd /opt/libcamera/bin/cam | grep libcamera
/opt/libcamera/bin/cam --version 2>&1 | head -n 1
rm -rf /work/src /work/build /work/pkg /work/dep
dpkg-deb --field "/out/buntos-libcamera_${PACKAGE_VERSION}_arm64.deb" Package Version Depends
dpkg-deb --contents "/out/buntos-libcamera_${PACKAGE_VERSION}_arm64.deb" | grep -E "\.so|bin/cam|ipa|ld\.so" | awk "{print \$6}" | head -n 20
'
ls -l "$out"
