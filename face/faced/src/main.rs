// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! buntos-faced: 얼굴 인식 잠금 해제(ADR-016)의 얼굴 확인 서비스. root로 돌고 시스템 버스에 `org.buntos.Face1`을
//! 낸다(README.md). 카메라, 등록한 얼굴, 규칙(부팅 뒤·48시간 뒤·다섯 번 실패한 뒤에는 암호)을 이 서비스가 쥔다.
//!
//! 지금은 가짜 백엔드만 있다(fake.rs). 가상 기기에서 `/etc/buntos/face.toml`이 `backend = "fake"`일 때만 켜지고,
//! 그 밖에는 `Available`이 거짓이다. 카메라 백엔드(libcamera와 엔진)는 2단계에서 더한다.

mod api;
mod fake;
mod pam;
mod rules;
mod store;

use std::{path::Path, process::Command};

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

#[derive(Debug, Default, Deserialize)]
struct Config {
    /// "fake"면 가상 기기에서 가짜 백엔드를 쓴다
    backend: Option<String>,
}

/// 쓰는 백엔드
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// 카메라 없이 정해진 시간표대로 흉내 낸다. 가상 기기에서만 켠다
    Fake,
    /// 쓸 수 있는 백엔드가 없다. 까닭
    None(&'static str),
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Fake => "fake",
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
    Backend::None("no-camera")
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
