// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 가짜 백엔드 (VM의 e2e와 화면 개발용). 카메라 없이 정해진 시간표대로 등록과 확인을 흉내 낸다. 가상 기기에서만
//! 켜진다(main.rs). 다음 결과는 `/run/buntos-faced/fake.toml`이 정한다:
//!
//! ```toml
//! verify = "match"   # "match"(기본), "no-match", "dark"
//! enroll = "ok"      # "ok"(기본), "closer", "dark", "multiple": ok가 아니면 위치 맞추기에서 그 안내를 계속 낸다
//! ```

use std::time::Duration;

use serde::Deserialize;

use crate::FAKE_SCRIPT;

/// 시간표의 한 칸
pub const TICK: Duration = Duration::from_millis(100);
/// 위치 맞추기: "조금 더 가까이"를 내는 시간과 "좋습니다"까지의 시간
pub const CLOSER_FOR: Duration = Duration::from_millis(1200);
pub const POSITION_FOR: Duration = Duration::from_millis(2400);
/// 정면을 보는 시간
pub const FRONT_FOR: Duration = Duration::from_millis(1500);
/// 고개를 한 바퀴 돌리는 시간
pub const TURN_FOR: Duration = Duration::from_millis(4500);
/// 확인에 걸리는 시간
pub const VERIFY_FOR: Duration = Duration::from_millis(900);
/// 첫 번째 스캔 뒤 기다리는 상한
pub const PAUSE_LIMIT: Duration = Duration::from_secs(120);
/// 위치 문제를 계속 낼 때의 상한
pub const PROBLEM_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, Default, Deserialize)]
pub struct Script {
    pub verify: Option<String>,
    pub enroll: Option<String>,
}

pub fn script() -> Script {
    std::fs::read_to_string(FAKE_SCRIPT)
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

/// 고개를 돌리는 동안의 고개 방향(도). 원의 왼쪽에서 시작해 시계 방향(왼쪽 → 위 → 오른쪽 → 아래)으로 돈다.
/// yaw는 오른쪽이 양수, pitch는 위가 양수다
pub fn turn_pose(progress: f64) -> (f64, f64) {
    let angle = (270.0 + progress.clamp(0.0, 1.0) * 360.0).to_radians();
    (25.0 * angle.sin(), 15.0 * angle.cos())
}

/// 위치 맞추기 동안의 안내
pub fn position_hint(elapsed: Duration, problem: Option<&str>) -> &'static str {
    match problem {
        Some("closer") => "closer",
        Some("dark") => "dark",
        Some("multiple") => "multiple",
        _ if elapsed < CLOSER_FOR => "closer",
        _ => "ok",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_turn_starts_left_and_goes_up_then_right() {
        let (yaw, pitch) = turn_pose(0.0);
        assert!(yaw < -24.0 && pitch.abs() < 1.0, "{yaw} {pitch}");
        let (yaw, pitch) = turn_pose(0.25);
        assert!(yaw.abs() < 1.0 && pitch > 14.0, "{yaw} {pitch}");
        let (yaw, _) = turn_pose(0.5);
        assert!(yaw > 24.0);
    }

    #[test]
    fn the_position_hint_says_closer_first_then_ok() {
        assert_eq!(position_hint(Duration::ZERO, None), "closer");
        assert_eq!(position_hint(POSITION_FOR, None), "ok");
        assert_eq!(position_hint(POSITION_FOR, Some("dark")), "dark");
    }
}
