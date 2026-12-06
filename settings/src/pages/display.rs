// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 디스플레이: macOS처럼 맨 위에 화면 배치 판을 두고, 판에서 고른 화면 하나를 아래에서 다룬다.
//! 컴포지터 API(org.buntos.Compositor1)로 화면 자리와 주 디스플레이를 바꾸고(정렬 시트), 고급에서
//! 해상도, 주사율, 화면 크기(배율)를 바꾼다. 내장 화면이면 밝기(/sys/class/backlight를 읽고 logind로
//! 쓴다)와 클램쉘 모드 자리(2차에서 동작)가 보인다.
//! 화면 크기는 macOS처럼 "더 큰 텍스트 ↔ 더 많은 공간" 가운데 고르고, 고른 것이 어떤 해상도처럼
//! 보이는지 알린다. 화면에 보내는 실제 해상도는 그대로다

use std::{cell::RefCell, collections::BTreeSet, rc::Rc, time::Duration};

use bunt_i18n::{FluentArgs, Translations};
use gtk4::{self as gtk, gio, glib, prelude::*};

use super::{
    Context,
    display_layout::{Canvas, Screen},
};
use crate::{
    dbus::{self, Debounce, Props, Remote},
    widgets::{self, BadgeSize, Tint, badge},
};

const COMPOSITOR: &str = "org.buntos.Compositor";
const COMPOSITOR_PATH: &str = "/org/buntos/Compositor";
const COMPOSITOR_INTERFACE: &str = "org.buntos.Compositor1";
const LOGIN: &str = "org.freedesktop.login1";
const SESSION_PATH: &str = "/org/freedesktop/login1/session/auto";
const SESSION: &str = "org.freedesktop.login1.Session";
const BACKLIGHT_DIR: &str = "/sys/class/backlight";
const ICON: &str = "video-display-symbolic";
const REFRESH_DELAY: Duration = Duration::from_millis(300);
/// 배치 판의 크기 (페이지, 정렬 시트)
const CANVAS_SIZE: (i32, i32) = (460, 170);
const SHEET_CANVAS_SIZE: (i32, i32) = (520, 300);

#[derive(Clone, Debug, PartialEq)]
struct Output {
    name: String,
    description: String,
    builtin: bool,
    width: i32,
    height: i32,
    /// mHz
    refresh: i32,
    scale: f64,
    /// (너비, 높이, mHz), 선호 모드가 먼저
    modes: Vec<(i32, i32, i32)>,
    /// 고를 수 있는 배율 (작은 것부터)
    scales: Vec<f64>,
    /// 화면 크기로 고른 기본 배율
    preferred_scale: f64,
    /// 화면 배치의 자리와 논리 크기
    x: i32,
    y: i32,
    logical_width: i32,
    logical_height: i32,
    /// 메뉴 막대와 Dock이 있는 화면
    primary: bool,
}

impl Output {
    fn from_props(props: &Props) -> Self {
        let modes = props
            .value("modes")
            .map(|modes| {
                modes
                    .iter()
                    .filter_map(|mode| {
                        Some((
                            mode.child_value(0).get::<i32>()?,
                            mode.child_value(1).get::<i32>()?,
                            mode.child_value(2).get::<i32>()?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            name: props.string("name"),
            description: props.string("description"),
            builtin: props.bool("builtin"),
            width: props.get("width").unwrap_or(0),
            height: props.get("height").unwrap_or(0),
            refresh: props.get("refresh").unwrap_or(0),
            scale: props.get("scale").unwrap_or(1.0),
            modes,
            scales: props.get::<Vec<f64>>("scales").unwrap_or_default(),
            preferred_scale: props.get("preferred-scale").unwrap_or(1.0),
            x: props.get("x").unwrap_or(0),
            y: props.get("y").unwrap_or(0),
            logical_width: props.get("logical-width").unwrap_or(0),
            logical_height: props.get("logical-height").unwrap_or(0),
            primary: props.bool("primary"),
        }
    }

    /// 배치 판의 썸네일. 예전 컴포지터라 논리 크기가 없으면 배율로 셈한다
    fn screen(&self) -> Screen {
        let (width, height) = if self.logical_width > 0 {
            (self.logical_width, self.logical_height)
        } else {
            self.looks_like(self.scale)
        };
        Screen {
            name: self.name.clone(),
            title: self.title().to_owned(),
            x: self.x,
            y: self.y,
            width,
            height,
            primary: self.primary,
        }
    }

    /// 배율로 보이는 논리 해상도 (macOS의 "~처럼 보임")
    fn looks_like(&self, scale: f64) -> (i32, i32) {
        let side = |pixels: i32| (f64::from(pixels) / scale).round() as i32;
        (side(self.width), side(self.height))
    }

    /// 화면 이름 (EDID의 모델, 없으면 커넥터)
    fn title(&self) -> &str {
        if self.description.is_empty() {
            &self.name
        } else {
            &self.description
        }
    }

    /// 해상도 목록 (넓은 것부터, 같은 크기는 하나만)
    fn resolutions(&self) -> Vec<(i32, i32)> {
        let mut sizes: Vec<(i32, i32)> = self
            .modes
            .iter()
            .map(|(width, height, _)| (*width, *height))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        sizes.sort_by_key(|(width, height)| std::cmp::Reverse(width * height));
        sizes
    }

    /// 지금 해상도의 주사율들 (높은 것부터)
    fn refresh_rates(&self, width: i32, height: i32) -> Vec<i32> {
        let mut rates: Vec<i32> = self
            .modes
            .iter()
            .filter(|(w, h, _)| *w == width && *h == height)
            .map(|(_, _, refresh)| *refresh)
            .collect();
        rates.sort_unstable_by(|a, b| b.cmp(a));
        rates.dedup();
        rates
    }
}

/// 처음 고를 화면: 주 디스플레이, 없으면 내장 화면, 그것도 없으면 첫 화면
fn default_selection(outputs: &[Output]) -> Option<String> {
    outputs
        .iter()
        .find(|output| output.primary)
        .or_else(|| outputs.iter().find(|output| output.builtin))
        .or_else(|| outputs.first())
        .map(|output| output.name.clone())
}

fn hz(refresh: i32) -> i32 {
    (refresh + 500) / 1000
}

/// 내장 화면 밝기 장치 (이름, 지금 값, 최댓값)
fn backlight() -> Option<(String, u32, u32)> {
    let entry = std::fs::read_dir(BACKLIGHT_DIR).ok()?.flatten().next()?;
    let read = |file: &str| -> Option<u32> {
        std::fs::read_to_string(entry.path().join(file))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    Some((
        entry.file_name().to_string_lossy().into_owned(),
        read("brightness")?,
        read("max_brightness")?,
    ))
}

struct DisplayPage {
    context: Rc<Context>,
    content: gtk::Box,
    compositor: RefCell<Option<Remote>>,
    outputs: RefCell<Vec<Output>>,
    debounce: Debounce,
    subscription: RefCell<Option<gio::SignalSubscription>>,
    /// 판에서 고른 화면 (커넥터 이름)
    selected: RefCell<Option<String>>,
    /// 열린 정렬 시트의 판
    sheet: RefCell<Option<std::rc::Weak<Canvas>>>,
}

pub fn build(context: &Rc<Context>) -> gtk::Widget {
    let (scroller, column) = widgets::page();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(20)
        .build();
    column.append(&content);
    let page = Rc::new(DisplayPage {
        context: context.clone(),
        content,
        compositor: RefCell::new(None),
        outputs: RefCell::default(),
        debounce: Debounce::default(),
        subscription: RefCell::new(None),
        selected: RefCell::new(None),
        sheet: RefCell::new(None),
    });
    // 컴포지터가 나중에 API를 열 수도 있으니 보일 때마다 다시 읽는다
    let weak = Rc::downgrade(&page);
    widgets::while_mapped(
        &scroller,
        move || {
            if let Some(page) = weak.upgrade() {
                page.schedule_refresh();
            }
        },
        || {},
    );
    glib::spawn_future_local(page.clone().start());
    widgets::keep_alive(&scroller, page);
    scroller.upcast()
}

impl DisplayPage {
    async fn start(self: Rc<Self>) {
        let Ok(bus) = dbus::session().await else {
            self.render_unavailable();
            return;
        };
        let weak = Rc::downgrade(&self);
        let subscription = dbus::subscribe(
            &bus,
            Some(COMPOSITOR),
            Some(COMPOSITOR_INTERFACE),
            Some("OutputsChanged"),
            None,
            move |_| {
                if let Some(page) = weak.upgrade() {
                    page.schedule_refresh();
                }
            },
        );
        self.subscription.replace(Some(subscription));
        self.compositor
            .replace(Some(Remote::new(&bus, COMPOSITOR, COMPOSITOR_PATH)));
        self.refresh().await;
    }

    fn schedule_refresh(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.debounce.run(REFRESH_DELAY, move || {
            if let Some(page) = weak.upgrade() {
                glib::spawn_future_local(async move { page.refresh().await });
            }
        });
    }

    async fn refresh(self: &Rc<Self>) {
        let Some(compositor) = self.compositor.borrow().clone() else {
            return;
        };
        match compositor
            .call(COMPOSITOR_INTERFACE, "GetOutputs", None)
            .await
        {
            Ok(reply) => {
                let outputs: Vec<Output> = reply
                    .child_value(0)
                    .iter()
                    .map(|dict| Output::from_props(&Props::new(dict)))
                    .collect();
                if *self.outputs.borrow() == outputs && self.content.first_child().is_some() {
                    return;
                }
                self.outputs.replace(outputs);
                self.update_sheet();
                self.render();
            }
            Err(_) => self.render_unavailable(),
        }
    }

    fn clear(&self) {
        while let Some(child) = self.content.first_child() {
            self.content.remove(&child);
        }
    }

    fn render_unavailable(&self) {
        let tr = &self.context.tr;
        self.clear();
        self.outputs.borrow_mut().clear();
        self.content.append(&widgets::placeholder(
            ICON,
            Tint::Gray,
            &tr.get("display-unavailable-title"),
            &tr.get("display-unavailable-description"),
        ));
        self.brightness_group();
    }

    fn render(self: &Rc<Self>) {
        let tr = &self.context.tr;
        self.clear();
        let outputs = self.outputs.borrow().clone();
        if outputs.is_empty() {
            self.render_unavailable();
            return;
        }
        let selected = self
            .selected
            .borrow()
            .clone()
            .filter(|name| outputs.iter().any(|output| output.name == *name))
            .or_else(|| default_selection(&outputs));
        self.selected.replace(selected.clone());
        let Some(output) = outputs
            .iter()
            .find(|output| Some(&output.name) == selected.as_ref())
        else {
            return;
        };
        self.arrangement_panel(tr, &outputs, selected);
        self.output_group(tr, output, &outputs);
        if output.builtin {
            self.brightness_group();
            self.clamshell_group(tr);
        }
        self.advanced_group(tr, output);
    }

    /// 맨 위의 화면 배치 판. 화면을 누르면 아래 항목이 그 화면을 다룬다. 화면이 둘 이상이면 「정렬…」 단추가
    /// 왼쪽 아래에 있다
    fn arrangement_panel(
        self: &Rc<Self>,
        tr: &Translations,
        outputs: &[Output],
        selected: Option<String>,
    ) {
        let panel = gtk::Overlay::builder()
            .css_classes(["arrangement-panel"])
            .build();
        let canvas = Canvas::new(CANVAS_SIZE.0, CANVAS_SIZE.1, false);
        canvas.set_screens(outputs.iter().map(Output::screen).collect(), selected);
        let weak = Rc::downgrade(self);
        canvas.connect_select(move |name| {
            if let Some(page) = weak.upgrade() {
                page.selected.replace(Some(name.to_owned()));
                page.render();
            }
        });
        panel.set_child(Some(&canvas.fixed));
        widgets::keep_alive(&panel, canvas.clone());
        if outputs.len() > 1 {
            let arrange = gtk::Button::builder()
                .label(tr.get("display-arrange"))
                .halign(gtk::Align::Start)
                .valign(gtk::Align::End)
                .margin_start(12)
                .margin_bottom(12)
                .build();
            let page = self.clone();
            arrange.connect_clicked(move |_| page.open_arrange_sheet());
            panel.add_overlay(&arrange);
        }
        self.content.append(&panel);
    }

    /// 정렬 시트: 화면을 끌어 자리를 바꾸고 메뉴 막대를 끌어 주 디스플레이를 바꾼다. 바꾼 것은 곧바로
    /// 컴포지터에 가고, 컴포지터가 맞춘 자리가 OutputsChanged로 다시 온다 (update_sheet)
    fn open_arrange_sheet(self: &Rc<Self>) {
        let tr = &self.context.tr;
        let sheet = widgets::Sheet::new(
            self.context.window().as_ref(),
            None,
            &tr.get("display-arrange-title"),
            Some(&tr.get("display-arrange-description")),
            None,
            &tr.get("display-arrange-done"),
        );
        sheet.window.set_default_width(SHEET_CANVAS_SIZE.0 + 60);
        let canvas = Canvas::new(SHEET_CANVAS_SIZE.0, SHEET_CANVAS_SIZE.1, true);
        canvas.fixed.add_css_class("arrangement-sheet-canvas");
        let page = Rc::downgrade(self);
        canvas.connect_move(move |name, x, y| {
            if let Some(page) = page.upgrade() {
                page.call_compositor("SetOutputPosition", (name, x, y).to_variant());
            }
        });
        let page = Rc::downgrade(self);
        canvas.connect_primary(move |name| {
            if let Some(page) = page.upgrade() {
                page.call_compositor("SetPrimaryOutput", (name,).to_variant());
            }
        });
        sheet.content.append(&canvas.fixed);
        self.sheet.replace(Some(Rc::downgrade(&canvas)));
        self.update_sheet();
        let window = sheet.window.clone();
        sheet.confirm.connect_clicked(move |_| window.close());
        widgets::keep_alive(&sheet.window, canvas);
        sheet.present();
    }

    fn update_sheet(&self) {
        let canvas = self
            .sheet
            .borrow()
            .as_ref()
            .and_then(std::rc::Weak::upgrade);
        if let Some(canvas) = canvas {
            let screens = self.outputs.borrow().iter().map(Output::screen).collect();
            canvas.set_screens(screens, None);
        }
    }

    /// 클램쉘 모드(덮개를 닫고 바깥 화면만 쓰기)의 자리. 2차에서 동작을 넣는다
    fn clamshell_group(&self, tr: &Translations) {
        let list = widgets::group(&self.content, None, None);
        let (row, switch) = widgets::switch_row(
            &tr.get("display-clamshell"),
            Some(&tr.get("display-clamshell-description")),
        );
        switch.set_active(false);
        switch.set_sensitive(false);
        list.append(&row);
    }

    /// 고른 화면: 이름과 실제 모드, 화면이 둘 이상이면 「다음으로 사용」(주 디스플레이 / 확장 디스플레이)
    fn output_group(self: &Rc<Self>, tr: &Translations, output: &Output, outputs: &[Output]) {
        let mut args = FluentArgs::new();
        args.set("width", output.width);
        args.set("height", output.height);
        args.set("refresh", hz(output.refresh));
        let subtitle = tr.get_with("display-current-mode", &args);
        let kind = if output.builtin {
            tr.get("display-builtin")
        } else {
            tr.get("display-external")
        };
        let list = widgets::group(&self.content, None, None);
        list.append(&widgets::hero_row(
            &badge(ICON, Tint::Blue, BadgeSize::Medium),
            output.title(),
            &format!("{kind} · {subtitle}"),
            None,
        ));
        if outputs.len() < 2 {
            return;
        }
        let labels = [tr.get("display-use-main"), tr.get("display-use-extended")];
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let dropdown = gtk::DropDown::from_strings(&refs);
        dropdown.set_selected(if output.primary { 0 } else { 1 });
        let page = self.clone();
        let name = output.name.clone();
        // 주 디스플레이를 확장으로 돌리면 다른 화면(내장 화면이 먼저)이 주 디스플레이가 된다
        let other = outputs
            .iter()
            .filter(|other| other.name != output.name)
            .min_by_key(|other| !other.builtin)
            .map(|other| other.name.clone());
        dropdown.connect_selected_notify(move |dropdown| {
            let primary = match dropdown.selected() {
                0 => Some(name.clone()),
                _ => other.clone(),
            };
            if let Some(primary) = primary {
                page.call_compositor("SetPrimaryOutput", (primary.as_str(),).to_variant());
            }
        });
        list.append(&widgets::row(&tr.get("display-use-as"), &dropdown));
    }

    /// 고급: 화면에 실제로 보내는 해상도와 주사율, 그리고 화면 크기(배율). 화면 크기는 해상도와 달리 앱이 보는
    /// 공간만 바꾸고 선명함은 그대로 둔다
    fn advanced_group(self: &Rc<Self>, tr: &Translations, output: &Output) {
        let list = widgets::group(
            &self.content,
            Some(&tr.get("display-advanced")),
            Some(&tr.get("display-resolution-description")),
        );
        if let Some(row) = self.resolution_row(tr, output, &tr.get("display-resolution-title")) {
            list.append(&row);
        }
        let rates = output.refresh_rates(output.width, output.height);
        if rates.len() > 1 {
            let labels: Vec<String> = rates
                .iter()
                .map(|rate| {
                    let mut args = FluentArgs::new();
                    args.set("refresh", hz(*rate));
                    tr.get_with("display-refresh-value", &args)
                })
                .collect();
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let dropdown = gtk::DropDown::from_strings(&refs);
            if let Some(index) = rates.iter().position(|rate| *rate == output.refresh) {
                dropdown.set_selected(index as u32);
            }
            let page = self.clone();
            let (name, width, height) = (output.name.clone(), output.width, output.height);
            dropdown.connect_selected_notify(move |dropdown| {
                if let Some(rate) = rates.get(dropdown.selected() as usize) {
                    page.set_mode(&name, width, height, *rate);
                }
            });
            list.append(&widgets::row(&tr.get("display-refresh"), &dropdown));
        } else if output.refresh > 0 {
            let mut args = FluentArgs::new();
            args.set("refresh", hz(output.refresh));
            list.append(&widgets::info_row(
                &tr.get("display-refresh"),
                &tr.get_with("display-refresh-value", &args),
            ));
        }
        if output.scales.len() > 1 {
            list.append(&widgets::info_row(&tr.get("display-size"), ""));
            list.append(&self.scale_row(tr, output));
        }
    }

    fn resolution_row(
        self: &Rc<Self>,
        tr: &Translations,
        output: &Output,
        title: &str,
    ) -> Option<gtk::ListBoxRow> {
        let resolutions = output.resolutions();
        if resolutions.is_empty() {
            return None;
        }
        let preferred = output.modes.first().map(|(w, h, _)| (*w, *h));
        let labels: Vec<String> = resolutions
            .iter()
            .map(|(width, height)| {
                let mut args = FluentArgs::new();
                args.set("width", *width);
                args.set("height", *height);
                let id = if Some((*width, *height)) == preferred {
                    "display-resolution-preferred"
                } else {
                    "display-resolution"
                };
                tr.get_with(id, &args)
            })
            .collect();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let dropdown = gtk::DropDown::from_strings(&refs);
        if let Some(index) = resolutions
            .iter()
            .position(|size| *size == (output.width, output.height))
        {
            dropdown.set_selected(index as u32);
        }
        let page = self.clone();
        let output = output.clone();
        dropdown.connect_selected_notify(move |dropdown| {
            let Some((width, height)) = resolutions.get(dropdown.selected() as usize) else {
                return;
            };
            // 같은 해상도의 가장 높은 주사율로 바꾼다
            let refresh = output
                .refresh_rates(*width, *height)
                .first()
                .copied()
                .unwrap_or(0);
            page.set_mode(&output.name, *width, *height, refresh);
        });
        Some(widgets::row(title, &dropdown))
    }

    /// macOS 26의 디스플레이 크기 고르기: 큰 배율(더 큰 텍스트)이 왼쪽, 1배(더 많은 공간)가
    /// 오른쪽이다. 기본 배율 아래에 "기본값"을 달고, 고른 것이 어떤 해상도처럼 보이는지 적는다
    fn scale_row(self: &Rc<Self>, tr: &Translations, output: &Output) -> gtk::ListBoxRow {
        let mut scales = output.scales.clone();
        scales.sort_by(|a, b| b.total_cmp(a));
        let looks_like = |scale: f64| {
            let (width, height) = output.looks_like(scale);
            let mut args = FluentArgs::new();
            args.set("width", width);
            args.set("height", height);
            args.set("percent", (scale * 100.0).round() as i64);
            tr.get_with("display-looks-like", &args)
        };
        let summary = gtk::Label::builder()
            .label(looks_like(output.scale))
            .css_classes(["row-subtitle"])
            .build();
        let choices = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .homogeneous(true)
            .build();
        let mut first: Option<gtk::ToggleButton> = None;
        let count = scales.len();
        for (index, scale) in scales.iter().enumerate() {
            // 배율이 클수록 미리보기 글자가 크다
            let sample = gtk::Label::builder()
                .label("Aa")
                .css_classes([format!("scale-sample-{}", (count - 1 - index).min(4)).as_str()])
                .build();
            let screen = gtk::Box::builder()
                .width_request(64)
                .height_request(42)
                .hexpand(false)
                .css_classes(["scale-screen"])
                .build();
            sample.set_hexpand(true);
            screen.append(&sample);
            let button = gtk::ToggleButton::builder()
                .child(&screen)
                .active((scale - output.scale).abs() < 0.01)
                .tooltip_text(looks_like(*scale))
                .halign(gtk::Align::Center)
                .css_classes(["scale-choice"])
                .build();
            match &first {
                Some(first) => button.set_group(Some(first)),
                None => first = Some(button.clone()),
            }
            let page = self.clone();
            let (name, scale) = (output.name.clone(), *scale);
            button.connect_toggled(move |button| {
                if button.is_active() {
                    page.set_scale(&name, scale);
                }
            });
            // macOS처럼 기본값과 양 끝에만 이름을 단다
            let caption = if (scale - output.preferred_scale).abs() < 0.01 {
                tr.get("display-default")
            } else if index == 0 {
                tr.get("display-larger-text")
            } else if index + 1 == count {
                tr.get("display-more-space")
            } else {
                String::new()
            };
            let choice = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(6)
                .build();
            choice.append(&button);
            choice.append(
                &gtk::Label::builder()
                    .label(caption)
                    .justify(gtk::Justification::Center)
                    .wrap(true)
                    .css_classes(["choice-label"])
                    .build(),
            );
            choices.append(&choice);
        }
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .css_classes(["scale-row"])
            .build();
        column.append(&choices);
        column.append(&summary);
        gtk::ListBoxRow::builder()
            .child(&column)
            .activatable(false)
            .build()
    }

    /// 내장 화면 밝기. 밝기 장치가 없으면(가상 머신, 데스크톱) 보이지 않는다
    fn brightness_group(&self) {
        let Some((device, current, max)) = backlight() else {
            return;
        };
        let tr = &self.context.tr;
        let list = widgets::group(&self.content, Some(&tr.get("display-brightness")), None);
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 1.0, f64::from(max), 1.0);
        scale.set_value(f64::from(current));
        scale.set_draw_value(false);
        scale.set_hexpand(true);
        scale.set_width_request(240);
        let context = self.context.clone();
        let debounce = Debounce::default();
        scale.connect_value_changed(move |scale| {
            let weak = scale.downgrade();
            let (device, context) = (device.clone(), context.clone());
            // 끄는 동안 여러 번 불리므로 잠시 뒤 그때의 값을 쓴다
            debounce.run(Duration::from_millis(60), move || {
                let Some(scale) = weak.upgrade() else {
                    return;
                };
                let value = scale.value().round() as u32;
                glib::spawn_future_local(async move {
                    let Ok(bus) = dbus::system().await else {
                        return;
                    };
                    let session = Remote::new(&bus, LOGIN, SESSION_PATH);
                    let args = ("backlight", device.as_str(), value).to_variant();
                    if let Err(err) = session.call(SESSION, "SetBrightness", Some(args)).await {
                        context.notify_error("display-error", dbus::message(&err));
                    }
                });
            });
        });
        let low = widgets::symbol("display-brightness-symbolic");
        let (row, accessories) = widgets::rich_row(Some(low.upcast_ref()), "", None);
        accessories.append(&scale);
        list.append(&row);
    }

    /// 컴포지터 메서드를 부른다. 실패하면 알리고 다시 읽는다
    fn call_compositor(self: &Rc<Self>, method: &'static str, args: glib::Variant) {
        let Some(compositor) = self.compositor.borrow().clone() else {
            return;
        };
        let page = self.clone();
        glib::spawn_future_local(async move {
            if let Err(err) = compositor
                .call(COMPOSITOR_INTERFACE, method, Some(args))
                .await
            {
                page.context
                    .notify_error("display-error", dbus::message(&err));
                page.schedule_refresh();
            }
        });
    }

    fn set_mode(self: &Rc<Self>, name: &str, width: i32, height: i32, refresh: i32) {
        let Some(compositor) = self.compositor.borrow().clone() else {
            return;
        };
        let page = self.clone();
        let args = (name, width, height, refresh).to_variant();
        glib::spawn_future_local(async move {
            if let Err(err) = compositor
                .call(COMPOSITOR_INTERFACE, "SetOutputMode", Some(args))
                .await
            {
                page.context
                    .notify_error("display-error", dbus::message(&err));
                page.schedule_refresh();
            }
        });
    }

    fn set_scale(self: &Rc<Self>, name: &str, scale: f64) {
        let Some(compositor) = self.compositor.borrow().clone() else {
            return;
        };
        let current = self
            .outputs
            .borrow()
            .iter()
            .find(|output| output.name == name)
            .map(|output| output.scale);
        if current.is_some_and(|current| (current - scale).abs() < 0.01) {
            return;
        }
        let page = self.clone();
        let args = (name, scale).to_variant();
        glib::spawn_future_local(async move {
            if let Err(err) = compositor
                .call(COMPOSITOR_INTERFACE, "SetOutputScale", Some(args))
                .await
            {
                page.context
                    .notify_error("display-error", dbus::message(&err));
                page.schedule_refresh();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output() -> Output {
        Output {
            name: "Virtual-1".into(),
            description: String::new(),
            builtin: false,
            width: 1280,
            height: 800,
            refresh: 60000,
            scale: 1.0,
            modes: vec![
                (1280, 800, 60000),
                (1920, 1080, 60000),
                (1920, 1080, 74973),
                (1024, 768, 60000),
            ],
            scales: vec![1.0, 1.25],
            preferred_scale: 1.0,
            x: 0,
            y: 0,
            logical_width: 1280,
            logical_height: 800,
            primary: false,
        }
    }

    #[test]
    fn the_main_display_is_selected_first() {
        let builtin = Output {
            name: "DSI-1".into(),
            builtin: true,
            ..output()
        };
        let external = Output {
            name: "DP-1".into(),
            ..output()
        };
        assert_eq!(
            default_selection(&[external.clone(), builtin.clone()]).as_deref(),
            Some("DSI-1")
        );
        let primary = Output {
            primary: true,
            ..external
        };
        assert_eq!(
            default_selection(&[builtin, primary]).as_deref(),
            Some("DP-1")
        );
    }

    #[test]
    fn scales_look_like_smaller_resolutions() {
        assert_eq!(output().looks_like(1.0), (1280, 800));
        assert_eq!(output().looks_like(1.25), (1024, 640));
        let tablet = Output {
            width: 1920,
            height: 1200,
            ..output()
        };
        assert_eq!(tablet.looks_like(1.75), (1097, 686));
    }

    #[test]
    fn resolutions_are_unique_and_largest_first() {
        assert_eq!(
            output().resolutions(),
            vec![(1920, 1080), (1280, 800), (1024, 768)]
        );
    }

    #[test]
    fn refresh_rates_for_one_resolution() {
        assert_eq!(output().refresh_rates(1920, 1080), vec![74973, 60000]);
        assert_eq!(hz(74973), 75);
        assert_eq!(hz(59940), 60);
    }
}
