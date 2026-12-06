// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 디스플레이의 화면 배치 판: macOS처럼 화면마다 비율대로 줄인 썸네일을 그 자리에 놓는다. 페이지 맨 위의
//! 판은 누르면 그 화면을 고르고, 「정렬…」 시트의 판은 썸네일을 끌어 자리를 바꾸고 흰 막대(메뉴 막대)를
//! 다른 화면으로 끌어 주 디스플레이를 바꾼다. 자리는 컴포지터가 맞닿게 맞추고, 맞춘 자리가 다시 온다

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gtk4::{self as gtk, prelude::*};

/// 판에 놓는 화면 하나 (논리 좌표)
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub name: String,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
}

/// 썸네일 둘레의 여백과 고른 화면 밑 삼각형의 자리 (판 픽셀)
const MARGIN: f64 = 14.0;
const POINTER: f64 = 16.0;
/// 메뉴 막대를 잡는 띠의 높이 (판 픽셀)
const MENU_BAR_GRIP: f64 = 12.0;

type NameHandler = Box<dyn Fn(&str)>;
type MoveHandler = Box<dyn Fn(&str, i32, i32)>;

pub struct Canvas {
    pub fixed: gtk::Fixed,
    width: f64,
    height: f64,
    screens: RefCell<Vec<Screen>>,
    selected: RefCell<Option<String>>,
    /// 끌 수 있는 판 (정렬 시트)
    draggable: bool,
    on_select: RefCell<Option<NameHandler>>,
    on_move: RefCell<Option<MoveHandler>>,
    on_primary: RefCell<Option<NameHandler>>,
}

/// 판에 맞춘 배율과 왼쪽 위 자리
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fit {
    scale: f64,
    x: f64,
    y: f64,
}

fn fit(screens: &[Screen], width: f64, height: f64, bottom: f64) -> Fit {
    let left = screens.iter().map(|s| s.x).min().unwrap_or(0);
    let top = screens.iter().map(|s| s.y).min().unwrap_or(0);
    let right = screens.iter().map(|s| s.x + s.width).max().unwrap_or(1);
    let below = screens.iter().map(|s| s.y + s.height).max().unwrap_or(1);
    let (span_w, span_h) = (
        f64::from((right - left).max(1)),
        f64::from((below - top).max(1)),
    );
    let (room_w, room_h) = (width - 2.0 * MARGIN, height - 2.0 * MARGIN - bottom);
    let scale = (room_w / span_w).min(room_h / span_h);
    Fit {
        scale,
        x: MARGIN + (room_w - span_w * scale) / 2.0 - f64::from(left) * scale,
        y: MARGIN + (room_h - span_h * scale) / 2.0 - f64::from(top) * scale,
    }
}

impl Canvas {
    pub fn new(width: i32, height: i32, draggable: bool) -> Rc<Self> {
        let fixed = gtk::Fixed::builder()
            .width_request(width)
            .height_request(height)
            .halign(gtk::Align::Center)
            .css_classes(["arrangement-canvas"])
            .build();
        Rc::new(Self {
            fixed,
            width: f64::from(width),
            height: f64::from(height),
            screens: RefCell::default(),
            selected: RefCell::default(),
            draggable,
            on_select: RefCell::default(),
            on_move: RefCell::default(),
            on_primary: RefCell::default(),
        })
    }

    pub fn connect_select(&self, handler: impl Fn(&str) + 'static) {
        self.on_select.replace(Some(Box::new(handler)));
    }

    pub fn connect_move(&self, handler: impl Fn(&str, i32, i32) + 'static) {
        self.on_move.replace(Some(Box::new(handler)));
    }

    pub fn connect_primary(&self, handler: impl Fn(&str) + 'static) {
        self.on_primary.replace(Some(Box::new(handler)));
    }

    pub fn set_screens(self: &Rc<Self>, screens: Vec<Screen>, selected: Option<String>) {
        self.screens.replace(screens);
        self.selected.replace(selected);
        self.rebuild();
    }

    fn fit(&self) -> Fit {
        let bottom = if self.draggable { 0.0 } else { POINTER };
        fit(&self.screens.borrow(), self.width, self.height, bottom)
    }

    fn rebuild(self: &Rc<Self>) {
        while let Some(child) = self.fixed.first_child() {
            self.fixed.remove(&child);
        }
        let fit = self.fit();
        let screens = self.screens.borrow().clone();
        let selected = self.selected.borrow().clone();
        for screen in &screens {
            let (x, y) = (
                fit.x + f64::from(screen.x) * fit.scale,
                fit.y + f64::from(screen.y) * fit.scale,
            );
            let (w, h) = (
                f64::from(screen.width) * fit.scale,
                f64::from(screen.height) * fit.scale,
            );
            let is_selected = selected.as_deref() == Some(screen.name.as_str());
            let thumb = self.thumbnail(screen, w, h, is_selected);
            self.fixed.put(&thumb, x.round(), y.round());
            if is_selected && !self.draggable {
                let pointer = gtk::Label::builder()
                    .label("▲")
                    .css_classes(["arrangement-pointer"])
                    .build();
                self.fixed
                    .put(&pointer, (x + w / 2.0 - 6.0).round(), (y + h + 2.0).round());
            }
            self.connect_thumbnail(&thumb, screen, (x, y), fit);
        }
    }

    fn thumbnail(&self, screen: &Screen, w: f64, h: f64, selected: bool) -> gtk::Box {
        let mut classes = vec!["arrangement-screen"];
        if selected {
            classes.push("selected");
        }
        let thumb = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .width_request(w.round().max(8.0) as i32)
            .height_request(h.round().max(8.0) as i32)
            .css_classes(classes)
            .tooltip_text(&screen.title)
            .build();
        if screen.primary {
            thumb.append(
                &gtk::Box::builder()
                    .height_request(4)
                    .css_classes(["arrangement-menu-bar"])
                    .build(),
            );
        }
        thumb.append(
            &gtk::Label::builder()
                .label(&screen.title)
                .vexpand(true)
                .valign(gtk::Align::Center)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(1)
                .hexpand(true)
                .css_classes(["arrangement-name"])
                .build(),
        );
        thumb
    }

    fn connect_thumbnail(
        self: &Rc<Self>,
        thumb: &gtk::Box,
        screen: &Screen,
        at: (f64, f64),
        fit: Fit,
    ) {
        if !self.draggable {
            let click = gtk::GestureClick::new();
            let weak = Rc::downgrade(self);
            let name = screen.name.clone();
            click.connect_released(move |_, _, _, _| {
                if let Some(canvas) = weak.upgrade()
                    && let Some(handler) = canvas.on_select.borrow().as_ref()
                {
                    handler(&name);
                }
            });
            thumb.add_controller(click);
            return;
        }
        let drag = gtk::GestureDrag::new();
        // 메뉴 막대를 잡았는지 (주 디스플레이 썸네일의 위쪽 띠)
        let menu_bar = Rc::new(Cell::new(false));
        {
            let menu_bar = menu_bar.clone();
            let primary = screen.primary;
            drag.connect_drag_begin(move |_, _, y| menu_bar.set(primary && y < MENU_BAR_GRIP));
        }
        {
            let weak_thumb = thumb.downgrade();
            let weak = Rc::downgrade(self);
            let menu_bar = menu_bar.clone();
            drag.connect_drag_update(move |_, dx, dy| {
                let (Some(canvas), Some(thumb)) = (weak.upgrade(), weak_thumb.upgrade()) else {
                    return;
                };
                if !menu_bar.get() {
                    canvas
                        .fixed
                        .move_(&thumb, (at.0 + dx).round(), (at.1 + dy).round());
                }
            });
        }
        let weak = Rc::downgrade(self);
        let name = screen.name.clone();
        drag.connect_drag_end(move |gesture, dx, dy| {
            let Some(canvas) = weak.upgrade() else {
                return;
            };
            if menu_bar.get() {
                // 놓은 곳의 화면이 새 주 디스플레이다
                let (sx, sy) = gesture.start_point().unwrap_or((0.0, 0.0));
                let (px, py) = (at.0 + sx + dx, at.1 + sy + dy);
                let target = canvas.screen_at(px, py, fit);
                if let Some(target) = target.filter(|target| *target != name)
                    && let Some(handler) = canvas.on_primary.borrow().as_ref()
                {
                    handler(&target);
                }
                return;
            }
            if dx.abs() < 1.0 && dy.abs() < 1.0 {
                return;
            }
            let x = ((at.0 + dx - fit.x) / fit.scale).round() as i32;
            let y = ((at.1 + dy - fit.y) / fit.scale).round() as i32;
            if let Some(handler) = canvas.on_move.borrow().as_ref() {
                handler(&name, x, y);
            }
        });
        thumb.add_controller(drag);
    }

    fn screen_at(&self, px: f64, py: f64, fit: Fit) -> Option<String> {
        let x = (px - fit.x) / fit.scale;
        let y = (py - fit.y) / fit.scale;
        self.screens
            .borrow()
            .iter()
            .find(|s| {
                x >= f64::from(s.x)
                    && x < f64::from(s.x + s.width)
                    && y >= f64::from(s.y)
                    && y < f64::from(s.y + s.height)
            })
            .map(|s| s.name.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(name: &str, x: i32, y: i32, width: i32, height: i32) -> Screen {
        Screen {
            name: name.into(),
            title: name.into(),
            x,
            y,
            width,
            height,
            primary: false,
        }
    }

    #[test]
    fn screens_fit_the_canvas_and_keep_their_proportions() {
        let screens = [
            screen("DSI-1", 0, 0, 1472, 920),
            screen("DP-1", 1472, 0, 1920, 1080),
        ];
        let fit = fit(&screens, 460.0, 170.0, 16.0);
        // 높이가 판을 채우고(삼각형 자리는 남긴다) 가로는 가운데에 온다
        let room_h = 170.0 - 2.0 * MARGIN - 16.0;
        assert!((1080.0 * fit.scale - room_h).abs() < 0.01);
        let width = f64::from(1472 + 1920) * fit.scale;
        assert!(width <= 460.0 - 2.0 * MARGIN);
        assert!((fit.x + width / 2.0 - 230.0).abs() < 0.01);
        assert!((fit.y - MARGIN).abs() < 0.01);
    }

    #[test]
    fn a_single_screen_is_centered() {
        let fit = fit(&[screen("DSI-1", 0, 0, 1600, 1000)], 460.0, 170.0, 0.0);
        let width = 1600.0 * fit.scale;
        assert!((fit.x + width / 2.0 - 230.0).abs() < 0.01);
    }
}
