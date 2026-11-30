<!-- SPDX-FileCopyrightText: 2026 buntOS contributors -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# buntos-face-probe

얼굴 인식 잠금 해제([ADR-016](../../docs/design/DECISION-BRIEF.md)) 1단계의 시험 도구다. libcamera로 프레임을 받아
OpenCV의 YuNet으로 얼굴을 찾고 SFace로 특징을 뽑아, 이 카메라에서 엔진이 쓸 만한지(시간, 본인 거부율) 잰다.
2단계의 엔진([face/engine](../engine/README.md))이 이 코드의 카메라와 모델 부분을 바탕으로 했다.

## 명령

| 명령 | 하는 일 | 카메라 |
|---|---|---|
| `selftest --models DIR` | 모델을 읽고 검은 화면과 지어낸 얼굴 상자로 두 단계를 잰다 | 쓰지 않는다 |
| `bench --models DIR` | 프레임마다 줄이기, 얼굴 찾기, 특징 뽑기의 시간을 잰다 | 시험 무늬 |
| `bench --models DIR --real` | 같은 일을 진짜 영상으로 한다 | 진짜 영상 |
| `enroll --models DIR --features FILE --real` | 앞에 있는 사람의 특징을 몇 장 모아 파일에 둔다(권한 0600) | 진짜 영상 |
| `verify --models DIR --features FILE --real` | 한 번 풀어 보고, 맞으면 판정까지 걸린 시간을 낸다 | 진짜 영상 |

- 모델 폴더에는 OpenCV Zoo의 `face_detection_yunet_2023mar.onnx`(MIT)와 `face_recognition_sface_2021dec.onnx`
  (Apache-2.0)를 둔다. 저장소에는 넣지 않는다.
- 종료 코드: 0 성공, 1 오류, 2 맞지 않음(verify)·모자람(enroll), 3 안전 멈춤

## 사생활과 안전

- 프레임과 얼굴 사진은 어디에도 남기지 않는다. 내는 것은 시간, 장수, 점수, 평균 밝기뿐이다.
- `--real`이 없으면 센서의 시험 무늬(검은 화면)를 켠다. 무늬를 켜지 못하면 카메라를 켜지 않고, 무늬가 꺼지거나
  프레임의 평균 밝기가 16을 넘으면 곧바로 멈춘다.
- 진짜 영상은 시험하는 사람이 카메라 앞에 있고 동의했을 때만 받는다. 다른 사람의 얼굴은 그 사람의 동의 없이
  찍지 않는다.
- 등록한 특징은 생체 정보다. root만 읽는 곳에 두고, 시험이 끝나면 지운다.

## 빌드

빌드 VM에서 `face/probe/build.sh`를 돌린다. 이미지와 같은 Debian 스냅숏의 컨테이너에서 `libcamera-dev`와
OpenCV의 모듈별 개발 꾸러미로 빌드한다. 실행에는 OpenCV의 core, imgproc, objdetect(안에서 dnn을 쓴다)와 그
의존성만 있으면 된다(TB375FC에서 꾸러미 14개, 24 MiB). 파이썬 바인딩 `python3-opencv`는 모든 모듈을 끌어와서
(꾸러미 121개, 764 MB) 쓰지 않는다.
