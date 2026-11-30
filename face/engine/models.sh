#!/bin/bash
# SPDX-FileCopyrightText: 2026 buntOS contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# 얼굴 인식 엔진의 모델 두 파일과 그 라이선스를 OpenCV Zoo(github.com/opencv/opencv_zoo)의 정한 커밋에서 받는다. 모델은
# 38 MB라 저장소에 넣지 않는다. 받은 파일의 sha256이 아래 값과 다르면 멈춘다.
# - face_detection_yunet_2023mar.onnx: YuNet 얼굴 찾기, MIT (LICENSE-yunet)
# - face_recognition_sface_2021dec.onnx: SFace 얼굴 인식, Apache-2.0 (LICENSE-sface)
# 이미지에는 tools/image/build.sh가 /usr/share/buntos/face/models에 넣는다.
# 사용법: face/engine/models.sh   (빌드 VM이나 CI)
# 출력: $BUNTOS_BUILD_DIR/face-models. 마지막 줄에 그 경로를 낸다. 이미 받은 파일은 sha256이 맞으면 다시 받지 않는다
set -euo pipefail

commit=48b10fa505aeb51fbd127fc60a5c660040e823b7
dir=${BUNTOS_BUILD_DIR:-$HOME/buntos-build}/face-models
mkdir -p "$dir"

# 받을 이름, sha256, 주소
fetch() {
	local name=$1 sum=$2 url=$3
	if [[ -f "$dir/$name" ]] && echo "$sum  $dir/$name" | sha256sum --check --status; then
		return
	fi
	curl -fsSL --retry 3 -o "$dir/$name.part" "$url"
	if ! echo "$sum  $dir/$name.part" | sha256sum --check --status; then
		echo "$name: 받은 파일의 sha256이 맞지 않는다 ($url)" >&2
		rm -f "$dir/$name.part"
		exit 1
	fi
	mv "$dir/$name.part" "$dir/$name"
}

# 모델은 Git LFS에 있어 media 주소로 받는다
media=https://media.githubusercontent.com/media/opencv/opencv_zoo/$commit/models
raw=https://raw.githubusercontent.com/opencv/opencv_zoo/$commit/models
fetch face_detection_yunet_2023mar.onnx 8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4 \
	"$media/face_detection_yunet/face_detection_yunet_2023mar.onnx"
fetch face_recognition_sface_2021dec.onnx 0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79 \
	"$media/face_recognition_sface/face_recognition_sface_2021dec.onnx"
fetch LICENSE-yunet c83b8120c50ccbd4c4f96edf53141bdd566ebb8f8e9227e415326aa1b1aba958 \
	"$raw/face_detection_yunet/LICENSE"
fetch LICENSE-sface cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30 \
	"$raw/face_recognition_sface/LICENSE"
echo "$dir"
