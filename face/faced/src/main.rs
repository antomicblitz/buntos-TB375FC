// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! buntos-faced: 얼굴 인식 잠금 해제(ADR-016)의 얼굴 확인 서비스. root로 돌고 시스템 버스에 `org.buntos.Face1`을
//! 낸다(README.md). 카메라, 등록한 얼굴, 규칙(부팅 뒤·48시간 뒤·다섯 번 실패한 뒤에는 암호)을 이 서비스가 쥔다.
//!
//! 백엔드는 둘이다. 카메라 백엔드(camera.rs, live.rs)는 얼굴 인식 엔진(face/engine)을 자식 프로세스로 띄워 libcamera의
//! 카메라로 등록하고 확인한다. 엔진이나 모델이 없으면 `Available`이 거짓이다(까닭 no-engine). 가짜 백엔드(fake.rs)는
//! 가상 기기에서 `/etc/buntos/face.toml`이 `backend = "fake"`일 때만 켜진다.

mod api;
mod camera;
mod enroll;
mod fake;
mod live;
mod pam;
mod rules;
mod store;
mod verify;

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use async_io::Timer;
use futures_lite::StreamExt;
use serde::Deserialize;

pub const BUS_NAME: &str = "org.buntos.Face1";
pub const OBJECT_PATH: &str = "/org/buntos/Face1";
pub const INTERFACE: &str = "org.buntos.Face1";
const CONFIG: &str = "/etc/buntos/face.toml";
/// 등록한 얼굴 (systemd의 StateDirectory, root만 읽는다)
const STATE_DIR: &str = "/var/lib/buntos-face";
/// 가짜 백엔드의 다음 결과를 정하는 파일 (e2e가 쓴다. systemd의 RuntimeDirectory)
pub const FAKE_SCRIPT: &str = "/run/buntos-faced/fake.toml";
pub const LOGIN1: &str = "org.freedesktop.login1";
pub const LOGIN1_PATH: &str = "/org/freedesktop/login1";
pub const LOGIN1_MANAGER: &str = "org.freedesktop.login1.Manager";
/// 잠자기 직전 카메라가 꺼지기를 기다리는 가장 긴 시간 (엔진은 1초 안에 끝나거나 죽는다. logind의 기본 상한은 5초)
const SLEEP_WAIT: Duration = Duration::from_secs(2);

/// `/etc/buntos/face.toml`. 모두 없어도 된다
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// "fake"면 가상 기기에서 가짜 백엔드를 쓴다
    backend: Option<String>,
    /// 카메라 백엔드가 쓸 libcamera의 카메라 ID. 없으면 앞 카메라, 앞 카메라가 없으면 첫 카메라
    camera: Option<String>,
    /// 프레임을 시계 방향으로 돌릴 각도(0, 90, 180, 270). 없으면 엔진이 얼굴이 서는 방향을 찾는다
    rotate: Option<u32>,
    /// 카메라의 프레임이 거울처럼 좌우가 뒤집혀 있다 (등록할 때 고개 방향의 좌우를 바꾼다)
    #[serde(default)]
    mirror: bool,
    /// 같은 사람으로 보는 코사인 유사도 (0~1, 기본 verify::THRESHOLD)
    threshold: Option<f64>,
    /// 시험용: 엔진과 모델의 경로 (기본 camera::ENGINE, camera::MODELS)
    engine: Option<PathBuf>,
    models: Option<PathBuf>,
}

/// 쓰는 백엔드
#[derive(Clone, Debug)]
pub enum Backend {
    /// 카메라 없이 정해진 시간표대로 흉내 낸다. 가상 기기에서만 켠다
    Fake,
    /// 얼굴 인식 엔진을 자식 프로세스로 띄운다. 카메라가 있는지는 쓸 때 엔진에게 묻는다(api.rs)
    Camera(camera::Setup),
    /// 쓸 수 있는 백엔드가 없다. 까닭
    None(&'static str),
}

impl Backend {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Fake => "fake",
            Self::Camera(_) => "camera",
            Self::None(_) => "none",
        }
    }
}

fn choose_backend(config: &Config) -> Backend {
    if config.backend.as_deref() == Some("fake") {
        if is_virtual_machine() {
            return Backend::Fake;
        }
        eprintln!("buntos-faced: the fake backend is only for virtual machines; ignoring it");
    }
    let threshold = match config.threshold {
        Some(threshold) if threshold > 0.0 && threshold < 1.0 => threshold,
        Some(threshold) => {
            eprintln!(
                "buntos-faced: threshold {threshold} is not between 0 and 1; using the default"
            );
            verify::THRESHOLD
        }
        None => verify::THRESHOLD,
    };
    let rotate = config.rotate.filter(|rotate| {
        let valid = matches!(rotate, 0 | 90 | 180 | 270);
        if !valid {
            eprintln!("buntos-faced: rotate {rotate} is not 0, 90, 180 or 270; finding it instead");
        }
        valid
    });
    let setup = camera::Setup {
        engine: camera::path_or(config.engine.as_deref(), camera::ENGINE),
        models: camera::path_or(config.models.as_deref(), camera::MODELS),
        camera: config.camera.clone(),
        rotate,
        mirror: config.mirror,
        threshold,
        // systemd의 CacheDirectory (여럿이면 콜론으로 잇는다)
        cache: std::env::var("CACHE_DIRECTORY")
            .ok()
            .and_then(|dirs| dirs.split(':').next().map(PathBuf::from)),
    };
    if setup.installed() {
        Backend::Camera(setup)
    } else {
        eprintln!(
            "buntos-faced: no face engine ({} with models in {})",
            setup.engine.display(),
            setup.models.display()
        );
        Backend::None("no-engine")
    }
}

/// systemd-detect-virt --vm가 가상 기기라고 하는가
fn is_virtual_machine() -> bool {
    Command::new("systemd-detect-virt")
        .args(["--vm", "--quiet"])
        .status()
        .is_ok_and(|status| status.success())
}

fn load_config(path: &Path) -> Config {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).unwrap_or_else(|err| {
            eprintln!("buntos-faced: {}: {err}", path.display());
            Config::default()
        }),
        Err(_) => Config::default(),
    }
}

fn main() {
    let config = load_config(Path::new(CONFIG));
    let backend = choose_backend(&config);
    eprintln!("buntos-faced: backend {}", backend.name());
    if let Err(err) = zbus::block_on(run(backend)) {
        eprintln!("buntos-faced: {err}");
        std::process::exit(1);
    }
}

async fn run(backend: Backend) -> zbus::Result<()> {
    let face = api::Face::new(backend, store::Store::new(STATE_DIR));
    let connection = zbus::connection::Builder::system()?
        .name(BUS_NAME)?
        .serve_at(OBJECT_PATH, face)?
        .build()
        .await?;
    // 잠들기 전에 카메라를 끈다
    let sleep_connection = connection.clone();
    connection
        .executor()
        .spawn(
            async move {
                if let Err(err) = watch_sleep(sleep_connection).await {
                    eprintln!("buntos-faced: cannot follow sleep: {err}");
                }
            },
            "sleep",
        )
        .detach();
    // 일을 시작한 프로세스가 버스를 떠나면 그 일을 그만둔다
    let bus = zbus::fdo::DBusProxy::new(&connection).await?;
    let mut changes = bus.receive_name_owner_changed().await?;
    while let Some(change) = changes.next().await {
        let Ok(args) = change.args() else {
            continue;
        };
        if args.new_owner().is_some() || !args.name().starts_with(':') {
            continue;
        }
        if let Ok(interface) = connection
            .object_server()
            .interface::<_, api::Face>(OBJECT_PATH)
            .await
        {
            interface.get().await.client_left(args.name());
        }
    }
    Ok(())
}

/// logind의 잠자기를 따른다. 잠자기를 잠깐 늦추는 잠금(delay)을 쥐고 있다가, 잠들기 직전(PrepareForSleep(true))에
/// 카메라를 쓰는 일을 모두 그만두게 하고 카메라가 꺼진 뒤에 놓는다. 깨면(false) 다시 쥔다
async fn watch_sleep(connection: zbus::Connection) -> zbus::Result<()> {
    let manager = zbus::Proxy::new(&connection, LOGIN1, LOGIN1_PATH, LOGIN1_MANAGER).await?;
    let mut signals = manager.receive_signal("PrepareForSleep").await?;
    // 잠드는 도중에 떴으면(잠금 화면이 불러 깨웠다) 깰 때까지 잡지 않는다. 지금 잡으면 이미 보낸 PrepareForSleep(true)를
    // 받지 못한 이 서비스를 logind가 기다린다
    let face = connection
        .object_server()
        .interface::<_, api::Face>(OBJECT_PATH)
        .await?;
    let sleeping = face.get().await.check_sleep(&connection).await;
    let mut inhibitor = if sleeping {
        eprintln!("buntos-faced: started while the system goes to sleep");
        None
    } else {
        take_sleep_inhibitor(&manager).await
    };
    while let Some(message) = signals.next().await {
        let Ok(sleeping) = message.body().deserialize::<bool>() else {
            continue;
        };
        face.get().await.prepare_for_sleep(sleeping);
        if sleeping {
            let deadline = Instant::now() + SLEEP_WAIT;
            while !face.get().await.camera_free() && Instant::now() < deadline {
                Timer::after(Duration::from_millis(50)).await;
            }
            if !face.get().await.camera_free() {
                eprintln!("buntos-faced: the camera is still on as the system goes to sleep");
            }
        }
        if sleeping {
            inhibitor = None;
        } else if inhibitor.is_none() {
            inhibitor = take_sleep_inhibitor(&manager).await;
        }
    }
    drop(inhibitor);
    Ok(())
}

/// 잠자기를 늦추는 잠금. 파일을 닫으면 놓인다
async fn take_sleep_inhibitor(manager: &zbus::Proxy<'_>) -> Option<zbus::zvariant::OwnedFd> {
    let reply = manager
        .call(
            "Inhibit",
            &(
                "sleep",
                "buntOS face service",
                "turn the camera off before sleeping",
                "delay",
            ),
        )
        .await;
    match reply {
        Ok(fd) => Some(fd),
        Err(err) => {
            eprintln!("buntos-faced: cannot delay sleep: {err}");
            None
        }
    }
}
