// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 카메라 백엔드의 엔진 프로세스 (face/engine, buntos-face-engine). 엔진은 libcamera로 프레임을 받아 프레임마다 가장 큰
//! 얼굴 하나의 자리, 고개 방향의 재료, 특징을 JSON 한 줄로 낸다(face/engine/README.md). 견주기와 규칙은 이 서비스가
//! 한다(verify.rs, enroll.rs). 엔진은 등록한 얼굴을 모른다. 등록하는 동안에는 등록 원에 보일 작은 미리 보기도 낸다
//! (미리 보기 줄 바로 뒤에 RGB 화소가 붙는다).
//!
//! 일이 끝나거나 그만두면 엔진에 stop을 보내고 표준 입력을 닫는다. 1초 안에 끝나지 않으면 죽인다. 이 서비스가 죽어도
//! 표준 입력이 닫혀 엔진이 멈춘다.

use std::{
    fmt,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use async_io::Timer;
use serde::Deserialize;

/// 엔진과 모델이 이미지에 놓이는 곳 (tools/image/build.sh)
pub const ENGINE: &str = "/usr/libexec/buntos/buntos-face-engine";
pub const MODELS: &str = "/usr/share/buntos/face/models";
const MODEL_FILES: [&str; 2] = [
    "face_detection_yunet_2023mar.onnx",
    "face_recognition_sface_2021dec.onnx",
];
/// 카메라 목록을 묻는 가장 긴 시간 (화면의 D-Bus 호출은 5초에 끝난다)
const PROBE_LIMIT: Duration = Duration::from_secs(3);
/// stop을 보낸 뒤 엔진이 카메라를 끄고 끝나기를 기다리는 시간
const STOP_GRACE: Duration = Duration::from_secs(1);
/// 미리 보기 한 장의 상한 (엔진은 256×256 RGB, 192 KiB를 낸다)
const PREVIEW_LIMIT: usize = 4 << 20;

/// 엔진을 띄우고 결과를 판단하는 방법 (main.rs가 /etc/buntos/face.toml에서 읽는다)
#[derive(Clone, Debug)]
pub struct Setup {
    pub engine: PathBuf,
    pub models: PathBuf,
    /// libcamera의 카메라 ID. 없으면 앞 카메라, 앞 카메라가 없으면 첫 카메라
    pub camera: Option<String>,
    /// 프레임을 시계 방향으로 돌릴 각도. 없으면 엔진이 얼굴이 서는 방향을 찾는다
    pub rotate: Option<u32>,
    /// 카메라의 프레임이 거울처럼 좌우가 뒤집혀 있다 (등록할 때 고개 방향의 좌우를 바꾼다)
    pub mirror: bool,
    /// 같은 사람으로 보는 코사인 유사도의 문턱 (verify.rs)
    pub threshold: f64,
    /// Mesa의 셰이더 캐시를 둘 곳 (systemd의 CacheDirectory). 소프트 ISP가 GPU로 디베이어할 때 쓴다
    pub cache: Option<PathBuf>,
}

impl Setup {
    /// 엔진과 두 모델이 다 있으면 참
    pub fn installed(&self) -> bool {
        let executable = std::fs::metadata(&self.engine)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
        executable
            && MODEL_FILES
                .iter()
                .all(|name| self.models.join(name).is_file())
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.engine);
        if let Some(cache) = &self.cache {
            command.env("XDG_CACHE_HOME", cache);
        }
        command
    }
}

/// libcamera가 아는 카메라
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraInfo {
    pub id: String,
    pub model: String,
    pub location: String,
}

/// 카메라 목록을 물은 결과
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    Found(CameraInfo),
    NoCamera,
    /// 엔진이 답하지 못했다 (까닭)
    Failed(String),
}

impl fmt::Display for Probe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Found(camera) => write!(
                f,
                "camera {} ({}, {})",
                camera.id, camera.model, camera.location
            ),
            Self::NoCamera => write!(f, "no camera"),
            Self::Failed(why) => write!(f, "the engine failed: {why}"),
        }
    }
}

/// 엔진이 낸 한 줄. 모든 사건의 칸을 한데 두고 `event`로 가린다
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Line {
    pub event: String,
    // camera (cameras 명령과 stream의 시작)
    pub id: Option<String>,
    pub model: Option<String>,
    pub location: Option<String>,
    // error
    pub what: Option<String>,
    pub message: Option<String>,
    // frame
    pub seq: u64,
    /// 엔진이 뜬 뒤 지난 시간 (ms)
    pub t: f64,
    pub luma: f64,
    pub dark: f64,
    pub rotation: u32,
    pub faces: u32,
    pub face: Option<FaceBox>,
    pub feature: Option<Vec<f32>>,
    // 시간 (ms)
    pub open_ms: f64,
    pub start_ms: f64,
    pub models_ms: f64,
    pub warm_ms: f64,
    // preview: 줄 뒤에 붙은 RGB 화소의 크기
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    /// 미리 보기의 화소 (줄 뒤에서 읽는다)
    #[serde(skip)]
    pub pixels: Option<Vec<u8>>,
}

/// 프레임에서 가장 큰 얼굴. 자리와 크기는 얼굴 찾기에 넣은 프레임에 대한 몫이다
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct FaceBox {
    /// 가운데
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// 너비 (화소)
    pub px: f64,
    pub score: f64,
    /// 눈 선을 따라 코끝이 두 눈의 가운데에서 비킨 정도 (두 눈 사이로 나눈다)
    pub r: f64,
    /// 눈 선에서 입 선으로 가는 길에서 코끝이 있는 자리 (0은 눈, 1은 입)
    pub s: f64,
}

/// 엔진의 프레임 하나 (등록과 확인이 쓴다)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    /// 엔진이 뜬 뒤 지난 시간 (ms)
    pub t: f64,
    pub luma: f64,
    /// 가장 어두운 1/8에 든 화소의 비율 (%)
    pub dark: f64,
    pub faces: u32,
    pub face: Option<FaceBox>,
    pub feature: Option<Vec<f32>>,
}

impl From<Line> for Frame {
    fn from(line: Line) -> Self {
        Self {
            t: line.t,
            luma: line.luma,
            dark: line.dark,
            faces: line.faces,
            face: line.face,
            feature: line.feature,
        }
    }
}

/// 엔진에게 카메라 목록을 묻는다. 막히는 호출이다(엔진이 끝날 때까지, 길어야 PROBE_LIMIT)
pub fn probe(setup: &Setup) -> Probe {
    let child = setup
        .command()
        .arg("cameras")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => return Probe::Failed(format!("{}: {err}", setup.engine.display())),
    };
    let Some(mut stdout) = child.stdout.take() else {
        return Probe::Failed("no output pipe".into());
    };
    let reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + PROBE_LIMIT;
    let finished = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let text = reader.join().unwrap_or_default();
    if !finished {
        return Probe::Failed("the engine did not list the cameras in time".into());
    }
    parse_cameras(&text, setup.camera.as_deref())
}

/// `cameras`의 출력에서 쓸 카메라를 고른다: 정한 ID, 없으면 앞 카메라, 없으면 첫 카메라
fn parse_cameras(text: &str, wanted: Option<&str>) -> Probe {
    let mut cameras = Vec::new();
    for line in text.lines() {
        let Ok(line) = serde_json::from_str::<Line>(line) else {
            continue;
        };
        match line.event.as_str() {
            "camera" => cameras.push(CameraInfo {
                id: line.id.unwrap_or_default(),
                model: line.model.unwrap_or_default(),
                location: line.location.unwrap_or_default(),
            }),
            "error" => return Probe::Failed(line.message.unwrap_or_default()),
            _ => {}
        }
    }
    let chosen = match wanted {
        Some(wanted) => cameras.iter().position(|camera| camera.id == wanted),
        None => cameras
            .iter()
            .position(|camera| camera.location == "front")
            .or((!cameras.is_empty()).then_some(0)),
    };
    match chosen {
        Some(i) => Probe::Found(cameras.swap_remove(i)),
        None => Probe::NoCamera,
    }
}

/// 다음에 온 것
pub enum Next {
    Line(Box<Line>),
    /// 정한 시간 안에 온 것이 없다
    Timeout,
    /// 엔진이 끝났다
    Closed,
}

/// 카메라를 켠 엔진 하나 (stream). 놓으면(drop) 죽인다
pub struct Engine {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    lines: async_channel::Receiver<Line>,
}

impl Engine {
    /// 엔진을 띄운다. 이 서비스가 계속 도는 스레드(zbus의 실행기)에서 부른다
    pub fn start(setup: &Setup, camera: &str) -> std::io::Result<Self> {
        let mut command = setup.command();
        command
            .args(["stream", "--camera", camera, "--models"])
            .arg(&setup.models);
        if let Some(rotate) = setup.rotate {
            command.args(["--rotate", &rotate.to_string()]);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("the engine has no output pipe"))?;
        // 이 서비스가 따라가지 못하면 엔진이 쓰기에서 기다린다(프레임을 쌓지 않는다)
        let (sender, lines) = async_channel::bounded(16);
        let reader = thread::Builder::new()
            .name("face-engine".into())
            .spawn(move || {
                let mut stdout = BufReader::new(stdout);
                let mut text = String::new();
                loop {
                    text.clear();
                    match stdout.read_line(&mut text) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    let mut line = match serde_json::from_str::<Line>(&text) {
                        Ok(line) => line,
                        Err(err) => {
                            eprintln!("buntos-faced: unexpected engine output: {err}");
                            continue;
                        }
                    };
                    if line.event == "preview" {
                        // 화소가 줄 바로 뒤에 온다. 크기가 이상하면 더 읽을 수 없다
                        if line.bytes == 0
                            || line.bytes > PREVIEW_LIMIT
                            || line.bytes != line.width as usize * line.height as usize * 3
                        {
                            eprintln!("buntos-faced: bad preview size from the engine");
                            break;
                        }
                        let mut pixels = vec![0; line.bytes];
                        if stdout.read_exact(&mut pixels).is_err() {
                            break;
                        }
                        line.pixels = Some(pixels);
                    }
                    if sender.send_blocking(line).is_err() {
                        break;
                    }
                }
            });
        if let Err(err) = reader {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        Ok(Self {
            child: Some(child),
            stdin,
            lines,
        })
    }

    /// 엔진이 낸 다음 줄을 기다린다
    pub async fn next(&self, wait: Duration) -> Next {
        futures_lite::future::or(
            async {
                match self.lines.recv().await {
                    Ok(line) => Next::Line(Box::new(line)),
                    Err(_) => Next::Closed,
                }
            },
            async {
                Timer::after(wait).await;
                Next::Timeout
            },
        )
        .await
    }

    /// 참이면 얼굴을 찾지 않게 한다(등록의 쉼). 카메라는 켠 채로 두고 미리 보기는 계속 낸다
    pub fn idle(&mut self, idle: bool) {
        self.send(if idle { "idle" } else { "run" });
    }

    /// 등록 원에 보일 미리 보기를 내게 한다. `flip`이면 거울처럼 좌우를 뒤집는다
    pub fn preview(&mut self, flip: bool) {
        self.send(if flip {
            "preview on flip"
        } else {
            "preview on"
        });
    }

    fn send(&mut self, command: &str) {
        if let Some(stdin) = &mut self.stdin
            && writeln!(stdin, "{command}").is_err()
        {
            self.stdin = None;
        }
    }

    /// 엔진을 끝내고 끝날 때까지 기다린다(카메라가 꺼진다). 1초 안에 끝나지 않으면 죽인다
    pub async fn shutdown(mut self) {
        self.send("stop");
        self.stdin = None;
        let Some(mut child) = self.child.take() else {
            return;
        };
        let deadline = Instant::now() + STOP_GRACE;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    Timer::after(Duration::from_millis(20)).await;
                }
                _ => break,
            }
        }
        eprintln!("buntos-faced: the engine did not stop in time; killing it");
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // shutdown을 거치지 않고 놓였다: 죽이고 거둔다
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

/// 설정의 경로가 없으면 이미지의 경로
pub fn path_or(path: Option<&Path>, default: &str) -> PathBuf {
    path.map_or_else(|| PathBuf::from(default), Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_front_camera_is_chosen_unless_one_is_named() {
        let text = concat!(
            "{\"event\":\"camera\",\"id\":\"usb\",\"model\":\"uvc\",\"location\":\"external\"}\n",
            "{\"event\":\"camera\",\"id\":\"front\",\"model\":\"sc820cs\",\"location\":\"front\"}\n",
            "{\"event\":\"cameras\",\"count\":2}\n",
        );
        let Probe::Found(camera) = parse_cameras(text, None) else {
            panic!("no camera");
        };
        assert_eq!(camera.id, "front");
        let Probe::Found(camera) = parse_cameras(text, Some("usb")) else {
            panic!("no camera");
        };
        assert_eq!(camera.model, "uvc");
        assert_eq!(parse_cameras(text, Some("gone")), Probe::NoCamera);
        assert_eq!(
            parse_cameras("{\"event\":\"cameras\",\"count\":0}\n", None),
            Probe::NoCamera
        );
        assert_eq!(
            parse_cameras(
                "{\"event\":\"error\",\"what\":\"camera\",\"message\":\"no manager\"}\n",
                None
            ),
            Probe::Failed("no manager".into())
        );
    }

    #[test]
    fn a_frame_line_parses() {
        let line: Line = serde_json::from_str(concat!(
            "{\"event\":\"frame\",\"seq\":12,\"t\":512.5,\"luma\":80.1,\"dark\":3.2,\"rotation\":0,\"faces\":1,",
            "\"face\":{\"x\":0.5,\"y\":0.5,\"w\":0.35,\"h\":0.47,\"px\":226,\"score\":0.93,\"r\":0.01,\"s\":0.55},",
            "\"feature\":[0.5,-0.25]}"
        ))
        .unwrap();
        assert_eq!(line.event, "frame");
        let frame = Frame::from(line);
        assert_eq!(frame.faces, 1);
        assert_eq!(frame.face.unwrap().px, 226.0);
        assert_eq!(frame.feature.unwrap(), vec![0.5, -0.25]);
    }
}
