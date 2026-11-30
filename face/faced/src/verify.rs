// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 확인 (카메라 백엔드): 프레임마다 얼굴의 특징을 등록한 모습들의 특징과 견준다. SFace 특징의 코사인 유사도가 문턱을
//! 넘는 프레임이 두 번 나오면 맞다고 한다(한 프레임의 우연을 줄인다). 시간이 다 되면 맞지 않음, 프레임이 거의 다
//! 어두웠으면 어두움이다.

use crate::camera::Frame;

/// SFace 특징의 길이
pub const FEATURE_DIM: usize = 128;
/// 같은 사람으로 보는 코사인 유사도. OpenCV 예제(samples/dnn/face_detect.cpp)의 SFace 기준이다. 이 카메라로 다시 정할
/// 값이라 /etc/buntos/face.toml의 threshold로 바꿀 수 있다 (ADR-016)
pub const THRESHOLD: f64 = 0.363;
/// 맞다고 하기까지 문턱을 넘어야 하는 프레임 수
pub const MATCH_FRAMES: u32 = 2;
/// 가장 어두운 1/8에 든 화소가 이보다 많으면 어두운 프레임으로 보고 견주지 않는다 (Howdy의 기본값)
pub const DARK_PERCENT: f64 = 60.0;

/// 길이를 1로 맞춘 특징. 길이가 맞지 않거나 0이면 None
pub fn normalized(feature: &[f32]) -> Option<Vec<f32>> {
    if feature.len() != FEATURE_DIM {
        return None;
    }
    let norm = feature
        .iter()
        .map(|value| f64::from(*value).powi(2))
        .sum::<f64>()
        .sqrt();
    (norm > 1e-6).then(|| {
        feature
            .iter()
            .map(|value| (f64::from(*value) / norm) as f32)
            .collect()
    })
}

/// 길이가 1인 두 특징의 코사인 유사도
pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| f64::from(*x) * f64::from(*y))
        .sum()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 맞은 모습의 ID
    Match(String),
    NoMatch,
    Dark,
}

pub struct Verify {
    /// (모습의 ID, 길이를 1로 맞춘 특징)
    templates: Vec<(String, Vec<f32>)>,
    threshold: f64,
    hits: u32,
    best: f64,
    pub frames: u32,
    pub dark: u32,
    /// 특징을 뽑을 만한 얼굴이 있던 프레임
    pub with_face: u32,
}

impl Verify {
    /// `appearances`: 모습마다 (ID, 특징들)
    pub fn new(appearances: &[(String, Vec<Vec<f32>>)], threshold: f64) -> Self {
        let templates = appearances
            .iter()
            .flat_map(|(id, features)| {
                features
                    .iter()
                    .filter_map(|feature| normalized(feature).map(|unit| (id.clone(), unit)))
            })
            .collect();
        Self {
            templates,
            threshold,
            hits: 0,
            best: -1.0,
            frames: 0,
            dark: 0,
            with_face: 0,
        }
    }

    /// 견줄 특징이 없다 (가짜 백엔드로 등록했거나 특징 파일이 없다)
    pub fn is_empty(&self) -> bool {
        self.templates.is_empty()
    }

    /// 지금까지 가장 높은 코사인 유사도 (얼굴이 없었으면 -1)
    pub fn best(&self) -> f64 {
        self.best
    }

    /// 프레임 하나를 본다. 맞으면 Some(Match)
    pub fn frame(&mut self, frame: &Frame) -> Option<Outcome> {
        self.frames += 1;
        if frame.dark > DARK_PERCENT {
            self.dark += 1;
            return None;
        }
        let feature = frame.feature.as_deref().and_then(normalized)?;
        self.with_face += 1;
        let (id, best) = self
            .templates
            .iter()
            .map(|(id, template)| (id, cosine(&feature, template)))
            .max_by(|a, b| a.1.total_cmp(&b.1))?;
        self.best = self.best.max(best);
        if best >= self.threshold {
            self.hits += 1;
            if self.hits >= MATCH_FRAMES {
                return Some(Outcome::Match(id.clone()));
            }
        }
        None
    }

    /// 시간이 다 됐을 때의 결과. 얼굴을 못 찾았고 프레임의 반 넘게 어두웠으면 어두움이다
    pub fn end(&self) -> Outcome {
        if self.with_face == 0 && self.frames > 0 && self.dark * 2 >= self.frames {
            Outcome::Dark
        } else {
            Outcome::NoMatch
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feature(seed: u32) -> Vec<f32> {
        (0..FEATURE_DIM as u32)
            .map(|i| ((i * 7 + seed * 13) % 17) as f32 - 8.0)
            .collect()
    }

    fn frame(feature: Option<Vec<f32>>, dark: f64) -> Frame {
        Frame {
            dark,
            faces: u32::from(feature.is_some()),
            feature,
            ..Frame::default()
        }
    }

    #[test]
    fn two_frames_over_the_threshold_match() {
        let mut verify = Verify::new(&[("base".into(), vec![feature(1)])], THRESHOLD);
        assert_eq!(verify.frame(&frame(Some(feature(1)), 0.0)), None);
        assert_eq!(
            verify.frame(&frame(Some(feature(1)), 0.0)),
            Some(Outcome::Match("base".into()))
        );
        assert!(verify.best() > 0.999);
    }

    #[test]
    fn another_face_does_not_match_and_dark_frames_are_skipped() {
        let mut verify = Verify::new(&[("base".into(), vec![feature(1)])], 0.99);
        for _ in 0..5 {
            assert_eq!(verify.frame(&frame(Some(feature(2)), 0.0)), None);
        }
        assert_eq!(verify.end(), Outcome::NoMatch);

        let mut verify = Verify::new(&[("base".into(), vec![feature(1)])], THRESHOLD);
        for _ in 0..5 {
            assert_eq!(verify.frame(&frame(Some(feature(1)), 80.0)), None);
        }
        assert_eq!(verify.with_face, 0);
        assert_eq!(verify.end(), Outcome::Dark);
    }

    #[test]
    fn the_matching_appearance_is_named() {
        let mut verify = Verify::new(
            &[
                ("base".into(), vec![feature(1)]),
                ("extra-1".into(), vec![feature(3)]),
            ],
            0.99,
        );
        verify.frame(&frame(Some(feature(3)), 0.0));
        assert_eq!(
            verify.frame(&frame(Some(feature(3)), 0.0)),
            Some(Outcome::Match("extra-1".into()))
        );
    }

    #[test]
    fn features_of_the_wrong_length_are_ignored() {
        assert_eq!(normalized(&[1.0, 2.0]), None);
        assert_eq!(normalized(&[0.0; FEATURE_DIM]), None);
        assert!(Verify::new(&[("base".into(), vec![vec![1.0]])], THRESHOLD).is_empty());
    }
}
