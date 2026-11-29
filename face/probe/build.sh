#!/bin/bash
# SPDX-FileCopyrightText: 2026 buntOS contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# 얼굴 인식 잠금 해제(ADR-016) 1단계의 시험 도구 buntos-face-probe를 빌드한다.
# 이미지와 같은 Debian 스냅숏(image/mkosi.conf의 Snapshot=)의 컨테이너에서 Debian의 libcamera-dev와 OpenCV의 모듈별
# 개발 꾸러미(core, imgproc, dnn, objdetect)로 빌드한다. OpenCV의 파이썬 바인딩(python3-opencv)은 3D 시각화(viz)를
# 비롯한 모든 모듈을 끌어와서(TB375FC에서 꾸러미 121개, 764 MB) 쓰지 않는다.
# 사용법: face/probe/build.sh [--prepare | --debs 꾸러미...]   (빌드 VM에서)
#         --prepare: 빌드 의존성을 담은 컨테이너만 만든다
#         --debs: 같은 스냅숏의 Debian 꾸러미를 out/debs에 받는다(시험 기기에 설치하지 않고 풀어 둘 때)
# 출력: ~/buntos-build/face-probe/out/buntos-face-probe 와 out/runtime-packages.txt(실행할 때 여는 라이브러리의 꾸러미)
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
work=${BUNTOS_BUILD_DIR:-$HOME/buntos-build}/face-probe
out=$work/out
mkdir -p "$work/apt/archives" "$out"

# 컨테이너는 docker나 rootless nerdctl로 띄운다. rootless에서는 컨테이너의 root가 이 사용자다
if ! command -v docker >/dev/null; then
	docker() { nerdctl "$@"; }
fi
release=$(sed -n 's/^Release=//p' "$repo/image/mkosi.conf")
base=$(sed -n 's/^base=//p' "$repo/tools/image/cargo-debian.sh")
snapshot=$(sed -n 's/^Snapshot=//p' "$repo/image/mkosi.conf")
build_deps="build-essential meson ninja-build pkg-config libcamera-dev libopencv-core-dev libopencv-imgproc-dev libopencv-dnn-dev libopencv-objdetect-dev"

# 빌드 의존성을 담은 컨테이너 이미지 (처음 한 번 만든다)
image="buntos-face-probe-build:$(printf '%s\n' "$base" "$release" "$snapshot" "$build_deps" | sha256sum | cut -c1-16)"
if ! docker image inspect "$image" >/dev/null 2>&1; then
	name=buntos-face-probe-build-$$
	# shellcheck disable=SC2016 # 컨테이너 안의 bash가 펼친다
	docker run --name "$name" --volume "$work/apt/archives:/var/cache/apt/archives" \
		--env RELEASE="$release" --env SNAPSHOT="$snapshot" --env BUILD_DEPS="$build_deps" \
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
Types: deb
URIs: http://snapshot.debian.org/archive/debian/$SNAPSHOT/
Suites: $RELEASE
Components: main
Signed-By: $keyring
Check-Valid-Until: no
SOURCES
export DEBIAN_FRONTEND=noninteractive
apt-get -q update
apt-get -q -y --allow-downgrades dist-upgrade
apt-get -q -y --no-install-recommends install ca-certificates $BUILD_DEPS
' >&2 || {
		docker rm "$name" >/dev/null 2>&1 || true
		exit 1
	}
	docker commit "$name" "$image" >/dev/null
	docker rm "$name" >/dev/null
fi

case "${1:-}" in
--prepare)
	echo "$image"
	exit 0
	;;
--debs)
	shift
	mkdir -p "$out/debs"
	docker run --rm --volume "$out/debs:/debs" --workdir /debs "$image" apt-get -q download "$@" >&2
	ls -l "$out/debs"
	exit 0
	;;
esac

# shellcheck disable=SC2016 # 컨테이너 안의 bash가 펼친다
docker run --rm --volume "$here:/src:ro" --volume "$out:/out" "$image" bash -euo pipefail -c '
meson setup /tmp/build /src --buildtype=release >/tmp/meson.log || { cat /tmp/meson.log; exit 1; }
ninja -C /tmp/build >/tmp/ninja.log 2>&1 || { cat /tmp/ninja.log; exit 1; }
grep -i -E "warning|error" /tmp/ninja.log || true
install -m 0755 /tmp/build/buntos-face-probe /out/buntos-face-probe
# 실행할 때 여는 라이브러리의 꾸러미. 시험 기기에는 이 가운데 없는 것만 풀어 두면 된다
ldd /out/buntos-face-probe | awk "/=> \// {print \$3}" | xargs -r readlink -f | xargs -r dpkg -S 2>/dev/null |
	cut -d: -f1 | sort -u >/out/runtime-packages.txt
echo "runtime packages: $(wc -l </out/runtime-packages.txt)"
'
ls -l "$out"
