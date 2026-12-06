// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 컴포지터 제어 D-Bus 서비스 (세션 버스 `org.buntos.Compositor`). 시스템 설정이 화면(해상도,
//! 배율), 키 반복, 마우스, 키보드 단축키를 읽고 바꾸고 연결된 포인터 장치를 읽으며, 셸이 메뉴
//! 막대·Dock 가리기 설정을 알리고 셸이 하는 단축키(모든 앱 보기, Dock 가리기, ⇧⌘5)를 받는다. 셸은
//! Dock의 최소화 칸에 보일 창 그림을 받아 누른 창을 되돌리고, ⌘⇥ 앱 전환 창을 그리며, ⇧⌘5 도구
//! 막대로 스크린샷을 찍고 그 옵션을 알린다. 셸은 화면 잠금, 로그아웃, 응용 프로그램 강제
//! 종료도 요청한다(session.rs, session_lock.rs).
//! 버스 일은 따로 도는 스레드가 맡는다. 읽기는 컴포지터가 미리
//! 적어 둔 사본(Snapshot)으로 답하고, 바꾸기는 값을 확인한 뒤 이벤트 루프로 넘긴다.
//! 입력 소스 전환처럼 컴포지터가 다른 프로그램을 부르는 일도 이 스레드가 한다.

use std::{
    collections::HashMap,
    os::unix::fs::MetadataExt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use smithay::{
    input::keyboard::xkb,
    reexports::calloop::channel::Sender as LoopSender,
    utils::{Logical, Rectangle},
};

use crate::{
    cursor,
    minimize::{self, Effect},
    panels::{Autohide, Panels},
    prefs::{PointerPrefs, SecondaryClick, TouchpadPrefs},
    recording,
    session::SessionRequest,
    shortcuts::{self, Category, ShortcutInfo},
};
// 에이전트의 창 스크린샷, 셸의 ⇧⌘5 도구 막대
use crate::screenshot::{self, Image, write_png};
use zbus::{
    Message, blocking, fdo, interface,
    message::Header,
    names::ErrorName,
    object_server::SignalEmitter,
    zvariant::{DynamicType, Value},
};
// AI 제어 상태 (GetAgentState, AgentStateChanged)
use crate::agent_guard::AgentStatus;

const BUS_NAME: &str = "org.buntos.Compositor";
const OBJECT_PATH: &str = "/org/buntos/Compositor";
const INTERFACE: &str = "org.buntos.Compositor1";

/// fcitx5 제어 인터페이스
const FCITX_NAME: &str = "org.fcitx.Fcitx5";
const FCITX_PATH: &str = "/controller";
const FCITX_INTERFACE: &str = "org.fcitx.Fcitx.Controller1";

/// 에이전트 전용 메서드(창 목록, 창 활성화, 키·포인터 입력)를 부를 수 있는 프로그램
const AGENT_PATH: &str = "/usr/bin/buntd-agent";
/// 이벤트 루프가 에이전트 요청에 답하기를 기다리는 시간. 소프트웨어 렌더링으로 바쁜 VM에서는 프레임
/// 하나에 수백 ms가 걸려, 500ms로는 창 목록의 답을 놓쳤다
const AGENT_REPLY: Duration = Duration::from_secs(2);
/// 창을 따로 그려 읽기를 기다리는 시간 (소프트웨어 렌더링 VM의 큰 창)
const CAPTURE_REPLY: Duration = Duration::from_secs(5);
/// 에이전트가 한 번에 돌릴 수 있는 휠 눈금 수
const MAX_NOTCHES: f64 = 50.0;
/// ShowAgentTarget 사각형의 좌표와 크기가 넘지 못하는 값 (논리 픽셀). 창 자리에 더해도 넘치지 않게 한다
const MAX_TARGET: i32 = 1 << 20;

/// 시스템 설정에 보이는 출력 하나
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputInfo {
    /// 커넥터 이름 (예: eDP-1)
    pub name: String,
    /// 제조사와 모델 (EDID). 모르면 빈 문자열
    pub description: String,
    /// 기기에 붙은 화면 (eDP, LVDS, DSI)
    pub builtin: bool,
    pub width: i32,
    pub height: i32,
    /// mHz
    pub refresh: i32,
    pub scale: f64,
    /// (너비, 높이, mHz). 화면이 권하는 모드가 먼저
    pub modes: Vec<(i32, i32, i32)>,
    /// 시스템 설정에 보일 배율 (작은 것부터, 많으면 다섯 개)
    pub scales: Vec<f64>,
    /// 화면 크기로 고른 기본 배율 (macOS의 "기본값")
    pub preferred_scale: f64,
    /// mm. 모르면 0
    pub physical_width: i32,
    pub physical_height: i32,
    /// 화면 배치의 자리와 크기 (논리 좌표, 왼쪽 위가 (0, 0))
    pub x: i32,
    pub y: i32,
    pub logical_width: i32,
    pub logical_height: i32,
    /// 메뉴 막대, Dock, 새 창이 놓이는 화면
    pub primary: bool,
}

/// 연결된 포인터 장치 하나 (마우스, 터치패드 등)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointerDevice {
    /// 장치가 알린 이름. 모르면 빈 문자열
    pub name: String,
    /// USB 제조사·제품 번호. 모르면 0
    pub vendor: u32,
    pub product: u32,
    /// 연결 방식 (udev의 ID_BUS: usb, bluetooth 등). 모르면 빈 문자열
    pub bus: String,
    pub touchpad: bool,
}

/// 키보드 포커스를 가진 클라이언트와 그 최상위 표면. 에이전트(buntd-agent)가 활성 창을 고를 때
/// 쓴다. 셸의 레이어 창은 팝업이 닫힌 뒤에도 GTK가 활성으로 알릴 때가 있어 컴포지터에 묻는다
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Focus {
    pub pid: u32,
    /// 창이면 앱 ID, 레이어 표면이면 그 이름(namespace)
    pub app_id: String,
    /// 창 제목. 레이어 표면은 빈 문자열
    pub title: String,
    /// 레이어 표면(셸의 메뉴, 모든 앱 등)이다
    pub layer: bool,
}

/// 최소화한 창 하나 (Dock의 최소화 칸)
#[derive(Clone)]
pub struct MinimizedInfo {
    /// 셸이 되돌려 달라고 할 때 쓰는 번호
    pub id: u32,
    pub app_id: String,
    pub title: String,
    /// 내리기 전에 뜬 창 그림 (알파를 미리 곱한 RGBA). 그리지 못했으면 없다
    pub thumbnail: Option<Arc<Image>>,
}

impl std::fmt::Debug for MinimizedInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MinimizedInfo")
            .field("id", &self.id)
            .field("app_id", &self.app_id)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

/// 컴포지터 상태의 사본. 컴포지터가 바뀔 때마다 고쳐 쓴다
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub outputs: Vec<OutputInfo>,
    pub repeat_delay: u32,
    pub repeat_rate: u32,
    pub pointer: PointerPrefs,
    pub touchpad: TouchpadPrefs,
    pub pointer_devices: Vec<PointerDevice>,
    pub focus: Option<Focus>,
    pub shortcuts: Vec<ShortcutInfo>,
    /// 먼저 최소화한 창이 앞
    pub minimized: Vec<MinimizedInfo>,
    /// 화면이 잠겼다 (session_lock.rs)
    pub locked: bool,
    /// 컴포지터가 띄운 셸의 pid. 셸 전용 메서드(로그아웃, 앱 목록, 강제 종료)를 부를 수 있다. 셸이 없으면 0
    pub shell_pid: u32,
    /// 화면을 기록하는 중이다 (recording.rs)
    pub recording: bool,
    /// 포인터 모드와 터치 모드 (input_mode.rs)
    pub input_mode: crate::input_mode::InputMode,
    /// AI 제어의 멈춤과 활동 (agent_guard.rs)
    pub agent: AgentStatus,
}

/// 에이전트가 보는 창 하나 (GetWindows)
#[derive(Clone, Debug)]
pub struct WindowInfo {
    pub pid: u32,
    pub app_id: String,
    pub title: String,
    /// 창(xdg 창 영역)의 자리와 크기 (논리 좌표)
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// 키보드 포커스를 가진 창이다
    pub focused: bool,
}

/// 에이전트가 보는 레이어 표면 하나 (GetLayers): 셸의 메뉴 막대, Dock, 모든 앱 패널 등
#[derive(Clone, Debug, PartialEq)]
pub struct LayerInfo {
    pub pid: u32,
    /// 레이어 이름. 셸은 레이어 창의 접근성 이름을 이것으로 둔다
    pub namespace: String,
    /// 지금 그리는 자리와 크기 (논리 좌표). 미끄러지는 막대는 옮긴 자리다
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// 그 표면이 있는 출력의 배율. CaptureLayer 그림의 픽셀은 논리 좌표에 이것을 곱한 것이다
    pub scale: f64,
}

/// 에이전트의 입력을 받지 않은 까닭
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refused {
    /// 사람만 답하는 창(관리자 인증 창 등)이 떠 있다
    AuthDialog,
    /// 키 배열에 없는 글자 (글 입력을 켜지 않은 앱에 글을 칠 때)
    NotOnLayout(char),
    /// 그 pid의 창이 없다
    NoWindow,
    /// 누를 점이 창 밖이다 (창 스크린샷의 픽셀 크기)
    Outside { width: u32, height: u32 },
    /// 누를 점 위에 다른 것(그 창의 대화 상자, 다른 창, 셸의 막대·알림)이 있다
    Covered,
    /// 창을 그려 읽지 못했다
    CaptureFailed,
    /// 화면이 잠겼다. 잠긴 동안 에이전트는 아무것도 읽거나 하지 못한다. 사람이 암호를 쳐야만 풀린다
    Locked,
    /// 누를 점에서 포인터가 그 레이어 표면(과 그 열린 메뉴)에 가지 않는다: 자동으로 숨은 메뉴 막대·Dock,
    /// 그 위를 덮은 다른 표면, 표면의 입력 영역 밖
    NotShown,
    /// 누를 점이 화면 키보드다. 화면 키보드는 사람만 누른다 (osk.rs)
    Keyboard,
    /// 키보드 포커스가 그 창에 없다: 사람이 옮겼다 (R1, agent_guard.rs)
    FocusMoved,
    /// 사람이 쓰는 중이다. 이만큼(ms) 뒤에 다시 해 본다 (R2)
    UserActive { retry_ms: u64 },
    /// 사람이 AI 제어를 멈췄다. 사람만 다시 한다 (R4)
    Paused,
    /// 누를 점이 창 밖이다 (ClickOn·ScrollOn의 창 기준 논리 좌표. 창의 논리 크기)
    OffWindow { width: i32, height: i32 },
}

/// 사람 우선 규칙의 D-Bus 오류 이름 (AI 동시 사용 계약 A)
const FOCUS_MOVED_ERROR: &str = "org.buntos.Compositor1.Error.FocusMoved";
const USER_ACTIVE_ERROR: &str = "org.buntos.Compositor1.Error.UserActive";
const PAUSED_ERROR: &str = "org.buntos.Compositor1.Error.Paused";
/// 그 오류의 메시지. 데몬이 UserActive의 메시지에서 `in (\d+) ms`를 읽는다
const FOCUS_MOVED_MESSAGE: &str =
    "the keyboard focus is not on that window any more (the person moved it); nothing was sent";
const PAUSED_MESSAGE: &str = "the person paused AI control; only the person can resume it";

/// 에이전트 메서드의 오류. 전부터 있던 거절은 fdo 오류 이름 그대로 보내고, 사람 우선 규칙의 거절(FocusMoved,
/// UserActive, Paused)은 org.buntos.Compositor1.Error.* 이름으로 보낸다. 데몬이 이름으로 가려 AI에게 알린다
#[derive(Debug)]
pub enum AgentError {
    Fdo(fdo::Error),
    FocusMoved,
    /// 다시 해 볼 ms를 담은 메시지
    UserActive(String),
    Paused,
}

impl AgentError {
    fn user_active(retry_ms: u64) -> Self {
        Self::UserActive(format!(
            "the person is using the computer; nothing was sent; try again in {retry_ms} ms"
        ))
    }
}

impl From<fdo::Error> for AgentError {
    fn from(err: fdo::Error) -> Self {
        Self::Fdo(err)
    }
}

impl zbus::DBusError for AgentError {
    fn create_reply(&self, call: &Header<'_>) -> zbus::Result<Message> {
        match self {
            Self::Fdo(err) => err.create_reply(call),
            other => Message::error(call, other.name())?
                .build(&(other.description().unwrap_or_default(),)),
        }
    }

    fn name(&self) -> ErrorName<'_> {
        match self {
            Self::Fdo(err) => err.name(),
            Self::FocusMoved => ErrorName::from_static_str_unchecked(FOCUS_MOVED_ERROR),
            Self::UserActive(_) => ErrorName::from_static_str_unchecked(USER_ACTIVE_ERROR),
            Self::Paused => ErrorName::from_static_str_unchecked(PAUSED_ERROR),
        }
    }

    fn description(&self) -> Option<&str> {
        match self {
            Self::Fdo(err) => err.description(),
            Self::FocusMoved => Some(FOCUS_MOVED_MESSAGE),
            Self::UserActive(message) => Some(message),
            Self::Paused => Some(PAUSED_MESSAGE),
        }
    }
}

/// 에이전트 입력 요청의 답을 기다린다
fn answer<T>(answer: mpsc::Receiver<Result<T, Refused>>) -> Result<T, AgentError> {
    answer_within(answer, AGENT_REPLY)
}

fn answer_within<T>(
    answer: mpsc::Receiver<Result<T, Refused>>,
    wait: Duration,
) -> Result<T, AgentError> {
    match answer.recv_timeout(wait) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(why)) => Err(refusal(why)),
        Err(_) => Err(fdo::Error::Failed("the compositor did not answer".into()).into()),
    }
}

/// 에이전트에게 알리는 거절과 할 일
fn refusal(why: Refused) -> AgentError {
    let err = match why {
        Refused::FocusMoved => return AgentError::FocusMoved,
        Refused::UserActive { retry_ms } => return AgentError::user_active(retry_ms),
        Refused::Paused => return AgentError::Paused,
        Refused::AuthDialog => fdo::Error::AccessDenied(
            "a window only the user can answer is open (authentication, network password, Bluetooth \
             pairing, clipboard history or AI control)"
                .into(),
        ),
        Refused::NotOnLayout(missing) => fdo::Error::InvalidArgs(format!(
            "{missing:?} is not on the keyboard layout; fill the field instead"
        )),
        Refused::NoWindow => {
            fdo::Error::Failed("that window is gone; list the windows again".into())
        }
        Refused::Outside { width, height } => fdo::Error::InvalidArgs(format!(
            "the point is outside the window ({width}x{height} pixels in its screenshot)"
        )),
        Refused::OffWindow { width, height } => fdo::Error::InvalidArgs(format!(
            "the point is outside the window ({width}x{height} logical pixels from its top-left \
             corner); nothing was sent"
        )),
        Refused::Covered => fdo::Error::Failed(
            "something else is on top of that point (a dialog, another window, the Dock or the \
             menu bar), so nothing was clicked; take a new screenshot"
                .into(),
        ),
        Refused::CaptureFailed => {
            fdo::Error::Failed("the compositor could not draw the window".into())
        }
        Refused::Locked => fdo::Error::AccessDenied(
            "the screen is locked; only the user can unlock it with their password".into(),
        ),
        Refused::NotShown => fdo::Error::Failed(
            "that part of the shell is not under that point: it is hidden (the menu bar and the \
             Dock can hide automatically) or something covers it, so nothing was clicked"
                .into(),
        ),
        Refused::Keyboard => fdo::Error::AccessDenied(
            "that point is on the on-screen keyboard, which only people press; enter keys with \
             PressKeys or TypeText"
                .into(),
        ),
    };
    AgentError::Fdo(err)
}

/// 에이전트가 친 글이 간 길
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Typed {
    /// 앱의 글 입력(text-input-v3)에 입력기처럼 통째로 확정했다
    TextInput,
    /// 글자마다 키를 쳤다
    Keys,
}

/// 함께 누르는 키 하나: 수정 키들(Control_L 등)과 마지막 키
#[derive(Clone, Debug, PartialEq)]
pub struct Chord {
    pub modifiers: Vec<xkb::Keysym>,
    pub key: xkb::Keysym,
}

/// 에이전트(buntd-agent)의 요청. 답이 있는 것은 이벤트 루프가 보낸다
#[derive(Debug)]
pub enum AgentRequest {
    // 잠긴 동안에는 창 목록과 글 입력 상태도 거절하므로 답에 까닭(Refused)을 싣는다
    Windows(mpsc::Sender<Result<Vec<WindowInfo>, Refused>>),
    /// 키보드 포커스를 가진 앱이 글 입력(text-input-v3)을 켜 두었는지
    TextInput(mpsc::Sender<Result<bool, Refused>>),
    /// 그 pid의 창을 앞으로 가져와 키보드 포커스를 준다. 제목이 같은 창을 먼저 고른다
    Activate {
        pid: u32,
        title: String,
        reply: mpsc::Sender<Result<bool, Refused>>,
    },
    /// 키보드 포커스에 키를 차례로 누른다 (컴포지터 단축키는 거치지 않는다)
    Keys {
        chords: Vec<Chord>,
        reply: mpsc::Sender<Result<(), Refused>>,
    },
    /// 글을 친다. 글 입력이 켜진 앱이 아니고 키 배열에 없는 글자가 있으면 치지 않는다
    Type {
        text: String,
        reply: mpsc::Sender<Result<Typed, Refused>>,
    },
    /// 그 자리로 포인터를 옮겨 누른다 (linux 단추 번호)
    Click {
        x: f64,
        y: f64,
        button: u32,
        reply: mpsc::Sender<Result<(), Refused>>,
    },
    /// 그 자리로 포인터를 옮겨 휠을 돌린다 (눈금 수, 오른쪽·아래가 +)
    Scroll {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        reply: mpsc::Sender<Result<(), Refused>>,
    },
    /// 켜진 글 입력에만 글을 확정한다. 켜진 글 입력이 없으면 아무것도 치지 않고 false
    Commit {
        text: String,
        reply: mpsc::Sender<Result<bool, Refused>>,
    },
    /// 그 pid의 창(제목이 같은 것 먼저)만 따로 그려 읽는다: 그림과 그 출력의 배율
    Capture {
        pid: u32,
        title: String,
        reply: mpsc::Sender<Result<(Image, f64), Refused>>,
    },
    /// 그 pid의 창 안의 점(창 스크린샷의 픽셀)을 누른다. 누른 화면의 논리 좌표를 돌려준다
    ClickWindow {
        pid: u32,
        title: String,
        x: f64,
        y: f64,
        button: u32,
        reply: mpsc::Sender<Result<(f64, f64), Refused>>,
    },
    /// 레이어 표면 목록. 사람만 답하는 창은 들지 않는다
    Layers(mpsc::Sender<Result<Vec<LayerInfo>, Refused>>),
    /// 그 pid의 레이어 표면(이름이 같은 것) 안의 점(표면 기준 논리 좌표)을 누른다. 누른 화면의 논리 좌표를
    /// 돌려준다
    ClickLayer {
        pid: u32,
        namespace: String,
        x: f64,
        y: f64,
        button: u32,
        reply: mpsc::Sender<Result<(f64, f64), Refused>>,
    },
    /// 그 pid의 레이어 표면(이름이 같은 것) 안의 점(표면 기준 논리 좌표)에서 휠을 돌린다
    ScrollLayer {
        pid: u32,
        namespace: String,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        reply: mpsc::Sender<Result<(), Refused>>,
    },
    /// 그 pid의 레이어 표면(이름이 같은 것)만 따로 그려 읽는다: 그림과 그 출력의 배율
    CaptureLayer {
        pid: u32,
        namespace: String,
        reply: mpsc::Sender<Result<(Image, f64), Refused>>,
    },
    /// 그 pid의 창(제목이 같은 것 먼저)이 키보드 포커스를 가졌을 때만 키를 차례로 누른다 (R1)
    KeysOn {
        pid: u32,
        title: String,
        chords: Vec<Chord>,
        reply: mpsc::Sender<Result<(), Refused>>,
    },
    /// 그 창이 키보드 포커스를 가졌을 때만 글을 친다 (Type과 같은 길)
    TypeOn {
        pid: u32,
        title: String,
        text: String,
        reply: mpsc::Sender<Result<Typed, Refused>>,
    },
    /// 그 창이 키보드 포커스를 가졌을 때만 켜진 글 입력에 글을 확정한다 (Commit과 같은 길)
    CommitOn {
        pid: u32,
        title: String,
        text: String,
        reply: mpsc::Sender<Result<bool, Refused>>,
    },
    /// 그 창 안의 점(창 기준 논리 좌표)을 누른다. 누른 화면의 논리 좌표를 돌려준다
    ClickOn {
        pid: u32,
        title: String,
        x: f64,
        y: f64,
        button: u32,
        reply: mpsc::Sender<Result<(f64, f64), Refused>>,
    },
    /// 그 창 안의 점(창 기준 논리 좌표)에서 휠을 돌린다
    ScrollOn {
        pid: u32,
        title: String,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        reply: mpsc::Sender<Result<(), Refused>>,
    },
    /// 에이전트가 하는 일: AI 클라이언트의 이름과 대상 창. 앱 ID는 컴포지터가 그 창에서 채운다
    Activity {
        client: String,
        pid: u32,
        title: String,
        reply: mpsc::Sender<Result<(), Refused>>,
    },
    /// 그 창 기준 논리 사각형을 AI 색 테두리로 잠깐 보인다
    ShowTarget {
        pid: u32,
        title: String,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        reply: mpsc::Sender<Result<(), Refused>>,
    },
}

/// D-Bus에서 이벤트 루프로 넘기는 변경 요청 (값은 이미 확인했다)
#[derive(Debug)]
pub enum Request {
    OutputMode {
        name: String,
        width: i32,
        height: i32,
        refresh: i32,
    },
    OutputScale {
        name: String,
        scale: f64,
    },
    OutputPosition {
        name: String,
        x: i32,
        y: i32,
    },
    PrimaryOutput {
        name: String,
    },
    /// Caps Lock을 켜거나 끈다: 입력 소스가 하나뿐일 때 Caps Lock 키를 짧게 누른 것 (caps_lock.rs)
    ToggleCapsLock,
    KeyboardRepeat {
        delay: u32,
        rate: u32,
    },
    Panels(Panels),
    Pointer(PointerPrefs),
    /// 트랙패드 설정. 자연스러운 스크롤은 마우스와 같은 값이다
    Touchpad {
        prefs: TouchpadPrefs,
        natural_scroll: bool,
    },
    /// 단축키 하나를 바꾼다 (가속기는 확인해 바르게 썼다. 비면 키가 없다)
    Shortcut {
        id: String,
        accelerator: String,
        enabled: bool,
    },
    /// 한 묶음(빈 문자열이면 전부)의 단축키를 기본값으로 되돌린다
    ResetShortcuts(String),
    /// 최소화한 창(번호)을 제자리에 놓고 포커스를 준다
    RestoreMinimized(u32),
    /// 앱 전환 창에서 포인터로 가리킨 앱. `activate`면 그 앱으로 바꾼다
    SelectSwitcher {
        index: u32,
        activate: bool,
    },
    /// 셸이 알린 스크린샷 옵션
    ScreenshotOptions(screenshot::Options),
    /// ⇧⌘5 도구 막대의 찍기: 화면은 `delay`초 뒤에 찍고, 선택 부분은 고친 선택 영역을 찍고, 창은 고르기를
    /// 시작한다
    Screenshot {
        mode: screenshot::Mode,
        delay: u32,
    },
    /// ⇧⌘5 도구 막대의 선택 부분: 고칠 수 있는 선택 영역을 띄우거나(true) 거둔다
    ScreenshotArea(bool),
    /// 창을 최소화할 때 쓸 효과 (시스템 설정)
    MinimizeEffect(Effect),
    /// Dock의 최소화 칸: 최소화 번호와 Dock 표면 안 논리 좌표
    MinimizedSlots(Vec<(u32, Rectangle<i32, Logical>)>),
    /// ⇧⌘5 도구 막대의 기록: 전체 화면이나 선택 영역을 `delay`초 뒤부터 기록한다
    Record {
        mode: recording::Mode,
        delay: u32,
    },
    /// 메뉴 막대의 기록 중단
    StopRecording,
    Agent(AgentRequest),
    /// 화면 잠금, 로그아웃, 앱 목록, 강제 종료 (session.rs)
    Session(SessionRequest),
    /// 셸(메뉴 막대의 AI 표시)에서 사람이 AI 제어를 멈췄거나(true) 다시 했다(false) (agent_guard.rs)
    AgentPaused(bool),
}

/// 컴포지터가 D-Bus 스레드에 시키는 일
#[derive(Debug)]
pub enum Command {
    /// OutputsChanged 신호를 보낸다
    OutputsChanged,
    /// PointerDevicesChanged 신호를 보낸다
    PointerDevicesChanged,
    /// 입력 소스를 바꾼다 (한/영 전환)
    ToggleInputMethod,
    /// Caps Lock 키를 짧게 눌렀다 (caps_lock.rs). 바꿀 입력 소스가 있으면 바꾸고, 없으면 컴포지터에
    /// Caps Lock을 켜고 끄라고 되돌려 보낸다
    CapsLockTapped,
    /// ShortcutsChanged 신호를 보낸다
    ShortcutsChanged,
    /// ShortcutActivated 신호를 보낸다: 셸이 하는 단축키를 눌렀다
    ShortcutActivated(&'static str),
    /// 알림을 띄운다 (셸의 알림 서버, org.freedesktop.Notifications)
    Notify { title: String, body: String },
    /// MinimizedWindowsChanged 신호를 보낸다
    MinimizedWindowsChanged,
    /// AppSwitcherChanged 신호를 보낸다: 앱 전환 창의 앱(앱 ID, 최근 차례)과 고른 앱. -1이면 숨긴다
    AppSwitcher { apps: Vec<String>, selected: i32 },
    /// ScreenshotSaved 신호를 보낸다: 저장한 스크린샷 파일의 경로 (셸이 미리 보기를 띄운다)
    ScreenshotSaved(String),
    /// LockedChanged 신호를 보낸다: 화면을 잠갔거나 풀었다
    LockedChanged(bool),
    /// RecordingChanged 신호를 보낸다: 화면 기록을 시작했거나 멈췄다 (셸이 메뉴 막대의 기록 중단을 보인다)
    RecordingChanged(bool),
    /// RecordingSaved 신호를 보낸다: 저장한 화면 기록 파일과 그 미리 보기 그림 (플로팅 썸네일)
    RecordingSaved { path: String, preview: String },
    /// InputModeChanged 신호를 보낸다: 포인터 모드와 터치 모드가 바뀌었다 (input_mode.rs)
    InputModeChanged(crate::input_mode::InputMode),
    /// AgentStateChanged 신호를 보낸다: AI 제어를 멈췄거나 다시 했고, 활동이 시작했거나 바뀌었거나 끝났다
    AgentStateChanged(AgentStatus),
}

pub struct Service {
    snapshot: Arc<Mutex<Snapshot>>,
    commands: mpsc::Sender<Command>,
}

impl Service {
    pub fn start(requests: LoopSender<Request>) -> Self {
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let (commands, receiver) = mpsc::channel();
        let api = Api {
            snapshot: snapshot.clone(),
            requests: Mutex::new(requests),
            area_serial: AtomicU64::new(0),
        };
        if let Err(err) = std::thread::Builder::new()
            .name("bunt-comp-dbus".into())
            .spawn(move || run(api, receiver))
        {
            tracing::warn!("failed to start the D-Bus thread: {err}");
        }
        Self { snapshot, commands }
    }

    pub fn update(&self, f: impl FnOnce(&mut Snapshot)) {
        f(&mut self.snapshot.lock().unwrap());
    }

    pub fn send(&self, command: Command) {
        // 스레드가 없으면(버스 연결 실패) 버린다
        let _ = self.commands.send(command);
    }

    /// 다른 스레드(스크린샷 저장)가 명령을 보낼 때 쓴다
    pub fn sender(&self) -> mpsc::Sender<Command> {
        self.commands.clone()
    }
}

fn run(api: Api, commands: mpsc::Receiver<Command>) {
    let requests = api.requests.lock().unwrap().clone();
    let connection = blocking::connection::Builder::session()
        .and_then(|builder| builder.name(BUS_NAME))
        .and_then(|builder| builder.serve_at(OBJECT_PATH, api))
        .and_then(|builder| builder.build());
    let connection = match connection {
        Ok(connection) => connection,
        Err(err) => {
            tracing::warn!("failed to provide {BUS_NAME} on the session bus: {err}");
            for _ in commands {}
            return;
        }
    };
    for command in commands {
        match command {
            Command::OutputsChanged => emit(&connection, "OutputsChanged", &()),
            Command::PointerDevicesChanged => emit(&connection, "PointerDevicesChanged", &()),
            Command::ToggleInputMethod => toggle_input_method(&connection),
            Command::CapsLockTapped => {
                if input_methods(&connection).1.len() >= 2 {
                    toggle_input_method(&connection);
                } else {
                    // 컴포지터가 끝나는 중이면 받을 곳이 없다
                    let _ = requests.send(Request::ToggleCapsLock);
                }
            }
            Command::ShortcutsChanged => emit(&connection, "ShortcutsChanged", &()),
            Command::ShortcutActivated(id) => emit(&connection, "ShortcutActivated", &(id,)),
            Command::Notify { title, body } => notify(&connection, &title, &body),
            Command::MinimizedWindowsChanged => emit(&connection, "MinimizedWindowsChanged", &()),
            Command::AppSwitcher { apps, selected } => {
                emit(&connection, "AppSwitcherChanged", &(apps, selected))
            }
            Command::ScreenshotSaved(path) => emit(&connection, "ScreenshotSaved", &(path,)),
            Command::LockedChanged(locked) => emit(&connection, "LockedChanged", &(locked,)),
            Command::RecordingChanged(recording) => {
                emit(&connection, "RecordingChanged", &(recording,))
            }
            Command::RecordingSaved { path, preview } => {
                emit(&connection, "RecordingSaved", &(path, preview))
            }
            Command::InputModeChanged(mode) => {
                emit(&connection, "InputModeChanged", &(mode.as_str(),))
            }
            Command::AgentStateChanged(status) => {
                emit(&connection, "AgentStateChanged", &agent_state(status))
            }
        }
    }
}

/// GetAgentState와 AgentStateChanged의 값 (paused, active, client, pid, app_id, title)
fn agent_state(status: AgentStatus) -> (bool, bool, String, u32, String, String) {
    (
        status.paused,
        status.active,
        status.client,
        status.pid,
        status.app_id,
        status.title,
    )
}

/// 알림을 띄운다. 제목을 앱 이름으로도 쓴다 (macOS의 스크린샷 알림처럼)
fn notify(connection: &blocking::Connection, title: &str, body: &str) {
    let hints: HashMap<&str, Value<'_>> = HashMap::new();
    if let Err(err) = connection.call_method(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        Some("org.freedesktop.Notifications"),
        "Notify",
        &(
            title,
            0u32,
            "",
            title,
            body,
            Vec::<&str>::new(),
            hints,
            -1i32,
        ),
    ) {
        tracing::warn!("failed to show a notification: {err}");
    }
}

fn emit<B: serde::Serialize + DynamicType>(
    connection: &blocking::Connection,
    name: &str,
    body: &B,
) {
    if let Err(err) = connection.emit_signal(None::<&str>, OBJECT_PATH, INTERFACE, name, body) {
        tracing::warn!("failed to emit {name}: {err}");
    }
}

/// 입력 소스를 바꾼다. 입력기가 아직 입력 칸을 만난 적이 없으면 fcitx5의 Toggle이 아무 일도
/// 하지 않으므로, 현재 그룹의 다음 입력기를 직접 고른다
fn toggle_input_method(connection: &blocking::Connection) {
    let (current, items) = input_methods(connection);
    let next = current
        .as_ref()
        .and_then(|current| items.iter().position(|item| item == current))
        .map(|index| items[(index + 1) % items.len()].clone())
        .or_else(|| items.get(1).cloned());
    let result = match next {
        Some(next) => fcitx(connection, "SetCurrentIM", &(next,)),
        None => fcitx(connection, "Toggle", &()),
    };
    if let Err(err) = result {
        tracing::warn!("failed to switch the input method: {err}");
    }
}

/// 지금 입력 소스와 지금 그룹의 입력 소스들. 입력기(fcitx5)가 없으면 둘 다 비어 있다
fn input_methods(connection: &blocking::Connection) -> (Option<String>, Vec<String>) {
    let current: Option<String> = fcitx(connection, "CurrentInputMethod", &())
        .ok()
        .and_then(|reply| reply.body().deserialize::<String>().ok());
    let group: Option<String> = fcitx(connection, "CurrentInputMethodGroup", &())
        .ok()
        .and_then(|reply| reply.body().deserialize::<String>().ok());
    let items: Vec<String> = group
        .and_then(|group| fcitx(connection, "InputMethodGroupInfo", &(group,)).ok())
        .and_then(|reply| {
            reply
                .body()
                .deserialize::<(String, Vec<(String, String)>)>()
                .ok()
        })
        .map(|(_layout, items)| items.into_iter().map(|(name, _)| name).collect())
        .unwrap_or_default();
    (current, items)
}

fn fcitx<B: serde::Serialize + DynamicType>(
    connection: &blocking::Connection,
    method: &str,
    body: &B,
) -> zbus::Result<Message> {
    connection.call_method(
        Some(FCITX_NAME),
        FCITX_PATH,
        Some(FCITX_INTERFACE),
        method,
        body,
    )
}

struct Api {
    snapshot: Arc<Mutex<Snapshot>>,
    requests: Mutex<LoopSender<Request>>,
    /// 마지막으로 받은 SelectScreenshotArea의 번호 (셸의 단조 시계)
    area_serial: AtomicU64,
}

impl Api {
    fn request(&self, request: Request) -> fdo::Result<()> {
        self.requests
            .lock()
            .unwrap()
            .send(request)
            .map_err(|_| fdo::Error::Failed("the compositor is shutting down".into()))
    }

    fn output(&self, name: &str) -> fdo::Result<OutputInfo> {
        self.snapshot
            .lock()
            .unwrap()
            .outputs
            .iter()
            .find(|output| output.name == name)
            .cloned()
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("no output named {name}")))
    }
}

/// 에이전트 전용 메서드는 buntd-agent만 부른다. 키와 포인터를 넣고 모든 창 제목을 읽기 때문이다
async fn check_agent(connection: &zbus::Connection, header: &Header<'_>) -> fdo::Result<()> {
    check_program(connection, header, AGENT_PATH).await
}

/// 부른 프로그램이 `path`인지 본다. 경로가 아니라 파일(장치·inode)을 견준다: 사용자 이름공간에서
/// 다른 파일을 그 경로에 bind mount하면 /proc/<pid>/exe의 경로는 같게 보인다
async fn check_program(
    connection: &zbus::Connection,
    header: &Header<'_>,
    path: &str,
) -> fdo::Result<()> {
    let denied = || fdo::Error::AccessDenied(format!("only {path} may call this"));
    let sender = header.sender().ok_or_else(denied)?;
    let pid = fdo::DBusProxy::new(connection)
        .await?
        .get_connection_unix_process_id(sender.clone().into())
        .await?;
    match (
        std::fs::metadata(format!("/proc/{pid}/exe")),
        std::fs::metadata(path),
    ) {
        (Ok(running), Ok(program))
            if running.dev() == program.dev() && running.ino() == program.ino() =>
        {
            Ok(())
        }
        _ => Err(denied()),
    }
}

/// 셸 전용 메서드(최소화한 창의 그림, 앱 전환 창, 스크린샷, 로그아웃, 앱 목록, 강제 종료)는 컴포지터가 띄운
/// 셸 프로세스만 부른다. 같은 사용자의 다른 프로그램이 다른 앱 창의 그림을 읽거나 세션을 끝내거나 앱을 죽이는
/// 데 쓰지 못하게 한다. 실행 파일만 견주면 같은 사용자가 LD_PRELOAD를 주고 띄운 bunt-shell도 통과한다
async fn check_shell(
    connection: &zbus::Connection,
    header: &Header<'_>,
    shell_pid: u32,
) -> fdo::Result<()> {
    let denied = || {
        fdo::Error::AccessDenied("only the shell started by the compositor may call this".into())
    };
    let sender = header.sender().ok_or_else(denied)?;
    let pid = fdo::DBusProxy::new(connection)
        .await?
        .get_connection_unix_process_id(sender.clone().into())
        .await?;
    if shell_pid != 0 && pid == shell_pid {
        Ok(())
    } else {
        Err(denied())
    }
}

/// 누를 점이 수인지
fn check_point(x: f64, y: f64) -> fdo::Result<()> {
    if x.is_finite() && y.is_finite() {
        Ok(())
    } else {
        Err(fdo::Error::InvalidArgs("x and y must be numbers".into()))
    }
}

/// 휠을 돌릴 점이 수이고 눈금 수가 MAX_NOTCHES 안인지
fn check_wheel(x: f64, y: f64, dx: f64, dy: f64) -> fdo::Result<()> {
    if [x, y, dx, dy].iter().all(|value| value.is_finite())
        && dx.abs() <= MAX_NOTCHES
        && dy.abs() <= MAX_NOTCHES
    {
        Ok(())
    } else {
        Err(fdo::Error::InvalidArgs(format!(
            "x and y must be numbers, dx and dy at most {MAX_NOTCHES} notches"
        )))
    }
}

/// 키 이름들 (PressKeys, PressKeysOn)
fn parse_chords(keys: &[String]) -> fdo::Result<Vec<Chord>> {
    keys.iter()
        .map(|key| parse_chord(key))
        .collect::<Result<Vec<_>, _>>()
        .map_err(fdo::Error::InvalidArgs)
}

/// "ctrl+s", "shift+Tab", "Return" 같은 키 이름. 수정 키는 ctrl, shift, alt(option), super(cmd)다
fn parse_chord(text: &str) -> Result<Chord, String> {
    let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let key = parts
        .pop()
        .filter(|key| !key.is_empty())
        .ok_or("empty key")?;
    let modifiers = parts
        .iter()
        .map(|name| match name.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Ok(xkb::Keysym::Control_L),
            "shift" => Ok(xkb::Keysym::Shift_L),
            "alt" | "option" => Ok(xkb::Keysym::Alt_L),
            "super" | "cmd" | "meta" | "logo" => Ok(xkb::Keysym::Super_L),
            other => Err(format!("unknown modifier {other:?}")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let name = match key.to_ascii_lowercase().as_str() {
        "enter" => "Return",
        "esc" => "Escape",
        "del" => "Delete",
        "pageup" => "Prior",
        "pagedown" => "Next",
        _ => key,
    };
    let key = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
    if key.raw() == 0 {
        return Err(format!("unknown key {name:?}"));
    }
    Ok(Chord { modifiers, key })
}

#[interface(name = "org.buntos.Compositor1")]
impl Api {
    /// 연결된 출력 목록
    fn get_outputs(&self) -> Vec<HashMap<String, Value<'static>>> {
        let snapshot = self.snapshot.lock().unwrap();
        snapshot
            .outputs
            .iter()
            .map(|output| {
                HashMap::from([
                    ("name".to_owned(), Value::from(output.name.clone())),
                    (
                        "description".to_owned(),
                        Value::from(output.description.clone()),
                    ),
                    ("builtin".to_owned(), Value::from(output.builtin)),
                    ("width".to_owned(), Value::from(output.width)),
                    ("height".to_owned(), Value::from(output.height)),
                    ("refresh".to_owned(), Value::from(output.refresh)),
                    ("scale".to_owned(), Value::from(output.scale)),
                    ("modes".to_owned(), Value::new(output.modes.clone())),
                    ("scales".to_owned(), Value::new(output.scales.clone())),
                    (
                        "preferred-scale".to_owned(),
                        Value::from(output.preferred_scale),
                    ),
                    (
                        "physical-width".to_owned(),
                        Value::from(output.physical_width),
                    ),
                    (
                        "physical-height".to_owned(),
                        Value::from(output.physical_height),
                    ),
                    ("x".to_owned(), Value::from(output.x)),
                    ("y".to_owned(), Value::from(output.y)),
                    (
                        "logical-width".to_owned(),
                        Value::from(output.logical_width),
                    ),
                    (
                        "logical-height".to_owned(),
                        Value::from(output.logical_height),
                    ),
                    ("primary".to_owned(), Value::from(output.primary)),
                ])
            })
            .collect()
    }

    /// 출력의 모드를 바꾸고 다음 로그인에도 쓴다. 모드 목록에 없는 값이면 오류
    fn set_output_mode(
        &self,
        name: &str,
        width: i32,
        height: i32,
        refresh: i32,
    ) -> fdo::Result<()> {
        let output = self.output(name)?;
        if !output.modes.contains(&(width, height, refresh)) {
            return Err(fdo::Error::InvalidArgs(format!(
                "{name} has no mode {width}x{height}@{refresh}"
            )));
        }
        self.request(Request::OutputMode {
            name: name.to_owned(),
            width,
            height,
            refresh,
        })
    }

    /// 출력의 배율을 바꾸고 다음 로그인에도 쓴다. 고를 수 있는 배율이 아니면 오류
    fn set_output_scale(&self, name: &str, scale: f64) -> fdo::Result<()> {
        let output = self.output(name)?;
        let Some(&scale) = output
            .scales
            .iter()
            .find(|allowed| (*allowed - scale).abs() < 0.001)
        else {
            return Err(fdo::Error::InvalidArgs(format!(
                "{name} does not support scale {scale}"
            )));
        };
        self.request(Request::OutputScale {
            name: name.to_owned(),
            scale,
        })
    }

    /// 화면 배치에서 출력을 옮긴다 (논리 좌표, GetOutputs의 x·y와 같은 틀). 컴포지터가 다른 화면에
    /// 맞닿고 겹치지 않는 가장 가까운 자리로 맞추고, 다음 로그인에도 쓴다
    fn set_output_position(&self, name: &str, x: i32, y: i32) -> fdo::Result<()> {
        self.output(name)?;
        self.request(Request::OutputPosition {
            name: name.to_owned(),
            x,
            y,
        })
    }

    /// 주 디스플레이를 고른다: 메뉴 막대와 Dock이 옮겨 가고 새 창이 그 화면에 뜬다. 다음 로그인에도 쓴다
    fn set_primary_output(&self, name: &str) -> fdo::Result<()> {
        self.output(name)?;
        self.request(Request::PrimaryOutput {
            name: name.to_owned(),
        })
    }

    /// 에이전트 전용: 키보드 포커스를 가진 앱이 글 입력(text-input-v3)을 켜 두었는지. 켜져 있으면
    /// TypeText가 글을 통째로 확정한다. 에이전트는 글 칸에 포커스를 준 뒤 이것이 켜지기를 기다린다
    async fn text_input_active(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<bool, AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::TextInput(reply)))?;
        answer(receiver)
    }

    /// 에이전트 전용: 창 목록 (pid, 앱 ID, 제목, x, y, 너비, 높이, 키보드 포커스). 쌓인 순서(아래부터)다
    #[allow(clippy::type_complexity)]
    async fn get_windows(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<Vec<(u32, String, String, i32, i32, i32, i32, bool)>, AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::Windows(reply)))?;
        let windows = answer(receiver)?;
        Ok(windows
            .into_iter()
            .map(|window| {
                (
                    window.pid,
                    window.app_id,
                    window.title,
                    window.x,
                    window.y,
                    window.width,
                    window.height,
                    window.focused,
                )
            })
            .collect())
    }

    /// 에이전트 전용: 그 pid의 창을 앞으로 가져와 키보드 포커스를 준다. 제목이 같은 창을 먼저 고르고,
    /// 없으면 맨 위 창이다. 창이 없으면 false
    async fn activate_window(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        title: String,
    ) -> Result<bool, AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::Activate { pid, title, reply }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 키보드 포커스에 키를 차례로 누른다 ("ctrl+a", "BackSpace", "Return").
    /// 컴포지터 단축키는 거치지 않는다
    async fn press_keys(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        keys: Vec<String>,
    ) -> Result<(), AgentError> {
        check_agent(connection, &header).await?;
        let chords = parse_chords(&keys)?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::Keys { chords, reply }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 글을 친다. 키보드 포커스를 가진 앱이 글 입력(text-input-v3)을 켜 두었으면
    /// 입력기가 확정하듯 통째로 넣는다("text-input"). 한글 같은 글자도 되고 입력기가 한글 모드여도 글이
    /// 바뀌지 않는다. 아니면 글자마다 키를 친다("keys", 지금 키 배열에 있는 글자만)
    async fn type_text(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        text: String,
    ) -> Result<String, AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::Type { text, reply }))?;
        Ok(match answer(receiver)? {
            Typed::TextInput => "text-input",
            Typed::Keys => "keys",
        }
        .into())
    }

    /// 에이전트 전용: 논리 좌표 (x, y)로 포인터를 옮겨 누른다. button은 linux 번호(왼쪽 272)다
    async fn click(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        x: f64,
        y: f64,
        button: u32,
    ) -> Result<(), AgentError> {
        check_agent(connection, &header).await?;
        check_point(x, y)?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::Click {
            x,
            y,
            button,
            reply,
        }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 논리 좌표 (x, y)로 포인터를 옮겨 휠을 돌린다. dx, dy는 휠 눈금 수이고
    /// 오른쪽·아래가 +다(눈금 하나는 실제 휠의 한 칸)
    async fn scroll(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    ) -> Result<(), AgentError> {
        check_agent(connection, &header).await?;
        check_wheel(x, y, dx, dy)?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::Scroll {
            x,
            y,
            dx,
            dy,
            reply,
        }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 키보드 포커스를 가진 앱의 켜진 글 입력(text-input-v3)에 글을 확정한다. 켜진 글
    /// 입력이 없으면 아무것도 치지 않고 false다. TypeText와 달리 키로 바꿔 치지 않으므로, 포커스가 글
    /// 칸을 벗어났을 때 키가 문서로 가 단축키가 도는 일이 없다
    async fn commit_text(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        text: String,
    ) -> Result<bool, AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::Commit { text, reply }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 그 pid의 창(제목이 같은 것 먼저)만 따로 그린 PNG. (너비, 높이, 배율, PNG)이고
    /// 창 영역의 왼쪽 위가 (0, 0), 픽셀은 그 창이 있는 출력의 물리 픽셀이다. 다른 창, 셸, 커서는 들지
    /// 않는다. ClickWindow가 이 픽셀 좌표를 받는다
    async fn capture_window(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        title: String,
    ) -> Result<(u32, u32, f64, Vec<u8>), AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::Capture { pid, title, reply }))?;
        let (image, scale) = answer_within(receiver, CAPTURE_REPLY)?;
        let mut png = Vec::new();
        write_png(&image, &mut png)
            .map_err(|err| fdo::Error::Failed(format!("cannot make the PNG: {err}")))?;
        Ok((image.width, image.height, scale, png))
    }

    /// 에이전트 전용: 그 pid의 창(제목이 같은 것 먼저) 안의 (x, y)를 누른다. x, y는 CaptureWindow
    /// 그림의 픽셀이다. 창이 앞에 없으면 먼저 가져온다. 창 밖이거나 그 점 위에 다른 것(그 창의 대화
    /// 상자, 다른 창, Dock·메뉴 막대)이 있으면 누르지 않는다. 누른 화면의 논리 좌표를 돌려준다
    #[allow(clippy::too_many_arguments)]
    async fn click_window(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        title: String,
        x: f64,
        y: f64,
        button: u32,
    ) -> Result<(f64, f64), AgentError> {
        check_agent(connection, &header).await?;
        check_point(x, y)?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::ClickWindow {
            pid,
            title,
            x,
            y,
            button,
            reply,
        }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 레이어 표면(셸의 메뉴 막대, Dock, 모든 앱 패널 등) 목록 (pid, 레이어 이름, x, y, 너비,
    /// 높이, 그 출력의 배율). 출력마다 아래층부터 쌓인 순서다. 사람만 답하는 창(관리자 인증, Wi-Fi 암호,
    /// Bluetooth 페어링)은 들지 않는다
    #[allow(clippy::type_complexity)]
    async fn get_layers(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> Result<Vec<(u32, String, i32, i32, i32, i32, f64)>, AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::Layers(reply)))?;
        let layers = answer(receiver)?;
        Ok(layers
            .into_iter()
            .map(|layer| {
                (
                    layer.pid,
                    layer.namespace,
                    layer.x,
                    layer.y,
                    layer.width,
                    layer.height,
                    layer.scale,
                )
            })
            .collect())
    }

    /// 에이전트 전용: 그 pid의 레이어 표면(이름이 같은 것) 안의 (x, y)를 누른다. x, y는 표면 기준 논리
    /// 좌표(셸 창의 접근성 좌표)이고, 그 표면의 열린 메뉴도 같은 좌표로 누른다. 사람만 답하는 창은 거절하고,
    /// 그 점에서 포인터가 그 표면이나 그 메뉴에 가지 않으면(자동으로 숨은 막대, 다른 표면에 가림) 누르지
    /// 않는다. 누른 화면의 논리 좌표를 돌려준다
    #[allow(clippy::too_many_arguments)]
    async fn click_layer(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        namespace: String,
        x: f64,
        y: f64,
        button: u32,
    ) -> Result<(f64, f64), AgentError> {
        check_agent(connection, &header).await?;
        check_point(x, y)?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::ClickLayer {
            pid,
            namespace,
            x,
            y,
            button,
            reply,
        }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 그 pid의 레이어 표면(이름이 같은 것) 안의 (x, y)로 포인터를 옮겨 휠을 돌린다. x, y는
    /// ClickLayer와 같은 표면 기준 논리 좌표이고, dx, dy는 Scroll과 같은 휠 눈금 수다. 그 점에서 포인터가 그
    /// 표면이나 그 열린 메뉴에 가지 않으면(자동으로 숨은 막대, 다른 표면에 가림) 돌리지 않는다. 셸 표면은
    /// 창 목록에 없어 Scroll의 자리를 창에서 셈할 수 없었다
    #[allow(clippy::too_many_arguments)]
    async fn scroll_layer(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        namespace: String,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    ) -> Result<(), AgentError> {
        check_agent(connection, &header).await?;
        check_wheel(x, y, dx, dy)?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::ScrollLayer {
            pid,
            namespace,
            x,
            y,
            dx,
            dy,
            reply,
        }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 그 pid의 레이어 표면(이름이 같은 것)만 따로 그린 PNG. CaptureWindow와 같이 (너비, 높이,
    /// 배율, PNG)이고 표면의 왼쪽 위가 (0, 0)이다. 다른 표면과 창은 들지 않고, 표면 밖으로 나온 열린 메뉴는
    /// 잘린다. 사람만 답하는 창과 화면 키보드는 거절한다
    async fn capture_layer(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        namespace: String,
    ) -> Result<(u32, u32, f64, Vec<u8>), AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::CaptureLayer {
            pid,
            namespace,
            reply,
        }))?;
        let (image, scale) = answer_within(receiver, CAPTURE_REPLY)?;
        let mut png = Vec::new();
        write_png(&image, &mut png)
            .map_err(|err| fdo::Error::Failed(format!("cannot make the PNG: {err}")))?;
        Ok((image.width, image.height, scale, png))
    }

    /// 에이전트 전용: 그 pid의 창(제목이 같은 것 먼저, 없으면 맨 위)이 키보드 포커스를 가졌을 때만 키를 차례로 누른다.
    /// 키 이름은 PressKeys와 같다. 포커스를 확인하고 키를 넣는 일은 컴포지터의 한 차례에 한다. 포커스가 그 창에 없으면
    /// (사람이 옮겼다) FocusMoved, 사람이 치는 중이면 UserActive, 사람이 AI 제어를 멈췄으면 Paused로 거절하고 아무것도
    /// 보내지 않는다
    async fn press_keys_on(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        title: String,
        keys: Vec<String>,
    ) -> Result<(), AgentError> {
        check_agent(connection, &header).await?;
        let chords = parse_chords(&keys)?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::KeysOn {
            pid,
            title,
            chords,
            reply,
        }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 그 창이 키보드 포커스를 가졌을 때만 글을 친다. 길과 답("text-input" 또는 "keys")은 TypeText와 같고,
    /// 거절은 PressKeysOn과 같다
    async fn type_text_on(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        title: String,
        text: String,
    ) -> Result<String, AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::TypeOn {
            pid,
            title,
            text,
            reply,
        }))?;
        Ok(match answer(receiver)? {
            Typed::TextInput => "text-input",
            Typed::Keys => "keys",
        }
        .into())
    }

    /// 에이전트 전용: 그 창이 키보드 포커스를 가졌을 때만 켜진 글 입력에 글을 확정한다. 켜진 글 입력이 없으면 false다
    /// (CommitText와 같다). 거절은 PressKeysOn과 같다
    async fn commit_text_on(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        title: String,
        text: String,
    ) -> Result<bool, AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::CommitOn {
            pid,
            title,
            text,
            reply,
        }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 그 창 안의 (x, y)를 누른다. x, y는 창 기준 논리 좌표다: 창 영역(xdg 창 영역)의 왼쪽 위가 (0, 0)이고
    /// AT-SPI GetExtents(COORD_TYPE_WINDOW)와 같은 틀이다. 그 창의 열린 메뉴는 창 밖이어도 누른다. 키보드 포커스가 그 창에
    /// 없으면 먼저 앞으로 가져온다(ClickWindow와 같다). 그 점에서 포인터가 그 창에 가지 않으면(창 밖, 다른 창·막대에 가림)
    /// 누르지 않는다. 사람이 포인터를 쓰는 중이면, 포커스를 옮겨야 할 때는 사람이 키보드를 쓰는 중이어도 UserActive로,
    /// 멈췄으면 Paused로 거절한다. 누른 화면의 논리 좌표를 돌려준다
    #[allow(clippy::too_many_arguments)]
    async fn click_on(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        title: String,
        x: f64,
        y: f64,
        button: u32,
    ) -> Result<(f64, f64), AgentError> {
        check_agent(connection, &header).await?;
        check_point(x, y)?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::ClickOn {
            pid,
            title,
            x,
            y,
            button,
            reply,
        }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 그 창 안의 (x, y)로 포인터를 옮겨 휠을 돌린다. 좌표는 ClickOn, 눈금은 Scroll과 같다. 창을 앞으로
    /// 가져오지 않고 돌리며, 그 점이 다른 창에 가렸거나 창이 내려져 있을 때만 가져온다. 포인터가 새 표면에 들어가 100ms
    /// 기다린 뒤 돌릴 때도 같은 확인을 다시 한다. 거절은 ClickOn과 같다
    #[allow(clippy::too_many_arguments)]
    async fn scroll_on(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        title: String,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    ) -> Result<(), AgentError> {
        check_agent(connection, &header).await?;
        check_wheel(x, y, dx, dy)?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::ScrollOn {
            pid,
            title,
            x,
            y,
            dx,
            dy,
            reply,
        }))?;
        answer(receiver)
    }

    /// 셸과 에이전트 전용: AI 제어 상태 (멈췄는지, 활동 중인지, AI 이름, 대상 창의 pid·앱 ID·제목). 활동 중은 마지막
    /// ReportAgentActivity 뒤 5초 동안이다. 활동이 끝난 뒤에도 마지막 AI와 대상은 그대로 알린다
    async fn get_agent_state(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<(bool, bool, String, u32, String, String)> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        if check_shell(connection, &header, shell_pid).await.is_err() {
            check_agent(connection, &header).await.map_err(|_| {
                fdo::Error::AccessDenied(format!(
                    "only the shell started by the compositor or {AGENT_PATH} may call this"
                ))
            })?;
        }
        Ok(agent_state(self.snapshot.lock().unwrap().agent.clone()))
    }

    /// 셸 전용: 사람이 메뉴 막대의 AI 표시에서 AI 제어를 멈추거나(true) 다시 한다(false). 멈춘 동안 에이전트의 입력과 창
    /// 활성화는 Paused로 거절한다. 단축키(agent.pause)로도 바꾼다
    async fn set_agent_paused(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        paused: bool,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        self.request(Request::AgentPaused(paused))
    }

    /// 에이전트 전용: 동작을 시작할 때 AI 클라이언트의 이름과 대상 창(pid, 제목)을 알린다. 컴포지터가 그 창의 앱 ID를
    /// 채우고, 5초 동안 활동 중으로 알린다(AgentStateChanged). 멈춘 동안에도 받는다: 사람이 무엇이 읽는지 본다
    async fn report_agent_activity(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        client: String,
        pid: u32,
        title: String,
    ) -> Result<(), AgentError> {
        check_agent(connection, &header).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::Activity {
            client,
            pid,
            title,
            reply,
        }))?;
        answer(receiver)
    }

    /// 에이전트 전용: 그 창 기준 논리 사각형(ClickOn과 같은 틀)을 AI 색 둥근 테두리로 1.2초 보인다. 테두리는 창을 따라
    /// 움직이고, 입력을 받지 않으며, CaptureWindow에 들지 않는다. 창 밖으로 나간 부분은 그리지 않는다. 잠긴 동안, 사람만
    /// 답하는 창이 떠 있는 동안, 멈춘 동안은 거절한다
    #[allow(clippy::too_many_arguments)]
    async fn show_agent_target(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
        title: String,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Result<(), AgentError> {
        check_agent(connection, &header).await?;
        let within = |value: i32| (-MAX_TARGET..=MAX_TARGET).contains(&value);
        if width <= 0 || height <= 0 || ![x, y, width, height].into_iter().all(within) {
            return Err(fdo::Error::InvalidArgs(format!(
                "the rectangle needs a size and coordinates within {MAX_TARGET} (got {x}, {y}, \
                 {width}x{height})"
            ))
            .into());
        }
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Agent(AgentRequest::ShowTarget {
            pid,
            title,
            x,
            y,
            width,
            height,
            reply,
        }))?;
        answer(receiver)
    }

    /// AI 제어 상태가 바뀌었다 (GetAgentState와 같은 값): 멈췄거나 다시 했고, 활동이 시작했거나 대상이 바뀌었거나 마지막
    /// 알림 뒤 5초가 지나 끝났다
    #[zbus(signal)]
    async fn agent_state_changed(
        emitter: &SignalEmitter<'_>,
        paused: bool,
        active: bool,
        client: &str,
        pid: u32,
        app_id: &str,
        title: &str,
    ) -> zbus::Result<()>;

    /// 키보드 포커스: (클라이언트 pid, 앱 ID나 레이어 이름, 창 제목, 레이어 표면인지).
    /// 포커스가 없으면 pid가 0이다
    fn get_focus(&self) -> (u32, String, String, bool) {
        let focus = self
            .snapshot
            .lock()
            .unwrap()
            .focus
            .clone()
            .unwrap_or_default();
        (focus.pid, focus.app_id, focus.title, focus.layer)
    }

    /// (반복 시작까지 ms, 초당 반복 횟수)
    fn get_keyboard_repeat(&self) -> (u32, u32) {
        let snapshot = self.snapshot.lock().unwrap();
        (snapshot.repeat_delay, snapshot.repeat_rate)
    }

    /// 키 반복을 바꾸고 다음 로그인에도 쓴다. 횟수가 0이면 반복하지 않는다
    fn set_keyboard_repeat(&self, delay_ms: u32, rate: u32) -> fdo::Result<()> {
        if !(100..=3000).contains(&delay_ms) || rate > 100 {
            return Err(fdo::Error::InvalidArgs(format!(
                "repeat delay must be 100..=3000 ms and rate at most 100 (got {delay_ms}, {rate})"
            )));
        }
        self.request(Request::KeyboardRepeat {
            delay: delay_ms,
            rate,
        })
    }

    /// 마우스 설정: (이동 속도 -1~1, 자연스러운 스크롤, 보조 클릭을 왼쪽 단추로, 스크롤 속도 배수,
    /// 커서 크기 논리 픽셀)
    fn get_pointer(&self) -> (f64, bool, bool, f64, u32) {
        let pointer = self.snapshot.lock().unwrap().pointer;
        (
            pointer.speed,
            pointer.natural_scroll,
            pointer.left_handed,
            pointer.scroll_speed,
            pointer.cursor_size,
        )
    }

    /// 마우스 설정을 바꾸고 다음 로그인에도 쓴다. 연결된 장치와 나중에 연결하는 장치에 모두 쓴다
    fn set_pointer(
        &self,
        speed: f64,
        natural_scroll: bool,
        left_handed: bool,
        scroll_speed: f64,
        cursor_size: u32,
    ) -> fdo::Result<()> {
        let (min_size, max_size) = cursor::SIZE_RANGE;
        if !(-1.0..=1.0).contains(&speed)
            || !(0.25..=4.0).contains(&scroll_speed)
            || !(min_size..=max_size).contains(&cursor_size)
        {
            return Err(fdo::Error::InvalidArgs(format!(
                "speed must be -1..=1, scroll speed 0.25..=4 and cursor size \
                 {min_size}..={max_size} (got {speed}, {scroll_speed}, {cursor_size})"
            )));
        }
        self.request(Request::Pointer(PointerPrefs {
            speed,
            natural_scroll,
            left_handed,
            scroll_speed,
            cursor_size,
        }))
    }

    /// 트랙패드 설정: (탭하여 클릭하기, 보조 클릭 "two-fingers" 또는 "bottom-right", 이동 속도 -1~1,
    /// 자연스러운 스크롤). 자연스러운 스크롤은 macOS처럼 마우스와 같은 값이다
    fn get_touchpad(&self) -> (bool, String, f64, bool) {
        let snapshot = self.snapshot.lock().unwrap();
        let touchpad = snapshot.touchpad;
        (
            touchpad.tap_to_click,
            touchpad.secondary_click.name().to_owned(),
            touchpad.speed,
            snapshot.pointer.natural_scroll,
        )
    }

    /// 트랙패드 설정을 바꾸고 다음 로그인에도 쓴다. 연결된 트랙패드와 나중에 연결하는 트랙패드에 모두
    /// 쓴다. 자연스러운 스크롤은 마우스 설정에도 쓴다
    fn set_touchpad(
        &self,
        tap_to_click: bool,
        secondary_click: &str,
        speed: f64,
        natural_scroll: bool,
    ) -> fdo::Result<()> {
        let Some(secondary_click) = SecondaryClick::from_name(secondary_click) else {
            return Err(fdo::Error::InvalidArgs(format!(
                "secondary click must be two-fingers or bottom-right (got {secondary_click})"
            )));
        };
        if !(-1.0..=1.0).contains(&speed) {
            return Err(fdo::Error::InvalidArgs(format!(
                "speed must be -1..=1 (got {speed})"
            )));
        }
        self.request(Request::Touchpad {
            prefs: TouchpadPrefs {
                tap_to_click,
                secondary_click,
                speed,
            },
            natural_scroll,
        })
    }

    /// 연결된 포인터 장치. 장치마다 name(s), vendor(u), product(u), bus(s: usb, bluetooth 등.
    /// 모르면 빈 문자열), touchpad(b)
    fn get_pointer_devices(&self) -> Vec<HashMap<String, Value<'static>>> {
        let snapshot = self.snapshot.lock().unwrap();
        snapshot
            .pointer_devices
            .iter()
            .map(|device| {
                HashMap::from([
                    ("name".to_owned(), Value::from(device.name.clone())),
                    ("vendor".to_owned(), Value::from(device.vendor)),
                    ("product".to_owned(), Value::from(device.product)),
                    ("bus".to_owned(), Value::from(device.bus.clone())),
                    ("touchpad".to_owned(), Value::from(device.touchpad)),
                ])
            })
            .collect()
    }

    /// 셸이 메뉴 막대와 Dock 설정을 알린다 (org.buntos.shell의 menu-bar-autohide, dock-autohide,
    /// menu-bar-background). 가리기 값은 never, fullscreen, maximized, always다.
    /// 최대화·전체 화면 창이 채우는 영역과 메뉴 막대 흐림이 바뀐다. 다음 로그인에는 셸이 다시 알린다
    fn set_panels(
        &self,
        menu_bar_autohide: &str,
        dock_autohide: &str,
        menu_bar_background: bool,
    ) -> fdo::Result<()> {
        let parse = |value: &str| {
            Autohide::parse(value).ok_or_else(|| {
                fdo::Error::InvalidArgs(format!(
                    "autohide must be never, fullscreen, maximized or always (got {value})"
                ))
            })
        };
        self.request(Request::Panels(Panels {
            menu_bar: parse(menu_bar_autohide)?,
            dock: parse(dock_autohide)?,
            menu_bar_background,
        }))
    }

    /// 최소화한 창 (먼저 내린 창이 앞). 셸만 부른다. 항목마다 (번호, 앱 ID, 제목, 그림 너비, 높이,
    /// 픽셀): 픽셀은 알파를 미리 곱한 RGBA, 위 줄부터, 줄 너비는 너비 × 4다. 그림이 없으면 너비와
    /// 높이가 0이다. 그림이 커서 a{sv}(바이트마다 variant)로 보내지 않는다
    async fn get_minimized_windows(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<Vec<(u32, String, String, u32, u32, Vec<u8>)>> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        let minimized = self.snapshot.lock().unwrap().minimized.clone();
        Ok(minimized
            .into_iter()
            .map(|window| {
                let (width, height, pixels) = window
                    .thumbnail
                    .map(|image| (image.width, image.height, image.rgba.clone()))
                    .unwrap_or_default();
                (
                    window.id,
                    window.app_id,
                    window.title,
                    width,
                    height,
                    pixels,
                )
            })
            .collect())
    }

    /// 최소화한 창(GetMinimizedWindows의 id)을 제자리에 놓고 포커스를 준다. 셸만 부른다
    async fn restore_minimized(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        id: u32,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        self.request(Request::RestoreMinimized(id))
    }

    /// 셸이 시스템 설정의 "최소화된 윈도우 애니메이션"(org.buntos.shell의 minimize-effect)을 알린다.
    /// `effect`는 genie(지니 효과), scale(크기 조절 효과)이다. 다음 로그인에는 셸이 다시 알린다. 셸만 부른다
    async fn set_minimize_effect(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        effect: &str,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        let effect = Effect::parse(effect).ok_or_else(|| {
            fdo::Error::InvalidArgs(format!("effect must be genie or scale (got {effect})"))
        })?;
        self.request(Request::MinimizeEffect(effect))
    }

    /// 셸이 Dock의 최소화 칸 자리를 알린다: 항목마다 (최소화 번호(GetMinimizedWindows의 id), x, y, 너비,
    /// 높이)이고 Dock 표면 안의 논리 좌표다. 최소화 효과가 창을 이 칸으로 보내고 이 칸에서 꺼낸다. 칸을
    /// 바꿀 때마다 모두 다시 보낸다. 크기가 없는 칸은 버리고 MAX_SLOTS개까지만 받는다. 셸만 부른다
    async fn set_minimized_slots(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        slots: Vec<(u32, i32, i32, i32, i32)>,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        // 화면 좌표에 더해도 넘치지 않게 잘라 둔다
        let coordinate =
            |value: i32| value.clamp(-minimize::MAX_COORDINATE, minimize::MAX_COORDINATE);
        let slots = slots
            .into_iter()
            .filter(|&(_, _, _, width, height)| width > 0 && height > 0)
            .take(minimize::MAX_SLOTS)
            .map(|(id, x, y, width, height)| {
                let size = (
                    width.min(minimize::MAX_COORDINATE),
                    height.min(minimize::MAX_COORDINATE),
                );
                (
                    id,
                    Rectangle::new((coordinate(x), coordinate(y)).into(), size.into()),
                )
            })
            .collect();
        self.request(Request::MinimizedSlots(slots))
    }

    /// 셸의 앱 전환 창에서 포인터로 가리킨 앱(AppSwitcherChanged의 차례). `activate`면 전환을 마치고
    /// 그 앱으로 바꾼다. 셸만 부른다
    async fn select_switcher_app(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        index: u32,
        activate: bool,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        self.request(Request::SelectSwitcher { index, activate })
    }

    /// 셸이 스크린샷 옵션을 알린다 (⇧⌘5의 옵션). `location`은 pictures, desktop, documents,
    /// clipboard다. `thumbnail`이면 저장한 뒤 ScreenshotSaved를 보내고(셸이 미리 보기를 띄운다),
    /// 아니면 알림을 띄운다. 셸만 부른다
    async fn set_screenshot_options(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        location: &str,
        thumbnail: bool,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        let location = screenshot::Location::parse(location).ok_or_else(|| {
            fdo::Error::InvalidArgs(format!(
                "location must be pictures, desktop, documents or clipboard (got {location})"
            ))
        })?;
        self.request(Request::ScreenshotOptions(screenshot::Options {
            location,
            thumbnail,
        }))
    }

    /// ⇧⌘5 도구 막대의 찍기. `mode`는 screen(`delay`초 뒤에 포인터가 있는 화면), area(SelectScreenshotArea로
    /// 띄워 고친 선택 영역. 띄운 적이 없으면 끌어서 고른다), window(눌러서 고른 창)다. 영역과 창은 고른 뒤
    /// `delay`초 기다린다. 셸만 부른다
    async fn screenshot(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        mode: &str,
        delay: u32,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        let mode = screenshot::Mode::parse(mode).ok_or_else(|| {
            fdo::Error::InvalidArgs(format!("mode must be screen, area or window (got {mode})"))
        })?;
        self.request(Request::Screenshot {
            mode,
            delay: delay.min(60),
        })
    }

    /// ⇧⌘5 도구 막대의 기록. `mode`는 screen(포인터가 있는 화면 전체), area(SelectScreenshotArea로 띄워
    /// 고친 선택 영역)이고 `delay`초 뒤부터 기록한다. 기록을 시작하면 RecordingChanged(true)를, StopRecording으로
    /// 멈추고 파일을 마무리하면 RecordingChanged(false)와 RecordingSaved(플로팅 썸네일을 켰을 때) 또는 알림을
    /// 보낸다. 셸만 부른다
    async fn record(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        mode: &str,
        delay: u32,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        let mode = recording::Mode::parse(mode).ok_or_else(|| {
            fdo::Error::InvalidArgs(format!("mode must be screen or area (got {mode})"))
        })?;
        self.request(Request::Record {
            mode,
            delay: delay.min(60),
        })
    }

    /// 화면 기록을 멈춘다 (메뉴 막대의 기록 중단). 기록 중이 아니면 아무것도 하지 않는다. 셸만 부른다
    async fn stop_recording(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        self.request(Request::StopRecording)
    }

    /// 화면을 기록하는 중인지. 셸이 다시 뜨면 기록 중단 단추를 보일지 묻는다. 셸만 부른다
    async fn is_recording(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<bool> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        Ok(self.snapshot.lock().unwrap().recording)
    }

    /// ⇧⌘5 도구 막대의 선택 부분. `show`면 고칠 수 있는 선택 영역을 마지막으로 고른 자리(처음이면 포인터가
    /// 있는 화면 가운데)에 띄우고, 아니면 거둔다. 띄운 동안 안쪽을 끌면 옮기고 테두리·모서리를 끌면 크기를
    /// 바꾸며 바깥을 끌면 새로 고른다. 도구 막대는 영역 위에 남아 포인터와 키를 받고, 막대의 캡처
    /// (Screenshot의 area)가 그 영역을 찍는다. 막대가 사라지면 컴포지터가 거둔다. `serial`은 셸이 부를 때마다
    /// 늘리는 번호(단조 시계)이고, 그보다 작거나 같은 번호의 부름은 버린다. 셸만 부른다
    async fn select_screenshot_area(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        show: bool,
        serial: u64,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        // zbus는 메서드마다 따로 작업을 띄우므로 막대를 빨리 숨겼다 띄우면 거두기와 띄우기가 뒤바뀌어 닿을 수
        // 있다. 늦게 닿은 옛 부름은 버린다
        if self.area_serial.fetch_max(serial, Ordering::SeqCst) >= serial {
            return Ok(());
        }
        self.request(Request::ScreenshotArea(show))
    }

    /// 키보드 단축키 (표 순서). 항목마다 id(s), category(s), kind(s: key, switch),
    /// accelerator(s: GTK 가속기, 비면 키가 없다), default(s), enabled(b), default-enabled(b)
    fn get_shortcuts(&self) -> Vec<HashMap<String, Value<'static>>> {
        let snapshot = self.snapshot.lock().unwrap();
        snapshot
            .shortcuts
            .iter()
            .map(|info| {
                HashMap::from([
                    ("id".to_owned(), Value::from(info.id.clone())),
                    ("category".to_owned(), Value::from(info.category.clone())),
                    ("kind".to_owned(), Value::from(info.kind.clone())),
                    (
                        "accelerator".to_owned(),
                        Value::from(info.accelerator.clone()),
                    ),
                    ("default".to_owned(), Value::from(info.default.clone())),
                    ("enabled".to_owned(), Value::from(info.enabled)),
                    (
                        "default-enabled".to_owned(),
                        Value::from(info.default_enabled),
                    ),
                ])
            })
            .collect()
    }

    /// 단축키 하나를 바꾸고 다음 로그인에도 쓴다. 가속기가 비면 키를 지운다. 켜고 끄기만 하는
    /// 항목(kind switch)은 가속기를 보지 않는다. 켠 다른 항목이 같은 키를 쓰면 오류
    fn set_shortcut(&self, id: &str, accelerator: &str, enabled: bool) -> fdo::Result<()> {
        let accelerator = shortcuts::check(
            &self.snapshot.lock().unwrap().shortcuts,
            id,
            accelerator,
            enabled,
        )
        .map_err(fdo::Error::InvalidArgs)?;
        self.request(Request::Shortcut {
            id: id.to_owned(),
            accelerator,
            enabled,
        })
    }

    /// 한 묶음(category)의 단축키를 기본값으로 되돌린다. 빈 문자열이면 전부
    fn reset_shortcuts(&self, category: &str) -> fdo::Result<()> {
        if !category.is_empty() && !Category::ALL.iter().any(|known| known.id() == category) {
            return Err(fdo::Error::InvalidArgs(format!(
                "unknown shortcut category {category:?}"
            )));
        }
        self.request(Request::ResetShortcuts(category.to_owned()))
    }

    /// 화면을 잠근다 (macOS의 화면 잠금). 잠금은 잠금 화면에서 사람이 암호를 쳐야만 풀린다. 푸는 메서드는 없다
    fn lock(&self) -> fdo::Result<()> {
        self.request(Request::Session(SessionRequest::Lock))
    }

    /// 화면이 잠겼는지. 에이전트 데몬은 잠긴 동안 모든 요청을 거절한다
    fn get_locked(&self) -> bool {
        self.snapshot.lock().unwrap().locked
    }

    /// 셸 전용: 모든 앱 창에 닫기를 요청하고, 다 닫히면 세션을 끝낸다(로그인 화면으로 돌아간다). 10초 안에
    /// 닫히지 않는 창이 있으면 그만두고 알림으로 알린다. 잠긴 동안에는 하지 않는다
    async fn log_out(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        self.request(Request::Session(SessionRequest::LogOut))
    }

    /// 셸 전용: 창을 가진 앱 (pid, 앱 ID, 맨 위 창의 제목, 응답하는지). 맨 위 창의 앱이 앞이다. 부를 때마다 앱에
    /// 핑을 보내, 3초 넘게 답하지 않은 앱을 응답 없음으로 알린다 (응용 프로그램 강제 종료 창)
    async fn get_apps(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<Vec<(u32, String, String, bool)>> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Session(SessionRequest::Apps(reply)))?;
        let apps = receiver
            .recv_timeout(AGENT_REPLY)
            .map_err(|_| fdo::Error::Failed("the compositor did not answer".into()))?;
        Ok(apps
            .into_iter()
            .map(|app| (app.pid, app.app_id, app.title, app.responding))
            .collect())
    }

    /// 셸 전용: 그 pid의 앱을 강제 종료한다(SIGKILL). GetApps가 알린, 창을 가진 앱만 된다
    async fn force_quit(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        pid: u32,
    ) -> fdo::Result<()> {
        let shell_pid = self.snapshot.lock().unwrap().shell_pid;
        check_shell(connection, &header, shell_pid).await?;
        let (reply, receiver) = mpsc::channel();
        self.request(Request::Session(SessionRequest::ForceQuit { pid, reply }))?;
        receiver
            .recv_timeout(AGENT_REPLY)
            .map_err(|_| fdo::Error::Failed("the compositor did not answer".into()))?
            .map_err(fdo::Error::InvalidArgs)
    }

    /// 화면을 잠갔거나(true) 풀었다(false)
    #[zbus(signal)]
    async fn locked_changed(emitter: &SignalEmitter<'_>, locked: bool) -> zbus::Result<()>;

    /// 화면 기록을 시작했거나(true) 멈췄다(false)
    #[zbus(signal)]
    async fn recording_changed(emitter: &SignalEmitter<'_>, recording: bool) -> zbus::Result<()>;

    /// 화면 기록을 파일로 마무리한 뒤 보낸다 (플로팅 썸네일을 켰을 때). `preview`는 마지막 프레임의 PNG다
    #[zbus(signal)]
    async fn recording_saved(
        emitter: &SignalEmitter<'_>,
        path: &str,
        preview: &str,
    ) -> zbus::Result<()>;

    /// 단축키를 바꾼 뒤 보낸다
    #[zbus(signal)]
    async fn shortcuts_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// 창을 최소화하거나, 최소화한 창이 돌아오거나 닫힌 뒤 보낸다
    #[zbus(signal)]
    async fn minimized_windows_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// ⌘⇥로 앱을 고르는 동안 보낸다: 늘어놓을 앱(앱 ID, 최근 차례)과 고른 앱의 차례. ⌘를 떼거나
    /// 그만두면 빈 목록과 -1을 보낸다
    #[zbus(signal)]
    async fn app_switcher_changed(
        emitter: &SignalEmitter<'_>,
        apps: Vec<String>,
        selected: i32,
    ) -> zbus::Result<()>;

    /// 스크린샷을 파일로 저장한 뒤 보낸다 (플로팅 썸네일을 켰을 때). 셸이 화면 모서리에 미리 보기를 띄운다
    #[zbus(signal)]
    async fn screenshot_saved(emitter: &SignalEmitter<'_>, path: &str) -> zbus::Result<()>;

    /// 셸이 하는 단축키를 눌렀다 (launcher.show, launcher.dock-autohide, screenshot.toolbar)
    #[zbus(signal)]
    async fn shortcut_activated(emitter: &SignalEmitter<'_>, id: &str) -> zbus::Result<()>;

    /// 모드, 배율, 연결이 바뀐 뒤 보낸다
    #[zbus(signal)]
    async fn outputs_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// 포인터 장치를 연결하거나 뺀 뒤 보낸다
    #[zbus(signal)]
    async fn pointer_devices_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// 입력 모드(설계안 5.1절, input_mode.rs): "pointer"(마우스·트랙패드가 있다) 또는 "touch"(터치스크린만 있다).
    /// 붙은 입력 장치로 정한다. 셸은 터치 모드에서 누를 영역을 키우고 화면 키보드를 띄운다
    fn get_input_mode(&self) -> String {
        self.snapshot.lock().unwrap().input_mode.as_str().to_owned()
    }

    /// 입력 모드가 바뀐 뒤 보낸다. 모드가 그대로이면 장치가 붙고 떨어져도 보내지 않는다
    #[zbus(signal)]
    async fn input_mode_changed(emitter: &SignalEmitter<'_>, mode: &str) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_parse_modifiers_and_key_names() {
        assert_eq!(
            parse_chord("ctrl+shift+Tab").unwrap(),
            Chord {
                modifiers: vec![xkb::Keysym::Control_L, xkb::Keysym::Shift_L],
                key: xkb::Keysym::Tab,
            }
        );
        assert_eq!(parse_chord("enter").unwrap().key, xkb::Keysym::Return);
        assert_eq!(
            parse_chord("backspace").unwrap().key,
            xkb::Keysym::BackSpace
        );
        assert_eq!(
            parse_chord("cmd+a").unwrap().modifiers,
            [xkb::Keysym::Super_L]
        );
        assert!(parse_chord("hyper+a").is_err());
        assert!(parse_chord("notakey").is_err());
    }

    #[test]
    fn refusals_tell_the_agent_what_to_do() {
        let refusal = |why: Refused| {
            let (reply, receiver) = mpsc::channel::<Result<(), Refused>>();
            reply.send(Err(why)).unwrap();
            match answer(receiver).unwrap_err() {
                AgentError::Fdo(err) => err,
                other => panic!("{other:?}"),
            }
        };
        match refusal(Refused::Outside {
            width: 800,
            height: 600,
        }) {
            fdo::Error::InvalidArgs(message) => assert!(message.contains("800x600"), "{message}"),
            other => panic!("{other:?}"),
        }
        match refusal(Refused::Covered) {
            fdo::Error::Failed(message) => {
                assert!(message.contains("nothing was clicked"), "{message}")
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            refusal(Refused::AuthDialog),
            fdo::Error::AccessDenied(_)
        ));
        match refusal(Refused::Locked) {
            fdo::Error::AccessDenied(message) => {
                assert!(message.contains("screen is locked"), "{message}")
            }
            other => panic!("{other:?}"),
        }
        // 숨은 막대나 가려진 셸 표면은 누르지 않았다고 알린다
        match refusal(Refused::NotShown) {
            fdo::Error::Failed(message) => {
                assert!(message.contains("hide automatically"), "{message}");
                assert!(message.contains("nothing was clicked"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        // 창 기준 논리 좌표의 창 밖은 논리 크기로 알린다
        match refusal(Refused::OffWindow {
            width: 640,
            height: 480,
        }) {
            fdo::Error::InvalidArgs(message) => {
                assert!(message.contains("640x480 logical pixels"), "{message}");
                assert!(message.contains("nothing was sent"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        // 사람만 답하는 창에는 셸의 AI 제어 창도 있다
        match refusal(Refused::AuthDialog) {
            fdo::Error::AccessDenied(message) => {
                assert!(message.contains("AI control"), "{message}")
            }
            other => panic!("{other:?}"),
        }
        // 답이 없으면 기다린 뒤 실패한다
        let (_reply, receiver) = mpsc::channel::<Result<(), Refused>>();
        assert!(matches!(
            answer_within(receiver, Duration::from_millis(1)),
            Err(AgentError::Fdo(fdo::Error::Failed(_)))
        ));
    }

    /// 사람 우선 규칙의 거절은 계약의 D-Bus 오류 이름과 메시지로 간다. 데몬은 UserActive의 메시지에서 `in (\d+) ms`를
    /// 읽는다. 전부터 있던 거절은 fdo 이름 그대로다
    #[test]
    fn people_first_refusals_have_their_own_error_names() {
        use zbus::DBusError;

        let refused = |why: Refused| {
            let (reply, receiver) = mpsc::channel::<Result<(), Refused>>();
            reply.send(Err(why)).unwrap();
            let err = answer(receiver).unwrap_err();
            (
                err.name().to_string(),
                err.description().unwrap_or_default().to_string(),
            )
        };
        assert_eq!(
            refused(Refused::FocusMoved),
            (
                "org.buntos.Compositor1.Error.FocusMoved".to_string(),
                "the keyboard focus is not on that window any more (the person moved it); \
                 nothing was sent"
                    .to_string()
            )
        );
        assert_eq!(
            refused(Refused::UserActive { retry_ms: 1234 }),
            (
                "org.buntos.Compositor1.Error.UserActive".to_string(),
                "the person is using the computer; nothing was sent; try again in 1234 ms"
                    .to_string()
            )
        );
        assert_eq!(
            refused(Refused::Paused),
            (
                "org.buntos.Compositor1.Error.Paused".to_string(),
                "the person paused AI control; only the person can resume it".to_string()
            )
        );
        let (name, _) = refused(Refused::NoWindow);
        assert_eq!(name, "org.freedesktop.DBus.Error.Failed");
        let (name, _) = refused(Refused::Locked);
        assert_eq!(name, "org.freedesktop.DBus.Error.AccessDenied");
    }

    /// 셸과 화면 키보드가 쓰는 입력 모드 API를 진짜 세션 버스에서 본다: 서비스 스레드가 이름을 얻고,
    /// GetInputMode가 사본의 값을 "s"로 답하고, InputModeChanged(s)가 그 경로·인터페이스로 온다.
    /// 버스는 dbus-run-session이 띄우고 이 시험을 그 안에서 다시 돌린다. 버스 주소(DBUS_SESSION_BUS_ADDRESS)를
    /// 바꾸려고 시험 프로세스의 환경 변수를 고치면 다른 시험 스레드와 엉킨다. dbus-run-session이 없으면 건너뛴다
    #[test]
    fn input_mode_is_read_and_announced_on_a_session_bus() {
        use smithay::reexports::calloop::channel;
        use zbus::proxy::CacheProperties;

        use crate::input_mode::InputMode;

        const DBUS_RUN_SESSION: &str = "/usr/bin/dbus-run-session";
        const INSIDE: &str = "BUNT_COMP_TEST_SESSION_BUS";
        const TEST: &str = "dbus::tests::input_mode_is_read_and_announced_on_a_session_bus";
        const WAIT: Duration = Duration::from_secs(10);

        if std::env::var_os(INSIDE).is_none() {
            if !std::path::Path::new(DBUS_RUN_SESSION).exists() {
                eprintln!("no {DBUS_RUN_SESSION}; skipping");
                return;
            }
            let output = std::process::Command::new(DBUS_RUN_SESSION)
                .arg("--")
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env(INSIDE, "1")
                .output()
                .unwrap();
            // 띄운 프로세스의 기록은 실패할 때만 보인다
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let (requests, _channel) = channel::channel();
        let service = Service::start(requests);
        let connection = blocking::Connection::session().unwrap();
        let proxy: blocking::Proxy<'_> = blocking::proxy::Builder::new(&connection)
            .destination(BUS_NAME)
            .unwrap()
            .path(OBJECT_PATH)
            .unwrap()
            .interface(INTERFACE)
            .unwrap()
            .cache_properties(CacheProperties::No)
            .build()
            .unwrap();
        let input_mode = || proxy.call::<_, _, String>("GetInputMode", &());
        // 서비스 스레드가 버스에 붙어 이름을 얻을 때까지 기다린다. 장치가 붙기 전에는 포인터 모드다
        let deadline = std::time::Instant::now() + WAIT;
        let first = loop {
            match input_mode() {
                Ok(mode) => break mode,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                Err(err) => panic!("GetInputMode: {err}"),
            }
        };
        assert_eq!(first, "pointer");

        let signals = proxy.receive_signal("InputModeChanged").unwrap();
        let (received, signal) = mpsc::channel();
        std::thread::spawn(move || {
            for message in signals {
                if received.send(message).is_err() {
                    break;
                }
            }
        });
        // 컴포지터가 모드를 바꾸는 차례(input_mode.rs): 사본을 고치고 신호를 보낸다
        service.update(|snapshot| snapshot.input_mode = InputMode::Touch);
        service.send(Command::InputModeChanged(InputMode::Touch));
        let message = signal.recv_timeout(WAIT).expect("InputModeChanged");
        let body = message.body();
        assert_eq!(body.signature().to_string(), "s");
        assert_eq!(body.deserialize::<(String,)>().unwrap().0, "touch");
        let header = message.header();
        assert_eq!(header.path().unwrap().as_str(), OBJECT_PATH);
        assert_eq!(header.interface().unwrap().as_str(), INTERFACE);
        assert_eq!(input_mode().unwrap(), "touch");
    }

    /// 셸의 AI 표시가 쓰는 AI 제어 API와 사람 우선 거절을 진짜 세션 버스에서 본다(input_mode 시험과 같은 틀).
    /// GetAgentState는 셸이나 에이전트만 읽고, AgentStateChanged(bbsuss)가 오고, SetAgentPaused는 셸만 불러 이벤트 루프로
    /// 넘기며, 에이전트 전용 메서드는 다른 프로그램에 fdo의 AccessDenied로 답한다. 새 거절 셋은 계약의 이름과 메시지로
    /// 버스에 실린다
    #[test]
    fn agent_state_and_people_first_errors_on_a_session_bus() {
        use smithay::reexports::calloop::channel;
        use zbus::proxy::CacheProperties;

        const DBUS_RUN_SESSION: &str = "/usr/bin/dbus-run-session";
        const INSIDE: &str = "BUNT_COMP_TEST_SESSION_BUS";
        const TEST: &str = "dbus::tests::agent_state_and_people_first_errors_on_a_session_bus";
        const WAIT: Duration = Duration::from_secs(10);
        type State = (bool, bool, String, u32, String, String);

        if std::env::var_os(INSIDE).is_none() {
            if !std::path::Path::new(DBUS_RUN_SESSION).exists() {
                eprintln!("no {DBUS_RUN_SESSION}; skipping");
                return;
            }
            let output = std::process::Command::new(DBUS_RUN_SESSION)
                .arg("--")
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env(INSIDE, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let (requests, channel) = channel::channel();
        let service = Service::start(requests);
        // 이 시험 프로세스를 셸로 둔다 (check_shell은 부른 쪽의 pid를 견준다)
        service.update(|snapshot| snapshot.shell_pid = std::process::id());
        let connection = blocking::Connection::session().unwrap();
        let proxy: blocking::Proxy<'_> = blocking::proxy::Builder::new(&connection)
            .destination(BUS_NAME)
            .unwrap()
            .path(OBJECT_PATH)
            .unwrap()
            .interface(INTERFACE)
            .unwrap()
            .cache_properties(CacheProperties::No)
            .build()
            .unwrap();
        let state = || proxy.call::<_, _, State>("GetAgentState", &());
        let deadline = std::time::Instant::now() + WAIT;
        let first = loop {
            match state() {
                Ok(state) => break state,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                Err(err) => panic!("GetAgentState: {err}"),
            }
        };
        assert_eq!(first, agent_state(AgentStatus::default()));

        let signals = proxy.receive_signal("AgentStateChanged").unwrap();
        let (received, signal) = mpsc::channel();
        std::thread::spawn(move || {
            for message in signals {
                if received.send(message).is_err() {
                    break;
                }
            }
        });
        let status = AgentStatus {
            paused: true,
            active: true,
            client: "Claude".into(),
            pid: 42,
            app_id: "org.gnome.TextEditor".into(),
            title: "새 문서".into(),
        };
        service.update(|snapshot| snapshot.agent = status.clone());
        service.send(Command::AgentStateChanged(status.clone()));
        let message = signal.recv_timeout(WAIT).expect("AgentStateChanged");
        let body = message.body();
        // 본문은 인자 여섯 개다: zbus는 튜플 본문을 인자 목록으로 보낸다(헤더의 서명에 괄호가 없다). 받는 쪽은 인자가
        // 여럿인 서명을 구조체로 읽어 to_string()이 괄호를 붙이므로 괄호 없이 견준다
        assert_eq!(body.signature().to_string_no_parens(), "bbsuss");
        assert_eq!(
            body.deserialize::<State>().unwrap(),
            agent_state(status.clone())
        );
        assert_eq!(state().unwrap(), agent_state(status));

        // 셸이 멈춤을 바꾸면 이벤트 루프로 넘긴다
        proxy.call::<_, _, ()>("SetAgentPaused", &(false,)).unwrap();
        let deadline = std::time::Instant::now() + WAIT;
        let request = loop {
            match channel.try_recv() {
                Ok(request) => break request,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(err) => panic!("no request: {err}"),
            }
        };
        assert!(
            matches!(request, Request::AgentPaused(false)),
            "{request:?}"
        );

        let error_name = |err: zbus::Error| match err {
            zbus::Error::MethodError(name, ..) => name.to_string(),
            other => panic!("{other:?}"),
        };
        // 에이전트 전용 메서드는 buntd-agent가 아닌 프로그램에 fdo 이름 그대로 거절한다
        let keys = proxy
            .call::<_, _, ()>("PressKeysOn", &(1u32, "", vec!["a"]))
            .unwrap_err();
        assert_eq!(error_name(keys), "org.freedesktop.DBus.Error.AccessDenied");
        let report = proxy
            .call::<_, _, ()>("ReportAgentActivity", &("Claude", 1u32, ""))
            .unwrap_err();
        assert_eq!(
            error_name(report),
            "org.freedesktop.DBus.Error.AccessDenied"
        );
        // 셸이 아니면 멈춤을 바꾸지도, 상태를 읽지도 못한다
        service.update(|snapshot| snapshot.shell_pid = 1);
        let pause = proxy
            .call::<_, _, ()>("SetAgentPaused", &(true,))
            .unwrap_err();
        assert_eq!(error_name(pause), "org.freedesktop.DBus.Error.AccessDenied");
        assert_eq!(
            error_name(state().unwrap_err()),
            "org.freedesktop.DBus.Error.AccessDenied"
        );

        // 사람 우선 거절의 이름과 메시지가 그대로 버스에 실린다
        struct Refuser;
        #[interface(name = "org.buntos.Test1")]
        impl Refuser {
            fn refuse(&self, which: u32) -> Result<(), AgentError> {
                Err(match which {
                    0 => AgentError::FocusMoved,
                    1 => AgentError::user_active(250),
                    _ => AgentError::Paused,
                })
            }
        }
        let _server = blocking::connection::Builder::session()
            .unwrap()
            .name("org.buntos.Test.Refuser")
            .unwrap()
            .serve_at("/org/buntos/Test", Refuser)
            .unwrap()
            .build()
            .unwrap();
        let refuser: blocking::Proxy<'_> = blocking::proxy::Builder::new(&connection)
            .destination("org.buntos.Test.Refuser")
            .unwrap()
            .path("/org/buntos/Test")
            .unwrap()
            .interface("org.buntos.Test1")
            .unwrap()
            .cache_properties(CacheProperties::No)
            .build()
            .unwrap();
        for (which, name, text) in [
            (0u32, FOCUS_MOVED_ERROR, FOCUS_MOVED_MESSAGE),
            (
                1,
                USER_ACTIVE_ERROR,
                "the person is using the computer; nothing was sent; try again in 250 ms",
            ),
            (2, PAUSED_ERROR, PAUSED_MESSAGE),
        ] {
            match refuser.call::<_, _, ()>("Refuse", &(which,)).unwrap_err() {
                zbus::Error::MethodError(got, Some(message), _) => {
                    assert_eq!(got.as_str(), name);
                    assert_eq!(message, text);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    /// 에이전트가 화면 키보드를 누르려 하면 키를 넣는 제 길을 알린다 (osk.rs)
    #[test]
    fn keyboard_refusals_point_the_agent_to_its_own_keys() {
        let (reply, receiver) = mpsc::channel::<Result<(), Refused>>();
        reply.send(Err(Refused::Keyboard)).unwrap();
        match answer(receiver).unwrap_err() {
            AgentError::Fdo(fdo::Error::AccessDenied(message)) => {
                assert!(message.contains("on-screen keyboard"), "{message}");
                assert!(message.contains("PressKeys"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
}
