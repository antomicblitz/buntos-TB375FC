// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 사용자 및 그룹의 얼굴 인식 (ADR-016, DESIGN-SPEC 17장). 로그인 암호 묶음 바로 아래에 둔다.
//!
//! - 등록한 모습: 기본 모습 하나와 추가 모습(3개까지)을 칸으로 늘어놓는다. 추가 모습 칸의 − 단추로 지운다
//! - 얼굴 인식 사용: 화면 잠금 해제, 터미널의 sudo, 관리자 인증(처음에는 끈다)
//! - 시험…: 등록한 얼굴로 한 번 풀어 본다. 모두 지우기…: 암호를 받고 모두 지운다
//! - 얼굴 등록…, 다른 모습 추가: 암호 → 소개 → 위치 맞추기 → 정면 → 고개 돌리기 → 한 번 더 → 끝
//!
//! 얼굴 확인 서비스(buntos-faced, 시스템 버스의 org.buntos.Face1)가 카메라와 얼굴 정보를 쥐고 이 페이지는
//! 묻기만 한다. 얼굴 사진은 보이지 않는다: 등록하는 동안 원 안의 사람 모양 그림이 서비스가 알린 고개
//! 방향을 따라 움직인다.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    f64::consts::PI,
    rc::{Rc, Weak},
};

use bunt_face_glyph::{FaceGlyph, GlyphState};
use bunt_i18n::{FluentArgs, Translations};
use gtk4::{self as gtk, gdk, gio, glib, graphene, prelude::*, subclass::prelude::*};

use super::Context;
use crate::widgets::{
    BadgeSize, Sheet, Tint, badge, description_label, follow_dark, rich_row, subtitle_label,
    switch_row,
};

const NAME: &str = "org.buntos.Face1";
const PATH: &str = "/org/buntos/Face1";
const INTERFACE: &str = "org.buntos.Face1";
const ERROR_PREFIX: &str = "org.buntos.Face1.Error.";
/// 추가 모습은 3개까지 둔다 (face/faced의 store.rs)
const MAX_EXTRAS: usize = 3;
const CALL_TIMEOUT: i32 = 5000;
/// 암호를 확인하는 호출. PAM은 틀린 암호에 몇 초 늦게 답한다
const PASSWORD_TIMEOUT: i32 = 30_000;

/// EnrollStatus 신호: (세션, 단계, 채운 몫, 안내, yaw, pitch)
type EnrollUpdate = (String, String, f64, String, f64, f64);
/// VerifyStatus 신호: (세션, 상태, 맞은 모습이나 까닭, 걸린 초)
type VerifyUpdate = (String, String, String, f64);

/// 서비스가 알린 이 사용자의 등록
#[derive(Clone, Default)]
struct Enrollment {
    enrolled: bool,
    /// (ID, 종류 "base"·"extra", 등록한 때 유닉스 초)
    appearances: Vec<(String, String, i64)>,
    usage: HashMap<String, bool>,
}

impl Enrollment {
    fn extras(&self) -> Vec<&(String, String, i64)> {
        self.appearances
            .iter()
            .filter(|(_, kind, _)| kind == "extra")
            .collect()
    }
}

/// 서비스의 오류를 사람이 읽을 글로 바꾼다
fn error_text(tr: &Translations, err: &glib::Error) -> String {
    let name = gio::DBusError::remote_error(err);
    match name
        .as_deref()
        .and_then(|name| name.strip_prefix(ERROR_PREFIX))
    {
        Some("WrongPassword") => tr.get("face-password-wrong"),
        Some("Busy") => tr.get("face-error-busy"),
        Some("TooManyAppearances") => tr.get("face-add-full"),
        _ => crate::dbus::message(err),
    }
}

/// "extra-2" → 2
fn extra_index(id: &str) -> Option<i64> {
    id.strip_prefix("extra-")?.parse().ok()
}

/// 모습 ID의 이름 ("base" → 기본 모습, "extra-2" → 추가 모습 2)
fn appearance_name(tr: &Translations, id: &str) -> String {
    match extra_index(id) {
        Some(index) => {
            let mut args = FluentArgs::new();
            args.set("index", index);
            tr.get_with("face-extra", &args)
        }
        None => tr.get("face-base"),
    }
}

fn date_text(tr: &Translations, created: i64) -> String {
    let Ok(date) = glib::DateTime::from_unix_local(created) else {
        return String::new();
    };
    let mut args = FluentArgs::new();
    args.set("month", date.month());
    args.set("day", date.day_of_month());
    tr.get_with("face-date", &args)
}

pub struct FaceSection {
    context: Rc<Context>,
    proxy: RefCell<Option<gio::DBusProxy>>,
    /// 묶음 제목 오른쪽의 모습 수
    count: gtk::Label,
    /// 쓸 수 없거나 시험용 백엔드일 때의 줄
    status: gtk::ListBoxRow,
    status_title: gtk::Label,
    status_subtitle: gtk::Label,
    /// 등록하지 않았을 때의 줄
    empty: gtk::ListBoxRow,
    /// 등록한 모습의 칸들
    tiles_row: gtk::ListBoxRow,
    tiles: gtk::FlowBox,
    /// 얼굴 인식 사용 줄부터 지우기 줄까지. 등록하기 전에는 흐리게 둔다
    controls: Vec<gtk::ListBoxRow>,
    unlock: gtk::Switch,
    sudo: gtk::Switch,
    admin: gtk::Switch,
    enrollment: RefCell<Enrollment>,
    /// 서비스의 값으로 스위치를 맞추는 중이다 (그때의 state-set은 서비스에 보내지 않는다)
    syncing: Cell<bool>,
    enroll: RefCell<Option<Rc<EnrollSheet>>>,
    test: RefCell<Option<Rc<TestSheet>>>,
}

/// 로그인 암호 묶음 아래에 얼굴 인식 묶음을 만든다. 돌려준 값은 페이지가 붙든다
pub fn build(context: &Rc<Context>, column: &gtk::Box) -> Rc<FaceSection> {
    let tr = &context.tr;
    let (list, count) = face_group(column, &tr.get("face-heading"), &tr.get("face-footnote"));

    let (status, status_title, status_subtitle) = status_row();
    list.append(&status);

    let glyph = FaceGlyph::new(48);
    let (empty, accessories) = rich_row(
        Some(glyph.upcast_ref()),
        &tr.get("face-not-enrolled"),
        Some(&tr.get("face-not-enrolled-description")),
    );
    empty.add_css_class("face-empty-row");
    let enroll_button = gtk::Button::with_label(&tr.get("face-enroll"));
    accessories.append(&enroll_button);
    list.append(&empty);

    let tiles = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .column_spacing(12)
        .row_spacing(12)
        .min_children_per_line(1)
        .max_children_per_line(4)
        // 줄의 남는 너비를 칸에 나눠 주지 않는다 (칸은 112×120 그대로)
        .halign(gtk::Align::Start)
        .css_classes(["face-tiles"])
        .build();
    let tiles_row = gtk::ListBoxRow::builder()
        .child(&tiles)
        .activatable(false)
        .build();
    list.append(&tiles_row);

    let header = gtk::ListBoxRow::builder()
        .child(
            &gtk::Label::builder()
                .label(tr.get("face-use-for"))
                .xalign(0.0)
                .css_classes(["face-use-for"])
                .build(),
        )
        .activatable(false)
        .build();
    list.append(&header);
    let (unlock_row, unlock) = switch_row(&tr.get("face-use-unlock"), None);
    let (sudo_row, sudo) = switch_row(
        &tr.get("face-use-sudo"),
        Some(&tr.get("face-use-sudo-description")),
    );
    let (admin_row, admin) = switch_row(
        &tr.get("face-use-admin"),
        Some(&tr.get("face-use-admin-description")),
    );
    list.append(&unlock_row);
    list.append(&sudo_row);
    list.append(&admin_row);
    let (test_row, accessories) = rich_row(
        None,
        &tr.get("face-test-row"),
        Some(&tr.get("face-test-row-description")),
    );
    let test_button = gtk::Button::with_label(&tr.get("face-test-button"));
    accessories.append(&test_button);
    list.append(&test_row);
    let (delete_row, accessories) = rich_row(
        None,
        &tr.get("face-data-row"),
        Some(&tr.get("face-data-row-description")),
    );
    let delete_button = gtk::Button::builder()
        .label(tr.get("face-delete-all"))
        .css_classes(["face-delete-all"])
        .build();
    accessories.append(&delete_button);
    list.append(&delete_row);

    let section = Rc::new(FaceSection {
        context: context.clone(),
        proxy: RefCell::default(),
        count,
        status,
        status_title,
        status_subtitle,
        empty,
        tiles_row,
        tiles,
        controls: vec![
            header, unlock_row, sudo_row, admin_row, test_row, delete_row,
        ],
        unlock,
        sudo,
        admin,
        enrollment: RefCell::default(),
        syncing: Cell::new(false),
        enroll: RefCell::default(),
        test: RefCell::default(),
    });
    for (switch, purpose) in [
        (&section.unlock, "unlock"),
        (&section.sudo, "sudo"),
        (&section.admin, "admin"),
    ] {
        let weak = Rc::downgrade(&section);
        switch.connect_state_set(move |switch, on| {
            if let Some(section) = weak.upgrade()
                && !section.syncing.get()
            {
                section.set_usage(switch, purpose, on);
            }
            glib::Propagation::Proceed
        });
    }
    let weak = Rc::downgrade(&section);
    enroll_button.connect_clicked(move |_| {
        if let Some(section) = weak.upgrade() {
            section.open_enroll(false);
        }
    });
    let weak = Rc::downgrade(&section);
    test_button.connect_clicked(move |_| {
        if let Some(section) = weak.upgrade() {
            section.open_test();
        }
    });
    let weak = Rc::downgrade(&section);
    delete_button.connect_clicked(move |_| {
        if let Some(section) = weak.upgrade() {
            section.open_delete(None);
        }
    });
    // 다른 곳(다른 시스템 설정 창, 서비스의 다른 사용)에서 바뀐 것을 페이지를 다시 볼 때 따른다
    let weak = Rc::downgrade(&section);
    list.connect_map(move |_| {
        if let Some(section) = weak.upgrade() {
            section.refresh();
        }
    });
    section.show_rows(false, false);
    section.connect();
    section
}

/// 얼굴 인식 묶음. group(widgets.rs)과 같고, 제목 줄 오른쪽에 등록한 모습의 수를 둔다
fn face_group(column: &gtk::Box, title: &str, description: &str) -> (gtk::ListBox, gtk::Label) {
    let section = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();
    let header = gtk::Box::builder().spacing(12).build();
    header.append(
        &gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["settings-group-title"])
            .build(),
    );
    let count = gtk::Label::builder()
        .xalign(1.0)
        .css_classes(["face-count"])
        .build();
    header.append(&count);
    section.append(&header);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["settings-group"])
        .build();
    section.append(&list);
    section.append(&description_label(description));
    column.append(&section);
    (list, count)
}

/// 제목과 설명을 나중에 채우는 줄 (쓸 수 없음, 시험용 백엔드)
fn status_row() -> (gtk::ListBoxRow, gtk::Label, gtk::Label) {
    let title = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .css_classes(["row-title"])
        .build();
    let subtitle = subtitle_label("");
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .valign(gtk::Align::Center)
        .hexpand(true)
        .build();
    text.append(&title);
    text.append(&subtitle);
    let row = gtk::ListBoxRow::builder()
        .child(&text)
        .activatable(false)
        .visible(false)
        .build();
    (row, title, subtitle)
}

impl FaceSection {
    fn tr(&self) -> &Translations {
        &self.context.tr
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
                let Some(section) = weak.upgrade() else {
                    return;
                };
                match result {
                    Ok(proxy) => section.attach(proxy),
                    Err(err) => {
                        eprintln!("bunt-settings: {NAME}: {err}");
                        section.show_unavailable(None);
                    }
                }
            },
        );
    }

    fn attach(self: &Rc<Self>, proxy: gio::DBusProxy) {
        let weak = Rc::downgrade(self);
        proxy.connect_local("g-signal", false, move |values| {
            let name = values.get(2).and_then(|value| value.get::<String>().ok());
            let parameters = values
                .get(3)
                .and_then(|value| value.get::<glib::Variant>().ok());
            if let (Some(section), Some(name), Some(parameters)) =
                (weak.upgrade(), name, parameters)
            {
                section.signal(&name, &parameters);
            }
            None
        });
        let weak = Rc::downgrade(self);
        proxy.connect_notify_local(Some("g-name-owner"), move |_, _| {
            if let Some(section) = weak.upgrade() {
                section.refresh();
            }
        });
        self.proxy.replace(Some(proxy));
        self.refresh();
    }

    fn proxy(&self) -> Option<gio::DBusProxy> {
        self.proxy.borrow().clone()
    }

    /// 서비스의 상태와 이 사용자의 등록을 다시 읽는다. 서비스가 떠 있지 않으면 D-Bus가 띄운다
    fn refresh(self: &Rc<Self>) {
        let Some(proxy) = self.proxy() else {
            return;
        };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let properties = proxy
                .call_future(
                    "org.freedesktop.DBus.Properties.GetAll",
                    Some(&(INTERFACE,).to_variant()),
                    gio::DBusCallFlags::NONE,
                    CALL_TIMEOUT,
                )
                .await;
            let properties = match properties {
                Ok(reply) => reply
                    .get::<(HashMap<String, glib::Variant>,)>()
                    .map(|(properties,)| properties)
                    .unwrap_or_default(),
                Err(err) => {
                    eprintln!("bunt-settings: {NAME}: {err}");
                    if let Some(section) = weak.upgrade() {
                        section.show_unavailable(None);
                    }
                    return;
                }
            };
            let text = |name: &str| {
                properties
                    .get(name)
                    .and_then(|value| value.get::<String>())
                    .unwrap_or_default()
            };
            let available = properties
                .get("Available")
                .and_then(|value| value.get::<bool>())
                .unwrap_or(false);
            let (backend, reason) = (text("Backend"), text("Reason"));
            if !available {
                if let Some(section) = weak.upgrade() {
                    section.show_unavailable(Some(&reason));
                }
                return;
            }
            let enrollment = proxy
                .call_future(
                    "GetEnrollment",
                    None,
                    gio::DBusCallFlags::NONE,
                    CALL_TIMEOUT,
                )
                .await;
            let Some(section) = weak.upgrade() else {
                return;
            };
            let enrollment = enrollment
                .inspect_err(|err| eprintln!("bunt-settings: {NAME}.GetEnrollment: {err}"))
                .ok()
                .and_then(|reply| {
                    reply.get::<(bool, Vec<(String, String, i64)>, HashMap<String, bool>)>()
                });
            match enrollment {
                Some((enrolled, appearances, usage)) => {
                    section.enrollment.replace(Enrollment {
                        enrolled,
                        appearances,
                        usage,
                    });
                    section.apply(backend == "fake");
                }
                None => section.show_unavailable(None),
            }
        });
    }

    /// 쓸 수 없다: 까닭만 보이고 나머지 줄은 숨긴다. `reason`은 서비스의 Reason이고, 없으면 서비스에
    /// 닿지 못한 것이다
    fn show_unavailable(&self, reason: Option<&str>) {
        let message = match reason {
            None => "face-unavailable-service",
            Some("no-camera") => "face-unavailable-camera",
            Some("no-engine") => "face-unavailable-engine",
            Some("engine-error") => "face-unavailable-engine-error",
            Some(_) => "face-unavailable-other",
        };
        self.status_title
            .set_text(&self.tr().get("face-unavailable-title"));
        self.status_subtitle.set_text(&self.tr().get(message));
        self.status.set_visible(true);
        self.count.set_text("");
        self.show_rows(false, false);
    }

    /// 등록 상태를 줄과 스위치에 보인다
    fn apply(self: &Rc<Self>, fake: bool) {
        let enrollment = self.enrollment.borrow().clone();
        let tr = self.tr();
        // 시험용 백엔드는 가상 머신에서만 켜진다 (face/faced main.rs). 진짜 얼굴을 보지 않는다고 알린다
        self.status.set_visible(fake);
        if fake {
            self.status_title.set_text(&tr.get("face-fake-title"));
            self.status_subtitle
                .set_text(&tr.get("face-fake-description"));
        }
        self.show_rows(true, enrollment.enrolled);
        self.fill_tiles(&enrollment);
        let extras = enrollment.extras().len();
        let count = if !enrollment.enrolled {
            String::new()
        } else if extras == 0 {
            tr.get("face-count-base")
        } else {
            let mut args = FluentArgs::new();
            args.set("count", extras as i64);
            tr.get_with("face-count", &args)
        };
        self.count.set_text(&count);
        self.syncing.set(true);
        for (switch, purpose) in [
            (&self.unlock, "unlock"),
            (&self.sudo, "sudo"),
            (&self.admin, "admin"),
        ] {
            let on = enrollment.enrolled && enrollment.usage.get(purpose).copied().unwrap_or(false);
            switch.set_active(on);
            switch.set_state(on);
        }
        self.syncing.set(false);
    }

    /// 등록했으면 칸을, 아니면 등록 줄을 보인다
    fn show_rows(&self, available: bool, enrolled: bool) {
        self.empty.set_visible(available && !enrolled);
        self.tiles_row.set_visible(available && enrolled);
        for row in &self.controls {
            row.set_visible(available);
            row.set_sensitive(enrolled);
        }
    }

    fn fill_tiles(self: &Rc<Self>, enrollment: &Enrollment) {
        self.tiles.remove_all();
        if !enrollment.enrolled {
            return;
        }
        let tr = self.tr();
        let base = enrollment
            .appearances
            .iter()
            .find(|(_, kind, _)| kind == "base");
        let base_date = base
            .map(|(_, _, created)| date_text(tr, *created))
            .unwrap_or_default();
        self.tiles
            .insert(&tile(&tr.get("face-base"), &base_date, None), -1);
        let extras = enrollment.extras();
        for (id, _, created) in &extras {
            let name = appearance_name(tr, id);
            let mut args = FluentArgs::new();
            args.set("name", name.clone());
            let weak = Rc::downgrade(self);
            let id = id.clone();
            let remove = Remove {
                label: tr.get_with("face-remove-appearance", &args),
                run: Box::new(move || {
                    if let Some(section) = weak.upgrade() {
                        section.open_delete(Some(id.clone()));
                    }
                }),
            };
            self.tiles
                .insert(&tile(&name, &date_text(tr, *created), Some(remove)), -1);
        }
        let remaining = MAX_EXTRAS.saturating_sub(extras.len());
        if remaining == 0 {
            self.tiles.insert(&full_tile(&tr.get("face-add-full")), -1);
            return;
        }
        let mut args = FluentArgs::new();
        args.set("count", remaining as i64);
        let add = add_tile(
            &tr.get("face-add"),
            &tr.get_with("face-add-remaining", &args),
        );
        let weak = Rc::downgrade(self);
        add.connect_clicked(move |_| {
            if let Some(section) = weak.upgrade() {
                section.open_enroll(true);
            }
        });
        self.tiles.insert(&add, -1);
    }

    fn set_usage(self: &Rc<Self>, switch: &gtk::Switch, purpose: &'static str, on: bool) {
        let Some(proxy) = self.proxy() else {
            return;
        };
        let weak = Rc::downgrade(self);
        let switch = switch.clone();
        glib::spawn_future_local(async move {
            let result = proxy
                .call_future(
                    "SetUsage",
                    Some(&(purpose, on).to_variant()),
                    gio::DBusCallFlags::NONE,
                    CALL_TIMEOUT,
                )
                .await;
            let Some(section) = weak.upgrade() else {
                return;
            };
            match result {
                Ok(_) => {
                    section
                        .enrollment
                        .borrow_mut()
                        .usage
                        .insert(purpose.to_owned(), on);
                }
                Err(err) => {
                    eprintln!("bunt-settings: {NAME}.SetUsage: {err}");
                    section.syncing.set(true);
                    switch.set_active(!on);
                    switch.set_state(!on);
                    section.syncing.set(false);
                    section
                        .context
                        .notify_error("face-error", error_text(section.tr(), &err));
                }
            }
        });
    }

    /// 서비스의 신호를 열린 시트로 보낸다. 신호는 그 세션을 연 사용자에게만 온다
    fn signal(self: &Rc<Self>, name: &str, parameters: &glib::Variant) {
        match name {
            "EnrollStatus" => {
                let sheet = self.enroll.borrow().clone();
                if let (Some(sheet), Some(update)) = (sheet, parameters.get::<EnrollUpdate>()) {
                    sheet.status(update);
                }
            }
            "EnrollPreview" => {
                let sheet = self.enroll.borrow().clone();
                if let Some(sheet) = sheet {
                    sheet.preview(parameters);
                }
            }
            "VerifyStatus" => {
                let sheet = self.test.borrow().clone();
                if let (Some(sheet), Some(update)) = (sheet, parameters.get::<VerifyUpdate>()) {
                    sheet.status(update);
                }
            }
            _ => {}
        }
    }

    fn open_enroll(self: &Rc<Self>, alternate: bool) {
        let slot = if alternate {
            self.enrollment.borrow().extras().len() + 1
        } else {
            0
        };
        let sheet = EnrollSheet::new(self, alternate, slot);
        self.enroll.replace(Some(sheet.clone()));
        sheet.window.present();
    }

    fn open_test(self: &Rc<Self>) {
        let sheet = TestSheet::new(self);
        self.test.replace(Some(sheet.clone()));
        sheet.window.present();
        sheet.start();
    }

    /// 지우기 시트. `id`가 없으면 모두, 있으면 그 추가 모습만 지운다. 둘 다 로그인 암호를 받는다 (macOS가
    /// 지문을 지울 때처럼)
    fn open_delete(self: &Rc<Self>, id: Option<String>) {
        let tr = self.tr();
        let extras = self.enrollment.borrow().extras().len();
        let (title, what) = match &id {
            Some(id) => {
                let mut args = FluentArgs::new();
                args.set("name", appearance_name(tr, id));
                (
                    tr.get("face-delete-one-title"),
                    tr.get_with("face-delete-one-description", &args),
                )
            }
            None if extras > 0 => {
                let mut args = FluentArgs::new();
                args.set("count", extras as i64);
                (
                    tr.get("face-delete-title"),
                    tr.get_with("face-delete-all-description", &args),
                )
            }
            None => (
                tr.get("face-delete-title"),
                tr.get("face-delete-base-description"),
            ),
        };
        let description = format!("{what} {}", tr.get("face-password-needed"));
        let sheet = Sheet::new(
            self.context.window().as_ref(),
            Some(&badge("user-trash-symbolic", Tint::Red, BadgeSize::Medium)),
            &title,
            Some(&description),
            Some(&tr.get("face-cancel")),
            &tr.get("face-delete-confirm"),
        );
        sheet.confirm.remove_css_class("suggested-action");
        sheet.confirm.add_css_class("destructive-action");
        let password = sheet.add_entry(&tr.get("face-password"), true);
        let error = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .css_classes(["password-error"])
            .build();
        sheet.content.append(&error);
        let weak = Rc::downgrade(self);
        let window = sheet.window.clone();
        sheet.confirm.connect_clicked(move |confirm| {
            let Some(section) = weak.upgrade() else {
                return;
            };
            let Some(proxy) = section.proxy() else {
                return;
            };
            let text = password.text().to_string();
            if text.is_empty() {
                password.grab_focus();
                return;
            }
            confirm.set_sensitive(false);
            let (method, args) = match &id {
                Some(id) => (
                    "DeleteAppearance",
                    (id.as_str(), text.as_str()).to_variant(),
                ),
                None => ("DeleteAll", (text.as_str(),).to_variant()),
            };
            let weak = Rc::downgrade(&section);
            let (window, password, error, confirm) = (
                window.clone(),
                password.clone(),
                error.clone(),
                confirm.clone(),
            );
            glib::spawn_future_local(async move {
                let result = proxy
                    .call_future(
                        method,
                        Some(&args),
                        gio::DBusCallFlags::NONE,
                        PASSWORD_TIMEOUT,
                    )
                    .await;
                let Some(section) = weak.upgrade() else {
                    return;
                };
                confirm.set_sensitive(true);
                match result {
                    Ok(_) => {
                        window.close();
                        section.context.notify(&section.tr().get("face-deleted"));
                        section.refresh();
                    }
                    Err(err) => {
                        error.set_text(&error_text(section.tr(), &err));
                        error.set_visible(true);
                        password.set_text("");
                        password.grab_focus();
                    }
                }
            });
        });
        sheet.present();
    }

    /// 시트가 닫혔다
    fn sheet_closed(self: &Rc<Self>, refresh: bool) {
        self.enroll.replace(None);
        self.test.replace(None);
        if refresh {
            self.refresh();
        }
    }
}

/// 추가 모습 칸의 − 단추
struct Remove {
    label: String,
    run: Box<dyn Fn()>,
}

/// 모습 칸: 얼굴 기호, 이름, 등록한 날. `remove`가 있으면 오른쪽 위에 − 단추를 둔다
fn tile(title: &str, subtitle: &str, remove: Option<Remove>) -> gtk::Widget {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .css_classes(["face-tile"])
        .build();
    let glyph = FaceGlyph::new(40);
    glyph.set_halign(gtk::Align::Center);
    glyph.set_valign(gtk::Align::End);
    glyph.set_vexpand(true);
    content.append(&glyph);
    content.append(
        &gtk::Label::builder()
            .label(title)
            .css_classes(["face-tile-title"])
            .build(),
    );
    content.append(
        &gtk::Label::builder()
            .label(subtitle)
            .valign(gtk::Align::Start)
            .vexpand(true)
            .css_classes(["face-tile-subtitle"])
            .build(),
    );
    let Some(remove) = remove else {
        return content.upcast();
    };
    let overlay = gtk::Overlay::builder().child(&content).build();
    let button = gtk::Button::builder()
        .icon_name("list-remove-symbolic")
        .tooltip_text(&remove.label)
        .halign(gtk::Align::End)
        .valign(gtk::Align::Start)
        .css_classes(["face-tile-remove"])
        .build();
    button.update_property(&[gtk::accessible::Property::Label(&remove.label)]);
    let run = remove.run;
    button.connect_clicked(move |_| run());
    overlay.add_overlay(&button);
    overlay.upcast()
}

/// 다른 모습 추가 칸 (점선)
fn add_tile(title: &str, subtitle: &str) -> gtk::Button {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .valign(gtk::Align::Center)
        .build();
    content.append(&gtk::Image::from_icon_name("list-add-symbolic"));
    content.append(
        &gtk::Label::builder()
            .label(title)
            .css_classes(["face-tile-title"])
            .build(),
    );
    content.append(
        &gtk::Label::builder()
            .label(subtitle)
            .css_classes(["face-tile-subtitle"])
            .build(),
    );
    let button = gtk::Button::builder()
        .child(&content)
        .css_classes(["face-tile", "face-tile-add"])
        .build();
    button.update_property(&[gtk::accessible::Property::Label(title)]);
    button
}

/// 추가 모습을 다 채웠을 때의 칸 (누를 수 없다)
fn full_tile(text: &str) -> gtk::Widget {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .css_classes(["face-tile", "face-tile-add", "full"])
        .build();
    let icon = gtk::Image::from_icon_name("emblem-ok-symbolic");
    icon.set_valign(gtk::Align::End);
    icon.set_vexpand(true);
    content.append(&icon);
    content.append(
        &gtk::Label::builder()
            .label(text)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .justify(gtk::Justification::Center)
            .max_width_chars(10)
            .valign(gtk::Align::Start)
            .vexpand(true)
            .css_classes(["face-tile-subtitle"])
            .build(),
    );
    content.upcast()
}

/// 등록·시험 시트의 창. Sheet(widgets.rs)와 같은 모달 창이지만 단계마다 내용이 바뀐다
fn sheet_window(context: &Context, width: i32) -> gtk::Window {
    let window = gtk::Window::builder()
        .modal(true)
        .resizable(false)
        .default_width(width)
        .css_classes(["sheet", "face-sheet"])
        .build();
    // 제목 표시줄 없이 내용만 보인다 (Sheet와 같다)
    let titlebar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    titlebar.set_visible(false);
    window.set_titlebar(Some(&titlebar));
    if let Some(parent) = context.window() {
        window.set_transient_for(Some(&parent));
        window.set_application(parent.application().as_ref());
        follow_dark(&window, &parent);
    }
    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::CallbackAction::new(|widget, _| {
            if let Some(window) = widget.downcast_ref::<gtk::Window>() {
                window.close();
            }
            glib::Propagation::Stop
        })),
    ));
    window.add_controller(escape);
    window
}

/// 등록 시트의 한 단계를 마친다. 시트는 처음부터 가장 큰 단계(스캔)의 크기라(스택의 vhomogeneous) 단계가 바뀌어도
/// 커지거나 줄지 않는다. 그래서 컴포지터가 처음 가운데에 놓은 자리에서 화면 밖으로 나가지 않는다. 작은 단계는 내용을
/// 가운데에, 단추를 아래에 둔다
fn finish_page(page: &gtk::Box, buttons: &gtk::Box) {
    page.prepend(&gtk::Box::builder().vexpand(true).build());
    page.append(&gtk::Box::builder().vexpand(true).build());
    page.append(buttons);
}

fn page_box() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .css_classes(["face-sheet-page"])
        .build()
}

fn buttons_row() -> gtk::Box {
    gtk::Box::builder()
        .spacing(8)
        .halign(gtk::Align::End)
        .margin_top(6)
        .build()
}

fn centered_label(class: &str, text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .justify(gtk::Justification::Center)
        .max_width_chars(46)
        .css_classes([class])
        .build()
}

fn centered_glyph(size: i32) -> FaceGlyph {
    let glyph = FaceGlyph::new(size);
    glyph.set_halign(gtk::Align::Center);
    glyph
}

/// 카메라에 관한 작은 글 (초록 점). `live`면 카메라가 켜져 있어 점이 깜빡인다
fn camera_note(text: &str, live: bool) -> gtk::Box {
    let note = gtk::Box::builder()
        .spacing(6)
        .halign(gtk::Align::Center)
        .build();
    let dot = gtk::Box::builder()
        .valign(gtk::Align::Center)
        .css_classes(["face-camera-dot"])
        .build();
    if live {
        dot.add_css_class("live");
    }
    note.append(&dot);
    note.append(
        &gtk::Label::builder()
            .label(text)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .css_classes(["face-note"])
            .build(),
    );
    note
}

fn suggested(label: &str) -> gtk::Button {
    gtk::Button::builder()
        .label(label)
        .css_classes(["suggested-action"])
        .build()
}

/// 얼굴 등록 시트 (DESIGN-SPEC 17장): 암호 → 소개 → 위치 맞추기 → 정면 → 고개 돌리기 → 쉼 → 한 번 더 → 끝
struct EnrollSheet {
    section: Weak<FaceSection>,
    alternate: bool,
    window: gtk::Window,
    stack: gtk::Stack,
    password: gtk::PasswordEntry,
    password_error: gtk::Label,
    password_next: gtk::Button,
    start: gtk::Button,
    ring: EnrollRing,
    main: gtk::Label,
    sub: gtk::Label,
    resume: gtk::Button,
    done: gtk::Button,
    done_title: gtk::Label,
    done_text: gtk::Label,
    done_glyph: FaceGlyph,
    /// 암호 단계에서 받은 암호. 시작할 때 서비스에 넘기고 지운다
    secret: RefCell<Option<String>>,
    session: RefCell<Option<String>>,
    /// StartEnroll의 답을 기다리는 중이다. 답보다 먼저 온 신호는 모아 두었다가 답을 받으면 넘긴다
    starting: Cell<bool>,
    early: RefCell<Vec<EnrollUpdate>>,
    /// 끝났거나 그만뒀다 (창을 닫아도 서비스에 그만두라고 하지 않는다)
    finished: Cell<bool>,
}

impl EnrollSheet {
    fn new(section: &Rc<FaceSection>, alternate: bool, slot: usize) -> Rc<Self> {
        let tr = section.tr();
        let window = sheet_window(&section.context, 540);
        let title = if alternate {
            let mut args = FluentArgs::new();
            args.set("slot", slot as i64);
            tr.get_with("face-enroll-alt-title", &args)
        } else {
            tr.get("face-enroll-title")
        };
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .vhomogeneous(true)
            .build();

        // 암호
        let page = page_box();
        page.append(&centered_glyph(64));
        page.append(&centered_label("face-sheet-title", &title));
        page.append(&centered_label(
            "face-sheet-text",
            &tr.get("face-password-needed"),
        ));
        let password = gtk::PasswordEntry::builder()
            .placeholder_text(tr.get("face-password"))
            .activates_default(true)
            .halign(gtk::Align::Center)
            .width_request(260)
            .build();
        password.update_property(&[gtk::accessible::Property::Label(&tr.get("face-password"))]);
        page.append(&password);
        let password_error = centered_label("password-error", "");
        password_error.set_visible(false);
        page.append(&password_error);
        let buttons = buttons_row();
        let cancel = gtk::Button::with_label(&tr.get("face-cancel"));
        let password_next = suggested(&tr.get("face-continue"));
        buttons.append(&cancel);
        buttons.append(&password_next);
        finish_page(&page, &buttons);
        stack.add_named(&page, Some("password"));

        // 소개
        let page = page_box();
        page.append(&centered_glyph(88));
        page.append(&centered_label("face-sheet-heading", &title));
        page.append(&centered_label(
            "face-sheet-text",
            &tr.get(if alternate {
                "face-enroll-alt-intro"
            } else {
                "face-enroll-intro"
            }),
        ));
        let steps = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["settings-group", "face-steps"])
            .build();
        for (index, id) in [
            "face-enroll-step1",
            "face-enroll-step2",
            "face-enroll-step3",
        ]
        .into_iter()
        .enumerate()
        {
            let number = gtk::Label::builder()
                .label((index + 1).to_string())
                .css_classes(["face-step-number"])
                .build();
            let (row, _) = rich_row(Some(number.upcast_ref()), &tr.get(id), None);
            steps.append(&row);
        }
        page.append(&steps);
        page.append(&camera_note(&tr.get("face-enroll-privacy"), false));
        let buttons = buttons_row();
        let cancel_intro = gtk::Button::with_label(&tr.get("face-cancel"));
        let start = suggested(&tr.get("face-start"));
        buttons.append(&cancel_intro);
        buttons.append(&start);
        finish_page(&page, &buttons);
        stack.add_named(&page, Some("intro"));

        // 스캔
        let page = page_box();
        page.append(&centered_label("face-sheet-title", &title));
        let ring = EnrollRing::new();
        ring.set_halign(gtk::Align::Center);
        ring.update_property(&[gtk::accessible::Property::Label(&tr.get("face-ring"))]);
        page.append(&ring);
        let main = centered_label("face-guide", "");
        page.append(&main);
        let sub = centered_label("face-guide-sub", "");
        page.append(&sub);
        page.append(&camera_note(&tr.get("face-camera-on"), true));
        let buttons = buttons_row();
        let cancel_scan = gtk::Button::with_label(&tr.get("face-cancel"));
        let resume = suggested(&tr.get("face-continue"));
        resume.set_visible(false);
        buttons.append(&cancel_scan);
        buttons.append(&resume);
        finish_page(&page, &buttons);
        stack.add_named(&page, Some("scan"));

        // 끝
        let page = page_box();
        let done_glyph = centered_glyph(96);
        page.append(&done_glyph);
        let done_title = centered_label("face-sheet-heading", "");
        page.append(&done_title);
        let done_text = centered_label("face-sheet-text", "");
        page.append(&done_text);
        let buttons = buttons_row();
        let done = suggested(&tr.get("face-done"));
        buttons.append(&done);
        finish_page(&page, &buttons);
        stack.add_named(&page, Some("done"));

        window.set_child(Some(&stack));
        window.set_default_widget(Some(&password_next));
        let sheet = Rc::new(Self {
            section: Rc::downgrade(section),
            alternate,
            window,
            stack,
            password,
            password_error,
            password_next,
            start,
            ring,
            main,
            sub,
            resume,
            done,
            done_title,
            done_text,
            done_glyph,
            secret: RefCell::default(),
            session: RefCell::default(),
            starting: Cell::new(false),
            early: RefCell::default(),
            finished: Cell::new(false),
        });
        for button in [&cancel, &cancel_intro, &cancel_scan, &sheet.done] {
            let window = sheet.window.clone();
            button.connect_clicked(move |_| window.close());
        }
        let weak = Rc::downgrade(&sheet);
        sheet.password_next.connect_clicked(move |_| {
            if let Some(sheet) = weak.upgrade() {
                sheet.password_entered();
            }
        });
        let weak = Rc::downgrade(&sheet);
        sheet.start.connect_clicked(move |_| {
            if let Some(sheet) = weak.upgrade() {
                sheet.begin();
            }
        });
        let weak = Rc::downgrade(&sheet);
        sheet.resume.connect_clicked(move |_| {
            if let Some(sheet) = weak.upgrade() {
                sheet.resume_scan();
            }
        });
        let weak = Rc::downgrade(&sheet);
        sheet.window.connect_close_request(move |_| {
            if let Some(sheet) = weak.upgrade() {
                sheet.closed();
            }
            glib::Propagation::Proceed
        });
        sheet
    }

    fn password_entered(&self) {
        let text = self.password.text().to_string();
        if text.is_empty() {
            self.password.grab_focus();
            return;
        }
        self.password.set_text("");
        self.password_error.set_visible(false);
        self.secret.replace(Some(text));
        self.stack.set_visible_child_name("intro");
        self.window.set_default_widget(Some(&self.start));
        self.start.grab_focus();
    }

    /// 시작: 암호와 함께 서비스에 등록을 청한다. 서비스가 암호를 확인하고 카메라를 켠다
    fn begin(self: &Rc<Self>) {
        let (Some(section), Some(secret)) = (self.section.upgrade(), self.secret.take()) else {
            return;
        };
        let Some(proxy) = section.proxy() else {
            return;
        };
        self.start.set_sensitive(false);
        self.starting.set(true);
        let weak = Rc::downgrade(self);
        let alternate = self.alternate;
        glib::spawn_future_local(async move {
            let result = proxy
                .call_future(
                    "StartEnroll",
                    Some(&(secret.as_str(), alternate).to_variant()),
                    gio::DBusCallFlags::NONE,
                    PASSWORD_TIMEOUT,
                )
                .await;
            drop(secret);
            let Some(sheet) = weak.upgrade() else {
                return;
            };
            sheet.start.set_sensitive(true);
            sheet.starting.set(false);
            let Some(section) = sheet.section.upgrade() else {
                return;
            };
            match result.map(|reply| reply.get::<(String,)>()) {
                Ok(Some((session,))) => {
                    sheet.session.replace(Some(session));
                    sheet.ring.set_preview(None);
                    sheet.ring.update(Ring::default());
                    sheet.main.set_text(&section.tr().get("face-hint-start"));
                    sheet.sub.set_text("");
                    sheet.stack.set_visible_child_name("scan");
                    sheet.window.set_default_widget(None::<&gtk::Widget>);
                    for update in sheet.early.take() {
                        sheet.status(update);
                    }
                }
                Ok(None) => sheet.finish(false),
                Err(err) => {
                    sheet.early.take();
                    sheet
                        .password_error
                        .set_text(&error_text(section.tr(), &err));
                    sheet.password_error.set_visible(true);
                    sheet.stack.set_visible_child_name("password");
                    sheet.window.set_default_widget(Some(&sheet.password_next));
                    sheet.password.grab_focus();
                }
            }
        });
    }

    fn resume_scan(&self) {
        let (Some(section), Some(session)) =
            (self.section.upgrade(), self.session.borrow().clone())
        else {
            return;
        };
        if let Some(proxy) = section.proxy() {
            proxy.call(
                "ContinueEnroll",
                Some(&(session.as_str(),).to_variant()),
                gio::DBusCallFlags::NONE,
                CALL_TIMEOUT,
                gio::Cancellable::NONE,
                |result| {
                    if let Err(err) = result {
                        eprintln!("bunt-settings: {NAME}.ContinueEnroll: {err}");
                    }
                },
            );
        }
        self.resume.set_visible(false);
        self.window.set_default_widget(None::<&gtk::Widget>);
    }

    /// 서비스가 보낸 카메라 미리 보기 (EnrollPreview: 세션, 너비, 높이, RGB). 이 창의 세션 것만 등록 원에 그린다
    fn preview(&self, parameters: &glib::Variant) {
        if parameters.n_children() != 4
            || self.finished.get()
            || self.session.borrow().as_deref() != parameters.child_value(0).str()
        {
            return;
        }
        let (Some(width), Some(height)) = (
            parameters.child_value(1).get::<u32>(),
            parameters.child_value(2).get::<u32>(),
        ) else {
            return;
        };
        let pixels = parameters.child_value(3);
        if let Ok(rgb) = pixels.fixed_array::<u8>()
            && let Some(surface) = preview_surface(width, height, rgb)
        {
            self.ring.set_preview(Some(surface));
        }
    }

    /// 서비스가 알린 등록 상태
    fn status(&self, update: EnrollUpdate) {
        let (session, step, progress, hint, yaw, pitch) = update.clone();
        let current = self.session.borrow().clone();
        match current {
            Some(current) if current == session => {}
            None if self.starting.get() => {
                self.early.borrow_mut().push(update);
                return;
            }
            _ => return,
        }
        let Some(section) = self.section.upgrade() else {
            return;
        };
        let tr = section.tr();
        let turning = step == "turn1" || step == "turn2";
        let position = step == "position";
        self.ring.update(Ring {
            progress: if turning { progress } else { 0.0 },
            turning,
            done: step == "pause",
            yaw: if turning { yaw } else { 0.0 },
            pitch: if turning { pitch } else { 0.0 },
            scale: match hint.as_str() {
                "closer" if position => 0.78,
                "farther" if position => 1.18,
                _ => 1.0,
            },
            dim: position && hint == "dark",
            two: position && hint == "multiple",
        });
        let (main, sub) = match step.as_str() {
            "position" => match hint.as_str() {
                "closer" => ("face-hint-closer", "face-hint-closer-sub"),
                "farther" => ("face-hint-farther", "face-hint-farther-sub"),
                "dark" => ("face-hint-dark", "face-hint-dark-sub"),
                "multiple" => ("face-hint-multiple", "face-hint-multiple-sub"),
                "no-face" => ("face-hint-no-face", "face-hint-no-face-sub"),
                _ => ("face-hint-ok", "face-hint-ok-sub"),
            },
            "front" => ("face-front", "face-front-sub"),
            "turn1" => ("face-turn", ""),
            "turn2" => ("face-turn-again", ""),
            "pause" => ("face-first-done", "face-first-done-sub"),
            "done" => return self.finish(true),
            // 서비스가 그만뒀다 (오래 쉬었거나 문제가 풀리지 않았다). 이 창이 그만두게 했으면 이미 닫혔다
            "failed" | "cancelled" => return self.finish(false),
            _ => return,
        };
        self.main.set_text(&tr.get(main));
        if turning {
            // 원의 왼쪽에서 시작해 시계 방향으로 돈다: 왼쪽 → 위 → 오른쪽 → 아래
            let direction = match (progress.clamp(0.0, 1.0) * 4.0) as u32 {
                0 => "face-direction-left",
                1 => "face-direction-up",
                2 => "face-direction-right",
                _ => "face-direction-down",
            };
            let mut args = FluentArgs::new();
            args.set("direction", tr.get(direction));
            self.sub.set_text(&tr.get_with("face-turn-now", &args));
        } else if sub.is_empty() {
            self.sub.set_text("");
        } else {
            self.sub.set_text(&tr.get(sub));
        }
        let pause = step == "pause";
        if pause != self.resume.is_visible() {
            self.resume.set_visible(pause);
            if pause {
                self.window.set_default_widget(Some(&self.resume));
                self.resume.grab_focus();
            }
        }
    }

    fn finish(&self, ok: bool) {
        let Some(section) = self.section.upgrade() else {
            return;
        };
        let tr = section.tr();
        self.finished.set(true);
        self.ring.set_preview(None);
        let (glyph, title, text) = match (ok, self.alternate) {
            (true, false) => (
                GlyphState::Success,
                "face-enroll-done-title",
                "face-enroll-done",
            ),
            (true, true) => (
                GlyphState::Success,
                "face-enroll-alt-done-title",
                "face-enroll-alt-done",
            ),
            (false, _) => (
                GlyphState::Failure,
                "face-enroll-failed-title",
                "face-enroll-failed",
            ),
        };
        self.done_glyph.set_state(glyph);
        self.done_title.set_text(&tr.get(title));
        self.done_text.set_text(&tr.get(text));
        self.stack.set_visible_child_name("done");
        self.window.set_default_widget(Some(&self.done));
        self.done.grab_focus();
    }

    /// 창이 닫힌다: 아직 등록하는 중이면 서비스에 그만두라고 해 카메라를 끈다
    fn closed(&self) {
        self.secret.replace(None);
        let Some(section) = self.section.upgrade() else {
            return;
        };
        if !self.finished.get()
            && let (Some(proxy), Some(session)) = (section.proxy(), self.session.borrow().clone())
        {
            proxy.call(
                "CancelEnroll",
                Some(&(session.as_str(),).to_variant()),
                gio::DBusCallFlags::NONE,
                CALL_TIMEOUT,
                gio::Cancellable::NONE,
                |_| {},
            );
        }
        section.sheet_closed(true);
    }
}

/// 얼굴 인식 시험 시트: 등록한 얼굴로 한 번 풀어 보고 결과를 보인다. 시험은 무엇도 풀지 않으므로 서비스가
/// 실패를 세지 않는다
struct TestSheet {
    section: Weak<FaceSection>,
    window: gtk::Window,
    glyph: FaceGlyph,
    main: gtk::Label,
    sub: gtk::Label,
    camera: gtk::Box,
    retry: gtk::Button,
    session: RefCell<Option<String>>,
    starting: Cell<bool>,
    early: RefCell<Vec<VerifyUpdate>>,
    running: Cell<bool>,
}

impl TestSheet {
    fn new(section: &Rc<FaceSection>) -> Rc<Self> {
        let tr = section.tr();
        let window = sheet_window(&section.context, 420);
        let page = page_box();
        page.append(&centered_label(
            "face-sheet-title",
            &tr.get("face-test-title"),
        ));
        let glyph = centered_glyph(104);
        glyph.add_css_class("face-test-glyph");
        page.append(&glyph);
        let main = centered_label("face-guide", "");
        page.append(&main);
        let sub = centered_label("face-guide-sub", "");
        page.append(&sub);
        let camera = camera_note(&tr.get("face-camera-on"), true);
        page.append(&camera);
        let buttons = buttons_row();
        let retry = gtk::Button::with_label(&tr.get("face-test-retry"));
        let done = suggested(&tr.get("face-done"));
        buttons.append(&retry);
        buttons.append(&done);
        page.append(&buttons);
        window.set_child(Some(&page));
        window.set_default_widget(Some(&done));
        let sheet = Rc::new(Self {
            section: Rc::downgrade(section),
            window,
            glyph,
            main,
            sub,
            camera,
            retry,
            session: RefCell::default(),
            starting: Cell::new(false),
            early: RefCell::default(),
            running: Cell::new(false),
        });
        let window = sheet.window.clone();
        done.connect_clicked(move |_| window.close());
        let weak = Rc::downgrade(&sheet);
        sheet.retry.connect_clicked(move |_| {
            if let Some(sheet) = weak.upgrade() {
                sheet.start();
            }
        });
        let weak = Rc::downgrade(&sheet);
        sheet.window.connect_close_request(move |_| {
            if let Some(sheet) = weak.upgrade() {
                sheet.closed();
            }
            glib::Propagation::Proceed
        });
        sheet
    }

    fn start(self: &Rc<Self>) {
        let Some(section) = self.section.upgrade() else {
            return;
        };
        let Some(proxy) = section.proxy() else {
            return;
        };
        let tr = section.tr();
        self.glyph.set_state(GlyphState::Scanning);
        self.main.set_text(&tr.get("face-test-look"));
        self.main.remove_css_class("error");
        self.sub.set_text(&tr.get("face-test-comparing"));
        self.camera.set_visible(true);
        self.retry.set_sensitive(false);
        self.running.set(true);
        self.starting.set(true);
        self.session.replace(None);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = proxy
                .call_future(
                    "StartVerify",
                    Some(&("test",).to_variant()),
                    gio::DBusCallFlags::NONE,
                    CALL_TIMEOUT,
                )
                .await;
            let Some(sheet) = weak.upgrade() else {
                return;
            };
            sheet.starting.set(false);
            let Some(section) = sheet.section.upgrade() else {
                return;
            };
            match result.map(|reply| reply.get::<(String,)>()) {
                Ok(Some((session,))) => {
                    sheet.session.replace(Some(session));
                    for update in sheet.early.take() {
                        sheet.status(update);
                    }
                }
                Ok(None) => sheet.show_result(GlyphState::Failure, "", ""),
                Err(err) => {
                    sheet.early.take();
                    sheet.show_result(GlyphState::Failure, &error_text(section.tr(), &err), "");
                }
            }
        });
    }

    fn status(&self, update: VerifyUpdate) {
        let (session, state, detail, seconds) = update.clone();
        let current = self.session.borrow().clone();
        match current {
            Some(current) if current == session => {}
            None if self.starting.get() => {
                self.early.borrow_mut().push(update);
                return;
            }
            _ => return,
        }
        let Some(section) = self.section.upgrade() else {
            return;
        };
        let tr = section.tr();
        let mut args = FluentArgs::new();
        args.set("seconds", format!("{seconds:.1}"));
        match state.as_str() {
            "scanning" => {}
            "match" => {
                let detail = match extra_index(&detail) {
                    Some(index) => {
                        args.set("index", index);
                        tr.get_with("face-test-match-extra", &args)
                    }
                    None => tr.get_with("face-test-match-base", &args),
                };
                self.show_result(GlyphState::Success, &tr.get("face-test-match"), &detail);
            }
            "dark" => self.show_result(
                GlyphState::Failure,
                &tr.get("face-test-dark"),
                &tr.get("face-hint-dark-sub"),
            ),
            // no-match, cancelled(서비스가 그만뒀다), 그 밖의 것
            _ => self.show_result(
                GlyphState::Failure,
                &tr.get("face-test-no-match"),
                &tr.get("face-test-no-match-detail"),
            ),
        }
    }

    fn show_result(&self, glyph: GlyphState, main: &str, sub: &str) {
        self.running.set(false);
        self.glyph.set_state(glyph);
        self.main.set_text(main);
        if glyph == GlyphState::Failure {
            self.main.add_css_class("error");
        } else {
            self.main.remove_css_class("error");
        }
        self.sub.set_text(sub);
        self.camera.set_visible(false);
        self.retry.set_sensitive(true);
    }

    fn closed(&self) {
        let Some(section) = self.section.upgrade() else {
            return;
        };
        if self.running.get()
            && let (Some(proxy), Some(session)) = (section.proxy(), self.session.borrow().clone())
        {
            proxy.call(
                "CancelVerify",
                Some(&(session.as_str(),).to_variant()),
                gio::DBusCallFlags::NONE,
                CALL_TIMEOUT,
                gio::Cancellable::NONE,
                |_| {},
            );
        }
        section.sheet_closed(false);
    }
}

/// 등록 원이 그리는 값
#[derive(Clone, Copy)]
struct Ring {
    /// 고개 돌리기에서 채운 몫 (0~1)
    progress: f64,
    turning: bool,
    /// 한 바퀴를 마쳤다: 눈금이 모두 차고 가운데에 체크가 보인다
    done: bool,
    /// 고개 방향(도). yaw는 오른쪽, pitch는 위가 양수다 (face/faced fake.rs)
    yaw: f64,
    pitch: f64,
    /// 사람 그림의 크기 (멀면 작게, 가까우면 크게)
    scale: f64,
    /// 너무 어둡다 (그림을 흐리게)
    dim: bool,
    /// 여러 사람 (그림을 하나 더)
    two: bool,
}

impl Default for Ring {
    fn default() -> Self {
        Self {
            progress: 0.0,
            turning: false,
            done: false,
            yaw: 0.0,
            pitch: 0.0,
            scale: 1.0,
            dim: false,
            two: false,
        }
    }
}

/// 원의 판 크기. 눈금 바깥의 초록 점까지 들어간다
const RING_BOARD: f64 = 344.0;
/// 눈금은 반지름 135~150에, 초록 점은 163에 있다. 안쪽 원은 반지름 124다 (목업과 같다)
const TICK_INNER: f64 = 135.0;
const TICK_OUTER: f64 = 150.0;
const HEAD_RADIUS: f64 = 163.0;
const PREVIEW_RADIUS: f64 = 124.0;

/// 등록 원 (DESIGN-SPEC 17장): 둘레의 눈금 60개가 고개를 돌린 만큼 차고, 안쪽 원의 사람 그림이 고개 방향을
/// 따라 움직인다. 초록 점은 지금 고개를 둘 곳이다. 찬 눈금은 이 위젯의 color(초록), 빈 눈금은 부모의
/// 글자색으로 그린다
mod ring_imp {
    use super::*;

    #[derive(Default)]
    pub(super) struct EnrollRing {
        pub(super) ring: Cell<Ring>,
        /// 카메라 미리 보기 (등록하는 동안 서비스가 보낸다). 없으면 사람 모양 그림을 그린다
        pub(super) preview: RefCell<Option<gtk::cairo::ImageSurface>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for EnrollRing {
        const NAME: &'static str = "BuntFaceEnrollRing";
        type Type = super::EnrollRing;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("face-enroll-ring");
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for EnrollRing {}

    impl WidgetImpl for EnrollRing {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let size = RING_BOARD as i32;
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let size = f64::from(widget.width().min(widget.height()));
            if size <= 0.0 {
                return;
            }
            let bounds =
                graphene::Rect::new(0.0, 0.0, widget.width() as f32, widget.height() as f32);
            let cr = snapshot.append_cairo(&bounds);
            cr.translate(
                (f64::from(widget.width()) - size) / 2.0,
                (f64::from(widget.height()) - size) / 2.0,
            );
            cr.scale(size / RING_BOARD, size / RING_BOARD);
            let lit = widget.color();
            let unlit = widget.parent().map(|parent| parent.color()).unwrap_or(lit);
            draw_ring(
                &cr,
                self.ring.get(),
                self.preview.borrow().as_ref(),
                &lit,
                &unlit,
            );
        }
    }
}

glib::wrapper! {
    struct EnrollRing(ObjectSubclass<ring_imp::EnrollRing>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl EnrollRing {
    fn new() -> Self {
        glib::Object::new()
    }

    fn update(&self, ring: Ring) {
        self.imp().ring.set(ring);
        self.queue_draw();
    }

    fn set_preview(&self, preview: Option<gtk::cairo::ImageSurface>) {
        self.imp().preview.replace(preview);
        self.queue_draw();
    }
}

/// 서비스가 보낸 RGB(한 줄에 width × 3바이트)를 cairo가 그리는 그림으로 바꾼다. 크기가 맞지 않으면 None
fn preview_surface(width: u32, height: u32, rgb: &[u8]) -> Option<gtk::cairo::ImageSurface> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w > 1024 || h > 1024 || rgb.len() != w * h * 3 {
        return None;
    }
    // cairo의 RGB24는 화소마다 이 컴퓨터의 바이트 순서로 된 32비트 0xXXRRGGBB다
    let mut data = Vec::with_capacity(w * h * 4);
    for [red, green, blue] in rgb.as_chunks::<3>().0 {
        let value = 0xff00_0000 | u32::from(*red) << 16 | u32::from(*green) << 8 | u32::from(*blue);
        data.extend_from_slice(&value.to_ne_bytes());
    }
    gtk::cairo::ImageSurface::create_for_data(
        data,
        gtk::cairo::Format::Rgb24,
        width as i32,
        height as i32,
        (w * 4) as i32,
    )
    .ok()
}

fn set_color(cr: &gtk::cairo::Context, color: &gdk::RGBA, alpha: f64) {
    cr.set_source_rgba(
        f64::from(color.red()),
        f64::from(color.green()),
        f64::from(color.blue()),
        f64::from(color.alpha()) * alpha,
    );
}

/// 원 위의 점. 각도는 위가 0도이고 시계 방향이다
fn on_circle(center: f64, radius: f64, degrees: f64) -> (f64, f64) {
    let (sin, cos) = degrees.to_radians().sin_cos();
    (center + radius * sin, center - radius * cos)
}

fn draw_ring(
    cr: &gtk::cairo::Context,
    ring: Ring,
    preview: Option<&gtk::cairo::ImageSurface>,
    lit: &gdk::RGBA,
    unlit: &gdk::RGBA,
) {
    let center = RING_BOARD / 2.0;
    // 눈금: 채우기는 원의 왼쪽(270도)에서 시작해 시계 방향으로 간다. 끝이 둥근 3px 선이라 양 끝을 1.5px 줄인다
    cr.set_line_width(3.0);
    cr.set_line_cap(gtk::cairo::LineCap::Round);
    for index in 0..60 {
        let degrees = f64::from(index) * 6.0;
        let from_left = (degrees - 270.0).rem_euclid(360.0);
        if ring.done || from_left < ring.progress * 360.0 {
            set_color(cr, lit, 1.0);
        } else {
            // 밝은 모드에서 rgba(0,0,0,0.14)가 된다 (글자색 0.85 × 0.16)
            set_color(cr, unlit, 0.16);
        }
        let (x1, y1) = on_circle(center, TICK_INNER + 1.5, degrees);
        let (x2, y2) = on_circle(center, TICK_OUTER - 1.5, degrees);
        cr.new_path();
        cr.move_to(x1, y1);
        cr.line_to(x2, y2);
        let _ = cr.stroke();
    }

    // 안쪽 원: 카메라 미리 보기(서비스가 얼굴을 가운데에 두고 거울처럼 보낸다). 영상이 오기 전과 시험용 백엔드에서는
    // 사람 모양 그림이 고개 방향을 따라 움직인다
    let _ = cr.save();
    cr.new_path();
    cr.arc(center, center, PREVIEW_RADIUS, 0.0, 2.0 * PI);
    cr.clip();
    cr.set_source_rgb(58.0 / 255.0, 58.0 / 255.0, 60.0 / 255.0);
    let _ = cr.paint();
    if let Some(surface) = preview {
        let _ = cr.save();
        cr.translate(center - PREVIEW_RADIUS, center - PREVIEW_RADIUS);
        cr.scale(
            2.0 * PREVIEW_RADIUS / f64::from(surface.width()),
            2.0 * PREVIEW_RADIUS / f64::from(surface.height()),
        );
        let _ = cr.set_source_surface(surface, 0.0, 0.0);
        cr.source().set_filter(gtk::cairo::Filter::Good);
        let _ = cr.paint();
        let _ = cr.restore();
    } else {
        // 고개 방향을 그림의 옮김으로 (yaw 25도 → 16px, pitch 15도 → 12px)
        let dx = ring.yaw / 25.0 * 16.0;
        let dy = -ring.pitch / 15.0 * 12.0;
        let alpha = if ring.dim { 0.3 } else { 1.0 };
        person(cr, center + dx, center + dy, ring.scale, alpha);
        if ring.two {
            person(cr, center + 86.0, center - 4.0, 0.48, 0.6);
        }
    }
    if ring.done {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.25);
        let _ = cr.paint();
        set_color(cr, lit, 1.0);
        cr.new_path();
        cr.arc(center, center, 32.0, 0.0, 2.0 * PI);
        let _ = cr.fill();
        // 24 단위 판의 체크(M5 12.5 l4.5 4.5 L19 7.5)를 34px로
        let unit = 34.0 / 24.0;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.set_line_width(3.0 * unit);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        cr.new_path();
        cr.move_to(center + (5.0 - 12.0) * unit, center + (12.5 - 12.0) * unit);
        cr.line_to(center + (9.5 - 12.0) * unit, center + (17.0 - 12.0) * unit);
        cr.line_to(center + (19.0 - 12.0) * unit, center + (7.5 - 12.0) * unit);
        let _ = cr.stroke();
    }
    let _ = cr.restore();

    // 지금 고개를 둘 곳: 흰 테두리의 초록 점
    if ring.turning && !ring.done {
        let (x, y) = on_circle(center, HEAD_RADIUS, 270.0 + ring.progress * 360.0);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.18);
        cr.new_path();
        cr.arc(x, y + 1.0, 9.5, 0.0, 2.0 * PI);
        let _ = cr.fill();
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.new_path();
        cr.arc(x, y, 9.0, 0.0, 2.0 * PI);
        let _ = cr.fill();
        set_color(cr, lit, 1.0);
        cr.new_path();
        cr.arc(x, y, 6.0, 0.0, 2.0 * PI);
        let _ = cr.fill();
    }
}

/// 사람 모양 그림 (머리와 어깨). (x, y)는 그림의 가운데로, 목업의 248px 판에서 (124, 124)다
fn person(cr: &gtk::cairo::Context, x: f64, y: f64, scale: f64, alpha: f64) {
    let _ = cr.save();
    cr.translate(x, y);
    cr.scale(scale, scale);
    // 머리: 판의 (124, 108)에 놓인 반지름 46×58 타원
    let _ = cr.save();
    cr.translate(0.0, -16.0);
    cr.scale(46.0, 58.0);
    cr.new_path();
    cr.arc(0.0, 0.0, 1.0, 0.0, 2.0 * PI);
    let _ = cr.restore();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.72 * alpha);
    let _ = cr.fill();
    // 어깨: 목업의 M34 252 Q42 178 124 176 Q206 178 214 252 Z 를 3차 곡선으로
    cr.new_path();
    cr.move_to(-90.0, 128.0);
    cr.curve_to(-84.667, 78.667, -54.667, 53.333, 0.0, 52.0);
    cr.curve_to(54.667, 53.333, 84.667, 78.667, 90.0, 128.0);
    cr.close_path();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.5 * alpha);
    let _ = cr.fill();
    let _ = cr.restore();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_appearances_by_their_id() {
        assert_eq!(extra_index("extra-2"), Some(2));
        assert_eq!(extra_index("base"), None);
        assert_eq!(extra_index("extra-x"), None);
    }

    #[test]
    fn puts_the_right_korean_particle_after_the_number() {
        let tr = Translations::from_source(
            "ko",
            include_str!("../../../i18n/ko/bunt-settings-face.ftl"),
        );
        let text = |index: i64| {
            let mut args = FluentArgs::new();
            args.set("index", index);
            args.set("seconds", "0.7");
            tr.get_with("face-test-match-extra", &args)
        };
        assert_eq!(text(1), "추가 모습 1과 맞았습니다 · 0.7초");
        assert_eq!(text(2), "추가 모습 2와 맞았습니다 · 0.7초");
        assert_eq!(text(3), "추가 모습 3과 맞았습니다 · 0.7초");
    }

    #[test]
    fn a_preview_becomes_a_cairo_picture_of_the_same_size() {
        let mut rgb = vec![0u8; 4 * 2 * 3];
        rgb[..3].copy_from_slice(&[0x12, 0x34, 0x56]);
        let surface = preview_surface(4, 2, &rgb).unwrap();
        assert_eq!((surface.width(), surface.height()), (4, 2));
        assert!(preview_surface(4, 2, &rgb[1..]).is_none(), "wrong length");
        assert!(preview_surface(0, 2, &[]).is_none());
    }

    #[test]
    fn the_turn_starts_on_the_left() {
        let (x, y) = on_circle(0.0, 10.0, 270.0);
        assert!((x + 10.0).abs() < 1e-9 && y.abs() < 1e-9, "{x} {y}");
        let (x, y) = on_circle(0.0, 10.0, 0.0);
        assert!(x.abs() < 1e-9 && (y + 10.0).abs() < 1e-9, "{x} {y}");
    }
}
