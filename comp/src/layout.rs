// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 화면 배치: 출력마다 바라는 자리(논리 좌표)를 받아 서로 맞닿고 겹치지 않는 자리로 맞춘다.
//! macOS의 디스플레이 정렬처럼 주 디스플레이는 그대로 두고, 나머지는 이미 놓인 화면의 가장 가까운
//! 가장자리에 붙인다. 화면 사이에 틈이 있으면 포인터와 창이 넘어갈 수 없어서다.

/// 배치할 화면 하나
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    /// 논리 크기 (배율을 나눈 크기)
    pub size: (i32, i32),
    /// 바라는 자리. 없으면 놓인 화면들의 오른쪽 끝 위쪽
    pub desired: Option<(i32, i32)>,
}

/// 맞닿은 변이 이보다 짧으면 붙었다고 보지 않는다 (포인터가 넘어가기 어렵다)
const MIN_SHARED_EDGE: i32 = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn overlaps(&self, other: &Rect) -> bool {
        self.x < other.x + other.w
            && other.x < self.x + self.w
            && self.y < other.y + other.h
            && other.y < self.y + self.h
    }
}

/// 화면들을 맞춘 자리. `items`의 첫째가 주 디스플레이이고 (0, 0)에 놓는다. 돌려준 자리는 왼쪽 위가
/// (0, 0)이 되게 옮긴다 (주 디스플레이가 왼쪽 위가 아니면 주 디스플레이도 옮겨진다)
pub fn arrange(items: &[Item]) -> Vec<(String, (i32, i32))> {
    let mut placed: Vec<Rect> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let (w, h) = (item.size.0.max(1), item.size.1.max(1));
        let rect = if index == 0 {
            Rect { x: 0, y: 0, w, h }
        } else {
            let right = placed.iter().map(|r| r.x + r.w).max().unwrap_or(0);
            let desired = item.desired.unwrap_or((right, 0));
            snap(&placed, w, h, desired).unwrap_or(Rect {
                x: right,
                y: 0,
                w,
                h,
            })
        };
        placed.push(rect);
    }
    let min_x = placed.iter().map(|r| r.x).min().unwrap_or(0);
    let min_y = placed.iter().map(|r| r.y).min().unwrap_or(0);
    items
        .iter()
        .zip(placed)
        .map(|(item, r)| (item.name.clone(), (r.x - min_x, r.y - min_y)))
        .collect()
}

/// 포인터가 `from`에서 `to`로 움직일 때 갈 자리. macOS처럼 화면이 맞닿은 변으로만 다른 화면에 넘어간다.
/// `to`가 어느 화면에도 없으면(크기가 다른 화면 옆의 빈 곳) 지금 화면 안에 붙들어, 포인터가 가장자리를 따라
/// 미끄러진다. 전에는 모든 화면을 감싼 사각형 안에만 두어, 작은 화면 옆의 그려지지 않는 곳으로도 갔다.
/// `screens`는 출력의 논리 자리(x, y, 너비, 높이)다
pub fn clamp_motion(
    screens: &[(i32, i32, i32, i32)],
    from: (f64, f64),
    to: (f64, f64),
) -> (f64, f64) {
    let inside = |&(x, y, w, h): &(i32, i32, i32, i32), (px, py): (f64, f64)| {
        px >= f64::from(x) && px < f64::from(x + w) && py >= f64::from(y) && py < f64::from(y + h)
    };
    if screens.is_empty() || screens.iter().any(|screen| inside(screen, to)) {
        return to;
    }
    // 지금 화면. 화면이 사라져 어디에도 없으면 `to`에서 가장 가까운 화면
    let into = |&(x, y, w, h): &(i32, i32, i32, i32), (px, py): (f64, f64)| {
        // 마지막 픽셀까지. 크기가 없는 화면에서도 범위가 뒤집히지 않게 한다
        (
            px.clamp(f64::from(x), f64::from(x + (w - 1).max(0))),
            py.clamp(f64::from(y), f64::from(y + (h - 1).max(0))),
        )
    };
    let distance = |screen: &(i32, i32, i32, i32)| {
        let (cx, cy) = into(screen, to);
        (cx - to.0).powi(2) + (cy - to.1).powi(2)
    };
    let screen = screens
        .iter()
        .find(|screen| inside(screen, from))
        .or_else(|| {
            screens
                .iter()
                .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        })
        .expect("screens is not empty");
    into(screen, to)
}

/// 놓인 화면 하나의 네 변 가운데 바라는 자리에서 가장 가깝고 다른 화면과 겹치지 않는 자리
fn snap(placed: &[Rect], w: i32, h: i32, desired: (i32, i32)) -> Option<Rect> {
    let (dx, dy) = desired;
    let mut best: Option<(i64, Rect)> = None;
    for p in placed {
        // 맞닿은 변이 MIN_SHARED_EDGE 이상이 되게 다른 축의 자리를 묶는다 (화면이 작으면 그만큼만)
        let along = |start: i32, length: i32, wanted: i32, size: i32| {
            let shared = MIN_SHARED_EDGE.min(length).min(size);
            wanted.clamp(start - size + shared, start + length - shared)
        };
        let candidates = [
            Rect {
                x: p.x + p.w,
                y: along(p.y, p.h, dy, h),
                w,
                h,
            },
            Rect {
                x: p.x - w,
                y: along(p.y, p.h, dy, h),
                w,
                h,
            },
            Rect {
                x: along(p.x, p.w, dx, w),
                y: p.y - h,
                w,
                h,
            },
            Rect {
                x: along(p.x, p.w, dx, w),
                y: p.y + p.h,
                w,
                h,
            },
        ];
        for rect in candidates {
            if placed.iter().any(|other| other.overlaps(&rect)) {
                continue;
            }
            let distance = i64::from(rect.x - dx).pow(2) + i64::from(rect.y - dy).pow(2);
            if best.is_none_or(|(d, _)| distance < d) {
                best = Some((distance, rect));
            }
        }
    }
    best.map(|(_, rect)| rect)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, w: i32, h: i32, desired: Option<(i32, i32)>) -> Item {
        Item {
            name: name.into(),
            size: (w, h),
            desired,
        }
    }

    #[test]
    fn a_new_screen_goes_to_the_right() {
        let placed = arrange(&[
            item("DSI-1", 1472, 920, None),
            item("DP-1", 1920, 1080, None),
        ]);
        assert_eq!(placed[0].1, (0, 0));
        assert_eq!(placed[1].1, (1472, 0));
    }

    #[test]
    fn a_screen_snaps_to_the_nearest_edge() {
        // 왼쪽 아래 조금 떨어진 곳에 놓으면 왼쪽 변에 붙고, 위아래는 바란 대로다
        let placed = arrange(&[
            item("DSI-1", 1472, 920, None),
            item("DP-1", 1920, 1080, Some((-2000, 300))),
        ]);
        assert_eq!(placed[1].1, (0, 300));
        assert_eq!(placed[0].1, (1920, 0));
        // 위에 놓으면 위 변에 붙는다
        let placed = arrange(&[
            item("DSI-1", 1472, 920, None),
            item("DP-1", 1920, 1080, Some((-200, -1000))),
        ]);
        assert_eq!(placed[1].1, (0, 0));
        assert_eq!(placed[0].1, (200, 1080));
    }

    #[test]
    fn screens_do_not_overlap_or_float() {
        // 주 디스플레이 한가운데에 놓아도 겹치지 않는 가장 가까운 변으로 간다
        let placed = arrange(&[
            item("DSI-1", 1472, 920, None),
            item("DP-1", 1920, 1080, Some((100, 100))),
        ]);
        let a = Rect {
            x: placed[0].1.0,
            y: placed[0].1.1,
            w: 1472,
            h: 920,
        };
        let b = Rect {
            x: placed[1].1.0,
            y: placed[1].1.1,
            w: 1920,
            h: 1080,
        };
        assert!(!a.overlaps(&b));
        // 멀리 떨어진 자리도 붙는다: 맞닿은 변이 MIN_SHARED_EDGE 이상이다
        let placed = arrange(&[
            item("DSI-1", 1472, 920, None),
            item("DP-1", 1920, 1080, Some((5000, 5000))),
        ]);
        let b = placed[1].1;
        let a = placed[0].1;
        assert!(b.0 == a.0 + 1472 || b.1 == a.1 + 920);
    }

    // 태블릿(1472x920) 오른쪽에 위를 맞춘 모니터(1920x1080)
    const SCREENS: [(i32, i32, i32, i32); 2] = [(0, 0, 1472, 920), (1472, 0, 1920, 1080)];

    #[test]
    fn the_pointer_crosses_where_the_screens_meet() {
        assert_eq!(
            clamp_motion(&SCREENS, (1470.0, 500.0), (1480.0, 500.0)),
            (1480.0, 500.0)
        );
        assert_eq!(
            clamp_motion(&SCREENS, (1480.0, 500.0), (1460.0, 500.0)),
            (1460.0, 500.0)
        );
    }

    #[test]
    fn the_pointer_slides_along_an_edge_with_no_screen_behind_it() {
        // 모니터의 태블릿보다 아래인 곳에서 왼쪽으로: 태블릿 아래의 빈 곳으로 가지 않고 모니터 왼쪽 끝에 선다
        assert_eq!(
            clamp_motion(&SCREENS, (1480.0, 1000.0), (1400.0, 1010.0)),
            (1472.0, 1010.0)
        );
        // 태블릿 아래 끝에서 더 아래로
        assert_eq!(
            clamp_motion(&SCREENS, (700.0, 915.0), (700.0, 960.0)),
            (700.0, 919.0)
        );
        // 대각선으로 빈 곳에 들어가려 하면 지금 화면 안에서 미끄러진다
        assert_eq!(
            clamp_motion(&SCREENS, (1460.0, 910.0), (1470.0, 930.0)),
            (1470.0, 919.0)
        );
    }

    #[test]
    fn a_pointer_left_outside_goes_to_the_nearest_screen() {
        // 화면이 사라져 포인터가 어느 화면에도 없다
        assert_eq!(
            clamp_motion(&SCREENS[..1], (2000.0, 500.0), (2005.0, 500.0)),
            (1471.0, 500.0)
        );
        assert_eq!(clamp_motion(&[], (1.0, 2.0), (3.0, 4.0)), (3.0, 4.0));
    }

    #[test]
    fn three_screens() {
        let placed = arrange(&[
            item("A", 1000, 800, None),
            item("B", 1000, 800, None),
            item("C", 1000, 800, Some((500, 900))),
        ]);
        assert_eq!(placed[0].1, (0, 0));
        assert_eq!(placed[1].1, (1000, 0));
        assert_eq!(placed[2].1, (500, 800));
    }
}
