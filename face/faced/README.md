<!-- SPDX-FileCopyrightText: 2026 buntOS contributors -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# buntos-faced

얼굴 인식 잠금 해제([ADR-016](../../docs/design/DECISION-BRIEF.md))의 얼굴 확인 서비스다. root로 돌고 시스템 버스에
`org.buntos.Face1`을 낸다. fprintd처럼 카메라, 등록한 얼굴 특징, 규칙을 서비스 한 곳이 쥐고, 화면(셸, 시스템 설정,
잠금 화면)과 PAM 모듈은 이 인터페이스로만 묻는다.

## 백엔드

| 백엔드 | 쓰는 때 | 하는 일 |
|---|---|---|
| `camera` | 엔진과 모델이 설치되어 있고 엔진이 카메라를 찾았을 때 | 얼굴 인식 엔진([face/engine](../engine/README.md))을 자식 프로세스로 띄워 libcamera로 프레임을 받는다. 엔진은 얼굴을 찾고 특징을 뽑고, 서비스가 견주고 규칙을 지킨다 |
| `fake` | `/etc/buntos/face.toml`에 `backend = "fake"`가 있고 가상 기기일 때만 | 카메라 없이 정해진 시간표대로 등록과 확인을 흉내 낸다. VM의 e2e와 화면 개발용이다 |
| 없음 | 그 밖 | `Available`이 거짓이다. 화면은 "사용할 수 없음"과 까닭(`Reason`)을 보인다 |

카메라가 있는지는 화면이 속성을 읽거나 일을 시작할 때 엔진에게 묻는다(`buntos-face-engine cameras`, 길어야 3초).
찾으면 그 카메라를 계속 쓰고, 못 찾으면 10초 뒤에 다시 묻는다(부팅 중 카메라 드라이버가 늦게 오르거나 USB 카메라를
꽂았다). 일하던 엔진이 카메라를 찾지 못하면 그때 다시 묻는다.

### 카메라 백엔드

- 일(등록, 확인)마다 엔진을 띄우고, 끝나면 `stop`을 보내 카메라를 끈다. 1초 안에 끝나지 않으면 죽인다. 카메라를 끈
  뒤에야 카메라를 놓으므로 다음 일이 카메라를 바로 연다.
- 확인: 프레임마다 특징을 등록한 모든 모습의 특징과 견준다(코사인 유사도). 문턱(기본 0.363, OpenCV 예제의 SFace
  기준)을 넘는 프레임이 두 번 나오면 맞다. 카메라를 켜는 시간을 포함해 5초 안에 맞지 않으면 맞지 않음이고, 얼굴이
  없고 프레임의 반 넘게 어두웠으면 어두움이다. 얼굴을 보고도 맞지 않았을 때만 실패로 센다. 결과를 먼저 알리고 카메라는
  그 뒤에 끈다.
- 등록: 위치 맞추기(얼굴 하나, 알맞은 크기, 밝기)를 0.6초 지키면 정면에서 특징 5개를 모으고 코끝의 자리를 잰다. 고개를
  돌리는 동안에는 코끝의 자리로 고개 방향을 어림해 원의 24칸을 채우고, 세 칸마다 특징을 하나 모은다. 진행은 원의
  왼쪽에서 시계 방향으로 끊기지 않고 채운 몫이다(설정의 등록 원이 그렇게 그린다). 30초가 지나면 반만 채워도 넘어간다.
  모든 특징은 정면의 특징과 같은 사람이어야 한다. 쉬는 동안 엔진은 프레임을 버린다(카메라는 켜 둔다).
- 일마다 시스템 기록에 한 줄을 남긴다: 결과, 걸린 시간, 첫 프레임까지의 시간, 프레임 수, 가장 높은 유사도.
- 잠자기: logind의 잠자기 지연 억제(Inhibit "sleep", delay)를 쥐고 있다가, 잠들기 직전(PrepareForSleep(true))에 카메라를
  쓰는 일을 모두 그만두게 하고(확인은 `cancelled`) 카메라가 꺼진 뒤에(길어야 2초) 놓는다. 깰 때까지(false) 새 일은
  `Busy`로 받지 않는다. 그동안 온 요청은 logind의 `PreparingForSleep`을 다시 보고 판단한다(깬 신호보다 요청이 먼저 닿을
  수 있다). 카메라를 켜는 도중에 잠들면 엔진이 얼지 못해 잠들기가 실패했다(TB375FC, 2026-11-30).

### 설정 `/etc/buntos/face.toml`

모두 없어도 된다. 모르는 칸이 있으면 파일 전체를 무시하고 기록에 남긴다.

| 칸 | 뜻 |
|---|---|
| `backend` | `"fake"`면 가상 기기에서 가짜 백엔드를 쓴다 |
| `camera` | 쓸 libcamera 카메라 ID. 없으면 앞 카메라, 앞 카메라가 없으면 첫 카메라 |
| `rotate` | 프레임을 시계 방향으로 돌릴 각도(0, 90, 180, 270). 없으면 엔진이 얼굴이 서는 방향을 찾는다 |
| `mirror` | 카메라의 프레임이 거울처럼 좌우가 뒤집혀 있으면 참(등록할 때 고개 방향의 좌우를 바꾼다) |
| `threshold` | 같은 사람으로 보는 코사인 유사도(0~1). 기본 0.363 |
| `engine`, `models` | 시험용: 엔진과 모델의 경로(기본 `/usr/libexec/buntos/buntos-face-engine`, `/usr/share/buntos/face/models`) |

가짜 백엔드는 실제 기기에서 켜지지 않는다. 가상 기기가 아니면(`systemd-detect-virt --vm`) 설정이 있어도 쓰지 않는다.
켜져 있으면 `Backend` 속성이 `fake`이고, 시스템 설정이 시험용이라는 표시를 낸다.

## 쓰는 곳

| 프로그램 | 부르는 것 |
|---|---|
| 셸(`shell/src/face.rs`) | 메뉴 막대의 카메라 표시(`CameraInUse`, `CameraPurpose`), 로그인마다 한 번 `NotePassword`(셸이 세션 안에서 다시 떠도 부르지 않는다. PAM 모듈이 붙으면 로그인의 암호 인증이 알린다), `WatchRequests`로 확인 판과 인증 창의 얼굴 표시 |
| 시스템 설정(`settings/src/pages/face.rs`) | 사용자 및 그룹의 얼굴 인식 묶음: 등록, 추가 모습, 지우기, 쓰는 곳, 시험 |
| 잠금 화면(`greeter/src/lock/face.rs`) | 화면을 깨우거나 잠자기에서 깨면 `StartVerify("unlock")`, 잠들려 하면 `CancelVerify`, 암호로 풀면 `NotePassword` |
| PAM 모듈 [`pam_buntos_face`](../pam/README.md) | sudo와 관리자 인증(polkit): root로 `StartVerifyFor(user, "sudo"·"admin")`, 암호로 통과하면 `NotePasswordFor(user)` |

## 인터페이스 `org.buntos.Face1` (`/org/buntos/Face1`)

모든 메서드는 부른 프로세스의 사용자(D-Bus가 알려 주는 uid)에 대해 동작한다. 다른 사용자의 얼굴은 다룰 수 없다.

### 속성

| 이름 | 형식 | 뜻 |
|---|---|---|
| `Available` | b | 얼굴 인식을 쓸 수 있다(카메라와 엔진, 또는 가짜 백엔드) |
| `Backend` | s | `camera`, `fake`, `none` |
| `Reason` | s | 쓸 수 없을 때의 까닭: `no-camera`(엔진이 카메라를 찾지 못했다), `no-engine`(엔진이나 모델이 설치되어 있지 않다), `engine-error`(엔진이 답하지 못했다) |
| `CameraInUse` | b | 서비스가 카메라를 켜 두었다. 셸이 메뉴 막대의 초록 표시를 낸다 |
| `CameraPurpose` | s | 켠 까닭: `unlock`, `sudo`, `admin`, `enroll`, `test`. 꺼져 있으면 빈 글 |

### 메서드

| 메서드 | 하는 일 |
|---|---|
| `GetEnrollment() → (b enrolled, a(ssx) appearances, a{sb} usage)` | 등록한 모습(`id`, 종류 `base`·`extra`, 등록한 때 유닉스 초)과 쓰는 곳(`unlock`, `sudo`, `admin`) |
| `SetUsage(s purpose, b enabled)` | 쓰는 곳을 켜고 끈다 |
| `StartEnroll(s password, b alternate) → s session` | 로그인 암호를 서비스가 PAM(`buntos-face`)으로 확인한 뒤 등록을 시작한다. 기본 모습이 있으면 `alternate`여야 하고, 추가 모습은 3개까지다 |
| `ContinueEnroll(s session)` | 첫 번째 스캔 뒤 두 번째 스캔을 시작한다 |
| `CancelEnroll(s session)` | 등록을 그만두고 카메라를 끈다 |
| `DeleteAppearance(s id, s password)` | 추가 모습 하나를 지운다(기본 모습은 `DeleteAll`로만) |
| `DeleteAll(s password)` | 얼굴 정보를 모두 지운다 |
| `StartVerify(s purpose) → s session` | 한 번 확인한다. `purpose`는 `test`(시스템 설정)나 `unlock`(잠금 화면) |
| `CancelVerify(s session)` | 확인을 그만두고 카메라를 끈다 |
| `StartVerifyFor(s user, s purpose) → s session` | root만: `user`의 얼굴을 한 번 확인한다. `purpose`는 `sudo`나 `admin`. PAM 모듈이 부른다. 쓰는 곳 설정과 규칙은 `StartVerify`와 같고, 상태는 부른 모듈에 `VerifyStatus`로, 그 사용자의 셸에 `RequestStatus`로 간다 |
| `NotePasswordFor(s user)` | root만: `user`가 방금 암호로 sudo나 관리자 인증을 통과했다. 규칙의 시계를 되돌린다 |
| `NotePassword()` | 이 사용자가 방금 암호로 인증했다고 알린다(셸 시작, 암호로 푼 잠금 화면). 규칙의 시계를 되돌린다 |
| `WatchRequests()` | 이 사용자에게 오는 다른 프로그램의 확인(sudo, 관리자 인증)을 `RequestStatus`로 받는다. 셸이 부른다 |

신호는 메서드의 답보다 먼저 올 수 있다. 화면은 답을 기다리는 동안 온 신호를 모아 두었다가 답의 `session`과 맞는
것만 쓴다(시스템 설정, 잠금 화면).

### 신호 (부른 프로세스에만 보낸다)

| 신호 | 뜻 |
|---|---|
| `EnrollPreview(s session, u width, u height, ay rgb)` | 등록하는 동안의 카메라 미리 보기(카메라 백엔드만). 얼굴을 가운데에 둔 RGB(한 줄에 `width` × 3바이트, 256×256, 초당 15장까지)이고, 카메라가 거울이 아니면 거울처럼 좌우를 뒤집었다. 등록을 시작한 프로세스에만 가고 저장하지 않는다 |
| `EnrollStatus(s session, s step, d progress, s hint, d yaw, d pitch)` | `step`: `position`, `front`, `turn1`, `pause`, `turn2`, `done`, `failed`, `cancelled`. `hint`: `ok`, `no-face`, `closer`, `farther`, `dark`, `multiple`. `progress`는 고개 돌리기의 채운 몫(0~1), `yaw`·`pitch`는 고개 방향(도) |
| `VerifyStatus(s session, s state, s detail, d seconds)` | `state`: `scanning`, `match`, `no-match`, `dark`, `cancelled`, `password-required`. `detail`은 `match`면 맞은 모습의 `id`, `password-required`면 까닭(`boot`, `timeout`, `failures`)이다. `seconds`는 시작부터 결정까지 걸린 초 |
| `RequestStatus(s session, s purpose, s state)` | `WatchRequests`를 부른 셸에 보낸다. `state`는 `VerifyStatus`와 같다 |

### 규칙

- 부팅 뒤, 마지막 암호 인증에서 48시간 뒤, 다섯 번 실패한 뒤에는 `StartVerify`가 `password-required`로 끝난다.
  `NotePassword`나 암호를 확인한 등록·지우기가 시계를 되돌린다.
- `NotePassword`는 부른 프로세스의 uid만 본다. 그 사용자로 도는 프로그램이면 부를 수 있어 48시간 시계를 늘릴 수
  있다. 이 규칙은 기기를 가져간 사람을 막는 것이고, 세션 안의 프로그램은 이미 그 사용자의 모든 것에 닿는다.
- 일을 시작한 프로세스가 버스를 떠나면(죽거나 끝나면) 서비스가 그 일을 그만두고 카메라를 끈다. `WatchRequests`
  등록도 지운다.
- 얼굴 사진과 프레임은 남기지 않는다. 얼굴 특징만 `/var/lib/buntos-face/<uid>/`(폴더 0700, 파일 0600)에 모습마다
  `<모습 ID>.features`로 둔다. 모습을 지우면 그 파일도 지운다.
- 가짜 백엔드의 시험: e2e는 `/run/buntos-faced/fake.toml`로 다음 확인의 결과(`match`, `no-match`, `dark`)를 정하고,
  `SimulateRequest(s purpose)`(가짜 백엔드에만 있다)로 셸의 확인 판을 띄운다. 흉내 낸 확인은 다른 프로그램의 것이라,
  부른 도구(busctl 등)가 곧 끝나도 이어진다.
