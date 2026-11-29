// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 얼굴로 풀지 않고 암호를 받아야 하는 때 (Apple의 규칙을 따른다, ADR-016):
//! - 부팅 뒤 이 사용자가 암호로 한 번 인증하기 전
//! - 마지막 암호 인증에서 48시간이 지난 뒤 (잠자기 시간도 센다: CLOCK_BOOTTIME)
//! - 얼굴 확인에 다섯 번 실패한 뒤
//!
//! 서비스가 처음 뜰 때(부팅) 모든 사용자는 암호가 필요하다. 셸은 로그인(첫 로그인은 늘 암호다) 뒤 `NotePassword`를
//! 부르고, 잠금 화면은 암호로 푼 뒤 부른다.

use std::time::Duration;

pub const PASSWORD_INTERVAL: Duration = Duration::from_secs(48 * 3600);
pub const MAX_FAILURES: u32 = 5;

/// 부팅 뒤 지난 시간 (잠자기 포함)
pub fn boottime() -> Duration {
    let mut spec = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // 안전: spec은 이 함수 안에서 산다
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut spec) };
    Duration::new(spec.tv_sec as u64, spec.tv_nsec as u32)
}

#[derive(Debug, Default)]
pub struct Rules {
    /// 마지막 암호 인증 (boottime)
    password_at: Option<Duration>,
    failures: u32,
}

impl Rules {
    pub fn password_used(&mut self) {
        self.password_used_at(boottime());
    }

    fn password_used_at(&mut self, now: Duration) {
        self.password_at = Some(now);
        self.failures = 0;
    }

    pub fn succeeded(&mut self) {
        self.failures = 0;
    }

    pub fn failed(&mut self) {
        self.failures = self.failures.saturating_add(1);
    }

    /// 암호가 필요하면 그 까닭: "boot", "timeout", "failures"
    pub fn password_required(&self) -> Option<&'static str> {
        self.password_required_at(boottime())
    }

    fn password_required_at(&self, now: Duration) -> Option<&'static str> {
        match self.password_at {
            None => return Some("boot"),
            Some(at) if now.saturating_sub(at) >= PASSWORD_INTERVAL => return Some("timeout"),
            Some(_) => {}
        }
        (self.failures >= MAX_FAILURES).then_some("failures")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_is_needed_after_boot_after_48_hours_and_after_five_failures() {
        let mut rules = Rules::default();
        let start = Duration::from_secs(1000);
        assert_eq!(rules.password_required_at(start), Some("boot"));
        rules.password_used_at(start);
        assert_eq!(rules.password_required_at(start), None);
        assert_eq!(
            rules.password_required_at(start + PASSWORD_INTERVAL - Duration::from_secs(1)),
            None
        );
        assert_eq!(
            rules.password_required_at(start + PASSWORD_INTERVAL),
            Some("timeout")
        );
        for _ in 0..4 {
            rules.failed();
        }
        assert_eq!(rules.password_required_at(start), None);
        rules.failed();
        assert_eq!(rules.password_required_at(start), Some("failures"));
        rules.password_used_at(start);
        assert_eq!(
            rules.password_required_at(start),
            None,
            "a password resets the failures"
        );
    }

    #[test]
    fn a_match_resets_the_failures() {
        let mut rules = Rules::default();
        rules.password_used_at(Duration::ZERO);
        for _ in 0..4 {
            rules.failed();
        }
        rules.succeeded();
        rules.failed();
        assert_eq!(rules.password_required_at(Duration::ZERO), None);
    }
}
