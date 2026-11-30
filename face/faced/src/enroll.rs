// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 등록 (카메라 백엔드): 엔진이 낸 프레임으로 등록 시트의 단계와 안내를 정하고, 정면과 고개를 돌린 모습의 특징을
//! 모은다. 단계는 가짜 백엔드(fake.rs)와 같다: 위치 맞추기 → 정면 → 고개 돌리기 → 쉼 → 고개 돌리기 → 끝.
//!
//! 고개 방향은 엔진이 낸 코끝의 자리(camera::FaceBox의 r, s)를 정면 단계에서 잰 값과 견줘 어림한다. 고개를 돌리는
//! 동안 원을 24칸으로 나눠 고개가 가리킨 칸을 채우고, 원의 왼쪽에서 시계 방향으로 끊기지 않고 채운 몫을 진행으로
//! 낸다. 설정의 등록 원이 그렇게 그리고, 진행으로 다음에 돌릴 쪽(왼쪽, 위, 오른쪽, 아래)을 알린다.
//!
//! 모으는 특징은 모두 정면의 특징과 같은 사람이어야 한다(코사인 유사도가 문턱을 넘는다). 중간에 다른 사람이 들어와도
//! 그 사람의 특징은 들어가지 않는다.

use std::time::{Duration, Instant};

use crate::{
    camera::{FaceBox, Frame},
    verify::{self, DARK_PERCENT},
};

/// 원을 나눈 칸
pub const SECTORS: usize = 24;
/// 정면에서 모으는 특징 (1단계 시험 도구와 같다)
const FRONT_SAMPLES: usize = 5;
/// 고개를 돌리는 동안 새로 채운 칸이 이만큼 쌓일 때마다 특징을 하나 모은다
const TURN_SAMPLE_EVERY: usize = 3;
/// 얼굴 너비(얼굴 찾기에 넣은 프레임의 너비에 대한 몫)가 이보다 작으면 "조금 더 가까이", 크면 "조금 더 멀리"
const CLOSER_BELOW: f64 = 0.18;
const FARTHER_ABOVE: f64 = 0.65;
/// 얼굴이 이만큼 좋은 자리에 있으면 정면 단계로 넘어간다
const POSITION_HOLD: Duration = Duration::from_millis(600);
/// 정면 단계의 가장 짧은 시간 (화면이 "정면을 보세요"를 보일 틈)
const FRONT_MIN: Duration = Duration::from_millis(1200);
/// 위치 맞추기나 정면 모으기가 이만큼 걸리면 그만둔다
const STEP_LIMIT: Duration = Duration::from_secs(60);
/// 고개 돌리기: 이만큼 지나면 원의 반만 채워도 넘어간다(고개를 크게 돌리기 어려운 사람). 상한을 넘으면 그만둔다
const TURN_RELAX: Duration = Duration::from_secs(30);
const TURN_LIMIT: Duration = Duration::from_secs(90);
/// 첫 번째 스캔 뒤 계속을 기다리는 상한 (가짜 백엔드와 같다)
const PAUSE_LIMIT: Duration = Duration::from_secs(120);
/// 칸을 채우려면 고개가 원의 반지름(아래 두 값)의 이만큼은 돌아야 한다
const TURN_MAGNITUDE: f64 = 0.45;
/// 설정의 등록 원과 가짜 백엔드가 쓰는 고개 방향의 크기 (도)
const YAW_RANGE: f64 = 25.0;
const PITCH_RANGE: f64 = 15.0;
/// 코끝이 눈과 입의 면 앞으로 나온 깊이: 두 눈 사이에 대한 몫과 눈에서 입까지에 대한 몫. 사람 얼굴의 평균에 가까운
/// 값으로 고개 각도를 어림한다(정확할 필요는 없다: 원의 칸을 고르고 그림을 움직이는 데만 쓴다)
const NOSE_DEPTH_ACROSS: f64 = 0.45;
const NOSE_DEPTH_DOWN: f64 = 0.41;
/// 고개를 숙일 때의 값. 카메라가 화면 위에 있어 숙이면 얼굴이 카메라에서 멀어지고 코끝이 덜 움직인다(TB375FC에서
/// 2026-11-30: 고개를 들면 s가 정면보다 0.13 줄었고, 숙이면 0.05 늘었다). 그래서 숙이는 쪽을 더 크게 본다. 이 값이
/// 없을 때는 원의 아래쪽 칸이 거의 차지 않아 두 바퀴 모두 30초 뒤에야 넘어갔다
const NOSE_DEPTH_LOOKING_DOWN: f64 = 0.18;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Position,
    Front,
    Turn1,
    Pause,
    Turn2,
    Done,
    Failed,
}

impl Step {
    /// EnrollStatus의 step
    pub fn name(self) -> &'static str {
        match self {
            Self::Position => "position",
            Self::Front => "front",
            Self::Turn1 => "turn1",
            Self::Pause => "pause",
            Self::Turn2 => "turn2",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

/// 등록 시트에 보낼 상태 (EnrollStatus)
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub step: Step,
    pub progress: f64,
    pub hint: &'static str,
    pub yaw: f64,
    pub pitch: f64,
}

pub struct Enroll {
    threshold: f64,
    mirror: bool,
    step: Step,
    since: Instant,
    good_since: Option<Instant>,
    /// 정면의 특징 (길이 1)과 코끝의 자리
    front: Vec<Vec<f32>>,
    poses: Vec<(f64, f64)>,
    usable: u32,
    /// 정면에서 잰 코끝의 자리 (r, s)
    neutral: (f64, f64),
    /// 정면 특징의 평균 (길이 1). 다른 특징이 같은 사람인지 이것과 견준다
    reference: Vec<f32>,
    covered: [bool; SECTORS],
    last: Option<usize>,
    since_sample: usize,
    turns: Vec<Vec<f32>>,
}

impl Enroll {
    pub fn new(threshold: f64, mirror: bool, now: Instant) -> Self {
        Self {
            threshold,
            mirror,
            step: Step::Position,
            since: now,
            good_since: None,
            front: Vec::new(),
            poses: Vec::new(),
            usable: 0,
            neutral: (0.0, 0.0),
            reference: Vec::new(),
            covered: [false; SECTORS],
            last: None,
            since_sample: 0,
            turns: Vec::new(),
        }
    }

    pub fn step(&self) -> Step {
        self.step
    }

    /// 모은 특징 (정면, 고개를 돌린 모습. 길이 1)
    pub fn features(&self) -> Vec<Vec<f32>> {
        self.front.iter().chain(&self.turns).cloned().collect()
    }

    /// 고개를 돌리며 모은 특징의 수
    pub fn turn_samples(&self) -> usize {
        self.turns.len()
    }

    /// 이 바퀴에서 채운 칸의 수
    pub fn covered(&self) -> usize {
        self.covered.iter().filter(|covered| **covered).count()
    }

    fn enter(&mut self, step: Step, now: Instant) {
        self.step = step;
        self.since = now;
        self.covered = [false; SECTORS];
        self.last = None;
        self.since_sample = 0;
    }

    fn status(&self, hint: &'static str, (yaw, pitch): (f64, f64)) -> Status {
        let progress = match self.step {
            Step::Turn1 | Step::Turn2 => self.progress(),
            Step::Pause | Step::Done => 1.0,
            _ => 0.0,
        };
        Status {
            step: self.step,
            progress,
            hint,
            yaw,
            pitch,
        }
    }

    /// 원의 왼쪽(0번 칸)에서 시계 방향으로 끊기지 않고 채운 몫
    fn progress(&self) -> f64 {
        let leading = self.covered.iter().take_while(|covered| **covered).count();
        leading as f64 / SECTORS as f64
    }

    /// 프레임 하나를 보고 시트에 보낼 상태를 낸다
    pub fn frame(&mut self, frame: &Frame, now: Instant) -> Status {
        match self.step {
            Step::Position => {
                let hint = position_hint(frame);
                if hint == "ok" {
                    let since = *self.good_since.get_or_insert(now);
                    if now.duration_since(since) >= POSITION_HOLD {
                        self.enter(Step::Front, now);
                    }
                } else {
                    self.good_since = None;
                }
                Status {
                    step: Step::Position,
                    progress: 0.0,
                    hint,
                    yaw: 0.0,
                    pitch: 0.0,
                }
            }
            Step::Front => {
                self.front_frame(frame, now);
                self.status("ok", (0.0, 0.0))
            }
            Step::Turn1 | Step::Turn2 => {
                let pose = self.turn_frame(frame);
                let complete = self.progress() >= 1.0
                    || (now.duration_since(self.since) >= TURN_RELAX
                        && self.covered.iter().filter(|covered| **covered).count() * 2 >= SECTORS);
                if complete {
                    let next = if self.step == Step::Turn1 {
                        Step::Pause
                    } else {
                        Step::Done
                    };
                    self.enter(next, now);
                }
                self.status("ok", pose)
            }
            Step::Pause | Step::Done | Step::Failed => self.status("ok", (0.0, 0.0)),
        }
    }

    /// 쉼 뒤 두 번째 고개 돌리기를 시작한다 (ContinueEnroll)
    pub fn resume(&mut self, now: Instant) {
        if self.step == Step::Pause {
            self.enter(Step::Turn2, now);
        }
    }

    /// 시간 제한을 본다 (프레임이 오지 않을 때도 부른다). 넘었으면 그만두고 그 상태를 낸다
    pub fn tick(&mut self, now: Instant) -> Option<Status> {
        let limit = match self.step {
            Step::Position | Step::Front => STEP_LIMIT,
            Step::Turn1 | Step::Turn2 => TURN_LIMIT,
            Step::Pause => PAUSE_LIMIT,
            Step::Done | Step::Failed => return None,
        };
        if now.duration_since(self.since) < limit {
            return None;
        }
        self.step = Step::Failed;
        Some(self.status("ok", (0.0, 0.0)))
    }

    /// 한 사람의 얼굴이 알맞은 크기로 있고 특징이 있으면 (길이 1인 특징, 얼굴)
    fn usable(frame: &Frame) -> Option<(Vec<f32>, FaceBox)> {
        if frame.faces != 1 || frame.dark > DARK_PERCENT {
            return None;
        }
        let face = frame.face?;
        if !(CLOSER_BELOW..=FARTHER_ABOVE).contains(&face.w) {
            return None;
        }
        let feature = verify::normalized(frame.feature.as_deref()?)?;
        Some((feature, face))
    }

    fn front_frame(&mut self, frame: &Frame, now: Instant) {
        if let Some((feature, face)) = Self::usable(frame) {
            self.usable += 1;
            // 거의 같은 프레임만 모이지 않게 두 장에 한 장을 쓴다
            if self.usable % 2 == 1 && self.front.len() < FRONT_SAMPLES {
                if self
                    .front
                    .first()
                    .is_some_and(|first| verify::cosine(first, &feature) < self.threshold)
                {
                    // 다른 사람이 들어왔거나 잘못 잡았다: 정면을 처음부터 다시 모은다
                    self.front.clear();
                    self.poses.clear();
                }
                self.front.push(feature);
                self.poses.push((face.r, face.s));
            }
        }
        if self.front.len() >= FRONT_SAMPLES && now.duration_since(self.since) >= FRONT_MIN {
            let count = self.poses.len() as f64;
            self.neutral = (
                self.poses.iter().map(|pose| pose.0).sum::<f64>() / count,
                self.poses.iter().map(|pose| pose.1).sum::<f64>() / count,
            );
            let mut sum = vec![0.0f32; verify::FEATURE_DIM];
            for feature in &self.front {
                for (total, value) in sum.iter_mut().zip(feature) {
                    *total += value;
                }
            }
            self.reference = verify::normalized(&sum).unwrap_or_else(|| self.front[0].clone());
            self.enter(Step::Turn1, now);
        }
    }

    /// 고개 방향(도): yaw는 사람의 오른쪽, pitch는 위가 양수다(가짜 백엔드, 설정의 등록 원과 같다)
    fn pose(&self, face: &FaceBox) -> (f64, f64) {
        let across = face.r - self.neutral.0;
        let down = face.s - self.neutral.1;
        // 거울이 아닌 카메라에서는 사람이 자기 왼쪽으로 고개를 돌리면 코끝이 프레임의 오른쪽(r이 커지는 쪽)으로 간다
        let sign = if self.mirror { 1.0 } else { -1.0 };
        let yaw = sign * (across / NOSE_DEPTH_ACROSS).atan().to_degrees();
        // 고개를 들면 코끝이 눈 쪽으로 올라온다(s가 작아진다)
        let depth = if down > 0.0 {
            NOSE_DEPTH_LOOKING_DOWN
        } else {
            NOSE_DEPTH_DOWN
        };
        let pitch = (-down / depth).atan().to_degrees();
        (yaw, pitch)
    }

    fn turn_frame(&mut self, frame: &Frame) -> (f64, f64) {
        if frame.faces != 1 || frame.dark > DARK_PERCENT {
            return (0.0, 0.0);
        }
        let Some(face) = frame.face else {
            return (0.0, 0.0);
        };
        let pose = self.pose(&face);
        let magnitude = ((pose.0 / YAW_RANGE).powi(2) + (pose.1 / PITCH_RANGE).powi(2)).sqrt();
        if magnitude < TURN_MAGNITUDE {
            // 정면으로 돌아왔다: 다음 칸을 앞 칸과 잇지 않는다
            self.last = None;
            return pose;
        }
        let newly = self.cover(sector_of(pose));
        self.since_sample += newly;
        if self.since_sample >= TURN_SAMPLE_EVERY
            && let Some((feature, _)) = Self::usable(frame)
            && verify::cosine(&self.reference, &feature) >= self.threshold
        {
            self.turns.push(feature);
            self.since_sample = 0;
        }
        pose
    }

    /// 칸을 채운다. 앞 프레임의 칸에서 셋 칸 안이면 그 사이도 가까운 쪽으로 채운다(빠르게 돌려도 칸이 빠지지 않게).
    /// 새로 채운 칸의 수를 낸다
    fn cover(&mut self, sector: usize) -> usize {
        let mut path = vec![sector];
        if let Some(last) = self.last {
            let forward = (sector + SECTORS - last) % SECTORS;
            let backward = (last + SECTORS - sector) % SECTORS;
            if forward <= 3 {
                path.extend((1..forward).map(|k| (last + k) % SECTORS));
            } else if backward <= 3 {
                path.extend((1..backward).map(|k| (last + SECTORS - k) % SECTORS));
            }
        }
        self.last = Some(sector);
        let mut newly = 0;
        for index in path {
            if !self.covered[index] {
                self.covered[index] = true;
                newly += 1;
            }
        }
        newly
    }
}

/// 위치 맞추기의 안내
fn position_hint(frame: &Frame) -> &'static str {
    if frame.dark > DARK_PERCENT {
        return "dark";
    }
    match frame.faces {
        0 => return "no-face",
        1 => {}
        _ => return "multiple",
    }
    let Some(face) = frame.face else {
        return "no-face";
    };
    if face.w < CLOSER_BELOW {
        "closer"
    } else if face.w > FARTHER_ABOVE {
        "farther"
    } else if frame.feature.is_none() {
        "closer"
    } else {
        "ok"
    }
}

/// 고개 방향이 가리키는 칸. 가짜 백엔드의 원과 같은 자리다: yaw = 25 sin a, pitch = 15 cos a이고, 0번 칸은 원의
/// 왼쪽(a = 270도)에서 시작해 시계 방향(위, 오른쪽, 아래)으로 센다
fn sector_of((yaw, pitch): (f64, f64)) -> usize {
    let angle = (yaw / YAW_RANGE).atan2(pitch / PITCH_RANGE).to_degrees();
    let progress = (angle - 270.0).rem_euclid(360.0) / 360.0;
    ((progress * SECTORS as f64) as usize).min(SECTORS - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake;

    const THRESHOLD: f64 = 0.5;

    fn feature(seed: u32) -> Vec<f32> {
        (0..verify::FEATURE_DIM as u32)
            .map(|i| ((i * 7 + seed * 13) % 17) as f32 - 8.0)
            .collect()
    }

    fn frame(face: Option<FaceBox>, feature: Option<Vec<f32>>) -> Frame {
        Frame {
            faces: u32::from(face.is_some()),
            face,
            feature,
            luma: 100.0,
            ..Frame::default()
        }
    }

    fn face(w: f64, r: f64, s: f64) -> FaceBox {
        FaceBox {
            x: 0.5,
            y: 0.5,
            w,
            h: w * 1.3,
            px: w * 640.0,
            score: 0.93,
            r,
            s,
        }
    }

    /// 사람의 고개 방향(도)에서 코끝의 자리로 (거울이 아닌 카메라, 정면 r 0, s 0.55)
    fn face_turned(yaw: f64, pitch: f64) -> FaceBox {
        let r = -(yaw.to_radians().tan()) * NOSE_DEPTH_ACROSS;
        let depth = if pitch < 0.0 {
            NOSE_DEPTH_LOOKING_DOWN
        } else {
            NOSE_DEPTH_DOWN
        };
        let s = 0.55 - pitch.to_radians().tan() * depth;
        face(0.35, r, s)
    }

    #[test]
    fn sectors_follow_the_circle_of_the_fake_backend() {
        for step in 0..SECTORS {
            let progress = (step as f64 + 0.5) / SECTORS as f64;
            assert_eq!(sector_of(fake::turn_pose(progress)), step, "{progress}");
        }
    }

    #[test]
    fn hints_tell_where_the_face_is() {
        assert_eq!(position_hint(&frame(None, None)), "no-face");
        assert_eq!(
            position_hint(&frame(Some(face(0.1, 0.0, 0.55)), Some(feature(1)))),
            "closer"
        );
        assert_eq!(
            position_hint(&frame(Some(face(0.8, 0.0, 0.55)), Some(feature(1)))),
            "farther"
        );
        let mut two = frame(Some(face(0.3, 0.0, 0.55)), Some(feature(1)));
        two.faces = 2;
        assert_eq!(position_hint(&two), "multiple");
        let mut dark = frame(Some(face(0.3, 0.0, 0.55)), Some(feature(1)));
        dark.dark = 90.0;
        assert_eq!(position_hint(&dark), "dark");
        assert_eq!(
            position_hint(&frame(Some(face(0.3, 0.0, 0.55)), Some(feature(1)))),
            "ok"
        );
    }

    /// 사람이 고개를 원으로 한 바퀴 돌린다 (가짜 백엔드의 원)
    fn turn_around(enroll: &mut Enroll, now: &mut Instant, mirror: bool) -> Status {
        let mut last = None;
        for i in 0..=120 {
            let (yaw, pitch) = fake::turn_pose(f64::from(i) / 120.0);
            let yaw = if mirror { -yaw } else { yaw };
            *now += Duration::from_millis(40);
            let status = enroll.frame(
                &frame(Some(face_turned(yaw, pitch)), Some(feature(1))),
                *now,
            );
            last = Some(status);
            if enroll.step() != Step::Turn1 && enroll.step() != Step::Turn2 {
                break;
            }
        }
        last.unwrap()
    }

    #[test]
    fn a_whole_enrollment_goes_through_every_step() {
        let mut now = Instant::now();
        let mut enroll = Enroll::new(THRESHOLD, false, now);
        // 멀리 있다가 다가온다
        let status = enroll.frame(&frame(Some(face(0.1, 0.0, 0.55)), Some(feature(1))), now);
        assert_eq!((status.step, status.hint), (Step::Position, "closer"));
        for _ in 0..20 {
            now += Duration::from_millis(40);
            enroll.frame(&frame(Some(face(0.35, 0.0, 0.55)), Some(feature(1))), now);
        }
        assert_eq!(enroll.step(), Step::Front);
        for _ in 0..40 {
            now += Duration::from_millis(40);
            enroll.frame(&frame(Some(face(0.35, 0.0, 0.55)), Some(feature(1))), now);
        }
        assert_eq!(enroll.step(), Step::Turn1);

        // 고개를 반쯤 돌리면 진행이 반쯤이고, 그 방향이 상태에 나온다
        now += Duration::from_millis(40);
        let status = enroll.frame(&frame(Some(face_turned(-20.0, 0.0)), Some(feature(1))), now);
        assert!(status.yaw < -15.0, "{status:?}");

        let status = turn_around(&mut enroll, &mut now, false);
        assert_eq!(status.step, Step::Pause);
        assert_eq!(status.progress, 1.0);
        assert!(enroll.turn_samples() >= 4, "{}", enroll.turn_samples());

        enroll.resume(now);
        assert_eq!(enroll.step(), Step::Turn2);
        let status = turn_around(&mut enroll, &mut now, false);
        assert_eq!(status.step, Step::Done);
        assert!(enroll.features().len() >= FRONT_SAMPLES + 8);
    }

    #[test]
    fn a_mirrored_camera_turns_the_yaw_around() {
        let now = Instant::now();
        let mut plain = Enroll::new(THRESHOLD, false, now);
        let mut mirrored = Enroll::new(THRESHOLD, true, now);
        plain.neutral = (0.0, 0.55);
        mirrored.neutral = (0.0, 0.55);
        let turned = face_turned(-20.0, 0.0);
        assert!(plain.pose(&turned).0 < -15.0);
        assert!(mirrored.pose(&turned).0 > 15.0);
        // 돌린 방향의 칸만 채운다
        plain.cover(sector_of(plain.pose(&turned)));
        mirrored.cover(sector_of(mirrored.pose(&turned)));
        assert_eq!(plain.progress(), 1.0 / SECTORS as f64);
        assert_eq!(mirrored.progress(), 0.0);
    }

    #[test]
    fn someone_else_does_not_get_into_the_samples() {
        let mut now = Instant::now();
        let mut enroll = Enroll::new(0.99, false, now);
        for _ in 0..20 {
            now += Duration::from_millis(40);
            enroll.frame(&frame(Some(face(0.35, 0.0, 0.55)), Some(feature(1))), now);
        }
        for _ in 0..40 {
            now += Duration::from_millis(40);
            enroll.frame(&frame(Some(face(0.35, 0.0, 0.55)), Some(feature(1))), now);
        }
        assert_eq!(enroll.step(), Step::Turn1);
        // 다른 얼굴로 한 바퀴: 칸은 채워지지만 특징은 모이지 않는다
        for i in 0..=120 {
            let (yaw, pitch) = fake::turn_pose(f64::from(i) / 120.0);
            now += Duration::from_millis(40);
            enroll.frame(&frame(Some(face_turned(yaw, pitch)), Some(feature(2))), now);
        }
        assert_eq!(enroll.step(), Step::Pause);
        assert_eq!(enroll.turn_samples(), 0);
    }

    #[test]
    fn looking_down_a_little_reaches_the_bottom_of_the_circle() {
        // TB375FC 2026-11-30: 정면 s 0.556, 고개를 숙였을 때 s 0.60 (0.05 늘었다)
        let mut enroll = Enroll::new(THRESHOLD, false, Instant::now());
        enroll.neutral = (0.0, 0.556);
        let (yaw, pitch) = enroll.pose(&face(0.35, 0.0, 0.606));
        assert!(yaw.abs() < 1.0 && pitch < -12.0, "{yaw} {pitch}");
        let bottom = sector_of((yaw, pitch));
        assert!((17..=19).contains(&bottom), "{bottom}");
        // 들 때는 전처럼 본다 (s 0.42 → 위로 18도)
        let (_, up) = enroll.pose(&face(0.35, 0.0, 0.42));
        assert!((17.0..19.5).contains(&up), "{up}");
    }

    #[test]
    fn steps_give_up_after_their_limits() {
        let now = Instant::now();
        let mut enroll = Enroll::new(THRESHOLD, false, now);
        assert_eq!(enroll.tick(now + Duration::from_secs(1)), None);
        let status = enroll.tick(now + STEP_LIMIT).unwrap();
        assert_eq!(status.step, Step::Failed);
    }
}
