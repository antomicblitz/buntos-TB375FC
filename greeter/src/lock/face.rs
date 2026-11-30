// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 잠금 화면의 얼굴 인식 (ADR-016, DESIGN-SPEC 17장). 얼굴 확인 서비스(buntos-faced, 시스템 버스의
//! org.buntos.Face1)에 "unlock"으로 확인을 청하고, 맞으면 잠금을 푼다. 등록하지 않았거나 사용자 및 그룹에서
//! 화면 잠금 해제를 껐거나 서비스를 쓸 수 없으면 아무것도 보이지 않는다.
//!
//! - 잠근 직후에는 시작하지 않는다(잠근 사람이 아직 화면 앞에 있다). 잠그고 2초가 지난 뒤 사람이 화면을 깨우거나
//!   움직이면(키, 포인터, 손가락) 한 번 시작한다. 그 뒤로는 30초 동안 입력이 없다가 다시 오면 또 한 번 시작한다.
//!   암호 칸 아래의 얼굴 기호를 누르면 언제든 다시 한다.
//! - 잠자기에서 깨면(logind의 PrepareForSleep(false)) 입력을 기다리지 않고 곧바로 시작한다. 전원 키로 깨우면 그 누름은
//!   커널이 삼켜 이 화면에 입력이 오지 않고, 깨운 사람은 이미 화면 앞에 있다(iPhone처럼). 잠들려 하면(true) 확인하던
//!   것을 그만둔다(서비스도 카메라를 끈다). 이 화면이 다 뜨기 전에 잠들었다 깼으면, 서비스와 이어진 뒤에 시작한다:
//!   깬 신호를 받았거나, 이 프로세스가 뜬 뒤로 잠든 시간(CLOCK_BOOTTIME − CLOCK_MONOTONIC)이 늘었으면.
//! - 확인하는 동안 오른쪽 위에 초록 카메라 표시가 보인다. 잠긴 동안에는 메뉴 막대가 그려지지 않아 그 표시를 이 화면이
//!   대신 보인다.
//! - 암호를 치기 시작하면 얼굴 확인을 그만둔다.
//! - 서비스가 암호를 받으라고 하면(켠 뒤, 48시간 동안 암호를 쓰지 않았을 때, 다섯 번 실패한 뒤) 그 까닭을 보이고
//!   기호를 숨긴다.
//! - 암호로 풀면 서비스에 알린다(NotePassword). 규칙의 시계가 되돌아간다.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

use bunt_face_glyph::{FaceGlyph, GlyphState};
use bunt_i18n::Translations;
use gtk4::{self as gtk, gio, glib, prelude::*};

const NAME: &str = "org.buntos.Face1";
const LOGIN1: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";
const LOGIN1_MANAGER: &str = "org.freedesktop.login1.Manager";
const PATH: &str = "/org/buntos/Face1";
const INTERFACE: &str = "org.buntos.Face1";
const ERROR_PREFIX: &str = "org.buntos.Face1.Error.";
/// 잠근 직후의 이만큼은 스스로 시작하지 않는다
const GRACE: Duration = Duration::from_secs(2);
/// 이만큼 입력이 없다가 다시 오면 사람이 돌아온 것으로 보고 다시 스스로 시작한다
const REARM_AFTER: Duration = Duration::from_secs(30);
/// 인식했다는 모양(체크)을 보인 뒤 잠금을 푼다 (기호의 성공 애니메이션은 0.42초)
const MATCH_SHOWN: Duration = Duration::from_millis(450);
/// 실패해 흔든 뒤 기호를 대기 모양으로 되돌린다 (누르면 다시 한다)
const FAILURE_SHOWN: Duration = Duration::from_millis(1200);
const GLYPH_SIZE: i32 = 30;
const CALL_TIMEOUT: i32 = 5000;
/// 암호로 푼 뒤 서비스에 알리는 호출. 잠금 화면은 곧 끝나므로 짧게 기다린다
const NOTE_TIMEOUT: i32 = 1000;
/// 이 프로세스가 뜬 뒤로 잠든 시간이 이만큼 늘었으면 잠들었다 깬 것이다 (두 시계를 따로 읽는 틈보다 훨씬 크다)
const SLEPT: Duration = Duration::from_millis(100);

/// VerifyStatus 신호: (세션, 상태, 맞은 모습이나 까닭, 걸린 초)
type Update = (String, String, String, f64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// 서비스를 아직 모르거나, 쓸 수 없거나, 잠금 해제에 쓰지 않는다
    Off,
    /// 쓸 수 있다. 사람이 오기를 기다린다
    Ready,
    Scanning,
    Matched,
    /// 인식하지 못했다 (기호를 누르면 다시 한다)
    Failed,
    /// 서비스가 암호를 받으라고 했다. 이번 잠금에서는 다시 하지 않는다
    PasswordRequired,
}

/// 암호 칸 아래의 줄과 오른쪽 위의 카메라 표시
struct Widgets {
    row: gtk::Box,
    button: gtk::Button,
    glyph: FaceGlyph,
    status: gtk::Label,
    camera: gtk::Box,
}

pub struct Face {
    tr: Rc<Translations>,
    proxy: RefCell<Option<gio::DBusProxy>>,
    /// logind (잠자기에서 깨는 것을 안다)
    login1: RefCell<Option<gio::DBusProxy>>,
    state: Cell<State>,
    /// 얼굴을 등록했다. 암호로 풀었을 때 서비스에 알린다
    enrolled: Cell<bool>,
    session: RefCell<Option<String>>,
    /// StartVerify의 답을 기다리는 중이다. 답보다 먼저 온 신호는 모아 두었다가 답을 받으면 넘긴다
    starting: Cell<bool>,
    early: RefCell<Vec<Update>>,
    /// 잠근 때 (미리 보기는 띄운 때)
    since: Cell<Instant>,
    last_activity: Cell<Option<Instant>>,
    /// 다음 입력에 스스로 시작한다
    armed: Cell<bool>,
    /// 서비스와 이어지기 전에 깼다: 이어지면 곧바로 시작한다
    woke_early: Cell<bool>,
    /// 이 프로세스가 떴을 때까지 잠들어 있던 시간
    asleep_at_start: Duration,
    widgets: RefCell<Option<Widgets>>,
    on_match: RefCell<Option<Rc<dyn Fn()>>>,
}

impl Face {
    pub fn new(tr: Rc<Translations>) -> Rc<Self> {
        let face = Rc::new(Self {
            tr,
            proxy: RefCell::default(),
            login1: RefCell::default(),
            state: Cell::new(State::Off),
            enrolled: Cell::new(false),
            session: RefCell::default(),
            starting: Cell::new(false),
            early: RefCell::default(),
            since: Cell::new(Instant::now()),
            last_activity: Cell::new(None),
            armed: Cell::new(true),
            woke_early: Cell::new(false),
            asleep_at_start: time_asleep(),
            widgets: RefCell::default(),
            on_match: RefCell::default(),
        });
        face.connect();
        face.watch_sleep();
        face
    }

    /// 얼굴로 인식했을 때 할 일 (잠금을 푼다)
    pub fn on_match(&self, run: impl Fn() + 'static) {
        self.on_match.replace(Some(Rc::new(run)));
    }

    /// 화면이 잠겼다. 이때부터 잠깐은 스스로 시작하지 않는다
    pub fn locked(&self) {
        self.since.set(Instant::now());
    }

    /// 암호 칸 아래에 둘 줄과 화면 오른쪽 위에 둘 카메라 표시를 만든다. 암호 칸이 다른 화면으로 옮겨 가면 다시 부른다
    pub fn widgets(self: &Rc<Self>) -> (gtk::Box, gtk::Box) {
        let glyph = FaceGlyph::new(GLYPH_SIZE);
        let button = gtk::Button::builder()
            .child(&glyph)
            .valign(gtk::Align::Center)
            .tooltip_text(self.tr.get("lock-face-retry"))
            .css_classes(["lock-face-button"])
            .build();
        button.update_property(&[gtk::accessible::Property::Label(
            &self.tr.get("lock-face-retry"),
        )]);
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(face) = weak.upgrade() {
                face.retry();
            }
        });
        // 글자 단위로 접되, 자연 너비는 접지 않은 너비로 잰다. 그러지 않으면 "얼굴을 확 / 인하는 중…"처럼 좁게 접힌다
        let status = gtk::Label::builder()
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .natural_wrap_mode(gtk::NaturalWrapMode::None)
            .justify(gtk::Justification::Center)
            .max_width_chars(40)
            .css_classes(["lock-face-status"])
            .build();
        let row = gtk::Box::builder()
            .spacing(8)
            .halign(gtk::Align::Center)
            .css_classes(["lock-face-row"])
            .build();
        row.append(&button);
        row.append(&status);
        let camera = gtk::Box::builder()
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .can_target(false)
            .css_classes(["lock-camera"])
            .build();
        let icon = gtk::Image::from_icon_name("camera-video-symbolic");
        icon.set_hexpand(true);
        icon.set_halign(gtk::Align::Center);
        camera.append(&icon);
        camera.set_accessible_role(gtk::AccessibleRole::Img);
        camera.update_property(&[gtk::accessible::Property::Label(
            &self.tr.get("lock-face-camera"),
        )]);
        self.widgets.replace(Some(Widgets {
            row: row.clone(),
            button,
            glyph,
            status,
            camera: camera.clone(),
        }));
        self.show(self.state.get(), "");
        (row, camera)
    }

    /// 사람이 키를 누르거나 포인터나 손가락을 움직였다
    pub fn activity(self: &Rc<Self>) {
        let now = Instant::now();
        let rested = self
            .last_activity
            .get()
            .is_none_or(|last| now.duration_since(last) >= REARM_AFTER);
        self.last_activity.set(Some(now));
        if rested {
            self.armed.set(true);
        }
        let ready = matches!(self.state.get(), State::Ready | State::Failed);
        if ready && self.armed.get() && now.duration_since(self.since.get()) >= GRACE {
            self.armed.set(false);
            self.start();
        }
    }

    /// 암호 칸에 글자를 쳤다: 얼굴 확인을 그만두고 안내를 지운다
    pub fn typing(&self) {
        match self.state.get() {
            State::Scanning => {
                self.cancel();
                self.show(State::Ready, "");
            }
            State::Failed => self.show(State::Ready, ""),
            _ => {}
        }
    }

    /// 암호로 잠금을 풀었다: 확인하던 것을 그만두고, 서비스의 규칙 시계를 되돌린다. 등록하지 않았으면 서비스를 깨우지 않는다
    pub fn password_unlocked(&self) {
        if self.state.get() == State::Scanning {
            self.cancel();
        }
        let Some(proxy) = self.proxy.borrow().clone() else {
            return;
        };
        if !self.enrolled.get() {
            return;
        }
        if let Err(err) = proxy.call_sync(
            "NotePassword",
            None,
            gio::DBusCallFlags::NONE,
            NOTE_TIMEOUT,
            gio::Cancellable::NONE,
        ) {
            eprintln!("bunt-lock: {NAME}.NotePassword: {err}");
        }
    }

    fn connect(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        gio::DBusProxy::for_bus(
            gio::BusType::System,
            gio::DBusProxyFlags::NONE,
            None,
            NAME,
            PATH,
            INTERFACE,
            gio::Cancellable::NONE,
            move |result| {
                let Some(face) = weak.upgrade() else {
                    return;
                };
                match result {
                    Ok(proxy) => face.attach(proxy),
                    Err(err) => eprintln!("bunt-lock: {NAME}: {err}"),
                }
            },
        );
    }

    /// logind의 잠자기 신호를 듣는다. 잠들려 하면(PrepareForSleep(true)) 확인을 그만두고, 깬 뒤(false) 곧바로
    /// 얼굴을 확인한다
    fn watch_sleep(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        gio::DBusProxy::for_bus(
            gio::BusType::System,
            gio::DBusProxyFlags::DO_NOT_LOAD_PROPERTIES | gio::DBusProxyFlags::DO_NOT_AUTO_START,
            None,
            LOGIN1,
            LOGIN1_PATH,
            LOGIN1_MANAGER,
            gio::Cancellable::NONE,
            move |result| {
                let proxy = match result {
                    Ok(proxy) => proxy,
                    Err(err) => {
                        eprintln!("bunt-lock: {LOGIN1}: {err}");
                        return;
                    }
                };
                let signal_weak = weak.clone();
                proxy.connect_local("g-signal", false, move |values| {
                    let name = values.get(2).and_then(|value| value.get::<String>().ok());
                    let sleeping = values
                        .get(3)
                        .and_then(|value| value.get::<glib::Variant>().ok())
                        .and_then(|parameters| parameters.get::<(bool,)>());
                    if let (Some(face), Some("PrepareForSleep"), Some((sleeping,))) =
                        (signal_weak.upgrade(), name.as_deref(), sleeping)
                    {
                        if sleeping {
                            face.going_to_sleep();
                        } else {
                            face.woke();
                        }
                    }
                    None
                });
                // 신호를 받는 동안 프록시를 쥐고 있는다
                if let Some(face) = weak.upgrade() {
                    face.login1.replace(Some(proxy));
                }
            },
        );
    }

    /// 잠들려 한다: 확인하던 것을 그만둔다. 서비스도 카메라를 끄지만, 이 화면이 먼저 대기 모양으로 돌아간다
    fn going_to_sleep(&self) {
        self.woke_early.set(false);
        match self.state.get() {
            State::Scanning => {
                eprintln!("bunt-lock: going to sleep; the face check stops");
                self.cancel();
                self.show(State::Ready, "");
            }
            State::Failed => self.show(State::Ready, ""),
            _ => {}
        }
    }

    /// 잠자기에서 깼다: 깨운 사람이 화면 앞에 있으니 입력을 기다리지 않고 확인한다. 서비스와 아직 이어지지 않았으면
    /// (Off) 이어진 뒤에 한다. 얼굴 인식을 쓰지 않아 Off라면 이어진 뒤에도 Off라 아무것도 하지 않는다
    fn woke(self: &Rc<Self>) {
        self.last_activity.set(Some(Instant::now()));
        self.armed.set(false);
        match self.state.get() {
            State::Ready | State::Failed => {
                eprintln!("bunt-lock: woke from sleep");
                self.start();
            }
            State::Off => self.woke_early.set(true),
            _ => {}
        }
    }

    fn attach(self: &Rc<Self>, proxy: gio::DBusProxy) {
        let weak = Rc::downgrade(self);
        proxy.connect_local("g-signal", false, move |values| {
            let name = values.get(2).and_then(|value| value.get::<String>().ok());
            let parameters = values
                .get(3)
                .and_then(|value| value.get::<glib::Variant>().ok());
            if let (Some(face), Some("VerifyStatus"), Some(update)) = (
                weak.upgrade(),
                name.as_deref(),
                parameters.and_then(|parameters| parameters.get::<Update>()),
            ) {
                face.status(update);
            }
            None
        });
        self.proxy.replace(Some(proxy.clone()));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let usable = usable(&proxy).await;
            if let Some(face) = weak.upgrade() {
                face.enrolled.set(usable.is_some());
                let unlock = usable == Some(true);
                if unlock {
                    eprintln!("bunt-lock: face recognition is on for unlocking");
                }
                face.show(if unlock { State::Ready } else { State::Off }, "");
                // 이어지기 전에 잠들었다 깼다 (깬 신호를 받았거나, 신호를 듣기 전에 지나갔다)
                let slept = time_asleep().saturating_sub(face.asleep_at_start) >= SLEPT;
                if unlock && (face.woke_early.take() || slept) {
                    eprintln!("bunt-lock: woke from sleep before the face service answered");
                    face.woke();
                }
            }
        });
    }

    fn retry(self: &Rc<Self>) {
        if matches!(self.state.get(), State::Ready | State::Failed) {
            self.start();
        }
    }

    fn start(self: &Rc<Self>) {
        let Some(proxy) = self.proxy.borrow().clone() else {
            return;
        };
        eprintln!("bunt-lock: checking the face");
        self.show(State::Scanning, &self.tr.get("lock-face-scanning"));
        self.session.replace(None);
        self.starting.set(true);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = proxy
                .call_future(
                    "StartVerify",
                    Some(&("unlock",).to_variant()),
                    gio::DBusCallFlags::NONE,
                    CALL_TIMEOUT,
                )
                .await;
            let Some(face) = weak.upgrade() else {
                return;
            };
            face.starting.set(false);
            match result.map(|reply| reply.get::<(String,)>()) {
                Ok(Some((session,))) => {
                    face.session.replace(Some(session));
                    for update in face.early.take() {
                        face.status(update);
                    }
                }
                Ok(None) => face.show(State::Ready, ""),
                Err(err) => {
                    face.early.take();
                    eprintln!("bunt-lock: {NAME}.StartVerify: {err}");
                    let name = gio::DBusError::remote_error(&err);
                    match name
                        .as_deref()
                        .and_then(|name| name.strip_prefix(ERROR_PREFIX))
                    {
                        // 그사이 지웠거나 껐다
                        Some("NotEnrolled" | "Unavailable") => face.show(State::Off, ""),
                        // 다른 곳에서 카메라를 쓰고 있다 (잠그기 전에 연 시험 창 등). 다음 입력에 다시 한다
                        _ => {
                            face.armed.set(true);
                            face.show(State::Ready, "");
                        }
                    }
                }
            }
        });
    }

    fn cancel(&self) {
        let (Some(proxy), Some(session)) =
            (self.proxy.borrow().clone(), self.session.borrow().clone())
        else {
            return;
        };
        proxy.call(
            "CancelVerify",
            Some(&(session.as_str(),).to_variant()),
            gio::DBusCallFlags::NONE,
            CALL_TIMEOUT,
            gio::Cancellable::NONE,
            |_| {},
        );
        self.session.replace(None);
    }

    /// 서비스가 알린 확인 결과
    fn status(self: &Rc<Self>, update: Update) {
        let (session, state, detail, _) = update.clone();
        let current = self.session.borrow().clone();
        match current {
            Some(current) if current == session => {}
            None if self.starting.get() => {
                self.early.borrow_mut().push(update);
                return;
            }
            _ => return,
        }
        if self.state.get() != State::Scanning {
            return;
        }
        match state.as_str() {
            "scanning" => {}
            "match" => {
                eprintln!("bunt-lock: the face was recognized; unlocking");
                self.session.replace(None);
                self.show(State::Matched, &self.tr.get("lock-face-match"));
                let on_match = self.on_match.borrow().clone();
                glib::timeout_add_local_once(MATCH_SHOWN, move || {
                    if let Some(on_match) = on_match {
                        on_match();
                    }
                });
            }
            "password-required" => {
                eprintln!("bunt-lock: the face service wants the password ({detail})");
                self.session.replace(None);
                let id = match detail.as_str() {
                    "boot" => "lock-face-password-boot",
                    "timeout" => "lock-face-password-timeout",
                    _ => "lock-face-password-failures",
                };
                self.show(State::PasswordRequired, &self.tr.get(id));
            }
            "cancelled" => {
                self.session.replace(None);
                self.show(State::Ready, "");
            }
            // no-match, dark, 그 밖의 것
            other => {
                eprintln!("bunt-lock: the face was not recognized ({other})");
                self.session.replace(None);
                let id = if other == "dark" {
                    "lock-face-dark"
                } else {
                    "lock-face-no-match"
                };
                self.show(State::Failed, &self.tr.get(id));
                let weak = Rc::downgrade(self);
                glib::timeout_add_local_once(FAILURE_SHOWN, move || {
                    if let Some(face) = weak.upgrade()
                        && face.state.get() == State::Failed
                        && let Some(widgets) = face.widgets.borrow().as_ref()
                    {
                        widgets.glyph.set_state(GlyphState::Idle);
                    }
                });
            }
        }
    }

    /// 상태를 바꾸고 위젯에 보인다
    fn show(&self, state: State, text: &str) {
        let previous = self.state.replace(state);
        let Some(widgets) = self.widgets.borrow().as_ref().map(|widgets| {
            (
                widgets.row.clone(),
                widgets.button.clone(),
                widgets.glyph.clone(),
                widgets.status.clone(),
                widgets.camera.clone(),
            )
        }) else {
            return;
        };
        let (row, button, glyph, status, camera) = widgets;
        row.set_visible(state != State::Off);
        button.set_visible(state != State::PasswordRequired);
        glyph.set_state(match state {
            State::Scanning => GlyphState::Scanning,
            State::Matched => GlyphState::Success,
            State::Failed => GlyphState::Failure,
            _ => GlyphState::Idle,
        });
        status.set_text(text);
        status.set_visible(!text.is_empty());
        let scanning = state == State::Scanning;
        if scanning && previous != State::Scanning {
            // 나타날 때 흐리게 시작한다 (style.css)
            camera.remove_css_class("appear");
            camera.add_css_class("appear");
        }
        camera.set_visible(scanning);
    }
}

/// 이 사용자가 얼굴을 등록했으면 Some(화면 잠금 해제에 쓰는가), 아니면 None
async fn usable(proxy: &gio::DBusProxy) -> Option<bool> {
    let properties = proxy
        .call_future(
            "org.freedesktop.DBus.Properties.GetAll",
            Some(&(INTERFACE,).to_variant()),
            gio::DBusCallFlags::NONE,
            CALL_TIMEOUT,
        )
        .await
        .ok()?
        .get::<(HashMap<String, glib::Variant>,)>()?
        .0;
    let available = properties
        .get("Available")
        .and_then(|value| value.get::<bool>())
        .unwrap_or(false);
    if !available {
        return None;
    }
    let (enrolled, _, usage) = proxy
        .call_future(
            "GetEnrollment",
            None,
            gio::DBusCallFlags::NONE,
            CALL_TIMEOUT,
        )
        .await
        .ok()?
        .get::<(bool, Vec<(String, String, i64)>, HashMap<String, bool>)>()?;
    enrolled.then(|| usage.get("unlock").copied().unwrap_or(false))
}

/// 사람이 화면 앞에 있다는 입력인가 (키, 단추, 손가락, 굴림, 포인터 움직임)
pub fn is_activity(event: &gtk::gdk::Event) -> bool {
    use gtk::gdk::EventType;
    matches!(
        event.event_type(),
        EventType::KeyPress
            | EventType::ButtonPress
            | EventType::TouchBegin
            | EventType::Scroll
            | EventType::MotionNotify
    )
}

/// 켠 뒤로 잠들어 있던 시간. CLOCK_BOOTTIME은 잠든 동안에도 가고 CLOCK_MONOTONIC은 멈춘다
fn time_asleep() -> Duration {
    fn read(clock: libc::clockid_t) -> Duration {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: now는 이 함수의 timespec이고 clock_gettime은 그것만 쓴다
        if unsafe { libc::clock_gettime(clock, &mut now) } != 0 {
            return Duration::ZERO;
        }
        Duration::new(
            u64::try_from(now.tv_sec).unwrap_or(0),
            u32::try_from(now.tv_nsec).unwrap_or(0),
        )
    }
    read(libc::CLOCK_BOOTTIME).saturating_sub(read(libc::CLOCK_MONOTONIC))
}
