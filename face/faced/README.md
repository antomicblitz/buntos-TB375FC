<!-- SPDX-FileCopyrightText: 2026 buntOS contributors -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# buntos-faced

얼굴 인식 잠금 해제([ADR-016](../../docs/design/DECISION-BRIEF.md))의 얼굴 확인 서비스다. root로 돌고 시스템 버스에
`org.buntos.Face1`을 낸다. fprintd처럼 카메라, 등록한 얼굴 특징, 규칙을 서비스 한 곳이 쥐고, 화면(셸, 시스템 설정,
잠금 화면)과 PAM 모듈은 이 인터페이스로만 묻는다.

## 백엔드

| 백엔드 | 쓰는 때 | 하는 일 |
|---|---|---|
| `camera` | (2단계) 카메라와 엔진이 있을 때 | libcamera로 받아 엔진(자식 프로세스)이 찾고 견준다 |
| `fake` | `/etc/buntos/face.toml`에 `backend = "fake"`가 있고 가상 기기일 때만 | 카메라 없이 정해진 시간표대로 등록과 확인을 흉내 낸다. VM의 e2e와 화면 개발용이다 |
| 없음 | 그 밖 | `Available`이 거짓이다. 화면은 "사용할 수 없음"과 까닭을 보인다 |

가짜 백엔드는 실제 기기에서 켜지지 않는다. 가상 기기가 아니면(`systemd-detect-virt --vm`) 설정이 있어도 쓰지 않는다.
켜져 있으면 `Backend` 속성이 `fake`이고, 시스템 설정이 시험용이라는 표시를 낸다.

## 쓰는 곳

| 프로그램 | 부르는 것 |
|---|---|
| 셸(`shell/src/face.rs`) | 메뉴 막대의 카메라 표시(`CameraInUse`, `CameraPurpose`), 로그인마다 한 번 `NotePassword`(셸이 세션 안에서 다시 떠도 부르지 않는다. 2단계에서는 로그인의 PAM 모듈이 알린다), `WatchRequests`로 확인 판과 인증 창의 얼굴 표시 |
| 시스템 설정(`settings/src/pages/face.rs`) | 사용자 및 그룹의 얼굴 인식 묶음: 등록, 추가 모습, 지우기, 쓰는 곳, 시험 |
| 잠금 화면(`greeter/src/lock/face.rs`) | 화면을 깨우면 `StartVerify("unlock")`, 암호로 풀면 `NotePassword` |
| PAM 모듈 | (2단계) sudo와 관리자 인증 |

## 인터페이스 `org.buntos.Face1` (`/org/buntos/Face1`)

모든 메서드는 부른 프로세스의 사용자(D-Bus가 알려 주는 uid)에 대해 동작한다. 다른 사용자의 얼굴은 다룰 수 없다.

### 속성

| 이름 | 형식 | 뜻 |
|---|---|---|
| `Available` | b | 얼굴 인식을 쓸 수 있다(카메라와 엔진, 또는 가짜 백엔드) |
| `Backend` | s | `camera`, `fake`, `none` |
| `Reason` | s | 쓸 수 없을 때의 까닭: `no-camera`, `no-engine` |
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
| `NotePassword()` | 이 사용자가 방금 암호로 인증했다고 알린다(셸 시작, 암호로 푼 잠금 화면). 규칙의 시계를 되돌린다 |
| `WatchRequests()` | 이 사용자에게 오는 다른 프로그램의 확인(sudo, 관리자 인증)을 `RequestStatus`로 받는다. 셸이 부른다 |

신호는 메서드의 답보다 먼저 올 수 있다. 화면은 답을 기다리는 동안 온 신호를 모아 두었다가 답의 `session`과 맞는
것만 쓴다(시스템 설정, 잠금 화면).

### 신호 (부른 프로세스에만 보낸다)

| 신호 | 뜻 |
|---|---|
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
- 얼굴 사진과 프레임은 남기지 않는다. 얼굴 특징만 `/var/lib/buntos-face/<uid>/`(root만 읽는다)에 둔다.
- 가짜 백엔드의 시험: e2e는 `/run/buntos-faced/fake.toml`로 다음 확인의 결과(`match`, `no-match`, `dark`)를 정하고,
  `SimulateRequest(s purpose)`(가짜 백엔드에만 있다)로 셸의 확인 판을 띄운다. 흉내 낸 확인은 다른 프로그램의 것이라,
  부른 도구(busctl 등)가 곧 끝나도 이어진다.
