// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 앱의 끌어 놓기 아이콘(wl_data_device.start_drag의 icon 표면). 앱이 끌기를 시작하며 준 표면을 끌기가 끝날 때까지
//! 포인터나 끄는 손가락 자리에 그린다(udev.rs). 전에는 받지 않아(smithay의 ClientDndGrabHandler 기본) Dock 아이콘,
//! 데스크탑 항목, 파일 앱의 파일을 끌 때 아무것도 따라오지 않았다(TB375FC, 2026-12-01).
//!
//! 표면의 왼쪽 위는 끄는 자리에서 [`DndIcon::offset`]만큼 떨어져 있다. 앱은 잡는 점을 wl_surface.offset(또는
//! attach의 x, y)으로 알리고, 커밋할 때마다 그만큼 쌓는다. GTK는 아이콘을 만든 뒤 잡는 점(아이콘 가운데 등)을 이렇게
//! 옮긴다

use smithay::{
    input::Seat,
    reexports::wayland_server::protocol::{wl_data_source::WlDataSource, wl_surface::WlSurface},
    utils::{IsAlive, Logical, Point},
    wayland::{
        compositor::{SurfaceAttributes, with_states},
        selection::data_device::ClientDndGrabHandler,
    },
};

use crate::state::BuntState;

/// 끄는 동안 그리는 아이콘
pub struct DndIcon {
    pub surface: WlSurface,
    /// 표면의 왼쪽 위가 끄는 자리에서 떨어진 거리
    offset: Point<i32, Logical>,
    /// 손가락으로 시작한 끌기. 아이콘은 그 손가락 자리에 그린다(아니면 포인터 자리)
    by_touch: bool,
}

impl DndIcon {
    fn new(surface: WlSurface, by_touch: bool) -> Self {
        Self {
            surface,
            offset: Point::default(),
            by_touch,
        }
    }

    /// 아이콘 표면을 커밋했다. 앱이 이번에 표면을 옮긴 만큼 더한다
    pub fn commit(&mut self) {
        let delta = with_states(&self.surface, |states| {
            states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .buffer_delta
                .take()
        });
        if let Some(delta) = delta {
            self.offset += delta;
        }
    }

    pub fn by_touch(&self) -> bool {
        self.by_touch
    }
}

impl ClientDndGrabHandler for BuntState {
    fn started(
        &mut self,
        _source: Option<WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        let by_touch = self.touch.fingers_down();
        self.dnd_icon = icon.map(|surface| DndIcon::new(surface, by_touch));
        self.queue_redraw_all();
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.dnd_icon = None;
        self.queue_redraw_all();
    }
}

/// 끌기 아이콘을 그릴 곳 (전역 논리 좌표)
pub struct IconPlace {
    pub surface: WlSurface,
    /// 끄는 자리 (포인터나 손가락). 이 자리가 있는 화면에 그린다
    pub point: Point<f64, Logical>,
    /// 표면의 왼쪽 위
    pub top_left: Point<f64, Logical>,
}

impl BuntState {
    /// 끌기 아이콘을 그릴 곳. 끌기가 없거나 아이콘 표면이 사라졌으면 None
    pub fn dnd_icon_place(&self) -> Option<IconPlace> {
        let icon = self.dnd_icon.as_ref().filter(|icon| icon.surface.alive())?;
        let point = match icon.by_touch {
            true => self.touch.first_finger()?,
            false => self.seat.get_pointer()?.current_location(),
        };
        Some(IconPlace {
            surface: icon.surface.clone(),
            point,
            top_left: point + icon.offset.to_f64(),
        })
    }
}

#[cfg(test)]
mod tests {
    use smithay::utils::{Logical, Point};

    #[test]
    fn the_offset_adds_up_the_moves_of_the_surface() {
        // GTK: 처음에는 잡는 점이 (0, 0)이고, 잡는 점을 (24, 46)으로 정하면 표면을 (-24, -46) 옮긴다
        let mut offset: Point<i32, Logical> = Point::default();
        for delta in [(-24, -46), (0, 0)] {
            offset += Point::from(delta);
        }
        assert_eq!(offset, Point::from((-24, -46)));
        let pointer: Point<f64, Logical> = Point::from((100.0, 700.0));
        assert_eq!(pointer + offset.to_f64(), Point::from((76.0, 654.0)));
    }
}
