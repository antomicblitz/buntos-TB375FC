// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Dock: 화면 아래에서 앱을 실행한다. 실행 중인 앱은 아이콘 아래에 점이 붙고, 누르면 새로
//! 띄우지 않고 그 앱의 창을 앞으로 가져온다. Dock에 없는 앱이 실행 중이면 구분선 뒤에 보인다.
//! 최소화한 창은 macOS처럼 오른쪽 끝, 구분선 뒤에 창 그림으로 놓이고 누르면 돌아온다(minimized.rs).
//! 그 칸의 자리를 컴포지터에 알려 최소화 효과가 창을 칸으로 보내고 칸에서 꺼내게 한다.
//! macOS의 Dock처럼 화면이 좁거나 앱이 많아 넘치면 아이콘을 줄여 화면 안에 둔다.
//! 크기, 투명도, 실행 중 표시는 시스템 설정의 "데스크탑 및 Dock"을 따른다. 자동으로 숨고 아래쪽
//! 가장자리에서 나오는 것은 컴포지터가 한다(comp/src/panels.rs).
//!
//! 구분선 앞의 앱(Dock에 유지한 앱)은 사람이 바꾼다(dock_pins.rs). macOS 26의 Dock처럼:
//! - 앱 아이콘을 오른쪽 단추로 누르거나 길게 누르면 단축 메뉴가 아이콘 위에 뜬다(dock_menu.rs): 창들, 새 창,
//!   옵션 ▸ Dock에 유지·Dock에서 제거, 종료·열기
//! - 아이콘을 끌면 Dock 안의 놓을 자리에 빈칸이 벌어지고, 놓으면 그 자리에 고정한다(실행 중인 앱은 더하고 고정
//!   앱은 옮긴다). 고정 앱을 Dock 밖으로 끌어 [`REMOVE_DELAY`] 머물면 "제거"가 뜨고, 그때 놓으면 Dock에서 뺀다
//! - 손가락(iPadOS의 Dock): 그냥 밀어서는 끌리지 않는다(아래 가장자리에서 밀어 올리다 아이콘이 끌리지 않게).
//!   길게 누르면 아이콘이 들리고, 그대로 움직이면 끌리고, 떼면 단축 메뉴가 뜬다
//! - 마우스는 누른 채 움직이면 바로 끌리고, 누른 채 기다리면 메뉴가 떠 그대로 끌어다 항목에서 뗄 수 있다
//! - 모든 앱 단추와 최소화한 창 칸에는 메뉴도 끌기도 없다

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};

use bunt_i18n::Translations;
use gtk4::{self as gtk, gdk, gio, glib, prelude::*};
use gtk4_layer_shell::{Edge, LayerShell};

use crate::{
    apps, clip_input_to_child,
    config::{Builtin, Config, DockItem},
    context_menu, dock_menu,
    dock_pins::{self, Pin},
    launcher::{self, Launcher},
    layer_window, menu_names,
    minimized::{self, Minimized},
    shell_settings,
    toplevels::{Toplevel, Toplevels},
};

/// 셸 설정 키 (data/org.buntos.shell.gschema.xml)
const SIZE_KEY: &str = "dock-icon-size";
const TRANSPARENCY_KEY: &str = "dock-transparency";
const INDICATORS_KEY: &str = "dock-show-indicators";
/// 설정 스키마가 없을 때(이미지 밖에서 실행하는 개발 환경)의 아이콘 크기
const DEFAULT_ICON_SIZE: i32 = 48;
/// 고정 앱을 Dock 밖에 이만큼 끌어 두면 "제거"가 뜨고, 그때 놓으면 Dock에서 뺀다 (macOS)
const REMOVE_DELAY: Duration = Duration::from_millis(500);
/// 끄는 아이콘 위 "제거" 자리의 높이. 늘 자리를 잡아 두어 뜰 때 아이콘이 움직이지 않는다 (style.css)
const HINT_HEIGHT: i32 = 22;
/// "제거"와 아이콘 사이
const HINT_SPACING: i32 = 4;

/// 앱을 실행한다. D-Bus로 활성화하는 앱이면 GIO가 D-Bus로 띄운다
pub fn launch(info: &impl IsA<gio::AppInfo>, widget: &impl IsA<gtk::Widget>) {
    let context = widget.display().app_launch_context();
    match info.launch(&[], Some(&context)) {
        Ok(()) => launcher::remember(info),
        Err(err) => {
            let name = info.as_ref().display_name();
            eprintln!("bunt-shell: failed to start {name}: {err}");
        }
    }
}

/// 앱이 실행 중이면 그 창을 앞으로 가져오고, 아니면 실행한다
pub fn activate_or_launch(
    info: &impl IsA<gio::AppInfo>,
    toplevels: Option<&Toplevels>,
    widget: &impl IsA<gtk::Widget>,
) {
    let raised = toplevels.is_some_and(|toplevels| apps::activate(toplevels, info));
    if raised {
        launcher::remember(info);
    } else {
        launch(info, widget);
    }
}

/// Dock 단추의 내용: 아이콘(최소화 칸은 창 그림)과 그 아래 실행 중 표시 점
pub fn app_button_content(image: &impl IsA<gtk::Widget>) -> (gtk::Box, gtk::Box) {
    let dot = gtk::Box::builder()
        .halign(gtk::Align::Center)
        .css_classes(["running-dot"])
        .build();
    dot.set_opacity(0.0);
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .build();
    content.append(image);
    content.append(&dot);
    (content, dot)
}

/// Dock 판의 가로 바깥 여백(그림자 자리 28px), 안쪽 여백(10px), 테두리를 양쪽 더한 것 (style.css)
const DOCK_CHROME: i32 = 2 * 28 + 2 * 10 + 2;
/// 단추 안에서 아이콘 밖의 너비(좌우 4px)와 단추 사이 간격 (style.css, build의 spacing)
const ITEM_PADDING: i32 = 8;
const ITEM_SPACING: i32 = 6;
/// 실행 중인 앱·최소화한 창 앞 구분선(선과 좌우 여백)과 그 뒤 간격
const SEPARATOR_WIDTH: i32 = 5 + ITEM_SPACING;
/// 최소화한 창 그림 위 앱 아이콘의 크기 (창 그림 크기에 대한 비율, 5분의 2)
const BADGE_RATIO: (i32, i32) = (2, 5);
/// 화면 가장자리에 남기는 틈
const SCREEN_MARGIN: i32 = 8;
/// 아무리 좁아도 이보다 작게 줄이지 않는다
const MIN_ICON_SIZE: i32 = 24;
/// 최소화 칸의 자리가 정해지기를 기다리는 프레임 수. 넘으면 그때의 자리를 알린다
const SLOT_FRAMES: u32 = 60;

/// 끄는 Dock 아이콘의 앱(.desktop 파일 ID). 셸 안에서만 오가는 형식이라 다른 앱은 받지 않는다
#[derive(Debug)]
struct DockDrag(String);

/// 길게 누른 누르기. 떼어도 앱을 열지 않는다
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    /// 마우스: 누르는 동안 메뉴가 떴다
    Pointer,
    /// 손가락: 아이콘이 들렸다. 움직이면 끌고, 떼면 메뉴를 연다
    Finger,
}

/// 앱 단추가 가리키는 앱. 단추의 처리기가 붙드는 것이라 위젯은 넣지 않는다(단추를 붙들면 칸을 다시 만들어도
/// 옛 단추가 남는다). 처리기는 단추를 제스처에서 얻는다
struct AppData {
    /// 이 앱의 창이 알리는 앱 ID들(apps.rs). 설치된 앱이 아니면 그 창의 앱 ID 하나다
    ids: Vec<String>,
    /// 설치된 앱. 없으면 고정할 수 없다
    info: Option<gio_unix::DesktopAppInfo>,
    /// .desktop 파일 ID
    desktop_id: Option<String>,
    /// 설치되지 않은 앱이면 앞으로 가져올 창의 앱 ID
    app_id: String,
}

/// Dock의 앱 단추 하나 (고정 칸이나 실행 중인 앱 칸)
#[derive(Clone)]
struct AppItem {
    data: Rc<AppData>,
    button: gtk::Button,
    dot: gtk::Box,
}

/// 고정 칸에 보이는 것
struct Shown {
    pin: Pin,
    widget: gtk::Widget,
    /// 앱 칸이면 그 단추 (모든 앱 단추는 없다)
    app: Option<AppItem>,
}

/// 끄는 중인 아이콘
struct DragState {
    id: String,
    /// 고정 칸에서 끌었으면 그 단추. 끄는 동안 숨기고 빈칸이 대신 다닌다. 그런 앱만 밖에 놓아 뺄 수 있다
    source: Option<gtk::Widget>,
    /// Dock 밖에 [`REMOVE_DELAY`] 머물러 놓으면 Dock에서 뺄 차례다
    armed: bool,
    timer: Option<glib::SourceId>,
    /// 끄는 아이콘 위의 "제거"
    hint: gtk::Label,
}

struct Inner {
    dock: gtk::Box,
    pinned_box: gtk::Box,
    separator: gtk::Separator,
    running: gtk::Box,
    /// 끌어 놓을 자리에 벌어지는 빈칸
    gap: gtk::Box,
    tr: Rc<Translations>,
    launcher: Launcher,
    toplevels: Option<Toplevels>,
    settings: Option<gio::Settings>,
    defaults: Vec<Pin>,
    /// shell.toml이 앱에 붙인 이름 (.desktop 파일 ID → Fluent 메시지 ID)
    labels: HashMap<String, String>,
    apps_label: String,
    icon_size: Rc<Cell<i32>>,
    pins: RefCell<Vec<Pin>>,
    shown: RefCell<Vec<Shown>>,
    /// 구분선 뒤에 놓인 실행 중인 앱. None이면 다음에 반드시 다시 늘어놓는다
    extra: RefCell<Option<Vec<String>>>,
    fit: RefCell<Option<Rc<dyn Fn()>>>,
    drag: RefCell<Option<DragState>>,
    menu: RefCell<Option<gtk::PopoverMenu>>,
    menu_press: RefCell<Option<context_menu::OpeningPress>>,
    rebuild_pending: Cell<bool>,
}

#[derive(Clone)]
struct Dock(Rc<Inner>);

/// 누른 장치가 터치 화면인지
fn by_finger(gesture: &impl IsA<gtk::Gesture>) -> bool {
    gesture
        .device()
        .is_some_and(|device| device.source() == gdk::InputSource::Touchscreen)
}

impl Dock {
    fn fit(&self) {
        let fit = self.0.fit.borrow().clone();
        if let Some(fit) = fit {
            fit();
        }
    }

    /// 지금 아이콘 크기 (화면에 맞춰 줄였으면 줄인 크기)
    fn shown_icon_size(&self) -> i32 {
        let mut parts = DockParts::default();
        parts.collect(self.0.dock.upcast_ref());
        parts
            .icons
            .first()
            .map_or(self.0.icon_size.get(), gtk::Image::pixel_size)
    }

    /// 고정 칸을 목록대로 다시 만든다
    fn rebuild_pins(&self) {
        let inner = &self.0;
        inner.rebuild_pending.set(false);
        self.hide_gap();
        while let Some(child) = inner.pinned_box.first_child() {
            inner.pinned_box.remove(&child);
        }
        let mut shown = Vec::new();
        for pin in inner.pins.borrow().iter() {
            match pin {
                Pin::Apps => {
                    let button = launcher::dock_button(
                        &inner.launcher,
                        &inner.tr.get(&inner.apps_label),
                        inner.icon_size.get(),
                    );
                    inner.pinned_box.append(&button);
                    shown.push(Shown {
                        pin: pin.clone(),
                        widget: button.upcast(),
                        app: None,
                    });
                }
                Pin::App(id) => {
                    let Some(info) = gio_unix::DesktopAppInfo::new(id) else {
                        eprintln!("bunt-shell: {id} is not installed; skipping it");
                        continue;
                    };
                    let name = match inner.labels.get(id) {
                        Some(label) => inner.tr.get(label),
                        None => info.name().into(),
                    };
                    let item = self.app_item(Some(info), &name, apps::stem(id));
                    inner.pinned_box.append(&item.button);
                    shown.push(Shown {
                        pin: pin.clone(),
                        widget: item.button.clone().upcast(),
                        app: Some(item),
                    });
                }
            }
        }
        inner.shown.replace(shown);
        // 고정 칸이 바뀌면 구분선 뒤의 앱도 바뀐다 (고정한 앱은 빠지고 뺀 앱은 들어온다)
        inner.extra.replace(None);
        self.refresh();
        self.fit();
    }

    /// 다음 차례에 고정 칸을 다시 만든다. 메뉴 항목이나 끌어 놓기의 처리기 안에서 그 단추를 지우지 않게 한다
    fn schedule_rebuild(&self) {
        if self.0.rebuild_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(&self.0);
        glib::idle_add_local_once(move || {
            if let Some(inner) = weak.upgrade() {
                Dock(inner).rebuild_pins();
            }
        });
    }

    /// 실행 중 표시 점과 구분선 뒤의 실행 중인 앱을 창 목록에 맞춘다
    fn refresh(&self) {
        let inner = &self.0;
        let Some(toplevels) = &inner.toplevels else {
            return;
        };
        let open = toplevels.list();
        let pinned_ids: Vec<Vec<String>> = inner
            .shown
            .borrow()
            .iter()
            .filter_map(|shown| shown.app.as_ref())
            .map(|app| {
                let on = open
                    .iter()
                    .any(|toplevel| apps::same_app(&app.data.ids, &toplevel.app_id));
                app.dot.set_opacity(if on { 1.0 } else { 0.0 });
                app.data.ids.clone()
            })
            .collect();
        let mut extra: Vec<String> = Vec::new();
        for toplevel in open {
            let id = toplevel.app_id;
            if !id.is_empty()
                && !pinned_ids.iter().any(|ids| apps::same_app(ids, &id))
                && !extra.contains(&id)
            {
                extra.push(id);
            }
        }
        // 창 제목만 바뀌는 것처럼 목록이 같으면 단추를 다시 만들지 않는다
        if inner.extra.borrow().as_ref() == Some(&extra) {
            return;
        }
        while let Some(child) = inner.running.first_child() {
            inner.running.remove(&child);
        }
        for app_id in &extra {
            let info = apps::for_window(app_id);
            let name = info
                .as_ref()
                .map(|info| info.name().to_string())
                .unwrap_or_else(|| app_id.clone());
            let item = self.app_item(info, &name, app_id);
            item.dot.set_opacity(1.0);
            inner.running.append(&item.button);
        }
        inner.separator.set_visible(!extra.is_empty());
        inner.extra.replace(Some(extra));
        // 실행 중인 앱이 늘거나 줄면 화면에 들도록 다시 맞춘다
        self.fit();
    }

    /// 앱 단추: 누르면 실행 중인 앱의 창을 앞으로 가져오거나 실행하고, 오른쪽 단추나 길게 누르기로 단축 메뉴를 열고,
    /// 끌어서 고정 칸에 놓는다
    fn app_item(
        &self,
        info: Option<gio_unix::DesktopAppInfo>,
        name: &str,
        app_id: &str,
    ) -> AppItem {
        let image = app_image(info.as_ref(), self.0.icon_size.get());
        let (content, dot) = app_button_content(&image);
        let button = gtk::Button::builder()
            .child(&content)
            .tooltip_text(name)
            .css_classes(["dock-item"])
            .build();
        let ids = match &info {
            Some(info) => apps::window_ids(info),
            None => vec![app_id.to_owned()],
        };
        let desktop_id = info.as_ref().and_then(|info| info.id()).map(String::from);
        let data = Rc::new(AppData {
            ids,
            info,
            desktop_id,
            app_id: app_id.to_owned(),
        });
        let held: Rc<Cell<Option<Hold>>> = Rc::default();

        // 새 누르기마다 길게 누른 표시를 지운다. 단추의 누르기 처리보다 먼저 본다
        let press = gtk::GestureClick::builder()
            .button(0)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let reset = held.clone();
        press.connect_pressed(move |gesture, _, _, _| {
            reset.set(None);
            if let Some(button) = gesture.widget() {
                button.remove_css_class("dock-lifted");
            }
        });
        button.add_controller(press);

        let (weak, clicked, hold) = (Rc::downgrade(&self.0), data.clone(), held.clone());
        button.connect_clicked(move |button| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let dock = Dock(inner);
            match hold.take() {
                // 메뉴는 누르는 동안 떴다. 그 누르기가 끝났다
                Some(Hold::Pointer) => dock.menu_press_ended(),
                // 들린 아이콘을 끌지 않고 뗐다: 메뉴를 연다
                Some(Hold::Finger) => {
                    button.remove_css_class("dock-lifted");
                    dock.open_menu(&clicked, button);
                    dock.menu_press_ended();
                }
                None => match &clicked.info {
                    Some(info) => activate_or_launch(info, dock.0.toplevels.as_ref(), button),
                    // .desktop 파일이 없는 실행 중인 앱: 창만 앞으로 가져온다
                    None => {
                        if let Some(toplevels) = &dock.0.toplevels {
                            toplevels.activate_app(&clicked.app_id);
                        }
                    }
                },
            }
        });

        // 오른쪽 단추 (터치패드의 두 손가락 누르기도 같다)
        let secondary = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .build();
        let (weak, menu_data) = (Rc::downgrade(&self.0), data.clone());
        secondary.connect_pressed(move |gesture, _, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let button = gesture.widget().and_downcast::<gtk::Button>();
            if let (Some(inner), Some(button)) = (weak.upgrade(), button) {
                Dock(inner).open_menu(&menu_data, &button);
            }
        });
        // 메뉴를 연 누르기를 메뉴 밖(이 단추)에서 뗐다. 메뉴가 입력을 잡으면 짝을 잃은 떼기로 온다
        let weak = Rc::downgrade(&self.0);
        secondary.connect_released(move |_, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                Dock(inner).menu_press_ended();
            }
        });
        let weak = Rc::downgrade(&self.0);
        secondary.connect_unpaired_release(move |_, _, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                Dock(inner).menu_press_ended();
            }
        });
        button.add_controller(secondary);

        // 길게 누르기: 마우스는 메뉴를 바로 열고(macOS), 손가락은 아이콘을 들어 끌 수 있게 한다(iPadOS)
        let long_press = gtk::GestureLongPress::new();
        let (weak, menu_data, hold) = (Rc::downgrade(&self.0), data.clone(), held.clone());
        long_press.connect_pressed(move |gesture, _, _| {
            let button = gesture.widget().and_downcast::<gtk::Button>();
            let (Some(inner), Some(button)) = (weak.upgrade(), button) else {
                return;
            };
            if by_finger(gesture) {
                hold.set(Some(Hold::Finger));
                button.add_css_class("dock-lifted");
            } else {
                hold.set(Some(Hold::Pointer));
                Dock(inner).open_menu(&menu_data, &button);
            }
        });
        button.add_controller(long_press);

        // 끌기: 설치된 앱만 고정할 수 있다
        if data.desktop_id.is_some() {
            button.add_controller(self.drag_source(&data, &held));
        }
        AppItem { data, button, dot }
    }

    fn drag_source(&self, data: &Rc<AppData>, held: &Rc<Cell<Option<Hold>>>) -> gtk::DragSource {
        let source = gtk::DragSource::new();
        source.set_actions(gdk::DragAction::MOVE);
        let (id, hold) = (data.desktop_id.clone(), held.clone());
        source.connect_prepare(move |source, _, _| {
            let id = id.clone()?;
            // 손가락은 길게 눌러 든 아이콘만, 마우스는 메뉴가 뜨지 않은 누르기만 끈다
            let allowed = matches!(
                (by_finger(source), hold.get()),
                (true, Some(Hold::Finger)) | (false, None)
            );
            if !allowed {
                return None;
            }
            let value = glib::BoxedAnyObject::new(DockDrag(id)).to_value();
            Some(gdk::ContentProvider::for_value(&value))
        });
        let (weak, dragged, hold) = (Rc::downgrade(&self.0), data.clone(), held.clone());
        source.connect_drag_begin(move |source, drag| {
            hold.set(None);
            let button = source.widget().and_downcast::<gtk::Button>();
            if let Some(button) = &button {
                button.remove_css_class("dock-lifted");
            }
            if let (Some(inner), Some(button)) = (weak.upgrade(), button) {
                Dock(inner).begin_drag(&dragged, &button, drag);
            }
        });
        let weak = Rc::downgrade(&self.0);
        source.connect_drag_cancel(move |_, _, reason| {
            weak.upgrade()
                .is_some_and(|inner| Dock(inner).cancel_drag(reason))
        });
        let weak = Rc::downgrade(&self.0);
        source.connect_drag_end(move |_, _, _| {
            if let Some(inner) = weak.upgrade() {
                Dock(inner).end_drag();
            }
        });
        source
    }

    /// 앱 아이콘 위에 단축 메뉴를 연다
    fn open_menu(&self, data: &AppData, button: &gtk::Button) {
        let inner = &self.0;
        if let Some(open) = inner.menu.take() {
            open.popdown();
        }
        let windows: Vec<Toplevel> = inner
            .toplevels
            .as_ref()
            .map(|toplevels| {
                toplevels
                    .list()
                    .into_iter()
                    .filter(|window| apps::same_app(&data.ids, &window.app_id))
                    .collect()
            })
            .unwrap_or_default();
        let pinned = data
            .desktop_id
            .as_deref()
            .is_some_and(|id| dock_pins::contains(&inner.pins.borrow(), id));
        let target = dock_menu::Target {
            info: data.info.clone(),
            pinned,
            windows,
        };
        let (weak, id) = (Rc::downgrade(&self.0), data.desktop_id.clone());
        let keep = move |keep: bool| {
            if let (Some(inner), Some(id)) = (weak.upgrade(), &id) {
                Dock(inner).keep(id, keep);
            }
        };
        // 실행할 때는 화면만 알면 된다. 단추를 붙들지 않는다(메뉴가 단추의 자식이다)
        let (info, dock) = (data.info.clone(), inner.dock.clone());
        let start = move || {
            if let Some(info) = &info {
                launch(info, &dock);
            }
        };
        let requests = dock_menu::Requests {
            keep: Box::new(keep),
            launch: Box::new(start),
        };
        let (model, actions) =
            dock_menu::build(&inner.tr, target, inner.toplevels.as_ref(), requests);
        let popover = gtk::PopoverMenu::from_model(Some(&model));
        popover.insert_action_group(dock_menu::ACTIONS, Some(&actions));
        popover.set_parent(button);
        // macOS처럼 아이콘 위에 화살표 없이 뜬다
        popover.set_position(gtk::PositionType::Top);
        popover.set_has_arrow(false);
        menu_names::follow(&popover);
        popover.connect_closed(|popover| {
            let popover = popover.clone();
            glib::idle_add_local_once(move || {
                // 고정 칸을 다시 만들며 단추가 먼저 사라졌을 수 있다
                if popover.parent().is_some() {
                    popover.unparent();
                }
            });
        });
        let press = context_menu::popup(&popover);
        inner.menu_press.replace(Some(press));
        inner.menu.replace(Some(popover));
    }

    /// 메뉴를 연 누르기가 끝났다. 이제부터 메뉴는 보통처럼 눌린다 (context_menu.rs)
    fn menu_press_ended(&self) {
        if let Some(press) = self.0.menu_press.borrow().as_ref() {
            press.ended();
        }
    }

    /// 단축 메뉴의 Dock에 유지(true)·Dock에서 제거(false). 더하는 앱은 고정 칸 끝에 둔다
    fn keep(&self, id: &str, keep: bool) {
        let pins = self.0.pins.borrow().clone();
        let changed = match keep {
            true if dock_pins::contains(&pins, id) => return,
            true => dock_pins::place(&pins, id, pins.len()),
            false => dock_pins::remove(&pins, id),
        };
        self.set_pins(changed);
    }

    /// 고정 목록을 바꾸고 셸 설정에 적는다. 고정 칸은 다음 차례에 다시 만든다
    fn set_pins(&self, pins: Vec<Pin>) {
        if *self.0.pins.borrow() == pins {
            return;
        }
        if let Some(settings) = &self.0.settings {
            dock_pins::save(settings, &pins);
        }
        self.0.pins.replace(pins);
        self.schedule_rebuild();
    }

    /// 셸 설정의 고정 목록이 바뀌었다 (이 셸이 적었거나 다른 곳에서 바꿨다)
    fn reload_pins(&self, settings: &gio::Settings) {
        let pins = dock_pins::load(Some(settings), &self.0.defaults);
        if *self.0.pins.borrow() != pins {
            self.0.pins.replace(pins);
            self.schedule_rebuild();
        }
    }

    fn begin_drag(&self, data: &AppData, button: &gtk::Button, drag: &gdk::Drag) {
        let inner = &self.0;
        // 손가락으로 든 뒤 끌었으면 떠 있던 메뉴를 닫는다
        if let Some(menu) = inner.menu.take() {
            menu.popdown();
        }
        let Some(id) = data.desktop_id.clone() else {
            return;
        };
        let from_pinned = inner.shown.borrow().iter().any(|shown| shown.pin.is(&id));
        let size = self.shown_icon_size();
        let hint = gtk::Label::builder()
            .label(inner.tr.get("dock-remove"))
            .css_classes(["dock-remove-hint"])
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        hint.set_size_request(-1, HINT_HEIGHT);
        hint.set_opacity(0.0);
        let image = app_image(data.info.as_ref(), size);
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(HINT_SPACING)
            .css_classes(["dock-drag"])
            .build();
        content.append(&hint);
        content.append(&image);
        if let Ok(icon) = gtk::DragIcon::for_drag(drag).downcast::<gtk::DragIcon>() {
            icon.set_child(Some(&content));
        }
        // 손가락·포인터가 아이콘 가운데를 잡는다
        let (_, width, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
        drag.set_hotspot(width / 2, HINT_HEIGHT + HINT_SPACING + size / 2);
        let source = from_pinned.then(|| button.clone().upcast::<gtk::Widget>());
        if let Some(source) = &source {
            source.set_visible(false);
        }
        inner.drag.replace(Some(DragState {
            id,
            source,
            armed: false,
            timer: None,
            hint,
        }));
    }

    /// 끄는 아이콘이 Dock 위에 있다: "제거"를 거두고 놓을 자리에 빈칸을 벌린다
    fn drag_over(&self, x: f64) {
        {
            let mut drag = self.0.drag.borrow_mut();
            let Some(state) = drag.as_mut() else {
                return;
            };
            if let Some(timer) = state.timer.take() {
                timer.remove();
            }
            state.armed = false;
            state.hint.set_opacity(0.0);
        }
        self.show_gap(self.gap_at(x));
    }

    /// 끄는 아이콘이 Dock 밖으로 나갔다. 고정 앱이면 잠시 뒤 "제거"를 띄운다
    fn drag_left(&self) {
        self.hide_gap();
        let mut drag = self.0.drag.borrow_mut();
        let Some(state) = drag.as_mut() else {
            return;
        };
        if state.source.is_none() || state.timer.is_some() || state.armed {
            return;
        }
        let weak = Rc::downgrade(&self.0);
        state.timer = Some(glib::timeout_add_local_once(REMOVE_DELAY, move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            if let Some(state) = inner.drag.borrow_mut().as_mut() {
                state.timer = None;
                state.armed = true;
                state.hint.set_opacity(1.0);
            }
        }));
    }

    /// Dock에 놓았다: 그 자리에 고정한다
    fn dropped(&self, id: &str, x: f64) -> bool {
        let gap = self.gap_at(x);
        let shown: Vec<Pin> = self
            .0
            .shown
            .borrow()
            .iter()
            .filter(|shown| !shown.pin.is(id))
            .map(|shown| shown.pin.clone())
            .collect();
        let pins = self.0.pins.borrow().clone();
        let index = dock_pins::index_for_gap(&pins, id, &shown, gap);
        self.set_pins(dock_pins::place(&pins, id, index));
        true
    }

    /// 아무 데도 놓지 못한 끌기. "제거"가 뜬 고정 앱이면 Dock에서 뺀다(true면 아이콘이 돌아가는 그림이 없다)
    fn cancel_drag(&self, reason: gdk::DragCancelReason) -> bool {
        let remove = match self.0.drag.borrow().as_ref() {
            Some(state) if state.armed && state.source.is_some() => Some(state.id.clone()),
            _ => None,
        };
        match remove {
            Some(id) if reason == gdk::DragCancelReason::NoTarget => {
                self.keep(&id, false);
                true
            }
            _ => false,
        }
    }

    fn end_drag(&self) {
        let Some(state) = self.0.drag.take() else {
            return;
        };
        if let Some(timer) = state.timer {
            timer.remove();
        }
        if let Some(source) = &state.source {
            source.set_visible(true);
        }
        self.hide_gap();
    }

    /// 고정 칸(끄는 앱 빼고) 가운데 몇 번째 앞에 놓는지. 가운데가 `x`보다 왼쪽인 칸을 센다
    fn gap_at(&self, x: f64) -> usize {
        let inner = &self.0;
        let dragged = inner.drag.borrow().as_ref().map(|state| state.id.clone());
        inner
            .shown
            .borrow()
            .iter()
            .filter(|shown| !dragged.as_deref().is_some_and(|id| shown.pin.is(id)))
            .filter_map(|shown| shown.widget.compute_bounds(&inner.dock))
            .filter(|bounds| f64::from(bounds.x() + bounds.width() / 2.0) < x)
            .count()
    }

    /// 고정 칸의 `gap`번째(끄는 앱 빼고) 앞에 빈칸을 둔다
    fn show_gap(&self, gap: usize) {
        let inner = &self.0;
        let dragged = inner.drag.borrow().as_ref().map(|state| state.id.clone());
        let before: Option<gtk::Widget> = match gap {
            0 => None,
            _ => inner
                .shown
                .borrow()
                .iter()
                .filter(|shown| !dragged.as_deref().is_some_and(|id| shown.pin.is(id)))
                .nth(gap - 1)
                .map(|shown| shown.widget.clone()),
        };
        let size = self.shown_icon_size();
        inner.gap.set_size_request(size + ITEM_PADDING, -1);
        if inner.gap.parent().is_none() {
            inner.pinned_box.append(&inner.gap);
        }
        // 마지막 칸 뒤라면 끝에, 아니면 그 칸 뒤에
        let after = before.or_else(|| match gap {
            0 => None,
            _ => inner.pinned_box.last_child(),
        });
        inner
            .pinned_box
            .reorder_child_after(&inner.gap, after.as_ref());
    }

    fn hide_gap(&self) {
        let inner = &self.0;
        if inner.gap.parent().is_some() {
            inner.pinned_box.remove(&inner.gap);
        }
    }

    /// Dock 전체가 끄는 아이콘을 받는다
    fn accept_drops(&self) {
        let target =
            gtk::DropTarget::new(glib::BoxedAnyObject::static_type(), gdk::DragAction::MOVE);
        let weak = Rc::downgrade(&self.0);
        target.connect_enter(move |_, x, _| {
            if let Some(inner) = weak.upgrade() {
                Dock(inner).drag_over(x);
            }
            gdk::DragAction::MOVE
        });
        let weak = Rc::downgrade(&self.0);
        target.connect_motion(move |_, x, _| {
            if let Some(inner) = weak.upgrade() {
                Dock(inner).drag_over(x);
            }
            gdk::DragAction::MOVE
        });
        let weak = Rc::downgrade(&self.0);
        target.connect_leave(move |_| {
            if let Some(inner) = weak.upgrade() {
                Dock(inner).drag_left();
            }
        });
        let weak = Rc::downgrade(&self.0);
        target.connect_drop(move |_, value, x, _| {
            let id = value.get::<glib::BoxedAnyObject>().ok().and_then(|object| {
                object
                    .try_borrow::<DockDrag>()
                    .ok()
                    .map(|drag| drag.0.clone())
            });
            match (weak.upgrade(), id) {
                (Some(inner), Some(id)) => Dock(inner).dropped(&id, x),
                _ => false,
            }
        });
        self.0.dock.add_controller(target);
    }
}

/// 최소화한 창 단추: 창 그림의 오른쪽 아래에 앱 아이콘을 얹는다(macOS). 누르면 그 창이 돌아온다.
/// 창 그림은 아이콘처럼 아이콘 크기의 정사각형 안에 비율을 지켜 그린다(fit_icons가 함께 줄인다).
/// 그림이 없으면(컴포지터가 그리지 못했으면) 앱 아이콘만 그린다. 칸의 자리를 잴 그림(창 그림이나 앱
/// 아이콘)도 돌려준다
fn minimized_button(window: &Minimized, icon_size: i32) -> (gtk::Button, gtk::Image) {
    let info = apps::for_window(&window.app_id);
    let overlay = gtk::Overlay::new();
    let picture = match &window.thumbnail {
        Some(texture) => {
            let picture = gtk::Image::from_paintable(Some(texture));
            picture.set_pixel_size(icon_size);
            picture.add_css_class("dock-window");
            overlay.set_child(Some(&picture));
            let badge = app_image(info.as_ref(), badge_size(icon_size));
            badge.add_css_class("dock-badge");
            badge.set_halign(gtk::Align::End);
            badge.set_valign(gtk::Align::End);
            overlay.add_overlay(&badge);
            picture
        }
        None => {
            let icon = app_image(info.as_ref(), icon_size);
            overlay.set_child(Some(&icon));
            icon
        }
    };
    // 실행 중 표시 점은 늘 비워 두지만 자리는 남겨 다른 아이콘과 높이를 맞춘다
    let (content, _dot) = app_button_content(&overlay);
    let name = match window.title.is_empty() {
        false => window.title.clone(),
        true => info
            .as_ref()
            .map(|info| info.name().to_string())
            .unwrap_or_else(|| window.app_id.clone()),
    };
    let button = gtk::Button::builder()
        .child(&content)
        .tooltip_text(&name)
        .css_classes(["dock-item", "dock-minimized"])
        .build();
    button.update_property(&[gtk::accessible::Property::Label(&name)]);
    let id = window.id;
    button.connect_clicked(move |_| minimized::restore(id));
    (button, picture)
}

/// 최소화 칸의 자리를 컴포지터에 알린다(minimized::report_slots). GTK는 다음 프레임에 자리를 정하므로
/// 프레임마다 재어 두 프레임 잇달아 같으면 알린다. 칸이 바뀌거나(최소화, 되돌리기) 아이콘 크기가 바뀌거나
/// 앞의 앱이 늘어 칸이 옮겨 갈 때마다 다시 잰다
struct SlotReporter {
    window: gtk::ApplicationWindow,
    /// 최소화 번호와 칸의 그림
    slots: RefCell<Vec<(u32, gtk::Image)>>,
    /// 마지막으로 알린 자리. 같으면 다시 보내지 않는다
    sent: RefCell<Option<Vec<minimized::Slot>>>,
    tick: RefCell<Option<gtk::TickCallbackId>>,
}

impl SlotReporter {
    fn new(window: &gtk::ApplicationWindow) -> Rc<Self> {
        Rc::new(Self {
            window: window.clone(),
            slots: RefCell::default(),
            sent: RefCell::default(),
            tick: RefCell::default(),
        })
    }

    /// 다음 프레임부터 자리를 잰다. 재던 중이면 처음부터 다시 잰다
    fn schedule(self: &Rc<Self>) {
        if let Some(tick) = self.tick.take() {
            tick.remove();
        }
        let weak = Rc::downgrade(self);
        let previous: RefCell<Option<Vec<minimized::Slot>>> = RefCell::default();
        let frames = Cell::new(0);
        let tick = self.window.add_tick_callback(move |_, _| {
            let Some(reporter) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let now = reporter.measure();
            frames.set(frames.get() + 1);
            if (now.is_some() && *previous.borrow() == now) || frames.get() >= SLOT_FRAMES {
                // 이 처리기는 끝나며 스스로 빠지므로 번호만 버린다
                reporter.tick.take();
                if let Some(slots) = now.or_else(|| previous.take()) {
                    reporter.send(slots);
                }
                return glib::ControlFlow::Break;
            }
            previous.replace(now);
            glib::ControlFlow::Continue
        });
        self.tick.replace(Some(tick));
    }

    /// 칸의 자리(Dock 표면 안 좌표). 아직 자리를 받지 못한 칸이 있으면 None
    fn measure(&self) -> Option<Vec<minimized::Slot>> {
        let (dx, dy) = self.window.surface_transform();
        self.slots
            .borrow()
            .iter()
            .map(|(id, image)| {
                let bounds = image.compute_bounds(&self.window)?;
                slot_in(
                    *id,
                    (
                        f64::from(bounds.x()) + dx,
                        f64::from(bounds.y()) + dy,
                        f64::from(bounds.width()),
                        f64::from(bounds.height()),
                    ),
                    image.pixel_size(),
                )
            })
            .collect()
    }

    fn send(&self, slots: Vec<minimized::Slot>) {
        if self.sent.borrow().as_ref() == Some(&slots) {
            return;
        }
        minimized::report_slots(&slots);
        self.sent.replace(Some(slots));
    }
}

/// 그림 위젯의 자리(`bounds`: x, y, 너비, 높이)에서 그림이 그려지는 칸: 가운데의 `pixel_size` 정사각형
/// (GtkImage는 그림을 그 크기로 가운데에 그린다). 자리가 아직 없으면 None
fn slot_in(
    id: u32,
    (x, y, width, height): (f64, f64, f64, f64),
    pixel_size: i32,
) -> Option<minimized::Slot> {
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let side = f64::from(pixel_size.max(1)).min(width).min(height);
    Some((
        id,
        (x + (width - side) / 2.0).round() as i32,
        (y + (height - side) / 2.0).round() as i32,
        side.round() as i32,
        side.round() as i32,
    ))
}

/// 창 그림 위 앱 아이콘의 크기
fn badge_size(icon_size: i32) -> i32 {
    (icon_size * BADGE_RATIO.0 / BADGE_RATIO.1).max(12)
}

fn app_image(info: Option<&gio_unix::DesktopAppInfo>, icon_size: i32) -> gtk::Image {
    let image = match info.and_then(|info| info.icon()) {
        Some(icon) => gtk::Image::from_gicon(&icon),
        None => gtk::Image::from_icon_name("application-x-executable"),
    };
    image.set_pixel_size(icon_size);
    image
}

pub fn build(
    app: &gtk::Application,
    config: &Config,
    tr: &Rc<Translations>,
    toplevels: Option<&Toplevels>,
    launcher: &Launcher,
) -> gtk::ApplicationWindow {
    let window = layer_window(app, "bunt-dock");
    window.set_anchor(Edge::Bottom, true);
    window.set_margin(Edge::Bottom, config.dock.margin_bottom);
    window.auto_exclusive_zone_enable();
    // 판 둘레의 그림자 여백은 클릭을 받지 않는다
    clip_input_to_child(&window);
    // gtk4-layer-shell은 표면 크기를 전체 화면 창의 크기처럼 GTK에 알리고, GTK는 다음 알림이 올
    // 때까지 그 크기를 쓴다. 크기를 바꿀 수 있는 창이면 최소 크기보다 작을 때만 늘려서, 아이콘이
    // 작아져도 Dock은 줄지 않는다. 크기를 바꿀 수 없는 창은 그 크기를 내용의 크기로 맞춘다
    window.set_resizable(false);

    let settings = shell_settings();
    // 고른 크기. 화면에 다 들어가지 않으면 fit_icons가 이보다 줄인다
    let icon_size = Rc::new(Cell::new(
        settings
            .as_ref()
            .map_or(DEFAULT_ICON_SIZE, |settings| settings.int(SIZE_KEY)),
    ));
    let dock = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(ITEM_SPACING)
        .css_classes(["dock"])
        .build();
    // 고정 칸: Dock에 유지한 앱과 모든 앱 단추
    let pinned_box = gtk::Box::builder().spacing(ITEM_SPACING).build();
    let separator = gtk::Separator::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["dock-separator"])
        .visible(false)
        .build();
    let running = gtk::Box::builder().spacing(ITEM_SPACING).build();
    dock.append(&pinned_box);
    dock.append(&separator);
    dock.append(&running);
    // 최소화한 창: 오른쪽 끝, 구분선 뒤 (macOS Dock의 오른쪽 칸)
    let minimized_separator = gtk::Separator::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["dock-separator"])
        .visible(false)
        .build();
    let minimized_box = gtk::Box::builder().spacing(ITEM_SPACING).build();
    dock.append(&minimized_separator);
    dock.append(&minimized_box);

    let defaults = dock_pins::defaults(&config.dock.items);
    let mut labels = HashMap::new();
    let mut apps_label = String::from("dock-apps");
    for item in &config.dock.items {
        match item {
            DockItem::App {
                app,
                label: Some(label),
            } => {
                labels.insert(app.clone(), label.clone());
            }
            DockItem::Builtin {
                builtin: Builtin::Apps,
                label,
            } => apps_label = label.clone(),
            DockItem::App { label: None, .. } => {}
        }
    }
    let pins = dock_pins::load(settings.as_ref(), &defaults);
    let state = Dock(Rc::new(Inner {
        dock: dock.clone(),
        pinned_box,
        separator,
        running,
        gap: gtk::Box::builder().css_classes(["dock-gap"]).build(),
        tr: tr.clone(),
        launcher: launcher.clone(),
        toplevels: toplevels.cloned(),
        settings: settings.clone(),
        defaults,
        labels,
        apps_label,
        icon_size: icon_size.clone(),
        pins: RefCell::new(pins),
        shown: RefCell::default(),
        extra: RefCell::default(),
        fit: RefCell::default(),
        drag: RefCell::default(),
        menu: RefCell::default(),
        menu_press: RefCell::default(),
        rebuild_pending: Cell::new(false),
    }));
    // 셸이 끝날 때까지 둔다. 처리기들은 약한 참조만 갖는다
    let keep_alive = state.clone();
    window.connect_destroy(move |_| {
        let _ = &keep_alive;
    });

    // 아이콘 크기를 다시 맞추면 최소화 칸도 옮겨 가므로 칸의 자리를 다시 잰다
    let reporter = SlotReporter::new(&window);
    let fit: Rc<dyn Fn()> = {
        let (window, dock) = (window.clone(), dock.clone());
        let (icon_size, reporter) = (icon_size.clone(), reporter.clone());
        Rc::new(move || {
            fit_icons(&window, &dock, icon_size.get());
            reporter.schedule();
        })
    };
    state.0.fit.replace(Some(fit.clone()));
    {
        let (fit, icon_size) = (fit.clone(), icon_size.clone());
        minimized::follow(move |windows| {
            while let Some(child) = minimized_box.first_child() {
                minimized_box.remove(&child);
            }
            let mut slots = Vec::new();
            for window in &windows {
                let (button, picture) = minimized_button(window, icon_size.get());
                minimized_box.append(&button);
                slots.push((window.id, picture));
            }
            reporter.slots.replace(slots);
            minimized_separator.set_visible(!windows.is_empty());
            fit();
        });
    }

    state.rebuild_pins();
    if let Some(toplevels) = toplevels {
        let weak = Rc::downgrade(&state.0);
        toplevels.subscribe(move |_| {
            if let Some(inner) = weak.upgrade() {
                Dock(inner).refresh();
            }
        });
    }
    state.accept_drops();

    window.set_child(Some(&dock));
    if let Some(settings) = &settings {
        follow_settings(settings, &state, &icon_size, &fit);
    }
    window.present();
    fit();
    follow_monitors(&WidgetExt::display(&window), &fit);
    window
}

/// 설정 키 하나가 바뀌었을 때 할 일
type SettingChanged = dyn Fn(&gio::Settings, &str);

/// 시스템 설정의 Dock 크기, 투명도, 실행 중 표시와 Dock에 유지한 앱을 따른다
fn follow_settings(
    settings: &gio::Settings,
    state: &Dock,
    icon_size: &Rc<Cell<i32>>,
    fit: &Rc<dyn Fn()>,
) {
    // 투명도는 style.css의 .dock 바탕을 덮어쓴다
    let glass = gtk::CssProvider::new();
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &glass,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
    }
    let apply: Rc<SettingChanged> = {
        let (dock, icon_size, fit) = (state.0.dock.clone(), icon_size.clone(), fit.clone());
        let weak = Rc::downgrade(&state.0);
        Rc::new(move |settings, key| match key {
            SIZE_KEY => {
                icon_size.set(settings.int(SIZE_KEY));
                fit();
            }
            TRANSPARENCY_KEY => glass.load_from_string(&glass_css(settings.double(key))),
            INDICATORS_KEY if settings.boolean(key) => dock.remove_css_class("no-indicators"),
            INDICATORS_KEY => dock.add_css_class("no-indicators"),
            dock_pins::KEY => {
                if let Some(inner) = weak.upgrade() {
                    Dock(inner).reload_pins(settings);
                }
            }
            _ => {}
        })
    };
    for key in [SIZE_KEY, TRANSPARENCY_KEY, INDICATORS_KEY, dock_pins::KEY] {
        // 처리기가 설정 객체를 붙들어 셸이 끝날 때까지 둔다
        let (changed, keep_alive) = (apply.clone(), settings.clone());
        settings.connect_changed(Some(key), move |settings, key| {
            let _ = &keep_alive;
            changed(settings, key);
        });
        // 변경 알림은 처리기를 단 뒤 한 번 읽어야 온다
        apply(settings, key);
    }
}

/// Dock 유리의 바탕. 투명도가 0이면 불투명하고, 1이면 바탕 없이 테두리와 그림자만 남는다.
/// bunt-comp는 알파가 0.35~0.5보다 옅은 곳은 흐리지 않으므로 아주 투명하면 뒤가 그대로 비친다
fn glass_css(transparency: f64) -> String {
    let alpha = 1.0 - transparency.clamp(0.0, 1.0);
    format!(".dock {{ background-color: alpha(var(--glass-tint), {alpha:.2}); }}")
}

/// 화면 크기나 배율이 바뀌면(모니터의 논리 크기) `fit`을 부른다
fn follow_monitors(display: &gtk::gdk::Display, fit: &Rc<dyn Fn()>) {
    let watch = {
        let fit = fit.clone();
        move |monitor: &gtk::gdk::Monitor| {
            let fit = fit.clone();
            monitor.connect_geometry_notify(move |_| fit());
        }
    };
    let monitors = display.monitors();
    for monitor in monitors.iter::<gtk::gdk::Monitor>().flatten() {
        watch(&monitor);
    }
    let fit = fit.clone();
    monitors.connect_items_changed(move |monitors, position, _removed, added| {
        for index in position..position + added {
            if let Some(monitor) = monitors.item(index).and_downcast::<gtk::gdk::Monitor>() {
                watch(&monitor);
            }
        }
        fit();
    });
}

/// Dock이 화면 너비에 들어가도록 아이콘 크기를 정한다. 최소화한 창 그림도 아이콘 하나로 센다
fn fit_icons(window: &gtk::ApplicationWindow, dock: &gtk::Box, max: i32) {
    let display = WidgetExt::display(window);
    let monitor = window
        .surface()
        .and_then(|surface| display.monitor_at_surface(&surface))
        .or_else(|| display.monitors().item(0).and_downcast());
    let Some(monitor) = monitor else {
        return;
    };
    let mut parts = DockParts::default();
    parts.collect(dock.upcast_ref());
    let size = icon_size_for(
        monitor.geometry().width(),
        parts.icons.len() as i32,
        parts.separators,
        max,
    );
    for image in parts.icons {
        if image.pixel_size() != size {
            image.set_pixel_size(size);
        }
    }
    for badge in parts.badges {
        badge.set_pixel_size(badge_size(size));
    }
}

/// 아이콘 `items`개와 구분선 `separators`개가 너비 `screen`인 화면에 들어가는 가장 큰 아이콘 크기
/// (`max`까지)
fn icon_size_for(screen: i32, items: i32, separators: i32, max: i32) -> i32 {
    if items <= 0 {
        return max;
    }
    let fixed = DOCK_CHROME
        + 2 * SCREEN_MARGIN
        + (items - 1) * ITEM_SPACING
        + items * ITEM_PADDING
        + separators * SEPARATOR_WIDTH;
    ((screen - fixed) / items).clamp(MIN_ICON_SIZE.min(max), max)
}

/// Dock에서 크기를 맞출 것: 아이콘(앱 아이콘과 최소화한 창 그림), 창 그림 위 앱 아이콘, 보이는
/// 구분선 수
#[derive(Default)]
struct DockParts {
    icons: Vec<gtk::Image>,
    badges: Vec<gtk::Image>,
    separators: i32,
}

impl DockParts {
    fn collect(&mut self, widget: &gtk::Widget) {
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(image) = current.downcast_ref::<gtk::Image>() {
                match image.has_css_class("dock-badge") {
                    true => self.badges.push(image.clone()),
                    false => self.icons.push(image.clone()),
                }
            } else if current.is::<gtk::Separator>() {
                self.separators += i32::from(current.is_visible());
            } else {
                self.collect(&current);
            }
            child = current.next_sibling();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_shrink_only_when_the_dock_would_overflow() {
        // 1024×640처럼 보이는 화면에는 기본 Dock(앱 10개)이 그대로 들어간다
        assert_eq!(icon_size_for(1024, 10, 0, 48), 48);
        // 좁은 화면이나 실행 중인 앱이 많으면 줄인다
        assert_eq!(icon_size_for(640, 10, 0, 48), 41);
        assert_eq!(icon_size_for(1024, 16, 1, 48), 43);
        // 최소화한 창 칸의 구분선도 자리를 차지한다
        assert_eq!(icon_size_for(1013, 16, 1, 48), 43);
        assert_eq!(icon_size_for(1013, 16, 2, 48), 42);
        // 그래도 24보다 작게는 줄이지 않는다
        assert_eq!(icon_size_for(400, 20, 1, 48), 24);
        assert_eq!(icon_size_for(1024, 0, 0, 48), 48);
    }

    #[test]
    fn slots_are_the_centered_square_the_picture_is_drawn_in() {
        // 그림 위젯이 아이콘보다 넓게 자리를 받아도 그림은 가운데 48px 정사각형에 그려진다
        assert_eq!(
            slot_in(7, (100.0, 20.5, 60.0, 48.0), 48),
            Some((7, 106, 21, 48, 48))
        );
        assert_eq!(
            slot_in(7, (0.0, 0.0, 32.0, 32.0), 48),
            Some((7, 0, 0, 32, 32))
        );
        // 아직 자리를 받지 못했다
        assert_eq!(slot_in(7, (0.0, 0.0, 0.0, 48.0), 48), None);
    }

    #[test]
    fn badges_are_two_fifths_of_the_picture() {
        assert_eq!(badge_size(48), 19);
        assert_eq!(badge_size(96), 38);
        // 작은 Dock에서도 알아볼 수 있게 12px보다 작게는 줄이지 않는다
        assert_eq!(badge_size(24), 12);
    }

    #[test]
    fn transparency_sets_the_glass_alpha() {
        // 기본값 0.4는 style.css의 --glass(60%)와 같다
        assert_eq!(
            glass_css(0.4),
            ".dock { background-color: alpha(var(--glass-tint), 0.60); }"
        );
        assert!(glass_css(0.0).contains("1.00"));
        assert!(glass_css(2.0).contains("0.00"));
    }
}
