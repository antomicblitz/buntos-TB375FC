// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 얼굴 인식 기호 (ADR-016, DESIGN-SPEC 17장). 셸의 확인 판과 인증 창, 시스템 설정, 잠금 화면이 같이 쓴다.
//!
//! 동그라미 안의 얼굴(두 눈, 웃는 입)이다. Apple의 Face ID 기호와 애니메이션은 쓰지 않고 흐름만 같게 한다:
//! - 대기: 옅은 고리와 얼굴
//! - 확인 중: 고리 위의 짧은 호가 돈다
//! - 인식됨: 고리가 초록이 되며 살짝 커졌다 돌아오고, 얼굴 대신 체크가 그려진다
//! - 인식하지 못함: 고리와 얼굴이 빨갛게 되어 좌우로 흔들리고, 입이 곧게 된다
//!
//! 색은 CSS의 `color`를 따른다(`face-glyph`, `.success`, `.failure`, [`CSS`]). 시스템 설정에서 애니메이션을 끄면
//! 움직이지 않고 끝 모양만 그린다.

use std::{
    cell::{Cell, RefCell},
    f64::consts::PI,
};

use gtk4::{self as gtk, glib, graphene, prelude::*, subclass::prelude::*};

/// 앱이 자기 style.css 뒤에 붙인다. 바탕이 어두운 곳(잠금 화면)은 `face-glyph`의 `color`를 다시 정한다
pub const CSS: &str = "face-glyph { color: var(--label); }
face-glyph.success { color: var(--green); }
face-glyph.failure { color: var(--red); }
";

/// 기호의 상태
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GlyphState {
    #[default]
    Idle,
    Scanning,
    Success,
    Failure,
}

/// 확인 중의 호가 한 바퀴 도는 시간(초)
const SPIN: f64 = 1.3;
/// 인식됨: 고리가 커졌다 돌아오는 시간과, 체크를 그리기 시작하는 때·그리는 시간(초)
const POP: f64 = 0.32;
const CHECK_DELAY: f64 = 0.08;
const CHECK_DRAW: f64 = 0.34;
/// 인식하지 못함: 흔들리는 시간(초)과 그 사이의 가로 위치(100 기준)
const SHAKE: f64 = 0.5;
const SHAKE_STEPS: [f64; 6] = [0.0, -8.0, 7.0, -5.0, 3.0, 0.0];

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FaceGlyph {
        pub state: Cell<GlyphState>,
        /// 상태가 바뀐 때 (glib::monotonic_time, 마이크로초)
        pub since: Cell<i64>,
        pub size: Cell<i32>,
        pub tick: RefCell<Option<gtk::TickCallbackId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FaceGlyph {
        const NAME: &'static str = "BuntFaceGlyph";
        type Type = super::FaceGlyph;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("face-glyph");
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for FaceGlyph {
        fn dispose(&self) {
            if let Some(tick) = self.tick.take() {
                tick.remove();
            }
        }
    }

    impl WidgetImpl for FaceGlyph {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let size = self.size.get();
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let width = f64::from(widget.width());
            let height = f64::from(widget.height());
            let side = width.min(height);
            if side <= 0.0 {
                return;
            }
            let bounds = graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
            let cr = snapshot.append_cairo(&bounds);
            let elapsed = if widget.animations_enabled() {
                (glib::monotonic_time() - self.since.get()) as f64 / 1e6
            } else {
                f64::INFINITY
            };
            // 100×100 판을 가운데에 놓는다
            cr.translate((width - side) / 2.0, (height - side) / 2.0);
            cr.scale(side / 100.0, side / 100.0);
            let ink = widget.color();
            draw(&cr, self.state.get(), elapsed, &ink);
        }
    }
}

glib::wrapper! {
    pub struct FaceGlyph(ObjectSubclass<imp::FaceGlyph>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl FaceGlyph {
    /// `size` 화소의 정사각형 기호. 처음은 대기 상태다
    pub fn new(size: i32) -> Self {
        let glyph: Self = glib::Object::new();
        glyph.imp().size.set(size);
        glyph
    }

    pub fn set_size(&self, size: i32) {
        self.imp().size.set(size);
        self.queue_resize();
    }

    pub fn state(&self) -> GlyphState {
        self.imp().state.get()
    }

    /// 상태를 바꾸고 그 상태의 움직임을 처음부터 그린다. 같은 상태로 바꿔도 다시 그린다(다시 흔들기)
    pub fn set_state(&self, state: GlyphState) {
        let imp = self.imp();
        imp.state.set(state);
        imp.since.set(glib::monotonic_time());
        for class in ["scanning", "success", "failure"] {
            self.remove_css_class(class);
        }
        match state {
            GlyphState::Idle => {}
            GlyphState::Scanning => self.add_css_class("scanning"),
            GlyphState::Success => self.add_css_class("success"),
            GlyphState::Failure => self.add_css_class("failure"),
        }
        self.start_ticking();
        self.queue_draw();
    }

    fn animations_enabled(&self) -> bool {
        self.settings().is_gtk_enable_animations()
    }

    /// 움직이는 동안 프레임마다 다시 그린다. 확인 중은 계속, 나머지는 움직임이 끝나면 멈춘다
    fn start_ticking(&self) {
        let imp = self.imp();
        if imp.tick.borrow().is_some() || !self.animations_enabled() {
            return;
        }
        let tick = self.add_tick_callback(|glyph, _clock| {
            glyph.queue_draw();
            let elapsed = (glib::monotonic_time() - glyph.imp().since.get()) as f64 / 1e6;
            let moving = match glyph.state() {
                GlyphState::Idle => false,
                GlyphState::Scanning => true,
                GlyphState::Success => elapsed < CHECK_DELAY + CHECK_DRAW + 0.05,
                GlyphState::Failure => elapsed < SHAKE + 0.05,
            };
            if moving {
                glib::ControlFlow::Continue
            } else {
                glyph.imp().tick.replace(None);
                glib::ControlFlow::Break
            }
        });
        imp.tick.replace(Some(tick));
    }
}

/// 100×100 판에 그린다. `elapsed`는 상태가 바뀐 뒤 지난 초다(움직임을 끄면 무한대)
fn draw(cr: &gtk::cairo::Context, state: GlyphState, elapsed: f64, ink: &gtk::gdk::RGBA) {
    let color = |alpha: f64| {
        cr.set_source_rgba(
            f64::from(ink.red()),
            f64::from(ink.green()),
            f64::from(ink.blue()),
            f64::from(ink.alpha()) * alpha,
        );
    };
    cr.set_line_cap(gtk::cairo::LineCap::Round);
    cr.set_line_join(gtk::cairo::LineJoin::Round);
    match state {
        GlyphState::Idle | GlyphState::Scanning => {
            color(0.18);
            ring(cr, 44.0, 4.0);
            if state == GlyphState::Scanning {
                let turn = if elapsed.is_finite() {
                    (elapsed / SPIN).fract()
                } else {
                    0.0
                };
                let start = -PI / 2.0 + turn * 2.0 * PI;
                color(1.0);
                cr.set_line_width(4.5);
                cr.new_path();
                cr.arc(50.0, 50.0, 44.0, start, start + 58.0 / 44.0);
                let _ = cr.stroke();
            }
            color(1.0);
            face(cr, false);
        }
        GlyphState::Success => {
            let radius = if elapsed < POP {
                // 40 → 46 → 44 (SVG 목업의 값)
                let t = elapsed / POP;
                if t < 0.5 {
                    40.0 + 12.0 * t
                } else {
                    46.0 - 4.0 * (t - 0.5)
                }
            } else {
                44.0
            };
            color(1.0);
            ring(cr, radius, 4.5);
            let drawn = ((elapsed - CHECK_DELAY) / CHECK_DRAW).clamp(0.0, 1.0);
            if drawn > 0.0 {
                // 체크의 길이 (30,51)→(44,65)→(71,36)
                let length = 14.0 * 2f64.sqrt() + (27f64.powi(2) + 29f64.powi(2)).sqrt();
                cr.set_line_width(6.5);
                cr.set_dash(&[length * drawn, length], 0.0);
                cr.new_path();
                cr.move_to(30.0, 51.0);
                cr.line_to(44.0, 65.0);
                cr.line_to(71.0, 36.0);
                let _ = cr.stroke();
                cr.set_dash(&[], 0.0);
            }
        }
        GlyphState::Failure => {
            let offset = if elapsed < SHAKE {
                let position = elapsed / SHAKE * (SHAKE_STEPS.len() - 1) as f64;
                let index = position.floor() as usize;
                let next = (index + 1).min(SHAKE_STEPS.len() - 1);
                let t = position - index as f64;
                SHAKE_STEPS[index] + (SHAKE_STEPS[next] - SHAKE_STEPS[index]) * t
            } else {
                0.0
            };
            cr.save().ok();
            cr.translate(offset, 0.0);
            color(1.0);
            ring(cr, 44.0, 4.5);
            face(cr, true);
            cr.restore().ok();
        }
    }
}

fn ring(cr: &gtk::cairo::Context, radius: f64, width: f64) {
    cr.set_line_width(width);
    cr.new_path();
    cr.arc(50.0, 50.0, radius, 0.0, 2.0 * PI);
    let _ = cr.stroke();
}

/// 두 눈과 입. `flat`이면 입이 곧다(인식하지 못함)
fn face(cr: &gtk::cairo::Context, flat: bool) {
    for x in [37.0, 63.0] {
        cr.new_path();
        cr.arc(x, 42.0, 4.0, 0.0, 2.0 * PI);
        let _ = cr.fill();
    }
    cr.set_line_width(4.5);
    cr.new_path();
    if flat {
        cr.move_to(38.0, 64.0);
        cr.line_to(62.0, 64.0);
    } else {
        // 2차 베지어 (37,60)–(50,71)–(63,60)을 3차로 바꾼 것
        cr.move_to(37.0, 60.0);
        cr.curve_to(45.667, 67.333, 54.333, 67.333, 63.0, 60.0);
    }
    let _ = cr.stroke();
}
