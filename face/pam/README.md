<!-- SPDX-FileCopyrightText: 2026 buntOS contributors -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# pam_buntos_face

sudo와 관리자 인증(polkit)에 얼굴 인식을 쓰는 PAM 모듈이다(ADR-016 3단계). `pam_fprintd`와 같은 꼴로, 카메라와
등록한 얼굴과 규칙은 얼굴 확인 서비스([buntos-faced](../faced/README.md))가 지키고 이 모듈은 시스템 버스로 묻고
기다리기만 한다. Howdy의 PAM 모듈은 쓰지 않는다(까닭은 ADR-016).

## 쓰는 곳

| PAM 서비스 | 파일 | 쓰임 |
|---|---|---|
| `sudo`, `sudo-i` | `image/mkosi.extra/etc/pam.d/sudo`, `sudo-i` | `purpose=sudo` |
| `polkit-1` (관리자 인증 창) | `image/mkosi.extra/etc/pam.d/polkit-1` (polkitd의 `/usr/lib/pam.d/polkit-1`을 덮는다) | `purpose=admin` |

```
auth  [success=done default=ignore]  pam_buntos_face.so purpose=sudo
@include common-auth
auth  optional                       pam_buntos_face.so note-password
```

- 얼굴이 맞으면 암호 없이 통과한다(`done`). 그 밖에는 모두 다음 줄의 암호로 넘어간다(`default=ignore`): 맞지 않음,
  어두움, 등록하지 않음, 시스템 설정의 얼굴 인식 › 쓰는 곳에서 끔, 서비스나 카메라가 없음, 12초 안에 끝나지 않음.
- 부팅 뒤, 마지막 암호에서 48시간 뒤, 얼굴이 다섯 번 맞지 않은 뒤에는 서비스가 카메라를 켜지 않고 암호를 받게 한다.
  암호로 통과하면 `note-password` 줄이 그 시계를 되돌린다.
- 원격(SSH로 들어온 세션의 sudo, `PAM_RHOST`가 있는 인증)에서는 카메라를 쓰지 않는다. 카메라 앞의 사람이 인증하는
  사람이 아니다.
- 시스템 버스는 환경 변수가 아닌 `/run/dbus/system_bus_socket`으로 붙고, 서비스의 진짜 이름이 보낸 신호만 믿는다.
  sudo는 부른 사용자의 환경으로 돌아, 그 사용자가 가짜 버스나 가짜 신호로 "맞음"을 꾸밀 수 있기 때문이다.
- 잠김을 막는다: 모듈은 암호 길을 막지 않는다. 패닉은 잡아 넘어가고, 넘어간 까닭은 시스템 기록(authpriv)에
  `pam_buntos_face: …`로 남는다. 급히 끌 때는 root로 `/etc/buntos/face-pam.off`를 만든다(SSH의 root나 `su`로).

## 시험

`cargo test -p pam-buntos-face`는 인자, 원격 판단, 결과, 글을 본다. 기기에서는 시험용 PAM 서비스로 모듈만 돌린다:

```
printf 'auth [success=done default=ignore] pam_buntos_face.so purpose=sudo\nauth required pam_deny.so\n' \
  > /etc/pam.d/buntos-face-test
```
