#!/bin/bash
# SPDX-FileCopyrightText: 2026 buntOS contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# 얼굴 인식 엔진 buntos-face-engine을 빌드한다(ADR-016 2단계). 얼굴 확인 서비스(face/faced)가 자식 프로세스로 띄운다.
# 이미지와 같은 Debian 스냅숏(image/mkosi.conf의 Snapshot=)의 컨테이너에서 Debian의 libcamera-dev와 OpenCV의 모듈별 개발
# 꾸러미(core, imgproc, dnn, objdetect)로 빌드한다. OpenCV의 파이썬 바인딩(python3-opencv)은 모든 모듈을 끌어와서(TB375FC에서
# 꾸러미 121개, 764 MB) 쓰지 않는다. 이미지에는 tools/image/build.sh가 /usr/libexec/buntos/buntos-face-engine으로 넣는다.
# 사용법: face/engine/build.sh   (빌드 VM이나 CI. docker나 nerdctl이 있어야 한다)
# 출력: $BUNTOS_BUILD_DIR/face-engine/<아키텍처>/buntos-face-engine. 마지막 줄에 그 경로를 낸다. 소스와 이 파일, 스냅숏이
#       그대로면 다시 빌드하지 않는다
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
case "$(uname -m)" in
aarch64) arch=arm64 ;;
x86_64) arch=amd64 ;;
*)
	echo "얼굴 인식 엔진을 빌드하지 않는 아키텍처다: $(uname -m)" >&2
	exit 1
	;;
esac
build_root=${BUNTOS_BUILD_DIR:-$HOME/buntos-build}/face-engine
out=$build_root/$arch
mkdir -p "$out" "$build_root/apt/archives"

release=$(sed -n 's/^Release=//p' "$repo/image/mkosi.conf")
snapshot=$(sed -n 's/^Snapshot=//p' "$repo/image/mkosi.conf")
base=$(sed -n 's/^base=//p' "$repo/tools/image/cargo-debian.sh")
build_deps="build-essential meson ninja-build pkg-config libcamera-dev libopencv-core-dev libopencv-imgproc-dev libopencv-dnn-dev libopencv-objdetect-dev"
stamp=$({
	printf '%s\n' "$base" "$release" "$snapshot" "$build_deps"
	cat "$here/build.sh" "$here/meson.build" "$here/face-engine.cpp"
} | sha256sum | cut -c1-16)
if [[ -x "$out/buntos-face-engine" && "$(cat "$out/.stamp" 2>/dev/null)" == "$stamp" ]]; then
	echo "$out/buntos-face-engine"
	exit 0
fi

# 컨테이너는 docker나 rootless nerdctl(빌드 VM)로 띄운다. rootless에서는 컨테이너의 root가 이 사용자이고, docker(CI)에서는
# 빌드를 이 사용자로 돌려 산출물의 소유자를 맞춘다
user=(--user "$(id -u):$(id -g)")
if ! command -v docker >/dev/null; then
	docker() { nerdctl "$@"; }
	user=()
fi

# 빌드 의존성을 담은 컨테이너 이미지 (처음 한 번 만든다). 1단계 시험 도구(face/probe/build.sh)와 같은 꾸러미다
image="buntos-face-build:$(printf '%s\n' "$base" "$release" "$snapshot" "$build_deps" | sha256sum | cut -c1-16)"
if ! docker image inspect "$image" >/dev/null 2>&1; then
	name=buntos-face-build-$$
	# shellcheck disable=SC2016 # 컨테이너 안의 bash가 펼친다
	docker run --name "$name" --volume "$build_root/apt/archives:/var/cache/apt/archives" \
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

work=$(mktemp -d "$build_root/work.XXXXXX")
trap 'rm -rf "$work"' EXIT
# shellcheck disable=SC2016 # 컨테이너 안의 bash가 펼친다
docker run --rm "${user[@]}" --volume "$here:/src:ro" --volume "$work:/out" --env HOME=/tmp "$image" bash -euo pipefail -c '
meson setup /tmp/build /src --buildtype=release >/tmp/meson.log || { cat /tmp/meson.log; exit 1; }
ninja -C /tmp/build >/tmp/ninja.log 2>&1 || { cat /tmp/ninja.log; exit 1; }
grep -i -E "warning" /tmp/ninja.log || true
install -m 0755 /tmp/build/buntos-face-engine /out/buntos-face-engine
if ldd /out/buntos-face-engine | grep "not found"; then
	exit 1
fi
' >&2
install -m 0755 "$work/buntos-face-engine" "$out/buntos-face-engine"
echo "$stamp" >"$out/.stamp"
echo "$out/buntos-face-engine"
