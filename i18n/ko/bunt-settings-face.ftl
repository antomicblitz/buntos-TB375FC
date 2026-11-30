# SPDX-FileCopyrightText: 2026 buntOS contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# 사용자 및 그룹의 얼굴 인식 (settings/src/pages/face.rs, DESIGN-SPEC 17장)
face-heading = 얼굴 인식
face-count-base = 기본 모습
face-count = 기본 모습과 추가 모습 { $count }개
face-footnote = 얼굴 사진은 저장하지 않습니다. 얼굴에서 뽑은 특징만 이 기기의 보호된 곳에 둡니다. 켜거나 다시 시동한 뒤, 48시간 동안 암호를 쓰지 않았을 때, 다섯 번 실패한 뒤에는 암호를 입력해야 합니다. 일반 카메라는 사진에 속을 수 있어 얼굴 인식은 암호보다 안전하지 않습니다.
face-not-enrolled = 얼굴을 등록하지 않았습니다
face-not-enrolled-description = 얼굴을 등록하면 카메라를 바라보는 것으로 화면 잠금을 풀 수 있습니다.
face-enroll = 얼굴 등록…
face-base = 기본 모습
face-extra = 추가 모습 { $index }
face-date = { $month }월 { $day }일
face-remove-appearance = { $name } 지우기
face-add = 다른 모습 추가
face-add-remaining = { $count }개 더 둘 수 있음
face-add-full = 추가 모습은 3개까지 둘 수 있습니다
face-use-for = 얼굴 인식 사용:
face-use-unlock = 화면 잠금 해제
face-use-sudo = 터미널의 sudo
face-use-sudo-description = 터미널에서 sudo를 쓸 때 암호 대신 얼굴을 봅니다
face-use-admin = 관리자 인증
face-use-admin-description = 시스템 설정의 관리 작업, 앱 설치. 켜면 모든 관리자 작업을 얼굴로 허락합니다
face-test-row = 얼굴 인식 시험
face-test-row-description = 등록한 얼굴로 한 번 풀어 보고 결과를 봅니다
face-test-button = 시험…
face-data-row = 얼굴 정보
face-data-row-description = 기본 모습과 추가 모습을 모두 지웁니다
face-delete-all = 모두 지우기…

# 쓸 수 없을 때와 시험용 백엔드
face-unavailable-title = 얼굴 인식을 쓸 수 없습니다
face-unavailable-service = 얼굴 확인 서비스에 연결하지 못했습니다.
face-unavailable-camera = 이 기기에서 얼굴 인식에 쓸 카메라를 찾지 못했습니다.
face-unavailable-engine = 얼굴 인식 엔진이 설치되어 있지 않습니다.
face-unavailable-engine-error = 얼굴 인식 엔진이 카메라를 확인하지 못했습니다. 잠시 뒤 다시 열어 보세요.
face-unavailable-other = 얼굴 확인 서비스가 지금은 쓸 수 없다고 알렸습니다.
face-fake-title = 시험용 얼굴 인식
face-fake-description = 가상 머신의 시험용 백엔드입니다. 카메라를 켜지 않고 정해 둔 결과를 돌려줍니다.
face-error = 얼굴 인식 설정을 바꾸지 못했습니다: { $error }

# 시트의 공통 글
face-cancel = 취소
face-continue = 계속
face-start = 시작
face-done = 완료
face-password = 암호
face-password-needed = 계속하려면 로그인 암호를 입력하십시오.
face-password-wrong = 암호가 맞지 않습니다.
face-error-busy = 다른 곳에서 카메라를 쓰고 있습니다. 잠시 뒤에 다시 해 보십시오.
face-camera-on = 카메라 켜짐 · 프레임은 저장하지 않습니다

# 지우기
face-delete-title = 얼굴 정보를 모두 지울까요?
face-delete-all-description = 기본 모습과 추가 모습 { $count }개를 지웁니다.
face-delete-base-description = 기본 모습을 지웁니다.
face-delete-one-title = 이 모습을 지울까요?
face-delete-one-description = { $name }의 얼굴 정보를 지웁니다.
face-delete-confirm = 지우기
face-deleted = 얼굴 정보를 지웠습니다

# 얼굴 등록
face-enroll-title = 얼굴 인식 설정
face-enroll-alt-title = 다른 모습 추가 ({ $slot }/3)
face-enroll-intro = 카메라를 바라보는 것으로 화면 잠금을 풀 수 있게 얼굴을 등록합니다.
face-enroll-alt-intro = 안경, 모자, 화장처럼 모습이 많이 달라질 때도 알아보도록 다른 모습을 더합니다. 추가 모습은 3개까지 둘 수 있습니다.
face-enroll-step1 = 얼굴을 원 안에 맞추고 정면을 바라봅니다
face-enroll-step2 = 고개를 천천히 돌려 원을 한 바퀴 채웁니다
face-enroll-step3 = 한 번 더 돌리면 끝납니다
face-enroll-privacy = 등록하는 동안 카메라가 켜집니다. 얼굴 사진은 저장하지 않습니다.
face-ring = 고개 돌리기 진행
face-hint-start = 얼굴을 원 안에 맞추세요
face-hint-ok = 좋습니다. 그대로 계세요
face-hint-ok-sub = 얼굴을 원 안에 맞췄습니다
face-hint-no-face = 얼굴이 보이지 않습니다
face-hint-no-face-sub = 카메라 앞에서 얼굴을 원 안에 맞추세요
face-hint-closer = 조금 더 가까이 오세요
face-hint-closer-sub = 얼굴이 원 안을 채우게 합니다
face-hint-farther = 조금 뒤로 물러나세요
face-hint-farther-sub = 얼굴 전체가 원 안에 들어오게 합니다
face-hint-dark = 얼굴이 너무 어둡습니다
face-hint-dark-sub = 밝은 곳으로 옮기거나 조명을 켜세요
face-hint-multiple = 한 사람만 보이게 하세요
face-hint-multiple-sub = 다른 사람이 카메라에 잡히지 않게 해 주세요
face-front = 정면을 바라보세요
face-front-sub = 카메라를 똑바로 봅니다
face-turn = 고개를 천천히 돌려 원을 채우세요
face-turn-again = 한 번 더 고개를 천천히 돌리세요
face-turn-now = 지금은 { $direction } · 초록 점을 따라갑니다
face-direction-left = 왼쪽으로
face-direction-up = 위로
face-direction-right = 오른쪽으로
face-direction-down = 아래로
face-first-done = 첫 번째 스캔을 마쳤습니다
face-first-done-sub = 이제 한 번 더 고개를 천천히 돌립니다
face-enroll-done-title = 얼굴 인식이 설정되었습니다
face-enroll-done = 화면 잠금을 풀 때 카메라를 바라보면 됩니다. 모습이 많이 달라질 때를 위해 사용자 및 그룹에서 다른 모습을 3개까지 더할 수 있습니다.
face-enroll-alt-done-title = 다른 모습을 추가했습니다
face-enroll-alt-done = 이제 이 모습으로도 잠금을 풀 수 있습니다. 추가 모습은 사용자 및 그룹에서 지울 수 있습니다.
face-enroll-failed-title = 얼굴을 등록하지 못했습니다
face-enroll-failed = 밝은 곳에서 카메라를 바라보며 다시 해 보십시오.

# 시험
face-test-title = 얼굴 인식 시험
face-test-look = 카메라를 바라보세요
face-test-comparing = 등록한 모습과 견주는 중입니다
face-test-match = 인식했습니다
face-test-match-base = 기본 모습과 맞았습니다 · { $seconds }초
# 조사: 2(이)는 받침이 없어 '와', 1(일)·3(삼)은 받침이 있어 '과'
face-test-match-extra =
    추가 모습 { $index }{ $index ->
        [2] 와
       *[other] 과
    } 맞았습니다 · { $seconds }초
face-test-no-match = 인식하지 못했습니다
face-test-no-match-detail = 밝은 곳에서 다시 해 보거나, 사용자 및 그룹에서 다른 모습을 추가하세요
face-test-dark = 얼굴이 너무 어둡습니다
face-test-retry = 다시 시험
