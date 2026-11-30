// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 카메라 백엔드의 일 (api.rs가 띄운다): 엔진(camera.rs)을 켜서 등록하고(enroll.rs) 확인한다(verify.rs). 일이 끝나면
//! 결과를 먼저 알리고(잠금 화면이 바로 풀린다), 엔진을 끝내 카메라를 끈 뒤 돌아간다. 그 뒤에 api.rs가 카메라를 놓는다.
//!
//! 일마다 시스템 기록에 한 줄을 남긴다: 결과, 걸린 시간, 프레임 수, 가장 높은 유사도. 고개를 돌리는 동안에는 1초에
//! 한 줄씩 고개 방향과 채운 칸을 남긴다(고개 방향의 어림을 이 카메라에서 맞추려고). 얼굴 특징과 프레임은 남기지 않는다.
//!
//! 등록하는 동안 엔진이 낸 미리 보기(얼굴을 가운데에 둔 작은 RGB)는 등록을 시작한 프로세스에만 EnrollPreview로 보낸다.
//! 카메라가 거울이 아니면 거울처럼 뒤집어 보이게 한다.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use crate::{
    api::{Inner, Reporter},
    camera::{Engine, Frame, Line, Next, Setup},
    enroll::{Enroll, Status, Step},
    rules::Rules,
    verify::{Outcome, Verify},
};

/// 엔진의 줄을 기다리다가 그만둘지 보는 간격
const TICK: Duration = Duration::from_millis(100);
/// 고개를 돌리는 동안 기록을 남기는 간격
const TURN_LOG_EVERY: Duration = Duration::from_secs(1);
/// 확인에 쓰는 가장 긴 시간. 카메라를 켜는 시간(약 0.5초)을 포함한다
const VERIFY_LIMIT: Duration = Duration::from_secs(5);

/// 카메라 백엔드의 일 하나에 필요한 것
pub(crate) struct Job<'a> {
    pub inner: &'a Inner,
    pub reporter: &'a Reporter,
    pub setup: &'a Setup,
    pub camera: &'a str,
    pub uid: u32,
    pub cancel: &'a AtomicBool,
}

impl Job<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn start(&self) -> Option<Engine> {
        match Engine::start(self.setup, self.camera) {
            Ok(engine) => Some(engine),
            Err(err) => {
                eprintln!(
                    "buntos-faced: cannot start {}: {err}",
                    self.setup.engine.display()
                );
                None
            }
        }
    }

    /// 엔진이 알린 오류. 카메라가 없으면 다음에 다시 찾는다
    fn engine_error(&self, line: &Line) {
        let what = line.what.as_deref().unwrap_or_default();
        eprintln!(
            "buntos-faced: engine error ({what}): {}",
            line.message.as_deref().unwrap_or_default()
        );
        if what == "no-camera" {
            self.inner.camera_lost();
        }
    }
}

/// 엔진의 시작 사건을 기록한다
fn note(kind: &str, line: &Line) {
    match line.event.as_str() {
        "camera" => eprintln!(
            "buntos-faced: {kind}: camera {} ({}) opened in {:.0} ms",
            line.id.as_deref().unwrap_or_default(),
            line.model.as_deref().unwrap_or_default(),
            line.open_ms
        ),
        "started" => eprintln!(
            "buntos-faced: {kind}: camera started in {:.0} ms, {:.0} ms after the engine began",
            line.start_ms, line.t
        ),
        "ready" => eprintln!(
            "buntos-faced: {kind}: models loaded in {:.0} ms and warmed up in {:.0} ms",
            line.models_ms, line.warm_ms
        ),
        _ => {}
    }
}

async fn send(reporter: &Reporter, status: &Status) {
    reporter
        .enroll(
            status.step.name(),
            status.progress,
            status.hint,
            (status.yaw, status.pitch),
        )
        .await;
}

/// 등록한다. 끝나면 얼굴 특징과 모습을 저장한다
pub(crate) async fn enroll(job: &Job<'_>, id: String, resume: &async_channel::Receiver<()>) {
    let begun = Instant::now();
    let reporter = job.reporter;
    let Some(mut engine) = job.start() else {
        reporter.enroll("failed", 0.0, "ok", (0.0, 0.0)).await;
        return;
    };
    // 사람이 보는 화면은 거울처럼 보여야 자연스럽다
    engine.preview(!job.setup.mirror);
    let mut enroll = Enroll::new(job.setup.threshold, job.setup.mirror, Instant::now());
    let mut idle = false;
    let mut frames = 0u32;
    let mut turn_logged = begun;
    // 끝난 단계 (Done, Failed), 또는 None이면 그만뒀다
    let end = loop {
        if job.cancelled() {
            break None;
        }
        if enroll.step() == Step::Pause && resume.try_recv().is_ok() {
            enroll.resume(Instant::now());
            engine.idle(false);
            idle = false;
        }
        match engine.next(TICK).await {
            Next::Line(line) if line.event == "frame" => {
                // 쉬라고 한 뒤에도 엔진이 이미 낸 프레임이 올 수 있다
                if idle {
                    continue;
                }
                frames += 1;
                let face = line.face;
                let step = enroll.step();
                let status = enroll.frame(&Frame::from(*line), Instant::now());
                if matches!(step, Step::Turn1 | Step::Turn2)
                    && turn_logged.elapsed() >= TURN_LOG_EVERY
                {
                    turn_logged = Instant::now();
                    let (r, s) = face.map_or((f64::NAN, f64::NAN), |face| (face.r, face.s));
                    eprintln!(
                        "buntos-faced: enroll {}: r {r:.3} s {s:.3}, yaw {:.0} pitch {:.0}, covered {}/{}, progress {:.2}",
                        step.name(),
                        status.yaw,
                        status.pitch,
                        enroll.covered(),
                        crate::enroll::SECTORS,
                        status.progress
                    );
                }
                if matches!(status.step, Step::Done) {
                    break Some(Step::Done);
                }
                send(reporter, &status).await;
                match status.step {
                    Step::Pause => {
                        engine.idle(true);
                        idle = true;
                    }
                    Step::Failed => break Some(Step::Failed),
                    _ => {}
                }
            }
            Next::Line(line) if line.event == "preview" => {
                if let Some(pixels) = &line.pixels {
                    reporter.preview(line.width, line.height, pixels).await;
                }
            }
            Next::Line(line) if line.event == "error" => {
                job.engine_error(&line);
                reporter.enroll("failed", 0.0, "ok", (0.0, 0.0)).await;
                break Some(Step::Failed);
            }
            Next::Line(line) => note("enroll", &line),
            Next::Timeout => {
                if let Some(status) = enroll.tick(Instant::now()) {
                    send(reporter, &status).await;
                    break Some(Step::Failed);
                }
            }
            Next::Closed => {
                eprintln!("buntos-faced: the engine ended during enrollment");
                reporter.enroll("failed", 0.0, "ok", (0.0, 0.0)).await;
                break Some(Step::Failed);
            }
        }
    };
    engine.shutdown().await;
    let seconds = begun.elapsed().as_secs_f64();
    match end {
        None => {
            reporter.enroll("cancelled", 0.0, "ok", (0.0, 0.0)).await;
            eprintln!(
                "buntos-faced: enroll {id} for uid {}: cancelled after {seconds:.1} s",
                job.uid
            );
        }
        Some(Step::Done) => {
            let features = enroll.features();
            let store = &job.inner.store;
            let saved = store.save_features(job.uid, &id, &features).and_then(|()| {
                let mut data = store.load(job.uid);
                data.add(id.clone());
                store.save(job.uid, &data)
            });
            match saved {
                Ok(()) => {
                    eprintln!(
                        "buntos-faced: enroll {id} for uid {}: done in {seconds:.1} s, {} features \
                         ({} while turning), {frames} frames",
                        job.uid,
                        features.len(),
                        enroll.turn_samples()
                    );
                    reporter.enroll("done", 1.0, "ok", (0.0, 0.0)).await;
                }
                Err(err) => {
                    let _ = store.delete_features(job.uid, &id);
                    eprintln!(
                        "buntos-faced: cannot store the appearance {id} of uid {}: {err}",
                        job.uid
                    );
                    reporter.enroll("failed", 1.0, "ok", (0.0, 0.0)).await;
                }
            }
        }
        Some(_) => eprintln!(
            "buntos-faced: enroll {id} for uid {}: failed after {seconds:.1} s at {frames} frames",
            job.uid
        ),
    }
}

/// 한 번 확인한다. `counts`면 결과가 규칙(다섯 번 실패)에 들어간다
pub(crate) async fn verify(job: &Job<'_>, purpose: &str, counts: bool) {
    let begun = Instant::now();
    let reporter = job.reporter;
    reporter.verify("scanning", "", 0.0).await;
    let appearances = job.inner.store.load_features(job.uid);
    let mut verify = Verify::new(&appearances, job.setup.threshold);
    if verify.is_empty() {
        // 가짜 백엔드로 등록했거나 특징 파일이 없다. 실패로 세지 않는다
        eprintln!(
            "buntos-faced: uid {} has no face features to compare with",
            job.uid
        );
        reporter.verify("no-match", "", 0.0).await;
        return;
    }
    let Some(engine) = job.start() else {
        reporter.verify("no-match", "", 0.0).await;
        return;
    };
    let mut first_frame = None;
    let mut broken = false;
    let outcome = loop {
        if job.cancelled() {
            break None;
        }
        if begun.elapsed() >= VERIFY_LIMIT {
            break Some(verify.end());
        }
        match engine.next(TICK).await {
            Next::Line(line) if line.event == "frame" => {
                first_frame.get_or_insert_with(|| begun.elapsed().as_secs_f64());
                if let Some(outcome) = verify.frame(&Frame::from(*line)) {
                    break Some(outcome);
                }
            }
            Next::Line(line) if line.event == "error" => {
                job.engine_error(&line);
                broken = true;
                break Some(Outcome::NoMatch);
            }
            Next::Line(line) => note(purpose, &line),
            Next::Timeout => {}
            Next::Closed => {
                eprintln!("buntos-faced: the engine ended during a check");
                broken = true;
                break Some(Outcome::NoMatch);
            }
        }
    };
    let seconds = begun.elapsed().as_secs_f64();
    // 결과를 먼저 알리고 카메라는 그 뒤에 끈다
    let result = match &outcome {
        None => {
            reporter.verify("cancelled", "", 0.0).await;
            "cancelled".to_owned()
        }
        Some(Outcome::Match(id)) => {
            if counts {
                job.inner.rules(job.uid, Rules::succeeded);
            }
            reporter.verify("match", id, seconds).await;
            format!("match ({id})")
        }
        Some(Outcome::NoMatch) => {
            // 얼굴을 보고도 맞지 않았을 때만 실패로 센다(사람이 없었거나 카메라가 고장 난 것은 세지 않는다)
            if counts && !broken && verify.with_face > 0 {
                job.inner.rules(job.uid, Rules::failed);
            }
            reporter.verify("no-match", "", seconds).await;
            "no match".to_owned()
        }
        Some(Outcome::Dark) => {
            reporter.verify("dark", "", seconds).await;
            "dark".to_owned()
        }
    };
    engine.shutdown().await;
    let first_frame = first_frame.map_or_else(|| "none".to_owned(), |at| format!("{at:.2} s"));
    eprintln!(
        "buntos-faced: verify {purpose} for uid {}: {result} in {seconds:.2} s (first frame {first_frame}, \
         frames {}, with a face {}, dark {}, best similarity {:.3})",
        job.uid,
        verify.frames,
        verify.with_face,
        verify.dark,
        verify.best()
    );
}
