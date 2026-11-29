// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 얼굴 인식(ADR-016)의 셸 쪽 (DESIGN-SPEC 17장). 얼굴 확인 서비스(buntos-faced, 시스템 버스의 org.buntos.Face1)를
//! 지켜본다.
//!
//! - 메뉴 막대의 카메라 표시: 서비스가 카메라를 켜 둔 동안 초록 캡슐에 카메라 기호를 보인다(macOS의 사용 중 표시).
//!   누르면 무엇이 카메라를 쓰는지 보인다. 개인정보 표시라 시스템 설정에서 숨길 수 없다
//! - 확인 판: sudo처럼 다른 프로그램이 얼굴을 확인하는 동안 화면 가운데에 기호와 상태를 띄운다(아이폰의 Face ID 판과
//!   같은 흐름, 기호는 bunt-face-glyph). 관리자 인증 창이 떠 있으면 판 대신 그 창이 기호를 보인다
//!
//! 로그인한 뒤 한 번 NotePassword를 부른다. 첫 로그인은 늘 암호이므로 그 뒤로는 잠금 화면에서 얼굴로 풀 수 있다.
//! 서비스가 (다시) 뜨면 WatchRequests로 이 사용자에게 오는 확인을 받는다.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use bunt_face_glyph::{FaceGlyph, GlyphState};
use bunt_i18n::Translations;
use gtk4::{self as gtk, gio, glib, prelude::*};
use gtk4_layer_shell::{Layer, LayerShell};

use crate::{
    clip_input_to_child, dbus,
    extras::{self, Menu, Row},
    layer_window, menubar, polkit_agent,
};

pub const NAME: &str = "org.buntos.Face1";
pub const PATH: &str = "/org/buntos/Face1";
pub const INTERFACE: &str = "org.buntos.Face1";
/// 확인 판의 창 이름. 사람만 보는 인증 창이라 에이전트가 읽거나 누르지 않는다(comp/src/agent.rs, agent/src/atspi.rs)
pub const HUD_NAMESPACE: &str = "bunt-face-hud";
const CAMERA_ICON: &str = "camera-video-symbolic";
/// 결과를 보인 뒤 판을 닫기까지
const RESULT_SHOWN: Duration = Duration::from_millis(1100);

/// 메뉴 막대의 카메라 표시. 처음에는 숨어 있고, 서비스가 카메라를 켜면 보인다
pub fn indicator(app: &gtk::Application, tr: &Rc<Translations>) -> gtk::MenuButton {
    let badge = gtk::Box::builder()
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .css_classes(["camera-badge"])
        .build();
    badge.append(&gtk::Image::from_icon_name(CAMERA_ICON));
    let menu = Menu::new();
    let button = extras::button(&badge, &menu, &tr.get("face-camera-in-use"));
    button.add_css_class("camera-indicator");
    button.set_visible(false);
    let purpose: Rc<RefCell<String>> = Rc::default();
    {
        let tr = tr.clone();
        let purpose = purpose.clone();
        menu.on_show(move |menu| {
            menu.title(&tr.get("face-camera-title"));
            menu.section(&tr.get("face-camera-section"));
            let subtitle = tr.get(purpose_message(&purpose.borrow()));
            let row = menu.item_button(
                Row {
                    icon: CAMERA_ICON,
                    title: &tr.get("face-camera-app"),
                    subtitle: Some(&subtitle),
                    active: true,
                    trailing: &[],
                },
                || menubar::open_settings(Some("users")),
            );
            row.add_css_class("camera-row");
            menu.append(&row);
            menu.separator();
            menu.text(&tr.get("face-camera-note"));
            menu.separator();
            menu.action(&tr.get("face-settings"), || {
                menubar::open_settings(Some("users"))
            });
        });
    }
    let hud = Hud::new(app, tr);
    follow(&button, purpose, hud);
    button
}

/// 이 로그인에서 처음 뜬 셸인가. 셸이 세션 안에서 다시 떠도(죽은 뒤 다시 띄움) NotePassword를 다시 부르지 않게,
/// 로그인 동안만 있는 사용자 실행 폴더(XDG_RUNTIME_DIR, 로그아웃하면 지워진다)에 표시를 남긴다. 그러지 않으면 암호
/// 없이 48시간 시계가 되돌아간다
fn first_shell_of_login() -> bool {
    let mark = glib::user_runtime_dir().join("bunt-shell-face-noted");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(mark)
        .is_ok()
}

/// 카메라를 켠 까닭의 메시지 ID
fn purpose_message(purpose: &str) -> &'static str {
    match purpose {
        "unlock" => "face-purpose-unlock",
        "sudo" => "face-purpose-sudo",
        "admin" => "face-purpose-admin",
        "enroll" => "face-purpose-enroll",
        "test" => "face-purpose-test",
        _ => "face-purpose-other",
    }
}

/// 서비스의 카메라 속성과 확인 신호를 따른다
fn follow(button: &gtk::MenuButton, purpose: Rc<RefCell<String>>, hud: Hud) {
    let button = button.clone();
    // 같은 서비스에 WatchRequests를 두 번 부르지 않는다 (서비스의 고유 이름)
    let registered: Rc<RefCell<Option<String>>> = Rc::default();
    let subscribed = Rc::new(Cell::new(false));
    let noted = Rc::new(Cell::new(false));
    dbus::watch(gio::BusType::System, NAME, PATH, INTERFACE, move |proxy| {
        if !noted.replace(true) && first_shell_of_login() {
            // 첫 로그인은 늘 암호다. 서비스가 없으면 띄운다(D-Bus 활성화)
            dbus::call(proxy, "NotePassword", None);
        }
        if !subscribed.replace(true) {
            let hud = hud.clone();
            proxy.connect_local("g-signal", false, move |values| {
                let name = values.get(2).and_then(|value| value.get::<String>().ok());
                let parameters = values
                    .get(3)
                    .and_then(|value| value.get::<glib::Variant>().ok());
                if name.as_deref() == Some("RequestStatus")
                    && let Some((session, purpose, state)) = parameters
                        .and_then(|parameters| parameters.get::<(String, String, String)>())
                {
                    hud.status(&session, &purpose, &state);
                }
                None
            });
        }
        let owner = proxy.name_owner().map(|owner| owner.to_string());
        if owner.is_some() && *registered.borrow() != owner {
            registered.replace(owner);
            dbus::call(proxy, "WatchRequests", None);
        }
        let running = dbus::is_running(proxy);
        let in_use = running && dbus::property::<bool>(proxy, "CameraInUse").unwrap_or(false);
        purpose.replace(dbus::property::<String>(proxy, "CameraPurpose").unwrap_or_default());
        if in_use != button.is_visible() {
            button.set_visible(in_use);
            if in_use {
                // 나타날 때 흐리게 시작한다 (style.css)
                button.remove_css_class("appear");
                button.add_css_class("appear");
            } else if let Some(popover) = button.popover() {
                popover.popdown();
            }
        }
    });
}

/// 화면 가운데의 확인 판
#[derive(Clone)]
struct Hud(Rc<HudInner>);

struct HudInner {
    tr: Rc<Translations>,
    window: gtk::ApplicationWindow,
    glyph: FaceGlyph,
    label: gtk::Label,
    /// 보이는 확인 (RequestStatus의 session)
    session: RefCell<String>,
    timer: RefCell<Option<glib::SourceId>>,
}

impl Hud {
    fn new(app: &gtk::Application, tr: &Rc<Translations>) -> Self {
        let window = layer_window(app, HUD_NAMESPACE);
        window.set_layer(Layer::Overlay);
        // 앵커가 없으면 화면 가운데에 뜬다
        window.set_resizable(false);
        clip_input_to_child(&window);
        let panel = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .css_classes(["face-hud"])
            .build();
        let glyph = FaceGlyph::new(76);
        glyph.set_halign(gtk::Align::Center);
        let label = gtk::Label::builder()
            .css_classes(["face-hud-label"])
            .build();
        panel.append(&glyph);
        panel.append(&label);
        window.set_child(Some(&panel));
        crate::follow_color_scheme(vec![window.clone()]);
        Self(Rc::new(HudInner {
            tr: tr.clone(),
            window,
            glyph,
            label,
            session: RefCell::default(),
            timer: RefCell::default(),
        }))
    }

    fn status(&self, session: &str, purpose: &str, state: &str) {
        // 관리자 인증 창이 떠 있으면 그 창이 보인다
        if polkit_agent::face_status(purpose, state) {
            return;
        }
        let inner = &self.0;
        if state != "scanning" && *inner.session.borrow() != session {
            return;
        }
        let (glyph, message) = match state {
            "scanning" => (GlyphState::Scanning, "face-hud-scanning"),
            "match" => (GlyphState::Success, "face-hud-match"),
            "no-match" => (GlyphState::Failure, "face-hud-no-match"),
            "dark" => (GlyphState::Failure, "face-hud-dark"),
            // 그만뒀거나 암호를 받아야 한다
            _ => {
                self.hide();
                return;
            }
        };
        if let Some(timer) = inner.timer.take() {
            timer.remove();
        }
        inner.session.replace(session.to_owned());
        inner.glyph.set_state(glyph);
        let text = inner.tr.get(message);
        inner.label.set_text(&text);
        inner
            .glyph
            .update_property(&[gtk::accessible::Property::Label(&text)]);
        if !inner.window.is_visible() {
            inner.window.set_visible(true);
            inner.window.present();
        }
        if glyph != GlyphState::Scanning {
            let hud = self.clone();
            let timer = glib::timeout_add_local_once(RESULT_SHOWN, move || {
                hud.0.timer.take();
                hud.hide();
            });
            inner.timer.replace(Some(timer));
        }
    }

    fn hide(&self) {
        if let Some(timer) = self.0.timer.take() {
            timer.remove();
        }
        self.0.session.replace(String::new());
        self.0.window.set_visible(false);
    }
}
