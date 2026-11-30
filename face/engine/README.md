<!-- SPDX-FileCopyrightText: 2026 buntOS contributors -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# buntos-face-engine

얼굴 인식 잠금 해제([ADR-016](../../docs/design/DECISION-BRIEF.md))의 엔진이다. 얼굴 확인 서비스
([buntos-faced](../faced/README.md))가 등록이나 확인을 할 때마다 자식 프로세스로 띄우고, 일이 끝나면 끝낸다.
libcamera로 프레임을 받아 OpenCV의 YuNet으로 얼굴을 찾고 SFace로 특징을 뽑는다. 등록한 얼굴과 견주는 일, 규칙,
저장은 서비스가 한다. 엔진은 등록한 얼굴을 모른다.

1단계 시험 도구([face/probe](../probe/README.md))의 카메라와 모델 코드를 바탕으로 했다. 시험 도구는 재기 위한 것이고
(시험 무늬, 시간표), 이 엔진은 서비스와 주고받는 것만 한다.

## 명령

| 명령 | 하는 일 |
|---|---|
| `cameras` | libcamera가 아는 카메라를 한 줄에 하나씩 낸다. 서비스가 카메라가 있는지 볼 때 쓴다 |
| `stream --models DIR [옵션]` | 카메라를 켜고 프레임마다 가장 큰 얼굴 하나를 낸다 |
| `selftest --models DIR` | 모델을 읽고 지어낸 입력으로 얼굴 찾기와 특징 뽑기를 돌린다(카메라를 쓰지 않는다) |
| `--version` | 판과 OpenCV의 판 |

`stream`의 옵션: `--camera ID`(없으면 앞 카메라, 없으면 첫 카메라), `--size WxH`(기본 1632x1224, 카메라가 맞춘다),
`--detect-width N`(얼굴 찾기에 넣는 너비, 기본 640), `--threads N`(OpenCV, 기본 2), `--rotate auto|0|90|180|270`(기본
auto), `--min-face PX`(특징을 뽑는 가장 작은 얼굴 너비, 기본 80), `--score S`(YuNet 점수, 기본 0.9), `--clahe`.

## 서비스와 주고받는 것

표준 출력에는 한 줄에 JSON 사건 하나만 낸다. 다른 알림(libcamera의 경고 등)은 표준 오류로 가서 서비스의 기록에
남는다. 시간은 ms이고, `t`는 엔진이 뜬 뒤 지난 시간이다.

| 사건 | 칸 |
|---|---|
| `camera` | `cameras`: `id`, `model`, `location`(`front`, `back`, `external`, `unknown`), `rotation`(libcamera가 알 때). `stream`: `id`, `model`, `format`, `width`, `height`, `open_ms` |
| `cameras` | `count` (`cameras`의 끝) |
| `started` | `start_ms`, `t`: 카메라가 켜졌다 |
| `ready` | `models_ms`, `warm_ms`, `t`: 모델을 읽고 한 번씩 돌려 두었다. 그 뒤로 프레임이 온다 |
| `frame` | `seq`, `t`, `luma`(평균 밝기 0~255), `dark`(가장 어두운 1/8에 든 화소의 %), `rotation`, `faces`(찾은 얼굴 수), 얼굴이 있으면 `face`, 얼굴이 `--min-face`보다 크면 `feature`(SFace 특징 128개) |
| `preview` | `seq`, `width`, `height`, `bytes`: 이 줄 바로 뒤에 RGB 화소 `bytes`바이트(한 줄에 `width` × 3)가 붙는다. `preview on`을 받았을 때만 낸다 |
| `error` | `what`(`no-camera`, `busy`, `configure`, `format`, `buffers`, `start`, `camera`, `models`, `stream`, `engine`), `message`. 그 뒤 끝난다(종료 코드 1) |
| `end` | `frames`, `skipped`(늦어서 건너뛴 프레임), `errors` |

`face`는 가장 큰 얼굴이다. `x`, `y`(가운데), `w`, `h`는 얼굴 찾기에 넣은 프레임에 대한 몫이고 `px`는 너비(화소),
`score`는 YuNet의 점수다. `r`과 `s`는 고개 방향의 재료다. `r`은 눈 선을 따라 코끝이 두 눈의 가운데에서 비킨
정도(두 눈 사이로 나눈다), `s`는 눈 선에서 입 선으로 가는 길에서 코끝이 있는 자리(0은 눈, 1은 입)다. 고개를 기울여도
얼굴의 축을 따라 잰다. 각도로 바꾸는 것은 서비스가 정면에서 잰 값을 기준으로 한다(face/faced/src/enroll.rs).

표준 입력으로 명령을 받는다: `run`(프레임을 본다, 처음 상태), `idle`(얼굴을 찾지 않는다. 카메라는 켠 채로 두고 미리
보기만 낸다. 등록의 쉼), `preview on`과 `preview on flip`(등록 원에 보일 미리 보기를 낸다. flip이면 거울처럼 좌우를
뒤집는다), `preview off`, `stop`. 입력이 닫혀도 멈춘다(서비스가 끝났다). SIGTERM과 SIGINT에도 멈춘다.

- 미리 보기: 얼굴을 가운데에 둔 정사각형(얼굴 너비의 2.2배)을 256×256 RGB로 줄여, 초당 15장까지 낸다. 얼굴의 자리와
  크기를 천천히 따라가 화면이 튀지 않는다. 얼굴을 찾기 전에는 프레임의 가운데다. 서비스는 등록을 시작한 시스템 설정
  창에만 보내고, 엔진과 서비스 모두 저장하지 않는다.

- 엔진이 프레임보다 느리면 늘 가장 새 프레임을 보고 나머지는 버린다.
- 모델은 카메라가 켜지는 동안 다른 스레드에서 읽고 한 번씩 돌려 둔다(첫 추론이 몇 배 느리다).
- 얼굴이 서는 방향을 찾는다(`--rotate auto`): 마지막으로 얼굴을 찾은 방향을 먼저 보고, 거기서 못 찾으면 다른 방향을
  프레임마다 하나씩 더 본다. 기기를 세로로 들어도 된다.
- 받는 형식: RGB888 계열(소프트 ISP), XRGB/XBGR, YUYV, NV12, NV21. MJPEG만 내는 USB 카메라는 아직 다루지 않는다.

## 사생활

- 프레임과 얼굴 사진은 어디에도 남기지 않는다. 내는 것은 밝기, 얼굴의 자리와 크기, 고개 방향의 재료, 특징뿐이다.
- 특징은 표준 출력으로만 서비스에 가고, 서비스가 root만 읽는 곳에 둔다(`/var/lib/buntos-face/<uid>/`).

## 빌드와 모델

- `face/engine/build.sh`: 이미지와 같은 Debian 스냅숏의 컨테이너에서 `libcamera-dev`와 OpenCV의 모듈별 개발 꾸러미로
  빌드한다. 출력은 `$BUNTOS_BUILD_DIR/face-engine/<아키텍처>/buntos-face-engine`이고, 이미지에는
  `tools/image/build.sh`가 `/usr/libexec/buntos/buntos-face-engine`으로 넣는다.
- `face/engine/models.sh`: OpenCV Zoo의 정한 커밋에서 `face_detection_yunet_2023mar.onnx`(MIT)와
  `face_recognition_sface_2021dec.onnx`(Apache-2.0), 두 라이선스를 받아 sha256을 맞춘다. 저장소에는 넣지 않는다.
  이미지에는 `/usr/share/buntos/face/models`에 둔다.
- 실행에 드는 꾸러미는 `image/mkosi.conf.d/45-face.conf`에 있다.
